// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Standard per-user locations for a macOS app bundle.

use std::path::PathBuf;

pub mod bundles;
pub mod clipboard;
pub mod cloud;
pub mod disk_tools;
pub mod file_handoff;
pub mod fileops;
pub mod http;
pub mod icons;
pub mod images;
pub mod index_service;
mod iphone;
mod launch;
pub mod media;
pub(crate) mod memory;
pub mod network_mount;
pub mod open_files;
pub mod permissions;
pub mod portable;
pub mod preferences;
pub mod recent;
pub mod regional;
pub mod secrets;
pub mod system;
pub mod system_info;
pub mod system_report;
pub mod tag_mark;
pub mod ui_activity;
pub mod video;
pub mod volumes;

pub use index_service::{
    SearchServiceStatus, open_login_items_settings, search_service_status,
    set_search_service_enabled,
};
pub use launch::{
    OPEN_BATCH_MAX_FILES, associated_apps, default_application_name, default_application_path,
    is_application_bundle_path, local_file_url_path, open_batch_chunks, open_file, open_terminal,
    open_web_url, open_with_application, opens_archive_as_folder, opens_individually,
    opens_with_current_app, run_command, run_shell_script, set_default_application, show_in_finder,
};
pub use volumes::{VolumeInfo, mount_points, volume_info, watch_drives};

/// Root for user settings and saved application state.
pub fn application_support() -> Option<PathBuf> {
    crate::paths::home_dir().map(|home| home.join("Library/Application Support"))
}

/// Root for files the application can rebuild.
pub(crate) fn caches() -> Option<PathBuf> {
    crate::paths::home_dir().map(|home| home.join("Library/Caches"))
}

/// Whether a positive PID still exists. Unknown access failures preserve the process's files.
pub fn process_running(pid: u32) -> bool {
    let Some(pid) = libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 0) else {
        return false;
    };
    // SAFETY: a positive PID selects one process; signal zero sends no signal.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}
