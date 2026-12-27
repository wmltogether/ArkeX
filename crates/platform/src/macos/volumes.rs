// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Mounted filesystem metadata from Darwin's caller-owned getfsstat and statfs interfaces.

use std::collections::HashSet;
use std::ffi::{CString, OsString};
use std::fmt::Write as _;
use std::io;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::RwLock;

use crate::DriveEvent;

mod desktop;
mod disk;
pub mod search;
mod size_fs;

pub use desktop::{
    DesktopVolume, desktop_volume, desktop_volumes, disconnect_network_drive, eject_drive,
    is_ejectable, is_optical,
};
pub use disk::{drive_key, drive_seek_penalty, drive_seeks};
pub use size_fs::folder_size_fs;

// sys/mount.h exposes this flag, but libc 0.2.191 does not export it.
const MNT_REMOVABLE: u32 = 0x00000200;
const MOUNT_TABLE_ATTEMPTS: usize = 8;
const MOUNT_POLL_INTERVAL: Duration = Duration::from_secs(1);
const VOLUME_UUID_LENGTH: usize = 16;

/// Native filesystem display names, distinct from raw identifiers used for capability checks.
pub(crate) fn filesystem_display_name(native: &str) -> String {
    native.to_ascii_uppercase()
}

/// How a local path's logical filesystem volume is resolved for rename/move decisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VolumeQuery {
    /// A source item being dragged or moved: resolves parent symlinks without following a
    /// trailing symlink on the item itself (matching POSIX `rename` source semantics).
    SourceItem,
    /// A destination directory receiving dropped or moved items: follows symlinks to the
    /// target directory where new entries will be created.
    DestinationDir,
}

/// Properties reported by the mounted filesystem containing a queried path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeInfo {
    /// The filesystem's actual mount point, including APFS firmlink backing mounts.
    pub mount_point: PathBuf,
    /// Darwin reports MNT_LOCAL for this filesystem.
    pub local: bool,
    /// Darwin reports MNT_REMOVABLE for this filesystem.
    pub removable: bool,
    /// Darwin reports MNT_RDONLY for this filesystem, independently of its storage location.
    pub read_only: bool,
}

/// The kernel's identity and flags for one live mount.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountedVolume {
    /// The mount point and storage properties observed alongside the identity.
    pub info: VolumeInfo,
    /// Process-local comparisons only. Darwin can reuse filesystem IDs after unmount.
    pub fsid: [i32; 2],
    browsable: bool,
}

/// A point-in-time view of the mount watcher. Reading this view never probes the filesystem.
#[derive(Default, Clone)]
pub struct MountSnapshot {
    revision: u64,
    volumes: Option<Arc<[MountedVolume]>>,
}

static MOUNTS: LazyLock<RwLock<MountSnapshot>> = LazyLock::new(RwLock::default);

/// Unavailable before the first successful poll or after a failed one.
pub fn cached_mounts() -> MountSnapshot {
    MOUNTS.read().clone()
}

impl MountSnapshot {
    /// Construct an isolated topology without replacing the process-wide monitor.
    #[cfg(feature = "test-support")]
    pub fn fixture(volumes: Vec<MountedVolume>) -> Self {
        Self {
            revision: 1,
            volumes: Some(volumes.into()),
        }
    }

    /// Changes on topology, flag and availability transitions, including recovery.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether the latest poll yielded a complete table.
    pub fn is_available(&self) -> bool {
        self.volumes.is_some()
    }

    /// The last complete mount table without kernel or device identifiers.
    pub fn report_mounts(&self) -> Option<Vec<VolumeInfo>> {
        Some(
            self.volumes
                .as_ref()?
                .iter()
                .map(|volume| volume.info.clone())
                .collect(),
        )
    }

    /// Deepest lexical mount, without resolving aliases or checking existence.
    /// Use [`mounted_volume`] on a worker to verify a selection, including APFS firmlinks.
    pub fn containing(&self, path: &Path) -> Option<&MountedVolume> {
        validate_local_path(path).ok()?;
        self.volumes
            .as_ref()?
            .iter()
            .filter(|volume| path.starts_with(&volume.info.mount_point))
            .max_by_key(|volume| volume.info.mount_point.components().count())
    }

    /// A missing mount never resolves to the parent filesystem here.
    pub fn mounted_root(&self, root: &Path) -> Option<&MountedVolume> {
        self.containing(root)
            .filter(|volume| volume.info.mount_point == root)
    }

    /// Unknown paths do not constitute positive evidence of a network mount.
    pub fn is_network_path(&self, path: &Path) -> bool {
        self.containing(path)
            .is_some_and(|volume| !volume.info.local)
    }

    /// Browsable local volumes except those marked removable.
    pub fn fixed_drive_roots(&self) -> Vec<PathBuf> {
        self.roots(|info| info.local && !info.removable)
    }

