//! A rounded, inset meter whose nonzero segments retain their relative weights.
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
    /// An empty inset track.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one weighted fill. Zero-sized segments do not occupy space or introduce a gap.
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
        let mut meter = div()
            .h(theme::s_20())
            .w_full()
            .p(theme::s_2())
            .flex()
            .gap(theme::s_2())
            .rounded(theme::R_FULL)
            .bg(theme::wash())
            .border_1()
            .border_color(theme::line())
            .overflow_hidden()
            .children(segments.into_iter().map(|(weight, fill)| {
                div()
                    .h_full()
                    .min_w_0()
                    .flex_basis(relative(0.))
                    .flex_grow(weight as f32)
                    .rounded(theme::R_FULL)
                    .bg(fill)
            }));
        meter.style().refine(&refine);
        meter
    }
}
