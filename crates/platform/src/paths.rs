// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! ArkeX profile paths. Windows uses AppData or a portable directory beside the executable.
//! macOS stores settings in Application Support and rebuildable files in Caches.
//! Linux separates XDG configuration, machine-local state and rebuildable caches.
//!
//! Profile roots are read on each call. Portable installation is Windows-only; its roaming,
//! local and cache files all stay in the existing `arkex-data` folder.

use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::sync::OnceLock;

/// The folder name under each root.
pub const APP_DIR: &str = "ArkeX";

/// The active user's home directory, when available.
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::home_dir().filter(|home| home.is_absolute())
    }
}

/// The user's home folder, or the file system root when it is unavailable.
pub fn home() -> PathBuf {
    home_dir().unwrap_or_else(|| PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" }))
}

/// `%APPDATA%` itself (the roaming profile), for what lives outside Arke's folder, like the
/// Start menu shortcuts.
#[cfg(windows)]
pub fn roaming_root() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

/// `%LOCALAPPDATA%` itself, for what lives outside Arke's folder, like other programs'
/// install folders.
#[cfg(windows)]
pub(crate) fn local_root() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

#[cfg(target_os = "macos")]
pub use crate::macos::application_support as roaming_root;
#[cfg(target_os = "macos")]
use crate::macos::caches as local_root;

/// The Linux configuration root, from XDG or the user's home.
#[cfg(target_os = "linux")]
pub fn roaming_root() -> Option<PathBuf> {
    xdg_root(std::env::var_os("XDG_CONFIG_HOME"), home_dir(), ".config")
}

#[cfg(target_os = "linux")]
pub(crate) fn local_root() -> Option<PathBuf> {
    xdg_root(
        std::env::var_os("XDG_STATE_HOME"),
        home_dir(),
        ".local/state",
    )
}

/// Rebuildable files keep their existing location on macOS and Windows.
fn cache_root() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        xdg_root(std::env::var_os("XDG_CACHE_HOME"), home_dir(), ".cache")
    }
    #[cfg(not(target_os = "linux"))]
    {
        local_root()
    }
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn xdg_root(
    value: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
    default: &str,
) -> Option<PathBuf> {
    value
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            home.filter(|home| home.is_absolute())
                .map(|home| home.join(default))
        })
}

/// No profile directory policy is defined for this target.
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub fn roaming_root() -> Option<PathBuf> {
    None
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub(crate) fn local_root() -> Option<PathBuf> {
    None
}

/// This program's exe, for starting it again or naming it to the system: where it is now, when it
/// was renamed or moved on its drive while it runs (Windows, `windows/own_exe.rs`), else the path
/// it was started from. Elsewhere the system follows the move itself.
///
/// # Errors
/// As `std::env::current_exe`.
pub fn own_exe() -> std::io::Result<PathBuf> {
    #[cfg(windows)]
    {
        crate::windows::own_exe::path()
    }
    #[cfg(not(windows))]
    {
        std::env::current_exe()
    }
}

/// The folder next to `arkex.exe` that holds everything in portable mode.
#[cfg(windows)]
pub const PORTABLE_DATA_DIR: &str = "arkex-data";

/// Names of the marker file that turns portable mode on without an `arkex-data` folder (the second for
/// a file Explorer shows without its extension).
#[cfg(windows)]
const PORTABLE_MARKERS: [&str; 2] = ["portable", "portable.txt"];

/// The `arkex-data` folder next to `arkex.exe` when this copy is portable, `None` otherwise. Found on
/// the first call.
#[cfg(windows)]
pub fn portable_dir() -> Option<&'static Path> {
    static PORTABLE: OnceLock<Option<PathBuf>> = OnceLock::new();
    PORTABLE
        .get_or_init(|| {
            let exe = std::env::current_exe().ok()?;
            detect_portable(exe.parent()?)
        })
        .as_deref()
}

/// Portable installation is a Windows feature.
#[cfg(not(windows))]
pub fn portable_dir() -> Option<&'static Path> {
    None
}

/// Whether this copy of Arke keeps its files next to its exe.
pub fn is_portable() -> bool {
    portable_dir().is_some()
}

/// `exe_dir\arkex-data` when `exe_dir` has an `arkex-data` folder or a `portable` marker file.
#[cfg(windows)]
pub fn detect_portable(exe_dir: &Path) -> Option<PathBuf> {
    let data = exe_dir.join(PORTABLE_DATA_DIR);
    let marked = data.is_dir() || PORTABLE_MARKERS.iter().any(|m| exe_dir.join(m).is_file());
    marked.then_some(data)
}

/// The application directory for user preferences and durable data.
pub(crate) fn roaming_dir() -> Option<PathBuf> {
    roaming_dir_in(portable_dir())
}

/// The application directory for machine-local state.
pub fn local_dir() -> Option<PathBuf> {
    local_dir_in(portable_dir())
}

