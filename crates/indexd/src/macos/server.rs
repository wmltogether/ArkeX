//! Same-user IPC and complete, filtered home listings. Each connection is a fault boundary.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use arke_core::fs::macos::{MediaFolders, index_package};
use arke_core::fs::{Fs, WatchEvent};
use arke_core::journal::{Change, Cursor, LISTED_ROOT, Listed};
use parking_lot::{Condvar, Mutex};

use super::journal::{Log, Since};
use super::{Config, uid, verify_peer};
use crate::proto::{self, Reply, Request, VERSION};

const BATCH: usize = 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(15);
const TICK: Duration = Duration::from_millis(50);

struct Service {
    config: Config,
    fs: Arc<dyn Fs>,
    log: Mutex<Log>,
    changed: Condvar,
    watcher: Mutex<Option<Box<dyn Send>>>,
    stopped: AtomicBool,
}

impl Service {
    fn excluded(&self, path: &Path) -> io::Result<bool> {
        if path == self.config.home() {
            return Ok(false);
        }
        let media = MediaFolders::for_home(self.config.home())?;
        Ok(
            !arke_core::fs::macos::home_index_contains_lexically(self.config.home(), path)
                || media.inside(path)?
                || media.stops(path)?
                || index_package(path)?,
        )
    }

    fn validate_source(&self, root: &Path) -> io::Result<()> {
        if self.excluded(root)? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.config.validate_root(root)?;
        let entry = self.fs.stat(root)?;
        if entry.kind != arke_core::EntryKind::Dir
            || std::fs::metadata(root)?.dev() != self.config.identity.0
        {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(())
    }

    fn ensure_watch(self: &Arc<Self>) -> io::Result<()> {
        self.config.validate_root(self.config.home())?;
        let mut watcher = self.watcher.lock();
        if self.log.lock().available {
            return Ok(());
        }
        watcher.take();
        let before = self.log.lock().invalidations;
        let weak = Arc::downgrade(self);
        let armed = self.fs.watch_tree(
            self.config.home(),
            Box::new(move |event| {
                if let Some(service) = Weak::upgrade(&weak) {
                    let mut log = service.log.lock();
                    match event {
                        WatchEvent::Changed(paths) => {
                            for path in paths {
                                log.push(Change {
                                    path,
                                    moved_in: false,
                                });
                            }
                        }
                        WatchEvent::Rescan | WatchEvent::Partial => log.invalidate(),
                    }
                    drop(log);
                    service.changed.notify_all();
                }
            }),
        )?;
        *watcher = Some(armed);
        let mut log = self.log.lock();
        if log.invalidations == before {
            log.available = true;
        }
        drop(log);
        drop(watcher);
        Ok(())
    }

    fn cursor(self: &Arc<Self>, root: &Path) -> Option<Cursor> {
        self.validate_source(root).ok()?;
        self.ensure_watch().ok()?;
        let log = self.log.lock();
        log.available.then(|| log.cursor())
    }
}

/// One current-user socket server. Dropping it retires only the socket it created.
pub struct Server {
    listener: UnixListener,
    service: Arc<Service>,
    socket_identity: (u64, u64),
}

impl Server {
    /// Binds private IPC and arms the home watcher before exposing a journal position.
    pub fn bind(config: Config) -> io::Result<Self> {
        let fs =
            arke_core::fs::macos::home_index_fs(Arc::new(arke_core::RealFs), config.home.clone());
        Self::bind_with_fs(config, fs)
    }

