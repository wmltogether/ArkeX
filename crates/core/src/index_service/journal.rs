// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Following the change journal: choosing which roots use it, following each root, taking
//! its events, and the gaps that force a rebuild.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::{
    GAP_BACKOFF, GAP_BACKOFF_MAX, GAP_FIRST_DELAY, GAP_REPEAT_WINDOW, REFOLLOW_WAITS, Rebuild,
    Shared, Start,
};
use crate::index::RootFailure;
use crate::journal::{Cursor, Journal, JournalEvent};

/// Wait before rebuilding after a journal gap that came back `repeats` times lately.
pub(super) fn gap_wait(repeats: usize) -> Duration {
    if repeats == 0 {
        return GAP_FIRST_DELAY;
    }
    let doublings = u32::try_from(repeats - 1).unwrap_or(u32::MAX).min(16);
    GAP_BACKOFF
        .saturating_mul(1 << doublings)
        .min(GAP_BACKOFF_MAX)
}

impl Shared {
    /// Asks the background service which roots can use the journal and decides how to start.
    pub(super) fn choose_sources(&self) -> Start {
        let now: Vec<Option<Cursor>> = self
            .opts
            .roots
            .iter()
            .map(|root| {
                let journal = self.opts.journal.as_ref()?;
                log::debug!(
                    "global search: asking the journal position of {}",
                    root.display()
                );
                let cursor = journal.cursor(root);
                log::debug!(
                    "global search: journal position of {}: {cursor:?}",
                    root.display()
                );
                cursor
            })
            .collect();
        *self.journaled.lock() = now.iter().map(Option::is_some).collect();
        // Silent otherwise: such a root is watched, and changes made while Arke was closed are
        // only found by the next rebuild (#1389).
        if self.opts.journal.is_some() {
            for (root, _) in self
                .opts
                .roots
                .iter()
                .zip(&now)
                .filter(|(_, c)| c.is_none())
            {
                log::info!(
                    "global search: the index service gave no journal position for {}, \
                     watching it",
                    root.display()
                );
            }
        }
        if now.iter().all(Option::is_none) {
            return Start::NoJournal;
        }
        let index = self.index.read().clone();
        let Some(index) = index else {
            return Start::Build(*self.no_index.lock());
        };
        let mut saved = Vec::with_capacity(now.len());
        let resumed = self.resumed_from.lock().clone();
        for (i, current) in now.iter().enumerate() {
            // The checkpoint position is newer than the build-time one (still connects after a
            // reboot when the journal has overwritten the build-time position).
            let from = resumed
                .get(i)
                .copied()
                .flatten()
                .or_else(|| index.cursor(i));
            match (current, from) {
                (None, _) => saved.push(None),
                // Same journal and the saved position isn't ahead of now (otherwise, e.g. clock
                // went back, rebuild).
                (Some(cur), Some(old)) if cur.journal == old.journal && old.usn <= cur.usn => {
                    saved.push(Some(old));
                }
                (Some(_), _) => {
                    log::info!(
                        "global search: journal for {} doesn't match the index",
                        self.opts.roots[i].display()
                    );
                    return Start::Build(Rebuild::JournalMismatch);
                }
            }
        }
        Start::Resume(saved)
    }

    /// Whether a root is watched instead of followed through the journal. One there is no
    /// permission for is neither: nothing of it is in the index to go stale.
    pub(super) fn has_unjournaled(&self) -> bool {
        let journaled = self.journaled.lock().clone();
        (0..self.opts.roots.len()).any(|i| {
            !journaled.get(i).copied().unwrap_or(false)
                && self.root_failure(i) != Some(RootFailure::Denied)
        })
    }

