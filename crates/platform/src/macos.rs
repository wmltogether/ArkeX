//! Standard per-user locations for a macOS app bundle.

use std::path::PathBuf;

#[cfg(test)]
mod bulk_dir;
pub mod clipboard;
pub mod fileops;
pub mod http;
pub mod index_service;
mod launch;
pub mod permissions;
mod search;
pub mod volumes;

pub use index_service::{
    SearchServiceStatus, open_login_items_settings, search_service_status,
    set_search_service_enabled,
};
pub use launch::{
    associated_apps, default_application_name, open_file, open_terminal, open_web_url,
    open_with_application, set_default_application, show_in_finder,
};
pub use search::{home_index_fs, home_index_includes_path};
pub use volumes::{VolumeInfo, mount_points, volume_info, watch_drives};

/// Root for user settings and saved application state.
pub fn application_support() -> Option<PathBuf> {
    crate::paths::home_dir().map(|home| home.join("Library/Application Support"))
}

/// Root for files the application can rebuild.
pub(crate) fn caches() -> Option<PathBuf> {
    crate::paths::home_dir().map(|home| home.join("Library/Caches"))
}
