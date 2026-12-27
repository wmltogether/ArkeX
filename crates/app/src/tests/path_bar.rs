// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: the path bar: typed paths, suggestions, its menu and commands.

use super::*;
use crate::settings::SettingsStore;

#[gpui::test]
fn path_examples_follow_the_platform_when_the_field_is_reopened(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir("/fixture", Vec::new());
    let (_view, cx) = setup(cx, fs, Arc::default(), "/fixture");
    screen::connect(cx);
    cx.dispatch_action(FocusPathBar);
    for _ in 0..2 {
        cx.run_until_parked();
        let (example, home) = if cfg!(windows) {
            (r"C:\Windows", "%USERPROFILE%")
        } else {
            ("/usr", "~")
        };
        let expected = t!("path.placeholder", example = example, home = home);
        let screen = screen::Screen::read(cx);
        assert!(
            screen.with_role("TextInput").any(|n| n.label() == expected),
            "{expected}"
        );
        assert!(!expected.contains("%{"), "{expected}");
        if cfg!(windows) {
            assert!(expected.contains(r"C:\Windows") && expected.contains("%USERPROFILE%"));
        } else {
            assert!(expected.contains("/usr") && expected.contains('~'));
            assert!(!expected.contains("USERPROFILE") && !expected.contains("C:"));
        }
        cx.simulate_keystrokes("escape");
        cx.dispatch_action(FocusPathBar);
    }
}

/// Whether a path is being typed: the address bar holds a text field in place of the folder's
/// levels, as a screen reader finds it.
pub(super) fn editing_path(cx: &mut VisualTestContext) -> bool {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let address = t!("a11y.address");
    screen
        .with_role("Toolbar")
        .filter(|bar| bar.label() == address)
        .any(|bar| bar.descendants().iter().any(|n| n.role() == "TextInput"))
}

/// The folder levels the address bar shows, left to right, as a screen reader reads them (the
/// links in it; the levels folded into "…" aren't among them).
pub(super) fn crumbs(cx: &mut VisualTestContext) -> Vec<String> {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let address = t!("a11y.address");
    screen
        .in_order()
        .into_iter()
        .filter(|bar| bar.role() == "Toolbar" && bar.label() == address)
        .flat_map(|bar| bar.descendants())
        .filter(|n| n.role() == "Link")
        .map(|n| n.label().to_owned())
        .collect()
}

/// #1627: a web page's address goes to the browser, as in File Explorer, as it was typed. Arke
/// doesn't take it for a WebDAV folder, and asks that site for nothing, also while it is typed. A
/// saved WebDAV server's address and one with a user name still open here.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_web_address_opens_in_the_browser(cx: &mut TestAppContext) {
    let opened = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| crate::workspace::update_page::opened_urls_for_test(cx))
    };
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 1);
    for dav in [
        "https://nas.example.com/files",
        "https://u@box.example.com/d",
    ] {
        fs.insert_many(dav, 2);
    }
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\home");
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.save_remote_place(crate::settings::RemotePlace {
                        url: PathBuf::from("https://nas.example.com"),
                        key_file: None,
                        other: serde_json::Map::default(),
                    });
                },
                cx,
            );
        });
    });

    let page = "https://pan.example.com/d/tools/a%20b-1.39.7z?sign=x%25y&t=1#top";
    cx.dispatch_action(FocusPathBar);
    cx.simulate_input(page);
    // Long enough for a folder to be listed for the suggestions.
    for _ in 0..20 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    view.read_with(cx, |v, _| {
        let from = v.suggestions_from();
        assert!(
            !from.is_some_and(arke_core::remote::is_remote),
            "asked the site for its folders: {from:?}"
        );
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(opened(cx), [page]);
    assert!(!editing_path(cx));
    view.read_with(cx, |v, _| {
        assert_eq!(v.current_path(), Some(Path::new(r"C:\home")));
        assert!(v.error.is_none() && v.failed.is_none());
    });

    for dav in [
        "https://nas.example.com/files",
        "https://u@box.example.com/d",
    ] {
        cx.dispatch_action(FocusPathBar);
        cx.simulate_input(dav);
        cx.simulate_keystrokes("enter");
        wait_until(cx, &view, dav, loaded(dav));
    }
    assert_eq!(opened(cx).len(), 1, "no browser for those");
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn path_bar_expands_environment_variables(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 1);
    fs.insert_many(r"C:\home\Desktop", 4);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\");
    cx.dispatch_action(FocusPathBar);
    cx.simulate_input(r"%HOME%\Desktop");
    cx.simulate_keystrokes("enter");
    wait_until(
        cx,
        &view,
        "path with environment variable",
        loaded(r"C:\home\Desktop"),
    );
}

/// Path bar autocomplete lists matching folders (not files); Down selects, Tab completes, Enter
/// goes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn path_bar_suggests_folders(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\p",
        vec![
            dir("Docs"),
            dir("Downloads"),
            dir("music"),
            file("do.txt", 1),
        ],
    );
    fs.insert_many(r"C:\p\Docs", 1);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_keystrokes(super::explorer_shortcut("focus_path_bar"));
    assert!(super::path_bar::editing_path(cx));
    cx.simulate_input(r"C:\p\do");
    wait_until(cx, &view, "suggestions", |v| {
        v.suggestion_names() == ["Docs", "Downloads"]
    });
    cx.simulate_keystrokes("down tab");
    assert_eq!(view.update(cx, |v, cx| v.path_text(cx)), r"C:\p\Docs\");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "go", loaded(r"C:\p\Docs"));
    assert!(!super::path_bar::editing_path(cx));
}

