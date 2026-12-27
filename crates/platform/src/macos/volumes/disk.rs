// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Mounted disk seek classification and physical/network drive identity on macOS.
//!
//! Queries kernel `statfs` for the mount owning a path (never inferring volume identity from path
//! prefixes or basenames), then resolves local `/dev/disk*` devices through IOKit's `IOService`
//! hierarchy to their backing physical whole disk(s) and storage medium type. Network mounts
//! (`MNT_LOCAL` unset) report as seeking and group by normalized server host.

use std::collections::HashSet;
use std::ffi::{CStr, CString, c_char, c_void};
use std::io;
use std::path::{Component, Path};
use std::ptr::NonNull;

use objc2_core_foundation::{CFBoolean, CFDictionary, CFRetained, CFString, CFType};

mod media;
pub(super) use media::drive_media;

/// Main IOKit port constant (`kIOMainPortDefault` == `MACH_PORT_NULL` == 0 on macOS 12+).
const K_IO_MAIN_PORT_DEFAULT: libc::mach_port_t = 0;
/// Maximum parent hops while walking IOKit's `IOService` plane from a leaf `IOMedia`.
const MAX_IOKIT_DEPTH: usize = 32;
/// Maximum unique IOKit registry entries visited for a single lookup.
const MAX_IOKIT_NODES: usize = 128;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOBSDNameMatching(
        main_port: libc::mach_port_t,
        options: u32,
        bsd_name: *const c_char,
    ) -> *mut c_void;
    fn IOServiceGetMatchingService(main_port: libc::mach_port_t, matching: *mut c_void) -> u32;
    fn IOObjectRelease(object: u32) -> libc::kern_return_t;
    fn IOObjectConformsTo(object: u32, class_name: *const c_char) -> libc::boolean_t;
    fn IOIteratorNext(iterator: u32) -> u32;
    fn IORegistryEntryGetParentIterator(
        entry: u32,
        plane: *const c_char,
        iterator: *mut u32,
    ) -> libc::kern_return_t;
    fn IORegistryEntryGetRegistryEntryID(entry: u32, entry_id: *mut u64) -> libc::kern_return_t;
    fn IORegistryEntryCreateCFProperty(
        entry: u32,
        key: *const CFString,
        allocator: *const c_void,
        options: u32,
    ) -> *const CFType;
}

/// Owned IOKit kernel object handle (`io_object_t`), released on drop.
struct IoObject(u32);

impl IoObject {
    const fn new(raw: u32) -> Option<Self> {
        if raw == 0 { None } else { Some(Self(raw)) }
    }

    const fn raw(&self) -> u32 {
        self.0
    }
}

impl Drop for IoObject {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: `self.0` is an owned IOKit object reference released once on drop.
            let _ = unsafe { IOObjectRelease(self.0) };
        }
    }
}

/// Semantic properties resolved for the mounted filesystem holding a path.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DiskIdentity {
    /// Physical disk group key (e.g. `disk:disk0`), network server key (`net:nas.local`), or mount
    /// point for virtual filesystems.
    key: String,
    /// `Some(true)` for rotational hard disks and network mounts, `Some(false)` for confirmed
    /// solid-state or virtual mounts, and `None` when the medium type is unknown (for example an
    /// external USB enclosure that does not report `Medium Type`).
    seeks: Option<bool>,
}

#[derive(Default)]
struct IokitDiskInfo {
    /// Rootmost physical whole-disk BSD names (`["disk0"]`, or multiple for Fusion/RAID).
    physical_disks: Vec<String>,
    /// `Some(true)` if any backing store reports `"Rotational"`, `Some(false)` if `"Solid State"`.
    rotational: Option<bool>,
}

/// Whether the mounted filesystem containing `path` has a seek/round-trip penalty: `Some(true)`
/// for rotational disks and network mounts, `Some(false)` for confirmed solid-state or virtual
/// mounts, and `None` when the storage medium is unknown. Call on a background thread.
pub fn drive_seek_penalty(path: &Path) -> Option<bool> {
    disk_identity(path)?.seeks
}