    /// Follows the journal from `cursors` (replacing current followers). Journaled roots with no
    /// position (service stopped) or that fail to follow fall back to watching.
    pub(super) fn follow_all(self: &Arc<Self>, cursors: &[Option<Cursor>]) {
        let Some(journal) = self.opts.journal.clone() else {
            return;
        };
        let (journaled, generation, retired) = {
            let journaled = self.journaled.lock();
            let mut followers = self.followers.lock();
            let generation = self.follow_generation.fetch_add(1, Ordering::AcqRel) + 1;
            (
                journaled.clone(),
                generation,
                std::mem::take(&mut *followers),
            )
        };
        drop(retired);
        {
            let mut latest = self.latest.lock();
            if !self.following(generation) {
                return;
            }
            *latest = cursors.to_vec();
        }
        {
            let mut caught_up = self.caught_up.lock();
            if !self.following(generation) {
                return;
            }
            self.live.store(0, Ordering::Relaxed);
            *caught_up = vec![false; self.opts.roots.len()];
        }
        {
            let mut applied = self.applied.lock();
            if !self.following(generation) {
                return;
            }
            applied.0 += 1;
            applied.1 = cursors.to_vec();
        }
        let mut fallback = Vec::new();
        for (i, root) in self.opts.roots.iter().enumerate() {
            if !self.following(generation) {
                return;
            }
            if !journaled.get(i).copied().unwrap_or(false) {
                continue;
            }
            let Some(cursor) = cursors.get(i).copied().flatten() else {
                fallback.push(i);
                continue;
            };
            match self.follow_root(journal.as_ref(), i, cursor, generation) {
                Ok(f) => self.keep_follower(generation, f),
                Err(err) => {
                    log::warn!("can't follow journal {}: {err}", root.display());
                    fallback.push(i);
                }
            }
        }
        if self.following(generation) && !fallback.is_empty() {
            {
                let mut journaled = self.journaled.lock();
                if !self.following(generation) {
                    return;
                }
                for &i in &fallback {
                    journaled[i] = false;
                }
            }
            if self.following(generation) {
                self.watch_roots_at(&Arc::downgrade(self), &fallback);
            }
        }
    }

    fn following(&self, generation: u64) -> bool {
        !self.stopped.load(Ordering::Acquire)
            && self.follow_generation.load(Ordering::Acquire) == generation
    }

    fn keep_follower(&self, generation: u64, follower: Box<dyn Send>) {
        let mut followers = self.followers.lock();
        if self.following(generation) {
            followers.push(follower);
        } else {
            drop(followers);
            drop(follower);
        }
    }

    /// Follows the journal of root `i` from `cursor`; its events go to [`Self::on_journal`].
    fn follow_root(
        self: &Arc<Self>,
        journal: &dyn Journal,
        i: usize,
        cursor: Cursor,
        generation: u64,
    ) -> std::io::Result<Box<dyn Send>> {
        let root = self.opts.roots.get(i).cloned().unwrap_or_default();
        let weak = Arc::downgrade(self);
        let caught_up = AtomicBool::new(false);
        log::debug!(
            "global search: following the journal of {} from {cursor:?}",
            root.display()
        );
        let followed = journal.follow(
            &root,
            cursor,
            Box::new(move |event| {
                if let Some(shared) = weak.upgrade() {
                    shared.on_journal(i, event, &caught_up, generation);
                }
            }),
        );
        log::debug!(
            "global search: following {}: {}",
            root.display(),
            followed
                .as_ref()
                .map_or_else(ToString::to_string, |_| "started".into())
        );
        followed
    }

    /// The index service went away (stopped, or being updated): once it's back, root `i` is
    /// followed again from its last position, which misses nothing, instead of rebuilding the
    /// whole index (#343). Only if it doesn't come back is it a journal gap. A rebuild that
    /// starts meanwhile follows every root itself.
    fn follow_again(self: &Arc<Self>, i: usize, generation: u64) {
        let weak = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("arke-index-refollow".into())
            .spawn(move || {
                for wait in REFOLLOW_WAITS {
                    std::thread::sleep(*wait);
                    let Some(shared) = weak.upgrade() else { return };
                    if !shared.following(generation) || shared.building.load(Ordering::Acquire) {
                        return;
                    }
                    let (Some(journal), Some(cursor)) = (
                        shared.opts.journal.clone(),
                        shared.latest.lock().get(i).copied().flatten(),
                    ) else {
                        break;
                    };
                    match shared.follow_root(journal.as_ref(), i, cursor, generation) {
                        Ok(follower) => {
                            shared.keep_follower(generation, follower);
                            return;
                        }
                        Err(err) => log::info!("global search: index service not back yet: {err}"),
                    }
                }
                if let Some(shared) = weak.upgrade().filter(|s| s.following(generation)) {
                    shared.journal_gap(i);
                }
            });
        if spawned.is_err() && self.following(generation) {
            self.journal_gap(i);
        }
    }

