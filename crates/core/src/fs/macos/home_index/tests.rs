use std::io::Read as _;

use parking_lot::Mutex;

use super::*;
use crate::RealFs;

#[derive(Default)]
struct ProbeFs {
    calls: Mutex<Vec<&'static str>>,
    partial_listing: bool,
    lazy_listing: Mutex<Option<DirIter>>,
    tree_callback: Mutex<Option<WatchCallback>>,
}

impl Fs for ProbeFs {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        let lazy = self.lazy_listing.lock().take();
        if let Some(listing) = lazy {
            return Ok(listing);
        }
        let entries = RealFs.read_dir(path)?;
        if self.partial_listing {
            let denied = std::iter::once(Err(io::ErrorKind::PermissionDenied.into()));
            Ok(Box::new(denied.chain(entries)))
        } else {
            Ok(entries)
        }
    }

    fn stat(&self, path: &Path) -> io::Result<Entry> {
        RealFs.stat(path)
    }

    fn listed_name(&self, _path: &Path) -> Option<String> {
        self.calls.lock().push("listed_name");
        Some("stored-name.txt".to_owned())
    }

    fn folds_case(&self, _folder: &Path) -> bool {
        self.calls.lock().push("folds_case");
        true
    }

    fn watch(&self, _path: &Path, _on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn watch_tree(&self, _path: &Path, callback: WatchCallback) -> io::Result<Box<dyn Send>> {
        *self.tree_callback.lock() = Some(callback);
        Ok(Box::new(()))
    }

    fn read(&self, _path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
        self.calls.lock().push("read");
        Ok(format!("read {max_len}").into_bytes())
    }

    fn read_head(&self, _path: &Path, len: u64) -> io::Result<Vec<u8>> {
        self.calls.lock().push("read_head");
        Ok(format!("head {len}").into_bytes())
    }

    fn open(&self, _path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        self.calls.lock().push("open");
        Ok(Box::new(io::Cursor::new(b"random")))
    }

    fn open_sequential(&self, _path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        self.calls.lock().push("open_sequential");
        Ok(Box::new(io::Cursor::new(b"sequential")))
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        self.calls.lock().push("read_link");
        Ok(path.with_extension("target"))
    }
}

#[test]
fn unresolved_known_media_folders_keep_healthy_siblings_and_rebind_on_rebuild() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let music = home.join("Music");
    let target = home.join("redirected");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("child"), []).unwrap();
    std::fs::write(home.join("healthy"), []).unwrap();
    std::os::unix::fs::symlink("Music", &music).unwrap();
    let view = home_index_fs(Arc::new(RealFs), home.to_owned());
    assert!(
        view.read_dir(home)
            .unwrap()
            .any(|entry| entry.is_ok_and(|e| &*e.name == "healthy"))
    );
    assert!(view.stat(&music.join("child")).is_err());
    std::fs::remove_file(&music).unwrap();
    std::os::unix::fs::symlink(&target, &music).unwrap();
    assert!(
        view.read_dir(home)
            .unwrap()
            .any(|entry| entry.unwrap().name.as_ref() == "healthy")
    );
    assert!(view.read_dir(&target).unwrap().next().is_none());
    assert!(view.stat(&target.join("child")).is_err());
}

