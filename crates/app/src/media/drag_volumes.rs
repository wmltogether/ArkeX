// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Gesture-scoped asynchronous logical-volume classification for drag-and-drop.
//!
//! Runs local filesystem volume probes on a single reusable background worker thread with
//! bounded pending work and generation-based cancellation, so drag hover and drop policy
//! decisions never block the UI thread and never reuse stale path identities across gestures
//! or mount changes.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::{Condvar, Mutex};

use crate::shell::{Shell, VolumeLookup};

use super::MediaEvent;

/// Number of source paths inspected before yielding so a newly hovered destination probe can run.
const SOURCE_CHUNK_SIZE: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SourceVolumeState {
    Pending,
    Same(String),
    MixedOrUnknown,
}

#[derive(Debug)]
pub(super) enum DragVolumeEvent {
    Source {
        generation: u64,
        state: SourceVolumeState,
    },
    Dest {
        generation: u64,
        dest_seq: u64,
        path: PathBuf,
        volume: Option<String>,
    },
}

enum DestVolumeState {
    Pending,
    Resolved(Option<String>),
}

struct DestState {
    path: PathBuf,
    seq: u64,
    state: DestVolumeState,
}

struct DestJob {
    generation: u64,
    dest_seq: u64,
    path: PathBuf,
}

struct SourceJob {
    generation: u64,
    paths: Arc<Vec<PathBuf>>,
    next_index: usize,
    common: Option<String>,
}

struct QueueState {
    closed: bool,
    pending_dest: Option<DestJob>,
    pending_source: Option<SourceJob>,
}

struct SharedQueue {
    generation: AtomicU64,
    state: Mutex<QueueState>,
    wake: Condvar,
}

impl SharedQueue {
    fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            state: Mutex::new(QueueState {
                closed: false,
                pending_dest: None,
                pending_source: None,
            }),
            wake: Condvar::new(),
        }
    }
}

enum WorkerTask {
    Dest(DestJob),
    Source(SourceJob),
}

pub(super) struct DragVolumeResolver {
    generation: u64,
    dest_seq: u64,
    active_sources: Option<Arc<Vec<PathBuf>>>,
    source_state: SourceVolumeState,
    active_dest: Option<DestState>,
    shared: Arc<SharedQueue>,
    worker_started: bool,
}

impl DragVolumeResolver {
    pub(super) fn new() -> Self {
        Self {
            generation: 0,
            dest_seq: 0,
            active_sources: None,
            source_state: SourceVolumeState::Pending,
            active_dest: None,
            shared: Arc::new(SharedQueue::new()),
            worker_started: false,
        }
    }

    /// Starts a fresh drag gesture, invalidating any previous gesture's results and pending work.
    pub(super) fn begin_gesture(
        &mut self,
        paths: Arc<Vec<PathBuf>>,
        shell: &Arc<dyn Shell>,
        tx: &flume::Sender<MediaEvent>,
    ) {
        self.advance_generation();
        self.active_dest = None;
        self.active_sources = Some(Arc::clone(&paths));

        if let Some(immediate) = classify_sources_without_io(&paths) {
            self.source_state = immediate;
            return;
        }

        self.source_state = SourceVolumeState::Pending;
        if !self.ensure_worker(shell, tx) {
            return;
        }
        let mut state = self.shared.state.lock();
        state.pending_source = Some(SourceJob {
            generation: self.generation,
            paths,
            next_index: 0,
            common: None,
        });
        drop(state);
        self.shared.wake.notify_one();
    }

