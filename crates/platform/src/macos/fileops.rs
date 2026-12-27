// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Local file operations for the macOS shell.

mod aliases;
mod copy;
#[cfg(test)]
mod tests;
mod trash;

use std::borrow::Cow;
use std::ffi::OsString;
use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::{ffi::OsStrExt as _, fs::MetadataExt as _, fs::OpenOptionsExt as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;

use arke_core::failure::FailReason;

use crate::error::PlatformError;
use crate::shell_new::NewFill;
use crate::types::{
    FileOp, Found, ItemFailure, Landing, OpOutcome, OpProgress, Placed, PutBack, Seen, SettledOp,
    Undo,
};

pub use self::aliases::{alias_target, create_aliases};
use self::copy::{copy_item, native_path, rename_exclusive};

/// Publishes a completed same-volume staging item without replacing an existing destination.
pub fn publish_staged_item(
    staged: &std::path::Path,
    destination: &std::path::Path,
) -> std::io::Result<()> {
    rename_exclusive(staged, destination)
}
/// Copies one item to a new owned staging path, preserving native metadata and cancellation.
pub fn copy_to_staging(from: &Path, to: &Path, progress: &OpProgress) -> io::Result<()> {
    copy_item(
        from,
        to,
        fs::symlink_metadata(from)?.is_dir(),
        false,
        progress,
    )
}

pub use self::trash::empty_trash;
use self::trash::trash_item;

type Outcome = Result<OpOutcome, PlatformError>;

/// Carries out the file operations after the app has resolved any conflicts.
pub fn perform(op: &SettledOp, progress: &OpProgress) -> (Outcome, Option<Undo>) {
    let mut batch = Batch::new(progress);
    match &op.op {
        FileOp::NewFolder { parent, name } | FileOp::NewFile { parent, name } => {
            batch.item(parent, || {
                let path = named(parent, name)?;
                if matches!(&op.op, FileOp::NewFolder { .. }) {
                    fs::create_dir(&path)?;
                } else {
                    OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&path)?;
                }
                Ok(Change::Created(path))
            });
        }
        FileOp::Rename { path, new_name } => {
            batch.item(path, || rename_item(path, new_name));
        }
        FileOp::RenameMany { items } => {
            for (path, name) in items {
                if !batch.item(path, || rename_item(path, name)) {
                    break;
                }
            }
        }
        FileOp::Copy { .. } | FileOp::Move { .. } => {
            for item in &op.items {
                if !batch.item(&item.source, || transfer_item(item, op, progress)) {
                    break;
                }
            }
            if !batch.cancelled && op.is_move() {
                for folder in &op.emptied {
                    if check_cancel(progress).is_err() {
                        batch.cancelled = true;
                        break;
                    }
                    if let Err(error) = check_item(folder).and_then(|()| fs::remove_dir(folder))
                        && !matches!(
                            error.kind(),
                            ErrorKind::DirectoryNotEmpty | ErrorKind::NotFound
                        )
                    {
                        batch.failed.push(failure(folder, &error));
                    }
                }
            }
        }
        FileOp::Delete {
            paths,
            recycle: true,
        } => {
            for path in paths {
                if !batch.item(path, || recycle_item(path)) {
                    break;
                }
            }
        }
        FileOp::Delete { recycle: false, .. } => return (Err(PlatformError::Unsupported), None),
    }
    batch.finish()
}

/// Atomically creates and fills a new file without overwriting existing entries or following
/// symlinks at the destination path.
pub fn create_filled_file(
    parent: &Path,
    name: &str,
    fill: &NewFill,
    progress: &OpProgress,
) -> (Outcome, Option<Undo>) {
    create_filled_file_with(parent, name, fill, progress, rename_exclusive)
}

fn create_filled_file_with(
    parent: &Path,
    name: &str,
    fill: &NewFill,
    progress: &OpProgress,
    publish: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> (Outcome, Option<Undo>) {
    if matches!(fill, NewFill::Command(_)) {
        return (Err(PlatformError::Unsupported), None);
    }
    let mut batch = Batch::new(progress);
    let target_hint = parent.join(name);
    batch.item(&target_hint, || {
        let target = named(parent, name)?;
        let bytes = fill_bytes(fill)?;
        check_cancel(progress)?;
        let staging = stage_in(parent)?;
        let staged = staging.path().join("item");
        let mut handle = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)?;
        if !bytes.is_empty() {
            handle.write_all(&bytes)?;
            handle.flush()?;
        }
        drop(handle);
        check_cancel(progress)?;
        publish(&staged, &target)?;
        Ok(Change::Created(target))
    });
    batch.finish()
}

