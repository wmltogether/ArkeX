//! Safe read and write of ordinary POSIX (`0o777`) permission bits for one local regular file or
//! directory on macOS.
//!
//! Uses a non-following file descriptor (`O_EVTONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`) so
//! checks and `fchmod` act on the same verified inode, preserving special mode bits (`0o7000`) and
//! never touching ownership, ACLs, BSD flags, symlinks, mount points, or descendants.

use std::ffi::CString;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path};

use crate::error::PlatformError;
use crate::types::{PosixPermissions, PosixPermissionsUnsupported};

/// Mask of ordinary owner, group, and other permission bits editable in Properties.
pub const ORDINARY_MODE_MASK: u16 = 0o777;
/// Mask of permission and special mode bits (`setuid`, `setgid`, `sticky`, `rwxrwxrwx`).
const FULL_MODE_MASK: u16 = 0o7777;

/// Reads ordinary POSIX permission bits and inode identity for one local regular file or
/// directory. Never follows symlinks.
pub fn read(path: &Path) -> Result<PosixPermissions, PlatformError> {
    let opened = open_verified(path)?;
    Ok(opened.snapshot)
}

/// Applies `new_mode` (ordinary `0o777` bits only) to `path` after verifying the opened file
/// descriptor still refers to `expected`, preserving special mode bits (`0o7000`), and returns the
/// refreshed on-disk permissions.
pub fn set(
    path: &Path,
    expected: PosixPermissions,
    new_mode: u16,
) -> Result<PosixPermissions, PlatformError> {
    if new_mode & !ORDINARY_MODE_MASK != 0 {
        return Err(PlatformError::PosixUnsupported(
            PosixPermissionsUnsupported::InvalidTarget,
        ));
    }
    let opened = open_verified(path)?;
    if opened.snapshot.dev != expected.dev
        || opened.snapshot.ino != expected.ino
        || opened.snapshot.is_dir != expected.is_dir
        || opened.snapshot.mode != expected.mode
    {
        return Err(PlatformError::PosixTargetChanged);
    }
    let preserved_special = opened.snapshot.full_mode & !ORDINARY_MODE_MASK;
    let target_mode = libc::mode_t::from(preserved_special | (new_mode & ORDINARY_MODE_MASK));
    // SAFETY: `opened.fd` is a valid open file descriptor verified as a local regular file or
    // directory; `fchmod` updates only its mode bits.
    let rc = unsafe { libc::fchmod(opened.fd.as_raw_fd(), target_mode) };
    if rc != 0 {
        return Err(PlatformError::Io(io::Error::last_os_error()));
    }
    let refreshed = fstat_fd(&opened.fd)?;
    snapshot_from_stat(&refreshed)
}

struct OpenedTarget {
    fd: OwnedFd,
    snapshot: PosixPermissions,
}

fn open_verified(path: &Path) -> Result<OpenedTarget, PlatformError> {
    validate_target_path(path)?;
    let lstat = fs::symlink_metadata(path)?;
    if lstat.file_type().is_symlink() {
        return Err(PlatformError::PosixUnsupported(
            PosixPermissionsUnsupported::Symlink,
        ));
    }
    if !lstat.is_file() && !lstat.is_dir() {
        return Err(PlatformError::PosixUnsupported(
            PosixPermissionsUnsupported::SpecialFile,
        ));
    }
    let parent = path.parent().ok_or(PlatformError::PosixUnsupported(
        PosixPermissionsUnsupported::RootOrVolume,
    ))?;
    // Follow symlinks on the parent directory (e.g. `/tmp` -> `/private/tmp`) while `open_no_follow`
    // strictly refuses any symlink at the target itself.
    let parent_meta = fs::metadata(parent)?;
    let fd = open_no_follow(path, lstat.is_dir())?;
    let stat = fstat_fd(&fd)?;
    let snapshot = snapshot_from_stat(&stat)?;
    if snapshot.dev != parent_meta.dev() {
        return Err(PlatformError::PosixUnsupported(
            PosixPermissionsUnsupported::RootOrVolume,
        ));
    }
    check_local_writable_mount(&fd)?;
    Ok(OpenedTarget { fd, snapshot })
}

