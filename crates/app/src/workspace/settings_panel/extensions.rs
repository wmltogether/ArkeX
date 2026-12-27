// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings › Extensions: bundled dynamic-library extensions and their enable switches.

use gpui::{AnyElement, Context, IntoElement, div, prelude::*};
use rust_i18n::t;

use super::rows;
use super::{Page, SettingsPanel};
use crate::components::{Card, Chip, ChipTone};
use crate::theme;

pub(super) fn draw(page: &Page<'_>, cx: &mut Context<SettingsPanel>) -> Vec<AnyElement> {
    let card = crate::extensions::bundled_extensions().iter().fold(
        Card::new().title(t!("extensions.bundled").into_owned()),
        |card, extension| {
            let on = crate::extensions::is_enabled_in(page.s, extension);
            let health = crate::extensions::extension_health(extension, cx);
            let health_tone = match health {
                crate::extensions::ExtensionHealth::Ready => ChipTone::Positive,
                crate::extensions::ExtensionHealth::Running => ChipTone::Information,
                crate::extensions::ExtensionHealth::Unavailable => ChipTone::Caution,
            };
            let row = div()
                .flex()
                .items_center()
                .justify_between()
                .gap(theme::s_16())
                .px(theme::s_16())
                .py(theme::s_12())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(theme::s_4())
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(theme::s_8())
                                .flex_wrap()
                                .child(
                                    theme::type_dense(div())
                                        .font_weight(theme::FW_STRONG)
                                        .child(crate::extensions::extension_name(extension, cx)),
                                )
                                .child(
                                    Chip::new(
                                        format!("extension-health-{}", extension.id),
                                        t!(health.label_key()).into_owned(),
                                    )
                                    .tone(health_tone),
                                ),
                        )
                        .child(
                            theme::type_caption(div())
                                .child(crate::extensions::extension_description(extension, cx)),
                        ),
                )
                .child(rows::switch(extension.id, on, move |settings| {
                    let next = !on;
                    crate::extensions::set_enabled_in(settings, extension, next);
                }));
            card.child(row.into_any_element())
        },
    );
    vec![card.into_any_element()]
}
