// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! diskutil owns native filesystem maintenance and authorization. Disk Utility owns advanced tools.
use crate::disk_tools::{self, Action, Details, Error, Snapshot, SpaceUsage, Volume};
use objc2::rc::autoreleasepool;
use objc2_foundation::{
    NSData, NSDictionary, NSNumber, NSPropertyListMutabilityOptions, NSPropertyListSerialization,
    NSString,
};
use std::path::Path;
use std::process::{Command, Stdio};

const DISKUTIL: &str = "/usr/sbin/diskutil";

/// Resolve only an actual mounted local filesystem root. Background thread.
pub fn volume(root: &Path) -> Result<Option<Volume>, Error> {
    let native = super::volumes::volume_info(root)?;
    if !native.local || std::fs::canonicalize(root)? != std::fs::canonicalize(&native.mount_point)?
    {
        return Ok(None);
    }
    read(root).map(Some)
}

/// Preserve the selected UUID after unmount; never resolve a replacement from the old mount path.
pub fn refresh(expected: &Volume) -> Result<Volume, Error> {
    let current = read(Path::new(&expected.id))?;
    if current.id != expected.id || current.identity != expected.identity {
        return Err(Error::Changed);
    }
    Ok(current)
}

/// Revalidate and run one non-forced operation. Never kill a filesystem repair mid-operation.
pub fn perform(expected: &Volume, action: Action) -> Result<Volume, Error> {
    let _running = disk_tools::begin(expected)?;
    let current = refresh(expected)?;
    disk_tools::authorize(expected, &current, action)?;
    let verb = match action {
        Action::Mount => "mount",
        Action::Unmount => "unmount",
        Action::Check => "verifyVolume",
        Action::Repair => "repairVolume",
    };
    let status = Command::new(DISKUTIL)
        .args([verb, &current.id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(Error::Failed(status.code()));
    }
    refresh(expected)
}

/// Launch the system-owned manager without an erase/partition command or privileged script.
pub fn open_manager() -> Result<(), Error> {
    let status = Command::new("/usr/bin/open")
        .args(["-b", "com.apple.DiskUtility"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::Unavailable)
    }
}

fn read(device: &Path) -> Result<Volume, Error> {
    let output = Command::new(DISKUTIL)
        .args(["info", "-plist"])
        .arg(device)
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(Error::Failed(output.status.code()));
    }
    parse(&output.stdout)
}

fn parse(bytes: &[u8]) -> Result<Volume, Error> {
    autoreleasepool(|_| {
        let data = NSData::with_bytes(bytes);
        // SAFETY: No format output is requested; Foundation validates the immutable plist bytes.
        let object = unsafe {
            NSPropertyListSerialization::propertyListWithData_options_format_error(
                &data,
                NSPropertyListMutabilityOptions::Immutable,
                std::ptr::null_mut(),
            )
        }
        .map_err(|_invalid_plist| Error::Unavailable)?;
        let dict = object
            .downcast::<NSDictionary>()
            .map_err(|_unexpected_type| Error::Unavailable)?;
        let text = |key| string(&dict, key);
        let flag = |key| boolean(&dict, key);
        let id = text("DeviceIdentifier");
        let identity = text("VolumeUUID");
        if !valid_device(&id) || identity.is_empty() {
            return Err(Error::Unsupported);
        }
        let mount = text("MountPoint");
        let mounted = !mount.is_empty();
        let external = flag("Internal") == Some(false);
        let writable = flag("WritableMedia") == Some(true);
        let file_system = text("FilesystemType");
        let known = matches!(file_system.as_str(), "apfs" | "hfs" | "exfat" | "msdos");
        let mut actions = Vec::new();
        if external {
            actions.push(if mounted {
                Action::Unmount
            } else {
                Action::Mount
            });
        }
        if known {
            actions.push(Action::Check);
        }
        if external && writable && !mounted && known {
            actions.push(Action::Repair);
        }
        Ok(Volume {
            id,
            identity,
            name: text("VolumeName"),
            file_system: super::volumes::filesystem_display_name(&file_system),
            mount_point: mounted.then(|| mount.into()),
            actions,
            details: details(&dict, &file_system),
        })
    })
}

