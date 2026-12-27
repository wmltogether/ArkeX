// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Anchored, metadata-only traversal and removal of remote cache copies.

use std::ffi::{CStr, CString};
use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::time::{Duration, SystemTime};

use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, Stat, fstat, open, openat, statat, unlinkat,
};

use super::{Identity, OpenFiles};

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);
const MAX_DEPTH: usize = 48;
const MAX_ITEMS: usize = 65_536;

fn identity(stat: &Stat) -> Identity {
    (u64::from(stat.st_dev.cast_unsigned()), stat.st_ino)
}

fn timestamp(seconds: i64, nanos: i64) -> Option<SystemTime> {
    let nanos = u32::try_from(nanos).ok().filter(|&n| n < 1_000_000_000)?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::new(seconds.try_into().ok()?, nanos))
}

struct Directory<'a> {
    fd: OwnedFd,
    id: Identity,
    parent: Option<(&'a Self, &'a CStr)>,
}

impl Directory<'_> {
    fn child<'a>(&'a self, name: &'a CStr) -> io::Result<Directory<'a>> {
        let fd = openat(&self.fd, name, DIRECTORY | OFlags::NOFOLLOW, Mode::empty())?;
        let id = identity(&fstat(&fd)?);
        if id.0 != self.id.0 {
            return Err(io::ErrorKind::CrossesDevices.into());
        }
        Ok(Directory {
            fd,
            id,
            parent: Some((self, name)),
        })
    }

    fn verify(&self) -> io::Result<()> {
        if let Some((parent, name)) = self.parent {
            parent.verify()?;
            if parent.lookup(name)?.id() != self.id {
                return Err(io::ErrorKind::NotFound.into());
            }
        }
        Ok(())
    }

    fn lookup<'a>(&'a self, name: &'a CStr) -> io::Result<CacheEntry<'a>> {
        let stat = statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if identity(&stat).0 != self.id.0 {
            return Err(io::ErrorKind::CrossesDevices.into());
        }
        Ok(CacheEntry {
            parent: self,
            name,
            stat,
        })
    }

    fn visit(&self, mut visit: impl FnMut(&CacheEntry<'_>) -> io::Result<()>) -> io::Result<()> {
        for entry in Dir::read_from(&self.fd)? {
            let entry = entry?;
            let name = entry.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            let item = self.lookup(name)?;
            if item.stat.st_ino != entry.ino() {
                return Err(io::ErrorKind::NotFound.into());
            }
            visit(&item)?;
        }
        Ok(())
    }
}

/// A candidate scoped to a directory descriptor. Only the cache walker can construct one.
pub struct CacheEntry<'a> {
    parent: &'a Directory<'a>,
    name: &'a CStr,
    stat: Stat,
}

