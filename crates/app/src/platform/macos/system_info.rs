// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The macOS System Information popup: a small Liquid Glass panel opened from the app menu.
//! Its rows follow neofetch's default macOS output, drawn with ArkeX's theme, typography and
//! controls rather than terminal ASCII art.

use arke_platform::macos::system_info::{PackageCount, SystemInfo};
use gpui::{
    AnyElement, App, Bounds, Context, FocusHandle, KeyBinding, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Point, Window, WindowBounds, WindowKind, WindowOptions, actions,
    div, prelude::*, size,
};
use rust_i18n::t;

use super::app_menu::CloseSystemInformation;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{Button, ButtonSize, ButtonVariant};
use crate::theme::{self, UiFont as _};

const CONTEXT: &str = "SystemInfo";

actions!(system_info, [NextControl, PrevControl]);

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", NextControl, Some(CONTEXT)),
        KeyBinding::new("shift-tab", PrevControl, Some(CONTEXT)),
    ]);
}

/// What the window shows, collected on a worker before the window opens.
pub(crate) struct SystemInformationView {
    info: SystemInfo,
    focus: FocusHandle,
    drag: Option<Point<gpui::Pixels>>,
}

impl SystemInformationView {
    fn new(info: SystemInfo, window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::workspace::apply_theme(window, cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            info,
            focus,
            drag: None,
        }
    }

    fn start_drag(&mut self, event: &MouseDownEvent, _: &mut Window, _: &mut Context<Self>) {
        if event.button == MouseButton::Left {
            self.drag = Some(event.position);
        }
    }

    fn drag_moved(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(start) = self.drag else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let moved = event.position - start;
        let threshold = cx.drag_threshold();
        if moved.x.abs() <= threshold.width && moved.y.abs() <= threshold.height {
            return;
        }
        self.drag = None;
        window.start_window_move();
    }

    fn end_drag(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.drag = None;
    }
}

/// Opens the panel once the system has answered, or brings an existing one forward.
pub(crate) fn open(cx: &mut App) {
    if let Some(handle) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<SystemInformationView>())
    {
        let _ = handle.update(cx, |_, window, _| window.activate_window());
        return;
    }
    let (send, receive) = flume::bounded(1);
    crate::explorer::spawn_thread("system-info", move || {
        let _ = send.send(arke_platform::macos::system_info::collect());
    });
    cx.spawn(async move |cx| {
        let Ok(info) = receive.recv_async().await else {
            return;
        };
        cx.update(|cx| {
            if let Err(error) = open_window(info, cx) {
                log::error!("cannot open the System Information window: {error}");
            }
        });
    })
    .detach();
}

pub(crate) fn open_window(
    info: SystemInfo,
    cx: &mut App,
) -> Result<gpui::WindowHandle<SystemInformationView>, String> {
    let rows = rows_for(&info).len();
    let width = theme::dialog_w_wide();
    let height = theme::s_20() * 2.
        + theme::scaled_px(62.)
        + theme::s_16() * 2.
        + theme::h_row() * rows as f32
        + theme::h_ctl()
        + theme::s_8();
    let bounds = Bounds::centered(None, size(width, height), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::Floating,
            focus: true,
            is_movable: true,
            is_resizable: false,
            is_minimizable: false,
            app_id: crate::app_windows::window_app_id(),
            window_background: if theme::mica() {
                gpui::WindowBackgroundAppearance::MicaBackdrop
            } else {
                gpui::WindowBackgroundAppearance::Opaque
            },
            ..Default::default()
        },
        move |window, cx| {
            if let Some(hwnd) = crate::shell::window_ref(window) {
                crate::platform::sys::label_app_window(hwnd);
            }
            cx.new(|cx| SystemInformationView::new(info, window, cx))
        },
    )
    .map_err(|error| error.to_string())
}

