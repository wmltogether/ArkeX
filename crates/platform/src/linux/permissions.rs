// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Linux permission editing through metadata-only descriptors on local writable filesystems.

use std::ffi::CString;
use std::fs::{self, File};
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::Path;

use crate::error::PlatformError;
use crate::posix::permissions::{self, Backend};
use crate::types::{PosixPermissions, PosixPermissionsUnsupported};

pub use crate::posix::permissions::ORDINARY_MODE_MASK;

/// Reads one local regular file or directory without opening its contents or following a symlink.
pub fn read(path: &Path) -> Result<PosixPermissions, PlatformError> {
    permissions::read(path, &Native)
}

/// Updates the verified inode, preserving special mode bits and refusing changed targets.
pub fn set(
    path: &Path,
    expected: PosixPermissions,
    mode: u16,
) -> Result<PosixPermissions, PlatformError> {
    permissions::set(path, expected, mode, &Native)
}

struct Native;

impl Backend for Native {
    fn open(&self, path: &Path, _: bool) -> Result<OwnedFd, PlatformError> {
        let path = CString::new(path.as_os_str().as_bytes()).map_err(|_nul| {
            PlatformError::PosixUnsupported(PosixPermissionsUnsupported::InvalidTarget)
        })?;
        // SAFETY: The path is NUL-terminated. O_PATH never opens file contents or blocks on a FIFO.
        let fd = unsafe {
            libc::open(
                path.as_ptr(),
                libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: open returned a fresh descriptor exclusively owned by this function.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn check_mount(&self, path: &Path, file: &File) -> Result<(), PlatformError> {
        let path = fs::canonicalize(path)?;
        let mounts = super::mounts::parse(&fs::read("/proc/self/mountinfo")?);
        let mount = super::mounts::mount_of(&mounts, &path).ok_or(
            PlatformError::PosixUnsupported(PosixPermissionsUnsupported::InvalidTarget),
        )?;
        if fs::metadata(&mount.point)?.dev() != file.metadata()?.dev() {
            return Err(PlatformError::PosixTargetChanged);
        }
        if path == mount.point || mount.is_network() {
            return Err(PlatformError::PosixUnsupported(
                PosixPermissionsUnsupported::RootOrVolume,
            ));
        }
        if matches!(
            mount.fs_type.as_str(),
            "proc"
                | "sysfs"
                | "devtmpfs"
                | "devpts"
                | "securityfs"
                | "cgroup"
                | "cgroup2"
                | "pstore"
                | "efivarfs"
                | "bpf"
                | "autofs"
                | "mqueue"
                | "debugfs"
                | "tracefs"
                | "fusectl"
                | "configfs"
                | "binfmt_misc"
        ) {
            return Err(PlatformError::PosixUnsupported(
                PosixPermissionsUnsupported::InvalidTarget,
            ));
        }
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: The descriptor is live and stat points to writable, correctly sized storage.
        if unsafe { libc::fstatvfs(file.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: fstatvfs succeeded and initialized stat.
        if unsafe { stat.assume_init() }.f_flag & libc::ST_RDONLY != 0 {
            return Err(io::Error::from(io::ErrorKind::ReadOnlyFilesystem).into());
        }
        Ok(())
    }

    fn set_mode(&self, file: &File, mode: u16) -> Result<(), PlatformError> {
        let proc = File::open("/proc/self/fd")?;
        let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: proc is live and stat points to writable, correctly sized storage.
        if unsafe { libc::fstatfs(proc.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: fstatfs succeeded and initialized stat.
        if unsafe { stat.assume_init() }.f_type != libc::PROC_SUPER_MAGIC {
            return Err(PlatformError::PosixUnsupported(
                PosixPermissionsUnsupported::InvalidTarget,
            ));
        }
        // A procfs magic link names the still-owned descriptor, so replacing the original path
        // cannot redirect chmod. This also works with mode 000 and kernels before fchmodat2.
        let descriptor = format!("/proc/self/fd/{}", file.as_raw_fd());
        fs::set_permissions(descriptor, fs::Permissions::from_mode(u32::from(mode)))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_only_access_can_restore_zero_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("locked");
        fs::write(&file, b"fixture").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o0)).unwrap();
        let saved = read(&file).unwrap();
        assert_eq!(saved.mode, 0);
        assert_eq!(set(&file, saved, 0o640).unwrap().mode, 0o640);
        assert_eq!(fs::read(&file).unwrap(), b"fixture");
    }
}