#[test]
fn known_media_folders_block_home_walk_marker_probes_and_watch_changes() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let backend = Arc::new(ProbeFs::default());
    let view = home_index_fs(Arc::clone(&backend) as Arc<dyn Fs>, home.to_owned());
    for name in ["Pictures", "Music"] {
        let folder = home.join(name);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(".noindex"), []).unwrap();
        std::fs::write(folder.join("child"), []).unwrap();
        let other = home.join("Other").join(name);
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("child"), []).unwrap();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let _watch = view
        .watch_tree(home, Box::new(move |event| tx.send(event).unwrap()))
        .unwrap();
    for name in ["Pictures", "Music"] {
        let folder = home.join(name);
        assert!(
            view.read_dir(home)
                .unwrap()
                .any(|e| e.unwrap().name.as_ref() == name)
        );
        assert!(view.stat(&folder).is_ok());
        assert!(view.read_dir(&folder).unwrap().next().is_none());
        assert!(view.stat(&folder.join("child")).is_err());
        assert!(view.watch_tree(&folder, Box::new(|_| {})).is_err());
        assert!(RealFs.read_dir(&folder).unwrap().next().is_some());
        let other = home.join("Other").join(name);
        assert!(view.stat(&other.join("child")).is_ok());
        assert!(view.read_dir(&other).unwrap().next().is_some());
        backend.tree_callback.lock().as_ref().unwrap()(WatchEvent::Changed(vec![
            folder.join("child"),
            folder.join(".noindex"),
            other.join("child"),
        ]));
        let WatchEvent::Changed(paths) = rx.try_recv().unwrap() else {
            panic!("expected sibling notification");
        };
        assert_eq!(paths, [other.join("child")]);
    }
}

#[test]
fn redirected_known_media_folders_also_hide_the_target_contents() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let target = home.join("redirected");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("child"), []).unwrap();
    std::os::unix::fs::symlink(&target, home.join("Music")).unwrap();
    let view = home_index_fs(Arc::new(RealFs), home.to_owned());
    assert!(view.stat(&target).is_ok());
    assert!(view.read_dir(&target).unwrap().next().is_none());
    assert!(view.stat(&target.join("child")).is_err());
}

#[test]
fn media_libraries_stay_visible_but_the_home_index_never_enters_them() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let backend = Arc::new(ProbeFs::default());
    let view = home_index_fs(Arc::clone(&backend) as Arc<dyn Fs>, home.to_owned());
    let (tx, rx) = std::sync::mpsc::channel();
    let _watch = view
        .watch_tree(home, Box::new(move |event| tx.send(event).unwrap()))
        .unwrap();
    for name in ["Moved/Album.photoslibrary", "Moved/Collection.musiclibrary"] {
        let package = home.join(name);
        std::fs::create_dir_all(&package).unwrap();
        let hidden = package.join("child");
        std::fs::write(&hidden, []).unwrap();
        let marker = package.join(".noindex");
        std::fs::write(&marker, []).unwrap();
        let mut siblings = view.read_dir(package.parent().unwrap()).unwrap();
        assert!(siblings.any(|e| e.unwrap().name.as_ref() == package.file_name().unwrap()));
        assert!(view.stat(&package).is_ok());
        assert!(view.read_dir(&package).unwrap().next().is_none());
        assert!(view.stat(&hidden).is_err());
        assert!(view.watch_tree(&package, Box::new(|_| {})).is_err());
        backend.tree_callback.lock().as_ref().unwrap()(WatchEvent::Changed(vec![
            hidden,
            marker,
            package.join("child.noindex"),
        ]));
        assert!(rx.try_recv().is_err());
        backend.tree_callback.lock().as_ref().unwrap()(WatchEvent::Changed(vec![package.clone()]));
        let WatchEvent::Changed(changes) = rx.try_recv().unwrap() else {
            panic!("package entry notification expected")
        };
        assert_eq!(changes, [package]);
    }
    let file = home.join("ordinary.musiclibrary");
    std::fs::write(&file, []).unwrap();
    assert!(!media_library_package(&file).unwrap());
    let link = home.join("link.photoslibrary");
    std::os::unix::fs::symlink(home.join("Moved/Album.photoslibrary"), &link).unwrap();
    assert!(!media_library_package(&link).unwrap());
    assert!(view.read_dir(&link).is_err());
    assert!(view.watch_tree(&link, Box::new(|_| {})).is_err());
    for name in [
        "Other/Pictures/ordinary",
        "Other/Music/Music",
        "Album.photoslibrary.backup",
    ] {
        let folder = home.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("visible"), []).unwrap();
        assert!(view.read_dir(&folder).unwrap().next().is_some());
    }
}