#[cfg(unix)]
#[gpui::test]
fn posix_path_completion_preserves_literal_backslashes_and_appends_a_slash(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir("/p", vec![dir(r"資料\Draft")]);
    fs.insert_dir(r"/p/資料\Draft", Vec::new());
    let (view, cx) = setup(cx, fs, Arc::default(), "/p");
    wait_until(cx, &view, "load", loaded("/p"));
    cx.simulate_keystrokes(super::explorer_shortcut("focus_path_bar"));
    cx.simulate_input("/p/資");
    wait_until(cx, &view, "suggestions", |v| {
        v.suggestion_names() == [r"資料\Draft"]
    });
    cx.simulate_keystrokes("down tab");
    assert_eq!(view.update(cx, |v, cx| v.path_text(cx)), "/p/資料\\Draft/");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "completed folder", loaded(r"/p/資料\Draft"));
}

#[gpui::test]
fn remote_path_completion_uses_url_separators(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir("sftp://host/p", vec![dir("Docs")]);
    fs.insert_dir("sftp://host/p/Docs", Vec::new());
    let (view, cx) = setup(cx, fs, Arc::default(), "sftp://host/p");
    wait_until(cx, &view, "remote folder", loaded("sftp://host/p"));
    cx.simulate_keystrokes(super::explorer_shortcut("focus_path_bar"));
    cx.simulate_input("sftp://host/p/D");
    wait_until(cx, &view, "remote suggestions", |view| {
        view.suggestion_names() == ["Docs"]
    });
    cx.simulate_keystrokes("down tab");
    assert_eq!(
        view.update(cx, |view, cx| view.path_text(cx)),
        "sftp://host/p/Docs/"
    );
    cx.simulate_keystrokes("enter");
    wait_until(
        cx,
        &view,
        "completed remote folder",
        loaded("sftp://host/p/Docs"),
    );
}

