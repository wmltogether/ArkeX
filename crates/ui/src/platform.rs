// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod unported;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
pub(crate) use macos::popup;
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub(crate) use unported::popup;
#[cfg(windows)]
pub(crate) use windows::popup;

#[cfg(target_os = "linux")]
pub(crate) use linux::popup;

#[cfg(target_os = "linux")]
pub(crate) use linux::chrome;

#[cfg(target_os = "macos")]
pub use macos::is_item_delete_key;

#[cfg(target_os = "macos")]
pub(crate) use macos::is_text_composition_keystroke;

#[cfg(not(target_os = "macos"))]
pub(crate) fn is_text_composition_keystroke(_: &gpui::Keystroke) -> bool {
    false
}

/// The item-removal key on desktops with a separate Backspace key.
#[cfg(not(target_os = "macos"))]
pub fn is_item_delete_key(key: &str) -> bool {
    key == "delete"
}

#[cfg(target_os = "macos")]
pub(crate) use macos::material as macos_material;
#[cfg(target_os = "macos")]
pub(crate) use macos::window_geometry as macos_window_geometry;
#[cfg(target_os = "macos")]
pub(crate) use macos::window_stack as macos_window_stack;