#[test]
fn home_scope_excludes_dot_components_parent_traversal_and_other_roots() {
    let home = Path::new("/Users/test");
    for (path, included) in [
        ("/Users/test", true),
        ("/Users/test/Documents/note.txt", true),
        ("/Users/test/.config/note.txt", false),
        ("/Users/test/.git/objects/object", false),
        ("/Users/test/Cache.noindex/note.txt", false),
        ("/Users/test/Cache.NOINDEX/note.txt", false),
        ("/Users/test/file.noindex", true),
        ("/Users/test/Documents/../Other", false),
        ("/Users/test-other/note.txt", false),
        ("relative/note.txt", false),
        ("mtp://phone/Internal/note.txt", false),
        ("smb://host/share/note.txt", false),
        ("sftp://host/note.txt", false),
        ("https://host/dav/note.txt", false),
    ] {
        assert_eq!(
            home_index_contains_lexically(home, Path::new(path)),
            included
        );
    }
}

#[test]
fn noindex_directories_are_excluded_without_changing_ordinary_filesystem_access() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    for directory in [
        "Build.noindex",
        "Upper.NOINDEX",
        "marked",
        "visible",
        "marker-directory/.noindex",
        "marker-link",
        "lookalike.noindex.backup",
    ] {
        std::fs::create_dir_all(home.join(directory)).unwrap();
        std::fs::write(home.join(directory).join("note.txt"), "fixture").unwrap();
    }
    std::fs::write(home.join("marked/.noindex"), "presence only").unwrap();
    std::fs::write(home.join("file.noindex"), "ordinary file").unwrap();
    let target = temp.path().join("outside-marker");
    std::fs::write(&target, "not followed").unwrap();
    std::os::unix::fs::symlink(target, home.join("marker-link/.noindex")).unwrap();
    let view = home_index_fs(Arc::new(RealFs), home.clone());
    let mut names: Vec<_> = view
        .read_dir(&home)
        .unwrap()
        .map(|entry| entry.unwrap().name.to_string())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "file.noindex",
            "lookalike.noindex.backup",
            "marker-directory",
            "marker-link",
            "visible"
        ]
    );
    for directory in ["Build.noindex", "Upper.NOINDEX", "marked"] {
        let path = home.join(directory);
        for rejected in [&path, &path.join("note.txt")] {
            assert_eq!(
                view.stat(rejected).unwrap_err().kind(),
                io::ErrorKind::NotFound
            );
        }
        assert!(!RealFs.stat(&path).unwrap().always_concealed());
        assert!(RealFs.read_dir(&path).unwrap().next().is_some());
    }
}

#[test]
fn marker_changes_reconcile_parents_and_keep_an_excluded_home_observable() {
    let home = tempfile::tempdir().unwrap();
    let marker = home.path().join(".noindex");
    std::fs::write(&marker, []).unwrap();
    let backend = Arc::new(ProbeFs::default());
    let view = home_index_fs(
        Arc::clone(&backend) as Arc<dyn Fs>,
        home.path().to_path_buf(),
    );
    assert_eq!(
        view.stat(home.path()).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let _watch = view
        .watch_tree(home.path(), Box::new(move |event| tx.send(event).unwrap()))
        .unwrap();
    backend.tree_callback.lock().as_ref().unwrap()(WatchEvent::Changed(vec![
        marker.clone(),
        home.path().join("Cache.noindex"),
        home.path().join("Cache.noindex/noisy-child"),
        home.path().join(".git/.noindex"),
    ]));
    let WatchEvent::Changed(paths) = rx.recv().unwrap() else {
        panic!("parent changes expected")
    };
    assert_eq!(paths, [home.path()]);
    std::fs::remove_file(&marker).unwrap();
    backend.tree_callback.lock().as_ref().unwrap()(WatchEvent::Changed(vec![marker]));
    assert!(matches!(rx.recv().unwrap(), WatchEvent::Changed(_)));
    assert!(view.stat(home.path()).is_ok());
}

#[test]
fn unreadable_marker_checks_remain_partial_and_preserve_visible_siblings() {
    use std::os::unix::fs::PermissionsExt as _;

    let home = tempfile::tempdir().unwrap();
    let locked = home.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(home.path().join("visible.txt"), "fixture").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let view = home_index_fs(Arc::new(RealFs), home.path().to_path_buf());
    let entries = view.read_dir(home.path()).unwrap().collect::<Vec<_>>();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(entries.iter().any(|entry| {
        entry
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied)
    }));
    assert!(entries.iter().any(|entry| {
        entry
            .as_ref()
            .is_ok_and(|entry| entry.name.as_ref() == "visible.txt")
    }));
}