    /// Updates the hovered destination for an active drag gesture, starting a gesture if needed.
    pub(super) fn sync_hover(
        &mut self,
        paths: &Arc<Vec<PathBuf>>,
        dest: Option<&Path>,
        shell: &Arc<dyn Shell>,
        tx: &flume::Sender<MediaEvent>,
    ) {
        let same_sources = self.active_sources.as_ref().is_some_and(|active| {
            Arc::ptr_eq(active, paths) || active.as_slice() == paths.as_slice()
        });
        if !same_sources {
            self.begin_gesture(Arc::clone(paths), shell, tx);
        }

        if self.active_dest.as_ref().map(|d| d.path.as_path()) == dest {
            return;
        }

        self.dest_seq = self.dest_seq.wrapping_add(1);
        let Some(dest_path) = dest else {
            self.active_dest = None;
            self.shared.state.lock().pending_dest = None;
            return;
        };

        let classified = virtual_volume(dest_path);
        if classified != PathVolume::Disk {
            let volume = match classified {
                PathVolume::Virtual(volume) => Some(volume),
                PathVolume::Unknown | PathVolume::Disk => None,
            };
            self.shared.state.lock().pending_dest = None;
            self.active_dest = Some(DestState {
                path: dest_path.to_path_buf(),
                seq: self.dest_seq,
                state: DestVolumeState::Resolved(volume),
            });
            return;
        }

        if !dest_path.is_absolute() {
            self.shared.state.lock().pending_dest = None;
            self.active_dest = Some(DestState {
                path: dest_path.to_path_buf(),
                seq: self.dest_seq,
                state: DestVolumeState::Resolved(None),
            });
            return;
        }

        self.active_dest = Some(DestState {
            path: dest_path.to_path_buf(),
            seq: self.dest_seq,
            state: DestVolumeState::Pending,
        });
        if !self.ensure_worker(shell, tx) {
            return;
        }
        let mut state = self.shared.state.lock();
        state.pending_dest = Some(DestJob {
            generation: self.generation,
            dest_seq: self.dest_seq,
            path: dest_path.to_path_buf(),
        });
        drop(state);
        self.shared.wake.notify_one();
    }

    /// Ends the active drag gesture or invalidates all gesture-scoped metadata on mount changes.
    pub(super) fn reset(&mut self) {
        self.advance_generation();
        self.active_sources = None;
        self.source_state = SourceVolumeState::Pending;
        self.active_dest = None;
    }

    /// Applies a background result if it still belongs to the current gesture and hover visit.
    /// Returns whether visible hover decisions should be re-evaluated.
    pub(super) fn apply_event(&mut self, event: DragVolumeEvent) -> bool {
        match event {
            DragVolumeEvent::Source { generation, state } => {
                if generation != self.generation || self.active_sources.is_none() {
                    return false;
                }
                self.source_state = state;
                true
            }
            DragVolumeEvent::Dest {
                generation,
                dest_seq,
                path,
                volume,
            } => {
                if generation != self.generation {
                    return false;
                }
                let Some(dest) = self.active_dest.as_mut() else {
                    return false;
                };
                if dest.seq != dest_seq || dest.path != path {
                    return false;
                }
                dest.state = DestVolumeState::Resolved(volume);
                true
            }
        }
    }

    pub(super) fn source_volume(&self, paths: &[PathBuf]) -> Option<String> {
        if let Some(SourceVolumeState::Same(origin)) = classify_sources_without_io(paths) {
            return Some(origin);
        }
        let active = self.active_sources.as_ref()?;
        if active.as_slice() != paths {
            return None;
        }
        match &self.source_state {
            SourceVolumeState::Same(volume) => Some(volume.clone()),
            SourceVolumeState::Pending | SourceVolumeState::MixedOrUnknown => None,
        }
    }

    pub(super) fn source_volume_arc(&self, paths: &Arc<Vec<PathBuf>>) -> Option<String> {
        if let Some(active) = self.active_sources.as_ref()
            && Arc::ptr_eq(active, paths)
        {
            return match &self.source_state {
                SourceVolumeState::Same(volume) => Some(volume.clone()),
                SourceVolumeState::Pending | SourceVolumeState::MixedOrUnknown => None,
            };
        }
        self.source_volume(paths)
    }

    pub(super) fn dest_volume(&self, path: &Path) -> Option<String> {
        match virtual_volume(path) {
            PathVolume::Virtual(volume) => return Some(volume),
            PathVolume::Unknown => return None,
            PathVolume::Disk => {}
        }
        let dest = self.active_dest.as_ref()?;
        if dest.path != path {
            return None;
        }
        match &dest.state {
            DestVolumeState::Pending => None,
            DestVolumeState::Resolved(volume) => volume.clone(),
        }
    }

