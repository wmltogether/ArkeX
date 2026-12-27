// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use super::*;

#[test]
fn macos_desktop_media_does_not_promote_ordinary_named_folders_to_devices() {
    let fixture = tempfile::tempdir().unwrap();
    let parent = desktop_volume(fixture.path()).unwrap();
    for name in ["SD_CARD", "disc.iso", "Volumes/Optical Disc"] {
        let lookalike = fixture.path().join(name);
        std::fs::create_dir_all(&lookalike).unwrap();
        let actual = desktop_volume(&lookalike).unwrap();
        assert_eq!(actual.root, parent.root);
        assert_eq!(actual.media, parent.media);
    }
}

#[test]
#[ignore = "requires an externally attached owned ISO fixture"]
fn macos_desktop_owned_iso_reports_optical_media() {
    let root = PathBuf::from(std::env::var_os("ARKEX_ISO_TEST_MOUNT").expect("owned ISO mount"));
    assert_eq!(
        std::fs::read(root.join("README.txt")).unwrap(),
        b"ArkeX owned ISO mount acceptance fixture.\n"
    );
    let volume = desktop_volume(&root).unwrap();
    assert_eq!(volume.root, root);
    assert_eq!(volume.media, crate::types::DriveMedia::Optical);
    assert!(super::super::volume_info(&root).unwrap().read_only);
}

fn fixture(root: &str, uuid: Option<&str>) -> VolumeRecord {
    VolumeRecord {
        queried_path: root.into(),
        volume: DesktopVolume {
            root: root.into(),
            info: crate::types::VolumeInfo {
                label: "Fixture Image".into(),
                file_system: "APFS".into(),
                cluster: 4096,
            },
            space: None,
            local: true,
            media: crate::types::DriveMedia::Disk,
            ejectable: false,
        },
        identity: uuid.map(|uuid| VolumeIdentity {
            key: VolumeKey::Uuid(uuid.into()),
            fsid: [1, 2],
            device: 3,
            inode: 4,
        }),
        internal: Some(false),
        native_detachable: Some(true),
    }
}

#[test]
fn macos_desktop_volume_preserves_unknown_capacity_and_readonly_ejectability() {
    let image = fixture("/Volumes/Read Only Image", Some("fixture-uuid"));
    assert!(image.eligible());
    assert_eq!(image.volume.space, None);
    assert_eq!(capacity(Some(23), Some(100)), Some((23, 100)));
    assert_eq!(capacity(None, Some(100)), None);
    assert_eq!(capacity(Some(23), None), None);
    assert_eq!(capacity(Some(-1), Some(100)), None);
    assert_eq!(capacity(Some(101), Some(100)), None);
}

#[test]
fn macos_desktop_eject_rejects_protected_internal_and_unidentified_volumes() {
    for root in ["/", "/System/Volumes/Data", "/dev/fixture"] {
        assert!(!fixture(root, Some("fixture-uuid")).eligible());
    }
    let mut image = fixture("/Volumes/fixture", Some("fixture-uuid"));
    image.internal = Some(true);
    assert!(!image.eligible());
    image.internal = Some(false);
    image.native_detachable = Some(false);
    assert!(!image.eligible());
    image.native_detachable = None;
    assert!(!image.eligible());
    assert!(!fixture("/Volumes/fixture", None).eligible());
    assert!(!fixture("/Volumes/fixture", Some("")).eligible());
}

#[test]
fn macos_desktop_disk_image_may_omit_internal_metadata_but_requires_native_ejectability() {
    let mut image = fixture("/Volumes/fixture", Some("fixture-uuid"));
    image.internal = None;
    assert!(image.eligible());
    image.native_detachable = None;
    assert!(!image.eligible());
    image.native_detachable = Some(false);
    assert!(!image.eligible());
}