#[test]
fn home_watch_drops_changes_below_the_same_walk_boundary() {
    let backend = Arc::new(ProbeFs::default());
    let view = home_index_fs(Arc::clone(&backend) as Arc<dyn Fs>, PathBuf::from("/"));
    let (send, receive) = std::sync::mpsc::channel();
    let _watch = view
        .watch_tree(
            Path::new("/"),
            Box::new(move |event| {
                send.send(event).unwrap();
            }),
        )
        .unwrap();
    backend.tree_callback.lock().as_ref().unwrap()(WatchEvent::Changed(vec![
        PathBuf::from("/dev/null"),
        PathBuf::from("/home-visible-note-does-not-exist"),
    ]));
    let WatchEvent::Changed(paths) = receive.recv().unwrap() else {
        panic!("path changes expected")
    };
    assert_eq!(paths, [PathBuf::from("/home-visible-note-does-not-exist")]);
}

#[test]
fn home_listing_preserves_per_entry_errors_and_visible_siblings() {
    let home = tempfile::tempdir().unwrap();
    for name in ["visible.txt", ".secret.txt"] {
        std::fs::write(home.path().join(name), "fixture").unwrap();
    }
    let backend = Arc::new(ProbeFs {
        partial_listing: true,
        ..ProbeFs::default()
    });
    let view = home_index_fs(backend, home.path().to_path_buf());
    let mut names = Vec::new();
    let mut failures = Vec::new();
    for entry in view.read_dir(home.path()).unwrap() {
        match entry {
            Ok(entry) => names.push(entry.name),
            Err(err) => failures.push(err.kind()),
        }
    }
    assert_eq!(
        names.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
        ["visible.txt"]
    );
    assert_eq!(failures, [io::ErrorKind::PermissionDenied]);
}

#[test]
fn home_read_methods_delegate_only_after_scope_validation() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let file = home.join("note.txt");
    let hidden = home.join(".secret.txt");
    let outside = root.path().join("outside.txt");
    for path in [&file, &hidden, &outside] {
        std::fs::write(path, "fixture").unwrap();
    }
    let backend = Arc::new(ProbeFs::default());
    let view = home_index_fs(Arc::clone(&backend) as Arc<dyn Fs>, home.clone());

    assert_eq!(view.listed_name(&file).as_deref(), Some("stored-name.txt"));
    assert!(view.folds_case(&home));
    assert_eq!(view.read(&file, 12).unwrap(), b"read 12");
    assert_eq!(view.read_head(&file, 3).unwrap(), b"head 3");
    for (mut reader, expected) in [
        (view.open(&file).unwrap(), &b"random"[..]),
        (view.open_sequential(&file).unwrap(), &b"sequential"[..]),
    ] {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, expected);
    }
    assert_eq!(
        view.read_link(&file).unwrap(),
        file.with_extension("target")
    );

    let calls = backend.calls.lock().clone();
    assert_eq!(
        calls,
        [
            "listed_name",
            "folds_case",
            "read",
            "read_head",
            "open",
            "open_sequential",
            "read_link"
        ]
    );
    for rejected in [&hidden, &outside] {
        assert_eq!(view.listed_name(rejected), None);
        assert!(!view.folds_case(rejected));
        for error in [
            view.read(rejected, 12).err(),
            view.read_head(rejected, 3).err(),
            view.open(rejected).err(),
            view.open_sequential(rejected).err(),
            view.read_link(rejected).err(),
        ] {
            assert_eq!(error.unwrap().kind(), io::ErrorKind::NotFound);
        }
    }
    assert_eq!(*backend.calls.lock(), calls);
}

