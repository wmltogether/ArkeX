use std::io::Read as _;

use parking_lot::Mutex;

use super::*;
use crate::RealFs;

#[derive(Default)]
struct ProbeFs {
    calls: Mutex<Vec<&'static str>>,
    partial_listing: bool,
    tree_callback: Mutex<Option<WatchCallback>>,
}

impl Fs for ProbeFs {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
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
fn home_scope_excludes_dot_components_parent_traversal_and_other_roots() {
    let home = Path::new("/Users/test");
    for (path, included) in [
        ("/Users/test", true),
        ("/Users/test/Documents/note.txt", true),
        ("/Users/test/.config/note.txt", false),
        ("/Users/test/Documents/../Other", false),
        ("/Users/test-other/note.txt", false),
        ("relative/note.txt", false),
    ] {
        assert_eq!(
            home_index_contains_lexically(home, Path::new(path)),
            included
        );
    }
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
