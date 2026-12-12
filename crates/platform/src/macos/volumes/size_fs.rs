//! Bound macOS Properties walks before entering mounted volumes or private libraries.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::Entry;
use arke_core::fs::{ChangeCallback, DirIter, Fs, ReadSeek, SizeItem, WatchCallback};

use super::{VolumeInfo, volume_info};

/// Rejects mount roots and unclassified native paths before reading their children.
/// Constructing the view performs no I/O; each traversal checks its own mounted filesystem.
pub fn folder_size_fs(fs: Arc<dyn Fs>) -> Arc<dyn Fs> {
    Arc::new(FolderSizeFs {
        fs,
        classify: volume_info,
        home: crate::paths::home_dir(),
    })
}

struct FolderSizeFs {
    fs: Arc<dyn Fs>,
    classify: fn(&Path) -> io::Result<VolumeInfo>,
    home: Option<PathBuf>,
}

fn library_package(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        ext.eq_ignore_ascii_case("photoslibrary") || ext.eq_ignore_ascii_case("musiclibrary")
    })
}

fn private_library(path: &Path, home: Option<&Path>) -> bool {
    if path.ancestors().any(library_package) {
        return true;
    }
    let Some(relative) = home.and_then(|root| path.strip_prefix(root).ok()) else {
        return false;
    };
    [
        "Library/Mobile Documents",
        "Library/CloudStorage",
        "Music/Music",
    ]
    .iter()
    .any(|prefix| relative.starts_with(prefix))
}

impl FolderSizeFs {
    fn require_folder(&self, path: &Path) -> io::Result<()> {
        if arke_core::remote::is_remote(path) {
            return Ok(());
        }
        if private_library(path, self.home.as_deref()) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if (self.classify)(path)?.mount_point == path {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "volume roots use capacity instead of a recursive size",
            ));
        }
        Ok(())
    }
}

impl Fs for FolderSizeFs {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        self.require_folder(path)?;
        let entries = self.fs.read_dir(path)?;
        if arke_core::remote::is_remote(path) {
            return Ok(entries);
        }
        let parent = path.to_owned();
        let home = self.home.clone();
        Ok(Box::new(entries.map(move |entry| {
            let entry = entry?;
            if entry.is_dir_like() && private_library(&parent.join(&*entry.name), home.as_deref()) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            Ok(entry)
        })))
    }

    fn scan_sizes(&self, path: &Path, each: &mut dyn FnMut(SizeItem)) -> io::Result<()> {
        self.require_folder(path)?;
        self.fs.scan_sizes(path, each)
    }

    fn stat(&self, path: &Path) -> io::Result<Entry> {
        self.fs.stat(path)
    }

    fn listed_name(&self, path: &Path) -> Option<String> {
        self.fs.listed_name(path)
    }

    fn folds_case(&self, path: &Path) -> bool {
        self.fs.folds_case(path)
    }

    fn watch(&self, path: &Path, callback: WatchCallback) -> io::Result<Box<dyn Send>> {
        self.fs.watch(path, callback)
    }

    fn watch_changes(&self, path: &Path, callback: ChangeCallback) -> io::Result<Box<dyn Send>> {
        self.fs.watch_changes(path, callback)
    }

    fn watch_tree(&self, path: &Path, callback: WatchCallback) -> io::Result<Box<dyn Send>> {
        self.fs.watch_tree(path, callback)
    }

    fn watch_discovers_subtrees(&self) -> bool {
        self.fs.watch_discovers_subtrees()
    }

    fn read(&self, path: &Path, maximum: u64) -> io::Result<Vec<u8>> {
        self.fs.read(path, maximum)
    }

    fn read_head(&self, path: &Path, length: u64) -> io::Result<Vec<u8>> {
        self.fs.read_head(path, length)
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        self.fs.open(path)
    }

    fn open_sequential(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        self.fs.open_sequential(path)
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        self.fs.read_link(path)
    }
}

#[cfg(test)]
mod tests;