/// Writes initial content into a newly created empty regular file without following symlinks or
/// blocking on non-regular files such as FIFOs.
pub fn fill_new_file(path: &Path, fill: &NewFill) -> Result<(), PlatformError> {
    check_item(path)?;
    if matches!(fill, NewFill::Empty) {
        return Ok(());
    }
    if matches!(fill, NewFill::Command(_)) {
        return Err(PlatformError::Unsupported);
    }
    let bytes = fill_bytes(fill)?;
    // O_NONBLOCK prevents opening a FIFO from hanging waiting for a reader before the regular-file
    // descriptor check runs.
    let mut handle = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = handle.metadata()?;
    if !metadata.is_file() {
        return Err(
            io::Error::new(ErrorKind::InvalidInput, "destination is not a regular file").into(),
        );
    }
    if metadata.len() != 0 {
        return Err(
            io::Error::new(ErrorKind::AlreadyExists, "destination file is not empty").into(),
        );
    }
    handle.write_all(&bytes)?;
    handle.flush()?;
    Ok(())
}

fn fill_bytes(fill: &NewFill) -> io::Result<Cow<'_, [u8]>> {
    match fill {
        NewFill::Empty => Ok(Cow::Borrowed(&[])),
        NewFill::Data(bytes) => Ok(Cow::Borrowed(bytes.as_slice())),
        NewFill::Template(template) => fs::read(template).map(Cow::Owned),
        NewFill::Command(_) => Err(ErrorKind::Unsupported.into()),
    }
}

/// Recycles items created by an operation or puts moved, renamed and trashed items back.
pub fn restore(undo: &Undo, progress: &OpProgress) -> Outcome {
    let mut batch = Batch::new(progress);
    match undo {
        Undo::Remove(paths) => {
            for path in paths {
                if !batch.item(path, || recycle_item(path)) {
                    break;
                }
            }
        }
        Undo::PutBack(items) => {
            for item in items.iter().rev() {
                let current = Path::new(&item.now);
                if !batch.item(current, || {
                    let target = named(&item.parent, &item.name)?;
                    check_item(current)?;
                    fs::symlink_metadata(current)?;
                    fs::create_dir_all(&item.parent)?;
                    // A move back to the original name also handles case-only renames.
                    match rename_path(current, &target) {
                        Err(err) if err.raw_os_error() == Some(libc::EXDEV) => {
                            copy_to(current, &target, &[], true, false, progress)?;
                        }
                        result => result?,
                    }
                    Ok(Change::Done)
                }) {
                    break;
                }
            }
        }
    }
    batch.finish().0
}

enum Change {
    Done,
    Created(PathBuf),
    Relocated(PathBuf),
}

struct Batch<'a> {
    progress: &'a OpProgress,
    failed: Vec<ItemFailure>,
    created: Vec<PathBuf>,
    relocated: Vec<PutBack>,
    cancelled: bool,
}

impl<'a> Batch<'a> {
    const fn new(progress: &'a OpProgress) -> Self {
        Self {
            progress,
            failed: Vec::new(),
            created: Vec::new(),
            relocated: Vec::new(),
            cancelled: false,
        }
    }

    fn item(&mut self, path: &Path, work: impl FnOnce() -> io::Result<Change>) -> bool {
        match check_cancel(self.progress).and_then(|()| work()) {
            Ok(change) => {
                match change {
                    Change::Done => {}
                    Change::Created(path) => self.created.push(path),
                    Change::Relocated(now) => {
                        if let (Some(parent), Some(name), Some(now)) = (
                            path.parent(),
                            path.file_name().and_then(|name| name.to_str()),
                            now.to_str(),
                        ) {
                            self.relocated.push(PutBack {
                                now: now.to_owned(),
                                parent: parent.to_path_buf(),
                                name: name.to_owned(),
                            });
                        }
                    }
                }
                self.progress.done.fetch_add(1, Relaxed);
            }
            Err(error) if error.raw_os_error() == Some(libc::ECANCELED) => self.cancelled = true,
            Err(error) => self.failed.push(failure(path, &error)),
        }
        !self.cancelled
    }