    fn bind_with_fs(config: Config, fs: Arc<dyn Fs>) -> io::Result<Self> {
        config.validate_root(config.home())?;
        let directory = config.socket.parent().ok_or(io::ErrorKind::InvalidInput)?;
        std::fs::create_dir_all(directory)?;
        let metadata = std::fs::symlink_metadata(directory)?;
        if !metadata.is_dir() || metadata.uid() != uid() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
        if let Ok(metadata) = std::fs::symlink_metadata(&config.socket) {
            if !metadata.file_type().is_socket() || metadata.uid() != uid() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            match UnixStream::connect(&config.socket) {
                Ok(_) => return Err(io::ErrorKind::AddrInUse.into()),
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                    std::fs::remove_file(&config.socket)?;
                }
                Err(error) => return Err(error),
            }
        }
        let listener = UnixListener::bind(&config.socket)?;
        std::fs::set_permissions(&config.socket, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let metadata = std::fs::symlink_metadata(&config.socket)?;
        let server = Self {
            listener,
            socket_identity: (metadata.dev(), metadata.ino()),
            service: Arc::new(Service {
                config,
                fs,
                log: Mutex::new(Log::new()),
                changed: Condvar::new(),
                watcher: Mutex::new(None),
                stopped: AtomicBool::new(false),
            }),
        };
        server.service.ensure_watch()?;
        Ok(server)
    }

    /// Serves until `stopped` is set, closing live connections before returning.
    pub fn serve_until(self, stopped: &AtomicBool) -> io::Result<()> {
        let connections = Arc::new(Mutex::new(HashMap::<u64, UnixStream>::new()));
        let sequence = AtomicU64::new(0);
        let mut workers = Vec::new();
        let result = loop {
            if stopped.load(Ordering::Acquire) {
                break Ok(());
            }
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if verify_peer(&stream).is_err() {
                        continue;
                    }
                    let mut open = connections.lock();
                    if open.len() >= 32 {
                        continue;
                    }
                    let id = sequence.fetch_add(1, Ordering::Relaxed);
                    let tracked_stream = match stream.try_clone() {
                        Ok(stream) => stream,
                        Err(error) => break Err(error),
                    };
                    open.insert(id, tracked_stream);
                    drop(open);
                    let service = Arc::clone(&self.service);
                    let tracked = Arc::clone(&connections);
                    let spawned = std::thread::Builder::new()
                        .name("indexd-connection".into())
                        .spawn(move || {
                            let _guard = Connection { id, tracked };
                            let _ = serve(&service, stream);
                        });
                    match spawned {
                        Ok(worker) => workers.push(worker),
                        Err(error) => {
                            connections.lock().remove(&id);
                            break Err(error);
                        }
                    }
                    workers.retain(|worker| !worker.is_finished());
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(TICK),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => break Err(error),
            }
        };
        self.service.stopped.store(true, Ordering::Release);
        self.service.changed.notify_all();
        for stream in connections.lock().values() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        for worker in workers {
            let _ = worker.join();
        }
        result
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.service.stopped.store(true, Ordering::Release);
        self.service.changed.notify_all();
        if std::fs::symlink_metadata(self.service.config.socket())
            .is_ok_and(|metadata| (metadata.dev(), metadata.ino()) == self.socket_identity)
        {
            let _ = std::fs::remove_file(self.service.config.socket());
        }
    }
}

struct Connection {
    id: u64,
    tracked: Arc<Mutex<HashMap<u64, UnixStream>>>,
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.tracked.lock().remove(&self.id);
    }
}

fn send(stream: &mut UnixStream, reply: &Reply) -> io::Result<()> {
    proto::write_frame(stream, &reply.encode())
}

fn serve(service: &Arc<Service>, mut stream: UnixStream) -> io::Result<()> {
    verify_peer(&stream)?;
    // Darwin inherits the listener's nonblocking flag on accepted sockets.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let request = receive(&mut stream)?;
    let Request::Hello { version } = request else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    send(&mut stream, &Reply::Hello { version: VERSION })?;
    if version != VERSION {
        return Ok(());
    }
    while !service.stopped.load(Ordering::Acquire) {
        match receive(&mut stream)? {
            Request::Hello { .. } => return Err(io::ErrorKind::InvalidData.into()),
            Request::Cursor { root } => send(&mut stream, &Reply::Cursor(service.cursor(&root)))?,
            Request::List { root, .. } => match list(service, &root, &mut stream) {
                Ok(()) => send(&mut stream, &Reply::ListDone)?,
                Err(error) => send(&mut stream, &Reply::ListFailed(error.to_string()))?,
            },
            Request::Follow { root, from } => return follow(service, &root, from, &mut stream),
        }
    }
    Ok(())
}

