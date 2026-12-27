// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Windows sharing violations used to wait for external file writers.

use std::path::{Path, PathBuf};

/// Whether a writer refuses readers entirely.
pub(crate) fn is_locked(path: &Path) -> bool {
    const FILE_SHARE_ALL: u32 = 7;
    is_refused(path, FILE_SHARE_ALL)
}

/// Whether another process has the file open for writing.
pub(crate) fn is_being_written(path: &Path) -> bool {
    is_refused(path, 1 | 4)
}

/// One writable file among the items, including directory descendants.
pub(crate) fn written_among(items: &[PathBuf]) -> Option<PathBuf> {
    let mut folders = Vec::new();
    for item in items {
        match std::fs::symlink_metadata(item) {
            Ok(meta) if meta.is_dir() => folders.push(item.clone()),
            Ok(_) if is_being_written(item) => return Some(item.clone()),
            _ => {}
        }
    }
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => folders.push(entry.path()),
                Ok(_) if is_being_written(&entry.path()) => return Some(entry.path()),
                _ => {}
            }
        }
    }
    None
}

fn is_refused(path: &Path, share: u32) -> bool {
    use std::os::windows::fs::OpenOptionsExt as _;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(share)
        .open(path)
        .is_err_and(|e| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
}