#[test]
fn live_media_redirect_restricts_existing_watcher_workers_and_open_listing_before_rescan() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let target = home.join("ordinary");
    let healthy = home.join("sibling/note");
    std::fs::create_dir(&target).unwrap();
    std::fs::create_dir(home.join("sibling")).unwrap();
    std::fs::write(&healthy, []).unwrap();
    let old = target.join("old");
    std::fs::write(&old, []).unwrap();
    let backend = Arc::new(ProbeFs::default());
    let view = home_index_fs(Arc::clone(&backend) as Arc<dyn Fs>, home.to_owned());
    let pending = Mutex::new(view.read_dir(&target).unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    let observer = Arc::downgrade(&view);
    let _watch = view
        .watch_tree(
            home,
            Box::new(move |event| {
                if matches!(event, WatchEvent::Rescan) {
                    assert!(pending.lock().next().is_none());
                    assert!(observer.upgrade().unwrap().stat(&old).is_err());
                }
                tx.send(event).unwrap();
            }),
        )
        .unwrap();
    let music = home.join("Music");
    std::os::unix::fs::symlink(&target, &music).unwrap();
    let notify = backend.tree_callback.lock().take().unwrap();
    notify(WatchEvent::Changed(vec![music]));
    assert!(matches!(rx.try_recv().unwrap(), WatchEvent::Rescan));
    let child = target.join("child");
    std::fs::write(&child, []).unwrap();
    notify(WatchEvent::Changed(vec![child.clone(), healthy.clone()]));
    let WatchEvent::Changed(paths) = rx.try_recv().unwrap() else {
        panic!("expected sibling notification");
    };
    assert_eq!(paths, std::slice::from_ref(&healthy));
    assert!(view.stat(&child).is_err());
    assert!(view.read_dir(&target).unwrap().next().is_none());
    assert!(view.stat(&healthy).is_ok());
}

#[test]
fn live_media_redirect_blocks_journal_workers_without_a_local_watch() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let target = home.join("ordinary");
    let child = target.join("child");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(&child, []).unwrap();
    let view = home_index_fs(Arc::new(RealFs), home.to_owned());
    assert!(view.stat(&child).is_ok());
    std::os::unix::fs::symlink(&target, home.join("Pictures")).unwrap();
    assert!(view.stat(&child).is_err());
    assert!(view.read_dir(&target).unwrap().next().is_none());
    std::fs::remove_file(home.join("Pictures")).unwrap();
    assert!(view.read_dir(&target).unwrap().next().is_some());
}

#[test]
fn pending_listing_without_watch_stops_before_the_next_private_read() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let target = home.join("ordinary");
    let child = target.join("child");
    std::fs::create_dir_all(&child).unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&reads);
    let backend = Arc::new(ProbeFs::default());
    *backend.lazy_listing.lock() = Some(Box::new(std::iter::once_with(move || {
        counter.fetch_add(1, Ordering::Relaxed);
        RealFs.stat(&child)
    })));
    let view = home_index_fs(backend, home.to_owned());
    let mut listing = view.read_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, home.join("Pictures")).unwrap();
    let result = listing.next();
    assert_eq!(reads.load(Ordering::Relaxed), 0);
    assert!(result.is_none());
}

#[test]
fn pending_listing_without_watch_drops_a_result_that_became_private_during_next() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let target = home.join("ordinary");
    let child = target.join("child");
    std::fs::create_dir_all(&child).unwrap();
    let entry = RealFs.stat(&child).unwrap();
    let music = home.join("Music");
    let backend = Arc::new(ProbeFs::default());
    let redirect = target.clone();
    *backend.lazy_listing.lock() = Some(Box::new(std::iter::once_with(move || {
        std::os::unix::fs::symlink(redirect, music)?;
        Ok(entry)
    })));
    let view = home_index_fs(backend, home.to_owned());
    let mut listing = view.read_dir(&target).unwrap();
    assert!(listing.next().is_none());
}