    /// Browsable network mounts, independent of search preferences.
    pub fn network_drive_roots(&self) -> Vec<PathBuf> {
        self.roots(|info| !info.local)
    }

    fn roots(&self, include: impl Fn(&VolumeInfo) -> bool) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        self.volumes
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|volume| {
                let root = &volume.info.mount_point;
                volume.browsable
                    && include(&volume.info)
                    && !root.starts_with("/System")
                    && !root.starts_with("/dev")
                    && seen.insert(volume.fsid)
            })
            .map(|volume| volume.info.mount_point.clone())
            .collect()
    }
}

#[derive(Default)]
struct MountMonitor {
    // Diff against the last good table even when the published view is unknown.
    known: Option<Arc<[MountedVolume]>>,
    unavailable: bool,
}

impl MountMonitor {
    fn refresh(
        &mut self,
        snapshot: io::Result<Vec<MountedVolume>>,
        cache: &RwLock<MountSnapshot>,
    ) -> Vec<DriveEvent> {
        let was_unavailable = self.unavailable;
        let events = match self.observe(snapshot) {
            Ok(events) => events,
            Err(_) if was_unavailable => return Vec::new(),
            Err(error) => {
                log::warn!("Failed to read the macOS mount table: {error}");
                vec![DriveEvent::Changed, DriveEvent::Rescan]
            }
        };
        if !events.is_empty() {
            let mut current = cache.write();
            current.revision += 1;
            current.volumes = if self.unavailable {
                None
            } else {
                self.known.clone()
            };
        }
        events
    }

    fn observe(&mut self, snapshot: io::Result<Vec<MountedVolume>>) -> io::Result<Vec<DriveEvent>> {
        let mut current = snapshot.inspect_err(|_| self.unavailable = true)?;
        current.sort_by(|left, right| {
            left.info
                .mount_point
                .cmp(&right.info.mount_point)
                .then_with(|| left.fsid.cmp(&right.fsid))
        });
        current.dedup();
        let mut events = self.known.as_ref().map_or_else(
            || vec![DriveEvent::Changed, DriveEvent::Rescan],
            |previous| mount_events(previous, &current),
        );
        if self.unavailable && events.is_empty() {
            events.extend([DriveEvent::Changed, DriveEvent::Rescan]);
        }
        self.unavailable = false;
        if !events.is_empty() {
            self.known = Some(current.into());
        }
        Ok(events)
    }
}

fn mount_events(previous: &[MountedVolume], current: &[MountedVolume]) -> Vec<DriveEvent> {
    if previous == current {
        return Vec::new();
    }
    let mut events = Vec::new();
    for old in previous {
        if !current
            .iter()
            .any(|new| old.info.mount_point == new.info.mount_point && old.fsid == new.fsid)
        {
            let event = DriveEvent::Leaving(old.info.mount_point.clone());
            if !events.contains(&event) {
                events.push(event);
            }
        }
    }
    events.push(DriveEvent::Changed);
    events.push(DriveEvent::Rescan);
    events
}

/// Watches mount identities and eligibility flags from one-second cached metadata snapshots.
/// The first poll and availability transitions send Changed. Dropping the receiver stops the worker.
/// Every change also sends Rescan so aliases cannot retain totals for the previous topology.
/// Darwin can reuse fsid values, so a remove/remount entirely between polls may be unobservable.
pub fn watch_drives() -> flume::Receiver<DriveEvent> {
    let (sender, receiver) = flume::unbounded();
    super::portable::watch_devices(sender.clone());
    super::iphone::watch_devices(sender.clone());
    crate::spawn_thread("macos-mount-watch", move || {
        watch_mounts(
            &sender,
            &MOUNTS,
            || mount_snapshot_with(read_mount_table),
            MOUNT_POLL_INTERVAL,
        );
    });
    receiver
}

fn watch_mounts(
    sender: &flume::Sender<DriveEvent>,
    cache: &RwLock<MountSnapshot>,
    mut query: impl FnMut() -> io::Result<Vec<MountedVolume>>,
    interval: Duration,
) {
    let mut monitor = MountMonitor::default();
    'poll: while !sender.is_disconnected() {
        for event in monitor.refresh(query(), cache) {
            if sender.send(event).is_err() {
                break 'poll;
            }
        }
        std::thread::sleep(interval);
    }
    let mut current = cache.write();
    if current.volumes.take().is_some() {
        current.revision += 1;
    }
}

/// Queries the actual containing mount and live identity, following aliases.
/// Call on a worker. Metadata reads can block on network filesystems.
pub fn mounted_volume(path: &Path) -> io::Result<MountedVolume> {
    validate_local_path(path)?;
    mounted_record(&read_volume_record(path)?)
}

/// Lists mount points from a complete caller-owned snapshot without waiting for filesystem I/O.
/// Call on a background thread. Mount-table races and system failures remain explicit errors.
pub fn mount_points() -> io::Result<Vec<PathBuf>> {
    mount_points_with(read_mount_table)
}

