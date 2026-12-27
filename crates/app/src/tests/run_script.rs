// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for macOS shell-script confirmation and preview.

use super::screen::{self, Screen};
use super::*;

#[cfg(target_os = "macos")]
fn setup<'a>(
    cx: &'a mut TestAppContext,
    tag: &str,
    name: &str,
    contents: &str,
) -> (
    tempfile::TempDir,
    PathBuf,
    Entity<Workspace>,
    Entity<Explorer>,
    Arc<FakeShell>,
    &'a mut VisualTestContext,
) {
    let guard = tempfile::Builder::new()
        .prefix(&format!("arke-run-script-{tag}-"))
        .tempdir()
        .unwrap();
    let path = guard.path().join(name);
    std::fs::write(&path, contents).unwrap();
    let fs = FakeFs::new();
    fs.insert_dir(guard.path(), vec![file(name, contents.len() as u64)]);
    let shell = Arc::new(FakeShell::default());
    let dir = guard.path().to_string_lossy().into_owned();
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), &dir);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(&dir));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    screen::connect(cx);
    (guard, path, ws, view, shell, cx)
}

#[cfg(target_os = "macos")]
fn dialog(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Option<Entity<crate::run_script::RunScriptDialog>> {
    ws.update(cx, |ws, _| ws.run_script_dialog_for_test())
}

#[cfg(target_os = "macos")]
fn wait_for_dialog(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    ready: bool,
) -> Entity<crate::run_script::RunScriptDialog> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if let Some(dialog) = dialog(ws, cx) {
            let loaded = dialog.read_with(cx, |dialog, _| dialog.is_ready_for_test());
            let failed = dialog.read_with(cx, |dialog, _| dialog.is_failed_for_test());
            if loaded == ready && (loaded || failed) {
                return dialog;
            }
        }
        assert!(Instant::now() < deadline, "script preview ready: {ready}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_for_dialog_closed(ws: &Entity<Workspace>, cx: &mut VisualTestContext) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if dialog(ws, cx).is_none() {
            return;
        }
        assert!(Instant::now() < deadline, "script dialog closes");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn press_key(cx: &mut VisualTestContext, key: &'static str) {
    cx.simulate_keystrokes(key);
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
            cx,
        );
    });
    cx.run_until_parked();
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn shell_script_preview_requires_confirmation_then_runs(cx: &mut TestAppContext) {
    let contents = "#!/bin/zsh\n# preview me\necho \"safe\"\n";
    let (_guard, path, ws, view, shell, cx) = setup(cx, "confirm", "script.SH", contents);
    right_click(&view, cx, Some(0));
    assert!(
        menu_labels(&view, cx)
            .unwrap()
            .contains(&t!("menu.run_script").into_owned())
    );
    run_command(&view, cx, MenuCommand::RunScript);
    let dialog = wait_for_dialog(&ws, cx, true);
    assert_eq!(
        dialog.read_with(cx, |dialog, _| dialog.preview_text_for_test()),
        Some(contents.to_owned())
    );
    // The preview starts collapsed; expanding is an explicit user action.
    assert!(cx.debug_bounds("run-script-preview").is_none());
    let show_label = t!("run_script.show_preview");
    let collapsed = Screen::read(cx);
    let toggle = collapsed
        .with_role("Button")
        .find(|node| node.label() == show_label)
        .expect("preview toggle button");
    assert_eq!(toggle.expanded(), Some(false));
    drop(collapsed);
    // Anywhere on the disclosure row toggles it, not only the chevron button.
    let row = cx
        .debug_bounds("run-script-preview-toggle-row")
        .expect("preview disclosure row");
    cx.simulate_click(
        gpui::point(row.left() + gpui::px(40.), row.center().y),
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    assert!(cx.debug_bounds("run-script-preview").is_some());
    assert!(
        Screen::read(cx)
            .with_role("Button")
            .any(|node| node.label() == t!("run_script.hide_preview")
                && node.expanded() == Some(true))
    );
    screen::click(cx, &t!("run_script.hide_preview"));
    cx.run_until_parked();
    assert!(cx.debug_bounds("run-script-preview").is_none());
    screen::click(cx, &t!("run_script.show_preview"));
    cx.run_until_parked();
    assert!(cx.debug_bounds("run-script-preview").is_some());
    let warning = t!("run_script.warning", name = "script.SH");
    assert!(
        Screen::read(cx)
            .with_role("AlertDialog")
            .any(|node| node.description() == warning)
    );
    assert!(shell.scripts.lock().is_empty());

    screen::click(cx, &t!("run_script.run"));
    wait_shell_in(cx, "shell script launch", || {
        !shell.scripts.lock().is_empty()
    });
    assert_eq!(*shell.scripts.lock(), [path]);
    assert_eq!(view.update(cx, |view, _| view.error.clone()), None);
    wait_for_dialog_closed(&ws, cx);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn cancelling_or_failing_the_preview_never_runs_the_script(cx: &mut TestAppContext) {
    let (_guard, _path, ws, view, shell, cx) = setup(cx, "cancel", "script.sh", "echo never\n");
    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::RunScript);
    wait_for_dialog(&ws, cx, true);
    cx.dispatch_action(crate::run_script::RunScriptCancel);
    wait_for_dialog_closed(&ws, cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(shell.scripts.lock().is_empty());

    let (_missing_guard, missing_path, ws, view, shell, cx) =
        setup(cx, "missing", "missing.sh", "echo removed\n");
    std::fs::remove_file(missing_path).unwrap();
    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::RunScript);
    let failed_dialog = wait_for_dialog(&ws, cx, false);
    assert!(failed_dialog.read_with(cx, |dialog, _| dialog.is_failed_for_test()));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(shell.scripts.lock().is_empty());
    assert!(dialog(&ws, cx).is_some());
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn enter_on_the_default_cancel_button_never_runs_the_script(cx: &mut TestAppContext) {
    let (_guard, _path, ws, view, shell, cx) =
        setup(cx, "default-cancel", "script.sh", "echo never\n");
    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::RunScript);
    wait_for_dialog(&ws, cx, true);
    let focused = Screen::read(cx).focused().map(|node| {
        node.json()["element_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    });
    assert!(
        focused
            .as_deref()
            .is_some_and(|id| id.contains("run-script-cancel")),
        "default focus: {focused:?}"
    );
    press_key(cx, "enter");
    wait_for_dialog_closed(&ws, cx);
    assert!(shell.scripts.lock().is_empty());
}

#[cfg(target_os = "macos")]
fn tab_to(cx: &mut VisualTestContext, label: &str) {
    for _ in 0..8 {
        if Screen::read(cx)
            .focused()
            .is_some_and(|node| node.role() == "Button" && node.label() == label)
        {
            return;
        }
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
    }
    panic!("Tab never reaches {label}");
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn script_dialog_is_reachable_and_activated_by_keyboard(cx: &mut TestAppContext) {
    let (_guard, path, ws, view, shell, cx) = setup(cx, "keyboard", "script.sh", "echo keyboard\n");
    let expected: std::collections::BTreeSet<String> = [
        t!("confirm.cancel").into_owned(),
        t!("run_script.run").into_owned(),
        t!("run_script.show_preview").into_owned(),
    ]
    .into_iter()
    .collect();
    for key in ["enter", "space"] {
        right_click(&view, cx, Some(0));
        run_command(&view, cx, MenuCommand::RunScript);
        wait_for_dialog(&ws, cx, true);
        for step in ["tab", "shift-tab"] {
            let mut reached = std::collections::BTreeSet::new();
            for _ in 0..6 {
                let screen = Screen::read(cx);
                let root = screen.with_role("AlertDialog").next().unwrap();
                let focused = screen.focused().expect("dialog keeps keyboard focus");
                assert!(
                    root.descendants()
                        .iter()
                        .any(|node| node.id() == focused.id()),
                    "{step} leaves the dialog"
                );
                reached.insert(focused.label().to_owned());
                cx.simulate_keystrokes(step);
                cx.run_until_parked();
            }
            assert_eq!(reached, expected, "{step} reaches every dialog control");
        }
        tab_to(cx, &t!("run_script.show_preview"));
        press_key(cx, key);
        assert!(cx.debug_bounds("run-script-preview").is_some());
        assert!(
            Screen::read(cx)
                .focused()
                .is_some_and(|node| node.expanded() == Some(true))
        );
        press_key(cx, key);
        assert!(cx.debug_bounds("run-script-preview").is_none());
        assert!(shell.scripts.lock().is_empty());
        tab_to(cx, &t!("run_script.run"));
        press_key(cx, key);
        wait_for_dialog_closed(&ws, cx);
        wait_shell_in(cx, "script dispatched", || !shell.scripts.lock().is_empty());
        assert_eq!(shell.scripts.lock().as_slice(), std::slice::from_ref(&path));
        shell.scripts.lock().clear();

        right_click(&view, cx, Some(0));
        run_command(&view, cx, MenuCommand::RunScript);
        wait_for_dialog(&ws, cx, true);
        // The default Cancel is activated by either key without running the script.
        press_key(cx, key);
        wait_for_dialog_closed(&ws, cx);
        assert!(shell.scripts.lock().is_empty());
    }
    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::RunScript);
    wait_for_dialog(&ws, cx, true);
    tab_to(cx, &t!("run_script.show_preview"));
    press_key(cx, "escape");
    wait_for_dialog_closed(&ws, cx);
    assert!(Screen::read(cx).focused().is_some());
    assert!(shell.scripts.lock().is_empty());
}
