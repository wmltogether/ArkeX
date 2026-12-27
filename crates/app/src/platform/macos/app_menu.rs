// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Native macOS application menu bar and standard lifecycle shortcuts.

use gpui::{
    Action, App, Global, KeyBinding, Keystroke, Menu, MenuItem, OsAction, PromptButton,
    PromptLevel, Window, actions,
};
use objc2::MainThreadMarker;
use objc2_app_kit::NSApplication;
use objc2_foundation::NSString;
use rust_i18n::t;

use crate::explorer::ops;
use crate::{explorer, text_input, workspace};

actions!(
    app_menu,
    [
        About,
        SystemInformation,
        CloseSystemInformation,
        EmptyTrash,
        Quit,
        Hide,
        Minimize,
        Zoom,
        FullScreen,
        Redo
    ]
);

pub(crate) fn restore_window(window: &mut gpui::Window) {
    if window.is_fullscreen() {
        window.toggle_fullscreen();
    } else if window.is_maximized() {
        window.zoom_window();
    }
}

/// Marks that global app-menu action handlers are registered on this [`App`].
struct Installed {
    emptying: bool,
}

impl Global for Installed {}

/// Binds the macOS main-menu lifecycle shortcuts with no context restriction so they
/// work across focused controls (including text inputs) and populate AppKit menu
/// key equivalents.
pub(crate) fn bind_keys(cx: &mut App) {
    super::system_info::bind_keys(cx);
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("escape", CloseSystemInformation, Some("SystemInfo")),
        KeyBinding::new("cmd-w", CloseSystemInformation, Some("SystemInfo")),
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

fn item(label: &str, action: impl Action) -> MenuItem {
    MenuItem::action(t!(label).into_owned(), action)
}

fn menus() -> Vec<Menu> {
    vec![
        Menu::new("ArkeX").items([
            item("app_menu.about", About),
            MenuItem::separator(),
            item("app_menu.system_info", SystemInformation),
            MenuItem::action(
                format!("{}…", t!("settings.title")),
                workspace::OpenSettings,
            ),
            MenuItem::action(format!("{}…", t!("app_menu.empty")), EmptyTrash),
            MenuItem::separator(),
            item("app_menu.hide", Hide),
            MenuItem::separator(),
            item("tray.quit", Quit),
        ]),
        Menu::new(t!("app_menu.file").into_owned()).items([
            item("cmd.new_window", workspace::NewWindow),
            item("cmd.new_tab", workspace::NewTab),
            item("cmd.new_folder", ops::NewFolder),
            MenuItem::separator(),
            item("menu.open", explorer::OpenSelected),
            item("cmd.open_in_new_tab", explorer::OpenInNewTab),
            item("cmd.open_terminal", workspace::OpenTerminal),
            MenuItem::separator(),
            item("cmd.close_tab", workspace::CloseTab),
            MenuItem::separator(),
            item("app_menu.get_info", explorer::ShowProperties),
            item("cmd.rename", ops::RenameFile),
            item("cmd.quick_look", explorer::SpacePreview),
            item("cmd.add_to_shelf", explorer::AddToShelf),
        ]),
        Menu::new(t!("app_menu.edit").into_owned()).items([
            item("cmd.undo", text_input::Undo),
            item("cmd.redo", Redo),
            MenuItem::separator(),
            MenuItem::os_action(t!("cmd.cut").into_owned(), text_input::Cut, OsAction::Cut),
            MenuItem::os_action(
                t!("cmd.copy").into_owned(),
                text_input::Copy,
                OsAction::Copy,
            ),
            MenuItem::os_action(
                t!("cmd.paste").into_owned(),
                text_input::Paste,
                OsAction::Paste,
            ),
            item("cmd.copy_as_path", explorer::CopyAsPath),
            MenuItem::os_action(
                t!("cmd.select_all").into_owned(),
                text_input::SelectAll,
                OsAction::SelectAll,
            ),
            MenuItem::separator(),
            item("cmd.focus_search", explorer::FocusSearch),
        ]),
        Menu::new(t!("app_menu.view").into_owned()).items([
            item("cmd.view_icons", explorer::ViewIcons),
            item("cmd.view_details", explorer::ViewDetails),
            item("cmd.view_list", explorer::ViewList),
            item("cmd.view_columns", explorer::ViewColumns),
            item("cmd.view_photos", explorer::ViewPhotos),
            MenuItem::separator(),
            item("cmd.toggle_sidebar", workspace::ToggleSidebar),
            item("cmd.toggle_hidden", explorer::ToggleHidden),
            item("cmd.toggle_extensions", explorer::ToggleExtensions),
            item("cmd.refresh", explorer::Refresh),
            MenuItem::separator(),
            item("app_menu.fullscreen", FullScreen),
        ]),
        Menu::new(t!("app_menu.go").into_owned()).items([
            item("cmd.go_back", explorer::GoBack),
            item("cmd.go_forward", explorer::GoForward),
            item("cmd.go_up", explorer::GoUp),
            MenuItem::separator(),
            item("cmd.go_home", workspace::GoHome),
            item("cmd.go_to_folder", workspace::OpenPalette),
            item("cmd.focus_path_bar", explorer::FocusPathBar),
        ]),
        Menu::new(t!("app_menu.window").into_owned()).items([
            item("window.minimize", Minimize),
            item("app_menu.zoom", Zoom),
            MenuItem::separator(),
            item("cmd.prev_tab", workspace::PrevTab),
            item("cmd.next_tab", workspace::NextTab),
            item("cmd.reopen_closed_tab", workspace::ReopenClosedTab),
        ]),
        Menu::new(t!("app_menu.help").into_owned()).items([
            item("cmd.open_setup_guide", workspace::OpenSetupGuide),
            item("cmd.command_palette", workspace::OpenCommandPalette),
        ]),
    ]
}

// Text fields consume these actions first. Only a focused file list should
// translate an unhandled Edit command into a file operation.
pub(crate) fn file_list_actions(list: gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div> {
    use gpui::InteractiveElement as _;
    list.on_action(|_: &text_input::Copy, w, cx| w.dispatch_action(Box::new(ops::CopyFiles), cx))
        .on_action(|_: &text_input::Cut, w, cx| w.dispatch_action(Box::new(ops::CutFiles), cx))
        .on_action(|_: &text_input::Paste, w, cx| w.dispatch_action(Box::new(ops::PasteFiles), cx))
        .on_action(|_: &text_input::Undo, w, cx| w.dispatch_action(Box::new(ops::UndoFileOp), cx))
        .on_action(|_: &Redo, w, cx| w.dispatch_action(Box::new(ops::RedoFileOp), cx))
        .on_action(|_: &text_input::SelectAll, w, cx| {
            w.dispatch_action(Box::new(explorer::SelectAll), cx);
        })
}

fn with_window(cx: &mut App, apply: fn(&Window)) {
    if let Some(handle) = cx.active_window() {
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| apply(window));
        });
    }
}

