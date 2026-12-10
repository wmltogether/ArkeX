//! Settings > Keyboard shortcuts: every command with its keys. Click a key to record a new one,
//! Esc cancels, Backspace clears. A key another command has is shown with a choice to swap the two.
//! A command whose keys were changed has the "modified" bar and "↺" every changed setting has.
//!
//! Only changes are stored (`Settings::shortcuts`); `commands.rs` rebinds the keys when they
//! change, so a new shortcut works at once.

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, Keystroke, SharedString, Subscription, Window,
    div, prelude::*,
};
use rust_i18n::t;

use super::SettingsPanel;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::commands::{self, COMMANDS, Command, Overrides};
use crate::keynav::KeyStop as _;
use crate::platform::hotkey::HotkeyError;
use crate::settings::SettingsStore;
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

/// The page's own state: the search box and the key being recorded.
pub(super) struct Page {
    search: Entity<TextInput>,
    _search: Subscription,
    recording: Option<Recording>,
}

struct Recording {
    /// The command getting a new key.
    id: &'static str,
    /// The key pressed, and the command that has it.
    conflict: Option<(String, &'static str)>,
    /// Takes every key press while recording (it is dropped when recording ends).
    _keys: Subscription,
}

impl Page {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsPanel>) -> Self {
        let search = cx.new(|cx| TextInput::new(t!("shortcuts.search").to_string(), cx).key_stop());
        let subscription = cx.subscribe_in(&search, window, |_, _, event, _, cx| {
            if matches!(event, InputEvent::Changed) {
                cx.notify();
            }
        });
        Self {
            search,
            _search: subscription,
            recording: None,
        }
    }
}

/// The page: the search box with "Reset all", then a row per command.
pub(super) fn draw(p: &super::Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let parts = section(&p.s.shortcuts, &p.panel.shortcuts, p.window, cx);
    div()
        .flex()
        .flex_col()
        .gap(theme::s_8())
        .children(parts)
        .into_any_element()
}

impl SettingsPanel {
    /// Starts recording a new key for `id`, instead of any recording before.
    fn record_shortcut(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let keys = cx.intercept_keystrokes(move |event, _, cx| {
            cx.stop_propagation();
            let key = event.keystroke.clone();
            // The page may be closed by now; the key then goes nowhere.
            let _ = this.update(cx, |this, cx| this.shortcut_pressed(&key, cx));
        });
        self.shortcuts.recording = Some(Recording {
            id,
            conflict: None,
            _keys: keys,
        });
        cx.notify();
    }

    fn stop_recording(&mut self, cx: &mut Context<Self>) {
        self.shortcuts.recording = None;
        cx.notify();
    }

    /// A key pressed while recording: Esc gives up, Backspace clears, a key that cannot be a shortcut is ignored,
    /// one that is free is taken, one that another command has waits for a choice.
    fn shortcut_pressed(&mut self, key: &Keystroke, cx: &mut Context<Self>) {
        let Some(recording) = self.shortcuts.recording.as_mut() else {
            return;
        };
        if key.key == "escape" && !key.modifiers.modified() {
            self.stop_recording(cx);
            return;
        }
        // A lone Backspace takes the command's key away, like Windows' own hotkey boxes (#604).
        if key.key == "backspace" && !key.modifiers.modified() {
            let id = recording.id;
            self.stop_recording(cx);
            SettingsStore::global(cx).update(cx, |store, cx| {
                store.update(|s| commands::clear(&mut s.shortcuts, id), cx);
            });
            return;
        }
        if !commands::find(recording.id).is_some_and(|c| commands::assignable_to(c, key)) {
            return;
        }
        let Some(chord) = commands::chord_of(key) else {
            return;
        };
        let id = recording.id;
        let overrides = SettingsStore::global(cx)
            .read(cx)
            .settings
            .shortcuts
            .clone();
        if let Some(other) = commands::holder(&chord, id, &overrides) {
            recording.conflict = Some((chord, other.id));
            cx.notify();
            return;
        }
        self.stop_recording(cx);
        Self::assign_shortcut(id, chord, false, cx);
    }

    fn assign_shortcut(id: &'static str, chord: String, swap: bool, cx: &mut App) {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|s| commands::assign(&mut s.shortcuts, id, &chord, swap), cx);
        });
    }
}

