// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The cards (General, Times, Attributes, where the space goes) and the rows and controls
//! they are built from.

use arke_core::dirsize::Category;
use arke_core::filetype::FileKind;
use arke_core::format::format_size;
use gpui::{
    AnyElement, App, ClickEvent, Context, SharedString, Window, div, prelude::*, px, relative, svg,
};
use rust_i18n::t;

use super::{Counting, Drive, EST_GAP, EST_HEADING, HashState, PosixPermState, Properties, Tri};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{Button, CheckState, Checkbox};
use crate::keynav::KeyStop as _;
use crate::shell::{ATTR_HIDDEN, ATTR_READONLY};
use crate::theme;

/// Width of the labels in the rows.
const LABEL_W: gpui::Pixels = px(100.);

/// A row of a card, with the height it is drawn at (to size the window).
struct CardRow {
    element: AnyElement,
    height: f32,
}

const ROW_H: f32 = if cfg!(target_os = "macos") { 36. } else { 42. };

/// The row layout of every card: label on the left, the value (and what goes with it) after it.
fn field(label: String, value: AnyElement, height: f32) -> CardRow {
    // What's on the right is read with the row's label ("Size, 3 B"; "Location, C:\...").
    let a11y = crate::a11y::active();
    CardRow {
        element: div()
            .min_h(px(ROW_H))
            .px(theme::s_16())
            .py(theme::s_8())
            .flex()
            .items_center()
            .gap(theme::s_16())
            .when(a11y, |d| {
                d.child(crate::a11y::label_scope(label.clone().into()))
            })
            .child(
                div()
                    .w(LABEL_W)
                    .flex_none()
                    .text_size(theme::fs_13())
                    .text_color(theme::text_muted())
                    .child(label),
            )
            .child(div().flex_1().min_w_0().child(value))
            .when(a11y, |d| d.child(crate::a11y::end_label_scope()))
            .into_any_element(),
        height: height.max(ROW_H),
    }
}

/// A row with a single control (a check box), no label column.
fn wide(element: AnyElement, height: f32) -> CardRow {
    CardRow {
        element: div()
            .min_h(px(ROW_H))
            .px(theme::s_16())
            .py(theme::s_8())
            .flex()
            .items_center()
            .child(element)
            .into_any_element(),
        height: height.max(ROW_H),
    }
}

fn text_value(id: &'static str, text: impl Into<SharedString>) -> AnyElement {
    let text: SharedString = text.into();
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .a11y_row_text(text.clone())
        .min_w_0()
        .text_size(theme::fs_13())
        .text_color(theme::text())
        .child(text)
        .into_any_element()
}

fn problem_text(id: &'static str, text: &str) -> CardRow {
    CardRow {
        element: div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .a11y_live(gpui::Role::Alert, text.to_owned())
            .px(theme::s_16())
            .py(theme::s_8())
            .text_size(theme::fs_12())
            .text_color(theme::danger())
            .child(text.to_owned())
            .into_any_element(),
        height: 32.,
    }
}

