// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! POSIX file details from Linux statx, without following symlinks.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::types::FileDetails;

/// What `statx` told about an item.
struct Stat {
    /// The mask of the fields the file system filled in.
    mask: u32,
    atime: (i64, u32),
    blocks: u64,
    is_dir: bool,
}

/// The item's last access time and the space it takes on disk (`stx_blocks` counts 512-byte
/// units, so a sparse file takes less than its size). The link itself, never what it points to.
/// Reads attributes only. Default (nothing known) when `statx` fails.
pub fn details(path: &Path) -> FileDetails {
    let Some(stat) = statx(path) else {
        return FileDetails::default();
    };
    FileDetails {
        accessed: (stat.mask & libc::STATX_ATIME != 0).then(|| to_time(stat.atime.0, stat.atime.1)),
        // A folder's own blocks say nothing the user asked for.
        size_on_disk: (stat.mask & libc::STATX_BLOCKS != 0 && !stat.is_dir)
            .then(|| stat.blocks.saturating_mul(512)),
    }
}

/// The time the file was created, where the file system keeps it (ext4, btrfs, xfs, not
/// tmpfs); `None` where it doesn't. The Properties window has no field for it yet.
pub fn created(path: &Path) -> Option<SystemTime> {
    let mut buf = zeroed();
    call(path, libc::STATX_BTIME, &mut buf)?;
    (buf.stx_mask & libc::STATX_BTIME != 0)
        .then(|| to_time(buf.stx_btime.tv_sec, buf.stx_btime.tv_nsec))
}

fn statx(path: &Path) -> Option<Stat> {
    let mut buf = zeroed();
    call(
        path,
        libc::STATX_ATIME | libc::STATX_BLOCKS | libc::STATX_TYPE,
        &mut buf,
    )?;
    Some(Stat {
        mask: buf.stx_mask,
        atime: (buf.stx_atime.tv_sec, buf.stx_atime.tv_nsec),
        blocks: buf.stx_blocks,
        is_dir: buf.stx_mask & libc::STATX_TYPE != 0
            && u32::from(buf.stx_mode) & libc::S_IFMT == libc::S_IFDIR,
    })
}

fn zeroed() -> libc::statx {
    // SAFETY: `statx` is plain integers (and padding), for which all zeroes is a valid value.
    unsafe { std::mem::zeroed() }
}

/// Runs `statx` on `path` without following a final link, asking for `mask`.
fn call(path: &Path, mask: u32, buf: &mut libc::statx) -> Option<()> {
    let name = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `name` is NUL-terminated and outlives the call; `buf` is a valid `statx` to fill.
    let result = unsafe {
        libc::statx(
            libc::AT_FDCWD,
            name.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW | libc::AT_STATX_DONT_SYNC,
            mask,
            buf,
        )
    };
    (result == 0).then_some(())
}

/// The point in time of a `statx` timestamp (seconds may be before 1970).
fn to_time(secs: i64, nanos: u32) -> SystemTime {
    let nanos = Duration::from_nanos(u64::from(nanos));
    match u64::try_from(secs) {
        Ok(secs) => UNIX_EPOCH + Duration::from_secs(secs) + nanos,
        Err(_) => UNIX_EPOCH - Duration::from_secs(secs.unsigned_abs()) + nanos,
    }
}

#[cfg(test)]
mod tests {

    use super::details;

    #[test]
    fn a_file_has_its_blocks_and_access_time() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, vec![1u8; 5000]).unwrap();
        let found = details(&file);
        assert!(found.accessed.is_some());
        assert!(found.size_on_disk.is_some_and(|n| n > 0 && n % 512 == 0));
        assert_eq!(details(dir.path()).size_on_disk, None);
        assert_eq!(details(&dir.path().join("missing")).accessed, None);
    }
}
