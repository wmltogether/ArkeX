//! The filtered filesystem view shared by macOS home indexing consumers.

use std::collections::HashSet;
use std::io;
use std::os::macos::fs::MetadataExt as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};

use super::{MediaFolders, media_library_package};
use crate::fs::boundary::Boundary;
use crate::fs::{DirIter, Fs, ReadSeek, WatchCallback, WatchEvent};
use crate::{Entry, EntryKind};

/// The filesystem view for This Mac. Other searches keep using the original filesystem.
/// Construction performs no I/O; its walk boundary is initialized by the first filesystem call.
pub fn home_index_fs(fs: Arc<dyn Fs>, home: PathBuf) -> Arc<dyn Fs> {
    Arc::new(HomeIndexFs {
        fs,
        home,
        boundary: Arc::default(),
    })
}

struct HomeIndexFs {
    fs: Arc<dyn Fs>,
    home: PathBuf,
    boundary: Arc<CurrentBoundary>,
}

type CurrentBoundary = RwLock<Option<Arc<HomeBoundary>>>;

struct HomeBoundary {
    mounts: Boundary,
    media: MediaFolders,
}

impl HomeBoundary {
    // Journal clients may have no local watch. Refresh on explicit worker lookups
    // as well as events, and serialize publication so older probes cannot win.
    fn refresh(home: &Path, current: &CurrentBoundary, rebuild: bool) -> io::Result<Arc<Self>> {
        if !rebuild
            && let Some(active) = &*current.read()
            && MediaFolders::for_home(home).is_ok_and(|media| media == active.media)
        {
            return Ok(Arc::clone(active));
        }
        let mut slot = current.write();
        let media = MediaFolders::for_home(home).inspect_err(|_| *slot = None)?;
        let boundary = Arc::new(Self {
            media,
            mounts: Boundary::of(&[home.to_path_buf()]),
        });
        *slot = Some(Arc::clone(&boundary));
        drop(slot);
        Ok(boundary)
    }

    fn active(self: &Arc<Self>, current: &CurrentBoundary) -> bool {
        current
            .read()
            .as_ref()
            .is_some_and(|policy| Arc::ptr_eq(policy, self) || policy.media == self.media)
    }

    fn stops(&self, path: &Path) -> io::Result<bool> {
        Ok(self.mounts.stops(path) || self.media.stops(path)? || media_library_package(path)?)
    }
}

fn within_walk(home: &Path, boundary: &HomeBoundary, path: &Path) -> bool {
    home_index_contains_lexically(home, path)
        && matches!(boundary.media.inside(path), Ok(false))
        && path
            .ancestors()
            .skip(1)
            .take_while(|part| *part != home)
            .all(|part| !boundary.mounts.stops(part))
}

impl HomeIndexFs {
    fn scoped_callback(&self, callback: WatchCallback) -> WatchCallback {
        let home = self.home.clone();
        let current = Arc::clone(&self.boundary);
        // A worker may already have refreshed the shared policy before this watcher runs.
        let observed = Mutex::new(current.read().clone());
        Box::new(move |event| {
            let Ok(boundary) = HomeBoundary::refresh(&home, &current, false) else {
                return callback(WatchEvent::Rescan);
            };
            let previous = observed.lock().replace(Arc::clone(&boundary));
            if previous.is_none_or(|old| old.media != boundary.media) {
                return callback(WatchEvent::Rescan);
            }
            let WatchEvent::Changed(paths) = event else {
                return callback(event);
            };
            let mut seen = HashSet::new();
            let paths: Vec<_> = paths
                .into_iter()
                .filter_map(|path| {
                    let marker = path
                        .file_name()
                        .is_some_and(|name| name.as_bytes().eq_ignore_ascii_case(b".noindex"));
                    let scope = if marker || (path != home && has_noindex_suffix(&path)) {
                        if !path.starts_with(&home)
                            || !matches!(boundary.media.inside(&path), Ok(false))
                        {
                            return None;
                        }
                        path.parent()?.to_path_buf()
                    } else {
                        path
                    };
                    (within_walk(&home, &boundary, &scope) && seen.insert(scope.clone()))
                        .then_some(scope)
                })
                .collect();
            if !boundary.active(&current) {
                callback(WatchEvent::Rescan);
            } else if !paths.is_empty() {
                callback(WatchEvent::Changed(paths));
            }
        })
    }

