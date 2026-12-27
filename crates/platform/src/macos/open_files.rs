// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Metadata-only inspection of the current user's visible vnode descriptors through libproc.

use std::collections::HashSet;
use std::ffi::c_void;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

pub mod cache;

type Identity = (u64, u64);

unsafe extern "C" {
    fn arkex_scan_open_files(
        writers_only: bool,
        visit: unsafe extern "C" fn(*mut c_void, u64, u64) -> bool,
        context: *mut c_void,
    ) -> bool;
}

fn scan<F: FnMut(Identity) -> bool>(writers_only: bool, mut visit: F) -> bool {
    unsafe extern "C" fn next<F: FnMut(Identity) -> bool>(
        context: *mut c_void,
        dev: u64,
        ino: u64,
    ) -> bool {
        // SAFETY: The shim calls synchronously, one descriptor at a time, with the original F.
        let visit = unsafe { &mut *context.cast::<F>() };
        visit((dev, ino))
    }

    // SAFETY: The callback and context have matching types and neither escapes the call.
    unsafe { arkex_scan_open_files(writers_only, next::<F>, (&raw mut visit).cast()) }
}

/// A worker-local snapshot for one cleanup pass. POSIX opens do not prevent unlinking.
pub struct OpenFiles {
    visible: HashSet<Identity>,
    complete: bool,
}

impl OpenFiles {
    /// Collect visible readers and writers on a background thread.
    pub fn capture() -> Self {
        Self::capture_bounded(65_536)
    }

    fn capture_bounded(max_identities: usize) -> Self {
        let mut visible = HashSet::new();
        let complete = scan(false, |id| {
            if visible.len() >= max_identities || visible.try_reserve(1).is_err() {
                return true;
            }
            visible.insert(id);
            false
        });
        Self { visible, complete }
    }

    fn cleanup_usage(&self, inspect: impl FnOnce() -> Option<bool>) -> Option<bool> {
        if self.complete { inspect() } else { None }
    }

    /// A visible open protects the whole item. An incomplete snapshot or traversal cannot
    /// establish that it is safe to remove, even when no descriptor matched.
    pub fn in_use(&self, path: &Path, listed: &std::fs::Metadata) -> Option<bool> {
        let mut found = false;
        let complete = visit_files(vec![path.to_owned()], |_, id| {
            found = self.visible.contains(&id);
            found
        });
        if found {
            return Some(true);
        }
        if !self.complete || !complete {
            return None;
        }
        // Checking an entire tree can take time. Keep replacements and downloads touched
        // again since the age check. A snapshot cannot exclude a later open.
        let current = path.symlink_metadata().ok()?;
        let unchanged = current.dev() == listed.dev()
            && current.ino() == listed.ino()
            && current.ctime() == listed.ctime()
            && current.ctime_nsec() == listed.ctime_nsec()
            && (!listed.is_file() || current.accessed().ok()? == listed.accessed().ok()?);
        unchanged.then_some(false)
    }
}

// A vnode's reported path can switch to a hard link outside the source tree. Match inode
// identities from non-following listings, never infer containment from a reported path.
fn visit_files(
    mut pending: Vec<PathBuf>,
    mut visit: impl FnMut(PathBuf, Identity) -> bool,
) -> bool {
    let mut complete = true;
    while let Some(path) = pending.pop() {
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            complete = false;
            continue;
        };
        if metadata.is_dir() {
            let Ok(entries) = std::fs::read_dir(path) else {
                complete = false;
                continue;
            };
            for entry in entries {
                match entry {
                    Ok(entry) => pending.push(entry.path()),
                    Err(_) => complete = false,
                }
            }
        } else if metadata.is_file() && visit(path, (metadata.dev(), metadata.ino())) {
            return false;
        }
    }
    complete
}

/// Finds an item still being written, including descendants of directory items and hard links.
/// Background thread. No contents are opened, no processes are stopped, and no locks are taken.
pub fn written_among(paths: &[PathBuf]) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    visit_files(paths.to_vec(), |path, id| {
        candidates.push((id, path));
        false
    });
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_unstable_by_key(|&(id, _)| id);
    let mut found = None;
    scan(true, |id| {
        found = candidates.binary_search_by_key(&id, |&(key, _)| key).ok();
        found.is_some()
    });
    found.map(|index| candidates.swap_remove(index).1)
}

