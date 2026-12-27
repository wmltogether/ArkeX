// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Independent, freshly walked search scopes outside the home index.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arke_core::Fs;
use arke_core::index_service::{IndexService, IndexStatus, OpenSearches};
pub(crate) use arke_platform::macos::volumes::search::Root;
use arke_platform::macos::volumes::{MountSnapshot, MountedVolume, cached_mounts};
use gpui::{App, Context, Task};

use crate::global_search::{GlobalSearch, local_index_options};
use crate::settings::{Settings, SettingsStore};

mod scope;

pub(crate) const OWNS_ADDITIONAL_SCOPES: bool = true;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Building(IndexStatus),
    Ready(IndexStatus),
    Offline,
    Changed,
    Failed,
}

#[derive(Default)]
pub(crate) struct External {
    slots: Vec<Slot>,
    pub(crate) pending: bool,
    pub(crate) failed: bool,
    pub(crate) revision: u64,
}

struct Slot {
    root: Root,
    fs: Arc<dyn Fs>,
    searches: Arc<OpenSearches>,
    home: Option<PathBuf>,
    mounts: Option<Vec<MountedVolume>>,
    skip_build_dirs: bool,
    state: State,
    generation: u64,
    service: Option<Arc<IndexService>>,
    cancel: Arc<AtomicBool>,
    worker: Option<Task<()>>,
    #[cfg(test)]
    sample: Arc<parking_lot::Mutex<()>>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(service) = &self.service {
            service.request_stop();
        }
    }
}

struct Update {
    state: State,
    generation: u64,
    service: Option<Arc<IndexService>>,
}

impl Update {
    fn revoked(state: State) -> Self {
        Self {
            state,
            generation: 0,
            service: None,
        }
    }
}

impl External {
    pub(crate) fn state(&self, path: &Path) -> Option<State> {
        self.slots
            .iter()
            .find(|s| s.root.path == path)
            .map(|s| s.state)
    }

    pub(crate) fn services(&self) -> impl Iterator<Item = &Arc<IndexService>> {
        self.slots
            .iter()
            .filter(|s| matches!(s.state, State::Ready(_)))
            .filter_map(|slot| slot.service.as_ref())
    }

    pub(crate) const fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn sync_from_settings(
        &mut self,
        want: bool,
        fs: &Arc<dyn Fs>,
        searches: &Arc<OpenSearches>,
        cx: &mut Context<GlobalSearch>,
    ) {
        let (roots, skip) = {
            let settings = &SettingsStore::global(cx).read(cx).settings;
            let roots = if want {
                settings.search_external_roots.clone()
            } else {
                Vec::new()
            };
            (roots, settings.search_skip_build_dirs)
        };
        self.sync(roots, skip, fs, searches, cx);
    }

    pub(crate) fn rebuild(&mut self, cx: &mut Context<GlobalSearch>) {
        for slot in &mut self.slots {
            match slot.state {
                State::Ready(_) => {
                    if let Some(service) = &slot.service {
                        service.rebuild();
                    }
                }
                State::Offline | State::Failed => slot.start(cx),
                State::Building(_) | State::Changed => (),
            }
        }
    }

    pub(crate) fn coverage(&self, status: &mut IndexStatus) -> bool {
        let mut incomplete = false;
        for slot in &self.slots {
            match slot.state {
                State::Building(progress) => {
                    let scanned = status.scanning.get_or_insert_default();
                    *scanned += progress.scanning.unwrap_or_default();
                    status.waiting |= progress.waiting;
                }
                State::Ready(snapshot) => {
                    if let Some(count) = &mut status.count {
                        *count += snapshot.count.unwrap_or_default();
                    }
                    status.live &= snapshot.live;
                    incomplete |= snapshot.partial;
                }
                State::Offline | State::Failed | State::Changed => incomplete = true,
            }
        }
        status.live &= !incomplete;
        incomplete
    }

    pub(crate) fn building(&self) -> bool {
        self.slots
            .iter()
            .any(|s| matches!(s.state, State::Building(_)))
    }

