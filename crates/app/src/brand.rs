//! ArkeX marks for the window chrome and About page.
//!
//! The mark is multi-color, so it is a PNG (`cargo run -p genicon` renders it from the SVGs at 2x)
//! rather than an SVG drawn as a one-color mask like the UI icons.

use std::sync::{Arc, LazyLock};

use gpui::{
    AnyElement, Image, ImageFormat, InteractiveElement as _, IntoElement, ParentElement, Styled,
    div, img,
};

use crate::theme;

static SMALL: LazyLock<Arc<Image>> =
    LazyLock::new(|| png(include_bytes!("../assets/brand/arke-32.png")));
static LARGE: LazyLock<Arc<Image>> =
    LazyLock::new(|| png(include_bytes!("../assets/brand/arke-96.png")));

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

/// The mark at the trailing edge of the macOS toolbar.
pub(crate) fn toolbar_mark() -> gpui::Div {
    div()
        .debug_selector(|| "toolbar-app-mark".to_owned())
        .flex_none()
        .child(img(SMALL.clone()).size(theme::icon()))
}

/// About page mark, shown next to the app name and version.
pub(crate) fn about_mark() -> AnyElement {
    img(LARGE.clone())
        .size(crate::theme::scaled_px(56.))
        .flex_none()
        .into_any_element()
}