/// Whether this item, or anything inside a directory item, has a visible writer.
pub fn is_being_written(path: &Path) -> bool {
    written_among(&[path.to_path_buf()]).is_some()
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::Read as _;
    use std::os::unix::fs::symlink;
    use std::process::{Command, Stdio};

    use super::*;

    fn usage(snapshot: &OpenFiles, path: &Path) -> Option<bool> {
        snapshot.in_use(path, &fs::symlink_metadata(path).unwrap())
    }

    #[test]
    fn incomplete_cleanup_does_not_visit_descendants() {
        let snapshot = OpenFiles {
            visible: HashSet::new(),
            complete: false,
        };
        assert_eq!(
            snapshot.cleanup_usage(|| panic!("unexpected tree walk")),
            None
        );
    }

    #[test]
    fn a_truncated_scan_cannot_authorize_removal() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("data");
        let _open = File::create(&file).unwrap();
        assert_eq!(usage(&OpenFiles::capture_bounded(0), &file), None);
        assert_eq!(usage(&OpenFiles::capture(), &file), Some(true));
    }

    #[test]
    fn replacement_between_listing_and_snapshot_never_looks_unused() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("download");
        let replacement = temp.path().join("replacement");
        fs::write(&path, b"old").unwrap();
        fs::write(&replacement, b"new").unwrap();
        let snapshot = OpenFiles {
            visible: HashSet::new(),
            complete: true,
        };
        let listed = fs::symlink_metadata(&path).unwrap();
        fs::rename(replacement, &path).unwrap();
        assert_eq!(snapshot.in_use(&path, &listed), None);
        let listed = fs::symlink_metadata(&path).unwrap();
        assert_eq!(snapshot.in_use(&path, &listed), Some(false));
        let new_access = listed.accessed().unwrap() + std::time::Duration::from_hours(2);
        File::open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_accessed(new_access))
            .unwrap();
        assert_eq!(snapshot.in_use(&path, &listed), None);
    }

    #[test]
    fn snapshot_matches_an_external_reader_at_a_hard_link_until_close() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("data");
        fs::write(&file, b"fixture").unwrap();
        let link = temp.path().join("alias");
        fs::hard_link(&file, &link).unwrap();
        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                r#"exec 3<"$1" && printf ready; read -r done"#,
                "reader-fixture",
            ])
            .arg(&link)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = [0; 5];
        child.stdout.take().unwrap().read_exact(&mut ready).unwrap();
        let snapshot = OpenFiles::capture();
        drop(child.stdin.take());
        child.wait().unwrap();
        assert_eq!(&ready, b"ready");
        assert_eq!(usage(&snapshot, &file), Some(true));
        assert_ne!(usage(&OpenFiles::capture(), &file), Some(true));
    }

    #[test]
    fn incomplete_queries_retain_unmatched_files_and_directory_symlinks_are_not_followed() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let external = temp.path().join("external");
        fs::create_dir(&external).unwrap();
        symlink(&external, folder.join("link")).unwrap();
        let file = external.join("data");
        fs::write(&file, b"fixture").unwrap();
        let metadata = fs::metadata(&file).unwrap();
        let mut snapshot = OpenFiles {
            visible: HashSet::from([(metadata.dev(), metadata.ino())]),
            complete: false,
        };
        assert_eq!(usage(&snapshot, &file), Some(true));
        assert_eq!(usage(&snapshot, &folder), None);
        snapshot.complete = true;
        assert_eq!(usage(&snapshot, &folder), Some(false));
        let alias = folder.join("alias");
        fs::hard_link(&file, &alias).unwrap();
        assert_eq!(usage(&snapshot, &folder), Some(true));
        let listed_alias = fs::symlink_metadata(&alias).unwrap();
        fs::remove_file(&alias).unwrap();
        assert_eq!(
            snapshot.in_use(&alias, &listed_alias),
            None,
            "vanished before lookup"
        );
    }

    #[test]
    fn writers_readers_hard_links_and_directory_boundaries_are_distinguished() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("files");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("data.bin");
        let writer = File::create(&file).unwrap();
        let link = temp.path().join("same.bin");
        fs::hard_link(&file, &link).unwrap();
        assert!(is_being_written(&file));
        assert!(is_being_written(&link));
        assert!(is_being_written(&folder));
        let lookalike = temp.path().join("file");
        fs::create_dir(&lookalike).unwrap();
        assert!(!is_being_written(&lookalike));
        drop(writer);
        let _reader = File::open(&file).unwrap();
        assert!(!is_being_written(&file));
        assert!(!is_being_written(&folder));

        let outside = temp.path().join("outside.bin");
        let _outside_writer = File::create(&outside).unwrap();
        symlink(&outside, folder.join("linked.bin")).unwrap();
        assert!(!is_being_written(&folder), "symlinks are not followed");

        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                "exec 3>\"$1\"; printf ready; read -r done",
                "writer-fixture",
            ])
            .arg(&file)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = [0; 5];
        child.stdout.take().unwrap().read_exact(&mut ready).unwrap();
        let external_writer = is_being_written(&file);
        drop(child.stdin.take());
        child.wait().unwrap();
        assert_eq!(&ready, b"ready");
        assert!(external_writer, "another process's descriptor is observed");
        assert!(!is_being_written(&file));
    }
}