    pub(crate) fn sync(
        &mut self,
        roots: Vec<Root>,
        skip: bool,
        fs: &Arc<dyn Fs>,
        searches: &Arc<OpenSearches>,
        cx: &mut Context<GlobalSearch>,
    ) {
        self.reconcile(
            &roots,
            skip,
            fs,
            searches,
            &cached_mounts(),
            crate::paths::home_dir().as_deref(),
            cx,
        );
    }

    fn reconcile(
        &mut self,
        roots: &[Root],
        skip: bool,
        fs: &Arc<dyn Fs>,
        searches: &Arc<OpenSearches>,
        mounts: &MountSnapshot,
        home: Option<&Path>,
        cx: &mut Context<GlobalSearch>,
    ) {
        let before = self.slots.len();
        self.slots.retain(|s| {
            roots.contains(&s.root)
                && skip == s.skip_build_dirs
                && s.mounts == s.root.topology(mounts)
        });
        let removed = self.slots.len() != before;
        let mut changed = removed;
        if removed {
            searches.all_changed();
        }
        for root in roots {
            if self.state(&root.path).is_some() {
                continue;
            }
            let mut slot = Slot {
                root: root.clone(),
                fs: Arc::clone(fs),
                searches: Arc::clone(searches),
                home: home.map(Path::to_owned),
                mounts: root.topology(mounts),
                skip_build_dirs: skip,
                state: State::Offline,
                generation: 0,
                service: None,
                cancel: Arc::default(),
                worker: None,
                #[cfg(test)]
                sample: Arc::default(),
            };
            slot.start(cx);
            self.slots.push(slot);
            changed = true;
        }
        if changed {
            self.revision += 1;
            cx.notify();
        }
    }

    fn receive(&mut self, token: &Arc<AtomicBool>, update: Update) -> Option<bool> {
        let slot = self
            .slots
            .iter_mut()
            .find(|s| Arc::ptr_eq(&s.cancel, token))?;
        let Update {
            state,
            generation,
            service,
        } = update;
        let readiness_changed = (state != slot.state || generation != slot.generation)
            && (matches!(slot.state, State::Ready(_)) || matches!(state, State::Ready(_)));
        if readiness_changed {
            self.revision += 1;
        }
        if service.is_none()
            && let Some(retired) = &slot.service
        {
            retired.request_stop();
        }
        slot.generation = generation;
        slot.service = service;
        slot.state = state;
        Some(readiness_changed)
    }
}

impl Slot {
    fn start(&mut self, cx: &mut Context<GlobalSearch>) {
        let (Some(mounts), Some(home)) = (self.mounts.clone(), self.home.clone()) else {
            return;
        };
        self.cancel.store(true, Ordering::Release);
        self.cancel = Arc::default();
        self.generation = 0;
        let fs = Arc::clone(&self.fs);
        let searches = Arc::clone(&self.searches);
        let (tx, rx) = flume::unbounded();
        let root = self.root.clone();
        let skip = self.skip_build_dirs;
        let token = Arc::clone(&self.cancel);
        #[cfg(test)]
        let sample = Arc::clone(&self.sample);
        self.state = State::Building(IndexStatus::default());
        cx.notify();
        crate::platform::spawn_thread("external-index", move || {
            while !token.load(Ordering::Acquire) && !tx.is_disconnected() {
                let (volume, media) = match root.verify_scope(&home) {
                    Ok((volume, media)) if mounts.contains(&volume) => (volume, media),
                    Ok(_) => {
                        let _ = tx.send(Update::revoked(State::Changed));
                        return;
                    }
                    Err(error) => {
                        let _ = tx.send(Update::revoked(unavailable(&error)));
                        return;
                    }
                };
                if token.load(Ordering::Acquire) || tx.is_disconnected() {
                    return;
                }
                let (wake, notifications) = flume::bounded(1);
                let changes = Arc::new(Changes {
                    #[cfg(test)]
                    sample: Arc::clone(&sample),
                    updates: parking_lot::Mutex::new(Some(tx.downgrade())),
                    wake,
                });
                let scope = Arc::new(scope::Scope::new(
                    Arc::clone(&fs),
                    root.clone(),
                    volume,
                    media,
                    &mounts,
                    Arc::clone(&token),
                    Arc::clone(&changes),
                ));
                let service = start_service(&root, skip, &scope, &changes, &searches);
                let terminal = monitor(&scope, &home, &service, &changes, &notifications);
                service.request_stop();
                if let Some(state) = terminal {
                    let _ = tx.send(Update::revoked(state));
                }
                service.stop();
                if terminal.is_some() {
                    return;
                }
                // Coalesce a burst of changes into a single fresh, verified walk.
                std::thread::sleep(Duration::from_millis(200));
            }
        });
        let token = Arc::clone(&self.cancel);
        self.worker = Some(cx.spawn(async move |global, cx| {
            loop {
                let update = rx
                    .recv_async()
                    .await
                    .unwrap_or_else(|_| Update::revoked(State::Failed));
                let done = !matches!(update.state, State::Building(_) | State::Ready(_));
                let accepted = global.update(cx, |g, cx| {
                    let Some(readiness_changed) = g.external.receive(&token, update) else {
                        return false;
                    };
                    g.publish_services();
                    if readiness_changed {
                        g.searches().all_changed();
                    }
                    cx.notify();
                    true
                });
                if done || !matches!(accepted, Ok(true)) {
                    return;
                }
            }
        }));
    }
}