#[test]
fn macos_desktop_snapshot_queries_only_visible_roots_and_replaces_menu_cache() {
    let cache = parking_lot::RwLock::new(DesktopCache::default());
    let records = collect_snapshot([PathBuf::from("/Volumes/visible")], |root| {
        Ok(fixture(root.to_str().unwrap(), Some("first-uuid")))
    })
    .unwrap();
    cache.write().replace(records);
    assert!(cache.read().is_ejectable(Path::new("/Volumes/visible")));
    assert!(!cache.read().is_ejectable(Path::new("/Volumes/hidden")));
    assert!(
        !cache
            .read()
            .is_ejectable(Path::new("/Volumes/visible/folder"))
    );
    cache.write().replace(Vec::new());
    assert!(!cache.read().is_ejectable(Path::new("/Volumes/visible")));
}

#[test]
fn macos_desktop_snapshot_preserves_real_failures_and_ignores_disappeared_mounts() {
    let roots = [PathBuf::from("/Volumes/disappeared")];
    assert!(
        collect_snapshot(roots.clone(), |_| {
            Err(io::Error::from(io::ErrorKind::NotFound).into())
        })
        .unwrap()
        .is_empty()
    );
    assert!(matches!(
        collect_snapshot(roots, |_| Err(io::Error::from(io::ErrorKind::PermissionDenied).into())),
        Err(PlatformError::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied
    ));
}

#[test]
fn macos_desktop_snapshot_does_not_promote_vanished_mount_to_its_parent_volume() {
    let records = collect_snapshot([PathBuf::from("/Volumes/vanished")], |root| {
        let mut record = fixture("/", Some("system-uuid"));
        record.queried_path = root.to_path_buf();
        Ok(record)
    })
    .unwrap();
    assert!(records.is_empty());
}

#[test]
fn macos_desktop_snapshot_accepts_a_visible_alias_to_the_startup_root() {
    let records = collect_snapshot([PathBuf::from("/Volumes/Macintosh HD")], |_| {
        Ok(fixture("/", Some("system-uuid")))
    })
    .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].volume.root, Path::new("/"));
}

#[test]
fn macos_desktop_stale_uuid_cannot_eject_replacement_with_reused_darwin_identity() {
    let cached = fixture("/Volumes/fixture", Some("first-uuid"));
    let replacement = fixture("/Volumes/fixture", Some("replacement-uuid"));
    let mut mutated = false;
    assert!(matches!(
        eject_checked(&cached, &replacement, |_| {
            mutated = true;
            Ok(())
        }),
        Err(EjectError::NotFound)
    ));
    assert!(!mutated);
    assert!(matches!(
        eject_checked(&cached, &fixture("/Volumes/fixture", None), |_| {
            panic!("an unidentified replacement must not be ejected")
        }),
        Err(EjectError::NotFound)
    ));
}

#[test]
fn macos_desktop_eject_revalidates_eligibility_and_preserves_busy_or_denied() {
    let cached = fixture("/Volumes/fixture", Some("fixture-uuid"));
    let mut current = cached.clone();
    current.internal = Some(true);
    assert!(matches!(
        eject_checked(&cached, &current, |_| panic!(
            "internal volume must be preserved"
        )),
        Err(EjectError::NotDrive)
    ));
    for (code, expected) in [
        (libc::EBUSY, "busy"),
        (libc::ENOENT, "missing"),
        (libc::EACCES, "denied"),
    ] {
        let result = eject_checked(&cached, &cached, |_| {
            Err(eject_io_error(io::Error::from_raw_os_error(code)))
        });
        assert!(match (expected, result) {
            ("busy", Err(EjectError::Busy)) | ("missing", Err(EjectError::NotFound)) => true,
            ("denied", Err(EjectError::Shell(message))) => !message.is_empty(),
            _ => false,
        });
    }
}