    fn finish(self) -> (Outcome, Option<Undo>) {
        let undo = if self.created.is_empty() {
            (!self.relocated.is_empty()).then_some(Undo::PutBack(self.relocated))
        } else {
            Some(Undo::Remove(self.created))
        };
        let outcome = match (self.cancelled, self.failed.is_empty()) {
            (true, true) => Ok(OpOutcome::Cancelled),
            (false, true) => Ok(OpOutcome::Done),
            (true, false) => Err(PlatformError::Stopped {
                partial: None,
                failed: self.failed,
            }),
            (false, false) => Err(PlatformError::Items {
                failed: self.failed,
            }),
        };
        (outcome, undo)
    }
}

fn failure(path: &Path, error: &io::Error) -> ItemFailure {
    let reason = match error.raw_os_error() {
        Some(libc::ENOSPC | libc::EDQUOT) => FailReason::DiskFull,
        Some(libc::ENAMETOOLONG) => {
            if path.components().any(|part| {
                matches!(part, Component::Normal(name) if name.as_encoded_bytes().len() > 255)
            }) {
                FailReason::NameTooLong
            } else {
                FailReason::PathTooLong
            }
        }
        Some(libc::EFBIG) => FailReason::TooBigForDrive,
        Some(libc::EBUSY) => FailReason::InUse,
        Some(libc::ENODEV | libc::ENXIO) => FailReason::DriveGone,
        Some(libc::ENETDOWN | libc::ENETUNREACH | libc::EHOSTDOWN | libc::EHOSTUNREACH) => {
            FailReason::Offline
        }
        _ => match error.kind() {
            ErrorKind::PermissionDenied => FailReason::AccessDenied,
            ErrorKind::ReadOnlyFilesystem => FailReason::ReadOnly,
            ErrorKind::AlreadyExists => FailReason::NameTaken,
            ErrorKind::NotFound => FailReason::Gone,
            _ => FailReason::Other,
        },
    };
    ItemFailure::new(path.to_path_buf(), reason, error.to_string())
}

fn check_cancel(progress: &OpProgress) -> io::Result<()> {
    progress.wait_if_paused();
    if progress.cancel.load(Relaxed) {
        return Err(io::Error::from_raw_os_error(libc::ECANCELED));
    }
    Ok(())
}

fn check_absolute(path: &Path) -> io::Result<()> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(())
}

fn check_item(path: &Path) -> io::Result<()> {
    check_absolute(path)?;
    let last = path
        .as_os_str()
        .as_bytes()
        .rsplit(|byte| *byte == b'/')
        .next();
    if path.file_name().is_none() || matches!(last, Some(b"" | b"." | b"..")) {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(())
}

fn named(parent: &Path, name: &str) -> io::Result<PathBuf> {
    check_absolute(parent)?;
    arke_core::path::validate_posix_file_name(name)
        .map_err(|error| io::Error::new(ErrorKind::InvalidInput, error))?;
    Ok(parent.join(name))
}

fn parent_of(path: &Path) -> io::Result<&Path> {
    path.parent().ok_or_else(|| ErrorKind::InvalidInput.into())
}

fn recycle_item(path: &Path) -> io::Result<Change> {
    check_item(path)?;
    let directory = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata.is_dir(),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Change::Done),
        Err(error) => return Err(error),
    };
    match trash_item(path, directory) {
        Ok(location) => Ok(location.map_or(Change::Done, Change::Relocated)),
        Err(error) if error.kind() == ErrorKind::NotFound => match fs::symlink_metadata(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Change::Done),
            _ => Err(error),
        },
        Err(error) => Err(error),
    }
}

fn rename_item(path: &Path, name: &str) -> io::Result<Change> {
    let target = named(parent_of(path)?, name)?;
    rename_path(path, &target)?;
    Ok(if target == path {
        Change::Done
    } else {
        Change::Relocated(target)
    })
}

fn identity(metadata: &Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}

const VOLUME_UUID_LENGTH: usize = 16;

