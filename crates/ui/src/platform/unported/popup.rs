// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Without native work areas, popup placement falls back to the owner window.

use gpui::Window;

use crate::popup::Monitor;

#[cfg_attr(
    any(test, feature = "test-support"),
    expect(dead_code, reason = "tests place menus on monitors of their own")
)]
pub(crate) const fn monitors() -> Vec<Monitor> {
    Vec::new()
}

pub(crate) const fn pass_mouse_through(_: &Window) {}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) const fn whose_in_front(_: &Window) -> crate::popup::InFront {
    crate::popup::InFront::Other
}

pub(crate) const fn in_front() -> &'static str {
    "unknown"
}
