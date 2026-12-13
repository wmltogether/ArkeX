//! Native metadata projected into the entry and index attribute encoding.

use std::collections::HashMap;
use std::ffi::{CStr, CString, OsStr};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};

pub(super) fn is_hidden(entry: &super::Entry) -> bool {
    entry.always_concealed() || super::posix::is_hidden(entry)
}

pub(crate) fn is_system_component(name: &str) -> bool {
    super::is_macos_metadata(name)
        || matches!(name, ".file" | ".vol" | ".Spotlight-V100" | ".fseventsd")
}

pub(crate) fn has_system_component(path: &Path) -> bool {
    path.components()
        .any(|part| part.as_os_str().to_str().is_some_and(is_system_component))
}

/// Per-operation classifications: only positively identified system locations are excluded.
#[derive(Default)]
pub(crate) struct SystemPaths {
    locations: HashMap<PathBuf, bool>,
}

impl SystemPaths {
    pub(crate) fn project(&mut self, mut entry: super::Entry, path: &Path) -> super::Entry {
        entry.system_path_hidden = self.contains(path);
        entry
    }
    pub(crate) fn clear(&mut self) {
        self.locations.clear();
    }

    pub(crate) fn contains(&mut self, path: &Path) -> bool {
        if !has_system_component(path) {
            return false;
        }
        // Resolve parent traversal with filesystem semantics, without following the final link.
        let normalized;
        let path = if path.components().any(|part| part == Component::ParentDir) {
            let resolved = match path.file_name() {
                Some(name) => path
                    .parent()
                    .and_then(|parent| parent.canonicalize().ok())
                    .map(|parent| parent.join(name)),
                None => path.canonicalize().ok(),
            };
            let Some(resolved) = resolved else {
                return false;
            };
            normalized = resolved;
            &normalized
        } else {
            path
        };
        path.ancestors().any(|entry| {
            let Some(name) = entry.file_name().and_then(OsStr::to_str) else {
                return false;
            };
            if super::is_macos_metadata(name) {
                return true;
            }
            if !is_system_component(name) {
                return false;
            }
            *self
                .locations
                .entry(entry.to_path_buf())
                .or_insert_with(|| {
                    let parent = entry
                        .parent()
                        .filter(|parent| !parent.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."));
                    match name {
                        ".file" | ".vol" => {
                            parent == Path::new("/") || same_directory(parent, Path::new("/"))
                        }
                        ".Spotlight-V100" | ".fseventsd" => volume_root(parent),
                        _ => false,
                    }
                })
        })
    }
}

fn same_directory(left: &Path, right: &Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn volume_root(path: &Path) -> bool {
    let Ok(name) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut record = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: name is NUL-terminated and record has writable storage for Darwin statfs.
    if unsafe { libc::statfs(name.as_ptr(), record.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: statfs succeeded and initialized record.
    let record = unsafe { record.assume_init() };
    let bytes = record.f_mntonname.map(|byte| byte.to_ne_bytes()[0]);
    let Ok(mount) = CStr::from_bytes_until_nul(&bytes) else {
        return false;
    };
    let mount = Path::new(OsStr::from_bytes(mount.to_bytes()));
    mount.is_absolute() && same_directory(path, mount)
}

pub(crate) fn attributes(metadata: &std::fs::Metadata) -> u32 {
    use std::os::macos::fs::MetadataExt as _;

    // SF_DATALESS is public in Darwin's sys/stat.h but is not exposed by libc.
    const SF_DATALESS: u32 = 0x4000_0000;
    let flags = metadata.st_flags();
    let mut attributes = 0;
    if flags & libc::UF_HIDDEN != 0 {
        attributes |= crate::entry::FILE_ATTRIBUTE_HIDDEN;
    }
    if flags & SF_DATALESS != 0 {
        attributes |= crate::entry::FILE_ATTRIBUTE_OFFLINE;
    }
    if flags & libc::UF_COMPRESSED != 0 {
        attributes |= 0x800;
    }
    attributes
}

pub(crate) fn finder_hidden(path: &Path) -> std::io::Result<bool> {
    use std::os::unix::ffi::OsStrExt as _;

    let name = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
    let mut info = [0; 32];
    // SAFETY: The path is NUL-terminated and the buffer has the supplied writable length.
    // XATTR_NOFOLLOW reads the link's flags, never those of its target.
    let len = unsafe {
        libc::getxattr(
            name.as_ptr(),
            c"com.apple.FinderInfo".as_ptr(),
            info.as_mut_ptr().cast(),
            info.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if len < 0 {
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENOATTR | libc::ENOTSUP) => Ok(false),
            _ => Err(error),
        };
    }
    Ok(len >= 10 && u16::from_be_bytes([info[8], info[9]]) & 0x4000 != 0)
}

#[cfg(test)]
mod tests {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    use crate::{Entry, EntryKind, Fs, RealFs};

    #[test]
    fn system_paths_are_scoped_to_system_and_verified_volume_roots() {
        let volume = std::env::var_os("ARKEX_VOLUME_TEST_MOUNT")
            .map_or_else(|| PathBuf::from("/"), PathBuf::from);
        let ordinary = if volume == Path::new("/") {
            tempfile::tempdir()
        } else {
            tempfile::tempdir_in(&volume)
        }
        .unwrap();
        let mut paths = super::SystemPaths::default();
        for path in [
            PathBuf::from("/.file"),
            PathBuf::from("/.vol/child"),
            volume.join(".Spotlight-V100"),
            volume.join(".fseventsd/child"),
        ] {
            assert!(paths.contains(&path), "{}", path.display());
        }
        if volume != Path::new("/") {
            assert!(!paths.contains(&volume.join(".file")));
            assert!(!paths.contains(&volume.join(".vol")));
        }
        for name in [".Spotlight-V100", ".fseventsd"] {
            let path = volume.join(name);
            if path.exists() {
                let entry = RealFs.stat(&path).unwrap();
                assert!(entry.is_hidden());
                assert!(entry.concealed_with(true, false, true));
                assert!(RealFs.read_dir(&path).unwrap().next().is_none());
            }
        }
        for name in [".file", ".vol", ".Spotlight-V100", ".fseventsd"] {
            let path = ordinary.path().join(name);
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("child"), b"fixture").unwrap();
            assert!(!paths.contains(&path));
            assert!(!paths.contains(&path.join("child")));
            let entry = RealFs.stat(&path).unwrap();
            assert!(!entry.always_concealed());
            assert!(!entry.concealed_with(true, false, true));
        }
        symlink("/", ordinary.path().join("system-root")).unwrap();
        assert!(paths.contains(&ordinary.path().join("system-root/.file")));
        assert!(!paths.contains(Path::new("/.vol/../Users")));
        assert!(!paths.contains(Path::new("/Users/.Spotlight-V100")));
        let marker = RealFs.stat(Path::new("/.file")).unwrap();
        assert!(marker.is_hidden());
        assert!(marker.concealed_with(true, false, true));
    }

    #[test]
    fn listings_and_stat_preserve_native_visibility_without_following_links() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["bsd-hidden", "finder-hidden", ".dotfile", "ordinary"] {
            std::fs::write(dir.path().join(name), b"fixture").unwrap();
        }
        let bsd = CString::new(dir.path().join("bsd-hidden").as_os_str().as_bytes()).unwrap();
        // SAFETY: bsd is a NUL-terminated path to an owned temporary fixture.
        assert_eq!(unsafe { libc::chflags(bsd.as_ptr(), libc::UF_HIDDEN) }, 0);
        let finder = CString::new(dir.path().join("finder-hidden").as_os_str().as_bytes()).unwrap();
        let mut info = [0_u8; 32];
        info[8] = 0x40;
        assert_eq!(
            // SAFETY: finder is NUL-terminated and info provides the supplied readable bytes.
            unsafe {
                libc::setxattr(
                    finder.as_ptr(),
                    c"com.apple.FinderInfo".as_ptr(),
                    info.as_ptr().cast(),
                    info.len(),
                    0,
                    libc::XATTR_NOFOLLOW,
                )
            },
            0
        );
        symlink("bsd-hidden", dir.path().join("bsd-link")).unwrap();
        symlink("finder-hidden", dir.path().join("finder-link")).unwrap();
        symlink("missing", dir.path().join("dangling")).unwrap();

        for item in RealFs.read_dir(dir.path()).unwrap() {
            let entry = item.unwrap();
            let stat = RealFs.stat(&dir.path().join(&*entry.name)).unwrap();
            let expected = matches!(&*entry.name, "bsd-hidden" | "finder-hidden");
            assert_eq!(entry.has_hidden_attribute(), expected, "{}", entry.name);
            assert_eq!(entry.is_hidden(), expected || &*entry.name == ".dotfile");
            assert_eq!(stat.attributes, entry.attributes);
            if entry.name.ends_with("link") || &*entry.name == "dangling" {
                assert_eq!(entry.kind, EntryKind::Link { is_dir: false });
            }
            if &*entry.name == ".dotfile" {
                assert!(entry.concealed_with(false, true, false));
                assert!(!entry.concealed_with(false, false, false));
                assert!(!entry.concealed_with(true, true, false));
            }
        }
        for item in std::fs::read_dir(dir.path()).unwrap() {
            let item = item.unwrap();
            let entry = Entry::from_dir_entry(&item).unwrap();
            assert_eq!(
                entry.has_hidden_attribute(),
                matches!(&*entry.name, "bsd-hidden" | "finder-hidden")
            );
        }
    }
}
