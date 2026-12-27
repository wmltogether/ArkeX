// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use gpui::Window;
use objc2::{MainThreadMarker, rc::Retained};
use objc2_app_kit::{NSView, NSWindow};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub(crate) mod material;
pub(crate) mod popup;
pub(crate) mod window_geometry;
pub(crate) mod window_stack;

fn native_window(window: &Window) -> Option<Retained<NSWindow>> {
    MainThreadMarker::new()?;
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // SAFETY: GPUI owns this live view for the borrowed handle, accessed on AppKit's main thread.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    view.window()
}

/// Native Delete and Forward Delete both remove the focused list item.
pub fn is_item_delete_key(key: &str) -> bool {
    matches!(key, "backspace" | "delete")
}

pub(crate) fn is_text_composition_keystroke(key: &gpui::Keystroke) -> bool {
    let mods = key.modifiers;
    mods.alt
        && !mods.control
        && !mods.platform
        && !mods.function
        && (key
            .key_char
            .as_ref()
            .is_some_and(|text| text.chars().any(|ch| !ch.is_control()))
            || key.key.chars().count() == 1)
}
