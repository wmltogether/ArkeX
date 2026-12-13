//! ArkeX marks for the window chrome and About page.
//!
//! PNGs preserve the full palette when GPUI draws the marks.

use std::sync::{Arc, LazyLock};

use gpui::{AnyElement, Image, ImageFormat, IntoElement, ParentElement, Styled, div, img};

use crate::theme;

static SMALL: LazyLock<Arc<Image>> =
    LazyLock::new(|| png(include_bytes!("../assets/brand/arke-32.png")));
#[cfg(target_os = "macos")]
const ABOUT_ICON: &[u8] = include_bytes!("../assets/brand/arkex-macos.png");
#[cfg(not(target_os = "macos"))]
const ABOUT_ICON: &[u8] = include_bytes!("../assets/brand/arke-96.png");
static LARGE: LazyLock<Arc<Image>> = LazyLock::new(|| png(ABOUT_ICON));

fn png(bytes: &'static [u8]) -> Arc<Image> {
    Arc::new(Image::from_bytes(ImageFormat::Png, bytes.to_vec()))
}

/// Sidebar mark: 16 px, centered on the sidebar's icon column (the Home row and the tree icons
/// below it), with a little more room before the back button than between the nav buttons.
pub(crate) fn sidebar_mark() -> impl IntoElement {
    div()
        .flex_none()
        .ml(theme::s_4())
        .mr(theme::s_8())
        .child(img(SMALL.clone()).size(theme::icon()))
}

/// About page mark, shown next to the app name and version.
pub(crate) fn about_mark() -> AnyElement {
    img(LARGE.clone())
        .size(crate::theme::scaled_px(56.))
        .flex_none()
        .into_any_element()
}
