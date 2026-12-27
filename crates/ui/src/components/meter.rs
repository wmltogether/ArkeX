// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A continuous stacked meter with rounded outside edges and square internal joins.
use crate::theme;
use gpui::{App, Rgba, StyleRefinement, Window, div, prelude::*, relative};

/// A decorative segmented meter. Callers provide a readable legend for its values and colors.
#[derive(IntoElement, Default)]
#[must_use]
pub struct Meter {
    segments: Vec<(u64, Rgba)>,
    refine: StyleRefinement,
}

impl Meter {
    /// An empty continuous track.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one weighted fill. Zero-sized segments do not occupy space.
    pub fn segment(mut self, weight: u64, fill: Rgba) -> Self {
        if weight > 0 {
            self.segments.push((weight, fill));
        }
        self
    }
}

impl Styled for Meter {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl RenderOnce for Meter {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self { segments, refine } = self;
        let last = segments.len().saturating_sub(1);
        let mut meter = div()
            .h(theme::s_24())
            .w_full()
            .flex()
            .rounded(theme::r_4())
            .bg(theme::surface())
            .border_1()
            .border_color(theme::line())
            .overflow_hidden()
            .children(
                segments
                    .into_iter()
                    .enumerate()
                    .map(|(index, (weight, fill))| {
                        let mut segment = div()
                            .h_full()
                            .min_w_0()
                            .flex_basis(relative(0.))
                            .flex_grow(weight as f32)
                            .bg(fill);
                        // GPUI's overflow mask is rectangular, so boundary fills own the outside corners.
                        let corners = &mut segment.style().corner_radii;
                        if index == 0 {
                            corners.top_left = Some(theme::r_4().into());
                            corners.bottom_left = Some(theme::r_4().into());
                        }
                        if index == last {
                            corners.top_right = Some(theme::r_4().into());
                            corners.bottom_right = Some(theme::r_4().into());
                        }
                        segment
                    }),
            );
        meter.style().refine(&refine);
        meter
    }
}
