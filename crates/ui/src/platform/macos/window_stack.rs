// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! AppKit window ordering for restored application sessions.

use gpui::{AnyWindowHandle, App};
use objc2_app_kit::NSWindowOrderingMode;

use super::native_window;

/// Stacks surviving GPUI windows front to back without changing the key window or activating
/// the application. AppKit retains their existing content views, materials and window levels.
pub fn stack_windows(front_to_back: &[AnyWindowHandle], cx: &mut App) {
    let windows: Vec<_> = front_to_back
        .iter()
        .filter_map(|handle| {
            handle
                .update(cx, |_, window, _| native_window(window))
                .ok()?
        })
        .collect();
    let Some(front) = windows.first() else {
        return;
    };
    // Keep the key-window decision in the caller, after the complete stack has been restored.
    front.orderFront(None);
    for pair in windows.windows(2) {
        pair[1].orderWindow_relativeTo(NSWindowOrderingMode::Below, pair[0].windowNumber());
    }
}

/// Whether each GPUI window is on the active macOS Space (`NSWindow::isOnActiveSpace`).
/// Windows whose AppKit handle is unavailable count as on the active Space.
pub fn windows_on_current_space(handles: &[AnyWindowHandle], cx: &mut App) -> Vec<bool> {
    handles
        .iter()
        .map(|handle| {
            handle
                .update(cx, |_, window, _| {
                    native_window(window).is_none_or(|ns| ns.isOnActiveSpace())
                })
                .unwrap_or(true)
        })
        .collect()
}

/// GPUI window IDs whose underlying AppKit window is currently miniaturized (`NSWindow::isMiniaturized`).
pub fn minimized_windows(handles: &[AnyWindowHandle], cx: &mut App) -> Vec<gpui::WindowId> {
    handles
        .iter()
        .filter_map(|handle| {
            let miniaturized = handle
                .update(cx, |_, window, _| {
                    native_window(window).is_some_and(|ns| ns.isMiniaturized())
                })
                .ok()?;
            miniaturized.then_some(handle.window_id())
        })
        .collect()
}
