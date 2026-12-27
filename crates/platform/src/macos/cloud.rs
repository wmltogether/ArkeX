// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Metadata-only iCloud probes and explicit, identity-bound requests. Worker threads only.

use crate::{error::PlatformError, types::CloudAction};
use objc2::rc::{Retained, autoreleasepool};
use objc2_foundation::{
    NSArray, NSFileManager, NSString, NSURL, NSURLUbiquitousItemDownloadingStatusKey,
    NSURLUbiquitousItemDownloadingStatusNotDownloaded,
};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path};

fn eligible(ubiquitous: bool, status: Option<&NSString>) -> bool {
    // SAFETY: Foundation exports this immutable status constant.
    let absent = unsafe { NSURLUbiquitousItemDownloadingStatusNotDownloaded };
    ubiquitous && status == Some(absent)
}

fn placeholder(url: &NSURL) -> bool {
    let ubiquitous = NSFileManager::defaultManager().isUbiquitousItemAtURL(url);
    // SAFETY: Foundation exports this immutable resource key.
    let key = unsafe { NSURLUbiquitousItemDownloadingStatusKey };
    let status = url
        .resourceValuesForKeys_error(&NSArray::from_slice(&[key]))
        .ok()
        .and_then(|values| values.objectForKey(key))
        .and_then(|value| value.downcast::<NSString>().ok());
    eligible(ubiquitous, status.as_deref())
}

fn verified(
    path: &Path,
    probe: impl FnOnce(&NSURL) -> bool,
) -> Option<(CloudAction, Retained<NSURL>)> {
    if !path.is_absolute()
        || arke_core::site::off_disk(path)
        || path.components().any(|part| part == Component::ParentDir)
    {
        return None;
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || !super::volume_info(path).ok()?.local {
        return None;
    }
    // Preserve the reference through dispatch. A second path lookup after validation could
    // instead address a replacement with the same name.
    let url = NSURL::from_file_path(path)?.fileReferenceURL()?;
    if !url.isFileReferenceURL() || !probe(&url) {
        return None;
    }
    let now = std::fs::symlink_metadata(path).ok()?;
    let birth = meta.created().ok()?;
    if !now.is_file()
        || (now.dev(), now.ino(), now.created().ok()?) != (meta.dev(), meta.ino(), birth)
    {
        return None;
    }
    let identity = format!(
        "{}:{}:{}:{birth:?}",
        url.absoluteString()?,
        meta.dev(),
        meta.ino()
    );
    Some((CloudAction::DownloadOnce(identity.into()), url))
}

/// No public Foundation eviction contract rules out losing unsynced edits.
pub fn action(path: &Path) -> Option<CloudAction> {
    autoreleasepool(|_| verified(path, placeholder).map(|(action, _)| action))
}

fn request_with(
    path: &Path,
    expected: &CloudAction,
    probe: impl FnOnce(&NSURL) -> bool,
    start: impl FnOnce(&NSURL) -> Result<(), PlatformError>,
) -> Result<(), PlatformError> {
    let Some((current, reference)) = verified(path, probe) else {
        return Err(PlatformError::Unsupported);
    };
    if &current != expected {
        return Err(PlatformError::Unsupported);
    }
    start(&reference)
}

/// Success means Foundation accepted the request. Data may still be remote.
pub fn download(path: &Path, expected: &CloudAction) -> Result<(), PlatformError> {
    autoreleasepool(|_| {
        request_with(path, expected, placeholder, |url| {
            NSFileManager::defaultManager()
                .startDownloadingUbiquitousItemAtURL_error(url)
                .map_err(|error| {
                    std::io::Error::other(error.localizedDescription().to_string()).into()
                })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ubiquitous_placeholders_offer_download() {
        // SAFETY: Foundation exports this immutable status constant.
        let absent = unsafe { NSURLUbiquitousItemDownloadingStatusNotDownloaded };
        assert!(!eligible(false, Some(absent)));
        assert!(!eligible(true, None));
        assert!(!eligible(true, Some(&NSString::from_str("unknown"))));
        // SAFETY: Foundation exports this immutable status constant.
        let local = unsafe { objc2_foundation::NSURLUbiquitousItemDownloadingStatusCurrent };
        assert!(!eligible(true, Some(local)));
        assert!(eligible(true, Some(absent)));
    }

    #[test]
    fn unsynced_local_edits_cannot_authorize_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("draft");
        std::fs::write(&path, b"local edits").unwrap();
        assert!(action(&path).is_none());
        let (CloudAction::DownloadOnce(identity), _) = verified(&path, |_| true).unwrap() else {
            panic!("provider must never offer eviction");
        };
        let result = request_with(
            &path,
            &CloudAction::Evict(identity),
            |_| true,
            |_| panic!("unexpected provider mutation"),
        );
        assert!(matches!(result, Err(PlatformError::Unsupported)));
    }

    #[test]
    fn file_reference_binds_to_the_original_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("report.icloud");
        let link = dir.path().join("link");
        std::fs::write(&file, []).unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(verified(&link, |_| true).is_none());
        assert!(verified(dir.path(), |_| true).is_none());
        assert!(verified(&file, placeholder).is_none());
        let (original, reference) = verified(&file, |_| true).unwrap();
        let moved = dir.path().join("original");
        std::fs::rename(&file, &moved).unwrap();
        std::fs::write(&file, []).unwrap();
        assert_ne!(original, verified(&file, |_| true).unwrap().0);
        assert!(request_with(&file, &original, |_| true, |_| panic!("replacement")).is_err());
        assert!(
            request_with(&moved, &original, |_| false, |_| panic!("provider changed")).is_err()
        );
        request_with(
            &moved,
            &original,
            |_| true,
            |url| {
                assert!(url.isFileReferenceURL());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            reference
                .filePathURL()
                .unwrap()
                .to_file_path()
                .unwrap()
                .canonicalize()
                .unwrap(),
            moved.canonicalize().unwrap()
        );
    }
}
