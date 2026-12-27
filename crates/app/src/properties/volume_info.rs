// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A cached volume overview: identity, storage accounting and native facts above direct tools.
use super::Properties;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{Card, Chip, ChipTone, IconButton, Meter};
use crate::theme;
use arke_core::format::format_size;
use arke_platform::disk_tools::{Details, SpaceUsage, Volume};
use gpui::{AnyElement, Context, ObjectFit, div, img, prelude::*, svg};
use rust_i18n::t;

impl Properties {
    pub(super) fn disk_overview(&self, cx: &mut Context<Self>) -> AnyElement {
        let volume = self.disk.volume.as_ref().and_then(|v| v.as_ref().ok());
        let mut overview = div()
            .flex()
            .flex_col()
            .gap(theme::s_16())
            .child(self.volume_header(volume, cx));
        if let Some(volume) = volume {
            if let Some(space) = volume.details.space {
                overview =
                    overview.child(storage(space, t!(used_key(&volume.details)).into_owned()));
            }
            let rows = facts(volume);
            let mut table = Card::new();
            let columns = if self.columns.get() == 2 { 2 } else { 1 };
            for (index, pair) in rows.chunks(columns).enumerate() {
                table = table.child(div().flex().items_stretch().children(
                    pair.iter().enumerate().map(|(column, (label, value))| {
                        fact(index * columns + column, label, value)
                    }),
                ));
            }
            overview = overview.child(table);
        }
        overview.into_any_element()
    }

    fn volume_header(&self, volume: Option<&Volume>, cx: &mut Context<Self>) -> AnyElement {
        let name = volume
            .map(|v| v.name.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.loaded
                    .as_ref()?
                    .drive
                    .as_ref()
                    .map(|d| d.label.as_str())
            })
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.name)
            .to_owned();
        let chips = volume_chips(volume);
        let icon = self
            .loaded
            .as_ref()
            .and_then(|l| l.icon.clone())
            .map_or_else(
                || {
                    svg()
                        .path(Icon::Drive.path())
                        .size(theme::icon_empty())
                        .text_color(theme::text_muted())
                        .into_any_element()
                },
                |icon| {
                    img(icon)
                        .size(theme::icon_empty())
                        .object_fit(ObjectFit::Contain)
                        .into_any_element()
                },
            );
        let mut header = div()
            .flex()
            .items_center()
            .gap(theme::s_16())
            .child(div().flex_none().child(icon))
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
                    .child(chips),
            );
        if let Some(details) = volume.map(|v| &v.details)
            && let Some(total) = details.capacity
        {
            header = header.child(capacity(total, details));
        }
        header
            .child(
                IconButton::new(
                    "disk-refresh",
                    Icon::Refresh,
                    t!("disk.refresh").into_owned(),
                )
                .key_stop()
                .disabled(self.disk.busy())
                .tooltip(crate::workspace::tooltip(t!("disk.refresh").into_owned()))
                .on_click(cx.listener(|this, _, _, cx| this.refresh_native_disk(cx)))
                .into_div()
                .track_focus(&self.disk_focus[3]),
            )
            .into_any_element()
    }
}

fn volume_chips(volume: Option<&Volume>) -> AnyElement {
    let mut chips = Vec::new();
    if let Some(volume) = volume {
        if !volume.file_system.is_empty() {
            chips.push(
                Chip::new("disk-filesystem-chip", volume.file_system.clone()).into_any_element(),
            );
        }
        if volume.details.snapshot.is_some() {
            chips.push(
                Chip::new("disk-snapshot-chip", t!("disk.snapshot").into_owned())
                    .tone(ChipTone::Information)
                    .icon(Icon::Clock)
                    .into_any_element(),
            );
        }
        if volume.details.encrypted == Some(true) {
            chips.push(
                Chip::new("disk-encrypted-chip", t!("disk.encrypted").into_owned())
                    .tone(ChipTone::Positive)
                    .icon(Icon::Key)
                    .into_any_element(),
            );
        }
        if volume.details.read_only == Some(true) {
            chips.push(
                Chip::new("disk-readonly-chip", t!("props.read_only").into_owned())
                    .tone(ChipTone::Caution)
                    .icon(Icon::Lock)
                    .into_any_element(),
            );
        }
    }
    div()
        .id("disk-status-chips")
        .debug_selector(|| "disk-status-chips".into())
        .flex()
        .flex_wrap()
        .gap(theme::s_6())
        .children(chips)
        .into_any_element()
}

fn capacity(total: u64, details: &Details) -> AnyElement {
    div()
        .flex_none()
        .flex()
        .flex_col()
        .items_end()
        .gap(theme::s_4())
        .child(
            theme::type_window_title(div().id("disk-total").a11y(
                gpui::Role::Label,
                format!("{}, {}", t!("props.capacity"), Properties::size_text(total)),
            ))
            .tooltip(crate::workspace::tooltip(Properties::size_text(total)))
            .child(format_size(total)),
        )
        .when(
            details.space.is_some_and(|space| space.other().is_some()),
            |d| d.child(theme::type_caption(div()).child(t!("disk.shared_space").into_owned())),
        )
        .into_any_element()
}

