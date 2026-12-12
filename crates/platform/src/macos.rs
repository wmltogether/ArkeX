//! Standard per-user locations for a macOS app bundle.

use std::path::PathBuf;

#[cfg(test)]
mod bulk_dir;
pub mod clipboard;
pub mod fileops;
pub mod http;
mod launch;
pub mod permissions;
mod search;

pub use launch::{associated_apps, open_file, open_web_url, open_with_application, show_in_finder};
pub use search::{home_index_fs, home_index_includes_path};

/// Root for user settings and saved application state.
pub fn application_support() -> Option<PathBuf> {
    crate::paths::home_dir().map(|home| home.join("Library/Application Support"))
}

/// Root for files the application can rebuild.
pub(crate) fn caches() -> Option<PathBuf> {
    crate::paths::home_dir().map(|home| home.join("Library/Caches"))
}