impl CacheEntry<'_> {
    fn id(&self) -> Identity {
        identity(&self.stat)
    }

    fn kind(&self) -> FileType {
        FileType::from_raw_mode(self.stat.st_mode)
    }

    fn created(&self) -> Option<SystemTime> {
        timestamp(self.stat.st_birthtime, self.stat.st_birthtime_nsec)
    }

    fn directory(&self) -> io::Result<Directory<'_>> {
        let dir = self.parent.child(self.name)?;
        if dir.id != self.id() {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(dir)
    }

    fn verify(&self) -> io::Result<()> {
        self.parent.verify()?;
        let current = self.parent.lookup(self.name)?;
        let before = &self.stat;
        let after = &current.stat;
        if self.id() != current.id()
            || before.st_ctime != after.st_ctime
            || before.st_ctime_nsec != after.st_ctime_nsec
            || (self.kind().is_file()
                && (before.st_atime != after.st_atime
                    || before.st_atime_nsec != after.st_atime_nsec))
        {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(())
    }

    // Stream one name at a time. Exhausting the depth or item budget cancels the preflight
    // before removal starts. Each lookup stays relative to the open parent directory.
    fn walk(
        &self,
        depth: usize,
        left: &mut usize,
        remove: bool,
        open: &mut dyn FnMut(&CacheEntry<'_>) -> bool,
    ) -> io::Result<()> {
        if *left == 0 || depth > MAX_DEPTH {
            return Err(io::ErrorKind::InvalidData.into());
        }
        *left -= 1;
        if self.kind().is_dir() {
            self.verify()?;
            let dir = self.directory()?;
            dir.visit(|child| child.walk(depth + 1, left, remove, open))?;
            if remove {
                // Deleting children changes this directory's ctime. Verify its identity instead.
                dir.verify()?;
                unlinkat(&self.parent.fd, self.name, AtFlags::REMOVEDIR)?;
            } else {
                self.verify()?;
            }
        } else if self.kind().is_file() && open(self) {
            return Err(io::ErrorKind::ResourceBusy.into());
        } else if remove {
            self.verify()?;
            unlinkat(&self.parent.fd, self.name, AtFlags::empty())?;
        }
        Ok(())
    }

    /// Only a complete descriptor snapshot can authorize a cleanup traversal.
    pub fn cleanup_use(&self, files: &OpenFiles) -> Option<bool> {
        files.cleanup_usage(|| {
            if self.kind().is_file() {
                return Some(files.visible.contains(&self.id()));
            }
            let mut found = false;
            let mut left = MAX_ITEMS;
            let result = self.walk(0, &mut left, false, &mut |entry| {
                found = files.visible.contains(&entry.id());
                found
            });
            if found {
                return Some(true);
            }
            result.ok()?;
            self.verify().ok()?;
            Some(false)
        })
    }
}

/// Visits the app-owned components under the trusted temporary directory without following
/// links. Age and file-use decisions belong to the remote cache worker.
pub fn prune_remote_cache(
    cache: &Path,
    is_fetch_folder: impl Fn(&str) -> bool,
    is_stale: impl Fn(Option<&str>, Option<SystemTime>) -> bool,
    in_use: impl Fn(&CacheEntry<'_>) -> Option<bool>,
) -> io::Result<()> {
    let app = crate::paths::APP_DIR;
    let temp = cache
        .parent()
        .and_then(Path::parent)
        .ok_or(io::ErrorKind::InvalidInput)?;
    if !cache.is_absolute() || cache != temp.join(app).join("remote") {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let fd = open(temp, DIRECTORY, Mode::empty())?;
    let temp = Directory {
        id: identity(&fstat(&fd)?),
        fd,
        parent: None,
    };
    let app = CString::new(app)?;
    let app = temp.child(&app)?;
    let root = app.child(c"remote")?;
    root.visit(|folder| {
        let Ok(name) = folder.name.to_str() else {
            return Ok(());
        };
        let staged = name == "staged";
        if !folder.kind().is_dir() || !(staged || is_fetch_folder(name)) {
            return Ok(());
        }
        let dir = folder.directory()?;
        dir.visit(|item| {
            if !staged && !item.kind().is_file() {
                return Ok(());
            }
            let stale = if staged {
                is_stale(item.name.to_str().ok(), item.created())
            } else {
                let accessed = timestamp(item.stat.st_atime, item.stat.st_atime_nsec);
                is_stale(None, item.created().max(accessed))
            };
            if stale && in_use(item) == Some(false) {
                item.verify()?;
                let mut left = MAX_ITEMS;
                // A known-open file may have moved into a nested directory since preflight.
                item.walk(0, &mut left, true, &mut |file| in_use(file) != Some(false))?;
            }
            Ok(())
        })?;
        if !staged && is_stale(None, folder.created()) {
            dir.verify()?;
            match unlinkat(&root.fd, folder.name, AtFlags::REMOVEDIR) {
                Ok(()) | Err(rustix::io::Errno::NOTEMPTY) => (),
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{MetadataExt as _, symlink};

    use super::*;

    #[test]
    fn unknown_file_use_during_removal_keeps_the_file() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("ArkeX/remote");
        let file = cache.join("staged/1-0/nested/data");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, []).unwrap();
        let result = prune_remote_cache(
            &cache,
            |_| false,
            |_, _| true,
            |entry| entry.kind().is_dir().then_some(false),
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::ResourceBusy);
        assert!(file.exists());
    }

    #[test]
    fn removal_rechecks_an_open_inode_moved_into_a_nested_stage_after_preflight() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("ArkeX/remote");
        let nested = cache.join("staged/1-0/nested");
        fs::create_dir_all(&nested).unwrap();
        let original = temp.path().join("reader");
        fs::write(&original, b"fixture").unwrap();
        let reader = fs::File::open(&original).unwrap();
        let held = reader.metadata().unwrap();
        let files = std::cell::LazyCell::new(|| OpenFiles {
            visible: [(held.dev(), held.ino())].into(),
            complete: true,
        });
        let moved = nested.join("reader");
        let result = prune_remote_cache(
            &cache,
            |_| false,
            |_, _| true,
            |entry| {
                let usage = entry.cleanup_use(&files);
                if entry.name == c"1-0" {
                    assert_eq!(usage, Some(false));
                    fs::rename(&original, &moved).unwrap();
                }
                usage
            },
        );
        assert!(moved.exists());
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::ResourceBusy);
    }

    #[test]
    fn swapped_cache_ancestor_or_candidate_cannot_redirect_deletion() {
        for component in [
            "ArkeX",
            "ArkeX/remote",
            "ArkeX/remote/staged",
            "ArkeX/remote/staged/1-0",
        ] {
            let temp = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let copy = Path::new("ArkeX/remote/staged/1-0/export");
            for parent in [temp.path(), outside.path()] {
                fs::create_dir_all(parent.join(copy).parent().unwrap()).unwrap();
                fs::write(parent.join(copy), b"fixture").unwrap();
            }
            let moved = temp.path().join("moved");
            let result = prune_remote_cache(
                &temp.path().join("ArkeX/remote"),
                |_| false,
                |_, _| true,
                |_| {
                    let original = temp.path().join(component);
                    fs::rename(&original, &moved).unwrap();
                    symlink(outside.path().join(component), &original).unwrap();
                    Some(false)
                },
            );
            assert!(result.is_err());
            assert!(outside.path().join(copy).exists());
            assert!(moved.join(copy.strip_prefix(component).unwrap()).exists());
        }
    }

    #[test]
    fn complete_scan_keeps_open_and_over_budget_trees_and_unlinks_only_owned_entries() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("ArkeX/remote");
        let staged = cache.join("staged");
        let nested = staged.join("1-0/nested");
        let deep = staged.join("1-1").join("d/".repeat(MAX_DEPTH + 1));
        let unused = staged.join("1-2");
        for folder in [&nested, &deep, &unused] {
            fs::create_dir_all(folder).unwrap();
        }
        let other = temp.path().join("external");
        fs::write(&other, b"fixture").unwrap();
        fs::hard_link(&other, nested.join("alias")).unwrap();
        symlink(temp.path(), unused.join("link")).unwrap();
        let held = fs::metadata(&other).unwrap();
        let files = OpenFiles {
            visible: [(held.dev(), held.ino())].into(),
            complete: true,
        };
        let calls = std::cell::RefCell::new(Vec::new());
        prune_remote_cache(
            &cache,
            |_| false,
            |_, _| true,
            |entry| {
                let usage = entry.cleanup_use(&files);
                calls.borrow_mut().push((entry.name.to_owned(), usage));
                usage
            },
        )
        .unwrap();
        let mut calls = calls.into_inner();
        calls.sort();
        assert_eq!(
            calls,
            [
                (c"1-0".to_owned(), Some(true)),
                (c"1-1".to_owned(), None),
                (c"1-2".to_owned(), Some(false)),
            ]
        );
        assert!(other.exists() && nested.join("alias").exists() && deep.exists());
        assert!(!unused.exists());
    }
}
