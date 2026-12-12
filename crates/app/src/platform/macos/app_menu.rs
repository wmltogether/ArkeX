//! Native macOS application menu bar and standard lifecycle shortcuts.

use gpui::{Action, App, Global, KeyBinding, Keystroke, Menu, MenuItem, actions};
use rust_i18n::t;

actions!(app_menu, [Quit, Hide, Minimize]);

pub(crate) fn restore_window(window: &mut gpui::Window) {
    if window.is_fullscreen() {
        window.toggle_fullscreen();
    } else if window.is_maximized() {
        window.zoom_window();
    }
}

/// Marks that global app-menu action handlers are registered on this [`App`].
struct Installed;

impl Global for Installed {}

/// Binds the macOS main-menu lifecycle shortcuts with no context restriction so they
/// work across focused controls (including text inputs) and populate AppKit menu
/// key equivalents.
pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("cmd-m", Minimize, None),
    ]);
}

/// Returns the app-menu action for an exact `Cmd+Q`, `Cmd+H`, or `Cmd+M` chord.
/// Used by modal keystroke interceptors (such as the layout editor) to route only
/// standard lifecycle commands without allowing unrelated `Cmd` shortcuts through.
pub(crate) fn action_for_keystroke(keystroke: &Keystroke) -> Option<Box<dyn Action>> {
    let m = &keystroke.modifiers;
    if !m.platform || m.number_of_modifiers() != 1 {
        return None;
    }
    match keystroke.key.as_str() {
        "q" => Some(Box::new(Quit)),
        "h" => Some(Box::new(Hide)),
        "m" => Some(Box::new(Minimize)),
        _ => None,
    }
}

/// Builds the localized macOS menu bar definition.
fn menus() -> Vec<Menu> {
    vec![
        Menu::new("ArkeX").items([
            MenuItem::action(t!("app_menu.hide").into_owned(), Hide),
            MenuItem::separator(),
            MenuItem::action(t!("tray.quit").into_owned(), Quit),
        ]),
        Menu::new(t!("app_menu.window").into_owned()).items([MenuItem::action(
            t!("window.minimize").into_owned(),
            Minimize,
        )]),
    ]
}

/// Registers the macOS menu-bar action handlers once and installs the menu bar.
pub(crate) fn init(cx: &mut App) {
    if !cx.has_global::<Installed>() {
        cx.set_global(Installed);
        // Defer quit and minimize until the dispatching window borrow finishes so
        // `finish_first` can close the active window and `minimize_window` can
        // re-enter it cleanly.
        cx.on_action(|_: &Quit, cx| {
            cx.defer(|cx| {
                crate::update_quiet::quit(crate::update_quiet::QuitReason::User, cx);
            });
        });
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &Minimize, cx| {
            let Some(window) = cx.active_window() else {
                return;
            };
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, _| window.minimize_window());
            });
        });
    }
    refresh(cx);
}

/// Rebuilds the macOS menu bar after a locale change if already installed.
pub(crate) fn refresh(cx: &App) {
    if cx.has_global::<Installed>() {
        cx.set_menus(menus());
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Action, Keystroke, OperatingSystem, OwnedMenuItem, TestAppContext};

    use super::*;

    #[test]
    fn exact_chords_match_only_app_menu_actions() {
        let parse = |chord| Keystroke::parse_with_os(chord, OperatingSystem::Mac).unwrap();

        assert!(action_for_keystroke(&parse("cmd-q")).is_some_and(|a| a.partial_eq(&Quit)));
        assert!(action_for_keystroke(&parse("cmd-h")).is_some_and(|a| a.partial_eq(&Hide)));
        assert!(action_for_keystroke(&parse("cmd-m")).is_some_and(|a| a.partial_eq(&Minimize)));

        for ignored in [
            "cmd-w",
            "cmd-f",
            "cmd-l",
            "cmd-shift-q",
            "alt-cmd-h",
            "ctrl-q",
            "ctrl-cmd-m",
            "fn-cmd-q",
            "q",
        ] {
            assert!(
                action_for_keystroke(&parse(ignored)).is_none(),
                "{ignored} must not match an app-menu shortcut"
            );
        }
    }

    #[gpui::test]
    fn menu_entries_bindings_and_availability(cx: &mut TestAppContext) {
        let check_bindings = |cx: &App| {
            let map = cx.key_bindings();
            let map = map.borrow();
            for (action, expected) in [
                (&Quit as &dyn Action, "cmd-q"),
                (&Hide as &dyn Action, "cmd-h"),
                (&Minimize as &dyn Action, "cmd-m"),
            ] {
                let bound: Vec<String> = map
                    .bindings_for_action(action)
                    .map(|b| b.keystrokes()[0].unparse(OperatingSystem::Mac))
                    .collect();
                assert_eq!(bound, vec![expected.to_owned()]);
            }
        };
        cx.update(|cx| {
            let store = crate::settings::SettingsStore::init(None, cx);
            crate::commands::init(&store, cx);
            init(cx);
            // Repeated init stays idempotent.
            init(cx);

            assert!(cx.is_action_available(&Quit));
            assert!(cx.is_action_available(&Hide));
            assert!(cx.is_action_available(&Minimize));

            let menus = cx.get_menus().expect("menus installed");
            assert_eq!(menus.len(), 2);
            assert_eq!(menus[0].name.as_ref(), "ArkeX");
            assert_eq!(menus[1].name.as_ref(), t!("app_menu.window").as_ref());

            let app_items = &menus[0].items;
            assert_eq!(app_items.len(), 3);
            assert!(matches!(
                &app_items[0],
                OwnedMenuItem::Action { name, action, .. }
                    if name == t!("app_menu.hide").as_ref() && action.partial_eq(&Hide)
            ));
            assert!(matches!(&app_items[1], OwnedMenuItem::Separator));
            assert!(matches!(
                &app_items[2],
                OwnedMenuItem::Action { name, action, .. }
                    if name == t!("tray.quit").as_ref() && action.partial_eq(&Quit)
            ));

            let window_items = &menus[1].items;
            assert_eq!(window_items.len(), 1);
            assert!(matches!(
                &window_items[0],
                OwnedMenuItem::Action { name, action, .. }
                    if name == t!("window.minimize").as_ref() && action.partial_eq(&Minimize)
            ));

            check_bindings(cx);
            store.update(cx, |s, cx| {
                s.update(
                    |st| {
                        st.shortcuts
                            .insert("new_tab".to_owned(), vec!["ctrl-alt-t".to_owned()]);
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(
                cx.key_bindings()
                    .borrow()
                    .bindings_for_action(&crate::workspace::NewTab)
                    .any(
                        |binding| binding.keystrokes()[0].unparse(OperatingSystem::Mac)
                            == "ctrl-alt-t"
                    )
            );
            check_bindings(cx);
        });
    }
}
