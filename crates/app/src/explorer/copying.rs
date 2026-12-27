// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Files on their way to the clipboard.
//!
//! A copy is put on the clipboard off the UI thread, and that can take a while (another program
//! holds the clipboard, a server's items). Until it is there the clipboard still has what was
//! copied before it, so a paste in Arke meanwhile waits for the copy instead of taking that. Of
//! two copies the later one always ends up on the clipboard.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use gpui::{App, Context, Global, WeakEntity};
use parking_lot::Mutex;

use super::{AppEvent, Explorer, spawn_thread};
use crate::shell::ClipboardFiles;

type QueuedPastes = Vec<(WeakEntity<Explorer>, PathBuf)>;

/// The copies not on the clipboard yet, in every window, and the pastes waiting for them.
#[derive(Default)]
struct Copying {
    running: usize,
    /// Highest copy sequence completed in the current batch, and whether it succeeded.
    latest: u64,
    latest_ok: bool,
    /// The view each paste was asked in, and the folder it goes to.
    pastes: QueuedPastes,
}

impl Global for Copying {}

impl Copying {
    /// Records one copy's completion (`Some(true)` written, `Some(false)` failed, `None` skipped as
    /// older than an already-completed copy). Returns `(succeeded, queued_pastes)` once the last
    /// in-flight copy settles.
    fn finish(&mut self, copy: u64, outcome: Option<bool>) -> Option<(bool, QueuedPastes)> {
        if let Some(ok) = outcome
            && copy >= self.latest
        {
            self.latest = copy;
            self.latest_ok = ok;
        }
        self.running = self.running.saturating_sub(1);
        if self.running > 0 {
            return None;
        }
        let pastes = std::mem::take(&mut self.pastes);
        let ok = self.latest_ok;
        self.latest = 0;
        self.latest_ok = false;
        Some((ok, pastes))
    }
}

/// The number of the newest copy put on the clipboard; held while one is, so they go one by one.
static NEWEST: Mutex<u64> = Mutex::new(0);

impl Explorer {
    /// Puts `files`, `names` of which are in the folder `parent`, on the clipboard.
    pub(super) fn set_clipboard(
        &self,
        files: ClipboardFiles,
        parent: PathBuf,
        names: HashSet<Arc<str>>,
        cx: &mut Context<Self>,
    ) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let copy = NEXT.fetch_add(1, Ordering::Relaxed);
        cx.default_global::<Copying>().running += 1;
        let (done, finished) = flume::bounded(1);
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("clipboard", move || {
            let mut newest = NEWEST.lock();
            if *newest > copy {
                // Copied again since, and that is on the clipboard already.
                let _ = done.send(None);
                return;
            }
            *newest = copy;
            let started = Instant::now();
            let result = shell.set_clipboard_files(&files);
            drop(newest);
            let (cut, count) = (files.cut, files.paths.len());
            log::info!(
                "clipboard: {count} items {}, {:.1} ms",
                if cut { "cut" } else { "copied" },
                started.elapsed().as_secs_f64() * 1000.
            );
            let set = result.is_ok();
            let _ = tx.send(AppEvent::ClipboardSet {
                result,
                cut,
                count,
                parent,
                names,
            });
            let _ = done.send(Some(set));
        });
        // Not through the view's events: it may be closed before the copy is done.
        cx.spawn(async move |_, cx| {
            let outcome = finished.recv_async().await.unwrap_or(Some(false));
            cx.update(|cx| copy_finished(copy, outcome, cx));
        })
        .detach();
        cx.notify();
    }

    /// Leaves a paste into `dest` for when the copies under way are on the clipboard. `false`
    /// when there are none: paste now.
    pub(super) fn paste_after_copying(dest: &std::path::Path, cx: &mut Context<Self>) -> bool {
        if cx.try_global::<Copying>().is_none_or(|c| c.running == 0) {
            return false;
        }
        log::info!("clipboard: the paste waits for the copy before it");
        let view = cx.weak_entity();
        cx.global_mut::<Copying>()
            .pastes
            .push((view, dest.to_path_buf()));
        true
    }
}

/// A copy finished: `outcome` is `Some(true)` if it wrote to the clipboard, `Some(false)` if it
/// failed, and `None` if an older copy was skipped because a newer one already ran. After the last
/// in-flight copy settles, queued pastes run only if the newest executed copy succeeded.
fn copy_finished(copy: u64, outcome: Option<bool>, cx: &mut App) {
    let Some((true, pastes)) = cx.default_global::<Copying>().finish(copy, outcome) else {
        return;
    };
    for (view, dest) in pastes {
        // A view closed meanwhile pastes nothing.
        let _ = view.update(cx, |view, cx| view.paste_into(dest, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_paste_uses_the_latest_copy_result_in_either_callback_order() {
        for newer_ok in [false, true] {
            for older_first in [false, true] {
                let mut copying = Copying {
                    running: 2,
                    ..Copying::default()
                };
                let older = (10, Some(!newer_ok));
                let newer = (11, Some(newer_ok));
                let (first, last) = if older_first {
                    (older, newer)
                } else {
                    (newer, older)
                };
                assert!(copying.finish(first.0, first.1).is_none());
                assert_eq!(
                    copying.finish(last.0, last.1).map(|(ok, _)| ok),
                    Some(newer_ok)
                );
            }
        }
    }

    #[test]
    fn skipped_older_copy_never_overrides_a_newer_failed_copy() {
        let mut copying = Copying {
            running: 2,
            ..Copying::default()
        };
        // Copy 2 ran and failed, then stale copy 1 was skipped (`None`) and arrived last.
        assert!(copying.finish(2, Some(false)).is_none());
        assert_eq!(copying.finish(1, None).map(|(ok, _)| ok), Some(false));

        // Copy 4 ran and succeeded, then stale copy 3 was skipped (`None`) and arrived last.
        copying.running = 2;
        assert!(copying.finish(4, Some(true)).is_none());
        assert_eq!(copying.finish(3, None).map(|(ok, _)| ok), Some(true));

        // Copy 6 ran and failed before copy 5's earlier success callback arrived.
        copying.running = 2;
        assert!(copying.finish(6, Some(false)).is_none());
        assert_eq!(copying.finish(5, Some(true)).map(|(ok, _)| ok), Some(false));
    }
}
