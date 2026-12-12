use std::sync::atomic::AtomicBool;

use arke_core::fake::FakeFs;
use arke_core::{EntryKind, dirsize};
use parking_lot::Mutex;

use super::*;

#[derive(Default)]
struct RecordingFs {
    inner: FakeFs,
    listings: Mutex<Vec<PathBuf>>,
    scans: Mutex<Vec<PathBuf>>,
}

impl Fs for RecordingFs {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        self.listings.lock().push(path.to_path_buf());
        self.inner.read_dir(path)
    }

    fn scan_sizes(&self, path: &Path, each: &mut dyn FnMut(SizeItem)) -> io::Result<()> {
        self.scans.lock().push(path.to_path_buf());
        self.inner.scan_sizes(path, each)
    }

    fn stat(&self, path: &Path) -> io::Result<Entry> {
        self.inner.stat(path)
    }

    fn watch(&self, path: &Path, callback: WatchCallback) -> io::Result<Box<dyn Send>> {
        self.inner.watch(path, callback)
    }

    fn read(&self, path: &Path, maximum: u64) -> io::Result<Vec<u8>> {
        self.inner.read(path, maximum)
    }

    fn read_head(&self, path: &Path, length: u64) -> io::Result<Vec<u8>> {
        self.inner.read_head(path, length)
    }
}

fn classification(path: &Path) -> io::Result<VolumeInfo> {
    if path.ends_with("unknown") {
        return Err(io::Error::from_raw_os_error(libc::EIO));
    }
    Ok(VolumeInfo {
        mount_point: path.to_path_buf(),
        local: !path.ends_with("remote"),
        removable: false,
        read_only: path.ends_with("readonly"),
    })
}

fn view(fs: &Arc<RecordingFs>) -> LocalSizeFs {
    LocalSizeFs {
        fs: Arc::clone(fs) as Arc<dyn Fs>,
        classify: classification,
    }
}

#[test]
fn macos_size_view_rejects_remote_and_unknown_before_any_underlying_traversal() {
    let fs = Arc::new(RecordingFs::default());
    for path in ["/remote", "/unknown"] {
        fs.inner.insert_dir(path, Vec::new());
    }
    let view = view(&fs);
    for (path, error) in [("/remote", None), ("/unknown", Some(libc::EIO))] {
        let path = Path::new(path);
        let listing = view.read_dir(path).err().expect("refused listing");
        let scan = view
            .scan_sizes(path, &mut |_| {
                panic!("refused directory must not emit sizes")
            })
            .unwrap_err();
        assert_eq!(listing.raw_os_error(), error);
        assert_eq!(scan.raw_os_error(), error);
        if error.is_none() {
            assert_eq!(listing.kind(), io::ErrorKind::Unsupported);
            assert_eq!(scan.kind(), io::ErrorKind::Unsupported);
        }
        assert!(dirsize::dir_size(&view, path, &AtomicBool::new(false)).is_none());
    }
    assert!(fs.listings.lock().is_empty());
    assert!(fs.scans.lock().is_empty());
    assert_eq!(fs.inner.read_dir_calls(), 0);
}

#[test]
fn macos_size_view_marks_nested_remote_and_unknown_directories_partial() {
    let fs = Arc::new(RecordingFs::default());
    fs.inner.insert_dir(
        "/local",
        vec![Entry::new("local-file", EntryKind::File, 25, None, 0)],
    );
    for name in ["remote", "unknown"] {
        fs.inner.insert_dir(
            format!("/local/{name}"),
            vec![Entry::new("unvisited-file", EntryKind::File, 50, None, 0)],
        );
    }
    let size = dirsize::dir_size(&view(&fs), Path::new("/local"), &AtomicBool::new(false)).unwrap();
    assert_eq!((size.bytes, size.files, size.partial), (25, 1, true));
    assert_eq!(*fs.scans.lock(), [Path::new("/local")]);
    assert_eq!(fs.inner.read_dir_calls(), 1);
}

#[test]
fn macos_size_view_allows_readonly_local_metadata_and_delegates_other_operations() {
    let fs = Arc::new(RecordingFs::default());
    fs.inner.insert_dir(
        "/readonly",
        vec![Entry::new("file", EntryKind::File, 75, None, 0)],
    );
    fs.inner.set_content("/readonly/file", b"fixture".to_vec());
    let view = view(&fs);
    let entries: Vec<_> = view
        .read_dir(Path::new("/readonly"))
        .unwrap()
        .collect::<io::Result<_>>()
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].size, 75);
    let size = dirsize::dir_size(&view, Path::new("/readonly"), &AtomicBool::new(false)).unwrap();
    assert_eq!((size.bytes, size.files, size.partial), (75, 1, false));
    assert_eq!(view.stat(Path::new("/readonly/file")).unwrap().size, 75);
    assert_eq!(
        view.read(Path::new("/readonly/file"), 20).unwrap(),
        b"fixture"
    );
    assert_eq!(fs.inner.read_dir_calls(), 2);
}

#[test]
fn macos_size_view_construction_and_nontraversal_operations_do_not_classify() {
    let fs = Arc::new(RecordingFs::default());
    fs.inner.insert_dir(
        "/remote",
        vec![Entry::new("file", EntryKind::File, 50, None, 0)],
    );
    fs.inner.set_content("/remote/file", b"fixture".to_vec());
    let _public_view = local_size_fs(Arc::clone(&fs) as Arc<dyn Fs>);
    let view = LocalSizeFs {
        fs: Arc::clone(&fs) as Arc<dyn Fs>,
        classify: |_| panic!("non-traversal operations must not classify a volume"),
    };
    assert_eq!(view.stat(Path::new("/remote/file")).unwrap().size, 50);
    assert_eq!(
        view.read_head(Path::new("/remote/file"), 3).unwrap(),
        b"fix"
    );
    assert!(fs.listings.lock().is_empty());
    assert!(fs.scans.lock().is_empty());
    assert_eq!(fs.inner.read_dir_calls(), 0);
}
