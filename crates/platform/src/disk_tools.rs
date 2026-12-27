// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Semantic contracts for native volume maintenance. No formatting or partition operations.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
use parking_lot::Mutex;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
use std::collections::HashSet;
use std::path::PathBuf;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
use std::sync::LazyLock;

/// A verified native filesystem identity. Adapters revalidate both identifiers before use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    /// Native device locator, interpreted only by its owning adapter.
    pub id: String,
    /// Stable filesystem identity used to reject device-locator reuse.
    pub identity: String,
    /// Native volume label.
    pub name: String,
    /// Filesystem display name reported by the native service.
    pub file_system: String,
    /// Current mounted root; absent after unmount.
    pub mount_point: Option<PathBuf>,
    /// Operations allowed by the current verified state.
    pub actions: Vec<Action>,
    /// Optional native information for the selected filesystem, collected with this snapshot.
    pub details: Details,
}

/// Facts may be unavailable independently; absence must not be displayed as a negative result.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Details {
    /// Native filesystem or shared-container capacity in bytes.
    pub capacity: Option<u64>,
    /// A consistent accounting of the selected filesystem's storage scope.
    pub space: Option<SpaceUsage>,
    /// Whether the selected volume is read-only.
    pub read_only: Option<bool>,
    /// Whether native storage encryption protects this volume.
    pub encrypted: Option<bool>,
    /// Whether filesystem ownership is enabled, when the platform reports it.
    pub owners_enabled: Option<bool>,
    /// Human-readable native connection protocol.
    pub connection: Option<String>,
    /// Native device name for display, independent of the operation locator.
    pub device: Option<String>,
    /// Present only when the selected mounted filesystem is a verified snapshot.
    pub snapshot: Option<Snapshot>,
}

/// Native snapshot facts; either textual field may be unavailable.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Native snapshot name.
    pub name: String,
    /// Native snapshot UUID.
    pub uuid: String,
}

/// Byte counts validated at the native boundary before reaching the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpaceUsage {
    total: u64,
    used: u64,
    free: u64,
    other: Option<u64>,
}

impl SpaceUsage {
    /// An ordinary filesystem without shared-container accounting.
    pub fn filesystem(total: u64, free: u64) -> Option<Self> {
        (total > 0 && free <= total).then_some(Self {
            total,
            used: total.saturating_sub(free),
            free,
            other: None,
        })
    }

    /// Shared native storage; the remainder includes other volumes and container overhead.
    pub fn shared(total: u64, used: u64, free: u64) -> Option<Self> {
        let other = total.checked_sub(used.checked_add(free)?)?;
        (total > 0).then_some(Self {
            total,
            used,
            free,
            other: Some(other),
        })
    }

    /// Total bytes in this accounting scope.
    pub fn total(self) -> u64 {
        self.total
    }
    /// Bytes attributed to the selected filesystem by its native adapter.
    pub fn used(self) -> u64 {
        self.used
    }
    /// Free or user-available bytes reported by the native adapter.
    pub fn free(self) -> u64 {
        self.free
    }
    /// Shared storage outside the selected filesystem; absent on ordinary filesystems.
    pub fn other(self) -> Option<u64> {
        self.other
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Volume maintenance verbs, excluding erase and partition operations.
pub enum Action {
    /// Mount using the system-selected location and options.
    Mount,
    /// Unmount without forcing open files closed.
    Unmount,
    /// Check filesystem consistency without repairing errors.
    Check,
    /// Ask the native service to repair an unmounted filesystem.
    Repair,
}

#[derive(Debug, thiserror::Error)]
/// Expected service, identity and maintenance failures; localized by the app.
pub enum Error {
    #[error("native disk service is unavailable")]
    /// Required native service or manager could not be reached.
    Unavailable,
    #[error("volume identity changed; reopen its properties")]
    /// The selected device disconnected or its identity changed.
    Changed,
    #[error("operation is not supported for this volume")]
    /// Current filesystem or mount state cannot perform the operation.
    Unsupported,
    #[error("a native disk operation is already running")]
    /// Another maintenance operation or open files prevent this request.
    Busy,
    #[error("filesystem check or repair reported remaining errors")]
    /// The service completed but reported remaining filesystem errors.
    Inconsistent,
    #[error("native disk command failed with status {0:?}")]
    /// Native process failed, preserving its exit status without raw output.
    Failed(Option<i32>),
    #[error("{0}")]
    /// Expected I/O or native authorization failure.
    Io(#[from] std::io::Error),
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
static ACTIVE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(crate) struct Operation(String);
#[cfg(any(target_os = "macos", target_os = "linux", test))]
impl Drop for Operation {
    fn drop(&mut self) {
        ACTIVE.lock().remove(&self.0);
    }
}
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(crate) fn begin(volume: &Volume) -> Result<Operation, Error> {
    let key = volume.id.clone();
    if !ACTIVE.lock().insert(key.clone()) {
        return Err(Error::Busy);
    }
    Ok(Operation(key))
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(crate) fn authorize(expected: &Volume, current: &Volume, action: Action) -> Result<(), Error> {
    if expected.id != current.id
        || expected.identity.is_empty()
        || expected.identity != current.identity
    {
        return Err(Error::Changed);
    }
    if !current.actions.contains(&action) {
        return Err(Error::Unsupported);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn volume() -> Volume {
        Volume {
            id: "fixture-device".into(),
            identity: "fixture-uuid".into(),
            name: String::new(),
            file_system: String::new(),
            mount_point: None,
            actions: vec![Action::Mount],
            details: Details::default(),
        }
    }
    #[test]
    fn storage_accounting_rejects_invalid_native_totals() {
        assert!(SpaceUsage::filesystem(0, 0).is_none());
        assert!(SpaceUsage::filesystem(100, 101).is_none());
        let ordinary = SpaceUsage::filesystem(100, 40).unwrap();
        assert_eq!(
            (ordinary.used(), ordinary.free(), ordinary.other()),
            (60, 40, None)
        );
        let shared = SpaceUsage::shared(100, 30, 40).unwrap();
        assert_eq!(shared.other(), Some(30));
        assert_eq!(
            shared.used() + shared.free() + shared.other().unwrap(),
            shared.total()
        );
        assert!(SpaceUsage::shared(100, 80, 40).is_none());
        assert!(SpaceUsage::shared(u64::MAX, u64::MAX, 1).is_none());
    }

    #[test]
    fn replacement_and_unsupported_actions_are_rejected() {
        let expected = volume();
        let mut current = expected.clone();
        assert!(authorize(&expected, &current, Action::Mount).is_ok());
        assert!(matches!(
            authorize(&expected, &current, Action::Repair),
            Err(Error::Unsupported)
        ));
        current.identity = "replacement".into();
        assert!(matches!(
            authorize(&expected, &current, Action::Mount),
            Err(Error::Changed)
        ));
        current = expected.clone();
        current.id = "other-device".into();
        assert!(matches!(
            authorize(&expected, &current, Action::Mount),
            Err(Error::Changed)
        ));
    }
    #[test]
    fn duplicate_operations_are_refused_until_the_guard_finishes() {
        let volume = volume();
        let guard = begin(&volume).unwrap();
        assert!(matches!(begin(&volume), Err(Error::Busy)));
        drop(guard);
        assert!(begin(&volume).is_ok());
    }
}