fn rows_for(info: &SystemInfo) -> Vec<(String, String)> {
    fn push(rows: &mut Vec<(String, String)>, label_key: &str, value: Option<String>) {
        if let Some(value) = value.filter(|text| !text.trim().is_empty()) {
            rows.push((t!(label_key).into_owned(), value));
        }
    }
    let mut rows = Vec::new();
    push(&mut rows, "system_info.os", info.os.clone());
    push(&mut rows, "system_info.host", info.host.clone());
    push(&mut rows, "system_info.kernel", info.kernel.clone());
    push(
        &mut rows,
        "system_info.uptime",
        info.uptime_seconds.map(uptime_text),
    );
    if !info.packages.is_empty() {
        rows.push((
            t!("system_info.packages").into_owned(),
            packages_text(&info.packages),
        ));
    }
    push(&mut rows, "system_info.shell", info.shell.clone());
    push(&mut rows, "system_info.resolution", info.resolution.clone());
    push(&mut rows, "system_info.de", info.de.clone());
    push(&mut rows, "system_info.wm", info.wm.clone());
    push(&mut rows, "system_info.wm_theme", info.wm_theme.clone());
    push(&mut rows, "system_info.terminal", info.terminal.clone());
    push(&mut rows, "system_info.cpu", info.cpu.clone());
    push(&mut rows, "system_info.gpu", info.gpu.clone());
    push(
        &mut rows,
        "system_info.memory",
        info.memory.map(|(used, total)| {
            format!(
                "{} / {}",
                arke_core::format::format_size(used),
                arke_core::format::format_size(total)
            )
        }),
    );
    rows
}