    #[cfg(test)]
    pub(super) const fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg(test)]
    pub(super) const fn dest_seq(&self) -> u64 {
        self.dest_seq
    }

    #[cfg(test)]
    pub(super) fn is_pending(&self) -> bool {
        self.active_dest
            .as_ref()
            .is_some_and(|dest| matches!(dest.state, DestVolumeState::Pending))
            || (self.active_sources.is_some()
                && matches!(self.source_state, SourceVolumeState::Pending))
    }

    fn advance_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.shared
            .generation
            .store(self.generation, Ordering::Release);
        let mut state = self.shared.state.lock();
        state.pending_dest = None;
        state.pending_source = None;
    }

    fn ensure_worker(&mut self, shell: &Arc<dyn Shell>, tx: &flume::Sender<MediaEvent>) -> bool {
        if self.worker_started {
            return true;
        }
        let shared = Arc::clone(&self.shared);
        let shell = Arc::clone(shell);
        let tx = tx.clone();
        match std::thread::Builder::new()
            .name("drag-volume".into())
            .spawn(move || worker_loop(shared, shell, tx))
        {
            Ok(_) => {
                self.worker_started = true;
                true
            }
            Err(error) => {
                log::error!("cannot spawn drag-volume worker: {error}");
                false
            }
        }
    }
}

impl Drop for DragVolumeResolver {
    fn drop(&mut self) {
        self.shared.generation.fetch_add(1, Ordering::Release);
        let mut state = self.shared.state.lock();
        state.closed = true;
        state.pending_dest = None;
        state.pending_source = None;
        drop(state);
        self.shared.wake.notify_all();
    }
}

/// A server or archive's logical volume is encoded in its locator, without native I/O.
/// Invalid virtual locators must never reach the native filesystem.
#[derive(Debug, PartialEq, Eq)]
enum PathVolume {
    Disk,
    Virtual(String),
    Unknown,
}

fn virtual_volume(path: &Path) -> PathVolume {
    match arke_core::site::site_of(path) {
        arke_core::site::Site::Server(url) => PathVolume::Virtual(url.origin()),
        arke_core::site::Site::Archive(place) => {
            PathVolume::Virtual(arke_core::path::key(&place.archive()))
        }
        arke_core::site::Site::Unknown => PathVolume::Unknown,
        arke_core::site::Site::Disk => PathVolume::Disk,
    }
}

/// Fast-path classification of empty, relative, virtual and mixed selections without I/O.
fn classify_sources_without_io(paths: &[PathBuf]) -> Option<SourceVolumeState> {
    if paths.is_empty() {
        return Some(SourceVolumeState::MixedOrUnknown);
    }
    let mut virtual_origin: Option<String> = None;
    let mut saw_local = false;
    for path in paths {
        let classified = virtual_volume(path);
        if classified == PathVolume::Unknown {
            return Some(SourceVolumeState::MixedOrUnknown);
        }
        if let PathVolume::Virtual(origin) = classified {
            if saw_local {
                return Some(SourceVolumeState::MixedOrUnknown);
            }
            match &virtual_origin {
                None => virtual_origin = Some(origin),
                Some(expected) if expected == &origin => {}
                Some(_) => return Some(SourceVolumeState::MixedOrUnknown),
            }
        } else {
            if virtual_origin.is_some() || !path.is_absolute() {
                return Some(SourceVolumeState::MixedOrUnknown);
            }
            saw_local = true;
        }
    }
    virtual_origin.map(SourceVolumeState::Same)
}

fn resolve_path(shell: &dyn Shell, path: &Path, lookup: VolumeLookup) -> Option<String> {
    match virtual_volume(path) {
        PathVolume::Virtual(volume) => return Some(volume),
        PathVolume::Unknown => return None,
        PathVolume::Disk => {}
    }
    if !path.is_absolute() {
        return None;
    }
    shell.logical_volume_id(path, lookup)
}

#[expect(
    clippy::significant_drop_tightening,
    reason = "condvar wait requires holding the queue mutex guard across the loop"
)]
fn next_worker_task(shared: &SharedQueue) -> Option<WorkerTask> {
    let mut state = shared.state.lock();
    loop {
        if state.closed {
            return None;
        }
        if let Some(dest) = state.pending_dest.take() {
            return Some(WorkerTask::Dest(dest));
        }
        if let Some(source) = state.pending_source.take() {
            return Some(WorkerTask::Source(source));
        }
        shared.wake.wait(&mut state);
    }
}

