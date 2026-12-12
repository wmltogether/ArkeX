pub(crate) use super::super::unported::sys::*;
pub(crate) use super::drag::{drop_allows, show_drop_effect};
pub(crate) use arke_core::fs::available_space as free_space;
pub(crate) use arke_platform::macos::volumes::watch_drives;

pub(crate) use arke_indexd::macos::client::ServiceJournal as SearchServiceJournal;

pub(crate) fn search_service_installed() -> bool {
    arke_indexd::macos::client::running()
}

/// Takes a nonblocking snapshot of the kernel's mount table on a background worker.
pub(crate) fn mount_points() -> Vec<std::path::PathBuf> {
    match arke_platform::macos::volumes::mount_points() {
        Ok(points) => points,
        Err(error) => {
            log::warn!("macOS mount table unavailable ({:?})", error.kind());
            Vec::new()
        }
    }
}