/// A folder's file system identity: the durable volume UUID where the file system supplies one,
/// and the device/inode pair otherwise. Device numbers and inodes can repeat across separately
/// attached APFS volumes, so the UUID is the identity that survives a replacement.
#[derive(Clone, Copy, Eq, PartialEq)]
struct FolderIdentity {
    device: u64,
    inode: u64,
    volume: Option<[u8; VOLUME_UUID_LENGTH]>,
}

impl FolderIdentity {
    fn read(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            volume: volume_uuid(path)?,
        })
    }

    fn verify(self, observed: Self) -> io::Result<()> {
        let same_volume = match (self.volume, observed.volume) {
            (Some(expected), Some(observed)) => expected == observed,
            // Device numbers repeat across volumes, so only file systems that consistently expose
            // no volume UUID may use the device fallback.
            (None, None) => self.device == observed.device,
            // A UUID appearing or disappearing is not evidence that the volume stayed the same.
            (Some(_), None) | (None, Some(_)) => {
                return Err(io::Error::from_raw_os_error(libc::ENODEV));
            }
        };
        if !same_volume {
            // The path resolves on another file system: its mount was removed or replaced.
            return Err(io::Error::from_raw_os_error(libc::ENODEV));
        }
        if self.inode != observed.inode {
            return Err(io::Error::other(
                "the destination folder was replaced during the operation",
            ));
        }
        Ok(())
    }
}

fn volume_uuid(path: &Path) -> io::Result<Option<[u8; VOLUME_UUID_LENGTH]>> {
    let path = native_path(path)?;
    let mut attributes = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut buffer = [0u8; 4 + VOLUME_UUID_LENGTH];
    // SAFETY: The path is a live NUL-terminated string, `attributes` has Darwin's attrlist layout,
    // and `buffer` is writable for its whole length. getattrlist writes at most that length.
    let status = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            (&raw mut attributes).cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            0,
        )
    };
    if status != 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            // devfs and some non-native file systems have no volume UUID.
            Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL) => Ok(None),
            _ => Err(error),
        };
    }
    let mut length = [0u8; 4];
    length.copy_from_slice(&buffer[..4]);
    if (u32::from_ne_bytes(length) as usize) < buffer.len() {
        return Ok(None);
    }
    let mut volume = [0u8; VOLUME_UUID_LENGTH];
    volume.copy_from_slice(&buffer[4..]);
    Ok((volume != [0; VOLUME_UUID_LENGTH]).then_some(volume))
}

/// The destination folder as the staged transfer first saw it. A volume unmounted or a folder
/// replaced under the same path must not receive the staged copy or retire its source.
struct Destination {
    path: PathBuf,
    folder: FolderIdentity,
}

impl Destination {
    fn capture(path: &Path) -> io::Result<Self> {
        Ok(Self {
            path: path.to_path_buf(),
            folder: FolderIdentity::read(path)?,
        })
    }

    fn verify(&self) -> io::Result<()> {
        self.folder.verify(FolderIdentity::read(&self.path)?)
    }
}

fn rename_path(from: &Path, to: &Path) -> io::Result<()> {
    check_item(from)?;
    if from == to {
        return fs::symlink_metadata(from).map(|_| ());
    }
    match rename_exclusive(from, to) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists && from.parent() == to.parent() => {
            if identity(&fs::symlink_metadata(from)?) != identity(&fs::symlink_metadata(to)?) {
                return Err(error);
            }
            with_held_item(from, |held| rename_exclusive(held, to)).map_err(Into::into)
        }
        result => result,
    }
}

fn transfer_item(item: &Placed, op: &SettledOp, progress: &OpProgress) -> io::Result<Change> {
    check_item(&item.source)?;
    let target = match &item.landing {
        Landing::Renamed(name) => named(&item.folder, name)?,
        Landing::Duplicate => duplicate(&item.source, &item.folder)?,
        Landing::Free | Landing::Replaces => item.target().ok_or(ErrorKind::InvalidInput)?,
    };
    check_item(&target)?;
    let allowed = if item.landing == Landing::Replaces {
        op.replaced.as_slice()
    } else {
        &[]
    };
    if op.is_move() {
        match publish(&item.source, &target, allowed) {
            Ok(()) => return Ok(Change::Relocated(target)),
            Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {}
            Err(error) => return Err(error),
        }
    }
    copy_to(
        &item.source,
        &target,
        allowed,
        op.is_move(),
        op.drop_properties,
        progress,
    )?;
    Ok(if op.is_move() {
        Change::Relocated(target)
    } else {
        Change::Created(target)
    })
}