fn button(
    id: impl Into<gpui::ElementId>,
    selector: String,
    label: impl Into<SharedString>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    crate::components::Button::new(id, label.clone())
        .into_div()
        .debug_selector(move || selector)
        .a11y_button(label)
        .key_stop()
        .on_click(on_click)
}

/// The category: search box with "Reset all", then one row per command.
pub(super) fn section(
    overrides: &Overrides,
    page: &Page,
    window: &Window,
    cx: &mut Context<SettingsPanel>,
) -> Vec<AnyElement> {
    let query = page.search.read(cx).committed_text();
    let shown: Vec<(usize, &'static Command)> = {
        let all: Vec<(usize, &'static Command)> = COMMANDS
            .iter()
            .enumerate()
            .filter(|(_, command)| command.available())
            .collect();
        let texts: Vec<String> = all
            .iter()
            .map(|(_, c)| {
                // Every key the row shows, so a command is found by its second key too.
                let keys: Vec<String> = commands::keys_of(c, overrides)
                    .iter()
                    .map(|k| commands::display(k, cx))
                    .collect();
                format!("{} {}", c.label(), keys.join(" "))
            })
            .collect();
        arke_core::filter::rank_paths(&texts, &query)
            .into_iter()
            .map(|m| all[m.index])
            .collect()
    };

    let field = crate::components::field(&page.search, window, cx)
        .debug_selector(|| "shortcuts-search".to_owned())
        .flex_1()
        .min_w_0();
    let reset_all = overrides.keys().any(|id| visible_override(id)).then(|| {
        let selector = "shortcuts-reset-all".to_owned();
        button(
            "shortcuts-reset-all",
            selector,
            t!("shortcuts.reset_all"),
            |_, _, cx| {
                SettingsStore::global(cx).update(cx, |store, cx| {
                    store.update(|s| s.shortcuts.retain(|id, _| !visible_override(id)), cx);
                });
            },
        )
    });
    let bar = div()
        .flex()
        .items_center()
        .gap(theme::s_12())
        .child(field)
        .children(reset_all)
        .into_any_element();

    let recording = page.recording.as_ref();
    let rows: Vec<AnyElement> = shown
        .iter()
        .enumerate()
        .map(|(row, (ix, command))| command_row(row, *ix, command, overrides, recording, cx))
        .collect();
    let list = div()
        .flex()
        .flex_col()
        .rounded(theme::r_8())
        .bg(theme::card())
        .border_1()
        .border_color(theme::line())
        .overflow_hidden()
        .when(rows.is_empty(), |d| {
            d.child(
                div()
                    .h(theme::s_32() + theme::s_12())
                    .px(theme::s_16())
                    .flex()
                    .items_center()
                    .text_color(theme::text_subtle())
                    .child(t!("shortcuts.no_match").to_string()),
            )
        })
        .children(rows)
        .into_any_element();
    vec![bar, list]
}

fn visible_override(id: &str) -> bool {
    commands::find(id).is_none_or(Command::available)
}

#[expect(
    clippy::too_many_lines,
    reason = "one settings row: name, note, key, and the buttons that go with it"
)]
fn command_row(
    row: usize,
    ix: usize,
    command: &'static Command,
    overrides: &Overrides,
    recording: Option<&Recording>,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    let id = command.id;
    let mine = recording.filter(|r| r.id == id);
    let changed = overrides.contains_key(id);
    let keys = commands::keys_of(command, overrides);
    // What is shown and what a screen reader says are the same text (#883).
    let shown: Vec<String> = keys.iter().map(|k| commands::display(k, cx)).collect();

    let note = mine
        .and_then(|r| r.conflict.as_ref())
        .map(|(chord, other)| {
            let other = commands::find(other).map_or_default(Command::label);
            t!(
                "shortcuts.taken",
                key = commands::display(chord, cx),
                command = other
            )
            .into_owned()
        });

    // A command that works in every program says so, and why its key didn't register.
    let note = note.or_else(|| {
        command.global.then(|| {
            let failed = keys
                .first()
                .and_then(|k| crate::global_hotkey::failure(k, cx));
            match (failed, keys.first()) {
                (Some(HotkeyError::Taken), Some(key)) => {
                    t!("shortcuts.global_taken", key = commands::display(key, cx)).into_owned()
                }
                (Some(_), Some(key)) => {
                    t!("shortcuts.global_failed", key = commands::display(key, cx)).into_owned()
                }
                _ => t!("shortcuts.global").into_owned(),
            }
        })
    });

    // Keys as filled labels, the button around them a ghost: no outlines at rest, only while
    // waiting for new keys.
    let key_button = div()
        .id(("shortcut-key", ix))
        .debug_selector(move || format!("shortcut-key-{id}"))
        .key_stop()
        // The command and its keys, or that new keys are being waited for (#322).
        .a11y_lazy(gpui::Role::Button, || {
            let keys = if mine.is_some() {
                t!("shortcuts.press").into_owned()
            } else if keys.is_empty() {
                t!("shortcuts.none").into_owned()
            } else {
                shown.join(", ")
            };
            format!("{}, {keys}", command.label())
        })
        .min_h(theme::h_ctl_sm())
        .px(theme::s_8())
        .flex()
        .flex_none()
        .items_center()
        .gap(theme::s_6())
        .rounded(theme::r_8())
        .border_1()
        .cursor_pointer()
        .text_size(theme::fs_12())
        .when(mine.is_some(), |d| {
            d.border_color(theme::signal_line())
                .bg(theme::signal_wash())
        })
        .when(mine.is_none(), |d| {
            d.border_color(theme::clear()).hover(|s| s.bg(theme::wash()))
        })
        .when(mine.is_some(), |d| {
            d.child(t!("shortcuts.press").to_string())
        })
        .when(mine.is_none(), |d| {
            if keys.is_empty() {
                d.text_color(theme::text_muted())
                    .child(t!("shortcuts.none").to_string())
            } else {
                d.children(
                    shown
                        .iter()
                        .map(|k| crate::components::Keycap::new(k.clone())),
                )
            }
        })
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.record_shortcut(id, cx);
        }));

    let conflict = mine.and_then(|r| r.conflict.clone());
    let choices = conflict.map(|(chord, _)| {
        div()
            .flex()
            .flex_none()
            .gap(theme::s_8())
            .child(button(
                ("shortcut-swap", ix),
                format!("shortcut-swap-{id}"),
                t!("shortcuts.swap"),
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.stop_recording(cx);
                    SettingsPanel::assign_shortcut(id, chord.clone(), true, cx);
                }),
            ))
            .child(button(
                ("shortcut-cancel", ix),
                format!("shortcut-cancel-{id}"),
                t!("shortcuts.cancel"),
                cx.listener(|this, _: &ClickEvent, _, cx| this.stop_recording(cx)),
            ))
    });
    // The same "↺" as the other settings' rows: seen while the pointer or the keyboard is on the
    // row, and the row's bar says its keys were changed.
    let group = SharedString::from(format!("shortcut-row-{id}"));
    let reset = (changed && mine.is_none()).then(|| {
        let label = t!("settings.reset_row", name = command.label()).into_owned();
        crate::components::IconButton::new(("shortcut-reset", ix), Icon::Restore, label.clone())
            .size(crate::components::IconButtonSize::Medium)
            .quiet()
            .key_stop()
            .selector(format!("shortcut-reset-{id}"))
            .tooltip(crate::workspace::tooltip(label))
            .on_click(move |event: &ClickEvent, window, cx| {
                SettingsStore::global(cx).update(cx, |store, cx| {
                    store.update(
                        |s| {
                            s.shortcuts.remove(id);
                        },
                        cx,
                    );
                });
                // The "↺" goes with the change: the keyboard stays on the row, on its keys.
                if event.is_keyboard() {
                    crate::keynav::next(window, cx);
                }
            })
            .into_div()
            .opacity(0.)
            .group_hover(group.clone(), |s| s.opacity(1.))
            .focus(|s| s.opacity(1.))
    });

    div()
        .relative()
        .group(group)
        .min_h(theme::s_32() + theme::s_16())
        .px(theme::s_16())
        .py(theme::s_8())
        .flex()
        .items_center()
        .gap(theme::s_12())
        .when(row > 0, |d| d.border_t_1().border_color(theme::line()))
        .when(changed, |d| {
            d.child(
                div()
                    .debug_selector(move || format!("modified shortcut {id}"))
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(theme::scaled_px(3.))
                    .bg(theme::signal()),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .child(div().child(command.label()))
                .children(note.map(|note| {
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(note)
                })),
        )
        .children(choices)
        .children(reset)
        .child(key_button)
        .into_any_element()
}