fn worker_loop(shared: Arc<SharedQueue>, shell: Arc<dyn Shell>, tx: flume::Sender<MediaEvent>) {
    while let Some(task) = next_worker_task(&shared) {
        match task {
            WorkerTask::Dest(job) => run_dest_job(&shared, &*shell, &tx, job),
            WorkerTask::Source(job) => run_source_chunk(&shared, &*shell, &tx, job),
        }
    }
}

fn run_dest_job(
    shared: &SharedQueue,
    shell: &dyn Shell,
    tx: &flume::Sender<MediaEvent>,
    job: DestJob,
) {
    if shared.generation.load(Ordering::Acquire) != job.generation {
        return;
    }
    let volume = resolve_path(shell, &job.path, VolumeLookup::Destination);
    if shared.generation.load(Ordering::Acquire) == job.generation {
        let _ = tx.send(MediaEvent::DragVolume(DragVolumeEvent::Dest {
            generation: job.generation,
            dest_seq: job.dest_seq,
            path: job.path,
            volume,
        }));
    }
}

fn run_source_chunk(
    shared: &SharedQueue,
    shell: &dyn Shell,
    tx: &flume::Sender<MediaEvent>,
    mut job: SourceJob,
) {
    if shared.generation.load(Ordering::Acquire) != job.generation {
        return;
    }
    let end = job
        .next_index
        .saturating_add(SOURCE_CHUNK_SIZE)
        .min(job.paths.len());
    let mut prev: Option<&Path> = None;
    let mut failed = false;
    while job.next_index < end {
        if shared.generation.load(Ordering::Acquire) != job.generation {
            return;
        }
        let path = &job.paths[job.next_index];
        job.next_index += 1;
        if prev == Some(path.as_path()) {
            continue;
        }
        prev = Some(path.as_path());
        let Some(volume) = resolve_path(shell, path, VolumeLookup::Source) else {
            failed = true;
            break;
        };
        match &job.common {
            None => job.common = Some(volume),
            Some(expected) if expected == &volume => {}
            Some(_) => {
                failed = true;
                break;
            }
        }
    }
    if shared.generation.load(Ordering::Acquire) != job.generation {
        return;
    }
    if failed {
        let _ = tx.send(MediaEvent::DragVolume(DragVolumeEvent::Source {
            generation: job.generation,
            state: SourceVolumeState::MixedOrUnknown,
        }));
    } else if job.next_index >= job.paths.len() {
        let state = match job.common {
            Some(volume) => SourceVolumeState::Same(volume),
            None => SourceVolumeState::MixedOrUnknown,
        };
        let _ = tx.send(MediaEvent::DragVolume(DragVolumeEvent::Source {
            generation: job.generation,
            state,
        }));
    } else {
        let mut state = shared.state.lock();
        if !state.closed
            && shared.generation.load(Ordering::Acquire) == job.generation
            && state.pending_source.is_none()
        {
            state.pending_source = Some(job);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_volumes_are_derived_without_native_probes() {
        let fixture = tempfile::tempdir().unwrap();
        let archive = fixture.path().join("pack.zip");
        let place = arke_core::archive_path::ArchivePath::new(&archive, "a.txt").unwrap();
        let first = place.to_path();
        let other = arke_core::archive_path::ArchivePath::new(&archive, "folder/b.txt")
            .unwrap()
            .to_path();
        let volume = arke_core::path::key(&archive);
        assert_eq!(
            classify_sources_without_io(&[first.clone(), other]),
            Some(SourceVolumeState::Same(volume.clone()))
        );
        let shell = crate::tests::FakeShell::default();
        assert_eq!(
            resolve_path(&shell, &first, VolumeLookup::Source),
            Some(volume)
        );
        assert_eq!(
            classify_sources_without_io(&[first, archive]),
            Some(SourceVolumeState::MixedOrUnknown)
        );
        assert_eq!(virtual_volume(Path::new("archive://")), PathVolume::Unknown);
    }
}