/// #2571: Tab after a folder's whole name goes on into it, listing what's in it, rather than
/// moving to the next button, or completing a longer name that starts the same.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn tab_after_a_whole_name_goes_on_into_the_folder(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\p",
        vec![dir("Docs"), dir("Docs (old)"), dir("Offline")],
    );
    fs.insert_dir(r"C:\p\Docs", vec![dir("letters")]);
    fs.insert_dir(r"C:\p\Offline", vec![dir("cache")]);
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_input(r"C:\p\offline");
    wait_until(cx, &view, "the folder is listed", |v| {
        v.suggestions_from() == Some(Path::new(r"C:\p"))
    });
    cx.simulate_keystrokes("tab");
    assert_eq!(view.update(cx, |v, cx| v.path_text(cx)), r"C:\p\Offline\");
    wait_until(cx, &view, "what's in it", |v| {
        v.suggestion_names() == ["cache"]
    });

    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input(r"C:\p\docs");
    wait_until(cx, &view, "the longer name", |v| {
        v.suggestion_names() == ["Docs (old)"]
    });
    cx.simulate_keystrokes("tab");
    assert_eq!(view.update(cx, |v, cx| v.path_text(cx)), r"C:\p\Docs\");
    wait_until(cx, &view, "what's in it", |v| {
        v.suggestion_names() == ["letters"]
    });
}

/// Ctrl+Shift+C copies selected paths quoted, one per line, or the current folder if nothing is
/// selected (network locations start with \). The path bar menu has copy address (unquoted), copy
/// as path, edit address and clear history.
#[cfg(windows)]
#[gpui::test]
#[cfg_attr(not(windows), ignore = "UNC paths")]
fn copy_as_path_and_the_path_bar_menu(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"\\nas\share", vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"\\nas\share");
    wait_until(cx, &view, "load", loaded(r"\\nas\share"));
    let copied = |shell: &FakeShell| shell.clipboard_text.lock().clone();

    // Nothing selected: the current folder.
    cx.simulate_keystrokes(super::explorer_shortcut("copy_as_path"));
    wait_shell("copy", || copied(&shell).is_some());
    assert_eq!(copied(&shell).as_deref(), Some(r#""\\nas\share""#));

    // Two selected: one per line.
    *shell.clipboard_text.lock() = None;
    cx.simulate_keystrokes(&format!(
        "down shift-down {}",
        super::explorer_shortcut("copy_as_path")
    ));
    wait_shell("copy selection", || copied(&shell).is_some());
    assert_eq!(
        copied(&shell).as_deref(),
        Some(concat!(
            r#""\\nas\share\a.txt""#,
            "\r\n",
            r#""\\nas\share\b.txt""#
        ))
    );

    // Path bar context menu.
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_path_menu(gpui::point(gpui::px(300.), gpui::px(20.)), window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        menu_labels(&view, cx).unwrap(),
        [
            t!("menu.copy_address"),
            t!("menu.copy_as_path"),
            t!("menu.edit_address"),
            "—".into(),
            t!("menu.clear_history"),
        ]
    );
    *shell.clipboard_text.lock() = None;
    run_command(&view, cx, MenuCommand::CopyAddress);
    wait_shell("copy address", || copied(&shell).is_some());
    assert_eq!(
        copied(&shell).as_deref(),
        Some(r"\\nas\share"),
        "address should not be quoted"
    );

    cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .state
            .change(|st| st.recent = vec![PathBuf::from(r"C:\x")]);
    });
    let open_menu = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.open_path_menu(gpui::point(gpui::px(300.), gpui::px(20.)), window, cx);
            });
        });
    };
    open_menu(cx);
    run_command(&view, cx, MenuCommand::ClearHistory);
    cx.update(|_, cx| {
        assert!(
            SettingsStore::global(cx)
                .read(cx)
                .state
                .get()
                .recent
                .is_empty()
        );
    });
    open_menu(cx);
    run_command(&view, cx, MenuCommand::EditAddress);
    assert!(super::path_bar::editing_path(cx));
}