fn string(dict: &NSDictionary, key: &str) -> String {
    dict.objectForKey(&NSString::from_str(key))
        .and_then(|v| v.downcast::<NSString>().ok())
        .map_or_default(|v| v.to_string())
}

fn boolean(dict: &NSDictionary, key: &str) -> Option<bool> {
    dict.objectForKey(&NSString::from_str(key))
        .and_then(|v| v.downcast::<NSNumber>().ok())
        .map(|v| v.boolValue())
}

fn bytes_count(dict: &NSDictionary, key: &str) -> Option<u64> {
    dict.objectForKey(&NSString::from_str(key))
        .and_then(|v| v.downcast::<NSNumber>().ok())
        .and_then(|v| u64::try_from(v.longLongValue()).ok())
}

fn details(dict: &NSDictionary, filesystem: &str) -> Details {
    let count = |key| bytes_count(dict, key);
    let capacity = if filesystem == "apfs" {
        count("APFSContainerSize").or_else(|| count("TotalSize"))
    } else {
        count("VolumeTotalSpace")
            .or_else(|| count("TotalSize"))
            .or_else(|| count("Size"))
    }
    .filter(|n| *n > 0);
    let space = capacity.and_then(|total| {
        if filesystem == "apfs" {
            SpaceUsage::shared(total, count("CapacityInUse")?, count("APFSContainerFree")?)
        } else if !string(dict, "MountPoint").is_empty() {
            SpaceUsage::filesystem(
                total,
                count("VolumeFreeSpace").or_else(|| count("FreeSpace"))?,
            )
        } else {
            None
        }
    });
    let optional = |key| {
        let value = string(dict, key);
        (!value.is_empty()).then_some(value)
    };
    Details {
        capacity,
        space,
        read_only: boolean(dict, "WritableVolume")
            .or_else(|| boolean(dict, "Writable"))
            .map(|v| !v),
        encrypted: boolean(dict, "Encryption").or_else(|| boolean(dict, "FileVault")),
        owners_enabled: boolean(dict, "GlobalPermissionsEnabled"),
        connection: optional("BusProtocol"),
        device: optional("DeviceIdentifier"),
        snapshot: (boolean(dict, "APFSSnapshot") == Some(true)).then(|| Snapshot {
            name: string(dict, "APFSSnapshotName"),
            uuid: string(dict, "APFSSnapshotUUID"),
        }),
    }
}

