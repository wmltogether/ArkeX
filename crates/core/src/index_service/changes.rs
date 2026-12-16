//! Recording changes: the folder watches, and stat'ing changed paths (from a watch or the
//! journal) into the overlay.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::Instant;

use super::{
    MOVED_IN_MAX, NEEDLESS_REMOVALS_EVERY, OVERLAY_MAX, PendingKind, RELIST_COST_FACTOR,
    RELIST_KEPT, RELIST_WAIT_MAX, RESCAN_MIN_GAP, Rebuild, RelistMode, SETTLE, Shared, spawn,
};
use crate::entry::Entry;
use crate::fs::WatchEvent;
use crate::index::{Index, RootFailure, Seen, descends_into, index_name_key, is_indexable};
use crate::journal::Cursor;

impl Shared {
    /// Watches the roots that don't use the journal.
    pub(super) fn watch_roots(&self, weak: &Weak<Self>) {
        let journaled = self.journaled.lock().clone();
        let which: Vec<usize> = (0..self.opts.roots.len())
            .filter(|&i| !journaled.get(i).copied().unwrap_or(false))
            .collect();
        self.watch_roots_at(weak, &which);
    }

    /// Watches the roots at `which`, but none there is no permission to list: nothing of it is in
    /// the index, and it can't be watched either.
    pub(super) fn watch_roots_at(&self, weak: &Weak<Self>, which: &[usize]) {
        let mut all = true;
        for (i, root) in which
            .iter()
            .filter_map(|&i| self.opts.roots.get(i).map(|root| (i, root)))
        {
            if self.root_failure(i) == Some(RootFailure::Denied) {
                continue;
            }
            let weak = Weak::clone(weak);
            let watched = self.fs.watch_tree(
                root,
                Box::new(move |event| {
                    if let Some(shared) = weak.upgrade() {
                        shared.on_event(event);
                    }
                }),
            );
            match watched {
                Ok(w) => {
                    let mut watchers = self.watchers.lock();
                    if !self.stopped.load(Ordering::Acquire) {
                        watchers.push(w);
                    }
                }
                // The watcher's own error doesn't say so (it calls such a drive not found).
                Err(_) if self.probe_root(i) == Some(RootFailure::Denied) => {
                    self.note_root(i, Some(RootFailure::Denied));
                }
                Err(err) => {
                    all = false;
                    log::warn!("cannot watch {}: {err}", root.display());
                }
            }
        }
        if all {
            self.watch_epoch.fetch_add(1, Ordering::AcqRel);
        }
        self.watch_alive.store(all, Ordering::Release);
    }

    /// Whether the index is known to hold what's on disk now: every journaled root is caught
    /// up, and the others were walked in this run while the folder watcher was working, which
    /// it still is. Not so for a saved index of a share loaded at startup (changes made while
    /// Arke was closed aren't in it), or once the watcher failed or lost events (until a walk
    /// after watching again).
    pub(super) fn is_current(&self) -> bool {
        let journaled = self.journaled.lock().clone();
        let caught_up = self.caught_up.lock().clone();
        let watched = self.has_unjournaled();
        let journals_ok = (0..self.opts.roots.len()).all(|i| {
            !journaled.get(i).copied().unwrap_or(false)
                || caught_up.get(i).copied().unwrap_or(false)
        });
        let epoch = self.watch_epoch.load(Ordering::Acquire);
        journals_ok
            && (!watched
                || (self.watch_alive.load(Ordering::Acquire)
                    && !self.watch_partial.load(Ordering::Acquire)
                    && epoch != 0
                    && self.fresh_epoch.load(Ordering::Acquire) == epoch))
    }

