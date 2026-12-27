// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Identity-bound scopes for explicit search selections.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::fs::macos::{MediaFolders, inside_index_package};
use arke_core::{Fs as _, RealFs};
use serde::{Deserialize, Serialize};

use super::{MountSnapshot, MountedVolume, mounted_volume, validate_local_path, volume_uuid};

/// A verified directory, with no persisted device number or mount-session identifier.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Root {
    /// Canonical, UTF-8 path captured on selection.
    pub path: PathBuf,
    /// Subdirectories whose contents are omitted from this selection.
    pub excluded: Vec<PathBuf>,
    mount: PathBuf,
    uuid: Option<[u8; 16]>,
    inode: u64,
    created: Option<std::time::SystemTime>,
    #[serde(skip)]
    session: Option<Session>,
}

// Without a durable volume identity, a descriptor ties this selection to the original
// vnode. O_EVTONLY allows unmount, after which this handle no longer validates.
#[derive(Clone, Debug)]
struct Session(Arc<File>);

impl Session {
    fn open(path: &Path) -> io::Result<Self> {
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_EVTONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        Ok(Self(Arc::new(file)))
    }
}

/// Worker-local identity at a directory listing boundary.
#[derive(PartialEq, Eq)]
pub struct ListingIdentity {
    device: u64,
    inode: u64,
    change_time: (i64, i64),
}