fn request_empty_trash(cx: &mut App, empty: fn() -> std::io::Result<()>) {
    let Some(handle) = cx.active_window() else {
        return;
    };
    if cx.global::<Installed>().emptying {
        return;
    }
    cx.global_mut::<Installed>().emptying = true;
    cx.spawn(async move |cx| {
        let answer = handle.update(cx, |_, window, cx| {
            window.prompt(
                PromptLevel::Warning,
                &t!("app_menu.empty"),
                Some(&t!("app_menu.empty_warning")),
                &[
                    PromptButton::cancel(t!("confirm.cancel").into_owned()),
                    PromptButton::new(t!("app_menu.empty").into_owned()),
                ],
                cx,
            )
        });
        if let Ok(answer) = answer
            && matches!(answer.await, Ok(1))
            && let Err(error) = cx.background_executor().spawn(async move { empty() }).await
        {
            let message = if error.kind() == std::io::ErrorKind::PermissionDenied {
                t!("app_menu.empty_denied")
            } else {
                t!("app_menu.empty_failed")
            };
            let _ = handle.update(cx, |_, window, cx| {
                drop(window.prompt(
                    PromptLevel::Warning,
                    &message,
                    None,
                    &[PromptButton::ok(t!("window.close").into_owned())],
                    cx,
                ));
            });
        }
        cx.update(|cx| cx.global_mut::<Installed>().emptying = false);
    })
    .detach();
}

/// Registers the macOS menu-bar action handlers once and installs the menu bar.
pub(crate) fn init(cx: &mut App) {
    if !cx.has_global::<Installed>() {
        cx.set_global(Installed { emptying: false });
        cx.on_action(|_: &About, cx| {
            cx.defer(|_| {
                if let Some(mtm) = MainThreadMarker::new() {
                    NSApplication::sharedApplication(mtm).orderFrontStandardAboutPanel(None);
                }
            });
        });
        cx.on_action(|_: &SystemInformation, cx| {
            cx.defer(super::system_info::open);
        });
        cx.on_action(|_: &EmptyTrash, cx| {
            request_empty_trash(cx, arke_platform::macos::fileops::empty_trash);
        });
        cx.on_action(|_: &Quit, cx| {
            cx.defer(|cx| {
                crate::update_quiet::quit(crate::update_quiet::QuitReason::User, cx);
            });
        });
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &Minimize, cx| with_window(cx, Window::minimize_window));
        cx.on_action(|_: &Zoom, cx| with_window(cx, Window::zoom_window));
        cx.on_action(|_: &FullScreen, cx| with_window(cx, Window::toggle_fullscreen));
        let settings = crate::settings::SettingsStore::global(cx);
        let mut shortcuts = settings.read(cx).settings.shortcuts.clone();
        cx.observe(&settings, move |store, cx| {
            let current = &store.read(cx).settings.shortcuts;
            if *current != shortcuts {
                shortcuts.clone_from(current);
                cx.defer(|cx| refresh(cx));
            }
        })
        .detach();
    }
    refresh(cx);
}

