//! ArkeX profile paths. Windows uses AppData or a portable directory beside the executable.
//! macOS stores settings in Application Support and rebuildable files in Caches.

use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::sync::OnceLock;

/// The folder name under each root.
pub const APP_DIR: &str = "ArkeX";

/// `%APPDATA%` itself (the roaming profile), for what lives outside Arke's folder, like the
/// Start menu shortcuts.
#[cfg(not(target_os = "macos"))]
pub fn roaming_root() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

/// `%LOCALAPPDATA%` itself, for what lives outside Arke's folder, like other programs'
/// install folders.
#[cfg(not(target_os = "macos"))]
pub(crate) fn local_root() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

#[cfg(target_os = "macos")]
pub use crate::macos::application_support as roaming_root;
#[cfg(target_os = "macos")]
use crate::macos::caches as local_root;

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

/// `%APPDATA%\ArkeX`, or the portable `arkex-data` folder.
pub(crate) fn roaming_dir() -> Option<PathBuf> {
    roaming_dir_in(portable_dir())
}

/// `%LOCALAPPDATA%\ArkeX`, or the portable `arkex-data` folder.
pub fn local_dir() -> Option<PathBuf> {
    local_dir_in(portable_dir())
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

/// `%APPDATA%\ArkeX\<name>`: a file next to the settings.
pub fn roaming_file(name: &str) -> Option<PathBuf> {
    roaming_dir().map(|dir| dir.join(name))
}

/// `%LOCALAPPDATA%\ArkeX\<name>`.
pub(crate) fn local_file(name: &str) -> Option<PathBuf> {
    local_dir().map(|dir| dir.join(name))
}

/// `%APPDATA%\ArkeX\settings.json`.
pub fn settings_file() -> Option<PathBuf> {
    roaming_file("settings.json")
}

/// `%APPDATA%\ArkeX\known_hosts`: the SFTP host keys the user trusted.
pub fn known_hosts_file() -> Option<PathBuf> {
    roaming_file("known_hosts")
}

/// `%LOCALAPPDATA%\ArkeX\arke.log`.
pub fn log_file() -> Option<PathBuf> {
    local_file("arke.log")
}

/// `%LOCALAPPDATA%\ArkeX\index.bin`: the search index kept between runs.
pub fn index_cache_file() -> Option<PathBuf> {
    local_file("index.bin")
}

/// `%LOCALAPPDATA%\ArkeX\menu-icons.bin`: the pinned menu commands' pictures.
pub fn menu_icons_file() -> Option<PathBuf> {
    local_file("menu-icons.bin")
}

/// `%LOCALAPPDATA%\ArkeX\thumbs`: the thumbnail disk cache.
pub fn thumbs_dir() -> Option<PathBuf> {
    local_file("thumbs")
}

/// `%LOCALAPPDATA%\ArkeX\updates`: downloaded updates.
pub fn updates_dir() -> Option<PathBuf> {
    local_file("updates")
}

/// `%LOCALAPPDATA%\ArkeX\bin-usage`: the recycle bin usage records.
pub(crate) fn bin_usage_dir() -> Option<PathBuf> {
    local_file("bin-usage")
}

/// `%TEMP%\ArkeX\remote`: where remote files are downloaded to. Always has a value (the temp
/// folder falls back to the Windows folder).
pub fn remote_cache_dir() -> PathBuf {
    std::env::temp_dir().join(APP_DIR).join("remote")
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
            assert_eq!(index_cache_file(), Some(dir.join("index.bin")));
            assert_eq!(menu_icons_file(), Some(dir.join("menu-icons.bin")));
            assert_eq!(thumbs_dir(), Some(dir.join("thumbs")));
            assert_eq!(updates_dir(), Some(dir.join("updates")));
            assert_eq!(bin_usage_dir(), Some(dir.join("bin-usage")));
        } else {
            assert_eq!(log_file(), None);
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
    }

    #[test]
    fn remote_downloads_go_to_the_temp_folder() {
        assert!(remote_cache_dir().ends_with(Path::new(APP_DIR).join("remote")));
    }
}