/// Queries the filesystem containing an existing absolute path, following filesystem aliases.
/// Call on a background thread; network filesystem metadata queries can block.
pub fn volume_info(path: &Path) -> io::Result<VolumeInfo> {
    record_info(&read_volume_record(path)?)
}

/// Resolves the logical filesystem volume identity of `path` for same-volume move/rename
/// decisions. Distinct from physical-drive grouping ([`drive_key`]): two APFS volumes on the
/// same physical SSD return different identities, while paths linked to the same mounted
/// filesystem (such as APFS firmlinks) return the same identity.
///
/// Call on a background thread; filesystem metadata queries can block on network or slow mounts.
pub fn logical_volume_id(path: &Path, query: VolumeQuery) -> io::Result<String> {
    validate_local_path(path)?;
    let (dev, uuid) = match query {
        VolumeQuery::SourceItem => {
            let metadata = std::fs::symlink_metadata(path)?;
            let dev = metadata.dev();
            let uuid = if metadata.file_type().is_symlink() {
                let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
                let parent_meta = std::fs::metadata(parent)?;
                if parent_meta.dev() != dev {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                volume_uuid(parent, 0)?
            } else {
                volume_uuid(path, libc::FSOPT_NOFOLLOW)?
            };
            (dev, uuid)
        }
        VolumeQuery::DestinationDir => {
            let metadata = std::fs::metadata(path)?;
            if !metadata.is_dir() {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            let dev = metadata.dev();
            let uuid = volume_uuid(path, 0)?;
            (dev, uuid)
        }
    };
    Ok(format_logical_volume(dev, uuid))
}

fn validate_local_path(path: &Path) -> io::Result<()> {
    if !path.is_absolute()
        || arke_core::site::off_disk(path)
        || path.as_os_str().as_bytes().contains(&0)
        || path.components().any(|part| part == Component::ParentDir)
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

fn volume_uuid(path: &Path, options: u32) -> io::Result<Option<[u8; VOLUME_UUID_LENGTH]>> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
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
    // SAFETY: `c_path` is a live NUL-terminated string, `attributes` has Darwin's attrlist
    // layout, and `buffer` is writable for its whole length.
    let status = unsafe {
        libc::getattrlist(
            c_path.as_ptr(),
            (&raw mut attributes).cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            options,
        )
    };
    if status != 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            // devfs and some non-native filesystems expose no volume UUID.
            Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL) => Ok(None),
            _ => Err(error),
        };
    }
    let mut length = [0u8; 4];
    length.copy_from_slice(&buffer[..4]);
    if (u32::from_ne_bytes(length) as usize) < buffer.len() {
        return Ok(None);
    }
    let mut uuid = [0u8; VOLUME_UUID_LENGTH];
    uuid.copy_from_slice(&buffer[4..4 + VOLUME_UUID_LENGTH]);
    Ok(Some(uuid))
}

fn format_logical_volume(dev: u64, uuid: Option<[u8; VOLUME_UUID_LENGTH]>) -> String {
    match uuid {
        Some(bytes) => {
            let mut id = format!("dev:{dev}:uuid:");
            for byte in bytes {
                let _ = write!(id, "{byte:02x}");
            }
            id
        }
        None => format!("dev:{dev}"),
    }
}

