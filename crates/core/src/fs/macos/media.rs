// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Known user folders are searchable entries, not roots for automatic indexing.

use std::collections::HashMap;
use std::ffi::{CStr, OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};

use libc::sysdir_search_path_directory_t as Directory;
use libc::sysdir_search_path_domain_mask_t::SYSDIR_DOMAIN_MASK_USER;

use crate::entry::macos::IndexMetadata;

/// Darwin returns user-domain locations relative to "~". Expand it against the same
/// authorized home as the indexer, including for standalone indexd instances.
fn user_folder(home: &Path, directory: Directory) -> io::Result<PathBuf> {
    // SAFETY: Both arguments are valid sysdir.h constants.
    let state =
        unsafe { libc::sysdir_start_search_path_enumeration(directory, SYSDIR_DOMAIN_MASK_USER) };
    let mut path = [0u8; libc::PATH_MAX as usize];
    // SAFETY: The state came from sysdir and the output has PATH_MAX writable bytes.
    if unsafe { libc::sysdir_get_next_search_path_enumeration(state, path.as_mut_ptr().cast()) }
        == 0
    {
        return Err(io::ErrorKind::NotFound.into());
    }
    let bytes = CStr::from_bytes_until_nul(&path)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let path = Path::new(OsStr::from_bytes(bytes.to_bytes()));
    let relative = path
        .strip_prefix("~")
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(home.join(relative))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Folder {
    path: PathBuf,
    target: Option<PathBuf>,
    identity: Option<(u64, u64)>,
}

#[derive(Clone, Copy)]
enum ProbeKind {
    Identity,
    Visibility,
}

type Probe<'a> = &'a dyn Fn(&Path, ProbeKind) -> io::Result<IndexMetadata>;

fn native_probe(path: &Path, kind: ProbeKind) -> io::Result<IndexMetadata> {
    match kind {
        ProbeKind::Identity => Ok(IndexMetadata::from_metadata(&fs::symlink_metadata(path)?)),
        ProbeKind::Visibility => IndexMetadata::read(path),
    }
}

fn identity(metadata: &IndexMetadata) -> Option<(u64, u64)> {
    metadata.is_dir.then_some(metadata.id)
}

// Path components omit a final slash or dot, but lstat would follow the
// final link with either spelling. Refuse both before native admission.
pub(super) fn ambiguous_request(path: &Path) -> bool {
    let raw = path.as_os_str().as_bytes();
    raw.len() > 1 && (raw.ends_with(b"/") || raw.ends_with(b"/."))
}

fn dot_name(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.as_bytes().starts_with(b"."))
}

pub(super) fn hidden(path: &Path) -> io::Result<bool> {
    Ok(dot_name(path) || IndexMetadata::read(path)?.hidden)
}

fn destination(path: &Path) -> io::Result<PathBuf> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    // A trailing slash or /. asks lstat to follow the last link. Use the same
    // components as the ancestor walk, retaining .. for filesystem resolution.
    Ok(parent.join(fs::read_link(path)?).components().collect())
}

impl Folder {
    fn locate(home: &Path, directory: Directory, probe: Probe<'_>) -> io::Result<Self> {
        let path = user_folder(home, directory)?;
        // Bind both entries without following either link. One can point into the other.
        let metadata = probe(&path, ProbeKind::Identity);
        let target = match &metadata {
            Ok(entry) if entry.is_symlink => destination(&path).ok(),
            Err(err) if err.kind() != io::ErrorKind::NotFound => destination(&path).ok(),
            _ => None,
        };
        Ok(Self {
            path,
            target,
            identity: metadata.as_ref().ok().and_then(identity),
        })
    }
}

/// Worker-local native Pictures and Music boundaries, including redirected targets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaFolders {
    pub(super) home: PathBuf,
    folders: [Folder; 2],
}

// Keep a single budget across nested links and their ancestor checks.
const LINK_LIMIT: u8 = 32;