#[test]
fn macos_desktop_eject_rejects_non_root_before_mutation() {
    assert!(!genuine_root(
        Path::new("/Volumes/fixture/folder"),
        Path::new("/Volumes/fixture")
    ));
    assert!(!genuine_root(Path::new("relative"), Path::new("relative")));
    assert!(genuine_root(
        Path::new("/private/tmp/fixture"),
        Path::new("/private/tmp/fixture")
    ));
}

#[test]
#[ignore = "requires an external driver owning disposable APFS images"]
fn macos_desktop_readonly_image_visibility_busy_replacement_and_native_eject() {
    use std::io::Write as _;
    use std::time::{Duration, Instant};

    let root = PathBuf::from(std::env::var_os("ARKEX_VOLUME_TEST_MOUNT").expect("fixture mount"));
    let fixture_directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
        .join(".agents/temp");
    assert!(root.starts_with(fixture_directory));
    assert!(
        root.parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("arkex-desktop-volume-")
    );
    assert!(
        desktop_volumes()
            .unwrap()
            .iter()
            .all(|volume| volume.root != root)
    );
    let signal = |marker: &str| {
        let mut output = std::io::stdout().lock();
        writeln!(output, "{marker}").unwrap();
        output.flush().unwrap();
    };
    signal("ARKEX_DESKTOP_READY_FOR_VISIBLE");
    let deadline = Instant::now() + Duration::from_secs(20);
    let volume = loop {
        if let Some(volume) = desktop_volumes()
            .unwrap()
            .into_iter()
            .find(|volume| volume.root == root)
        {
            break volume;
        }
        assert!(Instant::now() < deadline, "visible fixture arrival");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(volume.info.label, "ArkeXVolumeFixture");
    assert_eq!(volume.info.file_system, "APFS");
    assert!(volume.info.cluster > 0);
    let (free, total) = volume.space.expect("fixture capacity");
    assert!(free <= total && total > 0);
    assert!(volume.local && volume.ejectable);
    assert!(is_ejectable(&root));
    assert!(super::super::volume_info(&root).unwrap().read_only);
    let file = root.join("counted/alpha");
    assert_eq!(desktop_volume(&file).unwrap().root, root);
    let held = std::fs::File::open(&file).unwrap();
    assert!(matches!(eject_drive(&root), Err(EjectError::Busy)));
    assert!(super::super::mount_points().unwrap().contains(&root));
    drop(held);
    let original = read_desktop_record(&root).unwrap();
    signal("ARKEX_DESKTOP_READY_FOR_REPLACEMENT");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(current) = read_desktop_record(&root)
            && current.volume.root == root
            && current.identity.is_some()
            && current.identity != original.identity
        {
            break;
        }
        assert!(Instant::now() < deadline, "replacement fixture arrival");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(matches!(eject_drive(&root), Err(EjectError::NotFound)));
    assert!(super::super::mount_points().unwrap().contains(&root));
    desktop_volumes().unwrap();
    eject_drive(&root).unwrap();
    assert!(!super::super::mount_points().unwrap().contains(&root));
    assert!(!is_ejectable(&root));
}

#[test]
fn network_detach_requires_matching_source_and_live_mount_identity() {
    let mut network = fixture("/Volumes/Test Share", None);
    network.volume.local = false;
    network.volume.info.file_system = "SMBFS".into();
    network.identity = Some(VolumeIdentity {
        key: VolumeKey::NetworkSource(b"//u@nas/Share".to_vec()),
        fsid: [10, 20],
        device: 30,
        inode: 40,
    });
    assert!(network.eligible());
    let mut lookalike = network.clone();
    lookalike.volume.local = true;
    assert!(!lookalike.eligible());
    let mut replacement = network.clone();
    replacement.identity.as_mut().unwrap().fsid[0] += 1;
    assert!(matches!(
        eject_checked(&network, &replacement, |_| panic!("stale mount")),
        Err(EjectError::NotFound)
    ));
    replacement = network.clone();
    replacement.identity.as_mut().unwrap().key =
        VolumeKey::NetworkSource(b"//u@nas/Other".to_vec());
    assert!(matches!(
        eject_checked(&network, &replacement, |_| panic!("different share")),
        Err(EjectError::NotFound)
    ));
    assert!(eject_checked(&network, &network, |_| Ok(())).is_ok());
}

#[test]
fn network_disconnect_never_detaches_an_ordinary_local_folder() {
    let folder = tempfile::tempdir().unwrap();
    assert!(matches!(
        disconnect_network_drive(folder.path()),
        Err(EjectError::NotDrive)
    ));
    assert!(folder.path().is_dir());
}

#[test]
fn local_media_identity_allows_uuidless_ejection_but_rejects_reused_devices() {
    let mut image = fixture("/Volumes/fixture", None);
    image.identity = Some(VolumeIdentity {
        key: VolumeKey::Media(42),
        fsid: [1, 2],
        device: 3,
        inode: 4,
    });
    assert!(image.eligible());
    assert!(eject_checked(&image, &image, |_| Ok(())).is_ok());
    let mut replacement = image.clone();
    replacement.identity.as_mut().unwrap().key = VolumeKey::Media(43);
    assert!(matches!(
        eject_checked(&image, &replacement, |_| panic!(
            "replacement must remain mounted"
        )),
        Err(EjectError::NotFound)
    ));
    replacement.identity.as_mut().unwrap().key = VolumeKey::Media(0);
    assert!(!replacement.eligible());
    image.volume.local = false;
    assert!(!image.eligible());
}

#[test]
#[ignore = "requires an externally attached disposable ISO fixture"]
fn macos_desktop_owned_iso_without_uuid_can_eject() {
    let root = PathBuf::from(std::env::var_os("ARKEX_ISO_TEST_MOUNT").expect("owned ISO mount"));
    assert!(
        root.parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("arkex-desktop-iso-")
    );
    assert_eq!(
        std::fs::read(root.join("README.txt")).unwrap(),
        b"ArkeX owned ISO mount acceptance fixture.\n"
    );
    let record = read_desktop_record(&root).unwrap();
    assert!(matches!(record.identity.as_ref().unwrap().key, VolumeKey::Media(id) if id != 0));
    assert_eq!(record.volume.media, crate::types::DriveMedia::Optical);
    assert!(record.volume.ejectable);
    assert!(matches!(
        crate::macos::disk_tools::volume(&root),
        Err(crate::disk_tools::Error::Unsupported)
    ));
    assert!(
        desktop_volumes()
            .unwrap()
            .iter()
            .any(|volume| volume.root == root && volume.ejectable)
    );
    assert!(is_ejectable(&root));
    eject_drive(&root).unwrap();
    assert!(!super::super::mount_points().unwrap().contains(&root));
    assert!(!is_ejectable(&root));
}

#[test]
fn macos_desktop_is_optical_matches_only_eligible_verified_optical_volumes() {
    let mut cache = DesktopCache::default();
    let mut optical = fixture("/Volumes/MyDisc", Some("optical-uuid"));
    optical.volume.media = crate::types::DriveMedia::Optical;
    let mut memory_card = fixture("/Volumes/SD", Some("sd-uuid"));
    memory_card.volume.media = crate::types::DriveMedia::MemoryCard;
    let mut ineligible_optical = fixture("/Volumes/InternalDisc", Some("internal-uuid"));
    ineligible_optical.volume.media = crate::types::DriveMedia::Optical;
    ineligible_optical.internal = Some(true);

    cache.replace(vec![optical, memory_card, ineligible_optical]);
    assert!(cache.is_optical(Path::new("/Volumes/MyDisc")));
    assert!(!cache.is_optical(Path::new("/Volumes/MyDisc/subdir")));
    assert!(!cache.is_optical(Path::new("/Volumes/SD")));
    assert!(!cache.is_optical(Path::new("/Volumes/InternalDisc")));
    assert!(!cache.is_optical(Path::new("/Volumes/disc.iso")));
}
