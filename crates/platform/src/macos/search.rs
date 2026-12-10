use std::ffi::CString;
use std::io;
use std::os::macos::fs::MetadataExt as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use arke_core::Entry;
use arke_core::Fs;
use arke_core::fs::{DirIter, WatchCallback, WatchEvent};

const FINDER_INVISIBLE: u16 = 0x4000;

/// The filesystem view for This Mac. Other searches keep using the original filesystem.
pub fn home_index_fs(fs: Arc<dyn Fs>, home: PathBuf) -> Arc<dyn Fs> {
    Arc::new(HomeIndexFs { fs, home })
}

struct HomeIndexFs {
    fs: Arc<dyn Fs>,
    home: PathBuf,
}

/// Whether a path is lexically inside the home index's scope. Reads no file metadata.
pub fn home_index_includes_path(home: &Path, path: &Path) -> bool {
    path.strip_prefix(home).is_ok_and(|rest| {
        rest.components().all(
            |part| matches!(part, Component::Normal(name) if !name.as_bytes().starts_with(b".")),
        )
    })
}

impl Fs for HomeIndexFs {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        self.stat(path)?;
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
        if !home_index_includes_path(&self.home, path) {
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

    fn watch(&self, path: &Path, callback: WatchCallback) -> io::Result<Box<dyn Send>> {
        self.fs.watch(path, callback)
    }

    fn watch_tree(&self, path: &Path, callback: WatchCallback) -> io::Result<Box<dyn Send>> {
        let home = self.home.clone();
        self.fs.watch_tree(
            path,
            Box::new(move |event| match event {
                WatchEvent::Changed(mut paths) => {
                    paths.retain(|path| home_index_includes_path(&home, path));
                    if !paths.is_empty() {
                        callback(WatchEvent::Changed(paths));
                    }
                }
                WatchEvent::Rescan => callback(WatchEvent::Rescan),
            }),
        )
    }

    fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
        self.stat(path)?;
        self.fs.read(path, max_len)
    }

    fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>> {
        self.stat(path)?;
        self.fs.read_head(path, len)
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
mod tests {
    use super::*;

    #[test]
    fn home_view_skips_dot_names_hidden_flags_finder_info_and_symlink_contents() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let home = root.join("home");
        let outside = root.join("outside");
        std::fs::create_dir_all(home.join(".private")).unwrap();
        std::fs::create_dir_all(home.join("HiddenFolder")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        for path in [
            home.join("visible"),
            home.join(".secret"),
            home.join(".private/note"),
            home.join("HiddenFolder/note"),
            home.join("finder-hidden"),
            outside.join("note"),
        ] {
            std::fs::write(path, "fixture").unwrap();
        }
        std::os::unix::fs::symlink(&outside, home.join("linked")).unwrap();
        assert!(
            std::process::Command::new("/usr/bin/chflags")
                .arg("hidden")
                .arg(home.join("HiddenFolder"))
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
                .arg(home.join("finder-hidden"))
                .status()
                .unwrap()
                .success()
        );
        let fs = home_index_fs(Arc::new(arke_core::RealFs), home.clone());
        let mut names: Vec<_> = fs
            .read_dir(&home)
            .unwrap()
            .map(|entry| entry.unwrap().name)
            .collect();
        names.sort_unstable();
        assert_eq!(
            names.iter().map(|name| name.as_ref()).collect::<Vec<_>>(),
            ["linked", "visible"]
        );
        for path in [
            ".private/note",
            "HiddenFolder/note",
            "finder-hidden",
            "linked/note",
        ] {
            assert_eq!(
                fs.stat(&home.join(path)).unwrap_err().kind(),
                io::ErrorKind::NotFound
            );
        }
    }
}
