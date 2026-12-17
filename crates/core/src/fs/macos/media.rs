//! Known user folders are searchable entries, not roots for automatic indexing.

use std::ffi::{CStr, OsStr};
use std::fs;
use std::io;
use std::os::macos::fs::MetadataExt as _;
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

// Path components omit a final slash or dot, but lstat would follow the
// final link with either spelling. Refuse both before native admission.
pub(super) fn ambiguous_request(path: &Path) -> bool {
    let raw = path.as_os_str().as_bytes();
    raw.len() > 1 && (raw.ends_with(b"/") || raw.ends_with(b"/."))
}

pub(super) fn hidden(path: &Path, metadata: &fs::Metadata) -> io::Result<bool> {
    Ok(path
        .file_name()
        .is_some_and(|name| name.as_bytes().starts_with(b"."))
        || metadata.st_flags() & libc::UF_HIDDEN != 0
        || crate::entry::macos::finder_hidden(path)?)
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
}

impl<'a> Resolution<'a> {
    fn walk(probe: Probe<'a>) -> Self {
        Self {
            probe,
            remaining: LINK_LIMIT,
            binding: false,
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
        Self::locate(home, &|p| fs::symlink_metadata(p))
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
    fn trusted_prefix(&self, found: &fs::Metadata) -> bool {
        self.home
            .ancestors()
            .chain(["/private", "/Volumes", "/tmp", "/var"].map(Path::new))
            .any(|prefix| {
                fs::symlink_metadata(prefix)
                    .is_ok_and(|m| m.dev() == found.dev() && m.ino() == found.ino())
            })
    }

    fn visible_metadata(&self, path: &Path, lookup: &Resolution<'_>) -> io::Result<fs::Metadata> {
        let metadata = (lookup.probe)(path)?;
        // A hidden link can bind Music to an otherwise visible folder. Inspect
        // the link itself while binding, but never enter a hidden directory.
        if self.home.starts_with(path) || (lookup.binding && metadata.is_symlink()) {
            return Ok(metadata);
        }
        if hidden(path, &metadata)? && !self.trusted_prefix(&metadata) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(metadata)
    }

    /// Validate chosen and restored external roots before canonicalization can
    /// resolve a child under a hidden or excluded parent.
    pub fn excludes_root(&self, path: &Path) -> io::Result<bool> {
        let normalized: PathBuf = path.components().collect();
        let mut lookup = Resolution::walk(&|p| fs::symlink_metadata(p));
        Ok(self.inside_with(&normalized, &mut lookup)?
            || self.stops_with(&normalized, &mut lookup)?
            || super::index_package(&normalized)?)
    }

    pub(super) fn listing_metadata(&self, path: &Path) -> io::Result<fs::Metadata> {
        self.visible_metadata(path, &Resolution::walk(&|p| fs::symlink_metadata(p)))
    }

    /// Check the entry itself after its ancestors have been admitted.
    pub fn stops(&self, path: &Path) -> io::Result<bool> {
        if ambiguous_request(path) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.stops_with(path, &mut Resolution::walk(&|p| fs::symlink_metadata(p)))
    }

    fn stops_with(&self, path: &Path, lookup: &mut Resolution<'_>) -> io::Result<bool> {
        if self
            .folders
            .iter()
            .any(|f| path == f.path || f.target.as_deref() == Some(path))
        {
            return Ok(true);
        }
        let metadata = match self.visible_metadata(path, lookup) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        if metadata.is_symlink() {
            let target = destination(path)?;
            return Ok(self.resolve(&target, lookup)?.is_none());
        }
        Ok(identity(&metadata)
            .is_some_and(|id| self.folders.iter().any(|f| f.identity == Some(id))))
    }

    // Classify every parent before probing the link destination itself. Canonicalizing
    // the whole path first would already have looked up any protected children.
    fn resolve(
        &self,
        path: &Path,
        lookup: &mut Resolution<'_>,
    ) -> io::Result<Option<fs::Metadata>> {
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
        if metadata.is_symlink() {
            return self.resolve(&destination(path)?, lookup);
        }
        if identity(&metadata).is_some_and(|id| self.folders.iter().any(|f| f.identity == Some(id)))
        {
            return Ok(None);
        }
        Ok(Some(metadata))
    }

    // Protected and unavailable targets remain links without a directory classification.
    pub(super) fn directory_link(&self, path: &Path) -> bool {
        self.directory_link_with(path, &|p| fs::symlink_metadata(p))
    }

    fn directory_link_with(&self, path: &Path, probe: Probe<'_>) -> bool {
        destination(path)
            .and_then(|target| self.resolve(&target, &mut Resolution::walk(probe)))
            .is_ok_and(|target| target.is_some_and(|metadata| metadata.is_dir()))
    }

    /// Check ancestors from the outside in, before touching the candidate itself.
    pub fn inside(&self, path: &Path) -> io::Result<bool> {
        if ambiguous_request(path) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.inside_with(path, &mut Resolution::walk(&|p| fs::symlink_metadata(p)))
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
    fn live_visibility_public_alias_checks_stop_before_hidden_child_metadata() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path();
        let child = home.join(".hidden/child");
        fs::create_dir_all(&child).unwrap();
        let alias = home.join("alias");
        symlink(&child, &alias).unwrap();
        let media = MediaFolders::for_home(home).unwrap();
        let probe = |p: &Path| {
            assert_ne!(p, child);
            fs::symlink_metadata(p)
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
                assert!(!media.directory_link_with(&link, &|p| {
                    assert_ne!(p, child);
                    assert_eq!(
                        p.as_os_str(),
                        p.components().collect::<PathBuf>().as_os_str()
                    );
                    fs::symlink_metadata(p)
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
        let media = MediaFolders::locate(home, &|path| {
            assert_ne!(path, child);
            fs::symlink_metadata(path)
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
        let probe = |path: &Path| {
            assert_ne!(path, alias.join("child"));
            assert_ne!(path, music.join("child"));
            fs::symlink_metadata(path)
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
        let media = MediaFolders::locate(home, &|path| {
            assert_ne!(path, child);
            fs::symlink_metadata(path)
        })
        .unwrap();
        assert!(media.folders[1].identity.is_none());
        assert!(media.inside(&child).unwrap());
    }
}
