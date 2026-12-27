// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Noninteractive, readable status chips with semantic background colors.
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::theme;
use gpui::{App, ElementId, SharedString, StyleRefinement, Window, div, prelude::*, svg};

pub use crate::theme::ChipTone;

/// A short status label, never a button or a keyboard stop.
#[derive(IntoElement)]
#[must_use]
pub struct Chip {
    id: ElementId,
    label: SharedString,
    tone: ChipTone,
    icon: Option<Icon>,
    refine: StyleRefinement,
}

impl Chip {
    /// A neutral chip with a stable accessibility identity.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            tone: ChipTone::Neutral,
            icon: None,
            refine: StyleRefinement::default(),
        }
    }

    /// The semantic ink and background pair.
    pub fn tone(mut self, tone: ChipTone) -> Self {
        self.tone = tone;
        self
    }

    /// A small visual cue beside the explicit text label.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
}

impl Styled for Chip {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl RenderOnce for Chip {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self {
            id,
            label,
            tone,
            icon,
            refine,
        } = self;
        let (ink, fill) = theme::chip_colors(tone);
        let mut chip = div()
            .id(id)
            .a11y_text({
                let label = label.clone();
                move || label.to_string()
            })
            .flex_none()
            .h(theme::s_20())
            .px(theme::s_8())
            .flex()
            .items_center()
            .gap(theme::s_4())
            .rounded(theme::R_FULL)
            .bg(fill)
            .text_color(ink)
            .text_size(theme::fs_12())
            .whitespace_nowrap()
            .when_some(icon, |d, icon| {
                d.child(
                    svg()
                        .path(icon.path())
                        .size(theme::icon_sm())
                        .flex_none()
                        .text_color(ink),
                )
            })
            .child(label);
        chip.style().refine(&refine);
        chip
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::testing::{aria, open};

    #[gpui::test]
    fn a_status_chip_is_read_as_text_without_button_semantics(cx: &mut gpui::TestAppContext) {
        let cx = open(cx, || {
            Chip::new("status", "Encrypted")
                .tone(ChipTone::Positive)
                .icon(Icon::Lock)
                .into_any_element()
        });
        let node = aria(cx, "Encrypted");
        assert!(node.contains("\"role\": \"Label\""), "{node}");
        assert!(!node.contains("Button"), "{node}");
    }
}
