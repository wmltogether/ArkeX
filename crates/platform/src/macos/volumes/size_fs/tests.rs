// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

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
        mount_point: if path.ends_with("remote") || path.ends_with("Image") {
            path.to_owned()
        } else {
            PathBuf::from("/")
        },
        local: !path.ends_with("remote"),
        removable: false,
        read_only: path.ends_with("readonly"),
    })
}

fn view(fs: &Arc<RecordingFs>) -> FolderSizeFs {
    FolderSizeFs {
        fs: Arc::clone(fs) as Arc<dyn Fs>,
        classify: classification,
        home: Some("/home".into()),
    }
}

#[test]
fn macos_size_view_rejects_local_and_remote_mounts_and_unknown_paths_before_traversal() {
    let fs = Arc::new(RecordingFs::default());
    for path in ["/", "/Volumes/Image", "/remote", "/unknown"] {
        fs.inner.insert_dir(path, Vec::new());
    }
    let view = view(&fs);
    for (path, error) in [
        ("/", None),
        ("/Volumes/Image", None),
        ("/remote", None),
        ("/unknown", Some(libc::EIO)),
    ] {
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
    for name in ["Image", "remote", "unknown"] {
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
    let _public_view = folder_size_fs(Arc::clone(&fs) as Arc<dyn Fs>);
    let view = FolderSizeFs {
        fs: Arc::clone(&fs) as Arc<dyn Fs>,
        home: None,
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

#[test]
fn properties_skip_media_libraries_and_cloud_roots_before_volume_queries() {
    let fs = Arc::new(RecordingFs::default());
    let mut guarded = view(&fs);
    guarded.classify = |_| panic!("excluded paths must not trigger volume probes");
    for path in [
        "/home/Library/Mobile Documents/com~apple~CloudDocs",
        "/home/Library/CloudStorage/Provider",
        "/home/Music/Music",
        "/Volumes/Media/Moved.PhotosLibrary/originals",
        "/home/Albums/Alternate.musiclibrary",
    ] {
        let path = Path::new(path);
        assert_eq!(
            guarded.read_dir(path).err().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(guarded.scan_sizes(path, &mut |_| unreachable!()).is_err());
    }
    assert!(fs.listings.lock().is_empty());
    assert!(fs.scans.lock().is_empty());
}

#[test]
fn properties_count_readable_siblings_and_mark_exclusions_partial() {
    let fs = Arc::new(RecordingFs::default());
    for path in [
        "/home/Library/Mobile Documents",
        "/home/Library/CloudStorage",
        "/home/Music/Music",
        "/home/Pictures/Local.photoslibrary",
        "/home/Music/Other.musiclibrary",
    ] {
        fs.inner.insert_dir(
            path,
            vec![Entry::new("skipped", EntryKind::File, 50, None, 0)],
        );
    }
    for path in [
        "/home/Pictures/Trips",
        "/home/Music/Demos",
        "/home/Library/CloudStorageBackup",
        "/home/Projects/Music",
    ] {
        fs.inner.insert_dir(
            path,
            vec![Entry::new(".hidden", EntryKind::File, 7, None, 0)],
        );
    }
    let space = dirsize::usage(
        &view(&fs),
        Path::new("/home"),
        0,
        &AtomicBool::new(false),
        &mut |_| {},
    )
    .unwrap();
    assert!(space.usage.partial);
    assert_eq!(
        (space.usage.bytes, space.usage.files, space.usage.folders),
        (28, 4, 8)
    );
    assert!(
        fs.listings
            .lock()
            .iter()
            .all(|path| !private_library(path, Some(Path::new("/home"))))
    );
}
