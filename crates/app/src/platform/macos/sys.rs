pub(crate) use super::super::unported::sys::*;
pub(crate) use super::drag::{drop_allows, show_drop_effect};
pub(crate) use arke_core::fs::available_space as free_space;
pub(crate) use arke_platform::macos::process_running;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_probe_preserves_live_processes_and_rejects_invalid_or_reaped_pids() {
        assert!(process_running(std::process::id()));
        assert!(!process_running(0));
        assert!(!process_running(u32::MAX));
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!process_running(pid));
    }
}