#[cfg(unix)]
#[gpui::test]
fn posix_copy_path_and_address_preserve_literal_names(cx: &mut TestAppContext) {
    let folder = "/資料 folder";
    let fs = FakeFs::new();
    fs.insert_dir(
        folder,
        vec![file(r"a\b.txt", 1), file("b \"quote\".txt", 1)],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), folder);
    wait_until(cx, &view, "native folder loaded", loaded(folder));
    cx.simulate_keystrokes(super::explorer_shortcut("copy_as_path"));
    wait_shell("current path copied", || {
        shell.clipboard_text.lock().is_some()
    });
    assert_eq!(shell.clipboard_text.lock().take().as_deref(), Some(folder));

    cx.simulate_keystrokes("down shift-down");
    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::CopyPath);
    wait_shell("paths copied", || shell.clipboard_text.lock().is_some());
    assert_eq!(
        shell.clipboard_text.lock().take().as_deref(),
        Some("/資料 folder/a\\b.txt\n/資料 folder/b \"quote\".txt")
    );

    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.details_tree = true, cx);
        });
    });
    right_click(&view, cx, Some(0));
    assert!(
        menu_labels(&view, cx)
            .unwrap()
            .contains(&t!("menu.copy_relative_path").into_owned())
    );
    run_command(&view, cx, MenuCommand::CopyRelativePath);
    wait_shell("relative paths copied", || {
        shell.clipboard_text.lock().is_some()
    });
    assert_eq!(
        shell.clipboard_text.lock().take().as_deref(),
        Some("a\\b.txt\nb \"quote\".txt")
    );

    view.update_in(cx, |v, window, cx| {
        v.open_path_menu(gpui::point(gpui::px(300.), gpui::px(20.)), window, cx);
    });
    run_command(&view, cx, MenuCommand::CopyAddress);
    wait_shell("address copied", || shell.clipboard_text.lock().is_some());
    assert_eq!(shell.clipboard_text.lock().take().as_deref(), Some(folder));
}

/// Commands like cmd, powershell or `code .` typed in the path bar run in the current folder (like
/// Explorer). A name matching a subfolder navigates into it instead.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn typing_a_command_in_the_path_bar_runs_it_here(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("docs"), file("a.txt", 1)]);
    fs.insert_dir(r"C:\p\docs", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    let ran = |shell: &FakeShell| shell.ran.lock().clone();

    cx.dispatch_action(FocusPathBar);
    cx.simulate_input("cmd");
    cx.simulate_keystrokes("enter");
    wait_shell("run cmd", || !ran(&shell).is_empty());
    assert_eq!(ran(&shell), [("cmd".to_string(), PathBuf::from(r"C:\p"))]);
    assert!(!super::path_bar::editing_path(cx));

    cx.dispatch_action(FocusPathBar);
    cx.simulate_input("code .");
    cx.simulate_keystrokes("enter");
    wait_shell("run code", || ran(&shell).len() == 2);
    assert_eq!(ran(&shell)[1].0, "code .");

    // A folder name navigates in instead of running.
    cx.dispatch_action(FocusPathBar);
    cx.simulate_input("docs");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "enter docs", loaded(r"C:\p\docs"));
    assert_eq!(ran(&shell).len(), 2);
}

/// #504: a place only File Explorer shows (a Control Panel page typed as Explorer shows it, a
/// `shell:` folder, a `::{CLSID}` object) is handed to File Explorer as typed; the folder stays.
/// Names that are in this folder never ask the shell.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn shell_places_typed_in_the_path_bar_open_in_file_explorer(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("docs")]);
    fs.insert_dir(r"C:\p\docs", vec![]);
    let shell = Arc::new(FakeShell::default());
    let panel = r"Control Panel\Network and Internet\Network Connections";
    shell.namespace_paths.lock().push(panel.to_owned());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    let opened = |shell: &FakeShell| shell.namespace_opened.lock().clone();

    cx.dispatch_action(FocusPathBar);
    cx.simulate_input(panel);
    cx.simulate_keystrokes("enter");
    wait_shell("control panel page", || opened(&shell).len() == 1);
    assert_eq!(opened(&shell), [panel]);
    assert!(!super::path_bar::editing_path(cx));

    let games = "shell:::{ED228FDF-9EA8-4870-83B1-96B02CFE0D52}";
    cx.dispatch_action(FocusPathBar);
    cx.simulate_input(games);
    cx.simulate_keystrokes("enter");
    wait_shell("shell object", || opened(&shell).len() == 2);
    assert_eq!(opened(&shell)[1], games);

    // The bare object, as Explorer's address bar takes it, is opened as `shell:` + it.
    cx.dispatch_action(FocusPathBar);
    cx.simulate_input("::{ED228FDF-9EA8-4870-83B1-96B02CFE0D52}");
    cx.simulate_keystrokes("enter");
    wait_shell("bare object", || opened(&shell).len() == 3);
    assert_eq!(opened(&shell)[2], games);

    // A folder here is still opened here, and the shell is not asked.
    cx.dispatch_action(FocusPathBar);
    cx.simulate_input("docs");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "enter docs", loaded(r"C:\p\docs"));
    assert_eq!(opened(&shell).len(), 3);
}

