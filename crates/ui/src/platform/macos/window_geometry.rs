// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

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