struct Resolution<'a> {
    probe: Probe<'a>,
    remaining: u8,
    binding: bool,
    // A single link chain can revisit the same parents. Only cache fully
    // visible directories, keyed by the exact spelling, within this walk.
    visible: HashMap<OsString, IndexMetadata>,
}

impl<'a> Resolution<'a> {
    fn walk(probe: Probe<'a>) -> Self {
        Self {
            probe,
            remaining: LINK_LIMIT,
            binding: false,
            visible: HashMap::new(),
        }
    }
    fn binding(probe: Probe<'a>) -> Self {
        Self {
            binding: true,
            ..Self::walk(probe)
        }
    }
}

impl MediaFolders {
    /// Resolve only the directory entries, never any children.
    pub fn for_home(home: &Path) -> io::Result<Self> {
        Self::locate(home, &native_probe)
    }

    fn locate(home: &Path, probe: Probe<'_>) -> io::Result<Self> {
        let mut media = Self {
            home: home.to_owned(),
            folders: [
                Folder::locate(home, Directory::SYSDIR_DIRECTORY_PICTURES, probe)?,
                Folder::locate(home, Directory::SYSDIR_DIRECTORY_MUSIC, probe)?,
            ],
        };
        for i in 0..media.folders.len() {
            let Some(target) = &media.folders[i].target else {
                continue;
            };
            // A missing or unreadable destination retains its lexical protection.
            if let Ok(Some(metadata)) = media.resolve(target, &mut Resolution::binding(probe)) {
                media.folders[i].identity = identity(&metadata);
            }
        }
        Ok(media)
    }