/// The path bar's list of recent locations: Alt+Down in the box (or the button at the bar's end)
/// opens the folders visited or typed lately, newest first and each once, the keyboard on the
/// list; Enter on one goes there; its last row forgets them all.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
fn the_path_bar_lists_recent_locations(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b", r"C:\c"] {
        fs.insert_many(dir, 1);
    }
    let (view, cx) = setup(cx, fs, Arc::default(), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    // The settings keep spellings apart; the list shows a place once.
    cx.update(|_, cx| {
        SettingsStore::global(cx).read(cx).state.change(|st| {
            st.recent = [r"C:\c", r"C:\b", r"c:\B\", r"C:\a"]
                .map(PathBuf::from)
                .to_vec();
        });
    });
    let rows = |view: &Entity<Explorer>, cx: &mut VisualTestContext| {
        view.update(cx, |v, _| v.path_popup_rows_for_test())
            .map(|rows| rows.into_iter().map(|row| row.0).collect::<Vec<_>>())
    };

    cx.dispatch_action(FocusPathBar);
    cx.simulate_keystrokes("alt-down");
    cx.run_until_parked();
    assert_eq!(
        rows(&view, cx),
        Some(vec![
            r"C:\c".to_owned(),
            r"C:\b".to_owned(),
            r"C:\a".to_owned(),
            t!("menu.clear_history").into_owned(),
        ])
    );
    assert!(
        !super::path_bar::editing_path(cx),
        "the list takes the keyboard from the box"
    );

    // Down to the second row, Enter: there.
    cx.simulate_keystrokes("down down enter");
    wait_until(cx, &view, "a recent folder", loaded(r"C:\b"));
    assert_eq!(rows(&view, cx), None, "the list closed");

    // F4 opens it too; the last row forgets the locations.
    cx.dispatch_action(FocusPathBar);
    cx.simulate_keystrokes("f4");
    cx.run_until_parked();
    assert_eq!(rows(&view, cx).map(|r| r.len()), Some(4));
    cx.simulate_keystrokes("up enter");
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(
            SettingsStore::global(cx)
                .read(cx)
                .state
                .get()
                .recent
                .is_empty()
        );
    });
    cx.dispatch_action(FocusPathBar);
    cx.simulate_keystrokes("alt-down");
    cx.run_until_parked();
    assert_eq!(rows(&view, cx), Some(Vec::new()), "nothing to list");
}

