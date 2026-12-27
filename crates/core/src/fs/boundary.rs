// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Filesystem boundaries shared by index walks and their native watchers.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Where a walk stays inside its roots. On Unix a root's folders on another file system (a disk
/// mounted below it, `/proc`, `/sys`) are not entered, and never `/proc`, `/sys`, `/dev` or
/// `/run`, whatever they are mounted from; on Windows nothing is held back. The exception is a
/// btrfs file system, whose subvolumes each have a device number of their own: the subvolumes of
/// the root's file system that are mounted below the root are entered (once each, never
/// snapshots or the top level), see `mounts::Mounts::walk_plan`. Linux's tree watcher
/// keeps to the same folders (`tree_watch.rs`).
pub(crate) struct Boundary {
    /// Each root with what is on it; roots that can't be read are left out.
    #[cfg(unix)]
    roots: Vec<Scope>,
}

/// One root of a [`Boundary`].
#[cfg(unix)]
struct Scope {
    root: PathBuf,
    /// The devices (`st_dev`) the walk may be on: the root's, and those of the subvolumes mounted
    /// below it that it enters.
    devs: Vec<u64>,
    /// Mount points below the root that show what the walk reaches anyway, or must stay out
    /// (see `mounts::WalkPlan::skip`). Usually empty.
    skip: HashSet<PathBuf>,
}

#[cfg(unix)]
impl Boundary {
    /// Reads the mount table once for all the folders the walk will ask about.
    pub(crate) fn of(roots: &[PathBuf]) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        let table = crate::mounts::Mounts::read().unwrap_or_default();
        let dev_of = |dir: &Path| std::fs::metadata(dir).ok().map(|m| m.dev());
        let roots = roots
            .iter()
            .filter_map(|root| {
                let mut devs = vec![dev_of(root.as_path())?];
                let plan = table.walk_plan(root);
                devs.extend(
                    plan.enter
                        .iter()
                        .filter_map(|point| dev_of(point.as_path())),
                );
                Some(Scope {
                    root: root.clone(),
                    devs,
                    skip: plan.skip.into_iter().collect(),
                })
            })
            .collect();
        Self { roots }
    }

    /// Whether the folder at `dir` is not listed: it is one of the system's own, or on another
    /// file system than the root holding it. A path that doesn't exist on disk (a fake file
    /// system in tests) is entered.
    pub(crate) fn stops(&self, dir: &Path) -> bool {
        use std::os::unix::fs::MetadataExt as _;
        let Some(scope) = self
            .roots
            .iter()
            .filter(|s| dir.starts_with(&s.root))
            .max_by_key(|s| s.root.as_os_str().len())
        else {
            return false;
        };
        if dir == scope.root {
            return false;
        }
        crate::mounts::SYSTEM_FOLDERS
            .iter()
            .any(|system| dir == Path::new(system))
            || (!scope.skip.is_empty() && scope.skip.contains(dir))
            || std::fs::symlink_metadata(dir).is_ok_and(|m| !scope.devs.contains(&m.dev()))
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
