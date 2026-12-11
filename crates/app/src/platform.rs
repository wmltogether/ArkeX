//! The platform layer: what the rest of Arke asks of the operating system, under names that don't
//! say which one.
//!
//! Three kinds of seams:
//! - [`crate::shell::Shell`], for everything tests replace with a fake (file operations, the shell
//!   menu, places, icons...). [`SystemShell`] is the real one.
//! - [`sys`], for system queries tests don't need to replace (the UI language, double-click time,
//!   drive roots...): plain functions, built once per operating system with the same signatures.
//! - Facades for the larger pieces shared code drives, with their neutral types and the
//!   functions re-exported per operating system the same way: [`takeover`] ("Open folders in
//!   Arke"), [`tray`] (the notification area icon), [`http`] (update checks and downloads) and
//!   [`context_menu`] (the system's menu, read in the menu host process).
//!
//! Where the code is: the operating system's own code lives in the arke-platform crate
//! (`crates/platform`), which never depends on the app: its neutral types ([`types`], [`error`],
//! [`menu_handler`], [`paths`]) and, per system, a module of its own (`arke_platform::windows`).
//! What stays here is the glue that needs the app: the `Shell` impl, the facades, and the parts
//! of each system that use settings, the instance protocol, remote places, translated text or
//! GPUI (`windows.rs` and `windows/`). What the crate needs of the app is passed in (the
//! User-Agent, translated labels, settings read on demand, GPUI's drag and drop hooks). The
//! user-facing text for the crate's errors and failures is in `shell.rs`.
//!
//! `SystemShell` selects the Windows, macOS, or unported implementation at compile time.
//! Windows-only modules such as the uninstaller call `crate::platform::windows` directly.
//! Facades use the stand-ins in `unported.rs` where a platform has no implementation.

// Read in the menu host (`shell_host.rs`), which only Windows has.
#[cfg(windows)]
pub(crate) mod context_menu;
pub(crate) mod hotkey;
pub(crate) mod http;
pub(crate) mod sys;
pub(crate) mod takeover;
pub(crate) mod tray;
// The neutral parts, from the arke-platform crate.
pub(crate) use arke_platform::{disc, error, menu_handler, paths, shell_new, types};
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use arke_platform::macos::open_file as open_local_file;
#[cfg(all(target_os = "macos", not(test)))]
pub(crate) use arke_platform::macos::open_web_url;
#[cfg(target_os = "macos")]
pub(crate) use arke_platform::macos::{home_index_fs, home_index_includes_path};
#[cfg(target_os = "macos")]
pub(crate) use macos::app_menu::{
    action_for_keystroke as app_menu_action_for_keystroke, bind_keys as bind_app_menu_keys,
    init as init_app_menu, refresh as refresh_app_menu,
};
#[cfg(target_os = "macos")]
pub(crate) use macos::drag::file_drag_payload;
#[cfg(target_os = "macos")]
pub(crate) use macos::finder_service::init as init_finder_service;
#[cfg(target_os = "macos")]
pub(crate) use macos::finder_shelf::{
    FinderShelfScopeError, available as finder_shelf_available,
    load_scopes_async as load_finder_shelf_scopes, prepare as prepare_finder_shelf,
    save_scopes_async as save_finder_shelf_scopes, start as start_finder_shelf,
};
#[cfg(target_os = "macos")]
pub(crate) use macos::material::{apply_window_material, has_liquid_glass};
#[cfg(target_os = "macos")]
pub(crate) use macos::picker::SaveRequest;
#[cfg(all(target_os = "macos", not(test)))]
pub(crate) use macos::picker::{application_request, pick_file, save_file};
#[cfg(target_os = "macos")]
pub(crate) use macos::update as macos_update;
#[cfg(target_os = "macos")]
pub(crate) use macos::{FileClipboardRevision, observe_clipboard};
#[cfg(not(windows))]
mod unported;
#[cfg(windows)]
pub(crate) mod windows;

/// The operating system's [`crate::shell::Shell`].
#[cfg(target_os = "macos")]
pub(crate) use macos::MacShell as SystemShell;
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) use unported::shell::SystemShell;
#[cfg(windows)]
pub(crate) use windows::WinShell as SystemShell;

/// Files a drop or the clipboard stands for that aren't on disk yet (an Outlook attachment, a
/// browser image, files in a zip folder, #206), read from their source while the drop is handled
/// and written out on a background thread (`platform/src/windows/virtual_drop.rs`).
#[cfg(not(windows))]
pub(crate) use unported::VirtualDrop;
#[cfg(windows)]
pub(crate) use windows::virtual_drop::VirtualDrop;

#[cfg(windows)]
pub(crate) use gpui::SharedTexture;
/// A ring of textures a video host draws frames into and shares with Arke, which GPUI draws as a
/// surface (Windows: Direct3D 11 textures, `gpui::SharedTexture`).
#[cfg(not(windows))]
pub(crate) use unported::SharedTexture;

/// The system's handle to dropped or copied data, which a [`VirtualDrop`] is taken from
/// (Windows: an `IDataObject`). Only the fake shell of the tests holds one.
#[cfg(all(windows, test))]
pub(crate) use ::windows::Win32::System::Com::IDataObject as DropData;

pub(crate) use arke_platform::{DriveEvent, spawn_thread};

/// What a drop of files dragged in from another program does to them, which its cursor shows
/// ([`sys::show_drop_effect`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropEffect {
    Copy,
    Move,
    /// Shortcuts to them are made.
    Link,
}

/// `time` as `YYYY-MM-DD HH:MM` in UTC; empty before 1970.
#[cfg(not(windows))]
pub(in crate::platform) fn format_utc_time(time: std::time::SystemTime) -> String {
    let Some(secs) = time
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_secs()).ok())
    else {
        return String::new();
    };
    let (year, month, day) = arke_core::time::civil_from_days(secs.div_euclid(86_400));
    let of_day = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        of_day / 3600,
        of_day % 3600 / 60
    )
}
