//! The filtered filesystem view shared by macOS home indexing consumers.

use std::ffi::CString;
use std::io;
use std::os::macos::fs::MetadataExt as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};

use crate::Entry;
use crate::fs::boundary::Boundary;
use crate::fs::{DirIter, Fs, ReadSeek, WatchCallback, WatchEvent};

const FINDER_INVISIBLE: u16 = 0x4000;

/// The filesystem view for This Mac. Other searches keep using the original filesystem.
/// Construction performs no I/O; its walk boundary is initialized by the first filesystem call.
pub fn home_index_fs(fs: Arc<dyn Fs>, home: PathBuf) -> Arc<dyn Fs> {
    Arc::new(HomeIndexFs {
        fs,
        home,
        boundary: Arc::new(OnceLock::new()),
    })
}

struct HomeIndexFs {
    fs: Arc<dyn Fs>,
    home: PathBuf,
    boundary: Arc<OnceLock<Boundary>>,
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
    fn boundary(&self) -> &Boundary {
        self.boundary
            .get_or_init(|| Boundary::of(std::slice::from_ref(&self.home)))
    }

    fn scoped_callback(&self, callback: WatchCallback) -> WatchCallback {
        let home = self.home.clone();
        let boundary = Arc::clone(&self.boundary);
        Box::new(move |event| match event {
            WatchEvent::Changed(mut paths) => {
                let boundary = boundary.get_or_init(|| Boundary::of(std::slice::from_ref(&home)));
                paths.retain(|path| within_walk(&home, boundary, path));
                if !paths.is_empty() {
                    callback(WatchEvent::Changed(paths));
                }
            }
            WatchEvent::Rescan => callback(WatchEvent::Rescan),
            WatchEvent::Partial => callback(WatchEvent::Partial),
        })
    }

    fn validate_watch_root(&self, path: &Path) -> io::Result<()> {
        self.stat(path)?;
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
        )
    })
}

impl Fs for HomeIndexFs {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        self.stat(path)?;
        if self.boundary().stops(path) {
            return Ok(Box::new(std::iter::empty()));
        }
        let dir = path.to_path_buf();
        Ok(Box::new(self.fs.read_dir(path)?.filter_map(move |item| {
            let entry = match item {
                Ok(entry) => entry,
                Err(err) => return Some(Err(err)),
            };
            if entry.name.starts_with('.') || entry.is_hidden() {
                return None;
            }
            match visible(&dir.join(&*entry.name), true) {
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
        let ancestors: Vec<_> = path.ancestors().take_while(|p| *p != self.home).collect();
        for part in ancestors.into_iter().rev() {
            if !visible(part, part == path)? {
                return Err(io::ErrorKind::NotFound.into());
            }
        }
        self.fs.stat(path)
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

fn visible(path: &Path, allow_symlink: bool) -> io::Result<bool> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.st_flags() & libc::UF_HIDDEN != 0
        || (!allow_symlink && metadata.file_type().is_symlink())
    {
        return Ok(false);
    }
    let name = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let mut finder_info = [0; 32];
    // SAFETY: The name is NUL-terminated and the buffer is writable for the supplied length.
    let len = unsafe {
        libc::getxattr(
            name.as_ptr(),
            c"com.apple.FinderInfo".as_ptr(),
            finder_info.as_mut_ptr().cast(),
            finder_info.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if len < 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENOATTR | libc::ENOTSUP) => Ok(true),
            _ => Err(error),
        };
    }
    Ok(len < 10 || u16::from_be_bytes([finder_info[8], finder_info[9]]) & FINDER_INVISIBLE == 0)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod service_tests;
