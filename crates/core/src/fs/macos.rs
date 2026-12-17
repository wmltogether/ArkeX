//! Native macOS filesystem names and home-index visibility policies.

pub(super) mod bulk;
mod home_index;
mod media;

pub use media::MediaFolders;

pub use home_index::{
    has_noindex_marker, has_noindex_suffix, home_index_contains_lexically, home_index_fs,
};

use std::path::Path;

/// A name can select a candidate, but only native package metadata identifies a container.
pub fn media_library_name(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        ext.eq_ignore_ascii_case("photoslibrary") || ext.eq_ignore_ascii_case("musiclibrary")
    })
}

/// Automatic indexers keep native media-library packages as leaves. Unknown package
/// metadata is not permission to probe the directory for children, including markers.
pub fn media_library_package(path: &Path) -> std::io::Result<bool> {
    if !media_library_name(path) {
        return Ok(false);
    }
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Ok(false);
    }
    if crate::Entry::from_metadata("", &meta, || path.to_path_buf()).is_cloud_placeholder() {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    crate::entry::macos::is_package(path).ok_or_else(|| std::io::ErrorKind::InvalidData.into())
}

/// Check outer candidates first so a nested name cannot cause a probe inside a library.
pub fn inside_media_library(path: &Path) -> std::io::Result<bool> {
    let candidates: Vec<_> = path
        .ancestors()
        .skip(1)
        .filter(|p| media_library_name(p))
        .collect();
    for parent in candidates.into_iter().rev() {
        if media_library_package(parent)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn listed_name(path: &Path) -> Option<String> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    // F_GETPATH reports the stored case. O_SYMLINK keeps the final link's own name,
    // including a dangling link, instead of reporting its target's name.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_EVTONLY | libc::O_SYMLINK)
        .open(path)
        .ok()?;
    let mut bytes = [0_u8; libc::MAXPATHLEN as usize];
    // SAFETY: the descriptor stays open and bytes has the MAXPATHLEN bytes F_GETPATH writes.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, bytes.as_mut_ptr()) } < 0 {
        return None;
    }
    let full = std::ffi::CStr::from_bytes_until_nul(&bytes).ok()?;
    let full = Path::new(std::ffi::OsStr::from_bytes(full.to_bytes()));
    let name = full.file_name()?;
    (path.file_name() != Some(name)).then(|| name.to_string_lossy().into_owned())
}