    fn on_journal(
        self: &Arc<Self>,
        root: usize,
        event: JournalEvent,
        caught_up: &AtomicBool,
        generation: u64,
    ) {
        if !self.following(generation) {
            return;
        }
        match event {
            JournalEvent::Changed { changes, cursor } => {
                self.enqueue_journal(changes);
                // Queue first, then record the position, so a checkpoint sees pending work and
                // never skips it.
                let mut latest = self.latest.lock();
                if !self.following(generation) {
                    return;
                }
                if let Some(slot) = latest.get_mut(root) {
                    *slot = Some(cursor);
                }
            }
            JournalEvent::CaughtUp => {
                if self.set_caught_up(root, caught_up, generation, true) == Some(true) {
                    log::debug!(
                        "global search: caught up with the journal of {}",
                        self.opts
                            .roots
                            .get(root)
                            .map_or_default(|r| r.display().to_string())
                    );
                    (self.on_change)();
                }
            }
            JournalEvent::Lost => {
                if self
                    .set_caught_up(root, caught_up, generation, false)
                    .is_none()
                {
                    return;
                }
                log::info!(
                    "global search: journal gap on {}",
                    self.opts
                        .roots
                        .get(root)
                        .map_or_default(|r| r.display().to_string())
                );
                self.journal_gap(root);
            }
            JournalEvent::Disconnected => {
                if self
                    .set_caught_up(root, caught_up, generation, false)
                    .is_none()
                {
                    return;
                }
                log::info!(
                    "global search: index service gone while following {}, following again once it's back",
                    self.opts
                        .roots
                        .get(root)
                        .map_or_default(|r| r.display().to_string())
                );
                self.follow_again(root, generation);
            }
        }
    }

    fn set_caught_up(
        &self,
        root: usize,
        follower: &AtomicBool,
        generation: u64,
        value: bool,
    ) -> Option<bool> {
        let mut caught_up = self.caught_up.lock();
        if !self.following(generation) {
            return None;
        }
        *caught_up.get_mut(root)? = value;
        let changed = follower.swap(value, Ordering::Relaxed) != value;
        if changed {
            if value {
                self.live.fetch_add(1, Ordering::Relaxed);
            } else {
                self.live.fetch_sub(1, Ordering::Relaxed);
            }
        }
        drop(caught_up);
        Some(changed)
    }

    /// The journal of root `i` can't be followed any more: rebuild, after a short wait, and spaced
    /// further apart while gaps keep coming back. Until then the current index keeps serving
    /// searches. Not for a root that couldn't be listed: a rebuild wouldn't get to it either, and
    /// it has one coming once it can be (#1499).
    fn journal_gap(self: &Arc<Self>, i: usize) {
        if self.root_failure(i).is_some() {
            return;
        }
        let now = Instant::now();
        let repeats = {
            let mut recent = self.gap_rebuilds.lock();
            recent.retain(|t| now.duration_since(*t) < GAP_REPEAT_WINDOW);
            recent.push(now);
            recent.len() - 1
        };
        let wait = gap_wait(repeats);
        if repeats > 0 {
            log::info!(
                "global search: journal gap again ({repeats} in the last hour), rebuilding in {} s",
                wait.as_secs()
            );
        }
        self.schedule(Rebuild::JournalGap, now + wait);
    }
}