fn valid_device(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("disk") else {
        return false;
    };
    let mut parts = rest.split('s');
    parts
        .next()
        .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && parts.all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod parser_tests {
    use super::*;
    #[test]
    fn only_native_disk_identifiers_are_commands() {
        for id in ["disk0", "disk12s3", "disk3s1s1"] {
            assert!(valid_device(id));
        }
        for id in [
            "disk",
            "-all",
            "/dev/disk0",
            "disk0;echo",
            "disk0s",
            "diskss1",
        ] {
            assert!(!valid_device(id));
        }
    }
    #[test]
    fn plist_capabilities_exclude_boot_mutation_and_mounted_repair() {
        let plist = |internal, mounted| {
            let mount = if mounted == "true" {
                "/Volumes/Fixture"
            } else {
                ""
            };
            format!(
                r#"<?xml version="1.0"?><plist version="1.0"><dict><key>DeviceIdentifier</key><string>disk9s1</string><key>VolumeUUID</key><string>owned-fixture</string><key>FilesystemType</key><string>apfs</string><key>Internal</key><{internal}/><key>WritableMedia</key><true/><key>WritableVolume</key><true/><key>MountPoint</key><string>{mount}</string></dict></plist>"#
            )
        };
        let internal = parse(plist("true", "true").as_bytes()).unwrap();
        assert_eq!(internal.actions, vec![Action::Check]);
        assert_eq!(internal.file_system, "APFS");
        let mounted = parse(plist("false", "true").as_bytes()).unwrap();
        assert_eq!(mounted.actions, vec![Action::Unmount, Action::Check]);
        let unmounted = parse(plist("false", "false").as_bytes()).unwrap();
        assert!(unmounted.actions.contains(&Action::Mount));
        assert!(unmounted.actions.contains(&Action::Repair));
        assert!(parse(b"invalid").is_err());
    }
}

#[cfg(test)]
mod information_tests {
    use super::*;

    fn information(filesystem: &str, extra: &str) -> Volume {
        parse(
            format!(
                r#"<?xml version="1.0"?><plist version="1.0"><dict>
        <key>DeviceIdentifier</key><string>disk9s1</string>
        <key>VolumeUUID</key><string>owned-fixture</string>
        <key>FilesystemType</key><string>{filesystem}</string>
        <key>MountPoint</key><string>/Volumes/Fixture</string>{extra}</dict></plist>"#
            )
            .as_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn ordinary_filesystems_have_generic_capacity_without_shared_or_snapshot_claims() {
        for fs in ["hfs", "exfat", "msdos", "ntfs", "thirdparty"] {
            let volume = information(
                fs,
                r"<key>TotalSize</key><integer>1000</integer>
                <key>FreeSpace</key><integer>400</integer><key>WritableVolume</key><false/>",
            );
            assert_eq!(volume.file_system, fs.to_ascii_uppercase());
            assert_eq!(volume.details.capacity, Some(1000));
            let space = volume.details.space.unwrap();
            assert_eq!(
                (space.used(), space.free(), space.other()),
                (600, 400, None)
            );
            assert_eq!(volume.details.read_only, Some(true));
            assert!(volume.details.snapshot.is_none());
            assert!(volume.details.encrypted.is_none());
            assert!(volume.details.owners_enabled.is_none());
            assert!(volume.details.connection.is_none());
        }
    }

    #[test]
    fn apfs_snapshot_information_preserves_its_selected_storage_scope() {
        let volume = information(
            "apfs",
            r"<key>APFSContainerSize</key><integer>1000</integer>
            <key>APFSContainerFree</key><integer>400</integer><key>CapacityInUse</key><integer>300</integer>
            <key>APFSSnapshot</key><true/><key>APFSSnapshotName</key><string>Owned snapshot</string>
            <key>APFSSnapshotUUID</key><string>owned-snapshot-uuid</string>
            <key>Encryption</key><true/><key>GlobalPermissionsEnabled</key><false/>
            <key>BusProtocol</key><string>USB</string>",
        );
        let details = volume.details;
        let space = details.space.unwrap();
        assert_eq!(
            (space.total(), space.used(), space.free(), space.other()),
            (1000, 300, 400, Some(300))
        );
        assert_eq!(details.encrypted, Some(true));
        assert_eq!(details.owners_enabled, Some(false));
        assert_eq!(details.connection.as_deref(), Some("USB"));
        assert_eq!(details.snapshot.unwrap().uuid, "owned-snapshot-uuid");
    }

    #[test]
    fn partial_or_inconsistent_capacity_does_not_become_a_full_or_empty_volume() {
        for (fs, extra) in [
            (
                "apfs",
                "<key>APFSContainerSize</key><integer>1000</integer>",
            ),
            ("exfat", "<key>TotalSize</key><integer>1000</integer>"),
            (
                "hfs",
                "<key>TotalSize</key><integer>-1</integer><key>FreeSpace</key><integer>0</integer>",
            ),
            (
                "ntfs",
                "<key>TotalSize</key><integer>100</integer><key>FreeSpace</key><integer>200</integer>",
            ),
        ] {
            assert!(information(fs, extra).details.space.is_none());
        }
    }
}
