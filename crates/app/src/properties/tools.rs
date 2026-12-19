//! Related Properties panes with direct native actions and inline feedback.
use super::{
    Properties,
    disk_tools::{focus_index, id, label},
};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{Button, ButtonVariant, Segmented, segment};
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
            && self.loaded.as_ref().is_some_and(|loaded| {
                loaded
                    .drive
                    .as_ref()
                    .is_some_and(|drive| drive.native_tools)
            })
            && self
                .targets
                .first()
                .is_some_and(|(path, _)| !arke_core::site::off_disk(path))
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
            .icon(match action {
                Action::Mount => Icon::Drive,
                Action::Unmount => Icon::ArrowUp,
                Action::Check => Icon::Check,
                Action::Repair => Icon::Restore,
            })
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

    pub(super) fn disk_actions(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut actions = Vec::new();
        if let Some(Ok(volume)) = &self.disk.volume {
            for action in [
                Action::Check,
                Action::Repair,
                Action::Mount,
                Action::Unmount,
            ] {
                if volume.actions.contains(&action) {
                    actions.push(self.disk_action_button(action, cx));
                }
            }
        }
        actions.push(
            Button::new("disk-system-manager", t!("disk.manager").into_owned())
                .icon(Icon::Settings)
                .in_row()
                .key_stop()
                .track_focus(&self.disk_focus[4])
                .disabled(self.disk.busy())
                .on_click(cx.listener(|this, _, _, cx| this.launch_system_disk_manager(cx)))
                .into_any_element(),
        );
        div()
            .id("disk-actions")
            .debug_selector(|| "disk-actions".into())
            .flex()
            .flex_wrap()
            .gap(theme::s_8())
            .children(actions)
            .into_any_element()
    }

    pub(super) fn disk_feedback(&self) -> Option<AnyElement> {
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
