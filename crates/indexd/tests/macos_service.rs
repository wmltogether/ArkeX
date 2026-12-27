// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Native current-user service behavior through the real Unix protocol.

#![cfg(target_os = "macos")]
#![expect(clippy::unwrap_used, reason = "a failing test should stop right there")]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use arke_core::journal::{Journal, JournalEvent, LISTED_ROOT};
use arke_indexd::macos::Config;
use arke_indexd::macos::client::ServiceJournal;
use arke_indexd::macos::server::Server;

struct Running {
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<std::io::Result<()>>>,
}

impl Running {
    fn start(home: &Path) -> (Self, ServiceJournal) {
        let config = Config::at(home.to_path_buf(), home.join(".runtime/socket")).unwrap();
        let client = ServiceJournal::at(config.socket());
        let server = Server::bind(config).unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&stopped);
        let thread = std::thread::spawn(move || server.serve_until(&signal));
        (
            Self {
                stopped,
                thread: Some(thread),
            },
            client,
        )
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap().unwrap();
        }
    }
}

fn assert_rejected_source(client: &ServiceJournal, home: &Path, root: &Path) {
    assert!(client.cursor(root).is_none());
    assert!(client.list(root, &mut |_| true).is_err());
    let cursor = client.cursor(home).unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let _follow = client
        .follow(
            root,
            cursor,
            Box::new(move |event| {
                let _ = send.send(event);
            }),
        )
        .unwrap();
    assert!(matches!(
        receive
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap(),
        JournalEvent::Lost
    ));
}

#[test]
fn macos_service_lists_only_the_visible_home_scope_and_keeps_parent_order() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join("docs")).unwrap();
    std::fs::write(home.path().join("docs/report.txt"), b"fixture").unwrap();
    std::fs::write(home.path().join(".secret"), b"hidden").unwrap();
    std::fs::write(outside.path().join("outside.txt"), b"outside").unwrap();
    symlink(outside.path(), home.path().join("link")).unwrap();
    let (_running, client) = Running::start(home.path());
    let mut listed = Vec::new();
    client
        .list(home.path(), &mut |batch| {
            listed.extend(batch);
            true
        })
        .unwrap();
    assert!(listed.iter().any(|entry| entry.name == "report.txt"));
    assert!(
        !listed
            .iter()
            .any(|entry| entry.name == ".secret" || entry.name == "outside.txt")
    );
    for (position, entry) in listed.iter().enumerate() {
        assert!(entry.parent == LISTED_ROOT || (entry.parent as usize) < position);
    }
    let socket = home.path().join(".runtime/socket");
    assert_eq!(
        std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(socket.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(client.list(outside.path(), &mut |_| true).is_err());
    assert!(
        client
            .list(&home.path().join("link"), &mut |_| true)
            .is_err()
    );
}

#[test]
fn macos_bad_frames_and_cancelled_listing_leave_the_service_available() {
    use std::io::Write as _;
    use std::os::unix::net::UnixStream;

    let home = tempfile::tempdir().unwrap();
    for i in 0..2200 {
        std::fs::write(home.path().join(format!("file-{i}.txt")), b"fixture").unwrap();
    }
    let (_running, client) = Running::start(home.path());
    let mut broken = UnixStream::connect(home.path().join(".runtime/socket")).unwrap();
    broken.write_all(&u32::MAX.to_le_bytes()).unwrap();
    drop(broken);
    let error = client
        .list(home.path(), &mut |batch| batch.is_empty())
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
    assert!(client.cursor(home.path()).is_some());
    assert!(client.available());
    let mut count = 0;
    client
        .list(home.path(), &mut |batch| {
            count += batch.len();
            true
        })
        .unwrap();
    assert_eq!(count, 2200);
}

#[test]
fn macos_restart_rejects_an_old_cursor_without_claiming_caught_up() {
    let home = tempfile::tempdir().unwrap();
    let (running, client) = Running::start(home.path());
    let cursor = client.cursor(home.path()).unwrap();
    drop(running);
    let (_running, client) = Running::start(home.path());
    assert_ne!(client.cursor(home.path()).unwrap().journal, cursor.journal);
    let (send, receive) = std::sync::mpsc::channel();
    let _follow = client
        .follow(
            home.path(),
            cursor,
            Box::new(move |event| {
                let _ = send.send(event);
            }),
        )
        .unwrap();
    assert_eq!(
        receive
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap(),
        JournalEvent::Lost
    );
}

#[test]
fn macos_follow_drop_stops_callbacks_and_the_next_connection_replays() {
    let home = tempfile::tempdir().unwrap();
    let (_running, client) = Running::start(home.path());
    let cursor = client.cursor(home.path()).unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let follow = client
        .follow(
            home.path(),
            cursor,
            Box::new(move |event| {
                let _ = send.send(event);
            }),
        )
        .unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let event = receive
            .recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
            .unwrap();
        if event == JournalEvent::CaughtUp {
            break;
        }
        assert!(
            matches!(event, JournalEvent::Changed { .. }),
            "the initial journal replay failed: {event:?}"
        );
    }
    drop(follow);
    let retired_events = receive;
    // Callbacks completed before Drop may already be queued in this receiver.
    let _ = retired_events.try_iter().count();
    std::fs::write(home.path().join("new.txt"), b"fixture").unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let _reconnected = client
        .follow(
            home.path(),
            cursor,
            Box::new(move |event| {
                let _ = send.send(event);
            }),
        )
        .unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let event = receive
            .recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
            .unwrap();
        if let JournalEvent::Changed { changes, .. } = event
            && changes
                .iter()
                .any(|change| change.path == home.path().join("new.txt") && !change.moved_in)
        {
            break;
        }
    }
    assert!(retired_events.try_recv().is_err());
}