fn read_volume_record(path: &Path) -> io::Result<libc::statfs> {
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let path = CString::new(path.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let mut record = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: path is NUL-terminated and record is writable storage for one Darwin statfs.
    if unsafe { libc::statfs(path.as_ptr(), record.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statfs succeeded and initialized record.
    Ok(unsafe { record.assume_init() })
}

fn mount_points_with(
    query: impl FnMut(&mut [libc::statfs]) -> io::Result<usize>,
) -> io::Result<Vec<PathBuf>> {
    Ok(mount_snapshot_with(query)?
        .into_iter()
        .map(|volume| volume.info.mount_point)
        .collect())
}

fn mount_snapshot_with(
    mut query: impl FnMut(&mut [libc::statfs]) -> io::Result<usize>,
) -> io::Result<Vec<MountedVolume>> {
    let mut capacity = query(&mut [])?
        .checked_add(1)
        .ok_or(io::ErrorKind::InvalidData)?;
    for _ in 0..MOUNT_TABLE_ATTEMPTS {
        buffer_bytes(capacity)?;
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(capacity)
            .map_err(io::Error::other)?;
        // SAFETY: Darwin statfs contains integer values and inline arrays, all valid when zeroed.
        let empty: libc::statfs = unsafe { std::mem::zeroed() };
        buffer.resize(capacity, empty);
        let count = query(&mut buffer)?;
        if count >= capacity {
            capacity = count
                .max(capacity)
                .checked_mul(2)
                .ok_or(io::ErrorKind::InvalidData)?;
            continue;
        }
        return buffer[..count].iter().map(mounted_record).collect();
    }
    Err(io::Error::new(
        io::ErrorKind::WouldBlock,
        "the mount table kept changing while its snapshot was read",
    ))
}

fn buffer_bytes(records: usize) -> io::Result<libc::c_int> {
    let bytes = records
        .checked_mul(std::mem::size_of::<libc::statfs>())
        .ok_or(io::ErrorKind::InvalidInput)?;
    libc::c_int::try_from(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

fn read_mount_table(buffer: &mut [libc::statfs]) -> io::Result<usize> {
    let bytes = buffer_bytes(buffer.len())?;
    let pointer = if buffer.is_empty() {
        std::ptr::null_mut()
    } else {
        buffer.as_mut_ptr()
    };
    // SAFETY: pointer is either null for the count query or a caller-owned writable slice of
    // exactly bytes bytes. MNT_NOWAIT reads cached mount metadata without a shared static buffer.
    let count = unsafe { libc::getfsstat(pointer, bytes, libc::MNT_NOWAIT) };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    usize::try_from(count).map_err(io::Error::other)
}

fn fsid(stat: &libc::statfs) -> [i32; 2] {
    // SAFETY: Darwin fsid_t contains exactly two int32_t values; transmute checks its size.
    unsafe { std::mem::transmute::<libc::fsid_t, [i32; 2]>(stat.f_fsid) }
}

fn mounted_record(record: &libc::statfs) -> io::Result<MountedVolume> {
    Ok(MountedVolume {
        info: record_info(record)?,
        fsid: fsid(record),
        browsable: record.f_flags & libc::MNT_DONTBROWSE as u32 == 0,
    })
}

fn record_info(record: &libc::statfs) -> io::Result<VolumeInfo> {
    let end = record
        .f_mntonname
        .iter()
        .position(|byte| *byte == 0)
        .ok_or(io::ErrorKind::InvalidData)?;
    let bytes: Vec<u8> = record.f_mntonname[..end]
        .iter()
        .map(|byte| *byte as u8)
        .collect();
    let mount_point = PathBuf::from(OsString::from_vec(bytes));
    if !mount_point.is_absolute() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(VolumeInfo {
        mount_point,
        local: record.f_flags & libc::MNT_LOCAL as u32 != 0,
        removable: record.f_flags & MNT_REMOVABLE != 0,
        read_only: record.f_flags & libc::MNT_RDONLY as u32 != 0,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn fixture(name: &[u8], flags: u32) -> libc::statfs {
        // SAFETY: Darwin statfs contains only integers and inline arrays; zero is valid storage.
        let mut record: libc::statfs = unsafe { std::mem::zeroed() };
        record.f_flags = flags;
        for (slot, byte) in record.f_mntonname.iter_mut().zip(name) {
            *slot = byte.cast_signed();
        }
        record
    }

    fn mounted(point: &str, fsid: [i32; 2], flags: u32) -> MountedVolume {
        let mut volume = mounted_record(&fixture(point.as_bytes(), flags)).unwrap();
        volume.fsid = fsid;
        volume
    }

    #[test]
    fn macos_cached_mount_report_omits_sources_and_identities() {
        let mut record = fixture(b"/custom/mount", libc::MNT_RDONLY as u32);
        for (slot, byte) in record.f_mntfromname.iter_mut().zip(b"//private@host/share") {
            *slot = byte.cast_signed();
        }
        let mut snapshot = MountSnapshot::default();
        assert_eq!(snapshot.report_mounts(), None);
        snapshot.volumes = Some(Arc::from([mounted_record(&record).unwrap()]));
        assert_eq!(
            snapshot.report_mounts(),
            Some(vec![VolumeInfo {
                mount_point: "/custom/mount".into(),
                local: false,
                read_only: true,
                removable: false,
            }])
        );
    }

    #[test]
    fn macos_cached_mount_classifies_deepest_components_without_string_conversion() {
        let local = mounted("/Volumes/local", [1, 1], libc::MNT_LOCAL as u32);
        let network = mounted("/Volumes/local/文件", [2, 1], 0);
        let mut raw = mounted("/Volumes/local", [3, 1], 0);
        raw.info.mount_point.push(OsString::from_vec(vec![0xff]));
        let cache = RwLock::default();
        MountMonitor::default().refresh(
            Ok(vec![network.clone(), local.clone(), raw.clone()]),
            &cache,
        );
        let snapshot = cache.read().clone();
        let path = Path::new("/Volumes/local/文件/child");
        assert_eq!(snapshot.containing(path), Some(&network));
        assert!(snapshot.is_network_path(path));
        assert_eq!(snapshot.mounted_root(path), None);
        assert_eq!(
            snapshot.mounted_root(&network.info.mount_point),
            Some(&network)
        );
        assert_eq!(
            snapshot.containing(Path::new("/Volumes/local/文件夹")),
            Some(&local)
        );
        assert_eq!(
            snapshot.containing(&raw.info.mount_point.join("child")),
            Some(&raw)
        );
        for invalid in [
            "smb://host/share",
            "relative",
            "/Volumes/LOCAL",
            "/Volumes/local/../x",
            "/Volumes/local/a\0b",
        ] {
            assert_eq!(snapshot.containing(Path::new(invalid)), None);
        }
    }

    #[test]
    fn macos_cached_mount_roots_filter_hidden_removable_and_duplicate_volumes() {
        let local = libc::MNT_LOCAL as u32;
        let cache = RwLock::default();
        MountMonitor::default().refresh(
            Ok(vec![
                mounted("/", [1, 2], local),
                mounted("/System/Volumes/Data", [1, 3], local),
                mounted("/Volumes/alias", [1, 2], local),
                mounted("/Volumes/external", [2, 3], local | MNT_REMOVABLE),
                mounted("/Volumes/work", [4, 3], local),
                mounted("/Volumes/hidden", [5, 3], libc::MNT_DONTBROWSE as u32),
                mounted("/Volumes/share", [6, 3], libc::MNT_RDONLY as u32),
                mounted("/dev", [7, 3], local),
            ]),
            &cache,
        );
        let snapshot = cache.read().clone();
        assert_eq!(
            snapshot.fixed_drive_roots(),
            [Path::new("/"), Path::new("/Volumes/work")]
        );
        assert_eq!(
            snapshot.network_drive_roots(),
            [Path::new("/Volumes/share")]
        );
        assert!(snapshot.is_network_path(Path::new("/Volumes/hidden/child")));
        assert!(
            snapshot
                .mounted_root(Path::new("/Volumes/external"))
                .unwrap()
                .info
                .removable
        );
        assert!(
            snapshot
                .mounted_root(Path::new("/Volumes/share"))
                .unwrap()
                .info
                .read_only
        );
    }

    #[test]
    fn macos_cached_mount_revisions_revoke_failed_and_replaced_volumes() {
        let first = mounted("/Volumes/share", [1, 1], 0);
        let second = mounted("/Volumes/share", [2, 1], libc::MNT_LOCAL as u32);
        let path = &first.info.mount_point;
        let cache = RwLock::<MountSnapshot>::default();
        let mut monitor = MountMonitor::default();
        let failed = || Err(io::ErrorKind::PermissionDenied.into());
        let notify = [DriveEvent::Changed, DriveEvent::Rescan];
        assert!(!cache.read().is_available());
        assert_eq!(monitor.refresh(failed(), &cache), notify);
        assert!(!cache.read().is_available());
        assert!(monitor.refresh(failed(), &cache).is_empty());
        assert_eq!(monitor.refresh(Ok(vec![first.clone()]), &cache), notify);
        let old = cache.read().clone();
        assert!(old.is_available());
        assert!(monitor.refresh(Ok(vec![first.clone()]), &cache).is_empty());
        assert_eq!(cache.read().revision(), old.revision());
        assert_eq!(monitor.refresh(failed(), &cache), notify);
        let unknown = cache.read().clone();
        assert!(!unknown.is_available());
        assert_eq!(unknown.containing(path), None);
        assert!(unknown.network_drive_roots().is_empty());
        assert!(unknown.revision() > old.revision());
        assert_eq!(monitor.refresh(Ok(vec![first.clone()]), &cache), notify);
        let restored = cache.read().clone();
        assert!(restored.revision() > unknown.revision());
        assert!(restored.is_network_path(path));
        assert_eq!(
            monitor.refresh(Ok(vec![second.clone()]), &cache),
            [
                DriveEvent::Leaving(path.clone()),
                DriveEvent::Changed,
                DriveEvent::Rescan
            ]
        );
        assert!(cache.read().revision() > restored.revision());
        assert_eq!(cache.read().mounted_root(path), Some(&second));
        assert!(!cache.read().is_network_path(path));
        assert_eq!(old.mounted_root(path), Some(&first));
    }

    #[test]
    fn macos_cached_mount_matches_native_identity_and_rejects_ordinary_lookalikes() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("Volumes/share");
        std::fs::create_dir_all(&path).unwrap();
        let native = mounted_volume(&path).unwrap();
        let cache = RwLock::default();
        MountMonitor::default().refresh(mount_snapshot_with(read_mount_table), &cache);
        let snapshot = cache.read().clone();
        assert!(native.info.local);
        assert_eq!(
            snapshot.mounted_root(&native.info.mount_point),
            Some(&native)
        );
        assert_eq!(snapshot.mounted_root(&path), None);
        assert!(!snapshot.is_network_path(&path));
        assert!(snapshot.containing(&path).unwrap().info.local);
    }

    #[test]
    fn macos_mount_watch_notifies_on_recovery_with_an_identical_table() {
        let table = vec![mounted("/Volumes/network", [1, 2], 0)];
        let mut monitor = MountMonitor::default();
        monitor.observe(Ok(table.clone())).unwrap();
        assert!(
            monitor
                .observe(Err(io::ErrorKind::Interrupted.into()))
                .is_err()
        );
        assert_eq!(
            monitor.observe(Ok(table)).unwrap(),
            [DriveEvent::Changed, DriveEvent::Rescan]
        );
    }

    #[test]
    fn macos_mount_watch_detects_same_path_replacement_and_retains_failed_snapshots() {
        let first = mounted("/Volumes/fixture", [1, 2], libc::MNT_LOCAL as u32);
        let replacement = mounted("/Volumes/fixture", [3, 4], 0);
        let mut monitor = MountMonitor::default();
        assert_eq!(
            monitor.observe(Ok(vec![first.clone()])).unwrap(),
            [DriveEvent::Changed, DriveEvent::Rescan]
        );
        assert!(monitor.observe(Ok(vec![first])).unwrap().is_empty());
        assert!(
            monitor
                .observe(Err(io::Error::from_raw_os_error(libc::EIO)))
                .is_err()
        );
        assert_eq!(
            monitor.observe(Ok(vec![replacement])).unwrap(),
            [
                DriveEvent::Leaving("/Volumes/fixture".into()),
                DriveEvent::Changed,
                DriveEvent::Rescan
            ]
        );
        assert_eq!(
            monitor.observe(Ok(Vec::new())).unwrap(),
            [
                DriveEvent::Leaving("/Volumes/fixture".into()),
                DriveEvent::Changed,
                DriveEvent::Rescan
            ]
        );
    }

    #[test]
    fn macos_mount_watch_normalizes_order_and_reports_flag_changes_without_leaving() {
        let local = mounted("/Volumes/local", [1, 2], libc::MNT_LOCAL as u32);
        let network = mounted("/Volumes/network", [3, 4], 0);
        let mut monitor = MountMonitor::default();
        monitor
            .observe(Ok(vec![local.clone(), network.clone()]))
            .unwrap();
        assert!(
            monitor
                .observe(Ok(vec![network.clone(), local.clone()]))
                .unwrap()
                .is_empty()
        );
        let mut read_only = local;
        read_only.info.read_only = true;
        assert_eq!(
            monitor.observe(Ok(vec![network, read_only])).unwrap(),
            [DriveEvent::Changed, DriveEvent::Rescan]
        );
    }

    #[test]
    fn macos_mount_watch_worker_stops_after_receiver_is_dropped() {
        let (sender, receiver) = flume::unbounded();
        let (done_sender, done_receiver) = std::sync::mpsc::channel();
        let cache = Arc::new(RwLock::default());
        let worker_cache = Arc::clone(&cache);
        let worker = std::thread::spawn(move || {
            watch_mounts(
                &sender,
                &worker_cache,
                || Ok(vec![mounted("/Volumes/share", [1, 2], 0)]),
                Duration::from_millis(1),
            );
            done_sender.send(()).unwrap();
        });
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(1)).unwrap(),
            DriveEvent::Changed
        );
        assert!(cache.read().is_network_path(Path::new("/Volumes/share")));
        drop(receiver);
        done_receiver.recv_timeout(Duration::from_secs(1)).unwrap();
        worker.join().unwrap();
        assert!(!cache.read().is_available());
    }

    #[test]
    fn macos_read_only_storage_flag_is_independent_of_local_and_removable() {
        for flags in [
            libc::MNT_RDONLY as u32,
            (libc::MNT_RDONLY | libc::MNT_LOCAL) as u32,
            (libc::MNT_RDONLY | libc::MNT_LOCAL) as u32 | MNT_REMOVABLE,
        ] {
            let info = record_info(&fixture(b"/Volumes/image", flags)).unwrap();
            assert!(info.read_only);
            assert_eq!(info.local, flags & libc::MNT_LOCAL as u32 != 0);
            assert_eq!(info.removable, flags & MNT_REMOVABLE != 0);
        }
    }

    #[test]
    #[ignore = "requires disposable APFS images and an external diskutil lifecycle driver"]
    fn macos_read_only_disk_image_has_native_independent_volume_flags() {
        let path =
            std::env::var_os("ARKEX_VOLUME_TEST_MOUNT").expect("temporary mounted image fixture");
        let path = PathBuf::from(path);
        let info = volume_info(&path).unwrap();
        assert_eq!(info.mount_point, path);
        assert!(info.local);
        assert!(info.read_only);
        assert!(mount_points().unwrap().contains(&info.mount_point));
        let counted = path.join("counted");
        let names: Vec<_> = std::fs::read_dir(&counted)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(names.contains(&OsString::from("alpha")));
        assert!(names.contains(&OsString::from("nested")));
        let bytes = std::fs::metadata(counted.join("alpha")).unwrap().len()
            + std::fs::metadata(counted.join("nested/beta"))
                .unwrap()
                .len();
        assert_eq!(bytes, 75);
        let size_fs = folder_size_fs(std::sync::Arc::new(arke_core::RealFs));
        let size = arke_core::dirsize::dir_size(
            &*size_fs,
            &counted,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!((size.bytes, size.files, size.partial), (75, 2, false));
        assert_eq!(
            std::fs::write(path.join("rejected-write"), b"fixture")
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EROFS)
        );
        let receiver = watch_drives();
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(10)).unwrap(),
            DriveEvent::Changed
        );
        fixture_signal("ARKEX_VOLUME_READY_TO_EJECT");
        await_fixture_departure(&receiver, &path);
        assert!(!mount_points().unwrap().contains(&path));
        fixture_signal("ARKEX_VOLUME_READY_TO_REPLACE");
        let replacement = await_fixture_arrival(&receiver, &path);
        assert!(replacement.info.local);
        assert!(replacement.info.read_only);
        fixture_signal("ARKEX_VOLUME_REPLACEMENT_READY_TO_EJECT");
        await_fixture_departure(&receiver, &path);
        assert!(!mount_points().unwrap().contains(&path));
    }

    fn fixture_signal(message: &str) {
        let mut output = std::io::stdout().lock();
        writeln!(output, "{message}").unwrap();
        output.flush().unwrap();
    }

    fn await_fixture_departure(receiver: &flume::Receiver<DriveEvent>, path: &Path) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut leaving = false;
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            match receiver
                .recv_timeout(remaining)
                .expect("fixture mount event")
            {
                DriveEvent::Leaving(point) if point == path => leaving = true,
                DriveEvent::Changed if leaving => return,
                _ => {}
            }
        }
    }

    fn await_fixture_arrival(receiver: &flume::Receiver<DriveEvent>, path: &Path) -> MountedVolume {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            receiver
                .recv_timeout(remaining)
                .expect("fixture mount event");
            if let Some(volume) = mount_snapshot_with(read_mount_table)
                .unwrap()
                .into_iter()
                .find(|volume| volume.info.mount_point == path)
            {
                return volume;
            }
        }
    }

    #[test]
    fn macos_volume_flags_distinguish_local_removable_and_network() {
        for (flags, local, removable) in [
            (0, false, false),
            (libc::MNT_LOCAL as u32, true, false),
            (libc::MNT_LOCAL as u32 | MNT_REMOVABLE, true, true),
            (MNT_REMOVABLE, false, true),
        ] {
            let info = record_info(&fixture(b"/Volumes/fixture", flags)).unwrap();
            assert_eq!(info.mount_point, Path::new("/Volumes/fixture"));
            assert_eq!((info.local, info.removable), (local, removable));
        }
    }

    #[test]
    fn macos_mount_table_retries_full_snapshots_without_publishing_truncation() {
        let mut calls = 0;
        let mounts = mount_points_with(|buffer| {
            calls += 1;
            if buffer.is_empty() {
                return Ok(1);
            }
            let names: &[&[u8]] = if calls == 2 {
                &[b"/old-first", b"/old-second"]
            } else {
                &[b"/first", b"/second", b"/new"]
            };
            for (slot, name) in buffer.iter_mut().zip(names) {
                *slot = fixture(name, libc::MNT_LOCAL as u32);
            }
            Ok(names.len())
        })
        .unwrap();
        assert_eq!(
            mounts,
            [Path::new("/first"), Path::new("/second"), Path::new("/new")]
        );
        assert_eq!(calls, 3);
    }

    #[test]
    fn macos_mount_table_churn_is_bounded() {
        let error = mount_points_with(|buffer| {
            if buffer.is_empty() {
                Ok(1)
            } else {
                Ok(buffer.len())
            }
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn macos_mount_table_overflow_and_os_errors_are_reported() {
        assert_eq!(
            mount_points_with(|_| Ok(usize::MAX)).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            mount_points_with(|_| Ok(i32::MAX as usize))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            mount_points_with(|_| Err(io::Error::from_raw_os_error(libc::EACCES)))
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EACCES)
        );
        let error = mount_points_with(|buffer| {
            if buffer.is_empty() {
                Ok(1)
            } else {
                Err(io::Error::from_raw_os_error(libc::EIO))
            }
        })
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EIO));
    }

    #[test]
    fn macos_mount_names_require_absolute_terminated_paths_and_preserve_unix_bytes() {
        for name in [&b""[..], &b"relative"[..]] {
            assert_eq!(
                record_info(&fixture(name, 0)).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        let mut unterminated = fixture(b"/", 0);
        unterminated.f_mntonname.fill(b'x'.cast_signed());
        assert_eq!(
            record_info(&unterminated).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let bytes = b"/Volumes/\xff";
        assert_eq!(
            record_info(&fixture(bytes, 0))
                .unwrap()
                .mount_point
                .as_os_str()
                .as_bytes(),
            bytes
        );
    }

    #[test]
    fn macos_volume_query_rejects_invalid_input_and_preserves_missing_path_errors() {
        for path in [
            PathBuf::new(),
            PathBuf::from("relative"),
            PathBuf::from(std::ffi::OsString::from_vec(b"/invalid\0path".to_vec())),
        ] {
            assert_eq!(
                volume_info(&path).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        let fixture = tempfile::tempdir().unwrap();
        assert_eq!(
            volume_info(&fixture.path().join("missing"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn macos_native_temporary_directory_has_real_mount_metadata() {
        let fixture = tempfile::tempdir().unwrap();
        let info = volume_info(fixture.path()).unwrap();
        assert!(info.mount_point.is_absolute());
        assert!(
            info.local,
            "the native temporary fixture is on a local filesystem"
        );
        assert!(mount_points().unwrap().contains(&info.mount_point));
    }

    #[test]
    fn macos_logical_volume_identity_matches_rename_semantics_and_differs_from_physical_drive() {
        let fixture = tempfile::tempdir().unwrap();
        let file = fixture.path().join("note.txt");
        let dest = fixture.path().join("dest");
        std::fs::write(&file, b"hello").unwrap();
        std::fs::create_dir(&dest).unwrap();

        let file_vol = logical_volume_id(&file, VolumeQuery::SourceItem).unwrap();
        let dest_vol = logical_volume_id(&dest, VolumeQuery::DestinationDir).unwrap();
        let tmp_vol = logical_volume_id(Path::new("/tmp"), VolumeQuery::DestinationDir).unwrap();
        assert_eq!(file_vol, dest_vol);
        assert_eq!(file_vol, tmp_vol, "/tmp resolves to the Data volume");

        // `/` (sealed APFS system volume) and `/tmp` (APFS Data volume) share one physical disk
        // (`drive_key`), but are distinct logical filesystems for drag/rename.
        let root_vol = logical_volume_id(Path::new("/"), VolumeQuery::DestinationDir).unwrap();
        let dev_vol = logical_volume_id(Path::new("/dev"), VolumeQuery::DestinationDir).unwrap();
        assert_ne!(file_vol, root_vol);
        assert_ne!(file_vol, dev_vol);
        assert_ne!(root_vol, dev_vol);
        assert_eq!(drive_key(Path::new("/")), drive_key(fixture.path()));

        // A source symlink pointing onto another volume (`/dev/null`) still belongs to its own
        // parent volume because `rename` moves the symlink itself.
        let link_to_dev_file = fixture.path().join("link-to-dev-null");
        std::os::unix::fs::symlink("/dev/null", &link_to_dev_file).unwrap();
        assert_eq!(
            logical_volume_id(&link_to_dev_file, VolumeQuery::SourceItem).unwrap(),
            dest_vol
        );

        // A broken source symlink also belongs to its parent volume.
        let broken_link = fixture.path().join("broken-link");
        std::os::unix::fs::symlink("/nonexistent/target", &broken_link).unwrap();
        assert_eq!(
            logical_volume_id(&broken_link, VolumeQuery::SourceItem).unwrap(),
            dest_vol
        );

        // A symlink to a directory on another volume (`/dev`): as a *source* item it moves on the
        // link's parent volume, while as a *destination* directory it resolves to `/dev`.
        let link_to_dev_dir = fixture.path().join("link-to-dev");
        std::os::unix::fs::symlink("/dev", &link_to_dev_dir).unwrap();
        assert_eq!(
            logical_volume_id(&link_to_dev_dir, VolumeQuery::SourceItem).unwrap(),
            dest_vol
        );
        assert_eq!(
            logical_volume_id(&link_to_dev_dir, VolumeQuery::DestinationDir).unwrap(),
            dev_vol
        );

        // An entry accessed *through* that symlinked directory lives on `/dev`, not on `dest_vol`.
        let entry_inside_dev = link_to_dev_dir.join("null");
        assert_eq!(
            logical_volume_id(&entry_inside_dev, VolumeQuery::SourceItem).unwrap(),
            dev_vol
        );

        // Files, missing paths, remote URLs, relative paths, and parent traversals are rejected.
        assert_eq!(
            logical_volume_id(&file, VolumeQuery::DestinationDir)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotADirectory
        );
        assert_eq!(
            logical_volume_id(&fixture.path().join("missing"), VolumeQuery::SourceItem)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        for invalid in [
            Path::new("relative/path"),
            Path::new("smb://nas/share/file.txt"),
            Path::new("/tmp/../etc"),
        ] {
            assert_eq!(
                logical_volume_id(invalid, VolumeQuery::SourceItem)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput,
                "{invalid:?}"
            );
        }
    }
}
