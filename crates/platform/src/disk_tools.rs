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
        }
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
