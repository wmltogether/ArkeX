//! The row of buttons at the bottom of a dialog.

use gpui::{AnyElement, App, StyleRefinement, Window, div, prelude::*};

use super::{Button, ButtonSize, ButtonVariant};
use crate::theme;

/// A dialog's buttons, at its bottom right: Cancel outlined, then OK filled with the accent (or
/// the danger color for a dialog that deletes or removes), both at the dialog size and both Tab
/// stops, with the ring while one has the keyboard.
///
/// A dialog with no second action, such as a modal progress dialog whose only control is Cancel,
/// uses [`Self::single`] so its button keeps the same dialog padding, focus and key behavior.
///
/// Children given with `.child(...)` go at the start of the row, on the left (a link to another
/// way of signing in).
#[derive(IntoElement)]
#[must_use]
pub struct DialogButtons {
    cancel: Option<Button>,
    ok: Option<Button>,
    danger: bool,
    single: bool,
    leading: Vec<AnyElement>,
    refine: StyleRefinement,
}

impl DialogButtons {
    /// The row with `cancel` and `ok`, made with [`Button::new`] and their handlers; their
    /// variant and size are set here.
    pub fn new(cancel: Button, ok: Button) -> Self {
        Self {
            cancel: Some(cancel),
            ok: Some(ok),
            danger: false,
            single: false,
            leading: Vec::new(),
            refine: StyleRefinement::default(),
        }
    }

    /// A dialog with one outlined action, such as Cancel in a progress dialog. It sits where
    /// Cancel and OK would sit, with the same padding, size, Tab stop, keyboard ring and Enter
    /// handling as the other dialog buttons.
    pub fn single(action: Button) -> Self {
        Self {
            cancel: None,
            ok: Some(action),
            danger: false,
            single: true,
            leading: Vec::new(),
            refine: StyleRefinement::default(),
        }
    }

    /// OK deletes or removes: filled in the danger color.
    pub fn danger(mut self, danger: bool) -> Self {
        self.danger = danger;
        self
    }
}

impl Styled for DialogButtons {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.refine
    }
}

impl ParentElement for DialogButtons {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.leading.extend(elements);
    }
}

impl RenderOnce for DialogButtons {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self {
            cancel,
            ok,
            danger,
            single,
            leading,
            refine,
        } = self;
        let ok_variant = if single {
            ButtonVariant::Standard
        } else if danger {
            ButtonVariant::Danger
        } else {
            ButtonVariant::Primary
        };
        // What leads stays on the left; the buttons go to the right either way.
        let spacer = (!leading.is_empty()).then(|| div().flex_1());
        let mut el = div()
            // Enter on a focused button presses that button, not the dialog's default one.
            .key_context(super::dialog::BUTTONS_CONTEXT)
            // Where the default button (the last one) is, for the dialog that moves the pointer
            // to it. Only noted when the app asked for that.
            .on_children_prepainted(|bounds, _, cx| {
                if cx.has_global::<super::dialog::SnapToDefault>() {
                    cx.set_global(super::dialog::DefaultButton(bounds.last().copied()));
                }
            })
            .pt(theme::s_8())
            .flex()
            .items_center()
            .justify_end()
            .gap(theme::s_8())
            .children(leading)
            .children(spacer)
            .children(cancel.map(|cancel| {
                cancel
                    .variant(ButtonVariant::Standard)
                    .size(ButtonSize::Regular)
                    .key_stop()
            }))
            .children(
                ok.map(|ok| ok.variant(ok_variant).size(ButtonSize::Regular).key_stop()),
            );
        el.style().refine(&refine);
        el
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::components::testing::{Count, click, open};

    #[gpui::test]
    fn each_button_runs_its_own_handler(cx: &mut TestAppContext) {
        let (cancels, oks) = (Count::default(), Count::default());
        let cx = open(cx, {
            let (cancels, oks) = (cancels.clone(), oks.clone());
            move || {
                let (cancels, oks) = (cancels.clone(), oks.clone());
                DialogButtons::new(
                    Button::new("ask-cancel", "Cancel").on_click(move |_, _, _| cancels.hit()),
                    Button::new("ask-ok", "Delete").on_click(move |_, _, _| oks.hit()),
                )
                .danger(true)
                .into_any_element()
            }
        });
        click(cx, "ask-ok");
        assert_eq!((cancels.get(), oks.get()), (0, 1));
        click(cx, "ask-cancel");
        assert_eq!((cancels.get(), oks.get()), (1, 1));
    }

    #[gpui::test]
    fn a_single_action_is_clickable_as_the_only_dialog_button(cx: &mut TestAppContext) {
        let clicks = Count::default();
        let cx = open(cx, {
            let clicks = clicks.clone();
            move || {
                let clicks = clicks.clone();
                DialogButtons::single(
                    Button::new("progress-cancel", "Cancel").on_click(move |_, _, _| clicks.hit()),
                )
                .into_any_element()
            }
        });
        click(cx, "progress-cancel");
        assert_eq!(clicks.get(), 1);
    }
}