fn duplicate(source: &Path, folder: &Path) -> io::Result<PathBuf> {
    check_absolute(folder)?;
    let stem = source.file_stem().ok_or(ErrorKind::InvalidInput)?;
    for number in 2..10_000 {
        let mut name = OsString::from(stem);
        name.push(format!(" ({number})"));
        if let Some(extension) = source.extension() {
            name.push(".");
            name.push(extension);
        }
        let target = folder.join(name);
        match fs::symlink_metadata(&target) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(target),
            Err(error) => return Err(error),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

fn stage_in(folder: &Path) -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(".arkex-fileop-")
        .tempdir_in(folder)
}

/// Whether a failed held-item operation restored the original path or had to retain it.
enum HeldError {
    /// The original is back at its path, or was never moved.
    Restored(io::Error),
    /// The rollback failed; the error names where the original is retained.
    Retained(io::Error),
}

impl From<HeldError> for io::Error {
    fn from(error: HeldError) -> Self {
        match error {
            HeldError::Restored(error) | HeldError::Retained(error) => error,
        }
    }
}

fn with_held_item<T>(
    path: &Path,
    work: impl FnOnce(&Path) -> io::Result<T>,
) -> Result<T, HeldError> {
    let stage =
        stage_in(parent_of(path).map_err(HeldError::Restored)?).map_err(HeldError::Restored)?;
    let held = stage.path().join("item");
    rename_exclusive(path, &held).map_err(HeldError::Restored)?;
    // Retain the original on an interrupted rollback, including unwinding.
    let stage = stage.keep();
    let outcome = match work(&held) {
        Ok(value) => Ok(value),
        Err(error) => {
            if let Err(rollback) = rename_exclusive(&held, path) {
                return Err(HeldError::Retained(io::Error::other(format!(
                    "{error}; could not restore the original ({rollback}). It is at {}",
                    held.display()
                ))));
            }
            Err(HeldError::Restored(error))
        }
    };
    if outcome.is_ok() {
        let removed = match fs::symlink_metadata(&held) {
            Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(&held),
            Ok(_) => fs::remove_file(&held),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = removed {
            return Err(HeldError::Retained(io::Error::new(
                error.kind(),
                format!(
                    "could not remove the original ({error}). Remaining items are at {}",
                    held.display()
                ),
            )));
        }
    }
    if let Err(error) = fs::remove_dir(&stage) {
        log::warn!("could not remove a file operation staging directory: {error}");
    }
    outcome
}

fn matches_replacement(target: &Path, metadata: &Metadata, allowed: &[Seen]) -> bool {
    metadata.is_file()
        && allowed.iter().any(|item| {
            item.path == target
                && item.is(&Found {
                    is_dir: false,
                    size: metadata.len(),
                    modified: metadata.modified().ok(),
                })
        })
}

fn publish(staged: &Path, target: &Path, allowed: &[Seen]) -> io::Result<()> {
    match rename_exclusive(staged, target) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists && !allowed.is_empty() => {
            let observed = fs::symlink_metadata(target)?;
            if !matches_replacement(target, &observed, allowed) {
                return Err(error);
            }
            with_held_item(target, |held| {
                if Revision::from(&fs::symlink_metadata(held)?) != Revision::from(&observed) {
                    return Err(ErrorKind::AlreadyExists.into());
                }
                rename_exclusive(staged, target)
            })
            .map_err(Into::into)
        }
        result => result,
    }
}

fn copy_to(
    source: &Path,
    target: &Path,
    allowed: &[Seen],
    moving: bool,
    drop_properties: bool,
    progress: &OpProgress,
) -> io::Result<()> {
    let metadata = fs::symlink_metadata(source)?;
    let folder = parent_of(target)?;
    let destination = Destination::capture(folder)?;
    if metadata.is_dir() {
        let source_id = identity(&metadata);
        for ancestor in folder.canonicalize()?.ancestors() {
            if identity(&fs::metadata(ancestor)?) == source_id {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "cannot copy a directory inside itself",
                ));
            }
        }
    } else if !metadata.is_file() && !metadata.is_symlink() {
        return Err(ErrorKind::Unsupported.into());
    }
    let snapshot = if moving {
        Some(source_snapshot(source, &metadata, progress)?)
    } else {
        None
    };
    destination.verify()?;
    let stage = stage_in(folder)?;
    let staged = stage.path().join("item");
    copy_item(
        source,
        &staged,
        metadata.is_dir(),
        drop_properties,
        progress,
    )?;
    check_cancel(progress)?;
    if let Some(snapshot) = &snapshot {
        check_snapshot(source, snapshot)?;
    }
    destination.verify()?;
    let complete = identity(&fs::symlink_metadata(&staged)?);
    publish(&staged, target, allowed)?;
    if let Some(snapshot) = snapshot {
        retire(source, &snapshot, &destination, target, complete)?;
    } else {
        verify_published(&destination, target, complete)?;
    }
    Ok(())
}

