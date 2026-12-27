// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! AppKit materials below GPUI chrome and popup content.

use gpui::{Window, WindowBackgroundAppearance};
use objc2::runtime::AnyClass;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAccessibilityHighContrastAqua,
    NSAppearanceNameAccessibilityHighContrastDarkAqua, NSAppearanceNameVibrantDark,
    NSAppearanceNameVibrantLight, NSAutoresizingMaskOptions, NSGlassEffectView,
    NSGlassEffectViewStyle, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindowOrderingMode, NSWorkspace,
};
use objc2_foundation::NSRect;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::theme::{self, NativeMaterial};

/// Whether AppKit provides the native glass view on this system.
pub fn has_liquid_glass() -> bool {
    AnyClass::get(c"NSGlassEffectView").is_some()
}

/// Applies the requested chrome material after the system accessibility preference.
pub fn apply_window_material(window: &Window, requested: bool) {
    if renderer(window).is_none() {
        return;
    }
    let enabled =
        requested && !NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency();
    let native = has_liquid_glass();
    let material = match (enabled, native) {
        (false, _) => NativeMaterial::Opaque,
        (true, false) => NativeMaterial::Frosted,
        (true, true) => NativeMaterial::Glass,
    };
    window.set_background_appearance(match material {
        NativeMaterial::Opaque => WindowBackgroundAppearance::Opaque,
        NativeMaterial::Frosted => WindowBackgroundAppearance::Blurred,
        NativeMaterial::Glass => WindowBackgroundAppearance::Transparent,
    });
    theme::set_native_material(material);
    apply_glass(window, enabled && native);
}

pub(crate) fn apply_popup_material(window: &Window, bounds: NSRect) {
    let Some(renderer) = renderer(window) else {
        return;
    };
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    // SAFETY: GPUI's live renderer is accessed on the main thread.
    let Some(parent) = (unsafe { renderer.superview() }) else {
        return;
    };
    let glass = has_liquid_glass()
        .then(|| {
            parent
                .subviews()
                .iter()
                .find_map(|view| view.downcast::<NSGlassEffectView>().ok())
        })
        .flatten();
    let effect = parent
        .subviews()
        .iter()
        .find_map(|view| view.downcast::<NSVisualEffectView>().ok());
    if !theme::native_menus_visible() {
        if let Some(glass) = glass {
            glass.removeFromSuperview();
        }
        if let Some(effect) = effect {
            effect.removeFromSuperview();
        }
        return;
    }
    if has_liquid_glass() {
        if let Some(effect) = effect {
            effect.removeFromSuperview();
        }
        let glass = glass.unwrap_or_else(|| {
            let glass = NSGlassEffectView::initWithFrame(NSGlassEffectView::alloc(main), bounds);
            glass.setStyle(NSGlassEffectViewStyle::Clear);
            glass.setCornerRadius(f64::from(f32::from(theme::r_12())));
            parent.addSubview_positioned_relativeTo(
                &glass,
                NSWindowOrderingMode::Below,
                Some(renderer),
            );
            glass
        });
        inherit_appearance(&glass);
        if glass.frame() != bounds {
            glass.setFrame(bounds);
        }
        return;
    }
    let effect = effect.unwrap_or_else(|| {
        let effect = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(main), bounds);
        effect.setMaterial(NSVisualEffectMaterial::Menu);
        effect.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        // A nonactivating menu panel never becomes key, even while its menu is in use.
        effect.setState(NSVisualEffectState::Active);
        effect.setWantsLayer(true);
        if let Some(layer) = effect.layer() {
            layer.setCornerRadius(f64::from(f32::from(theme::r_12())));
            layer.setMasksToBounds(true);
        }
        parent.addSubview_positioned_relativeTo(
            &effect,
            NSWindowOrderingMode::Below,
            Some(renderer),
        );
        effect
    });
    apply_frosted_menu_appearance(&effect);
    if effect.frame() != bounds {
        effect.setFrame(bounds);
    }
}

fn renderer(window: &Window) -> Option<&NSView> {
    MainThreadMarker::new()?;
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // SAFETY: GPUI owns this NSView for the lifetime of the borrowed window handle.
    Some(unsafe { handle.ns_view.cast::<NSView>().as_ref() })
}

fn inherit_appearance(view: &NSView) {
    // Leave glass in the containing window's appearance hierarchy so AppKit owns its adaptive
    // material. GPUI applies the application's light/dark override above this view.
    if view.appearance().is_some() {
        view.setAppearance(None);
    }
}

fn apply_frosted_menu_appearance(effect: &NSVisualEffectView) {
    let contrast = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldIncreaseContrast();
    // SAFETY: These AppKit appearance names are available on all supported macOS versions.
    let name = unsafe {
        match (theme::is_dark(), contrast) {
            (false, false) => NSAppearanceNameVibrantLight,
            (true, false) => NSAppearanceNameVibrantDark,
            (false, true) => NSAppearanceNameAccessibilityHighContrastAqua,
            (true, true) => NSAppearanceNameAccessibilityHighContrastDarkAqua,
        }
    };
    let appearance = NSAppearance::appearanceNamed(name);
    if effect.appearance().as_deref() != appearance.as_deref() {
        effect.setAppearance(appearance.as_deref());
    }
}

fn apply_glass(window: &Window, enabled: bool) {
    // Downcasting asks objc2 for the class, which is unavailable before macOS 26.
    if !has_liquid_glass() {
        return;
    }
    let Some(renderer) = renderer(window) else {
        return;
    };
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    // SAFETY: The renderer is attached to its live window and accessed on the main thread.
    let Some(parent) = (unsafe { renderer.superview() }) else {
        return;
    };
    let glass = parent
        .subviews()
        .iter()
        .find_map(|view| view.downcast::<NSGlassEffectView>().ok());
    if !enabled {
        if let Some(glass) = glass {
            glass.removeFromSuperview();
        }
        return;
    }
    let frame = parent.bounds();
    let glass = glass.unwrap_or_else(|| {
        let glass = NSGlassEffectView::initWithFrame(NSGlassEffectView::alloc(main), frame);
        glass.setStyle(NSGlassEffectViewStyle::Regular);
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
        glass
    });
    inherit_appearance(&glass);
    if glass.frame() != frame {
        glass.setFrame(frame);
    }
}
