// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Client-side caption actions and resize handles for X11 and Wayland.

use gpui::{
    AnyElement, CursorStyle, Decorations, InteractiveElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ResizeEdge, Window, WindowControlArea, div, prelude::*,
};

/// Which caption area the left button went down in, so its release there is a click and a move
/// from it drags the window. One pointer: one press at a time across all windows.
static PRESSED: parking_lot::Mutex<Option<WindowControlArea>> = parking_lot::Mutex::new(None);

fn pressed() -> parking_lot::MutexGuard<'static, Option<WindowControlArea>> {
    PRESSED.lock()
}

/// What the system does for `area` on Windows, done here from the mouse events. The press isn't
/// consumed, so the element's own handlers (ending a path edit, say) still run.
pub(crate) fn drive_area<E: InteractiveElement>(element: E, area: WindowControlArea) -> E {
    element
        .on_mouse_down(
            MouseButton::Left,
            move |e: &MouseDownEvent, window: &mut Window, _| {
                if area == WindowControlArea::Drag && crate::press::is_double_click(e.click_count) {
                    *pressed() = None;
                    window.zoom_window();
                } else {
                    *pressed() = Some(area);
                }
            },
        )
        .on_mouse_move(move |e: &MouseMoveEvent, window: &mut Window, _| {
            if area != WindowControlArea::Drag || e.pressed_button != Some(MouseButton::Left) {
                return;
            }
            let mut pressed = pressed();
            if *pressed == Some(WindowControlArea::Drag) {
                *pressed = None;
                drop(pressed);
                // The compositor moves the window from here; the release never comes back.
                window.start_window_move();
            }
        })
        .on_mouse_up(
            MouseButton::Left,
            move |_: &MouseUpEvent, window: &mut Window, _| {
                if pressed().take() != Some(area) {
                    return;
                }
                match area {
                    WindowControlArea::Min => window.minimize_window(),
                    // Toggles: restores a maximized window.
                    WindowControlArea::Max => window.zoom_window(),
                    WindowControlArea::Close => window.remove_window(),
                    WindowControlArea::Drag => {}
                }
            },
        )
}

/// How far in from the window's edge a press resizes it, at 100%.
const RESIZE_REACH: f32 = 5.;

/// The window's edges and corners as handles that resize it, laid over the content (put it last
/// in the window's root, which must be `relative`). `None` where the system resizes the window
/// itself: with server-side decorations, and while the window is maximized or full screen. An
/// edge tiled against another window or the screen has no handle.
pub fn resize_frame(window: &Window) -> Option<AnyElement> {
    let Decorations::Client { tiling } = window.window_decorations() else {
        return None;
    };
    if window.is_maximized() || window.is_fullscreen() {
        return None;
    }
    let reach = crate::theme::scaled_px(RESIZE_REACH);
    // A corner takes this much of each edge it ends, so a diagonal resize is easy to hit.
    let corner = reach * 4.;
    let (top, bottom, left, right) = (!tiling.top, !tiling.bottom, !tiling.left, !tiling.right);
    let mut frame = div().absolute().inset_0();
    // Edges first: the corners' strips go on top of their ends.
    for (edge, open) in [
        (ResizeEdge::Top, top),
        (ResizeEdge::Bottom, bottom),
        (ResizeEdge::Left, left),
        (ResizeEdge::Right, right),
    ] {
        if open {
            let strip = handle(edge, 0);
            frame = frame.child(match edge {
                ResizeEdge::Top => strip.top_0().left_0().right_0().h(reach),
                ResizeEdge::Bottom => strip.bottom_0().left_0().right_0().h(reach),
                ResizeEdge::Left => strip.top_0().bottom_0().left_0().w(reach),
                _ => strip.top_0().bottom_0().right_0().w(reach),
            });
        }
    }
    for (edge, open) in [
        (ResizeEdge::TopLeft, top && left),
        (ResizeEdge::TopRight, top && right),
        (ResizeEdge::BottomLeft, bottom && left),
        (ResizeEdge::BottomRight, bottom && right),
    ] {
        if !open {
            continue;
        }
        // Along the top or bottom edge, then along the side.
        let along = handle(edge, 1).w(corner).h(reach);
        let side = handle(edge, 2).w(reach).h(corner);
        let (along, side) = match edge {
            ResizeEdge::TopLeft => (along.top_0().left_0(), side.top_0().left_0()),
            ResizeEdge::TopRight => (along.top_0().right_0(), side.top_0().right_0()),
            ResizeEdge::BottomLeft => (along.bottom_0().left_0(), side.bottom_0().left_0()),
            _ => (along.bottom_0().right_0(), side.bottom_0().right_0()),
        };
        frame = frame.child(along).child(side);
    }
    Some(frame.into_any_element())
}

/// One strip resizing the window by `edge`; `part` tells a corner's two strips apart.
fn handle(edge: ResizeEdge, part: usize) -> gpui::Stateful<gpui::Div> {
    let cursor = match edge {
        ResizeEdge::Top | ResizeEdge::Bottom => CursorStyle::ResizeUpDown,
        ResizeEdge::Left | ResizeEdge::Right => CursorStyle::ResizeLeftRight,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeUpLeftDownRight,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
    };
    div()
        .id(("window-resize", edge as usize * 3 + part))
        .absolute()
        .occlude()
        .cursor(cursor)
        .on_mouse_down(
            MouseButton::Left,
            move |_: &MouseDownEvent, window: &mut Window, cx| {
                cx.stop_propagation();
                window.start_window_resize(edge);
            },
        )
}
