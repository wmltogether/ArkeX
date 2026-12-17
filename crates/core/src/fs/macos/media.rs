//! Known user folders are searchable entries, not roots for automatic indexing.

use std::ffi::{CStr, OsStr};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};

use libc::sysdir_search_path_directory_t as Directory;
use libc::sysdir_search_path_domain_mask_t::SYSDIR_DOMAIN_MASK_USER;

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

type Probe<'a> = &'a dyn Fn(&Path) -> io::Result<fs::Metadata>;

fn identity(metadata: &fs::Metadata) -> Option<(u64, u64)> {
    metadata.is_dir().then(|| (metadata.dev(), metadata.ino()))
}

fn destination(path: &Path) -> io::Result<PathBuf> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    Ok(parent.join(fs::read_link(path)?))
}

impl Folder {
    fn locate(home: &Path, directory: Directory, probe: Probe<'_>) -> io::Result<Self> {
        let path = user_folder(home, directory)?;
        // Bind both entries without following either link. One can point into the other.
        let metadata = probe(&path);
        let target = match &metadata {
            Ok(entry) if entry.is_symlink() => destination(&path).ok(),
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
pub struct MediaFolders([Folder; 2]);

// Keep a single budget across nested links and their ancestor checks.
const LINK_LIMIT: u8 = 32;

impl MediaFolders {
    /// Resolve only the directory entries, never any children.
    pub fn for_home(home: &Path) -> io::Result<Self> {
        Self::locate(home, &|p| fs::symlink_metadata(p))
    }

    fn locate(home: &Path, probe: Probe<'_>) -> io::Result<Self> {
        let mut media = Self([
            Folder::locate(home, Directory::SYSDIR_DIRECTORY_PICTURES, probe)?,
            Folder::locate(home, Directory::SYSDIR_DIRECTORY_MUSIC, probe)?,
        ]);
        for i in 0..media.0.len() {
            let Some(target) = &media.0[i].target else {
                continue;
            };
            // A missing or unreadable destination retains its lexical protection.
            if let Ok(Some(metadata)) = media.resolve(target, probe, &mut { LINK_LIMIT }) {
                media.0[i].identity = identity(&metadata);
            }
        }
        Ok(media)
    }

    /// Check the entry itself after its ancestors have been admitted.
    pub fn stops(&self, path: &Path) -> io::Result<bool> {
        self.stops_with(path, &|p| fs::symlink_metadata(p), &mut { LINK_LIMIT })
    }

    fn stops_with(&self, path: &Path, probe: Probe<'_>, links: &mut u8) -> io::Result<bool> {
        if self
            .0
            .iter()
            .any(|f| path == f.path || f.target.as_deref() == Some(path))
        {
            return Ok(true);
        }
        let metadata = match probe(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        if metadata.is_symlink() {
            let target = destination(path)?;
            return Ok(self.resolve(&target, probe, links)?.is_none());
        }
        Ok(identity(&metadata).is_some_and(|id| self.0.iter().any(|f| f.identity == Some(id))))
    }

    // Classify every parent before probing the link destination itself. Canonicalizing
    // the whole path first would already have looked up any protected children.
    fn resolve(
        &self,
        path: &Path,
        probe: Probe<'_>,
        links: &mut u8,
    ) -> io::Result<Option<fs::Metadata>> {
        *links = links.checked_sub(1).ok_or(io::ErrorKind::InvalidData)?;
        if self.0.iter().any(|folder| path == folder.path)
            || self.inside_with(path, probe, links)?
            || super::media_library_package(path)?
        {
            return Ok(None);
        }
        let metadata = probe(path)?;
        if metadata.is_symlink() {
            return self.resolve(&destination(path)?, probe, links);
        }
        if identity(&metadata).is_some_and(|id| self.0.iter().any(|f| f.identity == Some(id))) {
            return Ok(None);
        }
        Ok(Some(metadata))
    }

    /// Check ancestors from the outside in, before touching the candidate itself.
    pub fn inside(&self, path: &Path) -> io::Result<bool> {
        self.inside_with(path, &|p| fs::symlink_metadata(p), &mut { LINK_LIMIT })
    }

    fn inside_with(&self, path: &Path, probe: Probe<'_>, links: &mut u8) -> io::Result<bool> {
        if self.0.iter().any(|f| {
            path != f.path && path.starts_with(&f.path)
                || f.target
                    .as_ref()
                    .is_some_and(|target| path != target && path.starts_with(target))
        }) {
            return Ok(true);
        }
        let parents: Vec<_> = path.ancestors().skip(1).collect();
        for parent in parents.into_iter().rev() {
            if self.stops_with(parent, probe, links)? || super::media_library_package(parent)? {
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
    fn intermediate_media_link_stops_before_any_descendant_probe() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path();
        let music = home.join("Music");
        fs::create_dir_all(music.join("child")).unwrap();
        let alias = home.join("alias");
        symlink("Music", &alias).unwrap();
        let media = MediaFolders::for_home(home).unwrap();
        let probe = |path: &Path| {
            assert_ne!(path, alias.join("child"));
            assert_ne!(path, music.join("child"));
            fs::symlink_metadata(path)
        };
        assert!(
            media
                .inside_with(&alias.join("child/note"), &probe, &mut { LINK_LIMIT })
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
        let media = MediaFolders::locate(home, &|path| {
            assert_ne!(path, child);
            fs::symlink_metadata(path)
        })
        .unwrap();
        assert!(media.0[1].identity.is_none());
        assert!(media.inside(&child).unwrap());
    }
}
