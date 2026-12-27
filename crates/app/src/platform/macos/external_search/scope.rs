// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Metadata-only external walks. Changes trigger new walks, never unverified path overlays.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use arke_core::fs::macos::{
    MediaFolders, has_noindex_suffix, home_index_contains_lexically, index_package,
};
use arke_core::fs::{DirIter, WatchCallback, WatchEvent};
use arke_core::{Entry, Fs};

use super::{Changes, MountedVolume, Root};

#[cfg(test)]
thread_local! {
    pub(super) static MARKER_READS: std::cell::Cell<usize> = const {std::cell::Cell::new(0)};
}

#[cfg(not(test))]
use arke_core::fs::macos::has_noindex_marker;

#[cfg(test)]
fn has_noindex_marker(path: &Path) -> io::Result<bool> {
    MARKER_READS.update(|value| value + 1);
    arke_core::fs::macos::has_noindex_marker(path)
}

pub(super) struct Scope {
    fs: Arc<dyn Fs>,
    pub(super) root: Root,
    pub(super) volume: MountedVolume,
    pub(super) media: MediaFolders,
    nested: Vec<std::path::PathBuf>,
    pub(super) cancel: Arc<AtomicBool>,
    changes: Arc<Changes>,
    unwatched: AtomicBool,
    partial: Arc<AtomicBool>,
    failed: AtomicBool,
}

impl Scope {
    pub(super) fn new(
        fs: Arc<dyn Fs>,
        root: Root,
        volume: MountedVolume,
        media: MediaFolders,
        mounts: &[MountedVolume],
        cancel: Arc<AtomicBool>,
        changes: Arc<Changes>,
    ) -> Self {
        let nested = mounts
            .iter()
            .filter(|m| {
                m.info.mount_point.starts_with(&root.path) && m.info.mount_point != root.path
            })
            .map(|m| m.info.mount_point.clone())
            .collect();
        Self {
            fs,
            root,
            volume,
            media,
            nested,
            cancel,
            changes,
            unwatched: AtomicBool::new(false),
            partial: Arc::default(),
            failed: AtomicBool::new(false),
        }
    }

    pub(super) fn partial(&self) -> bool {
        !self.volume.info.local
            || self.unwatched.load(Ordering::Acquire)
            || self.partial.load(Ordering::Acquire)
    }

    pub(super) fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    fn verify_current(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.media
            .verify_current()
            .inspect_err(|_| self.changes.invalidate())
    }

    fn listing(&self, path: &Path) -> io::Result<DirIter> {
        self.verify_current()?;
        if !home_index_contains_lexically(&self.root.path, path)
            || self.nested.iter().any(|mount| path.starts_with(mount))
            || self.root.excluded.iter().any(|p| path.starts_with(p))
            || has_noindex_suffix(path)
            || self.media.inside(path)?
            || self.media.stops(path)?
        {
            return Ok(Box::new(std::iter::empty()));
        }
        let Some(identity) = self.root.listing_identity(path, &self.volume)? else {
            return Ok(Box::new(std::iter::empty()));
        };
        if index_package(path)? || has_noindex_marker(path)? {
            return Ok(Box::new(std::iter::empty()));
        }
        let entries = self
            .media
            .read_index_dir(self.fs.as_ref(), path, Arc::clone(&self.cancel));
        // Fs opens by path. Do not publish its iterator if the directory or policy changed.
        self.verify_current()?;
        let entries = entries?;
        if self.media.inside(path)?
            || self.media.stops(path)?
            || self.root.listing_identity(path, &self.volume)? != Some(identity)
            || index_package(path)?
            || has_noindex_marker(path)?
        {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let partial = Arc::clone(&self.partial);
        let changes = Arc::clone(&self.changes);
        let media = self.media.clone();
        let cancel = Arc::clone(&self.cancel);
        Ok(Box::new(
            entries
                .take_while(move |_| !cancel.load(Ordering::Acquire))
                .inspect(move |entry| {
                    if entry.is_err() {
                        partial.store(true, Ordering::Release);
                        if media.verify_current().is_err() {
                            changes.invalidate();
                        }
                    }
                }),
        ))
    }
}

impl Fs for Scope {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        // An external build is a full walk of exactly one root. Read failures
        // belong to this walk, while missing watch coverage lasts until reattach.
        if path == self.root.path {
            self.partial.store(false, Ordering::Release);
            self.failed.store(false, Ordering::Release);
        }
        self.listing(path).inspect_err(|_| {
            self.partial.store(true, Ordering::Release);
            if path == self.root.path {
                self.failed.store(true, Ordering::Release);
            }
        })
    }

    fn stat(&self, path: &Path) -> io::Result<Entry> {
        self.verify_current()?;
        if path != self.root.path || !self.root.permits(path, &self.volume)? {
            return Err(io::ErrorKind::NotFound.into());
        }
        let entry = self.fs.stat(path)?;
        self.verify_current()?;
        Ok(entry)
    }

    fn watch(&self, path: &Path, callback: WatchCallback) -> io::Result<Box<dyn Send>> {
        let cancel = Arc::clone(&self.cancel);
        let changes = Arc::clone(&self.changes);
        let root = self.root.path.clone();
        let media = self.media.clone();
        self.stat(path)
            .and_then(|_| {
                self.fs.watch_tree(
                    path,
                    Box::new(move |event| {
                        if cancel.load(Ordering::Acquire) {
                            return;
                        }
                        if media.verify_current().is_err() {
                            return changes.invalidate();
                        }
                        match event {
                            WatchEvent::Partial => callback(event),
                            WatchEvent::Rescan => changes.invalidate(),
                            WatchEvent::Changed(paths) => {
                                if paths.is_empty()
                                    || paths.iter().any(|path| {
                                        let marker = path.file_name().is_some_and(|name| {
                                            name.eq_ignore_ascii_case(".noindex")
                                        });
                                        let scope = if marker {
                                            path.parent().unwrap_or(path)
                                        } else {
                                            path
                                        };
                                        !path.starts_with(&root)
                                            || (home_index_contains_lexically(&root, scope)
                                                && !matches!(media.inside(path), Ok(true)))
                                    })
                                {
                                    changes.invalidate();
                                }
                            }
                        }
                    }),
                )
            })
            .inspect_err(|_| self.unwatched.store(true, Ordering::Release))
    }

    fn read(&self, _: &Path, _: u64) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn read_head(&self, _: &Path, _: u64) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