#[test]
fn macos_replacing_home_invalidates_the_authorized_scope() {
    let parent = tempfile::tempdir().unwrap();
    let home = parent.path().join("home");
    let retired = parent.path().join("retired");
    std::fs::create_dir(&home).unwrap();
    let (_running, _client) = Running::start(&home);
    std::fs::rename(&home, &retired).unwrap();
    std::fs::create_dir(&home).unwrap();
    // The private socket moved with the old home, but its server must not authorize the new one.
    let client = ServiceJournal::at(retired.join(".runtime/socket"));
    assert!(client.cursor(&home).is_none());
    assert!(client.list(&home, &mut |_| true).is_err());
    drop(client);
}

#[test]
fn macos_client_rejects_an_endpoint_in_a_public_directory() {
    use std::os::unix::fs::PermissionsExt as _;

    let home = tempfile::tempdir().unwrap();
    let (_running, client) = Running::start(home.path());
    std::fs::set_permissions(
        home.path().join(".runtime"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    assert!(!client.available());
    std::fs::set_permissions(
        home.path().join(".runtime"),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    assert!(client.available());
}

#[test]
fn macos_hidden_flags_and_finder_metadata_keep_descendants_out_of_listings() {
    let home = tempfile::tempdir().unwrap();
    for name in ["bsd", "finder"] {
        std::fs::create_dir(home.path().join(name)).unwrap();
        std::fs::write(home.path().join(name).join("secret.txt"), b"fixture").unwrap();
    }
    assert!(
        std::process::Command::new("/usr/bin/chflags")
            .arg("hidden")
            .arg(home.path().join("bsd"))
            .status()
            .unwrap()
            .success()
    );
    assert!(
        std::process::Command::new("/usr/bin/xattr")
            .args([
                "-wx",
                "com.apple.FinderInfo",
                "0000000000000000400000000000000000000000000000000000000000000000"
            ])
            .arg(home.path().join("finder"))
            .status()
            .unwrap()
            .success()
    );
    let (_running, client) = Running::start(home.path());
    for hidden in ["bsd", "finder"] {
        assert_rejected_source(&client, home.path(), &home.path().join(hidden));
    }
    let mut entries = Vec::new();
    client
        .list(home.path(), &mut |batch| {
            entries.extend(batch);
            true
        })
        .unwrap();
    assert!(entries.is_empty());
}

#[test]
#[ignore = "requires a disposable home/Mount APFS image supplied by the fixture driver"]
fn macos_home_mount_stays_visible_without_indexing_or_following_its_contents() {
    use arke_core::index::{BuildProgress, Index};
    use std::os::unix::fs::MetadataExt as _;

    let home = std::path::PathBuf::from(std::env::var_os("ARKEX_HOME_MOUNT_FIXTURE").unwrap());
    let mount = home.join("Mount");
    assert_ne!(
        std::fs::metadata(&home).unwrap().dev(),
        std::fs::metadata(&mount).unwrap().dev()
    );
    std::fs::write(mount.join("inside-note.txt"), b"fixture").unwrap();
    std::fs::write(home.join("outside-note.txt"), b"fixture").unwrap();
    let fs = arke_core::fs::macos::home_index_fs(Arc::new(arke_core::RealFs), home.clone());
    assert!(fs.stat(&mount).unwrap().is_dir_like());
    assert_eq!(fs.read_dir(&mount).unwrap().count(), 0);
    assert!(fs.stat(&mount.join("inside-note.txt")).is_err());
    let cancel = AtomicBool::new(false);
    let baseline = Index::build(
        &*fs,
        std::slice::from_ref(&home),
        1,
        &cancel,
        &BuildProgress::default(),
        &|| {},
        false,
    );
    let mut walked = Vec::new();
    baseline
        .items_under(&home, None, false, &cancel, &mut |item| {
            walked.push(item.rel.to_owned());
            std::ops::ControlFlow::Continue(())
        })
        .unwrap();
    assert!(walked.iter().any(|path| path == "Mount"));
    assert!(!walked.iter().any(|path| path.ends_with("inside-note.txt")));

    let (_running, client) = Running::start(&home);
    let mut listed = Vec::new();
    client
        .list(&home, &mut |batch| {
            listed.extend(batch.into_iter().map(|entry| entry.name));
            true
        })
        .unwrap();
    listed.sort();
    walked.sort();
    assert_eq!(
        listed, walked,
        "enabling the service must preserve the filesystem boundary"
    );
    assert_rejected_source(&client, &home, &mount);
    let cursor = client.cursor(&home).unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let _follow = client
        .follow(
            &home,
            cursor,
            Box::new(move |event| {
                let _ = send.send(event);
            }),
        )
        .unwrap();
    assert!(matches!(
        receive
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap(),
        JournalEvent::CaughtUp
    ));
    std::fs::write(mount.join("live-mounted-note.txt"), b"fixture").unwrap();
    std::fs::write(home.join("live-home-note.txt"), b"fixture").unwrap();
    loop {
        let event = receive
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        if let JournalEvent::Changed { changes, .. } = event {
            assert!(
                changes
                    .iter()
                    .all(|change| change.path == mount || !change.path.starts_with(&mount))
            );
            if changes
                .iter()
                .any(|change| change.path == home.join("live-home-note.txt"))
            {
                break;
            }
        }
    }
}

#[test]
fn macos_unreadable_subdirectory_fails_the_entire_listing() {
    use std::os::unix::fs::PermissionsExt as _;

    struct Restore(std::path::PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }
    let home = tempfile::tempdir().unwrap();
    let locked = home.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("unreadable.txt"), b"fixture").unwrap();
    let _restore = Restore(locked.clone());
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let (_running, client) = Running::start(home.path());
    assert!(client.list(home.path(), &mut |_| true).is_err());
    assert!(client.available());
}

#[test]
fn macos_listing_can_cancel_a_stalled_protocol_handshake() {
    use std::io::Read as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixListener;

    let fixture = tempfile::tempdir().unwrap();
    let socket = fixture.path().join("socket");
    let listener = UnixListener::bind(&socket).unwrap();
    std::fs::set_permissions(fixture.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let _hello = arke_indexd::proto::read_frame(&mut stream).unwrap();
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    });
    let mut ticks = 0;
    let started = std::time::Instant::now();
    let error = ServiceJournal::at(socket)
        .list(fixture.path(), &mut |_| {
            ticks += 1;
            ticks == 1
        })
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    worker.join().unwrap();
}

#[test]
fn macos_index_service_consumes_remote_listing_and_live_journal_updates() {
    use arke_core::fs::{DirIter, Fs, WatchCallback};
    use arke_core::index_query::Clock;
    use arke_core::index_service::{IndexOptions, IndexService};

    struct NoWalk;
    impl Fs for NoWalk {
        fn read_dir(&self, _path: &Path) -> std::io::Result<DirIter> {
            Err(std::io::Error::other("client fallback walk disabled"))
        }
        fn stat(&self, path: &Path) -> std::io::Result<arke_core::Entry> {
            arke_core::RealFs.stat(path)
        }
        fn watch(&self, path: &Path, callback: WatchCallback) -> std::io::Result<Box<dyn Send>> {
            arke_core::RealFs.watch(path, callback)
        }
        fn read(&self, path: &Path, size: u64) -> std::io::Result<Vec<u8>> {
            arke_core::RealFs.read(path, size)
        }
        fn read_head(&self, path: &Path, size: u64) -> std::io::Result<Vec<u8>> {
            arke_core::RealFs.read_head(path, size)
        }
    }
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("initial-note.txt"), b"fixture").unwrap();
    let (_running, client) = Running::start(home.path());
    let view = arke_core::fs::macos::home_index_fs(Arc::new(NoWalk), home.path().to_path_buf());
    let options = IndexOptions {
        roots: vec![home.path().to_path_buf()],
        drives: Vec::new(),
        cache: None,
        threads: 1,
        thread_init: Arc::new(|| {}),
        refresh_after: std::time::Duration::from_hours(24),
        journal: Some(Arc::new(client)),
        can_build: Arc::new(|| true),
        skip_build_dirs: false,
        passive: false,
        excluded: Vec::new(),
        defaults: arke_core::index::DefaultExclusions::default(),
        max_items: None,
        incremental: false,
        private_bytes: || None,
        searches: Arc::default(),
    };
    let service = IndexService::start(view, options, || {});
    let wait = |name: &str| {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if service
                .search(name, Clock::default(), 10, false)
                .iter()
                .any(|hit| hit.path == home.path().join(name))
            {
                break;
            }
            assert!(
                std::time::Instant::now() < until,
                "index service did not find {name}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    wait("initial-note.txt");
    std::fs::write(home.path().join("created-note.txt"), b"fixture").unwrap();
    wait("created-note.txt");
}

#[test]
fn macos_standalone_process_runs_reports_status_and_stops_on_sigterm() {
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    // The default Darwin temp path plus Library/Caches can exceed sockaddr_un's path limit.
    let home = tempfile::tempdir_in("/private/tmp").unwrap();
    std::fs::write(home.path().join("fixture.txt"), b"fixture").unwrap();
    let mut child = Child(
        std::process::Command::new(env!("CARGO_BIN_EXE_arkex-indexd"))
            .arg("run")
            .env("HOME", home.path())
            .spawn()
            .unwrap(),
    );
    let config = Config::at(
        home.path().to_path_buf(),
        home.path().join("Library/Caches/ArkeX/indexd/socket"),
    )
    .unwrap();
    let client = ServiceJournal::at(config.socket());
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !client.available() {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "the service process exited before becoming available"
        );
        assert!(
            std::time::Instant::now() < until,
            "the service process did not become available"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        std::process::Command::new(env!("CARGO_BIN_EXE_arkex-indexd"))
            .arg("status")
            .env("HOME", home.path())
            .status()
            .unwrap()
            .success()
    );
    assert!(client.cursor(home.path()).is_some());
    let process = i32::try_from(child.0.id()).unwrap();
    // SAFETY: process is the un-reaped child owned by this test and SIGTERM is a valid signal.
    assert_eq!(unsafe { libc::kill(process, libc::SIGTERM) }, 0);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            std::time::Instant::now() < until,
            "the service process did not stop on SIGTERM"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!config.socket().exists());
    assert!(!client.available());
}

#[test]
fn macos_home_resolution_works_without_home_environment() {
    const CHILD: &str = "ARKE_INDEXD_HOME_RESOLUTION_CHILD";
    if std::env::var_os(CHILD).is_some() {
        assert!(std::env::var_os("HOME").is_none());
        let config = Config::current().unwrap();
        assert!(config.home().is_absolute());
        return;
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "macos_home_resolution_works_without_home_environment",
        ])
        .env_remove("HOME")
        .env(CHILD, "1")
        .status()
        .unwrap();
    assert!(status.success());
}