/// #479: Home has the path bar too, reading "Home". Ctrl+L there edits it with an empty box and
/// Home stays; Esc gives the keyboard back to Home with nothing changed; a click on the bar's
/// blank end edits it as on a folder; a path typed there and Enter opens it in this tab, Home
/// giving way, and Back comes back to Home.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn home_has_the_path_bar(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\t", 1);
    fs.insert_many(r"C:\Work\Reports", 2);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\t");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\t"));
    let refresh = |cx: &mut VisualTestContext| {
        for _ in 0..3 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
    };
    let page = shown_page;
    let stop = super::sidebar_keys::keyboard_stop;
    let editing = editing_path;
    let home = Some(t!("home.title").into_owned());

    open_home(cx, false);
    refresh(cx);
    assert_eq!(page(cx), home);
    assert!(
        cx.debug_bounds("home-path-row").is_some(),
        "Home has the row"
    );
    assert!(
        cx.debug_bounds("crumb-home").is_some(),
        "the bar reads Home"
    );
    assert_eq!(stop(cx), "list0", "the page has the keyboard");

    // Ctrl+L: an empty box with the keyboard in it, Home still shown.
    cx.simulate_keystrokes(super::explorer_shortcut("focus_path_bar"));
    refresh(cx);
    assert!(editing(cx));
    assert_eq!(view.update(cx, |v, cx| v.path_text(cx)), "");
    assert_eq!(stop(cx), "path");
    assert_eq!(page(cx), home, "Home stays");

    // Esc: back to Home with the keyboard, nothing opened.
    cx.simulate_input(r"C:\Wo");
    cx.simulate_keystrokes("escape");
    refresh(cx);
    assert!(!editing(cx));
    assert_eq!(page(cx), home);
    assert_eq!(stop(cx), "list0", "the keyboard is back on Home");
    assert_eq!(
        view.update(cx, |v, _| v.current_path().map(Path::to_path_buf)),
        Some(PathBuf::from(r"C:\t")),
        "the folder under Home is as it was"
    );

    // A click on the blank end edits it, as on a folder page.
    let blank = cx
        .debug_bounds("path-blank")
        .expect("the blank end is drawn");
    cx.simulate_click(blank.center(), gpui::Modifiers::none());
    refresh(cx);
    assert!(editing(cx), "a click edits the path");
    cx.simulate_keystrokes("escape");
    refresh(cx);
    assert!(!editing(cx));
    assert_eq!(page(cx), home);

    // A path typed and Enter: the folder opens in this tab and Home gives way.
    cx.simulate_keystrokes(super::explorer_shortcut("focus_path_bar"));
    cx.simulate_input(r"C:\Work\Reports");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "the typed folder", loaded(r"C:\Work\Reports"));
    refresh(cx);
    assert_eq!(page(cx), None, "Home gave way");
    assert_eq!(
        ws.update(cx, |ws, _| ws.tab_views().count()),
        1,
        "the same tab"
    );
    assert!(!editing(cx));
    assert!(cx.debug_bounds("home-path-row").is_none());

    // Back: Home again, as from a folder picked on it.
    cx.simulate_keystrokes(super::explorer_shortcut("go_back"));
    refresh(cx);
    assert_eq!(page(cx), home, "back from the typed folder shows Home");
}

/// A full path to a file typed or pasted in the path bar (with the quotes "Copy as path" adds)
/// opens the file with its default app and shows its folder with it selected, like Explorer.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn path_bar_file_path_opens_file_and_selects_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\home", 1);
    let name = "Quarterly Review — 11月專案.docx";
    fs.insert_dir(
        r"C:\team\報告\Monthly\202611",
        vec![file("other.txt", 1), file(name, 10)],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\home");
    wait_until(cx, &view, "start folder", loaded(r"C:\home"));
    let target = PathBuf::from(r"C:\team\報告\Monthly\202611").join(name);
    cx.dispatch_action(FocusPathBar);
    cx.run_until_parked();
    cx.simulate_input(&format!("\"{}\"", target.display()));
    cx.simulate_keystrokes("enter");
    wait_until(
        cx,
        &view,
        "the file's folder",
        loaded(r"C:\team\報告\Monthly\202611"),
    );
    wait_until(cx, &view, "the file selected", |v| {
        selected_name(v).as_deref() == Some(name)
    });
    wait_shell("file opened", || !shell.opened.lock().is_empty());
    assert_eq!(*shell.opened.lock(), [target]);
    view.update(cx, |v, _| {
        assert!(v.error.is_none() && v.failed.is_none(), "not an error");
        assert!(
            shell.ran.lock().is_empty(),
            "a quoted path is not a command"
        );
        assert_eq!(
            v.history
                .back_target()
                .and_then(arke_core::Location::as_folder),
            Some(Path::new(r"C:\home"))
        );
    });
}
