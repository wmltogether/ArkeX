//! Native macOS filesystem names and home-index visibility policies.

pub(super) mod bulk;
mod home_index;

pub use home_index::{
    has_noindex_marker, has_noindex_suffix, home_index_contains_lexically, home_index_fs,
};

use std::path::Path;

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