/// A card like the settings page's: icon and title above, a box of rows below, a line between
/// the rows. Returns the card and its height.
fn card(icon: Icon, title: String, rows: Vec<CardRow>) -> (AnyElement, f32) {
    let height = EST_HEADING + rows.iter().map(|r| r.height).sum::<f32>() + EST_GAP;
    let element = div()
        .flex()
        .flex_col()
        .when(!cfg!(target_os = "macos"), gpui::Styled::flex_grow_1)
        .child(
            div()
                .pt(theme::s_4())
                .pb(theme::s_8())
                .px(theme::s_4())
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(
                    svg()
                        .path(icon.path())
                        .flex_none()
                        .size(theme::icon())
                        .text_color(theme::text_muted()),
                )
                .child(
                    div()
                        .text_size(theme::fs_13())
                        .font_weight(theme::FW_STRONG)
                        .text_color(theme::text_muted())
                        .child(title),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .when(!cfg!(target_os = "macos"), gpui::Styled::flex_grow_1)
                .rounded(theme::r_8())
                .bg(theme::card())
                .border_1()
                .border_color(theme::line())
                .overflow_hidden()
                .children(rows.into_iter().enumerate().map(|(ix, row)| {
                    div()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .when(!cfg!(target_os = "macos"), gpui::Styled::flex_grow_1)
                        .when(ix > 0, |d| d.border_t_1().border_color(theme::line()))
                        .child(row.element)
                })),
        )
        .into_any_element();
    (element, height)
}

/// A text button, like the settings page's.
pub(super) fn button(
    id: &'static str,
    label: impl std::fmt::Display,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    crate::components::Button::new(id, label.to_string())
        .in_row()
        .key_stop()
        .on_click(on_click)
        .into_any_element()
}

/// [`button`] on the focus handle `focus`, which the control drawn in its place next keeps: the
/// keyboard stays on the row when the button is swapped for another (#795).
fn button_on(
    id: &'static str,
    label: impl std::fmt::Display,
    focus: &gpui::FocusHandle,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    crate::components::Button::new(id, label.to_string())
        .in_row()
        .key_stop()
        .track_focus(focus)
        .on_click(on_click)
        .into_any_element()
}

/// A link-like click target (accent text), on the focus handle `focus` when given (see
/// [`button_on`]).
fn link(
    id: &'static str,
    text: impl Into<SharedString>,
    focus: Option<&gpui::FocusHandle>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let text: SharedString = text.into();
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .a11y_row_button(text.clone())
        .key_stop()
        .when_some(focus, |d, focus| {
            d.track_focus(&focus.clone().tab_stop(true))
        })
        .flex_none()
        .cursor_pointer()
        .text_size(theme::fs_12())
        .text_color(theme::signal())
        .hover(gpui::Styled::underline)
        .child(text)
        .on_click(on_click)
        .into_any_element()
}

/// A check box row of the Attributes card: a Tab stop of the window, toggled by Space (and by
/// Enter, as every check box in Arke), read as a check box with its state, mixed included (#795).
fn check_row(
    id: &'static str,
    label: String,
    state: Tri,
    on_toggle: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let state = match state {
        Tri::Off => CheckState::Unchecked,
        Tri::Mixed => CheckState::Mixed,
        Tri::On => CheckState::Checked,
    };
    Checkbox::new(id, label.clone(), state)
        .key_stop()
        .on_toggle(on_toggle)
        .child(
            div()
                .text_size(theme::fs_13())
                .text_color(theme::text())
                .child(label),
        )
        .into_any_element()
}

/// The color of a category in the space bar: the color its kind of file has in the list.
fn category_color(category: Category) -> gpui::Rgba {
    let kind = match category {
        Category::Code => FileKind::Code,
        Category::Video => FileKind::Video,
        Category::Images => FileKind::Image,
        Category::Documents => FileKind::Document,
        Category::Audio => FileKind::Audio,
        Category::Archives => FileKind::Archive,
        Category::Other => return theme::text_subtle(),
    };
    theme::kind_color(kind)
}

fn category_name(category: Category) -> String {
    match category {
        Category::Code => t!("props.cat_code"),
        Category::Video => t!("props.cat_video"),
        Category::Images => t!("props.cat_images"),
        Category::Documents => t!("props.cat_documents"),
        Category::Audio => t!("props.cat_audio"),
        Category::Archives => t!("props.cat_archives"),
        Category::Other => t!("props.cat_other"),
    }
    .into_owned()
}

impl Properties {
    #[cfg(target_os = "macos")]
    fn copy_location_row(info: super::InfoRow, cx: &mut Context<Self>) -> CardRow {
        let path = info.value;
        let name = format!("{}, {path}", info.label);
        let value = div()
            .flex()
            .items_center()
            .gap(theme::s_8())
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .text_size(theme::fs_13())
                    .text_color(theme::signal())
                    .child(path.clone()),
            )
            .child(
                svg()
                    .path(Icon::Copy.path())
                    .flex_none()
                    .size(theme::icon_sm())
                    .text_color(theme::text_muted()),
            );
        let row = field(info.label, value.into_any_element(), ROW_H);
        CardRow {
            element: div()
                .id(info.id)
                .debug_selector(move || info.id.to_owned())
                .a11y_button(name)
                .key_stop()
                .cursor_pointer()
                .hover(|s| s.bg(theme::wash()))
                .tooltip(crate::workspace::tooltip(t!("menu.copy_path").into_owned()))
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _, _| this.copy_text(path.clone())),
                )
                .child(row.element)
                .into_any_element(),
            height: row.height,
        }
    }

    fn bundle_rows(&self) -> Vec<CardRow> {
        let mut rows = Vec::new();
        if let Some(row) = self.single().filter(|row| row.entry.is_package()) {
            let bundle = self
                .loaded
                .as_ref()
                .and_then(|loaded| loaded.bundle.as_ref());
            rows.push(field(
                t!("col.type").into_owned(),
                text_value(
                    "props-bundle-kind",
                    crate::bundle_info::kind(&row.entry, bundle),
                ),
                ROW_H,
            ));
            if let Some(bundle) = bundle {
                rows.extend(
                    crate::bundle_info::rows(bundle)
                        .into_iter()
                        .map(|(id, label, value)| field(label, text_value(id, value), ROW_H)),
                );
            }
        }
        rows
    }

    pub(super) fn general_card(&self, cx: &mut Context<Self>) -> (AnyElement, f32) {
        let mut rows = self.bundle_rows();
        for info in self
            .info_rows()
            .into_iter()
            .filter(|r| cfg!(target_os = "macos") || !r.time)
        {
            let id = info.id;
            let stoppable = info.stoppable;
            let value: AnyElement = match info.link {
                #[cfg(target_os = "macos")]
                Some(_) => {
                    rows.push(Self::copy_location_row(info, cx));
                    continue;
                }
                #[cfg(not(target_os = "macos"))]
                Some(path) => div()
                    .id(id)
                    .debug_selector(move || id.to_owned())
                    .a11y_row_button(info.value.clone().into())
                    .key_stop()
                    .min_w_0()
                    .truncate()
                    .cursor_pointer()
                    .text_size(theme::fs_13())
                    .text_color(theme::signal())
                    .hover(gpui::Styled::underline)
                    .child(info.value)
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        Self::reveal(&path, cx);
                    }))
                    .into_any_element(),
                None => text_value(id, info.value),
            };
            let value = div()
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(value)
                .when(stoppable, |d| {
                    d.child(link(
                        "props-stop",
                        t!("props.stop").to_string(),
                        None,
                        // Stop goes once pressed: the keyboard stays in the window (#795).
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            window.focus(&this.focus, cx);
                            this.stop_counting(cx);
                        }),
                    ))
                })
                .into_any_element();
            rows.push(field(info.label, value, ROW_H));
        }
        if let Some(drive) = self.loaded.as_ref().and_then(|l| l.drive.clone()) {
            rows.extend(Self::drive_rows(&drive));
        }
        if let Some(row) = self.opens_with_row(cx) {
            rows.push(row);
            if let Some(e) = self.app_error.as_ref() {
                rows.push(problem_text("props-app-error", e));
            }
        }
        if let Some(row) = self.sharing_row(cx) {
            rows.push(row);
            if let Some(e) = self.share_error.as_ref() {
                rows.push(problem_text("props-share-error", e));
            }
        }
        if let Some(target) = self.loaded.as_ref().and_then(|l| l.target.clone()) {
            rows.push(Self::target_row(
                "props-target",
                t!("props.shortcut_target").into_owned(),
                target,
                cx,
            ));
        }
        // A symbolic link's or junction's target is here too, not only behind "Windows
        // properties".
        if let Some(target) = self.loaded.as_ref().and_then(|l| l.link_target.clone()) {
            rows.push(Self::target_row(
                "props-link-target",
                t!("col.link_target").into_owned(),
                target,
                cx,
            ));
        }
        let caps = self.services.shell.properties_capabilities();
        if cfg!(target_os = "macos") || caps.posix_permissions {
            rows.extend(self.checksum_row(cx));
        }
        card(Icon::Info, t!("props.general").into_owned(), rows)
    }

    /// A row naming where an item points; clicking it shows that place in a window.
    fn target_row(
        id: &'static str,
        label: String,
        target: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) -> CardRow {
        let shown = target.display().to_string();
        field(
            label,
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .a11y_row_button(shown.clone().into())
                .key_stop()
                .cursor_pointer()
                .text_size(theme::fs_13())
                .text_color(theme::signal())
                .hover(gpui::Styled::underline)
                .child(shown)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    Self::reveal(&target, cx);
                }))
                .into_any_element(),
            ROW_H + 8.,
        )
    }

    fn drive_rows(drive: &Drive) -> Vec<CardRow> {
        let mut rows = Vec::new();
        if let Some((free, total)) = drive.space {
            let used = total.saturating_sub(free);
            let fraction = if total == 0 {
                0.
            } else {
                (used as f32 / total as f32).clamp(0., 1.)
            };
            let bar = div()
                .id("props-capacity")
                .debug_selector(|| "props-capacity".to_owned())
                .h(px(10.))
                .w_full()
                .rounded(theme::R_FULL)
                .bg(theme::wash_strong())
                .overflow_hidden()
                .child(
                    div()
                        .id("props-capacity-used")
                        .debug_selector(|| "props-capacity-used".to_owned())
                        .h_full()
                        .w(relative(fraction))
                        .rounded(theme::R_FULL)
                        .bg(theme::signal()),
                )
                .into_any_element();
            rows.push(wide(bar, ROW_H));
            // An id each: a screen reader keeps one node per id, so a shared one dropped two rows.
            for (id, label, bytes) in [
                ("props-drive-used", t!("props.used"), used),
                ("props-drive-free", t!("props.free"), free),
                ("props-drive-total", t!("props.capacity"), total),
            ] {
                rows.push(field(
                    label.into_owned(),
                    text_value(id, Self::size_text(bytes)),
                    ROW_H,
                ));
            }
        }
        if !drive.file_system.is_empty() {
            rows.push(field(
                t!("props.file_system").into_owned(),
                text_value("props-file-system", drive.file_system.clone()),
                ROW_H,
            ));
        }
        rows
    }

    fn opens_with_row(&self, cx: &mut Context<Self>) -> Option<CardRow> {
        let capabilities = self.services.shell.properties_capabilities();
        if !capabilities.read_default_app {
            return None;
        }
        self.single()
            .filter(|r| !r.entry.is_dir_like() && !self.is_archived())?;
        let app = self
            .loaded
            .as_ref()
            .and_then(|l| l.app.clone())
            .unwrap_or_else(|| t!("props.no_app").into_owned());
        Some(field(
            t!("props.opens_with").into_owned(),
            div()
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(
                    div()
                        .id("props-app")
                        .debug_selector(|| "props-app".to_owned())
                        .a11y_row_text(app.clone().into())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::fs_13())
                        .text_color(theme::text())
                        .child(app),
                )
                .when(
                    capabilities.change_default_app && self.services.shell.sets_default_app(),
                    |row| {
                        row.child(
                            Button::new("props-change-app", t!("props.change").into_owned())
                                .disabled(self.app_request.is_some())
                                .in_row()
                                .key_stop()
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.change_default_app(window, cx);
                                })),
                        )
                    },
                )
                .into_any_element(),
            ROW_H + 4.,
        ))
    }

    /// A folder of this computer's: whether it is shared on the network, and Windows' window for
    /// choosing with whom (#2141).
    fn sharing_row(&self, cx: &mut Context<Self>) -> Option<CardRow> {
        let shared = self.loaded.as_ref().and_then(|l| l.shared)?;
        let text = if shared {
            t!("props.shared")
        } else {
            t!("props.not_shared")
        };
        Some(field(
            t!("props.network_sharing").into_owned(),
            div()
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(text_value("props-shared", text.into_owned()))
                .child(button(
                    "props-share",
                    t!("props.share"),
                    cx.listener(|this, _: &ClickEvent, window, _| this.share_on_network(window)),
                ))
                .into_any_element(),
            ROW_H + 4.,
        ))
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn time_card(&self) -> Option<(AnyElement, f32)> {
        let rows: Vec<CardRow> = self
            .info_rows()
            .into_iter()
            .filter(|r| r.time)
            .map(|r| field(r.label, text_value(r.id, r.value), ROW_H))
            .collect();
        (!rows.is_empty()).then(|| card(Icon::Clock, t!("props.times").into_owned(), rows))
    }

    fn attribute_row(
        &self,
        id: &'static str,
        label: String,
        bit: u32,
        cx: &mut Context<Self>,
    ) -> CardRow {
        let this = cx.entity().downgrade();
        wide(
            check_row(id, label, self.attribute(bit), move |_, _, cx| {
                let _ = this.update(cx, |this, cx| this.toggle_attribute(bit, cx));
            }),
            ROW_H,
        )
    }

    #[cfg(target_os = "macos")]
    fn checksum_result(&self, hex: &str, cx: &mut Context<Self>) -> CardRow {
        use crate::components::{IconButton, IconButtonSize};

        let (first, second) = hex.split_at(hex.len() / 2);
        let digest = hex.to_owned();
        let label = format!("SHA-256, {}", t!("props.hash_copy"));
        let copy = IconButton::new("props-hash-copy", Icon::Copy, label.clone())
            .size(IconButtonSize::Compact)
            .key_stop()
            .tooltip(crate::workspace::tooltip(label))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, _| this.copy_text(digest.clone())))
            .into_div()
            .track_focus(&self.hash_focus.clone().tab_stop(true));
        let compact = self.columns.get() == 2;
        let full = format!("{first}\n{second}");
        let preview = if compact {
            format!("{}…{}", &hex[..8], &hex[hex.len() - 8..])
        } else {
            full.clone()
        };
        let value = div()
            .flex()
            .items_center()
            .gap(theme::s_8())
            .child(
                theme::type_mono(div())
                    .id("props-hash-value")
                    .debug_selector(|| "props-hash-value".to_owned())
                    .a11y_row_text(hex.to_owned().into())
                    .flex_1()
                    .min_w_0()
                    .text_color(theme::text())
                    .when(compact, |d| {
                        d.truncate().tooltip(crate::workspace::tooltip(full))
                    })
                    .child(preview),
            )
            .child(copy)
            .into_any_element();
        field(
            "SHA-256".to_owned(),
            value,
            if compact { ROW_H } else { 56. },
        )
    }

    fn checksum_row(&self, cx: &mut Context<Self>) -> Option<CardRow> {
        self.single()
            .filter(|r| !r.entry.is_dir_like() && !r.entry.is_cloud_placeholder())?;
        // Calculate, Cancel and Copy take turns on one focus handle, so the keyboard stays on the
        // row as one replaces the other (#795).
        let focus = &self.hash_focus;
        let value: AnyElement = match &self.hash {
            HashState::Idle => button_on(
                "props-hash",
                t!("props.hash_calculate"),
                focus,
                cx.listener(|this, _: &ClickEvent, _, cx| this.start_hash(cx)),
            ),
            HashState::Running(percent) => div()
                .flex()
                .items_center()
                .gap(theme::s_12())
                .child(text_value("props-hash-progress", format!("{percent}%")))
                .child(link(
                    "props-hash-cancel",
                    t!("props.cancel").to_string(),
                    Some(focus),
                    cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_hash(cx)),
                ))
                .into_any_element(),
            #[cfg(target_os = "macos")]
            HashState::Done(hex) => return Some(self.checksum_result(hex, cx)),
            #[cfg(not(target_os = "macos"))]
            HashState::Done(hex) => {
                let copy = hex.clone();
                let (a, b) = hex.split_at(hex.len() / 2);
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(
                        div()
                            .id("props-hash-value")
                            .debug_selector(|| "props-hash-value".to_owned())
                            .a11y_row_text(hex.clone().into())
                            .flex_1()
                            .min_w_0()
                            .text_size(theme::fs_12())
                            .text_color(theme::text())
                            .child(format!("{a}\n{b}")),
                    )
                    .child(button_on(
                        "props-hash-copy",
                        t!("props.hash_copy"),
                        focus,
                        cx.listener(move |this, _: &ClickEvent, _, _| {
                            this.copy_text(copy.clone());
                        }),
                    ))
                    .into_any_element()
            }
            HashState::Failed(error) => text_value("props-hash-error", error.clone()),
        };
        let height = if matches!(self.hash, HashState::Done(_)) {
            ROW_H + 24.
        } else {
            ROW_H
        };
        Some(field("SHA-256".to_owned(), value, height))
    }

    pub(super) fn security_card(&self, cx: &mut Context<Self>) -> Option<(AnyElement, f32)> {
        let caps = self.services.shell.properties_capabilities();
        let mut rows = Vec::new();
        if caps.dos_attributes {
            rows.push(self.attribute_row(
                "props-readonly",
                t!("props.read_only").into_owned(),
                ATTR_READONLY,
                cx,
            ));
            rows.push(self.attribute_row(
                "props-hidden",
                t!("props.hidden").into_owned(),
                ATTR_HIDDEN,
                cx,
            ));
            if self.any_folder() && !self.is_drive() {
                let state = if self.recursive { Tri::On } else { Tri::Off };
                let this = cx.entity().downgrade();
                rows.push(wide(
                    check_row(
                        "props-recursive",
                        t!("props.apply_inside").to_string(),
                        state,
                        move |want, _, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.recursive = want;
                                cx.notify();
                            });
                        },
                    ),
                    ROW_H,
                ));
            }
            if let Some(e) = self.attr_error.as_ref() {
                rows.push(problem_text("props-attr-error", e));
            }
        }
        if caps.posix_permissions {
            rows.extend(self.posix_permission_rows(cx));
        }
        if self.loaded.as_ref().is_some_and(|l| l.blocked) {
            rows.push(field(
                t!("props.downloaded").into_owned(),
                button(
                    "props-unblock",
                    t!("props.unblock"),
                    // Unblock goes once done: the keyboard stays in the window (#795).
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        window.focus(&this.focus, cx);
                        this.unblock(cx);
                    }),
                ),
                ROW_H,
            ));
        }
        if let Some(e) = self.unblock_error.as_ref() {
            rows.push(problem_text("props-unblock-error", e));
        }
        if !cfg!(target_os = "macos") && !caps.posix_permissions {
            rows.extend(self.checksum_row(cx));
        }
        if rows.is_empty() {
            return None;
        }
        let title = if caps.posix_permissions && !caps.dos_attributes {
            t!("props.permissions")
        } else {
            t!("props.attributes")
        };
        Some(card(Icon::Settings, title.into_owned(), rows))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn permissions_card(&self, cx: &mut Context<Self>) -> (AnyElement, f32) {
        self.security_card(cx).unwrap_or_else(|| {
            card(
                Icon::Settings,
                t!("props.permissions").into_owned(),
                vec![wide(
                    div()
                        .text_color(theme::text_muted())
                        .child(t!("props.perm_unsupported_target").into_owned())
                        .into_any_element(),
                    ROW_H,
                )],
            )
        })
    }

    fn posix_permission_rows(&self, cx: &mut Context<Self>) -> Vec<CardRow> {
        let mut rows = Vec::new();
        match &self.posix_perms {
            PosixPermState::None => {}
            PosixPermState::Unavailable(reason) => {
                rows.push(wide(
                    div()
                        .id("props-perm-unavailable")
                        .debug_selector(|| "props-perm-unavailable".to_owned())
                        .a11y_row_text(reason.clone().into())
                        .text_size(theme::fs_12())
                        .text_color(theme::text_muted())
                        .child(reason.clone())
                        .into_any_element(),
                    ROW_H,
                ));
            }
            PosixPermState::Editable {
                saved,
                draft,
                saving,
            } => {
                let effective = (saved.full_mode & !0o777) | (*draft & 0o777);
                let mode = format_posix_mode(effective);
                rows.push(field(
                    t!("props.perm_mode").into_owned(),
                    theme::type_mono(div())
                        .id("props-perm-mode")
                        .debug_selector(|| "props-perm-mode".to_owned())
                        .a11y_row_text(mode.clone().into())
                        .text_color(theme::text())
                        .child(mode)
                        .into_any_element(),
                    ROW_H,
                ));
                rows.push(self.permission_grid(*draft, *saving || self.renaming, cx));
            }
        }
        if let Some(e) = self.perm_error.as_ref() {
            rows.push(problem_text("props-perm-error", e));
        }
        rows
    }

    fn permission_grid(&self, draft: u16, busy: bool, cx: &mut Context<Self>) -> CardRow {
        let execute = if self.any_folder() {
            t!("props.perm_traverse")
        } else {
            t!("props.perm_execute")
        };
        let row = || div().w_full().flex().items_center();
        let mut grid = div()
            .flex()
            .flex_col()
            .px(theme::s_16())
            .py(theme::s_8())
            .child(
                theme::type_detail(row())
                    .h(theme::h_ctl_sm())
                    .child(div().w(relative(0.32)).child(t!("col.name").into_owned()))
                    .child(
                        div()
                            .w(relative(0.46))
                            .pl(theme::s_8())
                            .child(t!("props.perm_access").into_owned()),
                    )
                    .child(
                        div()
                            .w(relative(0.22))
                            .text_center()
                            .whitespace_nowrap()
                            .child(execute.to_string()),
                    ),
            );
        for (scope, id, exec_id, unit) in [
            (
                t!("props.perm_owner"),
                "props-perm-u",
                "props-perm-u-x",
                0o100,
            ),
            (
                t!("props.perm_group"),
                "props-perm-g",
                "props-perm-g-x",
                0o010,
            ),
            (
                t!("props.perm_other"),
                "props-perm-o",
                "props-perm-o-x",
                0o001,
            ),
        ] {
            let this = cx.entity().downgrade();
            grid = grid.child(
                row()
                    .h(theme::scaled_px(34.))
                    .child(
                        div()
                            .w(relative(0.32))
                            .text_size(theme::fs_12())
                            .whitespace_nowrap()
                            .child(scope.to_string()),
                    )
                    .child(self.access_picker(id, &scope, unit, draft, busy, cx))
                    .child(
                        Checkbox::new(exec_id, format!("{scope}, {execute}"), draft & unit != 0)
                            .hide_label()
                            .w(relative(0.22))
                            .h_full()
                            .justify_center()
                            .disabled(busy)
                            .key_stop()
                            .on_toggle(move |on, _, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.stage_posix_bits(unit, if on { unit } else { 0 }, cx);
                                });
                            }),
                    ),
            );
        }
        CardRow {
            element: grid.into_any_element(),
            height: 16. + 26. + 3. * 34.,
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one card: bar, legend and folder rows"
    )]
    pub(super) fn space_card(&self) -> Option<(AnyElement, f32)> {
        let Some(view) = self.space_view() else {
            return self.space_card_counting();
        };
        let total = view.total.max(1) as f32;
        let mut bar = div()
            .id("props-space-bar")
            .debug_selector(|| "props-space-bar".to_owned())
            .flex()
            .h(px(12.))
            .w_full()
            .rounded(theme::R_FULL)
            .bg(theme::wash_strong())
            .overflow_hidden();
        for (category, bytes) in &view.categories {
            bar = bar.child(
                div()
                    .h_full()
                    .w(relative(*bytes as f32 / total))
                    .bg(category_color(*category)),
            );
        }
        let mut legend = div()
            .flex()
            .flex_wrap()
            .gap_x(theme::s_16())
            .gap_y(theme::s_4());
        for (category, bytes) in &view.categories {
            legend = legend.child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_6())
                    .text_size(theme::fs_12())
                    .child(
                        div()
                            .size(theme::scaled_px(8.))
                            .flex_none()
                            .rounded(theme::R_FULL)
                            .bg(category_color(*category)),
                    )
                    .child(
                        div()
                            .text_color(theme::text_muted())
                            .child(category_name(*category)),
                    )
                    .child(div().text_color(theme::text()).child(format_size(*bytes))),
            );
        }
        let lines = view.categories.len().div_ceil(2).max(1) as f32;
        // The bar and its legend are one stop for the keyboard, read as the whole split: a screen
        // reader user can't see the bar, and nothing in it was reachable (#1843).
        let categories = view.categories.clone();
        let mut rows = vec![CardRow {
            element: div()
                .id("props-space-split")
                .a11y_lazy(gpui::Role::ListItem, move || {
                    let parts: Vec<String> = categories
                        .iter()
                        .map(|(category, bytes)| {
                            format!("{} {}", category_name(*category), format_size(*bytes))
                        })
                        .collect();
                    format!("{}: {}", t!("props.space"), parts.join(", "))
                })
                .key_stop()
                .px(theme::s_16())
                .py(theme::s_12())
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .child(bar)
                .child(legend)
                .into_any_element(),
            height: 40. + lines * 20.,
        }];
        let biggest = view.largest.first().map_or(1, |(_, b)| (*b).max(1)) as f32;
        for (ix, (name, bytes)) in view.largest.iter().enumerate() {
            // Each folder is a stop of its own, read as "name, size".
            let spoken = format!("{name}, {}", format_size(*bytes));
            rows.push(CardRow {
                element: div()
                    .id(("props-space-folder", ix))
                    .a11y(gpui::Role::ListItem, spoken)
                    .key_stop()
                    .px(theme::s_16())
                    .py(theme::s_8())
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(theme::s_8())
                            .text_size(theme::fs_13())
                            .child(
                                svg()
                                    .path(Icon::Folder.path())
                                    .size(theme::icon())
                                    .flex_none()
                                    .text_color(theme::text_muted()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme::text())
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(theme::text_muted())
                                    .child(format_size(*bytes)),
                            ),
                    )
                    .child(
                        div()
                            .h(px(3.))
                            .w_full()
                            .rounded(theme::R_FULL)
                            .bg(theme::wash())
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(*bytes as f32 / biggest))
                                    .rounded(theme::R_FULL)
                                    .bg(theme::signal()),
                            ),
                    )
                    .into_any_element(),
                height: 44.,
            });
        }
        Some(card(Icon::Sort, t!("props.space").into_owned(), rows))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn space_summary_card(&self) -> (AnyElement, f32) {
        let mut rows: Vec<_> = self
            .info_rows()
            .into_iter()
            .filter(|row| matches!(row.id, "props-size" | "props-ondisk" | "props-contains"))
            .map(|row| field(row.label, text_value(row.id, row.value), ROW_H))
            .collect();
        if let Some(drive) = self
            .loaded
            .as_ref()
            .and_then(|loaded| loaded.drive.as_ref())
        {
            rows.extend(Self::drive_rows(drive));
        }
        let title = if self.any_folder() {
            t!("props.space")
        } else {
            t!("props.space_tab")
        };
        card(Icon::Sort, title.into_owned(), rows)
    }

    /// The space card while nothing is counted yet (a drive's file table answers all at once):
    /// there from the start, an empty bar and the rows the folders will fill, so the window
    /// doesn't change its layout when the numbers come.
    fn space_card_counting(&self) -> Option<(AnyElement, f32)> {
        if !self.any_folder() || !matches!(self.counting, Counting::Running) {
            return None;
        }
        let placeholder = |height: f32, width: f32| {
            div()
                .h(px(height))
                .w(relative(width))
                .rounded(theme::R_FULL)
                .bg(theme::wash())
        };
        let mut rows = vec![CardRow {
            element: div()
                .debug_selector(|| "props-space-counting".to_owned())
                .px(theme::s_16())
                .py(theme::s_12())
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .child(
                    div()
                        .h(px(12.))
                        .w_full()
                        .rounded(theme::R_FULL)
                        .bg(theme::wash_strong()),
                )
                .child(
                    div()
                        .h(px(16.))
                        .text_size(theme::fs_12())
                        .text_color(theme::text_muted())
                        .child(t!("props.calculating").into_owned()),
                )
                // The legend's usual lines (`space_card`: 20 px each).
                .child(placeholder(8., 0.7))
                .child(placeholder(8., 0.5))
                .into_any_element(),
            height: 40. + 3. * 20.,
        }];
        // The three biggest folders go here.
        for width in [0.6, 0.45, 0.3] {
            rows.push(CardRow {
                element: div()
                    .px(theme::s_16())
                    .py(theme::s_8())
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(theme::s_8())
                    .h(px(44.))
                    .child(placeholder(8., width))
                    .child(placeholder(3., 1.))
                    .into_any_element(),
                height: 44.,
            });
        }
        Some(card(Icon::Sort, t!("props.space").into_owned(), rows))
    }
}