fn verify_published(
    destination: &Destination,
    target: &Path,
    complete: (u64, u64),
) -> io::Result<()> {
    destination.verify()?;
    if identity(&fs::symlink_metadata(target)?) != complete {
        return Err(io::Error::other(
            "the staged copy is no longer at the destination",
        ));
    }
    Ok(())
}

/// Holds the source while its final snapshot and the published destination are checked, then
/// removes it. A failed check restores the source when the rollback succeeds; a failed rollback
/// keeps it at the recovery path named by the returned error. The destination check stays inside
/// the held phase because the source snapshot can take long enough for a volume to disappear.
fn retire(
    source: &Path,
    snapshot: &[(PathBuf, Revision)],
    destination: &Destination,
    target: &Path,
    complete: (u64, u64),
) -> io::Result<()> {
    let outcome = with_held_item(source, |held| {
        check_snapshot(held, snapshot)?;
        verify_published(destination, target, complete)
    });
    retirement_error(outcome, target, || {
        verify_published(destination, target, complete)
    })
}

fn retirement_error(
    outcome: Result<(), HeldError>,
    target: &Path,
    verify: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    match outcome {
        Ok(()) => Ok(()),
        // A retained original is named only in this error; a destination failure must not replace it.
        Err(HeldError::Retained(error)) => match verify() {
            Ok(()) => Err(io::Error::other(format!(
                "The destination copy was kept at {}. {error}",
                target.display()
            ))),
            Err(_) => Err(error),
        },
        Err(HeldError::Restored(error)) => match verify() {
            // The source is back; an unavailable destination is reported with its own typed error.
            Ok(()) => Err(io::Error::other(format!(
                "The destination copy was kept at {}. The source could not be removed: {error}",
                target.display()
            ))),
            Err(destination_error) => Err(destination_error),
        },
    }
}

#[derive(Eq, PartialEq)]
struct Revision {
    identity: (u64, u64),
    size: u64,
    modified: (i64, i64),
}

impl From<&Metadata> for Revision {
    fn from(metadata: &Metadata) -> Self {
        Self {
            identity: identity(metadata),
            size: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
        }
    }
}

fn source_snapshot(
    root: &Path,
    root_metadata: &Metadata,
    progress: &OpProgress,
) -> io::Result<Vec<(PathBuf, Revision)>> {
    let mut snapshot = Vec::new();
    let mut paths = vec![PathBuf::new()];
    while let Some(relative) = paths.pop() {
        check_cancel(progress)?;
        let path = if relative.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(&relative)
        };
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.dev() != root_metadata.dev() {
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                "cannot move a nested mount",
            ));
        }
        if metadata.is_dir() {
            for child in fs::read_dir(&path)? {
                paths.push(relative.join(child?.file_name()));
            }
        }
        snapshot.push((relative, Revision::from(&metadata)));
    }
    Ok(snapshot)
}

fn check_snapshot(root: &Path, snapshot: &[(PathBuf, Revision)]) -> io::Result<()> {
    for (relative, revision) in snapshot {
        let path = if relative.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(relative)
        };
        if Revision::from(&fs::symlink_metadata(path)?) != *revision {
            return Err(io::Error::other("source changed during the move"));
        }
    }
    Ok(())
}
