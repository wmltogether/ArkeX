// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! POSIX read/write choices. Execution and directory traversal stay independent.

use gpui::{
    AnyElement, ClickEvent, Context, KeyDownEvent, MouseButton, MouseDownEvent, Window, anchored,
    deferred, div, point, prelude::*, px, relative, svg,
};
use rust_i18n::t;

use super::Properties;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{Dropdown, DropdownOption, dropdown};
use crate::keynav::KeyStop as _;
use crate::theme;

const ACCESS: [u16; 4] = [0o6, 0o4, 0o2, 0];

#[derive(Clone, Copy)]
pub(super) struct PermissionMenu {
    unit: u16,
    cursor: usize,
}

impl Properties {
    pub(super) fn access_picker(
        &self,
        id: &'static str,
        scope: &str,
        unit: u16,
        draft: u16,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let labels = [
            t!("props.perm_read_write"),
            t!("props.perm_read"),
            t!("props.perm_write"),
            t!("props.perm_neither"),
        ];
        let selected = ACCESS
            .iter()
            .position(|bits| *bits == (draft / unit) & 0o6)
            .unwrap_or(3);
        let menu = self
            .permission_menu
            .filter(|menu| menu.unit == unit && !busy);
        let label = labels[selected].to_string();
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .a11y_combo_named(scope.to_owned(), label.clone(), menu.is_some())
            .a11y_disabled(busy)
            .relative()
            .flex()
            .items_center()
            .justify_between()
            .w(relative(0.46))
            .h(theme::h_ctl_sm())
            .px(theme::s_8())
            .gap(theme::s_4())
            .rounded(theme::r_8())
            .border_1()
            .border_color(theme::line())
            .bg(theme::wash())
            .text_size(theme::fs_12())
            .when(busy, |d| d.text_color(theme::text_disabled()))
            .when(!busy, |d| {
                d.key_stop()
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::wash_strong()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.permission_menu = Some(PermissionMenu {
                            unit,
                            cursor: selected,
                        });
                        cx.notify();
                    }))
            })
            .child(div().min_w_0().truncate().child(label))
            .child(
                svg()
                    .path(Icon::ChevronRight.path())
                    .flex_none()
                    .size(theme::icon_sm())
                    .text_color(theme::text_muted())
                    .with_transformation(gpui::Transformation::rotate(gpui::radians(
                        std::f32::consts::FRAC_PI_2,
                    ))),
            )
            .when_some(menu, |d, menu| {
                let list = Dropdown::new("props-perm-menu", ACCESS.len())
                    .label(scope.to_owned())
                    .w(theme::scaled_px(196.))
                    .children(labels.into_iter().enumerate().map(|(ix, label)| {
                        DropdownOption::new(("props-perm-choice", ix), label.into_owned())
                            .selector(format!("props-perm-choice-{ix}"))
                            .selected(ix == selected)
                            .highlighted(ix == menu.cursor)
                            .focused(ix == menu.cursor)
                            .position(ix, ACCESS.len())
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.pick_access(ix, cx);
                            }))
                    }));
                d.child(
                    div().absolute().left_0().top_0().child(
                        deferred(
                            anchored()
                                .offset(point(
                                    px(0.),
                                    -theme::menu_inset() - theme::h_ctl_md() * selected as f32,
                                ))
                                .snap_to_window_with_margin(theme::s_8())
                                .child(list),
                        )
                        .with_priority(2),
                    ),
                )
            })
            .into_any_element()
    }

    fn pick_access(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(menu) = self.permission_menu.take() {
            self.stage_posix_bits(0o6 * menu.unit, ACCESS[ix] * menu.unit, cx);
        }
    }

    pub(super) fn permission_key(
        &mut self,
        event: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = &mut self.permission_menu else {
            return;
        };
        let key = event.keystroke.key.as_str();
        if let Some(ix) = dropdown::step(menu.cursor, ACCESS.len(), key) {
            menu.cursor = ix;
        } else {
            match key {
                "enter" | "space" => {
                    let ix = menu.cursor;
                    self.pick_access(ix, cx);
                }
                _ => return,
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn permission_scrim(window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let size = window.viewport_size();
        deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("props-perm-dismiss")
                    .w(size.width)
                    .h(size.height)
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.permission_menu = None;
                            cx.notify();
                        }),
                    ),
            ),
        )
        .with_priority(1)
        .into_any_element()
    }
}