    /// External walks have a fixed publication policy for their entire lifetime.
    pub fn verify_current(&self) -> io::Result<()> {
        if Self::for_home(&self.home)? != *self {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    }

    // Darwin hides several entry points to ordinary directories. Recognize the
    // actual entries, including aliases of an already authorized home prefix.
    fn trusted_prefix(&self, found: &IndexMetadata) -> bool {
        self.home
            .ancestors()
            .chain(["/private", "/Volumes", "/tmp", "/var"].map(Path::new))
            .any(|prefix| {
                fs::symlink_metadata(prefix).is_ok_and(|m| (m.dev(), m.ino()) == found.id)
            })
    }

    fn visible_metadata(
        &self,
        path: &Path,
        lookup: &mut Resolution<'_>,
    ) -> io::Result<IndexMetadata> {
        if self.home.starts_with(path) {
            return (lookup.probe)(path, ProbeKind::Identity);
        }
        if let Some(entry) = lookup.visible.get(path.as_os_str()) {
            return Ok(*entry);
        }
        // Binding must recognize a redirect through a hidden link even when
        // its Finder metadata is unavailable. Never enter a hidden directory.
        let metadata = if lookup.binding {
            let mut entry = (lookup.probe)(path, ProbeKind::Identity)?;
            if entry.is_symlink {
                return Ok(entry);
            }
            entry.hidden =
                entry.hidden || dot_name(path) || crate::entry::macos::finder_hidden(path)?;
            entry
        } else {
            (lookup.probe)(path, ProbeKind::Visibility)?
        };
        if metadata.hidden || dot_name(path) {
            if !self.trusted_prefix(&metadata) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        } else if !lookup.binding && lookup.remaining < LINK_LIMIT && metadata.is_dir {
            lookup.visible.insert(path.as_os_str().to_owned(), metadata);
        }
        Ok(metadata)
    }

    /// Validate chosen and restored external roots before canonicalization can
    /// resolve a child under a hidden or excluded parent.
    pub fn excludes_root(&self, path: &Path) -> io::Result<bool> {
        let normalized: PathBuf = path.components().collect();
        let mut lookup = Resolution::walk(&native_probe);
        Ok(self.inside_with(&normalized, &mut lookup)?
            || self.stops_with(&normalized, &mut lookup)?
            || super::index_package(&normalized)?)
    }

    pub(super) fn listing_metadata(&self, path: &Path) -> io::Result<IndexMetadata> {
        self.visible_metadata(path, &mut Resolution::walk(&native_probe))
    }

    /// Check the entry itself after its ancestors have been admitted.
    pub fn stops(&self, path: &Path) -> io::Result<bool> {
        if ambiguous_request(path) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.stops_with(path, &mut Resolution::walk(&native_probe))
    }

    fn known_path(&self, path: &Path) -> bool {
        self.folders
            .iter()
            .any(|f| path == f.path || f.target.as_deref() == Some(path))
    }

    fn known_identity(&self, id: (u64, u64)) -> bool {
        self.folders.iter().any(|f| f.identity == Some(id))
    }

    // Only used after checking visibility on this very directory entry.
    pub(super) fn stops_visible_directory(
        &self,
        path: &Path,
        metadata: &fs::Metadata,
    ) -> io::Result<bool> {
        if ambiguous_request(path) || !metadata.is_dir() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(self.known_path(path) || self.known_identity((metadata.dev(), metadata.ino())))
    }

    fn stops_with(&self, path: &Path, lookup: &mut Resolution<'_>) -> io::Result<bool> {
        if self.known_path(path) {
            return Ok(true);
        }
        let metadata = match self.visible_metadata(path, lookup) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        if metadata.is_symlink {
            let target = destination(path)?;
            return Ok(self.resolve(&target, lookup)?.is_none());
        }
        Ok(identity(&metadata).is_some_and(|id| self.known_identity(id)))
    }

    // Classify every parent before probing the link destination itself. Canonicalizing
    // the whole path first would already have looked up any protected children.
    fn resolve(
        &self,
        path: &Path,
        lookup: &mut Resolution<'_>,
    ) -> io::Result<Option<IndexMetadata>> {
        lookup.remaining = lookup
            .remaining
            .checked_sub(1)
            .ok_or(io::ErrorKind::InvalidData)?;
        if self.folders.iter().any(|folder| path == folder.path)
            || self.inside_with(path, lookup)?
            || super::index_package(path)?
        {
            return Ok(None);
        }
        let metadata = self.visible_metadata(path, lookup)?;
        if metadata.is_symlink {
            return self.resolve(&destination(path)?, lookup);
        }
        if identity(&metadata).is_some_and(|id| self.known_identity(id)) {
            return Ok(None);
        }
        Ok(Some(metadata))
    }

    // Protected and unavailable targets remain links without a directory classification.
    pub(super) fn directory_link(&self, path: &Path) -> bool {
        self.directory_link_with(path, &native_probe)
    }

    fn directory_link_with(&self, path: &Path, probe: Probe<'_>) -> bool {
        destination(path)
            .and_then(|target| self.resolve(&target, &mut Resolution::walk(probe)))
            .is_ok_and(|target| target.is_some_and(|metadata| metadata.is_dir))
    }

    /// Check ancestors from the outside in, before touching the candidate itself.
    pub fn inside(&self, path: &Path) -> io::Result<bool> {
        if ambiguous_request(path) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.inside_with(path, &mut Resolution::walk(&native_probe))
    }

    fn inside_with(&self, path: &Path, lookup: &mut Resolution<'_>) -> io::Result<bool> {
        if self.folders.iter().any(|f| {
            path != f.path && path.starts_with(&f.path)
                || f.target
                    .as_ref()
                    .is_some_and(|target| path != target && path.starts_with(target))
        }) {
            return Ok(true);
        }
        let parents: Vec<_> = path.ancestors().skip(1).collect();
        for parent in parents.into_iter().rev() {
            if self.stops_with(parent, lookup)? || super::index_package(parent)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn recursive_redirect_reuses_parents_only_within_one_resolution() {
        use std::cell::Cell;
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path();
        let parent = home.join("ordinary");
        let alias = parent.join("alias");
        let link = home.join("link");
        let hidden_child = home.join("Music/child");
        fs::create_dir_all(parent.join("target")).unwrap();
        fs::create_dir_all(&hidden_child).unwrap();
        symlink("target", &alias).unwrap();
        symlink("ordinary/alias", &link).unwrap();
        let media = MediaFolders::for_home(home).unwrap();
        let reads = Cell::new(0);
        let probe = |p: &Path, kind| {
            assert_ne!(p, hidden_child);
            if p == parent {
                reads.update(|count| count + 1);
            }
            native_probe(p, kind)
        };
        assert!(media.directory_link_with(&link, &probe));
        assert_eq!(reads.get(), 1);
        fs::remove_file(&alias).unwrap();
        symlink(&hidden_child, &alias).unwrap();
        assert!(!media.directory_link_with(&link, &probe));
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn live_visibility_public_alias_checks_stop_before_hidden_child_metadata() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path();
        let child = home.join(".hidden/child");
        fs::create_dir_all(&child).unwrap();
        let alias = home.join("alias");
        symlink(&child, &alias).unwrap();
        let media = MediaFolders::for_home(home).unwrap();
        let probe = |p: &Path, kind| {
            assert_ne!(p, child);
            native_probe(p, kind)
        };
        assert!(
            media
                .stops_with(&alias, &mut Resolution::walk(&probe))
                .unwrap_or(true)
        );
        assert!(media.stops(&alias).unwrap_or(true));
        assert!(media.inside(&alias.join("descendant")).unwrap_or(true));
    }

    #[test]
    fn target_spelling_checks_hidden_and_package_ancestors_before_child_metadata() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path();
        fs::create_dir_all(home.join("Music")).unwrap();
        let media = MediaFolders::for_home(home).unwrap();
        for name in ["Music", ".hidden", "Tool.app", "Plugin.bundle"] {
            let child = home.join(name).join("child");
            fs::create_dir_all(&child).unwrap();
            let alias = home.join(format!("alias-{name}"));
            symlink(&child, &alias).unwrap();
            for (i, suffix) in ["/", "/."].into_iter().enumerate() {
                let link = home.join(format!("link-{name}-{i}"));
                symlink(format!("alias-{name}{suffix}"), &link).unwrap();
                assert!(!media.directory_link_with(&link, &|p, kind| {
                    assert_ne!(p, child);
                    assert_eq!(
                        p.as_os_str(),
                        p.components().collect::<PathBuf>().as_os_str()
                    );
                    native_probe(p, kind)
                }));
            }
        }
    }

    #[test]
    fn target_spelling_does_not_read_a_hidden_child_during_folder_binding() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path();
        let child = home.join(".hidden/child");
        fs::create_dir_all(&child).unwrap();
        symlink(&child, home.join("alias")).unwrap();
        symlink("alias/.", home.join("Music")).unwrap();
        let media = MediaFolders::locate(home, &|path, kind| {
            assert_ne!(path, child);
            native_probe(path, kind)
        })
        .unwrap();
        assert!(media.folders[1].identity.is_none());
    }

    #[test]
    fn intermediate_media_link_stops_before_any_descendant_probe() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path();
        let music = home.join("Music");
        fs::create_dir_all(music.join("child")).unwrap();
        let alias = home.join("alias");
        symlink("Music", &alias).unwrap();
        let media = MediaFolders::for_home(home).unwrap();
        let probe = |path: &Path, kind| {
            assert_ne!(path, alias.join("child"));
            assert_ne!(path, music.join("child"));
            native_probe(path, kind)
        };
        assert!(
            media
                .inside_with(&alias.join("child/note"), &mut Resolution::walk(&probe))
                .unwrap()
        );
        assert!(media.inside(&alias.join("child")).unwrap());
    }

    #[test]
    fn intermediate_media_link_does_not_bind_a_child_of_another_known_folder() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path();
        let child = home.join("Pictures/child");
        fs::create_dir_all(&child).unwrap();
        symlink("Pictures/child", home.join("Music")).unwrap();
        let media = MediaFolders::locate(home, &|path, kind| {
            assert_ne!(path, child);
            native_probe(path, kind)
        })
        .unwrap();
        assert!(media.folders[1].identity.is_none());
        assert!(media.inside(&child).unwrap());
    }
}