fn packages_text(packages: &[PackageCount]) -> String {
    packages
        .iter()
        .map(|package| {
            format!(
                "{} ({})",
                arke_core::format::format_count(package.count),
                package.manager
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn uptime_text(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds / 3_600) % 24;
    let minutes = (seconds / 60) % 60;
    let mut parts = Vec::new();
    if days > 0 {
        parts.push(tn!("system_info.days", days as usize).into_owned());
    }
    if hours > 0 {
        parts.push(tn!("system_info.hours", hours as usize).into_owned());
    }
    if minutes > 0 || parts.is_empty() {
        parts.push(tn!("system_info.minutes", minutes as usize).into_owned());
    }
    parts.join(", ")
}

fn row(label: String, value: String, first: bool) -> AnyElement {
    div()
        .when(!first, |d| d.border_t_1().border_color(theme::line()))
        .min_h(theme::h_row())
        .px(theme::s_12())
        .py(theme::s_6())
        .flex()
        .items_center()
        .gap(theme::s_12())
        .text_size(theme::fs_13())
        .child(
            div()
                .w(theme::scaled_px(112.))
                .flex_none()
                .text_color(theme::text_muted())
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(theme::text())
                .child(value),
        )
        .into_any_element()
}

impl Render for SystemInformationView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::a11y::sync(window);
        let rows = rows_for(&self.info);
        let title = t!("system_info.title").into_owned();
        let close = t!("props.close").into_owned();
        let list = div()
            .id("system-info-list")
            .flex()
            .flex_col()
            .rounded(theme::r_8())
            .bg(theme::card())
            .border_1()
            .border_color(theme::line())
            .overflow_hidden()
            .children(
                rows.into_iter()
                    .enumerate()
                    .map(|(index, (label, value))| row(label, value, index == 0)),
            );
        div()
            .id("system-information")
            .debug_selector(|| "system-information".to_owned())
            .a11y_lazy(gpui::Role::Dialog, || title.clone())
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(
                cx.listener(|_, _: &CloseSystemInformation, window, _| window.remove_window()),
            )
            .on_action(cx.listener(|_, _: &NextControl, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &PrevControl, window, cx| window.focus_prev(cx)))
            .size_full()
            .flex()
            .flex_col()
            .gap(theme::s_16())
            .p(theme::s_20())
            .rounded(theme::r_12())
            .bg(theme::frame())
            .text_color(theme::text())
            .ui_font()
            .text_size(theme::fs_14())
            .child(
                div()
                    .id("system-info-header")
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(theme::s_12())
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::start_drag))
                    .on_mouse_move(cx.listener(Self::drag_moved))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::end_drag))
                    .child(crate::brand::about_mark())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(theme::type_window_title(div()).child(title)),
                    ),
            )
            .child(
                div()
                    .id("system-info-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(list),
            )
            .child(
                div().flex_none().flex().justify_end().child(
                    Button::new("system-info-close-done", close)
                        .icon(Icon::Close)
                        .variant(ButtonVariant::Primary)
                        .size(ButtonSize::Regular)
                        .key_stop()
                        .on_click(|_, window, _| window.remove_window()),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_platform::macos::system_info::PackageCount;

    fn sample() -> SystemInfo {
        SystemInfo {
            os: Some("macOS 15.4 24E248 arm64".to_owned()),
            host: Some("Mac15,3".to_owned()),
            kernel: Some("24.4.0".to_owned()),
            uptime_seconds: Some(2 * 86_400 + 3 * 3_600 + 4 * 60),
            packages: vec![PackageCount {
                manager: "brew",
                count: 42,
            }],
            shell: Some("zsh 5.9".to_owned()),
            resolution: Some("3024x1964".to_owned()),
            de: Some("Aqua".to_owned()),
            wm: Some("Quartz Compositor".to_owned()),
            wm_theme: Some("Blue (Dark)".to_owned()),
            terminal: None,
            cpu: Some("Apple M3 (8)".to_owned()),
            gpu: Some("Apple M3".to_owned()),
            memory: Some((8 * 1024 * 1024 * 1024, 16 * 1024 * 1024 * 1024)),
        }
    }

    #[test]
    fn rows_follow_neofetch_order_and_skip_missing_fields() {
        let rows = rows_for(&sample());
        let values: Vec<&str> = rows.iter().map(|(_, value)| value.as_str()).collect();
        assert_eq!(
            values,
            [
                "macOS 15.4 24E248 arm64",
                "Mac15,3",
                "24.4.0",
                "2 days, 3 hours, 4 mins",
                "42 (brew)",
                "zsh 5.9",
                "3024x1964",
                "Aqua",
                "Quartz Compositor",
                "Blue (Dark)",
                "Apple M3 (8)",
                "Apple M3",
                "8.0 GB / 16 GB",
            ]
        );
        let mut missing = sample();
        missing.gpu = None;
        missing.packages.clear();
        let rows = rows_for(&missing);
        assert_eq!(rows.len(), 11);
        assert!(!rows.iter().any(|(_, value)| value == "Apple M3"));
    }

    #[gpui::test]
    fn system_information_window_opens_and_closes_with_its_action(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let store = crate::settings::SettingsStore::init(None, cx);
            crate::commands::init(&store, cx);
        });
        let handle = cx
            .update(|cx| open_window(sample(), cx))
            .expect("System Information window opens");
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
        cx.dispatch_action(handle.into(), CloseSystemInformation);
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| cx.windows().len()), 0);
    }

    #[gpui::test]
    fn system_information_window_is_keyboard_accessible(cx: &mut gpui::TestAppContext) {
        use crate::tests::screen::{self, Screen};

        cx.update(|cx| {
            let store = crate::settings::SettingsStore::init(None, cx);
            crate::commands::init(&store, cx);
            super::super::app_menu::bind_keys(cx);
        });
        for key in ["escape", "cmd-w", "enter", "space"] {
            let handle = cx
                .update(|cx| open_window(sample(), cx))
                .expect("System Information window opens");
            let mut visual = gpui::VisualTestContext::from_window(handle.into(), cx);
            screen::connect(&mut visual);
            let screen = Screen::read(&mut visual);
            let root = screen.with_role("Dialog").next().expect("dialog role");
            assert_eq!(root.label(), t!("system_info.title"));
            let focused = screen.focused().expect("initial keyboard focus");
            assert!(
                root.id() == focused.id()
                    || root
                        .descendants()
                        .iter()
                        .any(|node| node.id() == focused.id())
            );
            assert_eq!(screen.labels("Button"), [t!("props.close").into_owned()]);
            for step in ["tab", "shift-tab"] {
                visual.simulate_keystrokes(step);
                let screen = Screen::read(&mut visual);
                let focused = screen.focused().expect("Tab keeps keyboard focus");
                assert_eq!(focused.role(), "Button");
                assert_eq!(focused.label(), t!("props.close"));
            }
            visual.simulate_keystrokes(key);
            if matches!(key, "enter" | "space") {
                let keystroke = gpui::Keystroke::parse(key).unwrap();
                visual.update(|window, cx| {
                    window.dispatch_event(
                        gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
                        cx,
                    );
                });
            }
            visual.run_until_parked();
            assert_eq!(
                cx.update(|cx| cx.windows().len()),
                0,
                "{key} closes the window"
            );
        }
    }
}
