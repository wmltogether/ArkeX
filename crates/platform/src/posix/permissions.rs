// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Identity-checked POSIX permission editing shared by native filesystem adapters.

use std::fs::{self, File};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path};

use crate::error::PlatformError;
use crate::types::{PosixPermissions, PosixPermissionsUnsupported};

/// Ordinary owner, group and other bits exposed by Properties.
pub const ORDINARY_MODE_MASK: u16 = 0o777;
const FULL_MODE_MASK: u32 = 0o7777;

pub(crate) trait Backend {
    fn open(&self, path: &Path, is_dir: bool) -> Result<OwnedFd, PlatformError>;
    fn check_mount(&self, path: &Path, file: &File) -> Result<(), PlatformError>;
    fn set_mode(&self, file: &File, mode: u16) -> Result<(), PlatformError>;
}

pub(crate) fn read(path: &Path, backend: &impl Backend) -> Result<PosixPermissions, PlatformError> {
    Ok(open_verified(path, backend)?.snapshot)
}

pub(crate) fn set(
    path: &Path,
    expected: PosixPermissions,
    mode: u16,
    backend: &impl Backend,
) -> Result<PosixPermissions, PlatformError> {
    if mode & !ORDINARY_MODE_MASK != 0 {
        return Err(PlatformError::PosixUnsupported(
            PosixPermissionsUnsupported::InvalidTarget,
        ));
    }
    let opened = open_verified(path, backend)?;
    let current = opened.snapshot;
    if current.dev != expected.dev
        || current.ino != expected.ino
        || current.is_dir != expected.is_dir
        || current.mode != expected.mode
    {
        return Err(PlatformError::PosixTargetChanged);
    }
    let special = current.full_mode & !ORDINARY_MODE_MASK;
    backend.set_mode(&opened.file, special | mode)?;
    snapshot(&opened.file.metadata()?)
}

struct OpenedTarget {
    file: File,
    snapshot: PosixPermissions,
}

fn open_verified(path: &Path, backend: &impl Backend) -> Result<OpenedTarget, PlatformError> {
    validate_target_path(path)?;
    let metadata = fs::symlink_metadata(path)?;
    validate_kind(&metadata)?;
    let parent = path.parent().ok_or(PlatformError::PosixUnsupported(
        PosixPermissionsUnsupported::RootOrVolume,
    ))?;
    let parent_metadata = fs::metadata(parent)?;
    let file = File::from(backend.open(path, metadata.is_dir())?);
    let snapshot = snapshot(&file.metadata()?)?;
    if snapshot.dev != parent_metadata.dev() {
        return Err(PlatformError::PosixUnsupported(
            PosixPermissionsUnsupported::RootOrVolume,
        ));
    }
    backend.check_mount(path, &file)?;
    Ok(OpenedTarget { file, snapshot })
}

fn validate_kind(metadata: &fs::Metadata) -> Result<(), PlatformError> {
    let unsupported = if metadata.file_type().is_symlink() {
        Some(PosixPermissionsUnsupported::Symlink)
    } else if !metadata.is_file() && !metadata.is_dir() {
        Some(PosixPermissionsUnsupported::SpecialFile)
    } else {
        None
    };
    match unsupported {
        Some(reason) => Err(PlatformError::PosixUnsupported(reason)),
        None => Ok(()),
    }
}

fn snapshot(metadata: &fs::Metadata) -> Result<PosixPermissions, PlatformError> {
    validate_kind(metadata)?;
    let full_mode = (metadata.mode() & FULL_MODE_MASK) as u16;
    Ok(PosixPermissions {
        mode: full_mode & ORDINARY_MODE_MASK,
        full_mode,
        dev: metadata.dev(),
        ino: metadata.ino(),
        is_dir: metadata.is_dir(),
    })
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

#[cfg(test)]
mod tests {
    use std::io;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;
    #[cfg(target_os = "linux")]
    use crate::linux::permissions::{read, set};
    #[cfg(target_os = "macos")]
    use crate::macos::permissions::{read, set};
    use std::ffi::CString;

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

    #[cfg(target_os = "macos")]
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

        #[cfg(target_os = "macos")]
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