    fn scoped_stat(&self, path: &Path, boundary: &HomeBoundary) -> io::Result<Entry> {
        if !within_walk(&self.home, boundary, path) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let root = self.fs.stat(&self.home)?;
        if excluded_directory(&self.home, &root, boundary)? {
            return Err(io::ErrorKind::NotFound.into());
        }
        let ancestors: Vec<_> = path.ancestors().take_while(|p| *p != self.home).collect();
        for part in ancestors.into_iter().rev() {
            if !visible(part, part == path, boundary)? {
                return Err(io::ErrorKind::NotFound.into());
            }
        }
        if path == self.home {
            Ok(root)
        } else {
            self.fs.stat(path)
        }
    }

    fn validate_watch_root(&self, path: &Path) -> io::Result<()> {
        // Keep observing the home root so removing its marker can re-enable indexing.
        let boundary = HomeBoundary::refresh(&self.home, &self.boundary, false)?;
        let entry = if path == self.home {
            self.fs.stat(path)?
        } else {
            self.scoped_stat(path, &boundary)?
        };
        if entry.kind != EntryKind::Dir || boundary.stops(path)? {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(())
    }
}

/// Whether a path is lexically inside the home index's scope. Reads no file metadata.
pub fn home_index_contains_lexically(home: &Path, path: &Path) -> bool {
    path.strip_prefix(home).is_ok_and(|rest| {
        rest.components().all(
            |part| matches!(part, Component::Normal(name) if !name.as_bytes().starts_with(b".")),
        ) && path
            .ancestors()
            .skip(1)
            .take_while(|part| *part != home)
            .all(|part| !has_noindex_suffix(part))
    })
}

impl Fs for HomeIndexFs {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        let boundary = HomeBoundary::refresh(&self.home, &self.boundary, path == self.home)?;
        if self.scoped_stat(path, &boundary)?.kind != EntryKind::Dir {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        if boundary.stops(path)? {
            return Ok(Box::new(std::iter::empty()));
        }
        if !boundary.active(&self.boundary) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(Box::new(HomeListing {
            dir: path.to_path_buf(),
            home: self.home.clone(),
            current: Arc::clone(&self.boundary),
            policy: boundary,
            identity: listing_identity(path)?,
            entries: self.fs.read_dir(path)?,
            finished: false,
        }))
    }

    fn stat(&self, path: &Path) -> io::Result<Entry> {
        let boundary = HomeBoundary::refresh(&self.home, &self.boundary, false)?;
        let result = self.scoped_stat(path, &boundary)?;
        if !boundary.active(&self.boundary) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(result)
    }

    fn listed_name(&self, path: &Path) -> Option<String> {
        self.stat(path).ok()?;
        self.fs.listed_name(path)
    }

    fn folds_case(&self, folder: &Path) -> bool {
        self.stat(folder).is_ok() && self.fs.folds_case(folder)
    }

    fn watch(&self, path: &Path, callback: WatchCallback) -> io::Result<Box<dyn Send>> {
        self.validate_watch_root(path)?;
        self.fs.watch(path, self.scoped_callback(callback))
    }

    fn watch_tree(&self, path: &Path, callback: WatchCallback) -> io::Result<Box<dyn Send>> {
        self.validate_watch_root(path)?;
        self.fs.watch_tree(path, self.scoped_callback(callback))
    }

    fn watch_discovers_subtrees(&self) -> bool {
        true
    }

    fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
        self.stat(path)?;
        self.fs.read(path, max_len)
    }

    fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>> {
        self.stat(path)?;
        self.fs.read_head(path, len)
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        self.stat(path)?;
        self.fs.open(path)
    }

    fn open_sequential(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        self.stat(path)?;
        self.fs.open_sequential(path)
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        self.stat(path)?;
        self.fs.read_link(path)
    }
}

fn listing_identity(path: &Path) -> io::Result<(u64, u64)> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok((metadata.dev(), metadata.ino()))
}

