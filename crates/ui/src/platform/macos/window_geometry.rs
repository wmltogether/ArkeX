//! AppKit content-size constraints for inspector windows.

use gpui::{Pixels, Window};

use super::native_window;

/// Limits interactive resizing in logical pixels while retaining the native height limit.
pub fn set_maximum_content_width(window: &Window, width: Pixels) {
    let Some(native) = native_window(window) else {
        return;
    };
    let mut limit = native.contentMaxSize();
    limit.width = f64::from(f32::from(width));
    native.setContentMaxSize(limit);
}
