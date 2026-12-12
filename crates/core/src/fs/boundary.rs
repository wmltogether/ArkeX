//! Filesystem boundaries shared by index walks and their native watchers.

use std::path::{Path, PathBuf};

/// Keeps a walk on each root's filesystem. Unix system mounts are not entered; Windows
/// traversal keeps its existing unrestricted filesystem behavior.
pub(crate) struct Boundary {
    #[cfg(unix)]
    roots: Vec<(PathBuf, u64)>,
}

#[cfg(unix)]
impl Boundary {
    pub(crate) fn of(roots: &[PathBuf]) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        let roots = roots
            .iter()
            .filter_map(|root| Some((root.clone(), std::fs::metadata(root).ok()?.dev())))
            .collect();
        Self { roots }
    }

    /// Mount points remain visible, but their contents are outside this walk. Nonexistent fake
    /// filesystem paths retain the original index walk's behavior and can be entered.
    pub(crate) fn stops(&self, dir: &Path) -> bool {
        use std::os::unix::fs::MetadataExt as _;
        let Some((root, root_dev)) = self
            .roots
            .iter()
            .filter(|(root, _)| dir.starts_with(root))
            .max_by_key(|(root, _)| root.as_os_str().len())
        else {
            return false;
        };
        if dir == root {
            return false;
        }
        ["/proc", "/sys", "/dev", "/run"]
            .iter()
            .any(|system| dir == Path::new(system))
            || std::fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.dev() != *root_dev)
    }
}

#[cfg(not(unix))]
impl Boundary {
    pub(crate) fn of(_roots: &[PathBuf]) -> Self {
        Self {}
    }

    #[expect(
        clippy::unused_self,
        reason = "called as on Unix, where the roots decide"
    )]
    pub(crate) fn stops(&self, _dir: &Path) -> bool {
        false
    }
}
