//! Related Properties panes with direct native actions and inline feedback.
use super::{
    Properties,
    disk_tools::{focus_index, id, label},
};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{Button, ButtonVariant, Card, IconButton, Segmented, segment};
use crate::keynav::KeyStop as _;
use crate::theme;
use arke_platform::disk_tools::Action;
use gpui::{AnyElement, Context, Window, div, prelude::*, svg};
use rust_i18n::t;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Pane {
    General,
    DiskTools,
}

impl Properties {
    pub(super) fn has_tools_tab(&self) -> bool {
        self.services.shell.supports_native_disk_tools()
            && self
                .loaded
                .as_ref()
                .is_some_and(|loaded| loaded.drive.is_some())
            && self
                .targets
                .first()
                .is_some_and(|(path, _)| !arke_core::remote::is_remote(path))
    }

    fn select_tools_tab(&mut self, tools: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.tools_tab = if tools {
            Pane::DiskTools
        } else {
            Pane::General
        };
        self.permission_menu = None;
        if tools {
            self.refresh_native_disk(cx);
        }
        window.focus(&self.tools_focus[usize::from(tools)], cx);
        cx.notify();
    }

    pub(super) fn tools_tabs(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.has_tools_tab().then(|| {
            div()
                .flex_none()
                .flex()
                .justify_center()
                .pt(theme::s_8())
                .pb(theme::s_12())
                .child(
                    Segmented::new()
                        .into_div()
                        .id("props-tools-tabs")
                        .a11y(
                            gpui::Role::TabList,
                            super::window::window_title(&self.targets),
                        )
                        .children(
                            [
                                (false, "props-tab-general", t!("props.general")),
                                (true, "props-tab-tools", t!("disk.tools")),
                            ]
                            .into_iter()
                            .map(|(tools, id, label)| {
                                segment(
                                    div()
                                        .id(id)
                                        .debug_selector(move || id.into())
                                        .a11y(gpui::Role::Tab, label.clone())
                                        .aria_selected((self.tools_tab == Pane::DiskTools) == tools)
                                        .key_stop()
                                        .track_focus(&self.tools_focus[usize::from(tools)])
                                        .h(theme::h_ctl_md())
                                        .px(theme::s_20())
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.select_tools_tab(tools, window, cx);
                                        }))
                                        .on_key_down(cx.listener(
                                            move |this, event: &gpui::KeyDownEvent, window, cx| {
                                                if !event.keystroke.modifiers.modified()
                                                    && matches!(
                                                        event.keystroke.key.as_str(),
                                                        "left" | "right"
                                                    )
                                                {
                                                    this.select_tools_tab(!tools, window, cx);
                                                    cx.stop_propagation();
                                                }
                                            },
                                        )),
                                    (self.tools_tab == Pane::DiskTools) == tools,
                                    theme::text_muted(),
                                )
                                .child(label.into_owned())
                                .into_any_element()
                            }),
                        ),
                )
                .into_any_element()
        })
    }

    fn disk_action_button(&self, action: Action, cx: &mut Context<Self>) -> AnyElement {
        Button::new(id(action), label(action))
            .in_row()
            .key_stop()
            .track_focus(&self.disk_focus[focus_index(action)])
            .variant(
                if action == Action::Mount
                    || (action == Action::Check
                        && !self.disk.volume.as_ref().is_some_and(|v| {
                            v.as_ref().is_ok_and(|v| v.actions.contains(&Action::Mount))
                        }))
                {
                    ButtonVariant::Primary
                } else {
                    ButtonVariant::Standard
                },
            )
            .disabled(self.disk.busy() || self.disk.stale)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.native_disk_action(action, window, cx);
            }))
            .into_any_element()
    }

    fn disk_summary(&self, cx: &mut Context<Self>) -> AnyElement {
        let volume = self.disk.volume.as_ref().and_then(|r| r.as_ref().ok());
        let name = volume
            .map(|v| v.name.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.loaded
                    .as_ref()?
                    .drive
                    .as_ref()
                    .map(|d| d.label.clone())
            })
            .unwrap_or_else(|| self.name.clone());
        let location = volume.map_or_else(
            || {
                self.targets
                    .first()
                    .map_or_else(String::new, |(p, _)| p.display().to_string())
            },
            |v| {
                v.mount_point.as_ref().map_or_else(
                    || t!("disk.unmounted").into_owned(),
                    |p| p.display().to_string(),
                )
            },
        );
        div()
            .flex()
            .items_center()
            .gap(theme::s_16())
            .child(
                svg()
                    .path(Icon::Drive.path())
                    .size(theme::icon_empty())
                    .flex_none()
                    .text_color(theme::text_muted()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .child(
                        theme::type_window_title(
                            div()
                                .id("disk-name")
                                .a11y(gpui::Role::Heading, name.clone()),
                        )
                        .child(name),
                    )
                    .child(
                        theme::type_detail(
                            div()
                                .id("disk-location")
                                .debug_selector(|| "disk-location".into()),
                        )
                        .child(location),
                    ),
            )
            .child(
                IconButton::new(
                    "disk-refresh",
                    Icon::Refresh,
                    t!("disk.refresh").into_owned(),
                )
                .key_stop()
                .disabled(self.disk.busy())
                .tooltip(|_, cx| {
                    cx.new(|_| crate::workspace::Tooltip(t!("disk.refresh").into_owned().into()))
                        .into()
                })
                .on_click(cx.listener(|this, _, _, cx| this.refresh_native_disk(cx)))
                .into_div()
                .track_focus(&self.disk_focus[3]),
            )
            .into_any_element()
    }

    pub(super) fn disk_tools(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut card = Card::new();
        if let Some(Ok(volume)) = &self.disk.volume {
            let filesystem_actions = volume
                .actions
                .iter()
                .copied()
                .filter(|a| matches!(a, Action::Check | Action::Repair))
                .map(|a| self.disk_action_button(a, cx))
                .collect::<Vec<_>>();
            if !filesystem_actions.is_empty() {
                card = card.child(tool_row(
                    Icon::Check,
                    volume.file_system.clone(),
                    filesystem_actions,
                ));
            }
            let mount_actions = volume
                .actions
                .iter()
                .copied()
                .filter(|a| matches!(a, Action::Mount | Action::Unmount))
                .map(|a| self.disk_action_button(a, cx))
                .collect::<Vec<_>>();
            if !mount_actions.is_empty() {
                card = card.child(tool_row(
                    Icon::Drive,
                    t!("disk.manage").into_owned(),
                    mount_actions,
                ));
            }
        }
        card = card.child(tool_row(
            Icon::Settings,
            t!("disk.system_manager").into_owned(),
            vec![
                Button::new("disk-system-manager", t!("menu.open").into_owned())
                    .in_row()
                    .key_stop()
                    .track_focus(&self.disk_focus[4])
                    .disabled(self.disk.busy())
                    .on_click(cx.listener(|this, _, _, cx| this.launch_system_disk_manager(cx)))
                    .into_any_element(),
            ],
        ));
        div()
            .flex()
            .flex_col()
            .gap(theme::s_20())
            .child(self.disk_summary(cx))
            .child(card)
            .children(self.disk_feedback())
            .into_any_element()
    }

    fn disk_feedback(&self) -> Option<AnyElement> {
        let feedback = if let Some(progress) = self.disk.progress() {
            Some((progress, false))
        } else {
            self.disk
                .message
                .clone()
                .map(|message| (message, self.disk.failed))
        };
        feedback.map(|(message, failed)| {
            div()
                .id("disk-feedback")
                .debug_selector({
                    let busy = self.disk.busy();
                    move || {
                        if busy {
                            "disk-working"
                        } else {
                            "disk-feedback"
                        }
                        .into()
                    }
                })
                .a11y_live(
                    if failed {
                        gpui::Role::Alert
                    } else {
                        gpui::Role::Status
                    },
                    message.clone(),
                )
                .flex()
                .items_start()
                .gap(theme::s_8())
                .text_color(if failed {
                    theme::danger()
                } else {
                    theme::text_muted()
                })
                .child(
                    svg()
                        .path(
                            if failed {
                                Icon::Info
                            } else if self.disk.busy() {
                                Icon::Refresh
                            } else {
                                Icon::Check
                            }
                            .path(),
                        )
                        .size(theme::icon())
                        .flex_none(),
                )
                .child(theme::type_dense(div().min_w_0()).child(message))
                .into_any_element()
        })
    }
}

fn tool_row(icon: Icon, title: String, actions: Vec<AnyElement>) -> AnyElement {
    div()
        .p(theme::s_16())
        .flex()
        .flex_wrap()
        .items_center()
        .gap(theme::s_16())
        .child(
            svg()
                .path(icon.path())
                .size(theme::icon_lg())
                .flex_none()
                .text_color(theme::text_muted()),
        )
        .child(theme::type_dense(div().flex_1().min_w_0()).child(title))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(theme::s_8())
                .children(actions),
        )
        .into_any_element()
}
