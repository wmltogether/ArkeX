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

impl Folder {
    fn locate(home: &Path, directory: Directory) -> io::Result<Self> {
        let path = user_folder(home, directory)?;
        // Failure to resolve one protected entry must not disable unrelated roots.
        // Keep its native spelling and the link destination even if the target is offline.
        let target = path.canonicalize().ok().or_else(|| {
            let destination = fs::read_link(&path).ok()?;
            Some(path.parent()?.join(destination))
        });
        let identity = fs::metadata(&path)
            .ok()
            .filter(fs::Metadata::is_dir)
            .map(|meta| (meta.dev(), meta.ino()));
        Ok(Self {
            path,
            target,
            identity,
        })
    }
}

/// Worker-local native Pictures and Music boundaries, including redirected targets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaFolders([Folder; 2]);

impl MediaFolders {
    /// Resolve only the directory entries, never any children.
    pub fn for_home(home: &Path) -> io::Result<Self> {
        Ok(Self([
            Folder::locate(home, Directory::SYSDIR_DIRECTORY_PICTURES)?,
            Folder::locate(home, Directory::SYSDIR_DIRECTORY_MUSIC)?,
        ]))
    }

    /// Check the entry itself. Device and inode also cover case aliases and firmlinks.
    pub fn stops(&self, path: &Path) -> io::Result<bool> {
        if self
            .0
            .iter()
            .any(|f| path == f.path || f.target.as_deref() == Some(path))
        {
            return Ok(true);
        }
        if self.0.iter().all(|f| f.identity.is_none()) {
            return Ok(false);
        }
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        Ok(metadata.is_dir()
            && self
                .0
                .iter()
                .any(|f| f.identity == Some((metadata.dev(), metadata.ino()))))
    }

    /// Check ancestors from the outside in, before touching the candidate itself.
    pub fn inside(&self, path: &Path) -> io::Result<bool> {
        if self.0.iter().any(|f| {
            path != f.path && path.starts_with(&f.path)
                || f.target
                    .as_ref()
                    .is_some_and(|target| path != target && path.starts_with(target))
        }) {
            return Ok(true);
        }
        if self.0.iter().all(|f| f.identity.is_none()) {
            return super::inside_media_library(path);
        }
        let parents: Vec<_> = path.ancestors().skip(1).collect();
        for parent in parents.into_iter().rev() {
            if self.stops(parent)? || super::media_library_package(parent)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
