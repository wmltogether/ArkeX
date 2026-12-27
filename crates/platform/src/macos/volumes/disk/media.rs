// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Mounted media classification, independent of physical-disk and seek-cost discovery.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, c_char};
use std::sync::LazyLock;

use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType};
use parking_lot::RwLock;

use super::{
    IoObject, MAX_IOKIT_DEPTH, MAX_IOKIT_NODES, bsd_disk_name, bsd_service, conforms_to,
    create_cf_property, entry_id, parent_entries, whole_disk_fallback,
};
use crate::types::DriveMedia;

const MEDIA_CACHE_CAPACITY: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeMedia {
    Disk,
    Optical,
    MemoryCard,
    Virtual,
}

impl NativeMedia {
    fn classify(self, filesystem: Option<&str>) -> DriveMedia {
        match self {
            Self::MemoryCard => DriveMedia::MemoryCard,
            Self::Optical => DriveMedia::Optical,
            Self::Virtual if matches!(filesystem, Some("cd9660" | "udf")) => DriveMedia::Optical,
            Self::Disk | Self::Virtual => DriveMedia::Disk,
        }
    }
}

#[derive(Default)]
struct MediaCache {
    by_id: HashMap<u64, NativeMedia>,
    order: VecDeque<u64>,
}

impl MediaCache {
    fn insert(&mut self, id: u64, media: NativeMedia) {
        if let Some(existing) = self.by_id.get_mut(&id) {
            *existing = media;
            return;
        }
        if self.by_id.len() == MEDIA_CACHE_CAPACITY
            && let Some(oldest) = self.order.pop_front()
        {
            self.by_id.remove(&oldest);
        }
        self.by_id.insert(id, media);
        self.order.push_back(id);
    }
}

static MEDIA_CACHE: LazyLock<RwLock<MediaCache>> = LazyLock::new(RwLock::default);

fn cached_media(
    cache: &RwLock<MediaCache>,
    registry_id: u64,
    probe: impl FnOnce() -> Option<NativeMedia>,
) -> Option<NativeMedia> {
    let cached = cache.read().by_id.get(&registry_id).copied();
    if let Some(media) = cached {
        return Some(media);
    }
    // Device queries never run while holding the shared cache lock. Failed probes remain retryable.
    let media = probe()?;
    cache.write().insert(registry_id, media);
    Some(media)
}

/// The caller supplies a verified mount record on a background thread.
pub(in crate::macos::volumes) fn drive_media(record: &libc::statfs) -> DriveMedia {
    if record.f_flags & libc::MNT_LOCAL as u32 == 0 {
        return DriveMedia::Disk;
    }
    let Some(bsd) = native_str(&record.f_mntfromname).and_then(bsd_disk_name) else {
        return DriveMedia::Disk;
    };
    let Some(service) = std::iter::successors(Some(bsd), |name| parent_bsd(name)).find_map(service)
    else {
        return DriveMedia::Disk;
    };
    // Registry IDs identify an IOMedia object's lifetime, so reused BSD names cannot hit old media.
    let media = entry_id(&service).and_then(|id| {
        cached_media(&MEDIA_CACHE, id, || {
            probe_media(&service, 0, &mut HashSet::new())
        })
    });
    media.map_or(DriveMedia::Disk, |media| {
        media.classify(native_str(&record.f_fstypename))
    })
}

fn native_str(raw: &[c_char]) -> Option<&str> {
    raw.iter().position(|byte| *byte == 0)?;
    // SAFETY: `raw` contains a NUL and remains borrowed for the returned C string's lifetime.
    unsafe { CStr::from_ptr(raw.as_ptr()) }.to_str().ok()
}

fn parent_bsd(name: &str) -> Option<&str> {
    let (parent, slice) = name.rsplit_once('s')?;
    whole_disk_fallback(parent)?;
    (!slice.is_empty() && slice.bytes().all(|byte| byte.is_ascii_digit())).then_some(parent)
}

fn service(name: &str) -> Option<IoObject> {
    // The name is a suffix of statfs's mount source, bounded by MAXPATHLEN on Darwin.
    let mut buffer = [0u8; libc::MAXPATHLEN as usize];
    let end = name.len().checked_add(1)?;
    let target = buffer.get_mut(..end)?;
    target[..name.len()].copy_from_slice(name.as_bytes());
    bsd_service(CStr::from_bytes_with_nul(target).ok()?)
}

fn probe_media(entry: &IoObject, depth: usize, visited: &mut HashSet<u64>) -> Option<NativeMedia> {
    if depth >= MAX_IOKIT_DEPTH || visited.len() >= MAX_IOKIT_NODES {
        return None;
    }
    if !visited.insert(entry_id(entry)?) {
        return None;
    }
    if [c"IOCDMedia", c"IODVDMedia", c"IOBDMedia"]
        .iter()
        .any(|class| conforms_to(entry, class))
    {
        return Some(NativeMedia::Optical);
    }
    if let Some(transport) = interconnect(entry) {
        // Stop at this device's transport instead of inheriting the backing host's storage media.
        return Some(match transport.as_str() {
            "Secure Digital" => NativeMedia::MemoryCard,
            "Virtual Interface" => NativeMedia::Virtual,
            _ => NativeMedia::Disk,
        });
    }
    parent_entries(entry)
        .iter()
        .find_map(|parent| probe_media(parent, depth + 1, visited))
}

