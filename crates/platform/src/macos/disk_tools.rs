//! diskutil owns native filesystem maintenance and authorization. Disk Utility owns advanced tools.
use crate::disk_tools::{self, Action, Error, Volume};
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
        let text = |key: &str| {
            dict.objectForKey(&NSString::from_str(key))
                .and_then(|v| v.downcast::<NSString>().ok())
                .map_or_default(|v| v.to_string())
        };
        let flag = |key: &str| {
            dict.objectForKey(&NSString::from_str(key))
                .and_then(|v| v.downcast::<NSNumber>().ok())
                .map(|v| v.boolValue())
        };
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
        })
    })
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
