// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Files on the clipboard that aren't there yet (#678).
//!
//! A virtual machine's tools put the files copied on the host on the guest's clipboard as paths in
//! the temp folder, and only bring the files themselves over once they are pasted. File Explorer
//! gets them; Arke read the paths and copied at once, and found nothing. So when the files a
//! paste lists are in the temp folder and missing, or locked by whoever writes them, it waits:
//! until they are there and the writer is done. Files that can be read, or are missing elsewhere,
//! aren't waited for.
//!
//! Dropped files are waited for too, by the same signs but in their own way (`dnd/hold.rs`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::platform::sys::is_locked;
pub(super) use crate::platform::sys::{
    is_being_written as is_written, written_among as find_written,
};

/// How long nothing may arrive before they count as really missing.
#[cfg(not(test))]
pub(super) const PATIENCE: Duration = Duration::from_secs(15);
#[cfg(test)]
pub(super) const PATIENCE: Duration = Duration::from_secs(2);
/// How long nothing may change before they count as complete.
// Shorter test windows confuse scheduler stalls with completion on POSIX.
pub(super) const SETTLED: Duration = Duration::from_millis(1500);

/// For a paste of `paths`: when they aren't there yet, asks the program that put them on the
/// clipboard for them, as File Explorer asks, and waits for them. What it returns is dropped once
/// they are copied: until then the program is told that they are in use. Background thread.
pub(super) fn fetch(paths: &[PathBuf], cancel: &AtomicBool) -> Option<impl Sized + use<>> {
    are_late(paths).then(|| {
        // Dropped after what was asked through it.
        let ole = crate::platform::sys::clipboard_thread();
        let asked = crate::platform::sys::ask_for_clipboard_files();
        wait(paths, cancel);
        (asked, ole)
    })
}

/// Whether a paste of `paths` has to wait ([`wait`]).
fn are_late(paths: &[PathBuf]) -> bool {
    super::dnd::in_temp_folder(paths) && paths.iter().any(|p| is_missing(p) || is_locked(p))
}

pub(super) fn is_missing(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// The folders in the temp folder the items are in, not the temp folder itself: a program that
/// brings them over may write them there under another name and rename them once done, so the
/// items stay missing all along while their folder fills (#678).
fn staging_folders(paths: &[PathBuf]) -> Vec<PathBuf> {
    use arke_core::path::{is_within, same};
    let temp = std::env::temp_dir();
    let mut folders: Vec<PathBuf> = Vec::new();
    for parent in paths.iter().filter_map(|p| p.parent()) {
        if is_within(parent, &temp)
            && !same(parent, &temp)
            && !folders.iter().any(|f| same(f, parent))
        {
            folders.push(parent.to_path_buf());
        }
    }
    folders
}

/// Waits until `paths` are there and complete; `false` when they don't come or `cancel` is set.
/// Anything written in their folders ([`staging_folders`]) counts as them coming.
fn wait(paths: &[PathBuf], cancel: &AtomicBool) -> bool {
    let started = Instant::now();
    let folders = staging_folders(paths);
    log::info!("paste: waiting for the files in {folders:?}");
    let watched = || {
        let (items, bytes) = measure(paths);
        let (in_items, in_bytes) = measure_folders(&folders);
        (items, bytes, in_items, in_bytes)
    };
    let (mut seen, mut since) = (watched(), Instant::now());
    while !cancel.load(Ordering::Relaxed) {
        std::thread::sleep(SETTLED / 10);
        let now = watched();
        if now != seen {
            (seen, since) = (now, Instant::now());
        } else if since.elapsed() >= SETTLED
            && !paths.iter().any(|p| is_missing(p) || is_written(p))
        {
            log::info!(
                "paste: files arrived {} ms after it ({} items, {} bytes)",
                started.elapsed().as_millis(),
                seen.0,
                seen.1
            );
            return true;
        } else if since.elapsed() >= PATIENCE {
            log::info!("paste: files on the clipboard are missing or in use, and stay so");
            return false;
        }
    }
    false
}

/// Items and bytes right in `folders` (one level): what the program writes before it renames.
fn measure_folders(folders: &[PathBuf]) -> (u64, u64) {
    let mut total = (0, 0);
    for entry in folders
        .iter()
        .flat_map(|f| std::fs::read_dir(f).into_iter().flatten().flatten())
    {
        total.0 += 1;
        // Asked of the file itself: the listing's size of a file being written lags behind.
        total.1 += std::fs::metadata(entry.path()).map_or(0, |m| m.len());
    }
    total
}

/// Items and bytes there so far.
pub(super) fn measure(paths: &[PathBuf]) -> (u64, u64) {
    let mut total = (0, 0);
    let mut stack = paths.to_vec();
    while let Some(path) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        total.0 += 1;
        if meta.is_dir() {
            let inside = std::fs::read_dir(&path).into_iter().flatten().flatten();
            stack.extend(inside.map(|entry| entry.path()));
        } else {
            total.1 += meta.len();
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn temp() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("arke-late-test-")
            .tempdir()
            .unwrap()
    }

    /// The file comes after the paste and is written bit by bit: it is waited for until the writer
    /// is done.
    #[test]
    fn a_file_that_comes_later_is_waited_for() {
        let dir = temp();
        let path = dir.path().join("late.bin");
        let paths = [path.clone()];
        assert!(are_late(&paths));
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            let mut file = std::fs::File::create(path).unwrap();
            for _ in 0..10 {
                file.write_all(&[7; 1000]).unwrap();
                std::thread::sleep(Duration::from_millis(40));
            }
        });
        assert!(wait(&paths, &AtomicBool::new(false)));
        assert_eq!(std::fs::metadata(&paths[0]).unwrap().len(), 10_000);
        writer.join().unwrap();
        assert!(!are_late(&paths), "there now");
    }

    /// #678: the file is written under another name beside it for longer than the patience, then
    /// renamed: it is waited for while its folder fills.
    #[test]
    fn a_file_written_under_another_name_first_is_waited_for() {
        let dir = temp();
        let path = dir.path().join("setup.exe");
        let paths = [path.clone()];
        let writer = std::thread::spawn(move || {
            let part = path.with_extension("part");
            let mut file = std::fs::File::create(&part).unwrap();
            let until = Instant::now() + PATIENCE + PATIENCE / 2;
            while Instant::now() < until {
                file.write_all(&[7; 1000]).unwrap();
                file.flush().unwrap();
                std::thread::sleep(Duration::from_millis(50));
            }
            drop(file);
            std::fs::rename(part, path).unwrap();
        });
        assert!(wait(&paths, &AtomicBool::new(false)), "waited for");
        writer.join().unwrap();
        assert!(std::fs::metadata(&paths[0]).unwrap().len() > 0);
    }

    #[test]
    fn files_that_never_come_are_given_up_on() {
        let dir = temp();
        let paths = [dir.path().join("gone.txt")];
        assert!(!wait(&paths, &AtomicBool::new(false)));
        assert!(!wait(&paths, &AtomicBool::new(true)), "cancelled");
        let elsewhere = [PathBuf::from(r"C:\arke-test-no-such-folder\gone.txt")];
        assert!(!are_late(&elsewhere), "deleted files aren't waited for");
    }
}
