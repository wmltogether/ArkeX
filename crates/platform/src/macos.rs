//! Standard per-user locations for a macOS app bundle.

use std::path::PathBuf;

#[cfg(test)]
mod bulk_dir;

/// Root for user settings and saved application state.
pub fn application_support() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join("Library/Application Support"))
}

/// Root for files the application can rebuild.
pub(crate) fn caches() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join("Library/Caches"))
}
