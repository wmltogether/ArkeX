// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! macOS permission access through non-following descriptors and verified local mounts.

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use crate::error::PlatformError;
use crate::posix::permissions::{self, Backend};
use crate::types::{PosixPermissions, PosixPermissionsUnsupported};
pub use permissions::ORDINARY_MODE_MASK;

/// Reads one local regular file or directory without following its symlink.
pub fn read(path: &Path) -> Result<PosixPermissions, PlatformError> {
    permissions::read(path, &Native)
}

/// Applies ordinary mode bits to the verified inode, preserving current special bits.
pub fn set(
    path: &Path,
    expected: PosixPermissions,
    mode: u16,
) -> Result<PosixPermissions, PlatformError> {
    permissions::set(path, expected, mode, &Native)
}

struct Native;
impl Backend for Native {
    fn open(&self, path: &Path, is_dir: bool) -> Result<OwnedFd, PlatformError> {
        open_no_follow(path, is_dir)
    }
    fn check_mount(&self, _: &Path, file: &File) -> Result<(), PlatformError> {
        check_local_writable_mount(file)
    }
    fn set_mode(&self, file: &File, mode: u16) -> Result<(), PlatformError> {
        // SAFETY: The live descriptor refers to the inode validated by the shared permission engine.
        if unsafe { libc::fchmod(file.as_raw_fd(), libc::mode_t::from(mode)) } != 0 {
            return Err(PlatformError::Io(io::Error::last_os_error()));
        }
        Ok(())
    }
}

fn open_no_follow(path: &Path, is_dir: bool) -> Result<OwnedFd, PlatformError> {
    let c_path =
        CString::new(path.as_os_str().as_bytes())
            .ok()
            .ok_or(PlatformError::PosixUnsupported(
                PosixPermissionsUnsupported::InvalidTarget,
            ))?;
    let base = libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    // SAFETY: `c_path` is a NUL-terminated path string valid for the duration of the call.
    let mut raw = unsafe { libc::open(c_path.as_ptr(), libc::O_EVTONLY | base) };
    if raw < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP) {
            return Err(PlatformError::PosixUnsupported(
                PosixPermissionsUnsupported::Symlink,
            ));
        }
        // A write-only regular file (e.g. 0o200) rejects `O_EVTONLY`/`O_RDONLY` but still allows
        // opening a no-follow descriptor with `O_WRONLY`.
        if !is_dir && err.kind() == io::ErrorKind::PermissionDenied {
            // SAFETY: `c_path` is a NUL-terminated path string valid for the duration of the call.
            raw = unsafe { libc::open(c_path.as_ptr(), libc::O_WRONLY | base) };
            if raw < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ELOOP) {
                    return Err(PlatformError::PosixUnsupported(
                        PosixPermissionsUnsupported::Symlink,
                    ));
                }
                return Err(PlatformError::Io(err));
            }
        } else {
            return Err(PlatformError::Io(err));
        }
    }
    // SAFETY: `raw` is a newly opened, valid file descriptor owned exclusively by this function.
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

fn check_local_writable_mount(fd: &File) -> Result<(), PlatformError> {
    let mut sfs = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `fd` is an open file descriptor and `sfs` points to valid writable storage.
    let rc = unsafe { libc::fstatfs(fd.as_raw_fd(), sfs.as_mut_ptr()) };
    if rc != 0 {
        return Err(PlatformError::Io(io::Error::last_os_error()));
    }
    // SAFETY: `fstatfs` succeeded and initialized `sfs`.
    let sfs = unsafe { sfs.assume_init() };
    let local = (sfs.f_flags & libc::MNT_LOCAL as u32) != 0;
    let rootfs = (sfs.f_flags & libc::MNT_ROOTFS as u32) != 0;
    if !local || rootfs {
        return Err(PlatformError::PosixUnsupported(
            PosixPermissionsUnsupported::RootOrVolume,
        ));
    }
    Ok(())
}