    fn on_event(self: &Arc<Self>, event: WatchEvent) {
        if self.stopped.load(Ordering::Relaxed) {
            return;
        }
        if matches!(event, WatchEvent::Rescan) {
            // Events lost, or the watch broke (a share went away): the index can't be trusted to
            // be current until a walk after watching again.
            self.watch_alive.store(false, Ordering::Release);
        }
        match event {
            WatchEvent::Changed(paths) => self.enqueue(paths.into_iter().map(|p| (p, false))),
            // Not a reason to walk now: a walk would only watch as much again. What isn't
            // watched catches up at the next walk, which tries to watch it again.
            WatchEvent::Partial => {
                if !self.watch_partial.swap(true, Ordering::AcqRel) {
                    log::info!("global search: changes are watched in only part of the folders");
                    (self.on_change)();
                }
            }
            WatchEvent::Rescan => match self.age() {
                Some(age) if age < RESCAN_MIN_GAP => {
                    let wait = RESCAN_MIN_GAP.saturating_sub(age);
                    log::info!(
                        "global search: folder watch lost events, rebuilding in {} s",
                        wait.as_secs()
                    );
                    self.schedule(Rebuild::WatchOverflow, Instant::now() + wait);
                }
                _ => self.request_build(Rebuild::WatchOverflow),
            },
        }
    }

    fn is_cargo_project(&self, dir: &Path) -> bool {
        let known = self.cargo_targets.lock().get(dir).copied();
        known.unwrap_or_else(|| {
            let found = self.fs.stat(&dir.join("Cargo.toml")).is_ok();
            self.cargo_targets.lock().insert(dir.to_path_buf(), found);
            found
        })
    }