fn validate_target_path(path: &Path) -> Result<(), PlatformError> {
    if !path.is_absolute()
        || path.components().any(|part| part == Component::ParentDir)
        || path.as_os_str().as_bytes().contains(&0)
    {
        return Err(PlatformError::PosixUnsupported(
            PosixPermissionsUnsupported::InvalidTarget,
        ));
    }
    if path.parent().is_none() {
        return Err(PlatformError::PosixUnsupported(
            PosixPermissionsUnsupported::RootOrVolume,
        ));
    }
    let last = path
        .as_os_str()
        .as_bytes()
        .rsplit(|byte| *byte == b'/')
        .next();
    if path.file_name().is_none() || matches!(last, Some(b"" | b"." | b"..")) {
        return Err(PlatformError::PosixUnsupported(
            PosixPermissionsUnsupported::InvalidTarget,
        ));
    }
    Ok(())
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

fn fstat_fd(fd: &OwnedFd) -> Result<libc::stat, PlatformError> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fd` is an open file descriptor and `stat` points to valid writable storage.
    let rc = unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) };
    if rc != 0 {
        return Err(PlatformError::Io(io::Error::last_os_error()));
    }
    // SAFETY: `fstat` succeeded and initialized `stat`.
    Ok(unsafe { stat.assume_init() })
}

fn snapshot_from_stat(stat: &libc::stat) -> Result<PosixPermissions, PlatformError> {
    let kind = stat.st_mode & libc::S_IFMT;
    let is_dir = match kind {
        libc::S_IFREG => false,
        libc::S_IFDIR => true,
        libc::S_IFLNK => {
            return Err(PlatformError::PosixUnsupported(
                PosixPermissionsUnsupported::Symlink,
            ));
        }
        _ => {
            return Err(PlatformError::PosixUnsupported(
                PosixPermissionsUnsupported::SpecialFile,
            ));
        }
    };
    let full_mode = stat.st_mode & FULL_MODE_MASK;
    Ok(PosixPermissions {
        mode: full_mode & ORDINARY_MODE_MASK,
        full_mode,
        dev: u64::try_from(stat.st_dev).unwrap_or(0),
        ino: stat.st_ino,
        is_dir,
    })
}

fn check_local_writable_mount(fd: &OwnedFd) -> Result<(), PlatformError> {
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

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;

    #[test]
    fn ordinary_file_and_directory_mode_changes_succeed_and_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("doc.txt");
        fs::write(&file, b"hello").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();

        let initial = read(&file).unwrap();
        assert_eq!(initial.mode, 0o644);
        assert_eq!(initial.full_mode, 0o644);
        assert!(!initial.is_dir);

        let updated = set(&file, initial, 0o600).unwrap();
        assert_eq!(updated.mode, 0o600);
        assert_eq!(updated.full_mode, 0o600);
        assert_eq!(fs::symlink_metadata(&file).unwrap().mode() & 0o777, 0o600);

        // Read-only (0o444) and write-only (0o200) files can still be updated through an opened fd.
        let ro = set(&file, updated, 0o444).unwrap();
        assert_eq!(ro.mode, 0o444);
        let wo = set(&file, ro, 0o200).unwrap();
        assert_eq!(wo.mode, 0o200);
        let restored = set(&file, wo, 0o644).unwrap();
        assert_eq!(restored.mode, 0o644);

        let sub = dir.path().join("folder");
        fs::create_dir(&sub).unwrap();
        let child = sub.join("child.txt");
        fs::write(&child, b"x").unwrap();
        fs::set_permissions(&child, fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();

        let sub_initial = read(&sub).unwrap();
        assert!(sub_initial.is_dir);
        assert_eq!(sub_initial.mode, 0o755);

        let sub_ro = set(&sub, sub_initial, 0o555).unwrap();
        assert_eq!(sub_ro.mode, 0o555);
        let sub_updated = set(&sub, sub_ro, 0o700).unwrap();
        assert_eq!(sub_updated.mode, 0o700);
        assert_eq!(fs::symlink_metadata(&sub).unwrap().mode() & 0o777, 0o700);
        // Descendants are never touched.
        assert_eq!(fs::symlink_metadata(&child).unwrap().mode() & 0o777, 0o644);
    }

    #[test]
    fn inaccessible_file_reports_permission_denied() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("locked.txt");
        fs::write(&file, b"secret").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();

        let err = read(&file);
        // Restore permissions so tempdir cleanup always succeeds.
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        match err {
            Err(PlatformError::Io(io_err)) => {
                assert_eq!(io_err.kind(), io::ErrorKind::PermissionDenied);
            }
            other => panic!("expected PermissionDenied, got {other:?}"),
        }
    }

    #[test]
    fn fifo_and_system_volume_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("pipe");
        let c_pipe = CString::new(pipe.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c_pipe` is a valid NUL-terminated path in our temporary directory.
        assert_eq!(unsafe { libc::mkfifo(c_pipe.as_ptr(), 0o600) }, 0);
        assert!(matches!(
            read(&pipe),
            Err(PlatformError::PosixUnsupported(
                PosixPermissionsUnsupported::SpecialFile
            ))
        ));

        if Path::new("/System").exists() {
            assert!(matches!(
                read(Path::new("/System")),
                Err(PlatformError::PosixUnsupported(
                    PosixPermissionsUnsupported::RootOrVolume
                ))
            ));
        }
    }

    #[test]
    fn special_mode_bits_are_preserved_across_writes() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("sticky");
        fs::create_dir(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o1755)).unwrap();

        let initial = read(&folder).unwrap();
        assert_eq!(initial.mode, 0o755);
        assert_eq!(initial.full_mode, 0o1755);

        let updated = set(&folder, initial, 0o700).unwrap();
        assert_eq!(updated.mode, 0o700);
        assert_eq!(updated.full_mode, 0o1700);
        assert_eq!(
            fs::symlink_metadata(&folder).unwrap().mode() & 0o7777,
            0o1700
        );
    }

    #[test]
    fn external_chmod_on_same_inode_is_retained_and_observed_special_bits_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("drift.txt");
        fs::write(&file, b"content").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();

        let snapshot = read(&file).unwrap();
        assert_eq!(snapshot.mode, 0o644);

        // External chmod changes ordinary bits on the same inode: set() must refuse instead of
        // overwriting the external change.
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(
            set(&file, snapshot, 0o640),
            Err(PlatformError::PosixTargetChanged)
        ));
        assert_eq!(fs::symlink_metadata(&file).unwrap().mode() & 0o777, 0o600);

        // Fresh snapshot with an externally added sticky bit (same ordinary bits): set() succeeds
        // and preserves the observed special bit.
        let folder = dir.path().join("special");
        fs::create_dir(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        let folder_snap = read(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o1755)).unwrap();

        let updated = set(&folder, folder_snap, 0o750).unwrap();
        assert_eq!(updated.mode, 0o750);
        assert_eq!(updated.full_mode, 0o1750);
        assert_eq!(
            fs::symlink_metadata(&folder).unwrap().mode() & 0o7777,
            0o1750
        );
    }

    #[test]
    fn symlinks_are_rejected_without_touching_their_targets() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        let link = dir.path().join("link.txt");
        fs::write(&target, b"keep").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&target, &link).unwrap();

        assert!(matches!(
            read(&link),
            Err(PlatformError::PosixUnsupported(
                PosixPermissionsUnsupported::Symlink
            ))
        ));

        let target_snap = read(&target).unwrap();
        assert!(matches!(
            set(&link, target_snap, 0o600),
            Err(PlatformError::PosixUnsupported(
                PosixPermissionsUnsupported::Symlink
            ))
        ));
        assert_eq!(fs::symlink_metadata(&target).unwrap().mode() & 0o777, 0o644);
    }

    #[test]
    fn replaced_or_missing_targets_are_rejected_safely() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, b"first").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let snapshot = read(&path).unwrap();

        // Replace with a distinct inode at the same path.
        let replacement = dir.path().join("b.txt");
        fs::write(&replacement, b"second").unwrap();
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o640)).unwrap();
        fs::rename(&replacement, &path).unwrap();

        assert!(matches!(
            set(&path, snapshot, 0o600),
            Err(PlatformError::PosixTargetChanged)
        ));
        assert_eq!(fs::symlink_metadata(&path).unwrap().mode() & 0o777, 0o640);

        // Missing target reports NotFound.
        fs::remove_file(&path).unwrap();
        match set(&path, snapshot, 0o600) {
            Err(PlatformError::Io(err)) => assert_eq!(err.kind(), io::ErrorKind::NotFound),
            other => panic!("expected NotFound I/O error, got {other:?}"),
        }
    }

    #[test]
    fn root_and_special_bits_input_are_rejected() {
        assert!(matches!(
            read(Path::new("/")),
            Err(PlatformError::PosixUnsupported(
                PosixPermissionsUnsupported::RootOrVolume
            ))
        ));
        assert!(matches!(
            read(Path::new("relative.txt")),
            Err(PlatformError::PosixUnsupported(
                PosixPermissionsUnsupported::InvalidTarget
            ))
        ));

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("plain.txt");
        fs::write(&file, b"ok").unwrap();
        let snap = read(&file).unwrap();
        assert!(matches!(
            set(&file, snap, 0o4755),
            Err(PlatformError::PosixUnsupported(
                PosixPermissionsUnsupported::InvalidTarget
            ))
        ));
    }
}