fn native_index(
    home: &Path,
    client: ServiceJournal,
    excluded: Vec<std::path::PathBuf>,
) -> arke_core::index_service::IndexService {
    use arke_core::index_service::{IndexOptions, IndexService};
    let options = IndexOptions {
        roots: vec![home.to_path_buf()],
        drives: Vec::new(),
        cache: None,
        threads: 1,
        thread_init: Arc::new(|| {}),
        refresh_after: std::time::Duration::from_hours(24),
        journal: Some(Arc::new(client)),
        can_build: Arc::new(|| true),
        skip_build_dirs: true,
        passive: false,
        excluded,
        defaults: arke_core::index::DefaultExclusions::default(),
        max_items: None,
        incremental: false,
        private_bytes: || None,
        searches: Arc::default(),
    };
    let fs = arke_core::fs::macos::home_index_fs(Arc::new(arke_core::RealFs), home.to_path_buf());
    IndexService::start(fs, options, || {})
}

fn results(
    service: &arke_core::index_service::IndexService,
    name: &str,
) -> Vec<std::path::PathBuf> {
    service
        .search(name, arke_core::index_query::Clock::default(), 50, false)
        .into_iter()
        .map(|hit| hit.path)
        .collect()
}

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !condition() {
        assert!(std::time::Instant::now() < until, "timeout: {what}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn macos_moved_in_directory_discovers_visible_descendants_and_preserves_skips() {
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let incoming = source.path().join("Incoming");
    std::fs::create_dir_all(incoming.join("excluded")).unwrap();
    std::fs::create_dir_all(incoming.join("node_modules")).unwrap();
    std::fs::write(incoming.join("visible-note.txt"), b"fixture").unwrap();
    std::fs::write(incoming.join("excluded/excluded-note.txt"), b"fixture").unwrap();
    std::fs::write(incoming.join("node_modules/build-note.txt"), b"fixture").unwrap();
    let (_running, client) = Running::start(home.path());
    let service = native_index(
        home.path(),
        client,
        vec![home.path().join("Incoming/excluded")],
    );
    wait_until("initial IPC index", || {
        service.status().count.is_some() && service.status().scanning.is_none()
    });
    std::fs::rename(incoming, home.path().join("Incoming")).unwrap();
    wait_until("moved-in visible descendant", || {
        results(&service, "visible-note.txt")
            .contains(&home.path().join("Incoming/visible-note.txt"))
    });
    assert!(results(&service, "excluded-note.txt").is_empty());
    assert!(results(&service, "build-note.txt").is_empty());
}

#[test]
fn macos_same_name_nested_replacement_converges_through_the_ipc_journal() {
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("Outer/Sub")).unwrap();
    std::fs::write(home.path().join("Outer/Sub/old-note.txt"), b"fixture").unwrap();
    std::fs::create_dir_all(source.path().join("Outer/Sub/Deeper")).unwrap();
    std::fs::write(
        source.path().join("Outer/Sub/Deeper/new-note.txt"),
        b"fixture",
    )
    .unwrap();
    let (_running, client) = Running::start(home.path());
    let service = native_index(home.path(), client, Vec::new());
    wait_until("old IPC listing", || {
        !results(&service, "old-note.txt").is_empty()
    });
    std::fs::remove_dir_all(home.path().join("Outer")).unwrap();
    std::fs::rename(source.path().join("Outer"), home.path().join("Outer")).unwrap();
    wait_until("nested replacement", || {
        results(&service, "new-note.txt")
            .contains(&home.path().join("Outer/Sub/Deeper/new-note.txt"))
            && results(&service, "old-note.txt").is_empty()
    });
}

