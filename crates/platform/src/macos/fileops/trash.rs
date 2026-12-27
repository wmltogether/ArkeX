// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::ffi::{CStr, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use objc2::rc::autoreleasepool;
use objc2_foundation::{
    NSCocoaErrorDomain, NSError, NSFileManager, NSFileNoSuchFileError as FILE_MISSING,
    NSFileReadNoPermissionError as READ_DENIED, NSFileReadNoSuchFileError as READ_MISSING,
    NSFileWriteNoPermissionError as WRITE_DENIED, NSFileWriteOutOfSpaceError as DISK_FULL,
    NSFileWriteVolumeReadOnlyError as READ_ONLY_VOLUME, NSPOSIXErrorDomain, NSURL,
    NSUnderlyingErrorKey, NSUserCancelledError as USER_CANCELLED,
};

use super::copy::native_path;

/// Asks Finder to empty the user's Trash across mounted volumes. Call on a worker
/// after confirmation, since macOS may wait for Automation consent.
pub fn empty_trash() -> io::Result<()> {
    use objc2_foundation::{NSAppleEventDescriptor as Event, NSAppleEventSendOptions, ns_string};

    autoreleasepool(|_| {
        let finder = Event::descriptorWithBundleIdentifier(ns_string!("com.apple.finder"));
        // Finder.sdef declares "empty" as fndrempt with an optional direct parameter.
        let event = Event::appleEventWithEventClass_eventID_targetDescriptor_returnID_transactionID(
            u32::from_be_bytes(*b"fndr"),
            u32::from_be_bytes(*b"empt"),
            Some(&finder),
            -1,
            0,
        );
        let status = match event
            .sendEventWithOptions_timeout_error(NSAppleEventSendOptions::DefaultOptions, 120.0)
        {
            Ok(reply) => reply
                .paramDescriptorForKeyword(u32::from_be_bytes(*b"errn"))
                .map_or(0, |code| code.int32Value() as isize),
            Err(error) => error.code(),
        };
        finder_result(status)
    })
}

fn finder_result(status: isize) -> io::Result<()> {
    match status {
        0 | -128 => Ok(()), // Finder's userCanceledErr needs no second alert.
        -1743 | -1744 => Err(io::ErrorKind::PermissionDenied.into()),
        _ => Err(io::Error::other(format!("Finder returned {status}"))),
    }
}

#[test]
fn finder_cancellation_is_silent_but_denial_and_failures_are_reported() {
    for code in [0, -128] {
        assert!(finder_result(code).is_ok());
    }
    for code in [-1743, -1744] {
        assert_eq!(
            finder_result(code).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }
    assert!(finder_result(-1712).is_err());
}

fn trash_error(error: &NSError) -> io::Error {
    let domain = error.domain();
    // SAFETY: Foundation exports this immutable, process-lifetime error domain string.
    let posix = unsafe { NSPOSIXErrorDomain };
    // SAFETY: Foundation exports this immutable, process-lifetime error domain string.
    let cocoa = unsafe { NSCocoaErrorDomain };
    if domain.isEqualToString(posix)
        && let Ok(code) = i32::try_from(error.code())
    {
        return io::Error::from_raw_os_error(code);
    }
    if domain.isEqualToString(cocoa) {
        let code = match error.code() {
            USER_CANCELLED => Some(libc::ECANCELED),
            FILE_MISSING | READ_MISSING => Some(libc::ENOENT),
            READ_DENIED | WRITE_DENIED => Some(libc::EACCES),
            DISK_FULL => Some(libc::ENOSPC),
            READ_ONLY_VOLUME => Some(libc::EROFS),
            _ => None,
        };
        if let Some(code) = code {
            return io::Error::from_raw_os_error(code);
        }
        // SAFETY: Foundation exports this immutable, process-lifetime dictionary key.
        let key = unsafe { NSUnderlyingErrorKey };
        if let Some(underlying) = error.userInfo().objectForKey(key)
            && let Ok(underlying) = underlying.downcast::<NSError>()
            && underlying.domain().isEqualToString(posix)
            && let Ok(code) = i32::try_from(underlying.code())
        {
            return io::Error::from_raw_os_error(code);
        }
    }
    io::Error::other(error.localizedDescription().to_string())
}

pub(super) fn trash_item(path: &Path, directory: bool) -> io::Result<Option<PathBuf>> {
    let path = native_path(path)?;
    autoreleasepool(|_| {
        // SAFETY: The C string is live for the URL constructor; the path is absolute.
        let url = unsafe {
            NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(
                NonNull::from(path.as_bytes_with_nul()).cast(),
                directory,
                None,
            )
        };
        let mut location = None;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, Some(&mut location))
            .map_err(|error| trash_error(&error))?;
        Ok(location.filter(|url| url.isFileURL()).map(|url| {
            // SAFETY: The URL owns the NUL-terminated representation until its release.
            let path = unsafe { CStr::from_ptr(url.fileSystemRepresentation().as_ptr()) };
            PathBuf::from(OsStr::from_bytes(path.to_bytes()))
        }))
    })
}
