//! Mounted filesystem metadata from Darwin's caller-owned getfsstat and statfs interfaces.

use std::ffi::{CString, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::DriveEvent;

mod desktop;
mod disk;
mod size_fs;

pub use desktop::{DesktopVolume, desktop_volume, desktop_volumes, eject_drive, is_ejectable};
pub use disk::{drive_key, drive_seeks};
pub use size_fs::folder_size_fs;

// sys/mount.h exposes this flag, but libc 0.2.191 does not export it.
const MNT_REMOVABLE: u32 = 0x00000200;
const MOUNT_TABLE_ATTEMPTS: usize = 8;
const MOUNT_POLL_INTERVAL: Duration = Duration::from_secs(1);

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

#[derive(Clone, Debug, PartialEq, Eq)]
struct MountedVolume {
    info: VolumeInfo,
    fsid: [i32; 2],
}

#[derive(Default)]
struct MountMonitor {
    known: Option<Vec<MountedVolume>>,
}

impl MountMonitor {
    fn observe(&mut self, snapshot: io::Result<Vec<MountedVolume>>) -> io::Result<Vec<DriveEvent>> {
        let mut current = snapshot?;
        current.sort_by(|left, right| {
            left.info
                .mount_point
                .cmp(&right.info.mount_point)
                .then_with(|| left.fsid.cmp(&right.fsid))
        });
        current.dedup();
        let events = self.known.as_ref().map_or_else(
            || vec![DriveEvent::Changed, DriveEvent::Rescan],
            |previous| mount_events(previous, &current),
        );
        self.known = Some(current);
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
/// The first complete snapshot sends Changed; dropping the receiver stops the background worker.
/// Every change also sends Rescan so aliases cannot retain totals for the previous topology.
/// Darwin can reuse fsid values, so a remove/remount entirely between polls may be unobservable.
pub fn watch_drives() -> flume::Receiver<DriveEvent> {
    let (sender, receiver) = flume::unbounded();
    crate::spawn_thread("macos-mount-watch", move || {
        watch_mounts(
            &sender,
            || mount_snapshot_with(read_mount_table),
            MOUNT_POLL_INTERVAL,
        );
    });
    receiver
}

fn watch_mounts(
    sender: &flume::Sender<DriveEvent>,
    mut query: impl FnMut() -> io::Result<Vec<MountedVolume>>,
    interval: Duration,
) {
    let mut monitor = MountMonitor::default();
    let mut unavailable = false;
    while !sender.is_disconnected() {
        match monitor.observe(query()) {
            Ok(events) => {
                unavailable = false;
                for event in events {
                    if sender.send(event).is_err() {
                        return;
                    }
                }
            }
            Err(error) => {
                if !unavailable {
                    log::warn!("Failed to read the macOS mount table: {error}");
                    unavailable = true;
                }
            }
        }
        std::thread::sleep(interval);
    }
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
        return buffer[..count]
            .iter()
            .map(|record| {
                // SAFETY: sys/_types/_fsid_t.h defines fsid_t as two int32_t values.
                // libc keeps its fields private; transmute also checks the equal sizes.
                let fsid = unsafe { std::mem::transmute::<libc::fsid_t, [i32; 2]>(record.f_fsid) };
                Ok(MountedVolume {
                    info: record_info(record)?,
                    fsid,
                })
            })
            .collect();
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
        MountedVolume {
            info: record_info(&fixture(point.as_bytes(), flags)).unwrap(),
            fsid,
        }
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
        let worker = std::thread::spawn(move || {
            watch_mounts(&sender, || Ok(Vec::new()), Duration::from_millis(1));
            done_sender.send(()).unwrap();
        });
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(1)).unwrap(),
            DriveEvent::Changed
        );
        drop(receiver);
        done_receiver.recv_timeout(Duration::from_secs(1)).unwrap();
        worker.join().unwrap();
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
}