impl PartialEq for Session {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Session {}

fn canonical(path: &Path) -> io::Result<PathBuf> {
    validate_local_path(path)?;
    if inside_index_package(path)? {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if path.to_str().is_none() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let path = path.canonicalize()?;
    if path.to_str().is_none() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(path)
}

fn id(path: &Path) -> io::Result<(u64, u64)> {
    let meta = fs::metadata(path)?;
    Ok((meta.dev(), meta.ino()))
}

fn contains(parent: &Path, child: &Path) -> io::Result<bool> {
    let key = id(parent)?;
    // A firmlink's lexical ancestry can end at the system root without visiting
    // the root of the Data volume that actually contains the child.
    if id(&mounted_volume(child)?.info.mount_point)? == key {
        return Ok(true);
    }
    for part in child.ancestors() {
        if id(part)? == key {
            return Ok(true);
        }
    }
    Ok(false)
}

fn overlaps(path: &Path, other: &Path) -> io::Result<bool> {
    Ok(path.starts_with(other)
        || other.starts_with(path)
        || contains(path, other)?
        || contains(other, path)?)
}

fn identity(path: &Path, volume: &MountedVolume) -> io::Result<Option<[u8; 16]>> {
    if !volume.info.local {
        return Ok(None);
    }
    Ok(volume_uuid(path, libc::FSOPT_NOFOLLOW)?.filter(|uuid| *uuid != [0; 16]))
}

fn directory(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let entry = RealFs.stat(path)?;
    if entry.is_hidden() || entry.is_cloud_placeholder() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(meta)
}

impl Root {
    /// Bind a user-selected directory outside the home index. Worker only.
    pub fn select(path: &Path, home: &Path, selected: &[Self]) -> io::Result<Self> {
        validate_local_path(path)?;
        let media = MediaFolders::for_home(home)?;
        if media.excludes_root(path)? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let path = canonical(path)?;
        if media.excludes_root(&path)? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        for existing in selected {
            match overlaps(&path, &existing.path) {
                Ok(false) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                _ => return Err(io::ErrorKind::AlreadyExists.into()),
            }
        }
        let meta = directory(&path)?;
        let volume = mounted_volume(&path)?;
        if volume.info.mount_point.to_str().is_none() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let uuid = identity(&path, &volume)?;
        let created = meta
            .created()
            .ok()
            .filter(|time| *time >= std::time::UNIX_EPOCH);
        let session = if uuid.is_none() || created.is_none() || meta.ino() == 0 {
            Some(Session::open(&path)?)
        } else {
            None
        };
        let root = Self {
            path,
            mount: volume.info.mount_point,
            uuid,
            inode: meta.ino(),
            created,
            session,
            excluded: Vec::new(),
        };
        root.verify(home)?;
        Ok(root)
    }

    /// Exercise session-only selection even on a fixture volume with a persistent UUID.
    #[cfg(feature = "test-support")]
    pub fn session_fixture(path: &Path, home: &Path) -> io::Result<Self> {
        let mut root = Self::select(path, home, &[])?;
        root.created = None;
        root.session = Some(Session::open(&root.path)?);
        root.verify(home)?;
        Ok(root)
    }

    /// Check the current mount, directory identity and home boundary. Worker only.
    pub fn verify(&self, home: &Path) -> io::Result<MountedVolume> {
        Ok(self.verify_scope(home)?.0)
    }

    /// Bind a walk to both the selected volume and the current media-folder identities.
    pub fn verify_scope(&self, home: &Path) -> io::Result<(MountedVolume, MediaFolders)> {
        let media = MediaFolders::for_home(home)?;
        if media.excludes_root(&self.path)?
            || canonical(&self.path)? != self.path
            || overlaps(&self.path, &canonical(home)?)?
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok((self.current_mount()?, media))
    }

    fn current_mount(&self) -> io::Result<MountedVolume> {
        let volume = mounted_volume(&self.path)?;
        let meta = directory(&self.path)?;
        let valid = if let Some(session) = &self.session {
            let original = session.0.metadata()?;
            original.dev() == meta.dev() && original.ino() == meta.ino() && original.nlink() > 0
        } else {
            self.uuid.is_some() && self.created.is_some() && self.inode != 0
        };
        if !valid
            || self.mount != volume.info.mount_point
            || self.uuid != identity(&self.path, &volume)?
            || self.inode != meta.ino()
            || self
                .created
                .is_some_and(|time| meta.created().ok() != Some(time))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(volume)
    }

    /// Validate a descendant before descending or accepting a change. Worker only.
    pub fn permits(&self, path: &Path, expected: &MountedVolume) -> io::Result<bool> {
        Ok(self.listing_identity(path, expected)?.is_some())
    }

    /// Check scope and volume before and after acquiring an iterator from a path-based Fs.
    pub fn listing_identity(
        &self,
        path: &Path,
        expected: &MountedVolume,
    ) -> io::Result<Option<ListingIdentity>> {
        if !path.starts_with(&self.path)
            || canonical(path)? != path
            || self.current_mount()? != *expected
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if path != self.path && mounted_volume(path)? != *expected {
            return Ok(None);
        }
        let meta = directory(path)?;
        Ok(Some(ListingIdentity {
            device: meta.dev(),
            inode: meta.ino(),
            change_time: (meta.ctime(), meta.ctime_nsec()),
        }))
    }

    /// Canonicalize an exclusion within this root on its own volume. Worker only.
    pub fn exclusion(&self, path: &Path, home: &Path) -> io::Result<PathBuf> {
        let (volume, media) = self.verify_scope(home)?;
        validate_local_path(path)?;
        if media.inside(path)? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let path = canonical(path)?;
        if path == self.path || media.inside(&path)? || !self.permits(&path, &volume)? {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(path)
    }

    /// Cached dependencies for immediate revocation, including new mounts below the root.
    /// APFS firmlinks can spell the containing mount differently from the selected path.
    pub fn topology(&self, mounts: &MountSnapshot) -> Option<Vec<MountedVolume>> {
        mounts.mounted_root(&self.mount)?;
        Some(
            mounts
                .volumes
                .as_ref()?
                .iter()
                .filter(|volume| {
                    let point = &volume.info.mount_point;
                    point == &self.mount
                        || point.starts_with(&self.path)
                        || self.path.starts_with(point)
                })
                .cloned()
                .collect(),
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn intermediate_media_link_rejects_a_saved_root_before_resolving_a_missing_child() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let parent = temp.path().join("ordinary");
        fs::create_dir_all(home.join("Music")).unwrap();
        fs::create_dir_all(parent.join("child")).unwrap();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&parent, &alias).unwrap();
        let saved = Root::select(&alias.join("child"), &home, &[]).unwrap();
        fs::rename(&parent, temp.path().join("old")).unwrap();
        std::os::unix::fs::symlink(home.join("Music"), &parent).unwrap();
        assert_eq!(
            saved.verify_scope(&home).err().unwrap().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            Root::select(&alias.join("child"), &home, &[])
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn media_libraries_and_their_children_are_not_external_index_roots() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let hidden = temp.path().join(".hidden");
        fs::create_dir(&hidden).unwrap();
        assert!(Root::select(&hidden, &home, &[]).is_err());
        for name in [
            "Photos.photoslibrary",
            "Music.musiclibrary",
            "Tool.app",
            "Other.BUNDLE",
        ] {
            let library = temp.path().join(name);
            let child = library.join("child");
            std::fs::create_dir_all(&child).unwrap();
            // Launch Services registrations vary by host. kHasBundle makes this an actual
            // native package instead of assuming that the extension identifies one.
            assert!(
                std::process::Command::new("/usr/bin/xattr")
                    .args([
                        "-wx",
                        "com.apple.FinderInfo",
                        "0000000000000000200000000000000000000000000000000000000000000000",
                    ])
                    .arg(&library)
                    .status()
                    .unwrap()
                    .success(),
                "mark owned {name} fixture as a native package"
            );
            assert!(
                arke_core::fs::macos::index_package(&library).unwrap(),
                "native package fixture: {name}"
            );
            assert!(
                Root::select(&library, &home, &[]).is_err(),
                "native package root: {name}"
            );
            assert!(
                Root::select(&child, &home, &[]).is_err(),
                "{name}: package child"
            );
        }
    }

    #[test]
    fn media_library_named_links_to_ordinary_directories_remain_selectable() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().join("home");
        let ordinary = fixture.path().join("ordinary");
        fs::create_dir(&home).unwrap();
        fs::create_dir_all(ordinary.join("child")).unwrap();
        for name in [
            "Alias.photoslibrary",
            "Alias.musiclibrary",
            "Alias.app",
            "Alias.bundle",
        ] {
            let alias = fixture.path().join(name);
            std::os::unix::fs::symlink(&ordinary, &alias).unwrap();
            assert_eq!(
                Root::select(&alias, &home, &[]).unwrap().path,
                ordinary.canonicalize().unwrap()
            );
            assert_eq!(
                Root::select(&alias.join("child"), &home, &[]).unwrap().path,
                ordinary.join("child").canonicalize().unwrap()
            );
        }
    }

    #[test]
    fn known_binding_through_hidden_and_ordinary_links_blocks_external_roots() {
        for (folder, alias) in [
            ("Music", ".alias"),
            ("Pictures", "alias"),
            ("Pictures", ".alias"),
            ("Music", "alias"),
        ] {
            let fixture = tempfile::tempdir().unwrap();
            let home = fixture.path().join("home");
            let target = fixture.path().join("visible");
            let sibling = fixture.path().join("sibling");
            fs::create_dir(&home).unwrap();
            fs::create_dir_all(target.join("child")).unwrap();
            fs::create_dir(&sibling).unwrap();
            let saved = Root::select(&target, &home, &[]).unwrap();
            std::os::unix::fs::symlink(&target, home.join(alias)).unwrap();
            std::os::unix::fs::symlink(alias, home.join(folder)).unwrap();
            assert!(Root::select(&target, &home, &[]).is_err());
            assert!(Root::select(&target.join("child"), &home, &[]).is_err());
            assert!(saved.verify_scope(&home).is_err());
            assert!(Root::select(&sibling, &home, &[]).is_ok());
        }
    }

    #[test]
    fn external_visibility_rejects_hidden_ancestors_on_selection_and_restore() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir(&home).unwrap();
        for name in ["private", "Volumes", "var", ".hidden"] {
            let parent = temp.path().join(name);
            let visible = parent.join("visible");
            let original = temp.path().join("original");
            fs::create_dir_all(original.join("visible")).unwrap();
            let mut saved = Root::select(&original.join("visible"), &home, &[]).unwrap();
            fs::rename(&original, &parent).unwrap();
            saved.path = visible.canonicalize().unwrap();
            if !name.starts_with('.') {
                saved.verify_scope(&home).unwrap();
            }
            if name == "private" || name == "var" {
                assert!(
                    std::process::Command::new("/usr/bin/chflags")
                        .arg("hidden")
                        .arg(&parent)
                        .status()
                        .unwrap()
                        .success()
                );
            } else if name == "Volumes" {
                assert!(
                    std::process::Command::new("/usr/bin/xattr")
                        .args([
                            "-wx",
                            "com.apple.FinderInfo",
                            "0000000000000000400000000000000000000000000000000000000000000000"
                        ])
                        .arg(&parent)
                        .status()
                        .unwrap()
                        .success()
                );
            }
            let alias = temp.path().join(format!("alias-{name}"));
            std::os::unix::fs::symlink(&parent, &alias).unwrap();
            assert!(Root::select(&visible, &home, &[]).is_err(), "{name}");
            assert!(Root::select(&alias.join("visible"), &home, &[]).is_err());
            assert!(saved.verify_scope(&home).is_err());
        }
    }

    #[test]
    fn external_visibility_allows_verified_native_aliases_and_an_authorized_fixture_parent() {
        let temp = tempfile::Builder::new()
            .prefix("owned-scope-")
            .tempdir_in("/private/tmp")
            .unwrap();
        let home = temp.path().join("home");
        fs::create_dir(&home).unwrap();
        let visible = temp.path().join("visible");
        fs::create_dir(&visible).unwrap();
        let alias = Path::new("/tmp").join(visible.strip_prefix("/private/tmp").unwrap());
        let root = Root::select(&alias, &home, &[]).unwrap();
        root.verify_scope(&home).unwrap();
        assert_eq!(root.path, visible);
    }

    #[test]
    fn rejects_alias_overlap_and_home_in_both_directions() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let home = base.join("home");
        let root = base.join("Case");
        fs::create_dir_all(home.join("private")).unwrap();
        fs::create_dir_all(root.join("child")).unwrap();
        std::os::unix::fs::symlink(&root, base.join("alias")).unwrap();
        let selected = [Root::select(&root, &home, &[]).unwrap()];
        for path in [
            base.to_owned(),
            home.clone(),
            home.join("private"),
            base.join("alias"),
            root.join("child"),
            PathBuf::from("smb://example.test/dir"),
        ] {
            assert!(Root::select(&path, &home, &selected).is_err());
        }
        let other = base.join("case");
        let distinct = fs::create_dir(&other).is_ok();
        assert_eq!(Root::select(&other, &home, &selected).is_ok(), distinct);
    }

    #[test]
    fn replacing_the_directory_on_the_same_volume_requires_reselection() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let target = temp.path().join("target");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&target).unwrap();
        let selected = Root::select(&target, &home, &[]).unwrap();
        selected.verify(&home).unwrap();
        fs::rename(&target, temp.path().join("old")).unwrap();
        fs::create_dir(&target).unwrap();
        assert!(selected.verify(&home).is_err());
    }
    #[test]
    fn rejects_a_changed_volume_uuid_even_with_matching_live_mount_and_directory() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let dir = temp.path().join("bound");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&dir).unwrap();
        let mut root = Root::select(&dir, &home, &[]).unwrap();
        let mut changed = root.uuid.unwrap_or_default();
        changed[0] ^= 1;
        root.uuid = Some(changed);
        assert!(root.verify(&home).is_err());
        root.uuid = None;
        let loaded: Root = serde_json::from_slice(&serde_json::to_vec(&root).unwrap()).unwrap();
        assert!(loaded.verify(&home).is_err());
    }

    #[test]
    fn non_utf8_selection_is_rejected_before_serialization() {
        use std::os::unix::ffi::OsStrExt as _;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        fs::create_dir(&home).unwrap();
        let name = std::ffi::OsStr::from_bytes(b"raw-\xff");
        let error = Root::select(&temp.path().join(name), &home, &[]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn data_firmlink_cannot_cover_the_home_via_a_different_spelling() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let data = Path::new("/System/Volumes/Data");
        let alias = data.join(home.strip_prefix("/").unwrap());
        if id(&alias).ok() == Some(id(&home).unwrap()) {
            assert!(Root::select(&alias, &home, &[]).is_err());
            assert!(Root::select(data, &home, &[]).is_err());
            assert!(Root::select(alias.parent().unwrap(), &home, &[]).is_err());
        }
    }
}