#[test]
fn macos_protocol_v1_interop_for_server_and_client() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::{UnixListener, UnixStream};

    const V1_HELLO: [u8; 5] = [0, 1, 0, 0, 0];

    // 1. A legacy v1 client gets the exact v1 Hello reply from the macOS server and can query Cursor.
    let home = tempfile::tempdir().unwrap();
    let (_running, _client) = Running::start(home.path());
    let mut legacy = UnixStream::connect(home.path().join(".runtime/socket")).unwrap();
    legacy
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    arke_indexd::proto::write_frame(&mut legacy, &V1_HELLO).unwrap();
    assert_eq!(
        arke_indexd::proto::read_frame(&mut legacy).unwrap(),
        V1_HELLO
    );
    let cursor_req = arke_indexd::proto::Request::Cursor {
        root: home.path().to_path_buf(),
    };
    arke_indexd::proto::write_frame(&mut legacy, &cursor_req.encode()).unwrap();
    let reply =
        arke_indexd::proto::Reply::decode(&arke_indexd::proto::read_frame(&mut legacy).unwrap())
            .unwrap();
    assert!(matches!(reply, arke_indexd::proto::Reply::Cursor(Some(_))));

    // 2. ServiceJournal falls back to v1 Hello when talking to a v1-only service.
    let fixture = tempfile::tempdir().unwrap();
    let socket = fixture.path().join("socket");
    let listener = UnixListener::bind(&socket).unwrap();
    std::fs::set_permissions(fixture.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    let expected = arke_core::journal::Cursor {
        journal: 77,
        usn: 42,
    };
    let worker = std::thread::spawn(move || {
        // First connection receives v2 Hello; a v1 service cannot decode it and disconnects.
        let (mut first, _) = listener.accept().unwrap();
        let v2 = arke_indexd::proto::read_frame(&mut first).unwrap();
        assert_ne!(v2, V1_HELLO);
        drop(first);

        // Second connection falls back to exact v1 Hello, then asks for Cursor.
        let (mut second, _) = listener.accept().unwrap();
        let v1 = arke_indexd::proto::read_frame(&mut second).unwrap();
        assert_eq!(v1, V1_HELLO);
        arke_indexd::proto::write_frame(&mut second, &V1_HELLO).unwrap();
        let req = arke_indexd::proto::Request::decode(
            &arke_indexd::proto::read_frame(&mut second).unwrap(),
        )
        .unwrap();
        assert!(matches!(req, arke_indexd::proto::Request::Cursor { .. }));
        arke_indexd::proto::write_frame(
            &mut second,
            &arke_indexd::proto::Reply::Cursor(Some(expected)).encode(),
        )
        .unwrap();
    });
    let client = ServiceJournal::at(socket);
    assert_eq!(client.cursor(fixture.path()), Some(expected));
    worker.join().unwrap();
}