#[test]
fn pending_listing_keeps_all_healthy_siblings_during_a_redirect_callback() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let healthy = home.join("healthy");
    let target = home.join("ordinary");
    let music = home.join("Music");
    std::fs::create_dir_all(healthy.join("first")).unwrap();
    std::fs::write(healthy.join("second"), []).unwrap();
    std::fs::create_dir(&target).unwrap();
    let first = RealFs.stat(&healthy.join("first")).unwrap();
    let second = RealFs.stat(&healthy.join("second")).unwrap();
    let backend = Arc::new(ProbeFs::default());
    let view = home_index_fs(Arc::clone(&backend) as Arc<dyn Fs>, home.to_owned());
    let _watch = view
        .watch_tree(
            home,
            Box::new(|event| {
                assert!(matches!(event, WatchEvent::Rescan));
            }),
        )
        .unwrap();
    let notify = backend.tree_callback.lock().take().unwrap();
    let pending = std::iter::once_with(move || {
        std::os::unix::fs::symlink(target, &music)?;
        notify(WatchEvent::Changed(vec![music]));
        Ok(first)
    });
    *backend.lazy_listing.lock() = Some(Box::new(pending.chain([Ok(second)])));
    let names: Vec<_> = view
        .read_dir(&healthy)
        .unwrap()
        .map(|e| e.unwrap().name.to_string())
        .collect();
    assert_eq!(names, ["first", "second"]);
}

#[test]
fn pending_listing_reports_unverifiable_scope_once_instead_of_a_complete_empty_listing() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let target = home.join("ordinary");
    let pending = home.join("pending");
    let music = home.join("Music");
    std::fs::create_dir(&target).unwrap();
    std::fs::create_dir_all(pending.join("child")).unwrap();
    let backend = Arc::new(ProbeFs::default());
    let view = home_index_fs(Arc::clone(&backend) as Arc<dyn Fs>, home.to_owned());
    let _watch = view.watch_tree(home, Box::new(|_| {})).unwrap();
    let mut listing = view.read_dir(&pending).unwrap();
    std::fs::rename(&pending, home.join("old")).unwrap();
    std::os::unix::fs::symlink("pending", &pending).unwrap();
    std::os::unix::fs::symlink(&target, &music).unwrap();
    let notify = backend.tree_callback.lock().take().unwrap();
    notify(WatchEvent::Changed(vec![music]));
    assert!(matches!(listing.next(), Some(Err(_))));
    assert!(listing.next().is_none());
}

#[test]
fn pending_listing_cannot_use_a_replacement_directory_to_authorize_the_old_iterator() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    assert_replaced_listing_stops(home, &home.join("moved"), Some(home.join("Pictures")));
}

#[test]
fn pending_listing_stops_after_a_move_into_an_existing_unchanged_music_folder() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    std::fs::create_dir(home.join("Music")).unwrap();
    assert_replaced_listing_stops(home, &home.join("Music/ordinary"), None);
}

fn assert_replaced_listing_stops(home: &Path, moved: &Path, redirect: Option<PathBuf>) {
    let target = home.join("ordinary");
    std::fs::create_dir_all(target.join("child")).unwrap();
    let backend = Arc::new(ProbeFs::default());
    let (tx, rx) = std::sync::mpsc::channel();
    let child = moved.join("child");
    *backend.lazy_listing.lock() = Some(Box::new(std::iter::once_with(move || {
        tx.send(()).unwrap();
        RealFs.stat(&child)
    })));
    let view = home_index_fs(backend, home.to_owned());
    let mut listing = view.read_dir(&target).unwrap();
    std::fs::rename(&target, moved).unwrap();
    std::fs::create_dir(&target).unwrap();
    if let Some(link) = redirect {
        std::os::unix::fs::symlink(moved, link).unwrap();
    }
    let result = listing.next();
    assert!(rx.try_recv().is_err());
    assert!(matches!(result, Some(Err(_))));
    assert!(listing.next().is_none());
}
