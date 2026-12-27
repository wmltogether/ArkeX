// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Native macOS filesystem names and home-index visibility policies.

pub(super) mod bulk;
mod home_index;
mod media;

pub use bulk::BufferedDirectory;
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

fn index_package_candidate(path: &Path) -> bool {
    media_library_name(path)
        || path.extension().is_some_and(|ext| {
            ext.eq_ignore_ascii_case("app") || ext.eq_ignore_ascii_case("bundle")
        })
}

/// Automatic indexers keep applications, bundles and native media libraries as leaves. Unknown package
/// metadata is not permission to probe the directory for children, including markers.
pub fn index_package(path: &Path) -> std::io::Result<bool> {
    if !index_package_candidate(path) {
        return Ok(false);
    }
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Ok(false);
    }
    if crate::Entry::from_metadata("", &meta, || path.to_path_buf()).is_cloud_placeholder() {
        return Ok(true);
    }
    Ok(crate::entry::macos::is_package(path).unwrap_or(true))
}

/// Check outer candidates first so a nested name cannot cause a probe inside a library.
pub fn inside_index_package(path: &Path) -> std::io::Result<bool> {
    let candidates: Vec<_> = path
        .ancestors()
        .skip(1)
        .filter(|p| index_package_candidate(p))
        .collect();
    for parent in candidates.into_iter().rev() {
        if index_package(parent)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn listed_name(path: &Path) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt as _;

    // F_GETPATH reports the stored case. O_SYMLINK keeps the final link's own name,
    // including a dangling link, instead of reporting its target's name.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_EVTONLY | libc::O_SYMLINK)
        .open(path)
        .ok()?;
    let full = descriptor_path(&file).ok()?;
    let name = full.file_name()?;
    (path.file_name() != Some(name)).then(|| name.to_string_lossy().into_owned())
}

fn descriptor_path(file: &std::fs::File) -> std::io::Result<std::path::PathBuf> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::ffi::OsStrExt as _;

    let mut bytes = [0_u8; libc::MAXPATHLEN as usize];
    // SAFETY: The descriptor stays open and F_GETPATH receives MAXPATHLEN writable bytes.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, bytes.as_mut_ptr()) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let full = std::ffi::CStr::from_bytes_until_nul(&bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let path = Path::new(std::ffi::OsStr::from_bytes(full.to_bytes()));
    if !path.is_absolute() {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(path.to_owned())
}

/// Darwin reports the mounted filesystem's filename comparison policy without probing children.
pub(super) fn folds_case(folder: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(path) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: The path is NUL-terminated and remains alive for this read-only capability query.
    unsafe { libc::pathconf(path.as_ptr(), libc::_PC_CASE_SENSITIVE) == 0 }
}