/// Every folder Arke keeps its own files in (roaming, local, cache; one `data` folder when
/// portable), each once: what Arke writes there while it runs is left out of the search index.
pub fn own_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in [roaming_dir(), local_dir(), cache_dir()]
        .into_iter()
        .flatten()
    {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// The application directory for rebuildable files.
fn cache_dir() -> Option<PathBuf> {
    cache_dir_in(portable_dir())
}

fn cache_dir_in(portable: Option<&Path>) -> Option<PathBuf> {
    match portable {
        Some(data) => Some(data.to_path_buf()),
        None => cache_root().map(|root| root.join(APP_DIR)),
    }
}

fn roaming_dir_in(portable: Option<&Path>) -> Option<PathBuf> {
    match portable {
        Some(data) => Some(data.to_path_buf()),
        None => roaming_root().map(|root| root.join(APP_DIR)),
    }
}

fn local_dir_in(portable: Option<&Path>) -> Option<PathBuf> {
    match portable {
        Some(data) => Some(data.to_path_buf()),
        None => local_root().map(|root| root.join(APP_DIR)),
    }
}

/// A file next to the settings.
pub fn roaming_file(name: &str) -> Option<PathBuf> {
    roaming_dir().map(|dir| dir.join(name))
}

/// A file in the local application directory.
pub(crate) fn local_file(name: &str) -> Option<PathBuf> {
    local_dir().map(|dir| dir.join(name))
}

/// A file in the cache directory.
fn cache_file(name: &str) -> Option<PathBuf> {
    cache_dir().map(|dir| dir.join(name))
}

/// The user's settings file.
pub fn settings_file() -> Option<PathBuf> {
    roaming_file("settings.json")
}

/// The SFTP host keys the user trusted.
pub fn known_hosts_file() -> Option<PathBuf> {
    roaming_file("known_hosts")
}

/// The application log.
pub fn log_file() -> Option<PathBuf> {
    local_file("arke.log")
}

/// The cache path for a persisted local search index.
pub fn index_cache_file() -> Option<PathBuf> {
    cache_file("index.bin")
}

/// `%LOCALAPPDATA%\ArkeX\menu-icons.bin`: the pinned menu commands' pictures.
pub fn menu_icons_file() -> Option<PathBuf> {
    cache_file("menu-icons.bin")
}

/// `menu-learned.json` in the cache folder: what the menu hosts learned of this PC's menus.
pub fn menu_learned_file() -> Option<PathBuf> {
    cache_file("menu-learned.json")
}

/// `menu-rows.json` in the cache folder: what other programs' items in the context menu were last.
pub fn menu_rows_file() -> Option<PathBuf> {
    cache_file("menu-rows.json")
}

/// `menu-warm` in the cache folder: the empty files a menu host warms up with, there only while it
/// does.
pub fn menu_warm_dir() -> Option<PathBuf> {
    cache_file("menu-warm")
}

/// `thumbs` in the cache folder: the thumbnail disk cache.
pub fn thumbs_dir() -> Option<PathBuf> {
    cache_file("thumbs")
}

/// `%LOCALAPPDATA%\ArkeX\updates`: downloaded updates.
pub fn updates_dir() -> Option<PathBuf> {
    cache_file("updates")
}

/// `%LOCALAPPDATA%\ArkeX\bin-usage`: the recycle bin usage records.
#[cfg(any(windows, test))]
pub(crate) fn bin_usage_dir() -> Option<PathBuf> {
    local_file("bin-usage")
}

/// `%TEMP%\ArkeX\remote`: where remote files are downloaded to. Always has a value (the temp
/// folder falls back to the Windows folder).
pub fn remote_cache_dir() -> PathBuf {
    std::env::temp_dir().join(APP_DIR).join("remote")
}

/// Owned materialized resources from bundled extension documents.
pub fn extension_cache_dir() -> PathBuf {
    cache_file("extensions")
        .unwrap_or_else(|| std::env::temp_dir().join(APP_DIR).join("extensions"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The files sit under the right root, with the names other code and the uninstaller know.
    /// Nothing is written, and the assertions hold for any value of the variables, so no test
    /// changes the process's environment.
    #[test]
    fn files_sit_under_their_roots() {
        if let Some(dir) = roaming_dir() {
            assert_eq!(dir.file_name().and_then(|n| n.to_str()), Some(APP_DIR));
            assert_eq!(settings_file(), Some(dir.join("settings.json")));
            assert_eq!(known_hosts_file(), Some(dir.join("known_hosts")));
            assert_eq!(roaming_file("shelf.json"), Some(dir.join("shelf.json")));
        } else {
            assert_eq!(settings_file(), None);
        }
        if let Some(dir) = local_dir() {
            assert_eq!(log_file(), Some(dir.join("arke.log")));
            assert_eq!(bin_usage_dir(), Some(dir.join("bin-usage")));
        } else {
            assert_eq!(log_file(), None);
        }
        if let Some(dir) = cache_dir() {
            assert_eq!(
                dir.file_name().and_then(|name| name.to_str()),
                Some(APP_DIR)
            );
            assert_eq!(index_cache_file(), Some(dir.join("index.bin")));
            assert_eq!(menu_icons_file(), Some(dir.join("menu-icons.bin")));
            assert_eq!(menu_learned_file(), Some(dir.join("menu-learned.json")));
            assert_eq!(menu_rows_file(), Some(dir.join("menu-rows.json")));
            assert_eq!(menu_warm_dir(), Some(dir.join("menu-warm")));
            assert_eq!(thumbs_dir(), Some(dir.join("thumbs")));
            assert_eq!(updates_dir(), Some(dir.join("updates")));
        } else {
            assert_eq!(index_cache_file(), None);
        }
        if cfg!(any(windows, target_os = "macos")) {
            assert_eq!(cache_dir(), local_dir());
        }
    }

    /// Portable mode is an `arkex-data` folder or a marker file next to the exe; nothing is created.
    #[cfg(windows)]
    #[test]
    fn portable_is_a_data_folder_or_a_marker_next_to_the_exe() {
        let exe_dir = tempfile::tempdir().unwrap();
        let dir = exe_dir.path();
        std::fs::create_dir(dir.join("data")).unwrap();
        assert_eq!(
            detect_portable(dir),
            None,
            "the upstream portable directory"
        );
        // A marker file turns it on without the folder, which is not made here.
        std::fs::write(dir.join("portable"), "").unwrap();
        assert_eq!(detect_portable(dir), Some(dir.join("arkex-data")));
        assert!(!dir.join("arkex-data").exists());
        std::fs::remove_file(dir.join("portable")).unwrap();
        std::fs::write(dir.join("portable.txt"), "").unwrap();
        assert_eq!(detect_portable(dir), Some(dir.join("arkex-data")));
        std::fs::remove_file(dir.join("portable.txt")).unwrap();
        // So does the folder; a file named like it does not.
        std::fs::create_dir(dir.join("arkex-data")).unwrap();
        assert_eq!(detect_portable(dir), Some(dir.join("arkex-data")));
        // A folder named like the marker is not the marker file.
        let other = tempfile::tempdir().unwrap();
        std::fs::create_dir(other.path().join("portable")).unwrap();
        assert_eq!(detect_portable(other.path()), None);
    }

    /// Both roots become the one `arkex-data` folder, whatever the variables say.
    #[cfg(windows)]
    #[test]
    fn portable_replaces_both_roots() {
        let data = Path::new(r"D:\tool\arkex-data");
        assert_eq!(roaming_dir_in(Some(data)), Some(data.to_path_buf()));
        assert_eq!(local_dir_in(Some(data)), Some(data.to_path_buf()));
        assert_eq!(cache_dir_in(Some(data)), Some(data.to_path_buf()));
        assert_eq!(
            roaming_dir_in(None),
            roaming_root().map(|r| r.join(APP_DIR))
        );
        assert_eq!(local_dir_in(None), local_root().map(|r| r.join(APP_DIR)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_uses_the_user_library() {
        let library = std::env::home_dir().unwrap().join("Library");
        assert_eq!(portable_dir(), None);
        assert_eq!(
            settings_file(),
            Some(library.join("Application Support/ArkeX/settings.json"))
        );
        assert_eq!(local_dir(), Some(library.join("Caches/ArkeX")));
        assert_eq!(cache_dir(), Some(library.join("Caches/ArkeX")));
        assert_eq!(
            index_cache_file(),
            Some(library.join("Caches/ArkeX/index.bin"))
        );
        assert_eq!(log_file(), Some(library.join("Caches/ArkeX/arke.log")));
        assert_eq!(home(), library.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn xdg_roots_ignore_empty_and_relative_overrides() {
        let home = Some(PathBuf::from("/home/test"));
        for value in [None, Some("".into()), Some("relative".into())] {
            assert_eq!(
                xdg_root(value, home.clone(), ".config"),
                Some(PathBuf::from("/home/test/.config"))
            );
        }
        assert_eq!(
            xdg_root(Some("/vol/cache".into()), home, ".cache"),
            Some(PathBuf::from("/vol/cache"))
        );
        assert_eq!(xdg_root(None, None, ".cache"), None);
        assert_eq!(
            xdg_root(None, Some(PathBuf::from("relative")), ".cache"),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_state_and_caches_use_separate_roots() {
        let state = xdg_root(
            std::env::var_os("XDG_STATE_HOME"),
            home_dir(),
            ".local/state",
        );
        let state = state.map(|dir| dir.join(APP_DIR));
        let cache = xdg_root(std::env::var_os("XDG_CACHE_HOME"), home_dir(), ".cache")
            .map(|dir| dir.join(APP_DIR));
        assert_eq!(local_dir(), state);
        assert_eq!(log_file(), state.map(|dir| dir.join("arke.log")));
        assert_eq!(cache_dir(), cache);
        assert_eq!(index_cache_file(), cache.map(|dir| dir.join("index.bin")));
    }

    #[test]
    fn remote_downloads_go_to_the_temp_folder() {
        assert!(remote_cache_dir().ends_with(Path::new(APP_DIR).join("remote")));
    }
}
