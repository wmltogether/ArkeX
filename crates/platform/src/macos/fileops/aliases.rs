// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Finder alias files, published without replacing an existing destination entry.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use arke_core::EntryKind;
use arke_core::fs::{Fs, RealFs};
use objc2::rc::{Retained, autoreleasepool};
use objc2_foundation::{
    NSArray, NSData, NSError, NSFileNoSuchFileError, NSFileReadNoPermissionError,
    NSFileReadNoSuchFileError, NSFileWriteFileExistsError, NSFileWriteNoPermissionError,
    NSFileWriteOutOfSpaceError, NSFileWriteVolumeReadOnlyError, NSNumber, NSURL,
    NSURLBookmarkCreationOptions, NSURLBookmarkResolutionOptions, NSURLIsAliasFileKey,
};

use super::copy::rename_exclusive;
use super::{Destination, check_absolute, failure, named, stage_in};
use crate::error::PlatformError;

/// Creates Finder aliases for existing local paths, using `label` for their localized names.
/// Occupied names receive a number. Successful items remain when other items fail, reported
/// through [`PlatformError::Items`]. Source files are never modified.
pub fn create_aliases(
    sources: &[PathBuf],
    dest: &Path,
    label: impl Fn(&str) -> String,
) -> Result<Vec<PathBuf>, PlatformError> {
    check_absolute(dest)?;
    let destination = Destination::capture(dest)?;
    let mut made = Vec::with_capacity(sources.len());
    let mut failed = Vec::new();
    for source in sources {
        match autoreleasepool(|_| create_alias(source, &destination, &label)) {
            Ok(path) => made.push(path),
            Err(error) => failed.push(failure(source, &error)),
        }
    }
    if failed.is_empty() {
        Ok(made)
    } else {
        Err(PlatformError::Items { failed })
    }
}

fn create_alias(
    source: &Path,
    destination: &Destination,
    label: &impl Fn(&str) -> String,
) -> io::Result<PathBuf> {
    check_absolute(source)?;
    fs::metadata(source)?;
    let source_url = file_url(source)?;
    let bookmark = source_url
        .bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
            NSURLBookmarkCreationOptions::SuitableForBookmarkFile
                | NSURLBookmarkCreationOptions::WithoutImplicitSecurityScope,
            None,
            None,
        )
        .map_err(|error| native_error(&error))?;
    let name = source
        .file_name()
        .map_or_else(|| "root".into(), |name| name.to_string_lossy());
    let base = label(&name);
    let first = named(&destination.path, &format!("{base}.alias"))?;
    destination.verify()?;
    let staging = stage_in(&destination.path)?;
    let staged = staging.path().join("item.alias");
    let staged_url = file_url(&staged)?;
    // Foundation overwrites the supplied URL. Only an owned staging path may be passed here.
    NSURL::writeBookmarkData_toURL_options_error(&bookmark, &staged_url, 0)
        .map_err(|error| native_error(&error))?;
    for number in 1..=10_000 {
        let target = if number == 1 {
            first.clone()
        } else {
            destination.path.join(format!("{base} ({number}).alias"))
        };
        destination.verify()?;
        match rename_exclusive(&staged, &target) {
            Ok(()) => return Ok(target),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

/// Resolves a Finder alias without displaying UI, mounting a volume or starting security-scope
/// access. Ordinary files and unavailable targets return an error.
pub fn alias_target(path: &Path) -> io::Result<PathBuf> {
    alias_target_with(path, &RealFs, |url| {
        NSURL::bookmarkDataWithContentsOfURL_error(url).map_err(|error| native_error(&error))
    })
}

fn alias_target_with(
    path: &Path,
    fs: &dyn Fs,
    read: impl FnOnce(&NSURL) -> io::Result<Retained<NSData>>,
) -> io::Result<PathBuf> {
    check_absolute(path)?;
    // Opening a dataless file can hydrate it. Recheck the current entry even when the listing
    // showed a local file. Foundation's alias key also matches symlinks.
    let entry = fs.stat(path)?;
    if entry.kind != EntryKind::File
        || entry.is_cloud_placeholder()
        || entry.mode & u32::from(libc::S_IFMT) != u32::from(libc::S_IFREG)
    {
        return Err(ErrorKind::InvalidData.into());
    }
    autoreleasepool(|_| {
        let url = file_url(path)?;
        // SAFETY: Foundation exports this immutable resource key on all supported versions.
        let key = unsafe { NSURLIsAliasFileKey };
        let values = url
            .resourceValuesForKeys_error(&NSArray::from_slice(&[key]))
            .map_err(|error| native_error(&error))?;
        if !values
            .objectForKey(key)
            .and_then(|value| value.downcast::<NSNumber>().ok())
            .is_some_and(|value| value.boolValue())
        {
            return Err(ErrorKind::InvalidData.into());
        }
        let bookmark = read(&url)?;
        // SAFETY: The bookmark is retained for the call; a null stale pointer requests no output.
        let target = unsafe {
            NSURL::URLByResolvingBookmarkData_options_relativeToURL_bookmarkDataIsStale_error(
                &bookmark,
                NSURLBookmarkResolutionOptions::WithoutUI
                    | NSURLBookmarkResolutionOptions::WithoutMounting
                    | NSURLBookmarkResolutionOptions::WithoutImplicitStartAccessing,
                None,
                std::ptr::null_mut(),
            )
        }
        .map_err(|error| native_error(&error))?;
        let path = crate::macos::local_file_url_path(&target, 4 * libc::PATH_MAX as usize)
            .ok_or(ErrorKind::InvalidData)?;
        fs::metadata(&path)?;
        Ok(path)
    })
}

fn file_url(path: &Path) -> io::Result<Retained<NSURL>> {
    NSURL::from_file_path(path).ok_or_else(|| ErrorKind::InvalidInput.into())
}

fn native_error(error: &NSError) -> io::Error {
    let errno = match error.domain().to_string().as_str() {
        "NSPOSIXErrorDomain" => i32::try_from(error.code()).ok(),
        "NSCocoaErrorDomain" => [
            (NSFileNoSuchFileError, libc::ENOENT),
            (NSFileReadNoSuchFileError, libc::ENOENT),
            (NSFileReadNoPermissionError, libc::EACCES),
            (NSFileWriteNoPermissionError, libc::EACCES),
            (NSFileWriteFileExistsError, libc::EEXIST),
            (NSFileWriteOutOfSpaceError, libc::ENOSPC),
            (NSFileWriteVolumeReadOnlyError, libc::EROFS),
        ]
        .into_iter()
        .find_map(|(code, errno)| (code == error.code()).then_some(errno)),
        _ => None,
    };
    errno.map_or_else(
        || io::Error::other(error.localizedDescription().to_string()),
        io::Error::from_raw_os_error,
    )
}

#[cfg(test)]
mod tests;
