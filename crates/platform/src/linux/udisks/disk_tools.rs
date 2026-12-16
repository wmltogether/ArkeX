//! Native volume maintenance on UDisks2. Its service owns authorization and filesystem tools.
use super::{BLOCK, FILESYSTEM, NAME, Props, mount_points, objects, text};
use crate::disk_tools::{self, Action, Error, Volume};
use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use zbus::blocking::Connection;
use zbus::zvariant::Value;

fn service() -> Result<Connection, Error> {
    Connection::system().map_err(bus_error)
}
fn bus_error(error: zbus::Error) -> Error {
    if let zbus::Error::MethodError(name, _, _) = &error {
        return match name.as_str() {
            "org.freedesktop.UDisks2.Error.DeviceBusy" => Error::Busy,
            "org.freedesktop.UDisks2.Error.NotSupported" => Error::Unsupported,
            "org.freedesktop.UDisks2.Error.NotAuthorized"
            | "org.freedesktop.UDisks2.Error.NotAuthorizedDismissed" => {
                Error::Io(std::io::ErrorKind::PermissionDenied.into())
            }
            _ => Error::Unavailable,
        };
    }
    Error::Unavailable
}

/// Read an actual mounted filesystem root. No synthetic or network mount becomes a block device.
pub fn volume(root: &Path) -> Result<Option<Volume>, Error> {
    let bus = service()?;
    let canonical = std::fs::canonicalize(root)?;
    let all = objects(&bus).map_err(bus_error)?;
    for (path, interfaces) in &all {
        let Some(filesystem) = interfaces.get(FILESYSTEM) else {
            continue;
        };
        if !mount_points(filesystem)
            .iter()
            .any(|p| std::fs::canonicalize(p).is_ok_and(|p| p == canonical))
        {
            continue;
        }
        let Some(block) = interfaces.get(BLOCK) else {
            continue;
        };
        return describe(path.as_str(), block, filesystem, |method, fs| {
            supported(&bus, method, fs)
        })
        .map(Some);
    }
    Ok(None)
}

fn read(bus: &Connection, expected: &Volume) -> Result<Volume, Error> {
    let all = objects(bus).map_err(bus_error)?;
    let (_, interfaces) = all
        .iter()
        .find(|(path, _)| path.as_str() == expected.id)
        .ok_or(Error::Changed)?;
    let block = interfaces.get(BLOCK).ok_or(Error::Changed)?;
    let filesystem = interfaces.get(FILESYSTEM).ok_or(Error::Changed)?;
    let current = describe(&expected.id, block, filesystem, |method, fs| {
        supported(bus, method, fs)
    })?;
    if current.identity != expected.identity {
        return Err(Error::Changed);
    }
    Ok(current)
}

/// Re-read the selected identity after mount topology changes. Background thread.
pub fn refresh(expected: &Volume) -> Result<Volume, Error> {
    read(&service()?, expected)
}

fn supported(bus: &Connection, method: &str, filesystem: &str) -> bool {
    bus.call_method(
        Some(NAME),
        "/org/freedesktop/UDisks2/Manager",
        Some("org.freedesktop.UDisks2.Manager"),
        method,
        &(filesystem,),
    )
    .and_then(|reply| reply.body().deserialize::<(bool, String)>())
    .is_ok_and(|(available, _)| available)
}

fn describe(
    id: &str,
    block: &Props,
    properties: &Props,
    supported: impl Fn(&str, &str) -> bool,
) -> Result<Volume, Error> {
    let uuid = text(block, "IdUUID")
        .filter(|s| !s.is_empty())
        .ok_or(Error::Unsupported)?;
    let device = match block.get("DeviceNumber").map(|v| &**v) {
        Some(Value::U64(n)) => *n,
        _ => return Err(Error::Unsupported),
    };
    let file_system = text(block, "IdType").unwrap_or_default().to_owned();
    if !matches!(
        properties.get("MountPoints").map(|v| &**v),
        Some(Value::Array(_))
    ) {
        return Err(Error::Unsupported);
    }
    let mounts = mount_points(properties);
    let system = !matches!(
        block.get("HintSystem").map(|v| &**v),
        Some(Value::Bool(false))
    ) || mounts.iter().any(|p| p == Path::new("/"));
    let mounted = !mounts.is_empty();
    let can_check = !mounted && supported("CanCheck", &file_system);
    let can_repair = !mounted
        && !system
        && matches!(
            block.get("ReadOnly").map(|v| &**v),
            Some(Value::Bool(false))
        )
        && supported("CanRepair", &file_system);
    let mut actions = Vec::new();
    if !system {
        actions.push(if mounted {
            Action::Unmount
        } else {
            Action::Mount
        });
    }
    if can_check {
        actions.push(Action::Check);
    }
    if can_repair {
        actions.push(Action::Repair);
    }
    Ok(Volume {
        id: id.into(),
        identity: format!("{device}:{uuid}"),
        name: text(block, "IdLabel").unwrap_or_default().into(),
        file_system: file_system.to_ascii_uppercase(),
        mount_point: mounts.into_iter().next(),
        actions,
    })
}