fn interconnect(entry: &IoObject) -> Option<String> {
    let dictionary = create_cf_property(entry, "Protocol Characteristics")?
        .downcast::<CFDictionary>()
        .ok()?;
    // SAFETY: IOKit storage characteristics dictionaries map CFString keys to CFType values.
    let dictionary: CFRetained<CFDictionary<CFString, CFType>> =
        unsafe { CFRetained::cast_unchecked(dictionary) };
    let key = CFString::from_str("Physical Interconnect");
    let value = dictionary
        .get(&key)?
        .downcast::<CFString>()
        .ok()?
        .to_string();
    (!value.is_empty()).then_some(value)
}

#[cfg(test)]
pub(super) fn clear_cache() {
    *MEDIA_CACHE.write() = MediaCache::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_device_hits_skip_probes_but_replacement_registry_ids_do_not() {
        let cache = RwLock::new(MediaCache::default());
        assert_eq!(
            cached_media(&cache, 1, || Some(NativeMedia::Optical)),
            Some(NativeMedia::Optical)
        );
        for _ in 0..200 {
            assert_eq!(
                cached_media(&cache, 1, || panic!("cached device must not be rescanned")),
                Some(NativeMedia::Optical)
            );
        }
        assert_eq!(
            cached_media(&cache, 2, || Some(NativeMedia::MemoryCard)),
            Some(NativeMedia::MemoryCard)
        );
    }

    #[test]
    fn unknown_metadata_retries_without_poisoning_the_cache() {
        let cache = RwLock::new(MediaCache::default());
        assert_eq!(cached_media(&cache, 1, || None), None);
        assert!(cache.read().by_id.is_empty());
        assert_eq!(
            cached_media(&cache, 1, || Some(NativeMedia::MemoryCard)),
            Some(NativeMedia::MemoryCard)
        );
    }

    #[test]
    fn a_probe_can_acquire_the_cache_without_a_read_lock_being_held() {
        let cache = RwLock::new(MediaCache::default());
        assert_eq!(
            cached_media(&cache, 1, || {
                assert!(cache.try_write().is_some());
                Some(NativeMedia::Disk)
            }),
            Some(NativeMedia::Disk)
        );
    }

    #[test]
    fn borrowed_native_names_require_termination_and_preserve_snapshot_fallbacks() {
        assert_eq!(
            native_str(&[b'a'.cast_signed(), 0, b'b'.cast_signed()]),
            Some("a")
        );
        assert_eq!(native_str(&[b'a'.cast_signed()]), None);
        assert_eq!(native_str(&[-1, 0]), None);
        let names: Vec<_> =
            std::iter::successors(Some("disk3s3s1"), |name| parent_bsd(name)).collect();
        assert_eq!(names, ["disk3s3s1", "disk3s3", "disk3"]);
        assert_eq!(parent_bsd("disk3sx"), None);
    }

    #[test]
    fn cache_keeps_native_media_separate_from_the_current_filesystem() {
        for filesystem in [Some("cd9660"), Some("udf")] {
            assert_eq!(NativeMedia::Disk.classify(filesystem), DriveMedia::Disk);
            assert_eq!(
                NativeMedia::Virtual.classify(filesystem),
                DriveMedia::Optical
            );
            assert_eq!(
                NativeMedia::MemoryCard.classify(filesystem),
                DriveMedia::MemoryCard
            );
        }
        assert_eq!(
            NativeMedia::Virtual.classify(Some("apfs")),
            DriveMedia::Disk
        );
        assert_eq!(NativeMedia::Virtual.classify(None), DriveMedia::Disk);
        assert_eq!(
            NativeMedia::Optical.classify(Some("hfs")),
            DriveMedia::Optical
        );
    }

    #[test]
    fn cache_bounds_hotplug_history_and_does_not_duplicate_concurrent_inserts() {
        let mut cache = MediaCache::default();
        for id in 0..MEDIA_CACHE_CAPACITY as u64 {
            cache.insert(id, NativeMedia::Disk);
        }
        cache.insert(0, NativeMedia::MemoryCard);
        assert_eq!(cache.order.len(), MEDIA_CACHE_CAPACITY);
        cache.insert(MEDIA_CACHE_CAPACITY as u64, NativeMedia::Optical);
        assert_eq!(cache.by_id.len(), MEDIA_CACHE_CAPACITY);
        assert_eq!(cache.order.len(), MEDIA_CACHE_CAPACITY);
        assert!(!cache.by_id.contains_key(&0));
        assert_eq!(
            cache.by_id[&(MEDIA_CACHE_CAPACITY as u64)],
            NativeMedia::Optical
        );
    }
}
