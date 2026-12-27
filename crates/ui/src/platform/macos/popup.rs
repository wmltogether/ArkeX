// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use gpui::{AnyWindowHandle, App, Subscription, Window, WindowKind};
use objc2::{MainThreadMarker, rc::Retained};
use objc2_app_kit::{NSPanel, NSScreen, NSView, NSWindowOrderingMode, NSWindowStyleMask};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::popup::{Monitor, ScreenRect};

pub(crate) fn popup_kind(owner: AnyWindowHandle, cx: &mut App) -> Option<WindowKind> {
    // GPUI's AppKit backend rejects AnchoredPopup; PopUp supplies an NSPanel.
    owner.update(cx, |_, _, _| WindowKind::PopUp).ok()
}

fn view(window: &Window) -> Option<&NSView> {
    MainThreadMarker::new()?;
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // SAFETY: GPUI provides a live NSView for this borrowed window; AppKit is on the main thread.
    Some(unsafe { handle.ns_view.cast::<NSView>().as_ref() })
}

fn panel(window: &Window) -> Option<Retained<NSPanel>> {
    view(window)?.window()?.downcast::<NSPanel>().ok()
}

// Use global display points and reverse AppKit's y axis for the shared placement code.
fn screen_rect(rect: NSRect) -> ScreenRect {
    ScreenRect::new(
        rect.origin.x.round() as i32,
        -(rect.origin.y + rect.size.height).round() as i32,
        rect.size.width.round() as i32,
        rect.size.height.round() as i32,
    )
}

#[cfg_attr(
    any(test, feature = "test-support"),
    expect(dead_code, reason = "tests place menus on monitors of their own")
)]
pub(crate) fn monitors() -> Vec<Monitor> {
    let Some(main) = MainThreadMarker::new() else {
        return Vec::new();
    };
    NSScreen::screens(main)
        .iter()
        .map(|screen| Monitor {
            bounds: screen_rect(screen.frame()),
            work: screen_rect(screen.visibleFrame()),
            scale: 1.,
        })
        .collect()
}

pub(crate) fn content_origin(window: &Window) -> Option<(f32, f32)> {
    let view = view(window)?;
    let rect = view
        .window()?
        .convertRectToScreen(view.convertRect_toView(view.bounds(), None));
    Some((
        rect.origin.x as f32,
        -(rect.origin.y + rect.size.height) as f32,
    ))
}

pub(crate) struct AnchoredPopup {
    parent: AnyWindowHandle,
}

impl AnchoredPopup {
    pub(crate) const fn new(parent: AnyWindowHandle) -> Self {
        Self { parent }
    }

    pub(crate) fn close_with_parent(&self, window: &Window, cx: &App) -> Subscription {
        let parent = self.parent.window_id();
        let handle = window.window_handle();
        cx.on_window_closed(move |cx, closed| {
            if closed == parent {
                // After GPUI restores the close observers, so child closes reach their submenus.
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                });
            }
        })
    }

    pub(crate) fn place(&self, window: &Window, frame: ScreenRect, content: ScreenRect, cx: &App) {
        let handle = window.window_handle();
        let parent = self.parent;
        cx.spawn(async move |cx| {
            let Ok(Some(panel)) = handle.update(cx, |_, window, _| panel(window)) else {
                return;
            };
            let Ok(Some(parent)) = parent.update(cx, |_, window, _| view(window)?.window()) else {
                return;
            };
            let attach = panel.parentWindow().is_none();
            if attach {
                panel.setStyleMask(NSWindowStyleMask::NonactivatingPanel);
                panel.setBecomesKeyOnlyIfNeeded(true);
                panel.setHidesOnDeactivate(true);
                // AppKit observes the source's effective appearance for the life of the panel,
                // including changes while the panel stays open at the same bounds.
                // SAFETY: NSWindow implements NSAppearanceCustomization.
                unsafe { panel.setAppearanceSource(Some(&parent)) };
            }
            panel.setHasShadow(crate::theme::native_menus_visible());
            let showing = panel.isVisible();
            panel.setFrame_display(
                NSRect::new(
                    NSPoint::new(f64::from(frame.left), -f64::from(frame.bottom)),
                    NSSize::new(f64::from(frame.width()), f64::from(frame.height())),
                ),
                showing,
            );
            let _ = handle.update(cx, |_, window, _| {
                if attach {
                    // Style changes can restore the panel background after GPUI initialized it.
                    window.set_background_appearance(gpui::WindowBackgroundAppearance::Transparent);
                }
                super::material::apply_popup_material(
                    window,
                    NSRect::new(
                        NSPoint::new(
                            f64::from(content.left - frame.left),
                            f64::from(frame.bottom - content.bottom),
                        ),
                        NSSize::new(f64::from(content.width()), f64::from(content.height())),
                    ),
                );
            });
            if attach {
                // SAFETY: The parent existed before this panel and is either the owner or the
                // panel of an earlier menu level, so the hierarchy cannot contain a cycle.
                unsafe { parent.addChildWindow_ordered(&panel, NSWindowOrderingMode::Above) };
            }
            if !showing {
                panel.orderFront(None);
            }
        })
        .detach();
    }
}

pub(crate) fn pass_mouse_through(window: &Window) {
    if let Some(panel) = panel(window) {
        panel.setIgnoresMouseEvents(true);
    }
}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) fn whose_in_front(window: &Window) -> crate::popup::InFront {
    use crate::popup::InFront;
    let Some(main) = MainThreadMarker::new() else {
        return InFront::Other;
    };
    let app = objc2_app_kit::NSApplication::sharedApplication(main);
    if !app.isActive() {
        return InFront::Other;
    }
    let Some(target) = view(window).and_then(NSView::window) else {
        return InFront::Other;
    };
    let Some(mut front) = app.keyWindow().or_else(|| app.mainWindow()) else {
        return InFront::Other;
    };
    if front == target {
        return InFront::This;
    }
    while let Some(parent) = front.parentWindow() {
        if parent == target {
            return InFront::Belongs;
        }
        front = parent;
    }
    InFront::Other
}

pub(crate) const fn in_front() -> &'static str {
    "AppKit activation changed"
}
