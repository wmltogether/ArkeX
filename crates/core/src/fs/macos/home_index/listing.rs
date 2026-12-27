// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A live directory lease covers native reads. Decoding a previously acquired
//! batch does not access the filesystem.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::RwLock;

use super::{CurrentBoundary, HomeBoundary, excluded_directory, listing_identity, visible_entry};
use crate::entry::macos::{SystemPaths, has_system_component, is_system_component};
use crate::fs::DirIter;
use crate::fs::boundary::Boundary;
use crate::fs::macos::bulk::{BufferedDirectory, unsupported};
use crate::fs::macos::{MediaFolders, index_package};
use crate::{Entry, EntryKind, Fs};

enum Source {
    Opaque(DirIter),
    Scalar(std::fs::ReadDir),
    Native {
        reader: Box<BufferedDirectory>,
        position: PathBuf,
        first: bool,
    },
}

pub(super) enum Walk {
    Home,
    External(Arc<AtomicBool>),
}

impl Walk {
    fn external(&self) -> bool {
        matches!(self, Self::External(_))
    }

    fn check_cancelled(&self) -> io::Result<()> {
        if let Self::External(cancel) = self
            && cancel.load(Ordering::Acquire)
        {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    }
}

impl MediaFolders {
    /// Read entries for an already validated external root. Its owner handles
    /// mount, marker and exclusion checks before passing each directory here.
    pub fn read_index_dir(
        &self,
        fs: &dyn Fs,
        dir: &Path,
        cancel: Arc<AtomicBool>,
    ) -> io::Result<DirIter> {
        let walk = Walk::External(cancel);
        walk.check_cancelled()?;
        self.verify_current()?;
        if self.inside(dir)? || self.stops(dir)? || index_package(dir)? {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let policy = Arc::new(HomeBoundary {
            mounts: Boundary::of(&[]),
            media: self.clone(),
        });
        let current = Arc::new(RwLock::new(Some(Arc::clone(&policy))));
        IndexListing::open(fs, dir, current, policy, walk)
    }
}

pub(super) struct IndexListing {
    dir: PathBuf,
    walk: Walk,
    current: Arc<CurrentBoundary>,
    policy: Arc<HomeBoundary>,
    identity: (u64, u64),
    source: Source,
    system_parent: bool,
    finished: bool,
}

impl IndexListing {
    pub(super) fn open(
        fs: &dyn Fs,
        dir: &Path,
        current: Arc<CurrentBoundary>,
        policy: Arc<HomeBoundary>,
        walk: Walk,
    ) -> io::Result<DirIter> {
        walk.check_cancelled()?;
        let identity = listing_identity(dir, &policy.media)?;
        walk.check_cancelled()?;
        let source = match fs.open_buffered_dir(dir).transpose()? {
            Some(reader) if reader.apfs => Source::Native {
                position: reader.verified_position(identity)?,
                reader: Box::new(reader),
                first: true,
            },
            other => {
                let live = HomeBoundary::refresh(&policy.media.home, &current, false)?;
                if live.media.inside(dir)?
                    || live.stops(dir)?
                    || listing_identity(dir, &live.media)? != identity
                {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                walk.check_cancelled()?;
                if other.is_some() {
                    Source::Scalar(std::fs::read_dir(dir)?)
                } else {
                    Source::Opaque(fs.read_dir(dir)?)
                }
            }
        };
        let mut listing = Self {
            dir: dir.to_path_buf(),
            walk,
            current,
            policy,
            identity,
            source,
            system_parent: has_system_component(dir),
            finished: false,
        };
        if !listing.admitted()? {
            return Ok(Box::new(std::iter::empty()));
        }
        Ok(Box::new(listing))
    }

    // A journal client may have no local watcher. A stable descriptor position
    // does not rule out either an unlinked replacement or a redirected Music.
    fn admitted(&mut self) -> io::Result<bool> {
        self.walk.check_cancelled()?;
        if let Source::Native {
            reader, position, ..
        } = &self.source
            && reader.verified_position(self.identity)? != *position
        {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let live = HomeBoundary::refresh(&self.policy.media.home, &self.current, false)?;
        if self.walk.external() && self.policy.media != live.media {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if live.media.inside(&self.dir)?
            || (!Arc::ptr_eq(&self.policy, &live) && live.stops(&self.dir)?)
        {
            return Ok(false);
        }
        if listing_identity(&self.dir, &live.media)? != self.identity {
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.walk.check_cancelled()?;
        self.policy = live;
        Ok(true)
    }

    fn acquire(&mut self) -> io::Result<Option<io::Result<Entry>>> {
        loop {
            self.walk.check_cancelled()?;
            if let Source::Native { reader, .. } = &mut self.source {
                if let Some(item) = reader.buffered() {
                    return Ok(Some(item));
                }
                if reader.finished() {
                    return Ok(None);
                }
            }
            if !self.admitted()? {
                return Ok(None);
            }
            match &mut self.source {
                Source::Native { reader, first, .. } => {
                    let result = reader.refill();
                    let fallback = std::mem::take(first) && result.as_ref().is_err_and(unsupported);
                    if !self.admitted()? {
                        return Ok(None);
                    }
                    if fallback {
                        self.source = Source::Scalar(std::fs::read_dir(&self.dir)?);
                        if !self.admitted()? {
                            return Ok(None);
                        }
                    } else {
                        result?;
                    }
                }
                Source::Opaque(entries) => {
                    let item = entries.next();
                    return Ok(self.admitted()?.then_some(item).flatten());
                }
                Source::Scalar(entries) => {
                    let item = entries.next();
                    if !self.admitted()? {
                        return Ok(None);
                    }
                    let entry = item.map(|item| {
                        item.and_then(|de| {
                            let name = de.file_name();
                            let name = name.to_str().ok_or(io::ErrorKind::InvalidData)?;
                            Ok(Entry::from_metadata_with_link(
                                name,
                                &de.metadata()?,
                                || false,
                            ))
                        })
                    });
                    return Ok(self.admitted()?.then_some(entry).flatten());
                }
            }
        }
    }

    fn advance(&mut self) -> io::Result<Option<io::Result<Entry>>> {
        while let Some(item) = self.acquire()? {
            if !self.policy.active(&self.current) && !self.admitted()? {
                break;
            }
            let mut entry = match item {
                Ok(entry) => entry,
                Err(err) => return Ok(Some(Err(err))),
            };
            if entry.is_hidden() {
                continue;
            }
            let project = self.system_parent || is_system_component(&entry.name);
            let visibility_known = entry.finder_visibility_known;
            let check_marker = !self.walk.external() && entry.kind == EntryKind::Dir;
            if visibility_known && !check_marker && !entry.is_link() && !project {
                return Ok(Some(Ok(entry)));
            }
            // A change during a child probe invalidates its result. Retry this same
            // item once so an unrelated redirect cannot prune healthy siblings.
            let path = self.dir.join(&*entry.name);
            for retry in [false, true] {
                if !self.admitted()? {
                    return Ok(None);
                }
                let policy = Arc::clone(&self.policy);
                if entry.is_link() {
                    entry.kind = EntryKind::Link {
                        is_dir: policy.media.directory_link(&path),
                    };
                }
                if project {
                    entry = SystemPaths::default().project(entry, &path);
                }
                let visibility = if self.walk.external() {
                    if visibility_known {
                        Ok(true)
                    } else {
                        crate::fs::macos::media::hidden(&path).map(|hidden| !hidden)
                    }
                } else if entry.finder_visibility_known {
                    excluded_directory(&path, &entry, || policy.stops(&path))
                        .map(|excluded| !excluded)
                } else {
                    visible_entry(&path, true, &policy).map(|entry| entry.is_some())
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

impl Iterator for IndexListing {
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
