//! The filtered filesystem view shared by macOS home indexing consumers.

use std::collections::HashSet;
use std::io;
use std::os::macos::fs::MetadataExt as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};

use crate::fs::boundary::Boundary;
use crate::fs::{DirIter, Fs, ReadSeek, WatchCallback, WatchEvent};
use crate::{Entry, EntryKind};

/// The filesystem view for This Mac. Other searches keep using the original filesystem.
/// Construction performs no I/O; its walk boundary is initialized by the first filesystem call.
pub fn home_index_fs(fs: Arc<dyn Fs>, home: PathBuf) -> Arc<dyn Fs> {
    Arc::new(HomeIndexFs {
        fs,
        home,
        boundary: OnceLock::new(),
    })
}

struct HomeIndexFs {
    fs: Arc<dyn Fs>,
    home: PathBuf,
    boundary: OnceLock<Arc<Boundary>>,
}

fn within_walk(home: &Path, boundary: &Boundary, path: &Path) -> bool {
    home_index_contains_lexically(home, path)
        && path
            .ancestors()
            .skip(1)
            .take_while(|part| *part != home)
            .all(|part| !boundary.stops(part))
}

impl HomeIndexFs {
    fn boundary(&self) -> &Arc<Boundary> {
        self.boundary
            .get_or_init(|| Arc::new(Boundary::of(std::slice::from_ref(&self.home))))
    }

    fn scoped_callback(&self, callback: WatchCallback) -> WatchCallback {
        let home = self.home.clone();
        let boundary = Arc::clone(self.boundary());
        Box::new(move |event| match event {
            WatchEvent::Changed(paths) => {
                let mut seen = HashSet::new();
                let paths: Vec<_> = paths
                    .into_iter()
                    .filter_map(|path| {
                        let marker = path
                            .file_name()
                            .is_some_and(|name| name.as_bytes().eq_ignore_ascii_case(b".noindex"));
                        let scope = if marker || (path != home && has_noindex_suffix(&path)) {
                            path.parent()?.to_path_buf()
                        } else {
                            path
                        };
                        (within_walk(&home, &boundary, &scope) && seen.insert(scope.clone()))
                            .then_some(scope)
                    })
                    .collect();
                if !paths.is_empty() {
                    callback(WatchEvent::Changed(paths));
                }
            }
            WatchEvent::Rescan => callback(WatchEvent::Rescan),
            WatchEvent::Partial => callback(WatchEvent::Partial),
        })
    }

    fn validate_watch_root(&self, path: &Path) -> io::Result<()> {
        // Keep observing the home root so removing its marker can re-enable indexing.
        if path == self.home {
            self.fs.stat(path)?;
        } else {
            self.stat(path)?;
        }
        if self.boundary().stops(path) {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(())
    }
}

/// Whether a path is lexically inside the home index's scope. Reads no file metadata.
pub fn home_index_contains_lexically(home: &Path, path: &Path) -> bool {
    path.strip_prefix(home).is_ok_and(|rest| {
        rest.components().all(
            |part| matches!(part, Component::Normal(name) if !name.as_bytes().starts_with(b".")),
        ) && path
            .ancestors()
            .skip(1)
            .take_while(|part| *part != home)
            .all(|part| !has_noindex_suffix(part))
    })
}

impl Fs for HomeIndexFs {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        self.stat(path)?;
        if self.boundary().stops(path) {
            return Ok(Box::new(std::iter::empty()));
        }
        let dir = path.to_path_buf();
        let boundary = Arc::clone(self.boundary());
        Ok(Box::new(self.fs.read_dir(path)?.filter_map(move |item| {
            let entry = match item {
                Ok(entry) => entry,
                Err(err) => return Some(Err(err)),
            };
            if entry.name.starts_with('.') || entry.has_hidden_attribute() {
                return None;
            }
            let visibility = if entry.finder_visibility_known {
                if entry.kind == EntryKind::Dir {
                    excluded_directory(&dir.join(&*entry.name), &entry, &boundary)
                        .map(|excluded| !excluded)
                } else {
                    Ok(true)
                }
            } else {
                visible(&dir.join(&*entry.name), true, &boundary)
            };
            match visibility {
                Ok(true) => Some(Ok(entry)),
                Ok(false) => None,
                Err(err) if err.kind() == io::ErrorKind::NotFound => None,
                Err(err) => Some(Err(err)),
            }
        })))
    }

    fn stat(&self, path: &Path) -> io::Result<Entry> {
        if !within_walk(&self.home, self.boundary(), path) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let root = self.fs.stat(&self.home)?;
        if excluded_directory(&self.home, &root, self.boundary())? {
            return Err(io::ErrorKind::NotFound.into());
        }
        let ancestors: Vec<_> = path.ancestors().take_while(|p| *p != self.home).collect();
        for part in ancestors.into_iter().rev() {
            if !visible(part, part == path, self.boundary())? {
                return Err(io::ErrorKind::NotFound.into());
            }
        }
        if path == self.home {
            Ok(root)
        } else {
            self.fs.stat(path)
        }
    }

    fn listed_name(&self, path: &Path) -> Option<String> {
        self.stat(path).ok()?;
        self.fs.listed_name(path)
    }

    fn folds_case(&self, folder: &Path) -> bool {
        self.stat(folder).is_ok() && self.fs.folds_case(folder)
    }

    fn watch(&self, path: &Path, callback: WatchCallback) -> io::Result<Box<dyn Send>> {
        self.validate_watch_root(path)?;
        self.fs.watch(path, self.scoped_callback(callback))
    }

    fn watch_tree(&self, path: &Path, callback: WatchCallback) -> io::Result<Box<dyn Send>> {
        self.validate_watch_root(path)?;
        self.fs.watch_tree(path, self.scoped_callback(callback))
    }

    fn watch_discovers_subtrees(&self) -> bool {
        true
    }

    fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
        self.stat(path)?;
        self.fs.read(path, max_len)
    }

    fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>> {
        self.stat(path)?;
        self.fs.read_head(path, len)
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        self.stat(path)?;
        self.fs.open(path)
    }

    fn open_sequential(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        self.stat(path)?;
        self.fs.open_sequential(path)
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        self.stat(path)?;
        self.fs.read_link(path)
    }
}

fn visible(path: &Path, allow_symlink: bool, boundary: &Boundary) -> io::Result<bool> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.st_flags() & libc::UF_HIDDEN != 0
        || (!allow_symlink && metadata.file_type().is_symlink())
    {
        return Ok(false);
    }
    let entry = Entry::from_metadata("", &metadata, || path.to_path_buf());
    if excluded_directory(path, &entry, boundary)? {
        return Ok(false);
    }
    crate::entry::macos::finder_hidden(path).map(|hidden| !hidden)
}

/// Skip directories whose name opts them out of indexing.
pub fn has_noindex_suffix(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        let name = name.as_bytes();
        let suffix = b".noindex";
        name.len() >= suffix.len() && name[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
    })
}

fn excluded_directory(path: &Path, entry: &Entry, boundary: &Boundary) -> io::Result<bool> {
    if entry.kind != EntryKind::Dir {
        return Ok(false);
    }
    if has_noindex_suffix(path) {
        return Ok(true);
    }
    if entry.is_cloud_placeholder() || boundary.stops(path) {
        return Ok(false);
    }
    has_noindex_marker(path)
}

/// Check only after ruling out placeholders and mount boundaries.
pub fn has_noindex_marker(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path.join(".noindex")) {
        Ok(marker) => Ok(marker.is_file()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod service_tests;