fn used_key(details: &Details) -> &'static str {
    if details.space.is_some_and(|space| space.other().is_some()) {
        if details.snapshot.is_some() {
            "disk.snapshot_used"
        } else {
            "disk.volume_used"
        }
    } else {
        "props.used"
    }
}

fn storage(space: SpaceUsage, used: String) -> AnyElement {
    let mut segments = vec![(used, space.used(), theme::signal())];
    if let Some(other) = space.other() {
        segments.push((
            t!("disk.other_space").into_owned(),
            other,
            theme::storage_other_fill(),
        ));
    }
    segments.push((
        t!("props.free").into_owned(),
        space.free(),
        theme::surface(),
    ));
    let mut meter = Meter::new();
    for (_, bytes, color) in &segments {
        meter = meter.segment(*bytes, *color);
    }
    div()
        .flex()
        .flex_col()
        .gap(theme::s_12())
        .child(meter)
        .child(
            div().flex().flex_wrap().gap(theme::s_16()).children(
                segments
                    .into_iter()
                    .enumerate()
                    .map(|(index, (label, bytes, color))| {
                        div()
                            .id(("disk-storage", index))
                            .a11y(
                                gpui::Role::Label,
                                format!("{label}, {}", Properties::size_text(bytes)),
                            )
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(theme::s_4())
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(theme::s_8())
                                    .child(
                                        div()
                                            .size(theme::s_8())
                                            .flex_none()
                                            .rounded(theme::r_4() - theme::s_2())
                                            .bg(color)
                                            .border_1()
                                            .border_color(theme::line()),
                                    )
                                    .child(theme::type_dense(div()).child(label)),
                            )
                            .child(
                                theme::type_detail(div().pl(theme::s_16()))
                                    .child(format_size(bytes)),
                            )
                    }),
            ),
        )
        .into_any_element()
}

fn facts(volume: &Volume) -> Vec<(String, String)> {
    let details = &volume.details;
    let mut rows = vec![(
        t!("disk.mount_point").into_owned(),
        volume.mount_point.as_ref().map_or_else(
            || t!("disk.unmounted").into_owned(),
            |p| p.display().to_string(),
        ),
    )];
    if !volume.file_system.is_empty() {
        rows.push((
            t!("props.file_system").into_owned(),
            volume.file_system.clone(),
        ));
    }
    if let Some(total) = details.capacity {
        rows.push((t!("props.capacity").into_owned(), format_size(total)));
    }
    if let Some(read_only) = details.read_only {
        rows.push((
            t!("disk.access").into_owned(),
            if read_only {
                t!("props.read_only")
            } else {
                t!("disk.read_write")
            }
            .into_owned(),
        ));
    }
    if let Some(space) = details.space {
        rows.push((t!("props.free").into_owned(), format_size(space.free())));
        rows.push((
            t!(used_key(details)).into_owned(),
            format_size(space.used()),
        ));
    }
    for (key, value) in [
        ("disk.encryption", details.encrypted),
        ("disk.owners", details.owners_enabled),
    ] {
        if let Some(value) = value {
            rows.push((
                t!(key).into_owned(),
                if value {
                    t!("disk.enabled")
                } else {
                    t!("disk.disabled")
                }
                .into_owned(),
            ));
        }
    }
    for (key, value) in [
        ("disk.connection", details.connection.as_ref()),
        ("disk.device", details.device.as_ref()),
    ] {
        if let Some(value) = value.filter(|s| !s.is_empty()) {
            rows.push((t!(key).into_owned(), value.clone()));
        }
    }
    if let Some(snapshot) = &details.snapshot {
        for (key, value) in [
            ("disk.snapshot_name", &snapshot.name),
            ("disk.snapshot_uuid", &snapshot.uuid),
        ] {
            if !value.is_empty() {
                rows.push((t!(key).into_owned(), value.clone()));
            }
        }
    }
    rows
}

fn fact(index: usize, label: &str, value: &str) -> AnyElement {
    div()
        .id(("disk-fact", index))
        .a11y(gpui::Role::Label, format!("{label}, {value}"))
        .flex_1()
        .min_w_0()
        .px(theme::s_12())
        .py(theme::s_4())
        .flex()
        .items_center()
        .gap(theme::s_12())
        .child(theme::type_caption(div().flex_none()).child(label.to_owned()))
        .child(
            theme::type_dense(
                div()
                    .id(("disk-fact-value", index))
                    .flex_1()
                    .min_w_0()
                    .text_right()
                    .truncate(),
            )
            .tooltip(crate::workspace::tooltip(value.to_owned()))
            .child(value.to_owned()),
        )
        .into_any_element()
}
