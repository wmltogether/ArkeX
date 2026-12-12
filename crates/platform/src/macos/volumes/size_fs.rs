//! Filesystem view used only by automatic macOS folder-size walks.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::Entry;
use arke_core::fs::{ChangeCallback, DirIter, Fs, ReadSeek, SizeItem, WatchCallback};

use super::{VolumeInfo, volume_info};

/// A metadata-only traversal view that refuses non-local or unclassified directories.
/// Constructing the view performs no I/O; each traversal checks its own mounted filesystem.
pub fn local_size_fs(fs: Arc<dyn Fs>) -> Arc<dyn Fs> {
    Arc::new(LocalSizeFs {
        fs,
        classify: volume_info,
    })
}

struct LocalSizeFs {
    fs: Arc<dyn Fs>,
    classify: fn(&Path) -> io::Result<VolumeInfo>,
}

impl LocalSizeFs {
    fn require_local(&self, path: &Path) -> io::Result<()> {
        if (self.classify)(path)?.local {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "automatic folder sizes only traverse local filesystems",
            ))
        }
    }
}

impl Fs for LocalSizeFs {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        self.require_local(path)?;
        self.fs.read_dir(path)
    }

    fn scan_sizes(&self, path: &Path, each: &mut dyn FnMut(SizeItem)) -> io::Result<()> {
        self.require_local(path)?;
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