struct HomeListing {
    dir: PathBuf,
    home: PathBuf,
    current: Arc<CurrentBoundary>,
    policy: Arc<HomeBoundary>,
    identity: (u64, u64),
    entries: DirIter,
    finished: bool,
}

impl HomeListing {
    // The journal client has no local watcher. An unchanged shared snapshot alone
    // cannot authorize another native read, a child metadata probe or publication.
    fn admitted(&mut self) -> io::Result<bool> {
        let live = HomeBoundary::refresh(&self.home, &self.current, false)?;
        if live.media.inside(&self.dir)?
            || (!Arc::ptr_eq(&self.policy, &live) && live.stops(&self.dir)?)
        {
            return Ok(false);
        }
        // The open directory can move inside an unchanged media folder.
        // Verify the original identity only after checking its current ancestors.
        if listing_identity(&self.dir)? != self.identity {
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.policy = live;
        Ok(true)
    }

    // Scope failures terminate the listing. An individual entry error still lets
    // the indexer keep readable siblings and mark the result incomplete.
    fn advance(&mut self) -> io::Result<Option<io::Result<Entry>>> {
        while self.admitted()? {
            let Some(item) = self.entries.next() else {
                break;
            };
            if !self.admitted()? {
                break;
            }
            let entry = match item {
                Ok(entry) => entry,
                Err(err) => return Ok(Some(Err(err))),
            };
            if entry.name.starts_with('.') || entry.has_hidden_attribute() {
                continue;
            }
            if entry.finder_visibility_known && entry.kind != EntryKind::Dir {
                return Ok(Some(Ok(entry)));
            }
            // Retry the pending entry under a changed policy. A second change
            // during filtering leaves coverage uncertain, never a successful EOF.
            for retry in [false, true] {
                let policy = Arc::clone(&self.policy);
                let path = self.dir.join(&*entry.name);
                let visibility = if entry.finder_visibility_known {
                    excluded_directory(&path, &entry, &policy).map(|excluded| !excluded)
                } else {
                    visible(&path, true, &policy)
                };
                if !self.admitted()? {
                    return Ok(None);
                }
                if !Arc::ptr_eq(&policy, &self.policy) && policy.media != self.policy.media {
                    if retry {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    continue;
                }
                match visibility {
                    Ok(true) => return Ok(Some(Ok(entry))),
                    Ok(false) => break,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => break,
                    Err(err) => return Ok(Some(Err(err))),
                }
            }
        }
        Ok(None)
    }
}

impl Iterator for HomeListing {
    type Item = io::Result<Entry>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        let next = self.advance();
        self.finished = !matches!(next, Ok(Some(_)));
        next.unwrap_or_else(|err| Some(Err(err)))
    }
}

fn visible(path: &Path, allow_symlink: bool, boundary: &HomeBoundary) -> io::Result<bool> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.st_flags() & libc::UF_HIDDEN != 0
        || (!allow_symlink && metadata.file_type().is_symlink())
    {
        return Ok(false);
    }
    let entry = Entry::from_metadata("", &metadata, || path.to_path_buf());
    if excluded_directory(path, &entry, boundary)? {
        return Ok(false);
    }
    crate::entry::macos::finder_hidden(path).map(|hidden| !hidden)
}

/// Skip directories whose name opts them out of indexing.
pub fn has_noindex_suffix(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        let name = name.as_bytes();
        let suffix = b".noindex";
        name.len() >= suffix.len() && name[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
    })
}

fn excluded_directory(path: &Path, entry: &Entry, boundary: &HomeBoundary) -> io::Result<bool> {
    if entry.kind != EntryKind::Dir {
        return Ok(false);
    }
    if has_noindex_suffix(path) {
        return Ok(true);
    }
    if entry.is_cloud_placeholder() || boundary.stops(path)? {
        return Ok(false);
    }
    has_noindex_marker(path)
}

/// Check only after ruling out placeholders and mount boundaries.
pub fn has_noindex_marker(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path.join(".noindex")) {
        Ok(marker) => Ok(marker.is_file()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod service_tests;