    /// With skip-build-dirs: the `node_modules`, Rust project's `target` and the like the path is
    /// inside (the outermost; the last segment itself is still recorded, so a path that is one
    /// isn't inside it). `target` only counts next to a `Cargo.toml`; results are cached.
    fn build_dir_of(&self, path: &Path) -> Option<PathBuf> {
        if !self.opts.skip_build_dirs {
            return None;
        }
        let parts: Vec<_> = path.components().collect();
        let mut prefix = PathBuf::new();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            let name = part.as_os_str().to_string_lossy().to_lowercase();
            let build = crate::index::is_named_build_dir(&name)
                || (name == "target" && self.is_cargo_project(&prefix));
            prefix.push(part);
            if build {
                return Some(prefix);
            }
        }
        None
    }

    /// Whether `path` is one of this service's configured roots.
    fn is_root(&self, path: &Path) -> bool {
        self.opts
            .roots
            .iter()
            .any(|root| crate::path::same(root, path))
    }

    /// Records the relist cooldown for `dir` based on how long listing or walking it took.
    fn record_relist_wait(&self, dir: &Path, elapsed: std::time::Duration) {
        let wait = elapsed.saturating_mul(RELIST_COST_FACTOR);
        let now = Instant::now();
        let mut after = self.relist_after.lock();
        // Only folders still waiting matter: the rest go once there are many.
        if after.len() >= RELIST_KEPT {
            after.retain(|_, at| *at > now);
        }
        after.insert(dir.to_path_buf(), now + wait.min(RELIST_WAIT_MAX));
    }

    /// Whether `dir`'s contents are skipped by exclusion or build-folder rules (the folder itself
    /// stays findable).
    fn skips_contents_of(&self, dir: &Path) -> bool {
        if self.rules().excludes(dir) {
            return true;
        }
        if !self.opts.skip_build_dirs {
            return false;
        }
        let Some(name) = dir.file_name() else {
            return false;
        };
        let name = name.to_string_lossy().to_lowercase();
        crate::index::is_named_build_dir(&name)
            || (name == "target"
                && dir
                    .parent()
                    .is_some_and(|parent| self.is_cargo_project(parent)))
    }

    /// Whether `path` is already known as an active, visible directory in the overlay or base
    /// index. Must be called before recording the new `Seen` entry so a tombstoned directory
    /// transitioning back to visible is recognized as needing subtree discovery.
    fn is_known_visible_dir(&self, path: &Path, base_index: Option<&Index>) -> bool {
        {
            let overlay = self.overlay.lock();
            if overlay.is_removed(path) {
                return false;
            }
            if let Some(seen) = overlay.added_seen(path) {
                return seen.is_dir && !seen.hidden;
            }
        }
        base_index.is_some_and(|index| index.has_entered_dir(path, &self.stopped))
    }

    /// The folder the index skips that `path` is inside (a build folder, an exclusion), whose
    /// changes aren't recorded.
    fn skipped_folder_of(&self, path: &Path) -> Option<PathBuf> {
        self.build_dir_of(path)
            .or_else(|| self.rules().excluded_folder_of(path).map(Path::to_path_buf))
    }

    /// Takes possibly changed paths and stats them in the background. A change inside a folder
    /// the index skips only marks that folder changed ([`SkippedChanges`]).
    ///
    /// [`SkippedChanges`]: super::SkippedChanges
    pub(super) fn enqueue(self: &Arc<Self>, paths: impl Iterator<Item = (PathBuf, bool)>) {
        self.enqueue_with_kind(paths.map(|(path, moved_in)| {
            (
                path,
                if moved_in {
                    PendingKind::MovedIn
                } else {
                    PendingKind::Normal
                },
            )
        }));
    }

    fn record_change(&self, path: PathBuf, seen: Option<Seen>) -> bool {
        let mut overlay = self.overlay.lock();
        // The same overlay lock orders this check against note_root's removal of denied changes.
        if self.is_denied(&path) {
            return false;
        }
        overlay.record(path, seen);
        true
    }

    fn enqueue_with_kind(self: &Arc<Self>, paths: impl Iterator<Item = (PathBuf, PendingKind)>) {
        let roots = &self.opts.roots;
        let mut skipped: Vec<PathBuf> = Vec::new();
        let too_many = {
            let mut pending = self.pending.lock();
            pending.extend(paths.filter(|(p, _)| {
                if !is_indexable(roots, p) || self.is_denied(p) {
                    return false;
                }
                let Some(folder) = self.skipped_folder_of(p) else {
                    return true;
                };
                // A build marks the same folder thousands of times in a row.
                if skipped.last() != Some(&folder) {
                    skipped.push(folder);
                }
                false
            }));
            // Too many at once (e.g. replaying a long absence): a rebuild is faster.
            let too_many = (pending.len() > OVERLAY_MAX).then_some(pending.len());
            if too_many.is_some() {
                pending.clear();
            }
            too_many
        };
        if !skipped.is_empty() {
            let mut changes = self.skipped.lock();
            for folder in &skipped {
                changes.mark(folder);
            }
        }
        if let Some(count) = too_many {
            self.request_build(Rebuild::TooManyChanges(count));
            return;
        }
        if !self.draining.swap(true, Ordering::AcqRel) {
            let weak = Arc::downgrade(self);
            spawn("index-update", &self.opts.thread_init, move || {
                if let Some(shared) = weak.upgrade() {
                    shared.drain();
                }
            });
        }
    }

    /// Decides how an opted-in directory event should be reconciled in `drain`.
    fn opt_in_subtree_action(
        self: &Arc<Self>,
        path: &Path,
        base_index: &Index,
        allow_coarse_walk: bool,
        coalesced_budget_exhausted: bool,
    ) -> SubtreeAction {
        if !self.is_known_visible_dir(path, Some(base_index)) {
            return SubtreeAction::Walk {
                respect_skips: true,
                shared_budget: false,
                record_wait: false,
            };
        }
        if !allow_coarse_walk || self.is_root(path) {
            return SubtreeAction::Relist;
        }
        if coalesced_budget_exhausted {
            return SubtreeAction::SkipRebuildPending;
        }
        // A coalesced event reporting only a known non-root directory (or a deferred coarse retry)
        // can represent a same-name nested replacement with no inner event; bound and throttle the
        // walk so hot folders and root events stay bounded.
        if self.relist_due(path, Instant::now(), RelistMode::Coarse) {
            SubtreeAction::Walk {
                respect_skips: true,
                shared_budget: true,
                record_wait: true,
            }
        } else {
            SubtreeAction::Defer
        }
    }

    /// Stats accumulated paths one by one into the overlay.
    #[expect(
        clippy::too_many_lines,
        reason = "batched change draining, subtree walk budgeting, and overlay reconciliation"
    )]
    fn drain(self: &Arc<Self>) {
        loop {
            std::thread::sleep(SETTLE);
            let positions = self.positions_before_taking();
            let mut paths = std::mem::take(&mut *self.pending.lock());
            if paths.is_empty() {
                self.applied_up_to(positions);
                self.draining.store(false, Ordering::Release);
                // New paths arrived just before letting go: run another round.
                if self.pending.lock().is_empty() || self.draining.swap(true, Ordering::AcqRel) {
                    return;
                }
                continue;
            }
            paths.sort_unstable();
            // One record per path, keeping the highest-precedence intent.
            paths.dedup_by(|later, earlier| {
                let same = later.0 == earlier.0;
                if same {
                    earlier.1 = earlier.1.max(later.1);
                }
                same
            });
            // Folders that changed: the old contents of a folder replaced at the same path aren't
            // reported (their records name a parent that's gone), so these are compared with the
            // index once the batch is in.
            let mut dirs: Vec<PathBuf> = Vec::new();
            // For the index status: changes per folder, once per batch under one lock. Only
            // what got here counts, so folders the index skips (exclusions) never do.
            self.count_changes(&paths);
            // Names in folders already walked in this batch.
            let mut listed: HashMap<PathBuf, HashSet<String>> = HashMap::new();
            let base_index = self
                .fs
                .watch_discovers_subtrees()
                .then(|| self.index.read().clone())
                .flatten();
            let discover_subtrees = base_index.is_some();
            // Precomputed opt-in ancestor bits so `paths` is consumed without cloning on the
            // default/Windows route.
            let has_descendant = if discover_subtrees {
                batch_has_descendant(&paths)
            } else {
                Vec::new()
            };
            let mut coalesced_walk_budget = MOVED_IN_MAX;
            let mut coalesced_budget_exhausted = false;
            for (idx, (path, kind)) in paths.into_iter().enumerate() {
                if self.stopped.load(Ordering::Relaxed) {
                    return;
                }
                if self.is_denied(&path) {
                    continue;
                }
                let entry = match self.fs.stat(&path) {
                    Ok(entry) => entry,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        self.record_change(path, None);
                        continue;
                    }
                    // Access denied etc.: unknown, don't record.
                    Err(_) => continue,
                };
                // Found under another spelling (the case changed, or a short 8.3 name): nothing is
                // left under this one, and the item is recorded under the name it has (#310).
                let path = match self.fs.listed_name(&path) {
                    Some(listed_name) => {
                        self.record_change(path.clone(), None);
                        path.with_file_name(listed_name)
                    }
                    None => path,
                };
                let descends = descends_into(&entry);
                let skip_contents = discover_subtrees && self.skips_contents_of(&path);
                let action = if kind == PendingKind::MovedIn && descends {
                    SubtreeAction::Walk {
                        respect_skips: false,
                        shared_budget: false,
                        record_wait: false,
                    }
                } else if let Some(base) = base_index.as_deref()
                    && descends
                    && !skip_contents
                    && !listed.contains_key(&path)
                {
                    let allow_coarse_walk = match kind {
                        PendingKind::ShallowRetry => false,
                        PendingKind::CoarseRetry => true,
                        PendingKind::Normal | PendingKind::MovedIn => {
                            !has_descendant.get(idx).copied().unwrap_or(false)
                        }
                    };
                    self.opt_in_subtree_action(
                        &path,
                        base,
                        allow_coarse_walk,
                        coalesced_budget_exhausted,
                    )
                } else {
                    SubtreeAction::Relist
                };
                let push_dir = descends
                    && !skip_contents
                    && !matches!(
                        action,
                        SubtreeAction::Defer | SubtreeAction::SkipRebuildPending
                    );
                if let SubtreeAction::Walk {
                    respect_skips,
                    shared_budget,
                    record_wait,
                } = action
                {
                    if !self.record_change(path.clone(), Some(Seen::of(&entry))) {
                        continue;
                    }
                    if push_dir {
                        dirs.push(path.clone());
                    }
                    let started = record_wait.then(Instant::now);
                    let mut per_dir_budget = MOVED_IN_MAX;
                    let budget = if shared_budget {
                        &mut coalesced_walk_budget
                    } else {
                        &mut per_dir_budget
                    };
                    let complete =
                        self.record_tree(&path, respect_skips, budget, &mut dirs, &mut listed);
                    if let Some(started) = started {
                        self.record_relist_wait(&path, started.elapsed());
                    }
                    if !complete {
                        let already_requested = shared_budget && coalesced_budget_exhausted;
                        if shared_budget {
                            coalesced_budget_exhausted = true;
                        }
                        if !already_requested {
                            self.request_build(Rebuild::LargeMoveIn(MOVED_IN_MAX));
                        }
                    }
                } else if push_dir {
                    if !self.record_change(path.clone(), Some(Seen::of(&entry))) {
                        continue;
                    }
                    dirs.push(path);
                } else {
                    self.record_change(path, Some(Seen::of(&entry)));
                }
            }
            if self.stopped.load(Ordering::Relaxed) {
                return;
            }
            self.forget_what_is_gone(&dirs, &listed, discover_subtrees, base_index.as_ref());
            self.applied_up_to(positions);
            self.drop_needless_removals();
            let recorded = self.overlay.lock().len();
            if recorded > OVERLAY_MAX {
                self.request_build(Rebuild::OverlayFull(recorded));
            }
        }
    }

    /// The journal positions just before the drain takes the queue, with the
    /// [`Shared::follow_all`] call they belong to. `on_journal` queues a batch before it records
    /// the batch's position, so every change these cover is in the queue taken next, or in an
    /// earlier one.
    fn positions_before_taking(&self) -> (u64, Vec<Option<Cursor>>) {
        let follow = self.applied.lock().0;
        (follow, self.latest.lock().clone())
    }

    /// The changes up to `positions` (from [`Self::positions_before_taking`]) are all in the
    /// overlay now, so checkpoints may save them; not if following started over since.
    fn applied_up_to(&self, (follow, positions): (u64, Vec<Option<Cursor>>)) {
        let mut applied = self.applied.lock();
        if applied.0 == follow {
            applied.1 = positions;
        }
    }

    /// Each temporary file made and deleted since the index was built leaves a removal record that
    /// changes nothing, and they pile up until the next merge (tens of thousands, over 10 MB). Once
    /// [`NEEDLESS_REMOVALS_EVERY`] more are in, drops those whose path the index doesn't have, in
    /// one pass over the index. Not while a walk or a merge is making a new index: that one may
    /// still have them.
    fn drop_needless_removals(&self) {
        let count = self.overlay.lock().removed_count();
        let looked_at = self.removals_looked_at.load(Ordering::Relaxed);
        if count < looked_at {
            // A merge or build took records away since.
            self.removals_looked_at.store(count, Ordering::Relaxed);
            return;
        }
        if count < looked_at + NEEDLESS_REMOVALS_EVERY {
            return;
        }
        let state = || {
            (
                self.building.load(Ordering::Acquire) || self.merging.load(Ordering::Acquire),
                self.rebuilds.load(Ordering::Acquire),
                self.merges.load(Ordering::Acquire),
            )
        };
        let before = state();
        if before.0 {
            return;
        }
        let Some(index) = self.index.read().clone() else {
            return;
        };
        let candidates = self.overlay.lock().removed_hiding_nothing_added();
        let mut parents: Vec<PathBuf> = candidates
            .iter()
            .filter_map(|p| p.parent().map(Path::to_path_buf))
            .collect();
        parents.sort_unstable();
        parents.dedup();
        let indexed: HashMap<PathBuf, HashSet<String>> = index
            .children_of(&parents, &self.stopped)
            .into_iter()
            .map(|(dir, names)| {
                (
                    dir,
                    names
                        .into_iter()
                        .map(|(n, _)| index_name_key(&n).into_owned())
                        .collect(),
                )
            })
            .collect();
        if self.stopped.load(Ordering::Relaxed) {
            return;
        }
        let needless: Vec<PathBuf> = candidates
            .into_iter()
            .filter(|path| {
                let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
                    return false;
                };
                !indexed.get(dir).is_some_and(|names| {
                    names.contains(index_name_key(&name.to_string_lossy()).as_ref())
                })
            })
            .collect();
        let mut overlay = self.overlay.lock();
        // A new index came, or is being made, meanwhile: it was looked at for the old one.
        if state() == before {
            overlay.forget_removed(&needless);
        }
        self.removals_looked_at
            .store(overlay.removed_count(), Ordering::Relaxed);
    }

    /// Moved-in (or newly visible) folder: record its contents in the overlay too (the index has
    /// the old paths), add the folders inside to `dirs` and complete listings to `listed`.
    /// Returns `false` if the remaining `budget` is exhausted (left to a rebuild).
    fn record_tree(
        &self,
        dir: &Path,
        respect_skips: bool,
        budget: &mut usize,
        dirs: &mut Vec<PathBuf>,
        listed: &mut HashMap<PathBuf, HashSet<String>>,
    ) -> bool {
        let mut stack = vec![dir.to_path_buf()];
        while let Some(dir) = stack.pop() {
            if respect_skips && self.skips_contents_of(&dir) {
                continue;
            }
            listed.remove(&dir);
            let Ok(iter) = self.fs.read_dir(&dir) else {
                if respect_skips {
                    dirs.retain(|candidate| candidate != &dir);
                }
                continue;
            };
            let mut names = HashSet::new();
            let mut complete = true;
            for item in iter {
                let Ok(entry) = item else {
                    complete = false;
                    continue;
                };
                names.insert(index_name_key(&entry.name).into_owned());
                if self.stopped.load(Ordering::Relaxed) {
                    if respect_skips {
                        drop_unfinished_dirs(dirs, &dir, &stack);
                    }
                    return true;
                }
                if *budget == 0 {
                    if respect_skips {
                        drop_unfinished_dirs(dirs, &dir, &stack);
                    }
                    return false;
                }
                *budget -= 1;
                let path = dir.join(&*entry.name);
                if !self.record_change(path.clone(), Some(Seen::of(&entry))) {
                    continue;
                }
                if descends_into(&entry) && (!respect_skips || !self.skips_contents_of(&path)) {
                    stack.push(path.clone());
                    dirs.push(path);
                }
            }
            if complete {
                listed.insert(dir, names);
            } else if respect_skips {
                dirs.retain(|candidate| candidate != &dir);
            }
        }
        true
    }

    /// Whether `dir` may be listed again now. If not, it is handed back in as a change when it is
    /// due (however many changes come meanwhile), preserving whether the deferred retry is shallow
    /// or coarse. One timer thread hands back all the folders waiting.
    fn relist_due(self: &Arc<Self>, dir: &Path, now: Instant, mode: RelistMode) -> bool {
        let Some(at) = self
            .relist_after
            .lock()
            .get(dir)
            .copied()
            .filter(|&at| at > now)
        else {
            return true;
        };
        self.relist_waiting
            .lock()
            .entry(dir.to_path_buf())
            .and_modify(|(due, existing)| {
                if at < *due {
                    *due = at;
                }
                *existing = (*existing).max(mode);
            })
            .or_insert((at, mode));
        if !self.relist_timer.swap(true, Ordering::AcqRel) {
            let weak = Arc::downgrade(self);
            spawn("index-relist", &self.opts.thread_init, move || {
                Self::hand_back_relists(&weak);
            });
        }
        false
    }

    /// The timer of [`Shared::relist_due`]: sleeps until the next folder is due, hands back those
    /// that are, and ends when none is left.
    fn hand_back_relists(weak: &Weak<Self>) {
        loop {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            let now = Instant::now();
            let (due, next) = {
                let mut waiting = shared.relist_waiting.lock();
                let due: Vec<(PathBuf, RelistMode)> = waiting
                    .iter()
                    .filter(|&(_, &(at, _))| at <= now)
                    .map(|(dir, &(_, mode))| (dir.clone(), mode))
                    .collect();
                for (dir, _) in &due {
                    waiting.remove(dir);
                }
                let next = waiting.values().map(|&(at, _)| at).min();
                if next.is_none() {
                    // Let go under the lock: a folder added after this starts a new timer.
                    shared.relist_timer.store(false, Ordering::Release);
                }
                drop(waiting);
                (due, next)
            };
            if !due.is_empty() {
                shared.enqueue_with_kind(due.into_iter().map(|(dir, mode)| {
                    (
                        dir,
                        match mode {
                            RelistMode::Shallow => PendingKind::ShallowRetry,
                            RelistMode::Coarse => PendingKind::CoarseRetry,
                        },
                    )
                }));
            }
            let Some(next) = next else {
                return;
            };
            if shared.stopped.load(Ordering::Relaxed) {
                shared.relist_timer.store(false, Ordering::Release);
                return;
            }
            drop(shared);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    }

    /// For folders that changed: whatever the index or the overlay still has inside one of them
    /// that's no longer there is recorded as removed. A folder deleted and made again (or replaced
    /// by one moved in) is reported only as the folder itself, so this is where its old contents
    /// go. Folders that can't be listed completely are not pruned.
    ///
    /// When `discover_subtrees` is enabled, newly visible direct children observed in the same
    /// listing (e.g. a same-name replacement within one settle batch) are also recorded, and
    /// newly visible subdirectories are walked with [`Self::record_tree`].
    #[expect(
        clippy::too_many_lines,
        reason = "batched folder reconciliation and stale-child pruning"
    )]
    fn forget_what_is_gone(
        self: &Arc<Self>,
        dirs: &[PathBuf],
        listed: &HashMap<PathBuf, HashSet<String>>,
        discover_subtrees: bool,
        listed_for: Option<&Arc<Index>>,
    ) {
        if dirs.is_empty() {
            return;
        }
        let Some(index) = self.index.read().clone() else {
            return;
        };
        // If a rebuild or merge replaced the index while `listed` was collected, ignore the
        // pre-swap listings so they cannot prune entries from the newer index.
        let empty_listed = HashMap::new();
        let listed = if listed_for.is_some_and(|base| !Arc::ptr_eq(base, &index)) {
            &empty_listed
        } else {
            listed
        };
        // The same folder can come in many times (once per change inside it).
        let mut seen: HashSet<&Path> = HashSet::with_capacity(dirs.len());
        let dirs: Vec<PathBuf> = dirs
            .iter()
            .map(PathBuf::as_path)
            .filter(|d| seen.insert(*d))
            .map(Path::to_path_buf)
            .collect();
        // A folder listed a moment ago waits its turn (#884), unless its contents were just
        // walked anyway: listing it on every change inside costs far more than the change.
        let now = Instant::now();
        let dirs: Vec<PathBuf> = dirs
            .into_iter()
            .filter(|dir| {
                listed.contains_key(dir) || self.relist_due(dir, now, RelistMode::Shallow)
            })
            .collect();
        if dirs.is_empty() {
            return;
        }
        let indexed = index.children_of(&dirs, &self.stopped);
        let mut known: HashMap<&Path, Vec<String>> = HashMap::new();
        for (dir, children) in &indexed {
            known
                .entry(dir.as_path())
                .or_default()
                .extend(children.iter().map(|(name, _)| name.clone()));
        }
        // One lock and one pass over the overlay for all folders, not one per folder.
        let added = self.overlay.lock().added_names_in(&dirs);
        for (dir, names) in added {
            known.entry(dir).or_default().extend(names);
        }
        if discover_subtrees {
            for dir in &dirs {
                known.entry(dir.as_path()).or_default();
            }
        }
        let mut discovered_dirs: Vec<PathBuf> = Vec::new();
        let mut discovered_listed: HashMap<PathBuf, HashSet<String>> = HashMap::new();
        for (dir, names) in known {
            if (!discover_subtrees && names.is_empty()) || self.stopped.load(Ordering::Relaxed) {
                continue;
            }
            let (here, fresh_entries, can_prune): (HashSet<String>, Option<Vec<Entry>>, bool) =
                if let Some(here) = listed.get(dir) {
                    (here.clone(), None, true)
                } else {
                    let start = Instant::now();
                    let Ok(iter) = self.fs.read_dir(dir) else {
                        continue;
                    };
                    let mut here = HashSet::new();
                    let mut entries = discover_subtrees.then(Vec::new);
                    let mut complete = true;
                    for item in iter {
                        match item {
                            Ok(entry) => {
                                here.insert(index_name_key(&entry.name).into_owned());
                                if let Some(entries) = &mut entries {
                                    entries.push(entry);
                                }
                            }
                            Err(_) => complete = false,
                        }
                    }
                    self.record_relist_wait(dir, start.elapsed());
                    (here, entries, complete)
                };
            if can_prune {
                let mut overlay = self.overlay.lock();
                for name in &names {
                    if !here.contains(index_name_key(name).as_ref()) {
                        let child = dir.join(name);
                        if !self.is_denied(&child) {
                            overlay.record(child, None);
                        }
                    }
                }
            }
            let Some(entries) = fresh_entries else {
                continue;
            };
            let known_keys: HashSet<String> = names
                .iter()
                .map(|name| index_name_key(name).into_owned())
                .collect();
            for entry in entries {
                if self.stopped.load(Ordering::Relaxed) {
                    return;
                }
                let child = dir.join(&*entry.name);
                let is_unseen = !known_keys.contains(index_name_key(&entry.name).as_ref())
                    || self.overlay.lock().is_removed(&child);
                if !is_unseen {
                    continue;
                }
                if !self.record_change(child.clone(), Some(Seen::of(&entry))) {
                    continue;
                }
                if descends_into(&entry) && !self.skips_contents_of(&child) {
                    discovered_dirs.push(child.clone());
                    let mut budget = MOVED_IN_MAX;
                    if !self.record_tree(
                        &child,
                        true,
                        &mut budget,
                        &mut discovered_dirs,
                        &mut discovered_listed,
                    ) {
                        self.request_build(Rebuild::LargeMoveIn(MOVED_IN_MAX));
                    }
                }
            }
        }
        if !discovered_dirs.is_empty() {
            self.forget_what_is_gone(&discovered_dirs, &discovered_listed, false, Some(&index));
        }
    }
}