fn unavailable(error: &io::Error) -> State {
    match error.kind() {
        io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput => State::Changed,
        io::ErrorKind::PermissionDenied => State::Failed,
        _ => State::Offline,
    }
}

/// Order watcher revocation with publication, even if native verification is blocked.
/// Watchers must not keep the worker channel open when its owner unwinds.
struct Changes {
    #[cfg(test)]
    sample: Arc<parking_lot::Mutex<()>>,
    updates: parking_lot::Mutex<Option<flume::WeakSender<Update>>>,
    wake: flume::Sender<()>,
}

impl Changes {
    fn invalidate(&self) {
        let mut updates = self.updates.lock();
        if let Some(tx) = updates.take().and_then(|weak| weak.upgrade()) {
            let _ = tx.send(Update::revoked(State::Building(IndexStatus::default())));
            let _ = self.wake.try_send(());
        }
    }
}

fn start_service(
    root: &Root,
    skip: bool,
    scope: &Arc<scope::Scope>,
    changes: &Changes,
    searches: &Arc<OpenSearches>,
) -> Arc<IndexService> {
    let mut options = local_index_options(
        vec![root.path.clone()],
        Vec::new(),
        None,
        None,
        Arc::new(crate::platform::sys::background_work_ok),
        skip,
        root.excluded.clone(),
        crate::global_search::default_exclusions(true, &[]),
    );
    // Each selected scope walks independently. A single reader also guarantees the
    // collector disconnects if that reader exits before returning its listing.
    options.threads = 1;
    options.max_items = Some(crate::global_search::NET_MAX_ITEMS);
    options.searches = Arc::clone(searches);
    let wake = changes.wake.clone();
    Arc::new(IndexService::start(
        Arc::clone(scope) as Arc<dyn Fs>,
        options,
        move || {
            let _ = wake.try_send(());
        },
    ))
}