fn format_posix_mode(full_mode: u16) -> String {
    let bits = full_mode & 0o7777;
    let exec_char =
        |exec: bool, special: bool, special_lower: char, special_upper: char| match (exec, special)
        {
            (true, true) => special_lower,
            (false, true) => special_upper,
            (true, false) => 'x',
            (false, false) => '-',
        };
    let mut symbolic = String::with_capacity(9);
    symbolic.push(if bits & 0o400 != 0 { 'r' } else { '-' });
    symbolic.push(if bits & 0o200 != 0 { 'w' } else { '-' });
    symbolic.push(exec_char(bits & 0o100 != 0, bits & 0o4000 != 0, 's', 'S'));
    symbolic.push(if bits & 0o040 != 0 { 'r' } else { '-' });
    symbolic.push(if bits & 0o020 != 0 { 'w' } else { '-' });
    symbolic.push(exec_char(bits & 0o010 != 0, bits & 0o2000 != 0, 's', 'S'));
    symbolic.push(if bits & 0o004 != 0 { 'r' } else { '-' });
    symbolic.push(if bits & 0o002 != 0 { 'w' } else { '-' });
    symbolic.push(exec_char(bits & 0o001 != 0, bits & 0o1000 != 0, 't', 'T'));
    format!("{symbolic} ({bits:04o})")
}

#[cfg(test)]
mod tests {
    use super::format_posix_mode;

    #[test]
    fn formats_ordinary_and_special_posix_modes() {
        assert_eq!(format_posix_mode(0o0644), "rw-r--r-- (0644)");
        assert_eq!(format_posix_mode(0o0755), "rwxr-xr-x (0755)");
        assert_eq!(format_posix_mode(0o1755), "rwxr-xr-t (1755)");
        assert_eq!(format_posix_mode(0o1744), "rwxr--r-T (1744)");
        assert_eq!(format_posix_mode(0o4755), "rwsr-xr-x (4755)");
        assert_eq!(format_posix_mode(0o2750), "rwxr-s--- (2750)");
        assert_eq!(format_posix_mode(0o6640), "rwSr-S--- (6640)");
    }
}
