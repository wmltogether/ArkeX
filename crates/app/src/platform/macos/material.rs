use gpui::{Window, WindowBackgroundAppearance};
use objc2::runtime::AnyClass;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSGlassEffectView, NSView, NSWindowOrderingMode, NSWorkspace,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub(crate) fn has_liquid_glass() -> bool {
    AnyClass::get(c"NSGlassEffectView").is_some()
}

pub(crate) fn apply_window_material(window: &Window, enabled: bool) {
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    // SAFETY: GPUI owns this AppKit NSView for the lifetime of the borrowed window handle.
    let renderer = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    // SAFETY: The renderer is attached to a live window and accessed on the main thread.
    let Some(parent) = (unsafe { renderer.superview() }) else {
        return;
    };
    let enabled =
        enabled && !NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency();
    let native = has_liquid_glass();
    let appearance = match (enabled, native) {
        (false, _) => WindowBackgroundAppearance::Opaque,
        (true, false) => WindowBackgroundAppearance::Blurred,
        (true, true) => WindowBackgroundAppearance::Transparent,
    };
    window.set_background_appearance(appearance);
    crate::theme::set_glass_frame(enabled);
    if !native {
        return;
    }

    let glass = parent
        .subviews()
        .iter()
        .find(|view| view.downcast_ref::<NSGlassEffectView>().is_some());
    match (enabled, glass) {
        (true, None) => {
            let glass =
                NSGlassEffectView::initWithFrame(NSGlassEffectView::alloc(main), parent.bounds());
            glass.setCornerRadius(0.);
            glass.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            parent.addSubview_positioned_relativeTo(
                &glass,
                NSWindowOrderingMode::Below,
                Some(renderer),
            );
        }
        (false, Some(glass)) => glass.removeFromSuperview(),
        _ => {}
    }
}
