// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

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
pub(crate) use arke_platform::macos::icons::registered_type_name;
pub(crate) use arke_platform::macos::open_files::cache::{CacheEntry, prune_remote_cache};
pub(crate) use arke_platform::macos::open_files::{is_being_written, written_among};
pub(crate) use arke_platform::macos::portable::Devices as SystemPortable;
pub(crate) use arke_platform::macos::process_running;
pub(crate) use arke_platform::macos::regional::{
    system_display_locale, ui_locale, user_locale_name,
};
pub(crate) use arke_platform::macos::secrets::Keychain as SystemSecrets;
pub(crate) use arke_platform::macos::system::{
    available_memory, background_work_ok, lower_io_priority, memory_use, os_version,
    resource_counts,
};
pub(crate) use arke_platform::macos::system_report::display as report_display;
pub(crate) use arke_platform::macos::ui_activity::Registration as UiActivityGuard;
pub(crate) use arke_platform::macos::volumes::{VolumeInfo as MountReport, watch_drives};

pub(crate) use arke_indexd::macos::client::ServiceJournal as SearchServiceJournal;

pub(crate) fn report_mounts() -> Option<Vec<MountReport>> {
    arke_platform::macos::volumes::cached_mounts().report_mounts()
}

pub(crate) fn observe_ui_activity() -> Option<UiActivityGuard> {
    arke_platform::macos::ui_activity::observe(objc2::MainThreadMarker::new()?)
}

pub(crate) fn ui_activity() -> Option<crate::ui_stall::UiSample> {
    use crate::ui_stall::{UiSample, UiWork};
    let sample = arke_platform::macos::ui_activity::sample()?;
    Some(UiSample {
        now_ms: sample.now_ms,
        since_ms: sample.since_ms,
        busy: sample.busy.then_some(UiWork::Event("main run loop")),
        cpu_ms: sample.cpu_ms,
    })
}

pub(crate) fn note_ui_thread() {
    arke_platform::macos::ui_activity::note_main_thread();
}

pub(crate) fn wait_ui_busy(timeout: Option<std::time::Duration>) {
    arke_platform::macos::ui_activity::wait_for_busy(timeout);
}

/// One descriptor scan per pruning pass, deferred until the first stale candidate.
pub(crate) fn cache_file_use() -> impl Fn(&CacheEntry<'_>) -> Option<bool> {
    let files = std::cell::LazyCell::new(arke_platform::macos::open_files::OpenFiles::capture);
    move |item| item.cleanup_use(&files)
}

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

#[expect(
    clippy::unnecessary_wraps,
    reason = "matches cross-platform platform::sys::search_service_user signature"
)]
pub(crate) fn search_service_user() -> Option<String> {
    Some(arke_platform::macos::system::current_uid().to_string())
}

pub(crate) fn search_service_installed() -> bool {
    use arke_platform::macos::{SearchServiceStatus, search_service_status};
    matches!(
        search_service_status(),
        Ok(SearchServiceStatus::Enabled | SearchServiceStatus::RequiresApproval)
    )
}

/// Whether the mounted filesystem holding `root` has a seek/round-trip penalty: `Some(true)` for
/// rotational disks and network mounts, `Some(false)` for confirmed solid-state or virtual mounts,
/// and `None` when unknown. Background thread.
pub(crate) fn drive_seek_penalty(root: &std::path::Path) -> Option<bool> {
    debug_assert!(
        !arke_core::fs::is_ui_thread(),
        "drive_seek_penalty must not run on the UI thread"
    );
    arke_platform::macos::volumes::drive_seek_penalty(root)
}

/// Whether the mounted filesystem holding `root` has a known seek/round-trip penalty (rotational
/// disk or network mount). Background thread.
pub(crate) fn drive_seeks(root: &std::path::Path) -> bool {
    drive_seek_penalty(root) == Some(true)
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

/// Brings an already-running auxiliary extension host process to the front.
pub(crate) fn activate_host_process(pid: u32) {
    use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};
    if let Some(application) =
        NSRunningApplication::runningApplicationWithProcessIdentifier(pid.cast_signed())
    {
        application.activateWithOptions(NSApplicationActivationOptions::empty());
    }
}

/// Default directory name inside the user's home folder for a known folder on macOS.
pub(crate) const fn default_known_folder_name(
    kind: crate::shell::KnownFolder,
) -> Option<&'static str> {
    use crate::shell::KnownFolder;
    match kind {
        KnownFolder::Profile => None,
        KnownFolder::Desktop => Some("Desktop"),
        KnownFolder::Downloads => Some("Downloads"),
        KnownFolder::Documents => Some("Documents"),
        KnownFolder::Pictures => Some("Pictures"),
        KnownFolder::Music => Some("Music"),
        KnownFolder::Videos => Some("Movies"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_type_names_reach_the_background_lookup_and_respect_language_changes() {
        use arke_core::{Entry, EntryKind, format};
        let entry = Entry::new("document.pdf", EntryKind::File, 1, None, 0);
        let native = registered_type_name("pdf").expect("declared type");
        assert!(!native.trim().is_empty());
        for invalid in ["", ".pdf", "a/b", "a\\b", "a\0b", "arke-unknown-0314789"] {
            assert!(registered_type_name(invalid).is_none());
        }
        rust_i18n::set_locale("zh-CN");
        let translated = format::type_label(&entry);
        rust_i18n::set_locale("en");
        let fallback = format::type_label(&entry);
        let unknown = Entry::new("name.arke-unknown-0314789", EntryKind::File, 1, None, 0);
        let generic = format::type_label(&unknown);
        format::set_windows_language(Some("en"));
        let (tx, rx) = flume::bounded(1);
        format::start_type_names(registered_type_name, move || {
            let _ = tx.try_send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert_eq!(
            format::type_label(&entry),
            format::friendly_type_name("pdf", &native).unwrap_or(fallback)
        );
        assert_eq!(format::type_label(&unknown), generic);
        rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert_eq!(format::type_label(&unknown), generic);
        rust_i18n::set_locale("zh-CN");
        format::language_changed();
        assert_eq!(format::type_label(&entry), translated);
    }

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

    #[test]
    fn macos_default_known_folder_names_use_movies_for_videos() {
        use crate::shell::KnownFolder;
        assert_eq!(default_known_folder_name(KnownFolder::Profile), None);
        assert_eq!(
            default_known_folder_name(KnownFolder::Desktop),
            Some("Desktop")
        );
        assert_eq!(
            default_known_folder_name(KnownFolder::Downloads),
            Some("Downloads")
        );
        assert_eq!(
            default_known_folder_name(KnownFolder::Documents),
            Some("Documents")
        );
        assert_eq!(
            default_known_folder_name(KnownFolder::Pictures),
            Some("Pictures")
        );
        assert_eq!(default_known_folder_name(KnownFolder::Music), Some("Music"));
        assert_eq!(
            default_known_folder_name(KnownFolder::Videos),
            Some("Movies")
        );
    }
}

#[cfg(not(test))]
pub(crate) use super::video::run as run_video_host;
