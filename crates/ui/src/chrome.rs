// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Shared caption areas, with native window controls on macOS and Windows.
//!
//! Windows answers the system's caption hit test and macOS uses AppKit's window controls.
//! Linux drives client-side caption actions and resize handles from the mouse events.

use gpui::{InteractiveElement, WindowControlArea};

/// Title bar parts for elements.
pub trait ChromeExt: InteractiveElement + Sized {
    /// Marks this element as a caption area, beside other controls rather than around them.
    #[must_use]
    fn caption_area(self, area: WindowControlArea) -> Self {
        #[cfg(target_os = "linux")]
        let this = crate::platform::chrome::drive_area(self, area);
        #[cfg(not(target_os = "linux"))]
        let this = self;
        this.window_control_area(area)
    }
}

impl<E: InteractiveElement> ChromeExt for E {}

/// macOS keeps AppKit's frame and window controls.
#[cfg(target_os = "macos")]
pub const DECORATIONS: gpui::WindowDecorations = gpui::WindowDecorations::Server;
/// Linux draws its title bar and resize handles; Windows retains its native border.
#[cfg(not(target_os = "macos"))]
pub const DECORATIONS: gpui::WindowDecorations = gpui::WindowDecorations::Client;

/// Resize handles for Linux client-side decorations, laid over the window's content.
pub fn resize_frame(window: &gpui::Window) -> Option<gpui::AnyElement> {
    #[cfg(target_os = "linux")]
    {
        crate::platform::chrome::resize_frame(window)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = window;
        None
    }
}

/// Native macOS window material and its availability; other targets keep their own chrome.
#[cfg(target_os = "macos")]
pub use crate::platform::macos_material::{apply_window_material, has_liquid_glass};

#[cfg(target_os = "macos")]
pub use crate::platform::macos_window_geometry::set_maximum_content_width;

/// Restores native macOS window order without activating the application, and queries active Space
/// membership and miniaturized state.
#[cfg(target_os = "macos")]
pub use crate::platform::macos_window_stack::{
    minimized_windows, stack_windows, windows_on_current_space,
};
