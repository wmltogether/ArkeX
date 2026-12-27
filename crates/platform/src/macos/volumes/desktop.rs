// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Desktop-visible mounted volumes and identity-checked, non-forced ejection.

use std::collections::BTreeMap;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSFileManager, NSNumber, NSString, NSURL, NSURLResourceKey,
    NSURLVolumeAvailableCapacityKey, NSURLVolumeIsEjectableKey, NSURLVolumeIsInternalKey,
    NSURLVolumeLocalizedNameKey, NSURLVolumeTotalCapacityKey, NSURLVolumeUUIDStringKey,
    NSUnderlyingErrorKey, NSVolumeEnumerationOptions,
};
use parking_lot::{Mutex, RwLock};

use super::fsid;
use crate::error::{EjectError, PlatformError};

/// A desktop volume, independently of whether the mounted filesystem permits writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopVolume {
    /// The actual mounted root, rather than an alias or a path within the volume.
    pub root: PathBuf,
    /// Native label, filesystem type and fundamental allocation block size.
    pub info: crate::types::VolumeInfo,
    /// Available and total bytes, in that order; `None` when either is unknown.
    pub space: Option<(u64, u64)>,
    /// Darwin reports that the mounted filesystem is local.
    pub local: bool,
    /// Native storage medium, collected with the mounted volume on a worker.
    pub media: crate::types::DriveMedia,
    /// The current metadata permits ejection and includes a stable volume identity.
    pub ejectable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct VolumeIdentity {
    key: VolumeKey,
    fsid: [i32; 2],
    device: u64,
    inode: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum VolumeKey {
    Uuid(String),
    NetworkSource(Vec<u8>),
    Media(u64),
}

impl VolumeKey {
    fn permits_detach(&self, local: bool) -> bool {
        match self {
            Self::Uuid(uuid) => !uuid.is_empty(),
            Self::Media(id) => local && *id != 0,
            Self::NetworkSource(source) => !local && !source.is_empty(),
        }
    }
}

#[derive(Clone, Debug)]
struct VolumeRecord {
    queried_path: PathBuf,
    volume: DesktopVolume,
    identity: Option<VolumeIdentity>,
    internal: Option<bool>,
    native_detachable: Option<bool>,
}

impl VolumeRecord {
    fn eligible(&self) -> bool {
        let root = &self.volume.root;
        root.is_absolute()
            && root != Path::new("/")
            && !root.starts_with("/System")
            && !root.starts_with("/dev")
            // Foundation omits IsInternal for disk images even when IsEjectable is true.
            && self.internal != Some(true)
            && self.native_detachable == Some(true)
            && self.identity.as_ref().is_some_and(|id| id.key.permits_detach(self.volume.local))
    }
}

#[derive(Default)]
struct DesktopCache {
    records: BTreeMap<PathBuf, VolumeRecord>,
}

impl DesktopCache {
    fn replace(&mut self, records: Vec<VolumeRecord>) {
        self.records = records
            .into_iter()
            .map(|record| (record.volume.root.clone(), record))
            .collect();
    }

    fn is_ejectable(&self, root: &Path) -> bool {
        self.records.get(root).is_some_and(VolumeRecord::eligible)
    }

    fn is_optical(&self, root: &Path) -> bool {
        self.records.get(root).is_some_and(|record| {
            record.eligible() && record.volume.media == crate::types::DriveMedia::Optical
        })
    }

    fn forget(&mut self, previous: &VolumeRecord) {
        let root = &previous.volume.root;
        if self
            .records
            .get(root)
            .is_some_and(|record| record.identity == previous.identity)
        {
            self.records.remove(root);
        }
    }
}

static DESKTOP_CACHE: LazyLock<RwLock<DesktopCache>> =
    LazyLock::new(|| RwLock::new(DesktopCache::default()));
static DESKTOP_REFRESH: Mutex<()> = Mutex::new(());

/// Enumerates Finder-visible mounted volumes and refreshes cached menu eligibility.
/// Call on a background thread: reading native resource values may block on a remote volume.
pub fn desktop_volumes() -> Result<Vec<DesktopVolume>, PlatformError> {
    let _refresh = DESKTOP_REFRESH.lock();
    let records = autoreleasepool(|_| {
        let keys = VolumeKeys::new();
        let urls = NSFileManager::defaultManager()
            .mountedVolumeURLsIncludingResourceValuesForKeys_options(
                Some(&keys.array()),
                NSVolumeEnumerationOptions::SkipHiddenVolumes,
            )
            .ok_or_else(|| io::Error::other("the system did not return mounted volume URLs"))?;
        collect_snapshot(
            urls.iter().filter_map(|url| url.to_file_path()),
            read_desktop_record,
        )
    })?;
    let volumes = records.iter().map(|record| record.volume.clone()).collect();
    DESKTOP_CACHE.write().replace(records);
    Ok(volumes)
}

/// Queries the actual filesystem holding an existing absolute file or directory.
/// Explicit queries also support volumes hidden from the desktop. Call on a background thread.
pub fn desktop_volume(path: &Path) -> Result<DesktopVolume, PlatformError> {
    Ok(read_desktop_record(path)?.volume)
}

/// Reads only the last successful desktop snapshot; never probes a path or device.
pub fn is_ejectable(root: &Path) -> bool {
    DESKTOP_CACHE.read().is_ejectable(root)
}

/// Reads only the last successful desktop snapshot; true for eligible verified optical volumes.
pub fn is_optical(root: &Path) -> bool {
    DESKTOP_CACHE.read().is_optical(root)
}

/// Disconnects only a verified network mount, preserving ordinary local volumes and folders.
pub fn disconnect_network_drive(root: &Path) -> Result<(), EjectError> {
    let info = super::volume_info(root).map_err(eject_io_error)?;
    if info.local || info.mount_point != root {
        return Err(EjectError::NotDrive);
    }
    eject_drive(root)
}

/// Revalidates a cached mounted root and asks the system to eject it without forcing unmount.
/// Call on a background thread. Network roots use their verified live mount identity.
pub fn eject_drive(root: &Path) -> Result<(), EjectError> {
    let cached = DESKTOP_CACHE
        .read()
        .records
        .get(root)
        .cloned()
        .ok_or(EjectError::NotDrive)?;
    if !cached.eligible() || !genuine_root(root, &cached.volume.root) {
        return Err(EjectError::NotDrive);
    }
    let current = read_desktop_record(root).map_err(|error| match error {
        PlatformError::Io(error) => eject_io_error(error),
        other => EjectError::Shell(other.to_string()),
    })?;
    let result = eject_checked(&cached, &current, |root| {
        autoreleasepool(|_| {
            let url = NSURL::from_file_path(root).ok_or(EjectError::NotDrive)?;
            NSWorkspace::sharedWorkspace()
                .unmountAndEjectDeviceAtURL_error(&url)
                .map_err(|error| eject_io_error(native_io_error(&error)))
        })
    });
    if result.is_ok() || matches!(result, Err(EjectError::NotFound)) {
        DESKTOP_CACHE.write().forget(&cached);
    }
    result
}

fn collect_snapshot(
    roots: impl IntoIterator<Item = PathBuf>,
    mut query: impl FnMut(&Path) -> Result<VolumeRecord, PlatformError>,
) -> Result<Vec<VolumeRecord>, PlatformError> {
    let mut records = BTreeMap::new();
    for root in roots {
        match query(&root) {
            Ok(mut record) if genuine_root(&record.queried_path, &record.volume.root) => {
                record.volume.ejectable = record.eligible();
                records.insert(record.volume.root.clone(), record);
            }
            Ok(_) => {}
            Err(PlatformError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(records.into_values().collect())
}

fn genuine_root(requested: &Path, mounted: &Path) -> bool {
    requested.is_absolute()
        && requested == mounted
        && !requested
            .components()
            .any(|part| part == Component::ParentDir)
}

fn eject_checked(
    cached: &VolumeRecord,
    current: &VolumeRecord,
    eject: impl FnOnce(&Path) -> Result<(), EjectError>,
) -> Result<(), EjectError> {
    if !genuine_root(&cached.volume.root, &current.volume.root)
        || cached.identity.is_none()
        || cached.identity != current.identity
    {
        return Err(EjectError::NotFound);
    }
    if !cached.eligible() || !current.eligible() {
        return Err(EjectError::NotDrive);
    }
    eject(&current.volume.root)
}

fn read_desktop_record(path: &Path) -> Result<VolumeRecord, PlatformError> {
    if !path.is_absolute() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
    }
    let path = std::fs::canonicalize(path)?;
    let stat = super::read_volume_record(&path)?;
    let info = super::record_info(&stat)?;
    let root = info.mount_point;
    let metadata = std::fs::symlink_metadata(&root)?;
    if metadata.file_type().is_symlink() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
    }
    autoreleasepool(|_| {
        let url = NSURL::from_file_path(&root)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let keys = VolumeKeys::new();
        let values = url
            .resourceValuesForKeys_error(&keys.array())
            .map_err(|error| native_io_error(&error))?;
        let uuid = string_value(&values, keys.uuid).filter(|uuid| !uuid.is_empty());
        // ISO/UDF can lack a UUID. A registry ID belongs to one IOMedia lifetime, unlike diskN.
        let media_id = uuid
            .is_none()
            .then(|| super::disk::mounted_media_id(&stat))
            .flatten();
        let media = super::disk::drive_media(&stat);
        let confirmed = super::read_volume_record(&root)?;
        if !genuine_root(&root, &super::record_info(&confirmed)?.mount_point)
            || fsid(&stat) != fsid(&confirmed)
            || (media_id.is_some() && media_id != super::disk::mounted_media_id(&confirmed))
        {
            return Err(io::Error::from(io::ErrorKind::NotFound).into());
        }
        let label = string_value(&values, keys.label).unwrap_or_else(|| {
            root.file_name()
                .unwrap_or(root.as_os_str())
                .to_string_lossy()
                .into_owned()
        });
        let mut record = VolumeRecord {
            queried_path: path,
            volume: DesktopVolume {
                root,
                info: crate::types::VolumeInfo {
                    label,
                    file_system: filesystem_name(&confirmed),
                    cluster: u64::from(confirmed.f_bsize),
                },
                space: capacity(
                    number_value(&values, keys.free),
                    number_value(&values, keys.total),
                ),
                local: info.local,
                media,
                ejectable: false,
            },
            identity: uuid
                .map(VolumeKey::Uuid)
                .or_else(|| media_id.map(VolumeKey::Media))
                .or_else(|| {
                    let source: Vec<u8> = confirmed
                        .f_mntfromname
                        .iter()
                        .map(|byte| byte.cast_unsigned())
                        .take_while(|byte| *byte != 0)
                        .collect();
                    (!info.local && !source.is_empty()).then_some(VolumeKey::NetworkSource(source))
                })
                .map(|key| VolumeIdentity {
                    key,
                    fsid: fsid(&confirmed),
                    device: metadata.dev(),
                    inode: metadata.ino(),
                }),
            internal: bool_value(&values, keys.internal),
            native_detachable: if info.local {
                bool_value(&values, keys.ejectable)
            } else {
                Some(true)
            },
        };
        record.volume.ejectable = record.eligible();
        Ok(record)
    })
}

fn filesystem_name(stat: &libc::statfs) -> String {
    let bytes: Vec<u8> = stat
        .f_fstypename
        .iter()
        .take_while(|byte| **byte != 0)
        .map(|byte| byte.cast_unsigned())
        .collect();
    super::filesystem_display_name(&String::from_utf8_lossy(&bytes))
}

fn capacity(free: Option<i64>, total: Option<i64>) -> Option<(u64, u64)> {
    let free = u64::try_from(free?).ok()?;
    let total = u64::try_from(total?).ok()?;
    (free <= total).then_some((free, total))
}

struct VolumeKeys {
    label: &'static NSURLResourceKey,
    uuid: &'static NSURLResourceKey,
    internal: &'static NSURLResourceKey,
    ejectable: &'static NSURLResourceKey,
    free: &'static NSURLResourceKey,
    total: &'static NSURLResourceKey,
}

impl VolumeKeys {
    fn new() -> Self {
        // SAFETY: Foundation exports this immutable, process-lifetime resource key.
        let label = unsafe { NSURLVolumeLocalizedNameKey };
        // SAFETY: Foundation exports this immutable, process-lifetime resource key.
        let uuid = unsafe { NSURLVolumeUUIDStringKey };
        // SAFETY: Foundation exports this immutable, process-lifetime resource key.
        let internal = unsafe { NSURLVolumeIsInternalKey };
        // SAFETY: Foundation exports this immutable, process-lifetime resource key.
        let ejectable = unsafe { NSURLVolumeIsEjectableKey };
        // SAFETY: Foundation exports this immutable, process-lifetime resource key.
        let free = unsafe { NSURLVolumeAvailableCapacityKey };
        // SAFETY: Foundation exports this immutable, process-lifetime resource key.
        let total = unsafe { NSURLVolumeTotalCapacityKey };
        Self {
            label,
            uuid,
            internal,
            ejectable,
            free,
            total,
        }
    }

    fn array(&self) -> Retained<NSArray<NSURLResourceKey>> {
        NSArray::from_slice(&[
            self.label,
            self.uuid,
            self.internal,
            self.ejectable,
            self.free,
            self.total,
        ])
    }
}

fn string_value(
    values: &NSDictionary<NSURLResourceKey, AnyObject>,
    key: &NSURLResourceKey,
) -> Option<String> {
    Some(
        values
            .objectForKey(key)?
            .downcast::<NSString>()
            .ok()?
            .to_string(),
    )
}

fn number_value(
    values: &NSDictionary<NSURLResourceKey, AnyObject>,
    key: &NSURLResourceKey,
) -> Option<i64> {
    Some(
        values
            .objectForKey(key)?
            .downcast::<NSNumber>()
            .ok()?
            .longLongValue(),
    )
}

fn bool_value(
    values: &NSDictionary<NSURLResourceKey, AnyObject>,
    key: &NSURLResourceKey,
) -> Option<bool> {
    Some(
        values
            .objectForKey(key)?
            .downcast::<NSNumber>()
            .ok()?
            .boolValue(),
    )
}

fn eject_io_error(error: io::Error) -> EjectError {
    if error.raw_os_error() == Some(libc::EBUSY) {
        EjectError::Busy
    } else if error.kind() == io::ErrorKind::NotFound {
        EjectError::NotFound
    } else {
        EjectError::Shell(error.to_string())
    }
}

fn native_io_error(error: &NSError) -> io::Error {
    if let Some(code) = native_error_code(&error.domain().to_string(), error.code()) {
        return io::Error::from_raw_os_error(code);
    }
    // SAFETY: Foundation exports this immutable, process-lifetime dictionary key.
    let underlying_key = unsafe { NSUnderlyingErrorKey };
    let mut underlying = error.userInfo().objectForKey(underlying_key);
    for _ in 0..8 {
        let Some(value) = underlying else { break };
        let Ok(error) = value.downcast::<NSError>() else {
            break;
        };
        if let Some(code) = native_error_code(&error.domain().to_string(), error.code()) {
            return io::Error::from_raw_os_error(code);
        }
        underlying = error.userInfo().objectForKey(underlying_key);
    }
    io::Error::other(error.localizedDescription().to_string())
}

fn native_error_code(domain: &str, code: isize) -> Option<i32> {
    match domain {
        "NSPOSIXErrorDomain" => i32::try_from(code).ok(),
        "NSCocoaErrorDomain" => match code {
            objc2_foundation::NSFileLockingError => Some(libc::EBUSY),
            objc2_foundation::NSFileNoSuchFileError
            | objc2_foundation::NSFileReadNoSuchFileError => Some(libc::ENOENT),
            objc2_foundation::NSFileReadNoPermissionError
            | objc2_foundation::NSFileWriteNoPermissionError => Some(libc::EACCES),
            _ => None,
        },
        "NSOSStatusErrorDomain" => match code {
            -47 => Some(libc::EBUSY),
            -35 | -43 => Some(libc::ENOENT),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests;
