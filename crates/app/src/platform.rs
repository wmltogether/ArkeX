// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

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
//! `SystemShell` selects the Windows, macOS, Linux, or unported implementation at compile time.
//! Windows-only modules call `crate::platform::windows` directly.
//! Facades use the selected platform adapter and stand-ins for unavailable capabilities.

// Read in the menu host (`shell_host.rs`), which only Windows has.
pub(crate) mod application;
#[cfg(windows)]
pub(crate) mod context_menu;
pub(crate) mod external_search;
pub(crate) mod hotkey;
pub(crate) mod http;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod posix;
pub(crate) mod search_service;
pub(crate) mod sys;
pub(crate) mod takeover;
pub(crate) mod tray;
// The neutral parts, from the arke-platform crate.
pub(crate) use arke_platform::{
    disc, drive_look, error, menu_handler, paths, shell_new, tag_mark, types,
};

/// Decodes in-memory image bytes through the platform image stack into straight RGBA without
/// writing temporary files to disk.
#[cfg(target_os = "macos")]
pub(crate) fn load_native_image_rgba_bytes(
    bytes: &[u8],
    side: u32,
    cancelled: &dyn Fn() -> bool,
) -> std::io::Result<(u32, u32, Vec<u8>)> {
    arke_platform::macos::images::load_rgba_bytes(bytes, side, cancelled)
}

/// No in-memory platform-native decoder is exposed here on this target.
#[cfg(not(target_os = "macos"))]
pub(crate) fn load_native_image_rgba_bytes(
    _bytes: &[u8],
    _side: u32,
    _cancelled: &dyn Fn() -> bool,
) -> std::io::Result<(u32, u32, Vec<u8>)> {
    Err(std::io::ErrorKind::Unsupported.into())
}
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use arke_core::fs::macos::{home_index_contains_lexically, home_index_fs};
#[cfg(target_os = "macos")]
pub(crate) use arke_platform::macos::open_file as open_local_file;
#[cfg(target_os = "macos")]
pub(crate) use macos::app_menu::{
    action_for_keystroke as app_menu_action_for_keystroke, bind_keys as bind_app_menu_keys,
    file_list_actions as app_menu_file_list_actions, init as init_app_menu,
    refresh as refresh_app_menu,
};
#[cfg(target_os = "macos")]
pub(crate) use macos::dock::verify_dock_overlay_for_test;
#[cfg(target_os = "macos")]
pub(crate) use macos::drag::file_drag_payload;
#[cfg(target_os = "macos")]
pub(crate) use macos::drag::promised_drag_payload;
#[cfg(target_os = "macos")]
pub(crate) use macos::finder_service::init as init_finder_service;
#[cfg(target_os = "macos")]
pub(crate) use macos::material::{apply_window_material, has_liquid_glass};
#[cfg(target_os = "macos")]
pub(crate) use macos::picker::SaveRequest;
#[cfg(all(target_os = "macos", not(test)))]
pub(crate) use macos::picker::{application_request, pick_file, save_file};
#[cfg(target_os = "macos")]
pub(crate) use macos::preferences::observe_ui_settings;
#[cfg(target_os = "macos")]
pub(crate) use macos::run_file_handoff_host;
#[cfg(target_os = "macos")]
pub(crate) use macos::update as macos_update;
#[cfg(target_os = "macos")]
pub(crate) use macos::{FileClipboardRevision, observe_clipboard};
#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(windows))]
#[cfg_attr(
    target_os = "linux",
    expect(
        dead_code,
        unused_imports,
        reason = "Linux's port replaces some of the stand-ins with its own"
    )
)]
mod unported;
#[cfg(windows)]
pub(crate) mod windows;
/// Where the facades take their names from on systems other than Windows: Linux's port, which
/// passes on the stand-ins for what it hasn't ported yet, and the stand-ins themselves elsewhere.
#[cfg(target_os = "linux")]
use linux as port;
#[cfg(target_os = "macos")]
use macos as port;
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
use unported as port;

/// The operating system's [`crate::shell::Shell`].
#[cfg(not(windows))]
pub(crate) use port::SystemShell;
#[cfg(windows)]
pub(crate) use windows::WinShell as SystemShell;

/// Files a drop or the clipboard stands for that aren't on disk yet (an Outlook attachment, a
/// browser image, files in a zip folder, #206), read from their source while the drop is handled
/// and written out on a background thread (`platform/src/windows/virtual_drop.rs`).
#[cfg(not(windows))]
pub(crate) use port::VirtualDrop;
#[cfg(windows)]
pub(crate) use windows::virtual_drop::VirtualDrop;

/// The helper processes that ask other programs for their marks on files (#743).
#[cfg(windows)]
pub(crate) use windows::overlay_host;

#[cfg(windows)]
pub(crate) use gpui::SharedTexture;
/// A ring of textures a video host draws frames into and shares with Arke, which GPUI draws as a
/// surface (Windows: Direct3D 11 textures, `gpui::SharedTexture`).
#[cfg(not(windows))]
pub(crate) use port::SharedTexture;

/// The system's handle to dropped or copied data, which a [`VirtualDrop`] is taken from
/// (Windows: an `IDataObject`). Only the fake shell of the tests holds one.
#[cfg(all(windows, test))]
pub(crate) use ::windows::Win32::System::Com::IDataObject as DropData;

#[cfg(any(windows, target_os = "linux", test))]
pub(crate) use arke_platform::os_code;
pub(crate) use arke_platform::{DriveEvent, spawn_thread};

#[cfg(target_os = "macos")]
pub(crate) use macos::app_menu::restore_window;

#[cfg(not(target_os = "macos"))]
pub(crate) fn restore_window(window: &mut gpui::Window) {
    if let Some(owner) = crate::shell::window_ref(window) {
        sys::restore_window(owner);
    }
}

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
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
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

#[cfg(all(target_os = "macos", feature = "macos-video-test-support", not(test)))]
pub(crate) use macos::video::verify::run as verify_video_for_test;
