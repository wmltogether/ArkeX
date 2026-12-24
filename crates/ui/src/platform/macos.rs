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
