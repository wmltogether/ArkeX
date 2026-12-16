pub(crate) use super::super::posix::clock;
pub(crate) use super::super::unported::sys::*;
pub(crate) use super::dock::{owns_foreground, set_dock_progress};
pub(crate) use super::drag::{drop_allows, show_drop_effect};
pub(crate) use super::preferences::{
    double_click_time, refresh_ui_settings, sync_ui_settings, system_accent,
};
pub(crate) use super::virtual_drop::{is_virtual_drop, take_virtual_drop};
pub(crate) use arke_core::fs::available_space as free_space;
pub(crate) use arke_platform::http::dav::webdav_transport;
pub(crate) use arke_platform::macos::open_files::{is_being_written, written_among};
pub(crate) use arke_platform::macos::portable::Mtp as SystemPortable;
pub(crate) use arke_platform::macos::process_running;
pub(crate) use arke_platform::macos::regional::{
    system_display_locale, ui_locale, user_locale_name,
};
pub(crate) use arke_platform::macos::secrets::Keychain as SystemSecrets;
pub(crate) use arke_platform::macos::system::{
    available_memory, background_work_ok, lower_io_priority, memory_use, os_version,
};
pub(crate) use arke_platform::macos::volumes::watch_drives;

pub(crate) use arke_indexd::macos::client::ServiceJournal as SearchServiceJournal;

/// Clears any Dock progress overlay before the application exits.
pub(crate) fn before_quit() {
    set_dock_progress(crate::platform::types::TaskbarProgress::Off);
}

/// Calls `handler` when a fatal signal is about to terminate the process, preserving macOS's
/// native `.ips` crash report afterward.
pub(crate) fn on_crash(handler: fn(&Crash<'_>)) {
    static HANDLER: std::sync::OnceLock<fn(&Crash<'_>)> = std::sync::OnceLock::new();
    fn report(code: u32, address: usize, module: &str) {
        if let Some(handler) = HANDLER.get() {
            handler(&Crash::new(code, address, module.to_owned()));
        }
    }
    let _ = HANDLER.set(handler);
    arke_platform::macos::system::on_crash(report);
}

pub(crate) fn search_service_installed() -> bool {
    use arke_platform::macos::{SearchServiceStatus, search_service_status};
    matches!(
        search_service_status(),
        Ok(SearchServiceStatus::Enabled | SearchServiceStatus::RequiresApproval)
    )
}

/// Whether the mounted filesystem holding `root` has a seek/round-trip penalty (rotational disk
/// or network mount). Background thread.
pub(crate) fn drive_seeks(root: &std::path::Path) -> bool {
    debug_assert!(
        !arke_core::fs::is_ui_thread(),
        "drive_seeks must not run on the UI thread"
    );
    arke_platform::macos::volumes::drive_seeks(root)
}

pub(crate) fn fixed_drive_roots() -> Vec<std::path::PathBuf> {
    arke_platform::macos::volumes::cached_mounts().fixed_drive_roots()
}

pub(crate) fn network_drive_roots() -> Vec<std::path::PathBuf> {
    arke_platform::macos::volumes::cached_mounts().network_drive_roots()
}

pub(crate) fn is_network_path(path: &std::path::Path) -> bool {
    arke_platform::macos::volumes::cached_mounts().is_network_path(path)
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

pub(crate) fn quit_resident_of(
    _exe: &std::path::Path,
    _timeout: std::time::Duration,
) -> crate::instance::Quit {
    crate::instance::Quit::Unsupported
}

pub(crate) fn set_recent_files_recording(enabled: bool) {
    arke_platform::macos::recent::set_recording_enabled(enabled);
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

    #[test]
    fn automatic_index_budget_uses_native_available_memory_and_honors_env_override() {
        arke_core::index::set_available_memory_reader(available_memory);
        let free = available_memory().expect("macOS available memory readable");
        assert!(free > 0);
        // SAFETY: nextest isolates each test in its own process.
        unsafe { std::env::remove_var("ARKE_INDEX_BUDGET_MB") };
        let auto = arke_core::index::build_budget(0);
        assert!(auto > 0, "automatic macOS budget should be positive");
        // SAFETY: nextest isolates each test in its own process.
        unsafe { std::env::set_var("ARKE_INDEX_BUDGET_MB", "3") };
        assert_eq!(arke_core::index::build_budget(0), 3 << 20);
        // SAFETY: nextest isolates each test in its own process.
        unsafe { std::env::remove_var("ARKE_INDEX_BUDGET_MB") };
    }
}

#[cfg(not(test))]
pub(crate) use super::video::run as run_video_host;