enum SubtreeAction {
    Relist,
    Defer,
    SkipRebuildPending,
    Walk {
        respect_skips: bool,
        shared_budget: bool,
        record_wait: bool,
    },
}

/// For each entry in `paths`, whether any actual reported path (`Normal` or `MovedIn`, excluding
/// synthetic timer retries) in `paths` is a proper descendant of it.
fn batch_has_descendant(paths: &[(PathBuf, PendingKind)]) -> Vec<bool> {
    let mut ancestors: HashSet<&Path> = HashSet::new();
    for (path, kind) in paths {
        if !matches!(kind, PendingKind::Normal | PendingKind::MovedIn) {
            continue;
        }
        for ancestor in path.ancestors().skip(1) {
            if !ancestors.insert(ancestor) {
                break;
            }
        }
    }
    paths
        .iter()
        .map(|(path, _)| ancestors.contains(path.as_path()))
        .collect()
}

/// Removes the directory currently being listed and any unvisited subdirectories from `dirs`
/// when an opt-in subtree walk stops early, so `forget_what_is_gone` does not re-read them.
fn drop_unfinished_dirs(dirs: &mut Vec<PathBuf>, current: &Path, stack: &[PathBuf]) {
    let mut unfinished: HashSet<&Path> = stack.iter().map(PathBuf::as_path).collect();
    unfinished.insert(current);
    dirs.retain(|candidate| !unfinished.contains(candidate.as_path()));
}