/// Whether the mounted filesystem containing `path` has a known seek/round-trip penalty
/// (rotational spinning disk or network mount). Call on a background thread.
pub fn drive_seeks(path: &Path) -> bool {
    drive_seek_penalty(path) == Some(true)
}

/// Physical disk or network server key for `path`, used to serialize competing file operations
/// and seeking index walks on the same underlying storage. Call on a background thread.
pub fn drive_key(path: &Path) -> Option<String> {
    disk_identity(path).map(|disk| disk.key)
}

fn disk_identity(path: &Path) -> Option<DiskIdentity> {
    let record = nearest_volume_record(path).ok()?;
    let info = super::record_info(&record).ok()?;
    let source = c_char_str(&record.f_mntfromname);
    let mount_point = info.mount_point.to_string_lossy().into_owned();
    Some(classify_mount(
        info.local,
        source.as_deref().unwrap_or_default(),
        &mount_point,
        query_iokit_bsd_disk,
    ))
}

/// Resolves `statfs` for `path`, walking up to the nearest existing ancestor when `path` itself
/// does not exist yet (such as a Copy/Move destination).
fn nearest_volume_record(path: &Path) -> io::Result<libc::statfs> {
    if !path.is_absolute()
        || arke_core::site::off_disk(path)
        || path.as_os_str().as_encoded_bytes().contains(&0)
        || path.components().any(|part| part == Component::ParentDir)
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut current = Some(path);
    while let Some(candidate) = current {
        match super::read_volume_record(candidate) {
            Ok(record) => return Ok(record),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                current = candidate.parent();
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

/// Identifies this exact mounted IOMedia instance, including filesystems without a UUID.
pub(super) fn mounted_media_id(record: &libc::statfs) -> Option<u64> {
    if record.f_flags & libc::MNT_LOCAL as u32 == 0 {
        return None;
    }
    let source = c_char_str(&record.f_mntfromname)?;
    let name = CString::new(bsd_disk_name(&source)?).ok()?;
    let service = bsd_service(&name)?;
    conforms_to(&service, c"IOMedia")
        .then(|| entry_id(&service))
        .flatten()
}

fn c_char_str(raw: &[c_char]) -> Option<String> {
    let end = raw.iter().position(|byte| *byte == 0)?;
    let bytes: Vec<u8> = raw[..end].iter().map(|byte| *byte as u8).collect();
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn classify_mount(
    local: bool,
    source: &str,
    mount_point: &str,
    mut probe_bsd: impl FnMut(&str) -> Option<IokitDiskInfo>,
) -> DiskIdentity {
    if !local {
        let key = network_server_key(source).unwrap_or_else(|| mount_point.to_owned());
        return DiskIdentity {
            key,
            seeks: Some(true),
        };
    }
    if let Some(bsd_name) = bsd_disk_name(source) {
        let iokit = bsd_disk_candidates(bsd_name)
            .into_iter()
            .find_map(&mut probe_bsd);
        let (disks, rotational) = match iokit {
            Some(info) => (info.physical_disks, info.rotational),
            None => (Vec::new(), None),
        };
        let key = if disks.is_empty() {
            let fallback = whole_disk_fallback(bsd_name).unwrap_or(bsd_name);
            format!("disk:{fallback}")
        } else {
            format!("disk:{}", disks.join("+"))
        };
        return DiskIdentity {
            key,
            seeks: rotational,
        };
    }
    DiskIdentity {
        key: mount_point.to_owned(),
        seeks: Some(false),
    }
}

/// Extracts the BSD device name from a `/dev/disk...` mount source.
fn bsd_disk_name(source: &str) -> Option<&str> {
    let rest = source.strip_prefix("/dev/")?;
    let rest = rest.strip_prefix('r').unwrap_or(rest);
    whole_disk_fallback(rest)?;
    Some(rest)
}

/// Returns candidate BSD names from most specific to whole disk (e.g. `disk3s3s1` ->
/// `["disk3s3s1", "disk3s3", "disk3"]`) so APFS sealed snapshots resolve to their `IOMedia`.
fn bsd_disk_candidates(bsd_name: &str) -> Vec<&str> {
    let mut out = vec![bsd_name];
    let mut current = bsd_name;
    while let Some((prefix, suffix)) = current.rsplit_once('s') {
        if !suffix.is_empty()
            && suffix.bytes().all(|b| b.is_ascii_digit())
            && whole_disk_fallback(prefix).is_some()
        {
            out.push(prefix);
            current = prefix;
        } else {
            break;
        }
    }
    out
}

/// Extracts the `diskN` whole-disk prefix from a valid Darwin disk BSD name (`disk3s3s1` ->
/// `Some("disk3")`, `disk0` -> `Some("disk0")`, `diskette` -> `None`).
fn whole_disk_fallback(bsd_name: &str) -> Option<&str> {
    let after_disk = bsd_name.strip_prefix("disk")?;
    let digits = after_disk.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let mut rest = &after_disk[digits..];
    while !rest.is_empty() {
        let after_s = rest.strip_prefix('s')?;
        let slice_digits = after_s.bytes().take_while(u8::is_ascii_digit).count();
        if slice_digits == 0 {
            return None;
        }
        rest = &after_s[slice_digits..];
    }
    Some(&bsd_name[..4 + digits])
}

/// Extracts a normalized server identity (`net:<host>`) from a macOS network mount source
/// (`//user@nas.local/Share`, `https://dav.example/files`, `nas.local:/export`, `[::1]:/export`).
fn network_server_key(source: &str) -> Option<String> {
    let authority = if let Some((_, rest)) = source.split_once("://") {
        rest.split('/').next()?
    } else if let Some(rest) = source.strip_prefix("//") {
        rest.split('/').next()?
    } else if let Some(rest) = source.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        if !after.starts_with(':') || host.is_empty() {
            return None;
        }
        return Some(format!("net:{}", host.to_ascii_lowercase()));
    } else if let Some((host, export)) = source.split_once(':') {
        if host.is_empty() || !export.starts_with('/') {
            return None;
        }
        return Some(format!("net:{}", host.to_ascii_lowercase()));
    } else {
        return None;
    };
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split_once(']')?.0
    } else {
        host_port.split_once(':').map_or(host_port, |(h, _)| h)
    };
    let host = host.trim();
    (!host.is_empty()).then(|| format!("net:{}", host.to_ascii_lowercase()))
}

fn bsd_service(c_name: &CStr) -> Option<IoObject> {
    // SAFETY: `c_name` is NUL-terminated; IOBSDNameMatching returns a retained dictionary or null.
    let matching = unsafe { IOBSDNameMatching(K_IO_MAIN_PORT_DEFAULT, 0, c_name.as_ptr()) };
    if matching.is_null() {
        return None;
    }
    // SAFETY: IOServiceGetMatchingService consumes the matching dictionary's retained reference.
    IoObject::new(unsafe { IOServiceGetMatchingService(K_IO_MAIN_PORT_DEFAULT, matching) })
}

fn query_iokit_bsd_disk(bsd_name: &str) -> Option<IokitDiskInfo> {
    let c_name = CString::new(bsd_name).ok()?;
    let service = bsd_service(&c_name)?;

    let mut visited = HashSet::new();
    let mut rotational: Option<bool> = None;
    let mut disks = walk_ancestors(&service, 0, &mut visited, &mut rotational);
    disks.sort();
    disks.dedup();
    Some(IokitDiskInfo {
        physical_disks: disks,
        rotational,
    })
}

fn walk_ancestors(
    entry: &IoObject,
    depth: usize,
    visited: &mut HashSet<u64>,
    rotational: &mut Option<bool>,
) -> Vec<String> {
    if depth >= MAX_IOKIT_DEPTH || visited.len() >= MAX_IOKIT_NODES {
        return Vec::new();
    }
    if let Some(id) = entry_id(entry)
        && !visited.insert(id)
    {
        return Vec::new();
    }

    if let Some(is_rotational) = medium_type_rotational(entry) {
        // Rotational wins if a hybrid/RAID stack combines SSD and HDD backing stores.
        *rotational = match (*rotational, is_rotational) {
            (Some(true), _) | (_, true) => Some(true),
            _ => Some(false),
        };
    }

    let mut parent_disks = Vec::new();
    for parent in parent_entries(entry) {
        parent_disks.extend(walk_ancestors(&parent, depth + 1, visited, rotational));
    }
    if !parent_disks.is_empty() {
        return parent_disks;
    }

    // No ancestor IOMedia is a whole disk, so if this entry is one, it is a physical whole disk.
    if is_whole_iomedia(entry)
        && let Some(name) = cf_string_property(entry, "BSD Name")
    {
        return vec![name];
    }
    Vec::new()
}

fn entry_id(entry: &IoObject) -> Option<u64> {
    let mut id: u64 = 0;
    // SAFETY: `entry` is a live IOKit registry entry and `id` is valid out storage.
    let kr = unsafe { IORegistryEntryGetRegistryEntryID(entry.raw(), &raw mut id) };
    (kr == libc::KERN_SUCCESS).then_some(id)
}

fn parent_entries(entry: &IoObject) -> Vec<IoObject> {
    let mut raw_iter: u32 = 0;
    // SAFETY: `entry` is live, `"IOService"` is NUL-terminated, and `raw_iter` is valid out storage.
    let kr = unsafe {
        IORegistryEntryGetParentIterator(entry.raw(), c"IOService".as_ptr(), &raw mut raw_iter)
    };
    if kr != libc::KERN_SUCCESS {
        return Vec::new();
    }
    let Some(iter) = IoObject::new(raw_iter) else {
        return Vec::new();
    };
    let mut parents = Vec::new();
    loop {
        // SAFETY: `iter` is a live IOKit iterator; returns 0 when exhausted.
        let next = unsafe { IOIteratorNext(iter.raw()) };
        let Some(parent) = IoObject::new(next) else {
            break;
        };
        parents.push(parent);
    }
    parents
}

fn conforms_to(entry: &IoObject, class_name: &CStr) -> bool {
    // SAFETY: `entry` is live and `class_name` is NUL-terminated.
    unsafe { IOObjectConformsTo(entry.raw(), class_name.as_ptr()) != 0 }
}

fn create_cf_property(entry: &IoObject, key: &str) -> Option<CFRetained<CFType>> {
    let cf_key = CFString::from_str(key);
    // SAFETY: `entry` is live, `cf_key` is a valid CFString, null allocator uses default.
    let raw = unsafe {
        IORegistryEntryCreateCFProperty(entry.raw(), &raw const *cf_key, std::ptr::null(), 0)
    };
    let ptr = NonNull::new(raw.cast_mut())?;
    // SAFETY: `IORegistryEntryCreateCFProperty` follows the Create Rule (+1 retained object).
    Some(unsafe { CFRetained::from_raw(ptr) })
}

fn is_whole_iomedia(entry: &IoObject) -> bool {
    if !conforms_to(entry, c"IOMedia") {
        return false;
    }
    create_cf_property(entry, "Whole")
        .and_then(|value| value.downcast::<CFBoolean>().ok())
        .is_some_and(|flag| flag.value())
}

fn cf_string_property(entry: &IoObject, key: &str) -> Option<String> {
    let value = create_cf_property(entry, key)?;
    let text = value.downcast::<CFString>().ok()?;
    let owned = text.to_string();
    (!owned.is_empty()).then_some(owned)
}

fn medium_type_rotational(entry: &IoObject) -> Option<bool> {
    let value = create_cf_property(entry, "Device Characteristics")?;
    let dict = value.downcast::<CFDictionary>().ok()?;
    // SAFETY: IOKit Device Characteristics dictionaries map CFString keys to CFType values.
    let dict: CFRetained<CFDictionary<CFString, CFType>> =
        unsafe { CFRetained::cast_unchecked(dict) };
    let key = CFString::from_str("Medium Type");
    let medium = dict.get(&key)?.downcast::<CFString>().ok()?.to_string();
    match medium.as_str() {
        "Rotational" => Some(true),
        "Solid State" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "native media lookup benchmark; optionally uses ARKEX_ISO_TEST_MOUNT"]
    fn macos_media_lookup_latency() {
        use std::io::Write as _;
        let mut roots = vec![std::path::PathBuf::from("/")];
        if let Some(root) = std::env::var_os("ARKEX_ISO_TEST_MOUNT") {
            roots.push(root.into());
        }
        for (index, root) in roots.iter().enumerate() {
            let record = super::super::read_volume_record(root).unwrap();
            for _ in 0..10 {
                std::hint::black_box(drive_media(&record));
            }
            for cold in [false, true] {
                let mut samples = Vec::with_capacity(200);
                for _ in 0..200 {
                    if cold {
                        media::clear_cache();
                    }
                    let start = std::time::Instant::now();
                    std::hint::black_box(drive_media(&record));
                    samples.push(start.elapsed().as_nanos());
                }
                samples.sort_unstable();
                writeln!(
                    std::io::stdout().lock(),
                    "media_lookup mount={index} cold={cold} samples={} p50_ns={} p95_ns={}",
                    samples.len(),
                    samples[100],
                    samples[190]
                )
                .unwrap();
            }
        }
    }

    #[test]
    fn bsd_disk_parsing_handles_apfs_snapshots_and_rejects_non_disks() {
        assert_eq!(bsd_disk_name("/dev/disk3s3s1"), Some("disk3s3s1"));
        assert_eq!(bsd_disk_name("/dev/rdisk0s2"), Some("disk0s2"));
        assert_eq!(bsd_disk_name("/dev/disk0"), Some("disk0"));
        assert_eq!(bsd_disk_name("devfs"), None);
        assert_eq!(bsd_disk_name("/dev/diskette"), None);
        assert_eq!(bsd_disk_name("/dev/disk3s"), None);
        assert_eq!(
            bsd_disk_candidates("disk3s3s1"),
            vec!["disk3s3s1", "disk3s3", "disk3"]
        );
        assert_eq!(bsd_disk_candidates("disk4s2"), vec!["disk4s2", "disk4"]);
        assert_eq!(bsd_disk_candidates("disk0"), vec!["disk0"]);
        assert_eq!(whole_disk_fallback("disk3s3s1"), Some("disk3"));
        assert_eq!(whole_disk_fallback("disk12s1"), Some("disk12"));
        assert_eq!(whole_disk_fallback("disk0"), Some("disk0"));
    }

    #[test]
    fn network_mount_sources_group_shares_on_the_same_server() {
        assert_eq!(
            network_server_key("//alice@NAS.local/Photos").as_deref(),
            Some("net:nas.local")
        );
        assert_eq!(
            network_server_key("//bob@nas.local:445/Backups").as_deref(),
            Some("net:nas.local")
        );
        assert_eq!(
            network_server_key("https://user@dav.example.org:8443/files").as_deref(),
            Some("net:dav.example.org")
        );
        assert_eq!(
            network_server_key("fileserver.lan:/export/data").as_deref(),
            Some("net:fileserver.lan")
        );
        assert_eq!(
            network_server_key("[2001:db8::1]:/export/media").as_deref(),
            Some("net:2001:db8::1")
        );
        assert_eq!(network_server_key("map auto_home"), None);
    }

    #[test]
    fn mount_classification_groups_physical_disks_and_marks_hdd_and_network_seeking() {
        let ssd_probe = |bsd: &str| {
            (bsd == "disk3s1" || bsd == "disk3s3").then(|| IokitDiskInfo {
                physical_disks: vec!["disk0".into()],
                rotational: Some(false),
            })
        };
        let root = classify_mount(true, "/dev/disk3s3s1", "/", ssd_probe);
        let data = classify_mount(true, "/dev/disk3s1", "/System/Volumes/Data", ssd_probe);
        assert_eq!(root.key, "disk:disk0");
        assert_eq!(data.key, "disk:disk0");
        assert_eq!(root.seeks, Some(false));
        assert_eq!(data.seeks, Some(false));

        let hdd_probe = |_bsd: &str| {
            Some(IokitDiskInfo {
                physical_disks: vec!["disk4".into()],
                rotational: Some(true),
            })
        };
        let p1 = classify_mount(true, "/dev/disk4s1", "/Volumes/PartA", hdd_probe);
        let p2 = classify_mount(true, "/dev/disk4s2", "/Volumes/PartB", hdd_probe);
        assert_eq!(p1.key, "disk:disk4");
        assert_eq!(p2.key, "disk:disk4");
        assert_eq!(p1.seeks, Some(true));
        assert_eq!(p2.seeks, Some(true));

        // Fallback when IOKit cannot inspect a block device still groups partitions on one whole
        // disk and reports unknown seek penalty (`None`) so callers can serialize conservatively.
        let fallback_a = classify_mount(true, "/dev/disk8s1", "/Volumes/A", |_| None);
        let fallback_b = classify_mount(true, "/dev/disk8s2", "/Volumes/B", |_| None);
        assert_eq!(fallback_a.key, "disk:disk8");
        assert_eq!(fallback_b.key, "disk:disk8");
        assert_eq!(fallback_a.seeks, None);

        // Network mounts always seek and share a key per server.
        let share_a = classify_mount(false, "//u@nas.local/A", "/Volumes/A", |_| None);
        let share_b = classify_mount(false, "//u@NAS.local/B", "/Volumes/B", |_| None);
        assert_eq!(share_a.key, "net:nas.local");
        assert_eq!(share_b.key, "net:nas.local");
        assert_eq!(share_a.seeks, Some(true));
        assert_eq!(share_b.seeks, Some(true));

        // Virtual mounts keep their mount point and do not seek.
        let devfs = classify_mount(true, "devfs", "/dev", |_| None);
        assert_eq!(devfs.key, "/dev");
        assert_eq!(devfs.seeks, Some(false));
    }

    #[test]
    fn live_volumes_resolve_physical_identity_and_preserve_ordinary_lookalikes() {
        let root_key = drive_key(Path::new("/")).expect("root drive key");
        let tmp = tempfile::tempdir().unwrap();
        let tmp_key = drive_key(tmp.path()).expect("temp drive key");
        assert!(root_key.starts_with("disk:disk"), "{root_key}");
        // `/` (sealed APFS snapshot) and `/tmp` (on `/System/Volumes/Data`) share the same physical disk.
        assert_eq!(root_key, tmp_key);

        // A non-existent destination under an existing mount resolves to that mount's disk.
        let missing_dest = tmp.path().join("future-folder").join("copy.bin");
        assert_eq!(drive_key(&missing_dest).as_deref(), Some(tmp_key.as_str()));

        // Ordinary lookalike folder names must not be treated as separate volumes or network mounts.
        let lookalike = tmp.path().join("Volumes").join("FakeNas").join("smb");
        std::fs::create_dir_all(&lookalike).unwrap();
        assert_eq!(drive_key(&lookalike).as_deref(), Some(tmp_key.as_str()));
        assert_eq!(drive_seeks(&lookalike), drive_seeks(tmp.path()));

        // Remote URLs and relative paths are rejected rather than probed as local disks.
        assert_eq!(drive_key(Path::new("smb://nas/share/file.txt")), None);
        assert_eq!(drive_key(Path::new("relative/path")), None);
        assert!(!drive_seeks(Path::new("relative/path")));
    }
}