pub(crate) fn refresh(cx: &App) {
    if !cx.has_global::<Installed>() {
        return;
    }
    cx.set_menus(menus());
    if !cx.is_test()
        && let Some(mtm) = MainThreadMarker::new()
    {
        let app = NSApplication::sharedApplication(mtm);
        if let Some(bar) = app.mainMenu() {
            // GPUI recognizes the Window menu only by its English title.
            let submenu = |name: &str| bar.itemWithTitle(&NSString::from_str(name))?.submenu();
            app.setWindowsMenu(submenu(&t!("app_menu.window")).as_deref());
            app.setHelpMenu(submenu(&t!("app_menu.help")).as_deref());
        }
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
    fn empty_trash_requires_confirmation_and_reports_automation_denial(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(Installed { emptying: false }));
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            window.activate_window();
            request_empty_trash(cx, || panic!("cancelled"));
            request_empty_trash(cx, || panic!("duplicate request"));
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer(&t!("confirm.cancel"));
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        cx.update(|_, cx| {
            assert!(!cx.global::<Installed>().emptying);
            request_empty_trash(cx, || Err(std::io::ErrorKind::PermissionDenied.into()));
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer(&t!("app_menu.empty"));
        cx.run_until_parked();
        assert_eq!(cx.pending_prompt().unwrap().0, t!("app_menu.empty_denied"));
        cx.simulate_prompt_answer(&t!("window.close"));
    }

    #[gpui::test]
    fn system_information_sits_between_about_and_settings(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = crate::settings::SettingsStore::init(None, cx);
            crate::commands::init(&store, cx);
            init(cx);
            let menus = cx.get_menus().unwrap();
            let items = &menus[0].items;
            let at = |matches: fn(&OwnedMenuItem) -> bool| {
                items.iter().position(matches).expect("app menu item")
            };
            let about = at(|item| matches!(item, OwnedMenuItem::Action { action, .. } if action.partial_eq(&About)));
            let info = at(|item| matches!(item, OwnedMenuItem::Action { name, action, .. }
                if *name == t!("app_menu.system_info") && action.partial_eq(&SystemInformation)));
            let settings = at(|item| matches!(item, OwnedMenuItem::Action { action, .. }
                if action.partial_eq(&crate::workspace::OpenSettings)));
            assert!(about < info, "System Information comes after About ArkeX");
            assert!(info < settings, "System Information comes before Settings");
            assert!(cx.is_action_available(&SystemInformation));
        });
    }

    #[gpui::test]
    fn settings_menu_uses_the_workspace_action(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = crate::settings::SettingsStore::init(None, cx);
            crate::commands::init(&store, cx);
            init(cx);
            let menus = cx.get_menus().unwrap();
            assert!(menus[0].items.iter().any(|item| matches!(item,
                OwnedMenuItem::Action { name, action, .. }
                    if *name == format!("{}…", t!("settings.title")) && action.partial_eq(&crate::workspace::OpenSettings)
            )), "the app menu exposes the existing Settings action");
        });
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
            assert_eq!(menus.len(), 7);
            assert_eq!(menus[0].name.as_ref(), "ArkeX");
            for (menu, key) in menus[1..]
                .iter()
                .zip(["file", "edit", "view", "go", "window", "help"])
            {
                let key = format!("app_menu.{key}");
                assert_eq!(menu.name.as_ref(), t!(&key).as_ref());
            }
            for (index, expected) in [
                (0, &About as &dyn Action),
                (0, &EmptyTrash),
                (0, &Hide),
                (0, &Quit),
                (1, &explorer::ShowProperties),
                (2, &text_input::Copy),
                (3, &explorer::ViewColumns),
                (4, &explorer::GoBack),
                (5, &Minimize),
                (6, &workspace::OpenSetupGuide),
            ] {
                assert!(menus[index].items.iter().any(|item| matches!(item,
                    OwnedMenuItem::Action { action, .. } if action.partial_eq(expected))));
            }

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