/// No force option, implicit unmount, privileged shell or filesystem-specific command line.
pub fn perform(expected: &Volume, action: Action) -> Result<Volume, Error> {
    let _running = disk_tools::begin(expected)?;
    // UDisks Check/Repair may take hours. The service continues even if a client disappears.
    let bus = zbus::blocking::connection::Builder::system()
        .map_err(bus_error)?
        .method_timeout(std::time::Duration::from_hours(24))
        .build()
        .map_err(bus_error)?;
    let current = read(&bus, expected)?;
    disk_tools::authorize(expected, &current, action)?;
    let method = match action {
        Action::Mount => "Mount",
        Action::Unmount => "Unmount",
        Action::Check => "Check",
        Action::Repair => "Repair",
    };
    let options: HashMap<&str, Value<'_>> = HashMap::new();
    let reply = bus
        .call_method(
            Some(NAME),
            current.id.as_str(),
            Some(FILESYSTEM),
            method,
            &(options,),
        )
        .map_err(bus_error)?;
    match action {
        Action::Check | Action::Repair => {
            if !reply.body().deserialize::<bool>().map_err(bus_error)? {
                return Err(Error::Inconsistent);
            }
        }
        Action::Mount => {
            let _: String = reply.body().deserialize().map_err(bus_error)?;
        }
        Action::Unmount => {
            let _: () = reply.body().deserialize().map_err(bus_error)?;
        }
    }
    read(&bus, expected)
}

/// Use an installed desktop manager; never install one or change a desktop association.
pub fn open_manager() -> Result<(), Error> {
    let entry = [
        "org.gnome.DiskUtility.desktop",
        "org.kde.partitionmanager.desktop",
    ]
    .iter()
    .find_map(|id| crate::linux::apps::find(id))
    .ok_or(Error::Unavailable)?;
    if entry.terminal {
        return Err(Error::Unsupported);
    }
    let lines = crate::linux::apps::command_lines(&entry, &[]);
    let line = lines
        .first()
        .filter(|line| !line.is_empty())
        .ok_or(Error::Unavailable)?;
    let mut child = Command::new(&line[0])
        .args(&line[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    crate::spawn_thread("disk-manager-reaper", move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::{OwnedValue, Str};
    fn block(system: bool, read_only: bool) -> Props {
        HashMap::from([
            ("IdUUID".into(), OwnedValue::from(Str::from("owned-uuid"))),
            ("IdType".into(), OwnedValue::from(Str::from("ext4"))),
            ("DeviceNumber".into(), OwnedValue::from(42_u64)),
            ("HintSystem".into(), OwnedValue::from(system)),
            ("ReadOnly".into(), OwnedValue::from(read_only)),
        ])
    }
    fn filesystem(mounted: bool) -> Props {
        if !mounted {
            return HashMap::new();
        }
        let points = Value::from(vec![b"/media/fixture\0".to_vec()]);
        HashMap::from([("MountPoints".into(), points.try_into().unwrap())])
    }
    #[test]
    fn native_capabilities_require_unmount_service_support_and_safe_volume_state() {
        let mounted = describe(
            "/fixture",
            &block(false, false),
            &filesystem(true),
            |_, _| true,
        )
        .unwrap();
        assert_eq!(mounted.actions, vec![Action::Unmount]);
        let unmounted = describe(
            "/fixture",
            &block(false, false),
            &filesystem(false),
            |_, filesystem| {
                assert_eq!(filesystem, "ext4");
                true
            },
        )
        .unwrap();
        assert_eq!(unmounted.file_system, "EXT4");
        assert_eq!(
            unmounted.actions,
            vec![Action::Mount, Action::Check, Action::Repair]
        );
        let system = describe(
            "/fixture",
            &block(true, false),
            &filesystem(false),
            |_, _| true,
        )
        .unwrap();
        assert_eq!(system.actions, vec![Action::Check]);
        let read_only = describe(
            "/fixture",
            &block(false, true),
            &filesystem(false),
            |_, _| true,
        )
        .unwrap();
        assert!(!read_only.actions.contains(&Action::Repair));
        let unsupported = describe(
            "/fixture",
            &block(false, false),
            &filesystem(false),
            |_, _| false,
        )
        .unwrap();
        assert_eq!(unsupported.actions, vec![Action::Mount]);
        let mut unknown = block(false, false);
        unknown.remove("IdUUID");
        assert!(matches!(
            describe("/fixture", &unknown, &filesystem(false), |_, _| true),
            Err(Error::Unsupported)
        ));
    }
}
