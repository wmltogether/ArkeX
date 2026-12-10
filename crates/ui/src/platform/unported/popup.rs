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