fn receive(stream: &mut UnixStream) -> io::Result<Request> {
    Request::decode(&proto::read_frame(stream)?).ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn connected(stream: &UnixStream) -> io::Result<()> {
    let mut byte = 0_u8;
    // SAFETY: the descriptor is live and byte is valid storage for one byte; peek never consumes.
    let read = unsafe {
        libc::recv(
            stream.as_raw_fd(),
            (&raw mut byte).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    if read == 0 {
        return Err(io::ErrorKind::ConnectionAborted.into());
    }
    if read < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::WouldBlock {
            return Err(error);
        }
    }
    Ok(())
}

fn list(service: &Service, root: &Path, stream: &mut UnixStream) -> io::Result<()> {
    service.validate_source(root)?;
    let mut queue = VecDeque::from([(root.to_path_buf(), LISTED_ROOT)]);
    let mut count = 0_u32;
    while let Some((directory, parent)) = queue.pop_front() {
        connected(stream)?;
        if service.stopped.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        // A redirect can happen while this directory is queued or its entries
        // are buffered. Check before canonicalization and again before publication.
        if service.excluded(&directory)? {
            continue;
        }
        service.config.validate_root(&directory)?;
        let before = std::fs::metadata(&directory)?;
        let mut entries = Vec::new();
        for entry in service.fs.read_dir(&directory)? {
            if entries.len().is_multiple_of(BATCH) {
                connected(stream)?;
                if service.stopped.load(Ordering::Acquire) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
            }
            entries.push(entry?);
        }
        if service.excluded(&directory)? {
            continue;
        }
        service.config.validate_root(&directory)?;
        let after = std::fs::metadata(&directory)?;
        if (before.dev(), before.ino()) != (after.dev(), after.ino()) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut batch = Vec::new();
        for entry in entries {
            let id = count;
            count = count
                .checked_add(1)
                .filter(|count| *count != LISTED_ROOT)
                .ok_or(io::ErrorKind::InvalidData)?;
            if arke_core::index::descends_into(&entry) {
                queue.push_back((directory.join(&*entry.name), id));
            }
            let modified = entry
                .modified
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|duration| u32::try_from(duration.as_secs()).ok())
                .unwrap_or(0);
            batch.push(Listed {
                parent,
                name: entry.name.to_string(),
                attributes: entry.attributes | if entry.is_dir_like() { 0x10 } else { 0 },
                size: entry.size,
                mtime: modified,
                link: entry.is_link(),
            });
            if batch.len() == BATCH {
                send(stream, &Reply::Listing(std::mem::take(&mut batch)))?;
            }
        }
        if !batch.is_empty() {
            send(stream, &Reply::Listing(batch))?;
        }
    }
    service.validate_source(root)
}

fn follow(
    service: &Service,
    root: &Path,
    mut cursor: Cursor,
    stream: &mut UnixStream,
) -> io::Result<()> {
    let mut caught_up = false;
    loop {
        if service.stopped.load(Ordering::Acquire) {
            return Ok(());
        }
        connected(stream)?;
        if service.validate_source(root).is_err() {
            return send(stream, &Reply::Lost);
        }
        let mut log = service.log.lock();
        match log.since(cursor, root, BATCH) {
            Since::Lost => {
                drop(log);
                return send(stream, &Reply::Lost);
            }
            Since::Changes(changes, next) => {
                let end = next == log.cursor();
                if next != cursor {
                    cursor = next;
                    drop(log);
                    send(stream, &Reply::Changes { changes, cursor })?;
                } else if end && caught_up {
                    service.changed.wait_for(&mut log, Duration::from_secs(1));
                    drop(log);
                    send(stream, &Reply::Ping)?;
                    continue;
                } else {
                    drop(log);
                }
                if end && !caught_up {
                    send(stream, &Reply::CaughtUp)?;
                    caught_up = true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::fs::{DirIter, WatchCallback};
    use std::path::PathBuf;

    #[derive(Default)]
    struct ControlledFs {
        callbacks: Mutex<Vec<Weak<WatchCallback>>>,
        partial: bool,
        dataless: Option<PathBuf>,
        redirect_on_entry: Option<PathBuf>,
    }

    impl Fs for ControlledFs {
        fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
            if self.dataless.as_deref() == Some(path) {
                return Err(io::Error::other("dataless directory was traversed"));
            }
            if self.partial {
                return Ok(Box::new(
                    vec![
                        Ok(arke_core::Entry::new(
                            "readable.txt",
                            arke_core::EntryKind::File,
                            1,
                            None,
                            0,
                        )),
                        Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "partial fixture denied",
                        )),
                    ]
                    .into_iter(),
                ));
            }
            let path = path.to_path_buf();
            let dataless = self.dataless.clone();
            let mut redirect = self.redirect_on_entry.as_deref() == Some(&path);
            Ok(Box::new(arke_core::RealFs.read_dir(&path)?.map(
                move |item| {
                    if redirect {
                        redirect = false;
                        std::os::unix::fs::symlink(&path, path.parent().unwrap().join("Music"))?;
                    }
                    item.map(|mut entry| {
                        if dataless
                            .as_ref()
                            .is_some_and(|cloud| path.join(&*entry.name) == *cloud)
                        {
                            entry.attributes |= 0x1000;
                        }
                        entry
                    })
                },
            )))
        }
        fn stat(&self, path: &Path) -> io::Result<arke_core::Entry> {
            arke_core::RealFs.stat(path)
        }
        fn read(&self, path: &Path, length: u64) -> io::Result<Vec<u8>> {
            arke_core::RealFs.read(path, length)
        }
        fn read_head(&self, path: &Path, length: u64) -> io::Result<Vec<u8>> {
            arke_core::RealFs.read_head(path, length)
        }
        fn watch(&self, _path: &Path, callback: WatchCallback) -> io::Result<Box<dyn Send>> {
            let callback = Arc::new(callback);
            self.callbacks.lock().push(Arc::downgrade(&callback));
            Ok(Box::new(callback))
        }
    }

    #[test]
    fn live_media_redirect_rearms_journal_with_the_new_boundary_before_a_listing() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path();
        let config = Config::at(home.to_owned(), home.join(".runtime/socket")).unwrap();
        let target = home.join("ordinary");
        std::fs::create_dir(&target).unwrap();
        let healthy = home.join("sibling/note");
        std::fs::create_dir(home.join("sibling")).unwrap();
        std::fs::write(&healthy, []).unwrap();
        let fs = Arc::new(ControlledFs::default());
        let view =
            arke_core::fs::macos::home_index_fs(Arc::clone(&fs) as Arc<dyn Fs>, home.to_owned());
        let server = Server::bind_with_fs(config, view).unwrap();
        let service = &server.service;
        let old = service.cursor(home).unwrap();
        let music = home.join("Music");
        std::os::unix::fs::symlink(&target, &music).unwrap();
        let notify = fs.callbacks.lock().last().unwrap().upgrade().unwrap();
        notify(WatchEvent::Changed(vec![music]));
        assert!(matches!(
            service.log.lock().since(old, home, 10),
            Since::Lost
        ));
        let cursor = service.cursor(home).unwrap();
        let notify = fs.callbacks.lock().last().unwrap().upgrade().unwrap();
        let child = target.join("child");
        std::fs::write(&child, []).unwrap();
        notify(WatchEvent::Changed(vec![child.clone(), healthy.clone()]));
        assert!(matches!(
            service.log.lock().since(cursor, home, 10),
            Since::Changes(changes, _) if changes.len() == 1 && changes[0].path == healthy
        ));
        assert!(service.fs.stat(&child).is_err());
        assert!(service.fs.read_dir(&target).unwrap().next().is_none());
    }

    #[test]
    fn live_media_redirect_during_listing_discards_collected_children_before_publication() {
        use arke_core::journal::Journal as _;

        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path();
        let config = Config::at(home.to_owned(), home.join(".runtime/socket")).unwrap();
        let target = home.join("ordinary");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("child"), []).unwrap();
        let fs = Arc::new(ControlledFs {
            redirect_on_entry: Some(target),
            ..ControlledFs::default()
        });
        let view = arke_core::fs::macos::home_index_fs(fs, home.to_owned());
        let client = super::super::client::ServiceJournal::at(config.socket());
        let server = Server::bind_with_fs(config, view).unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&stopped);
        let worker = std::thread::spawn(move || server.serve_until(&signal));
        let mut entries = Vec::new();
        let result = client.list(home, &mut |batch| {
            entries.extend(batch);
            true
        });
        stopped.store(true, Ordering::Release);
        worker.join().unwrap().unwrap();
        result.unwrap();
        assert!(entries.iter().any(|entry| entry.name == "ordinary"));
        assert!(!entries.iter().any(|entry| entry.name == "child"));
    }

    #[test]
    fn requested_spelling_rejects_suffixed_alias_sources_before_resolution() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path();
        let config = Config::at(home.to_owned(), home.join(".runtime/socket")).unwrap();
        let server = Server::bind(config).unwrap();
        for (i, name) in [
            "Tool.app/Contents",
            "Music/child",
            ".hidden/child",
            "ordinary/child",
        ]
        .iter()
        .enumerate()
        {
            std::fs::create_dir_all(home.join(name)).unwrap();
            let alias = format!("alias-{i}");
            std::os::unix::fs::symlink(name, home.join(&alias)).unwrap();
            for suffix in ["/", "/."] {
                let path = home.join(format!("{alias}{suffix}"));
                assert!(server.service.excluded(&path).unwrap());
                assert!(server.service.config.validate_root(&path).is_err());
                assert!(server.service.validate_source(&path).is_err());
            }
        }
        assert!(
            server
                .service
                .validate_source(&home.join("ordinary/child"))
                .is_ok()
        );
    }

    #[test]
    fn intermediate_media_link_denies_indexd_source_before_resolving_a_missing_child() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path();
        let config = Config::at(home.to_owned(), home.join(".runtime/socket")).unwrap();
        std::fs::create_dir(home.join("Music")).unwrap();
        std::os::unix::fs::symlink("Music", home.join("alias")).unwrap();
        let server = Server::bind_with_fs(config, Arc::new(ControlledFs::default())).unwrap();
        let source = home.join("alias/child");
        assert_eq!(
            server.service.validate_source(&source).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn partial_or_rescan_rearms_coverage_and_retires_the_previous_epoch() {
        let fixture = tempfile::tempdir().unwrap();
        let config = Config::at(
            fixture.path().to_path_buf(),
            fixture.path().join(".runtime/socket"),
        )
        .unwrap();
        let fs = Arc::new(ControlledFs::default());
        let view: Arc<dyn Fs> = Arc::<ControlledFs>::clone(&fs);
        let server = Server::bind_with_fs(config, view).unwrap();
        for event in [WatchEvent::Partial, WatchEvent::Rescan] {
            let old = server.service.cursor(fixture.path()).unwrap();
            let callback = fs.callbacks.lock().last().unwrap().upgrade().unwrap();
            callback(event);
            assert!(matches!(
                server.service.log.lock().since(old, fixture.path(), 1),
                Since::Lost
            ));
            let rebuilt = server.service.cursor(fixture.path()).unwrap();
            assert_ne!(old.journal, rebuilt.journal);
        }
        assert_eq!(fs.callbacks.lock().len(), 3);
    }

    #[test]
    fn listing_preserves_dataless_directories_without_reading_their_contents() {
        use arke_core::journal::Journal as _;

        let fixture = tempfile::tempdir().unwrap();
        let cloud = fixture.path().join("cloud");
        std::fs::create_dir(&cloud).unwrap();
        std::fs::write(cloud.join("remote.txt"), b"fixture").unwrap();
        std::fs::write(cloud.join(".noindex"), []).unwrap();
        let config = Config::at(
            fixture.path().to_path_buf(),
            fixture.path().join(".runtime/socket"),
        )
        .unwrap();
        let client = super::super::client::ServiceJournal::at(config.socket());
        let fs = Arc::new(ControlledFs {
            dataless: Some(cloud),
            ..ControlledFs::default()
        });
        let fs = arke_core::fs::macos::home_index_fs(fs, fixture.path().to_path_buf());
        let server = Server::bind_with_fs(config, fs).unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&stopped);
        let worker = std::thread::spawn(move || server.serve_until(&signal));
        let mut entries = Vec::new();
        let result = client.list(fixture.path(), &mut |batch| {
            entries.extend(batch);
            true
        });
        stopped.store(true, Ordering::Release);
        worker.join().unwrap().unwrap();
        result.unwrap();
        let cloud = entries.iter().find(|entry| entry.name == "cloud").unwrap();
        assert_eq!(cloud.attributes & 0x1010, 0x1010);
        assert!(!entries.iter().any(|entry| entry.name == "remote.txt"));
    }

    #[test]
    fn listing_honors_noindex_suffixes_and_markers_and_media_libraries() {
        use arke_core::journal::Journal as _;

        let fixture = tempfile::tempdir().unwrap();
        let libraries = [
            "Album.photoslibrary",
            "Collection.musiclibrary",
            "Test.APP",
            "Test.bundle",
            "Pictures",
            "Music",
        ];
        for name in ["Cache.noindex", "marked", "visible", ".hidden"]
            .into_iter()
            .chain(libraries)
        {
            std::fs::create_dir(fixture.path().join(name)).unwrap();
            std::fs::write(fixture.path().join(name).join("note.txt"), "fixture").unwrap();
        }
        std::fs::write(fixture.path().join("marked/.noindex"), []).unwrap();
        std::fs::write(fixture.path().join(".hidden-file"), []).unwrap();
        let config = Config::at(
            fixture.path().to_path_buf(),
            fixture.path().join(".runtime/socket"),
        )
        .unwrap();
        let client = super::super::client::ServiceJournal::at(config.socket());
        let server = Server::bind(config).unwrap();
        for library in libraries {
            let folder = fixture.path().join(library);
            for path in [&folder, &folder.join("note.txt")] {
                assert_eq!(
                    server.service.validate_source(path).unwrap_err().kind(),
                    io::ErrorKind::PermissionDenied
                );
            }
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&stopped);
        let worker = std::thread::spawn(move || server.serve_until(&signal));
        let mut entries = Vec::new();
        let result = client.list(fixture.path(), &mut |batch| {
            entries.extend(batch);
            true
        });
        stopped.store(true, Ordering::Release);
        worker.join().unwrap().unwrap();
        result.unwrap();
        assert!(entries.iter().any(|entry| entry.name == "visible"));
        assert!(
            !entries
                .iter()
                .any(|entry| entry.name.starts_with(".hidden"))
        );
        for library in libraries {
            assert!(entries.iter().any(|entry| entry.name == library));
        }
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.name == "note.txt")
                .count(),
            1
        );
        assert!(
            !entries
                .iter()
                .any(|entry| matches!(&*entry.name, "Cache.noindex" | "marked"))
        );
    }

    #[test]
    fn an_entry_error_reports_list_failed_instead_of_list_done() {
        use arke_core::journal::Journal as _;

        let fixture = tempfile::tempdir().unwrap();
        let config = Config::at(
            fixture.path().to_path_buf(),
            fixture.path().join(".runtime/socket"),
        )
        .unwrap();
        let client = super::super::client::ServiceJournal::at(config.socket());
        let fs = Arc::new(ControlledFs {
            partial: true,
            ..ControlledFs::default()
        });
        let server = Server::bind_with_fs(config, fs).unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&stopped);
        let worker = std::thread::spawn(move || server.serve_until(&signal));
        let result = client.list(fixture.path(), &mut |_| true);
        stopped.store(true, Ordering::Release);
        worker.join().unwrap().unwrap();
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("partial fixture denied")
        );
    }
}