/// None requests a new watch and full walk after an invalidation.
fn monitor(
    scope: &scope::Scope,
    home: &Path,
    service: &Arc<IndexService>,
    changes: &Changes,
    notifications: &flume::Receiver<()>,
) -> Option<State> {
    let mut previous = None;
    loop {
        if scope.cancel.load(Ordering::Acquire) {
            return Some(State::Offline);
        }
        match scope.root.verify_scope(home) {
            Ok((current, media)) if scope.volume == current => {
                if scope.media != media {
                    changes.invalidate();
                    return None;
                }
            }
            Ok(_) => return Some(State::Changed),
            Err(error) => return Some(unavailable(&error)),
        }
        if scope.cancel.load(Ordering::Acquire) {
            return Some(State::Offline);
        }
        #[cfg(test)]
        let sampling = changes.sample.lock();
        let (mut status, generation) = service.snapshot_status();
        #[cfg(test)]
        drop(sampling);
        status.partial |= scope.partial()
            || status
                .count
                .is_some_and(|n| n >= crate::global_search::NET_MAX_ITEMS);
        let state = if status.scanning.is_some() || status.waiting {
            State::Building(status)
        } else if scope.failed() || service.build_failed() {
            return Some(State::Failed);
        } else if status.count.is_some() {
            State::Ready(status)
        } else {
            State::Building(status)
        };
        {
            let updates = changes.updates.lock();
            let tx = updates.as_ref()?.upgrade()?;
            if tx.is_disconnected() {
                return Some(State::Offline);
            }
            if previous != Some((state, generation)) {
                let update = Update {
                    state,
                    generation,
                    service: Some(Arc::clone(service)),
                };
                if tx.send(update).is_err() {
                    return Some(State::Offline);
                }
                previous = Some((state, generation));
            }
            drop(updates);
        }
        let _ = notifications.recv_timeout(Duration::from_secs(5));
    }
}

pub(crate) fn menu_state(settings: &Settings, path: &Path) -> Option<bool> {
    if !super::is_local_path(path) || path.parent().is_none() || path.to_str().is_none() {
        return None;
    }
    if settings
        .search_external_roots
        .iter()
        .any(|s| s.path == path)
    {
        return Some(true);
    }
    let home = crate::paths::home_dir()?;
    if path.starts_with(&home)
        || home.starts_with(path)
        || settings
            .search_external_roots
            .iter()
            .any(|s| path.starts_with(&s.path) || s.path.starts_with(path))
    {
        return None;
    }
    #[cfg(test)]
    if let Some(snapshot) = MENU_MOUNTS.with_borrow(Clone::clone) {
        return snapshot.containing(path).map(|_| false);
    }
    cached_mounts().containing(path).map(|_| false)
}

pub(crate) fn remove(path: &Path, cx: &mut App) {
    SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(|s| s.search_external_roots.retain(|r| r.path != path), cx);
    });
}

pub(crate) fn add(path: PathBuf, exclude_from: Option<PathBuf>, cx: &mut App) {
    let Some(global) = GlobalSearch::global(cx) else {
        return;
    };
    global.update(cx, |global, cx| {
        if global.external.pending {
            return;
        }
        global.external.pending = true;
        global.external.failed = false;
        cx.notify();
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let original = settings.search_external_roots.clone();
        let enabled = settings.global_search;
        let mut next = original.clone();
        let (tx, rx) = flume::bounded(1);
        crate::platform::spawn_thread("external-selection", move || {
            let Some(home) = crate::paths::home_dir() else {
                return;
            };
            if let Some(root) = exclude_from {
                let Some(selected) = next.iter_mut().find(|r| r.path == root) else {
                    return;
                };
                let Ok(excluded) = selected.exclusion(&path, &home) else {
                    return;
                };
                if !selected.excluded.contains(&excluded) {
                    selected.excluded.push(excluded);
                }
            } else {
                let Ok(root) = Root::select(&path, &home, &next) else {
                    return;
                };
                next.push(root);
            }
            let _ = tx.send(next);
        });
        cx.spawn(async move |global, cx| {
            let result = rx.recv_async().await;
            let _ = global.update(cx, |g, cx| {
                g.external.pending = false;
                g.external.failed = true;
                if let Ok(next) = result {
                    SettingsStore::global(cx).update(cx, |store, cx| {
                        if store.settings.global_search == enabled
                            && store.settings.search_external_roots == original
                        {
                            store.update(|s| s.search_external_roots = next, cx);
                            g.external.failed = false;
                        }
                    });
                }
                cx.notify();
            });
        })
        .detach();
    });
}

pub(crate) fn apply_menu(path: PathBuf, included: bool, cx: &mut App) {
    if included {
        add(path, None, cx);
    } else {
        remove(&path, cx);
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::MenuFixture;

#[cfg(test)]
thread_local! {
    static MENU_MOUNTS: std::cell::RefCell<Option<MountSnapshot>> = const { std::cell::RefCell::new(None) };
}
