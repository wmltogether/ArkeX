// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Properties page selection, keyboard navigation and accessibility.

use gpui::{AnyElement, Context, Window, div, prelude::*};
use rust_i18n::t;

use super::Properties;
use crate::a11y::A11yExt as _;
use crate::components::{Segmented, glass_segment, segment};
use crate::keynav::KeyStop as _;
use crate::theme;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Pane {
    General,
    #[cfg(target_os = "macos")]
    Permissions,
    #[cfg(target_os = "macos")]
    Space,
    DiskTools,
}

impl Pane {
    pub(super) const fn id(self) -> &'static str {
        match self {
            Self::General => "props-tab-general",
            #[cfg(target_os = "macos")]
            Self::Permissions => "props-tab-permissions",
            #[cfg(target_os = "macos")]
            Self::Space => "props-tab-space",
            Self::DiskTools => "props-tab-tools",
        }
    }

    pub(super) fn label(self) -> String {
        t!(match self {
            Self::General => "props.general",
            #[cfg(target_os = "macos")]
            Self::Permissions => "props.permissions",
            #[cfg(target_os = "macos")]
            Self::Space => "props.space_tab",
            Self::DiskTools => "disk.tools",
        })
        .into_owned()
    }

    const fn focus_index(self) -> usize {
        match self {
            Self::General => 0,
            #[cfg(target_os = "macos")]
            Self::Permissions => 1,
            #[cfg(target_os = "macos")]
            Self::Space => 2,
            Self::DiskTools => 3,
        }
    }
}

impl Properties {
    pub(super) fn panes(&self) -> Vec<Pane> {
        let mut panes = vec![Pane::General];
        #[cfg(target_os = "macos")]
        panes.extend([Pane::Permissions, Pane::Space]);
        if self.has_tools_tab() {
            panes.push(Pane::DiskTools);
        }
        panes
    }

    fn select_pane(&mut self, pane: Pane, window: &mut Window, cx: &mut Context<Self>) {
        self.pane = pane;
        self.permission_menu = None;
        if pane == Pane::DiskTools {
            self.refresh_native_disk(cx);
        }
        window.focus(&self.pane_focus[pane.focus_index()], cx);
        cx.notify();
    }

    pub(super) fn pane_tabs(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panes = self.panes();
        let selected_at = panes.iter().position(|pane| *pane == self.pane);
        (panes.len() > 1).then(|| {
            div()
                .flex_none()
                .flex()
                .justify_center()
                .pt(theme::s_8())
                .pb(theme::s_12())
                .child(
                    Segmented::new()
                        .map(|control| {
                            if cfg!(target_os = "macos") {
                                control.glass()
                            } else {
                                control
                            }
                        })
                        .into_div()
                        .id("props-page-tabs")
                        .a11y(
                            gpui::Role::TabList,
                            super::window::window_title(&self.targets),
                        )
                        .children(panes.into_iter().enumerate().map(|(index, pane)| {
                            let selected = self.pane == pane;
                            let id = pane.id();
                            let tab = div()
                                .id(id)
                                .debug_selector(move || id.into())
                                .a11y(gpui::Role::Tab, pane.label())
                                .aria_selected(selected)
                                .key_stop()
                                .tab_index(if selected { 0 } else { -1 })
                                .track_focus(&self.pane_focus[pane.focus_index()])
                                .h(theme::h_ctl_md())
                                .px(theme::s_20())
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.select_pane(pane, window, cx);
                                }))
                                .on_key_down(cx.listener(
                                    move |this, event: &gpui::KeyDownEvent, window, cx| {
                                        if event.keystroke.modifiers.modified() {
                                            return;
                                        }
                                        let panes = this.panes();
                                        let at = panes
                                            .iter()
                                            .position(|item| *item == pane)
                                            .unwrap_or(0);
                                        let next = match event.keystroke.key.as_str() {
                                            "left" => (at + panes.len() - 1) % panes.len(),
                                            "right" => (at + 1) % panes.len(),
                                            "home" => 0,
                                            "end" => panes.len() - 1,
                                            "space" | "enter" => at,
                                            _ => return,
                                        };
                                        this.select_pane(panes[next], window, cx);
                                        cx.stop_propagation();
                                    },
                                ));
                            let tab = if cfg!(target_os = "macos") {
                                glass_segment(
                                    tab,
                                    selected,
                                    index > 0 && !selected && selected_at != Some(index - 1),
                                )
                            } else {
                                segment(tab, selected, theme::text_muted())
                            };
                            tab.child(pane.label()).into_any_element()
                        })),
                )
                .into_any_element()
        })
    }
}
