//! AppKit window ordering for restored application sessions.

use gpui::{AnyWindowHandle, App, Window};
use objc2::{MainThreadMarker, rc::Retained};
use objc2_app_kit::{NSView, NSWindow, NSWindowOrderingMode};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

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
