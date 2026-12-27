// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests: opening a multi-selection hands the files to the shell in one call (#747), and
//! the pure grouping behind it.

use super::*;
use crate::settings::SettingsStore;
use crate::shell::{open_groups, runs_itself};

#[cfg(target_os = "macos")]
#[gpui::test]
fn a_late_folder_alias_cannot_replace_a_newer_location(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir("/source", vec![file("alias", 1), file("ordinary.txt", 1)]);
    fs.insert_dir("/target", vec![]);
    fs.insert_dir("/elsewhere", vec![]);
    let shell = Arc::new(FakeShell::default());
    shell.shortcuts.lock().push((
        PathBuf::from("/source/alias"),
        PathBuf::from("/target"),
        true,
    ));
    let (release, gate) = flume::bounded(1);
    *shell.shortcut_gate.lock() = Some(gate);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), "/source");
    wait_until(cx, &view, "source", loaded("/source"));
    cx.simulate_keystrokes("cmd-a enter");
    wait_shell_in(cx, "alias probe held", || {
        shell.shortcuts_read.lock().as_slice() == [PathBuf::from("/source/alias")]
    });
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from("/elsewhere"), NavKind::New, cx);
    });
    wait_until(cx, &view, "new location", loaded("/elsewhere"));
    *shell.shortcut_gate.lock() = None;
    release.send(()).unwrap();
    // The worker hands the ordinary file to the shell only after sending the folder event.
    wait_shell_in(cx, "ordinary file opened", || {
        !shell.opened.lock().is_empty()
    });
    cx.run_until_parked();
    assert_eq!(
        *shell.opened.lock(),
        [PathBuf::from("/source/ordinary.txt")]
    );
    assert!(view.update(cx, |v, _| loaded("/elsewhere")(v)));
}

fn directory_packages() -> (Arc<FakeFs>, Arc<FakeShell>, String) {
    let root = if cfg!(windows) {
        r"C:\packages"
    } else {
        "/packages"
    };
    let fs = FakeFs::new();
    let packages = [
        "Editor.app",
        "Other.APP",
        "Project.xcodeproj",
        "Workspace.xcworkspace",
        "Resources.bundle",
        "Photos.photoslibrary",
        "Music.musiclibrary",
    ];
    let mut entries: Vec<_> = packages
        .iter()
        .map(|name| dir(name).with_package(true))
        .collect();
    entries.extend([
        dir("ordinary"),
        dir("Music"),
        dir("Module.framework"),
        file("readme.txt", 1),
    ]);
    fs.insert_dir(root, entries);
    for name in packages {
        fs.insert_dir(Path::new(root).join(name), vec![dir("Contents")]);
    }
    fs.insert_dir(Path::new(root).join("ordinary"), vec![]);
    fs.insert_dir(Path::new(root).join("Music"), vec![file("track.mp3", 1)]);
    fs.insert_dir(
        Path::new(root).join("Module.framework"),
        vec![dir("Headers")],
    );
    let shell = Arc::new(FakeShell::default());
    (fs, shell, root.to_owned())
}

#[gpui::test]
fn application_packages_open_from_enter_menu_and_double_click(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, point, px};

    let (fs, shell, root) = directory_packages();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), &root);
    wait_until(cx, &view, "packages listed", loaded(&root));
    cx.simulate_keystrokes("down enter");
    wait_shell_in(cx, "application opened from keyboard", || {
        shell.opened.lock().len() == 1
    });

    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::Open);
    wait_shell_in(cx, "application opened from menu", || {
        shell.opened.lock().len() == 2
    });

    let (bounds, height) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let position = point(bounds.left() + px(60.), bounds.top() + height * 0.5);
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    wait_shell_in(cx, "application opened from double-click", || {
        shell.opened.lock().len() == 3
    });
    assert_eq!(
        *shell.opened.lock(),
        vec![Path::new(&root).join("Editor.app"); 3]
    );
    assert!(view.update(cx, |v, _| loaded(&root)(v)));
}

#[gpui::test]
fn show_package_contents_enters_the_directory_without_launching(cx: &mut TestAppContext) {
    let (fs, shell, root) = directory_packages();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), &root);
    wait_until(cx, &view, "packages listed", loaded(&root));
    right_click(&view, cx, Some(0));
    assert!(
        menu_labels(&view, cx)
            .unwrap()
            .iter()
            .any(|label| label == "Show package contents")
    );
    run_command(&view, cx, MenuCommand::ShowPackageContents);
    let package = Path::new(&root).join("Editor.app");
    wait_until(
        cx,
        &view,
        "package contents listed",
        loaded(package.to_str().unwrap()),
    );
    assert_eq!(view.update(cx, |v, _| names(v)), ["Contents"]);
    assert!(shell.opened.lock().is_empty());
}

#[gpui::test]
fn symlinked_application_bundle_opens_as_an_app_without_entering_its_contents(
    cx: &mut TestAppContext,
) {
    let root = if cfg!(windows) {
        r"C:\packages"
    } else {
        "/packages"
    };
    let fs = FakeFs::new();
    let link =
        Entry::new("Safari.app", EntryKind::Link { is_dir: true }, 0, None, 0).with_package(true);
    fs.insert_dir(root, vec![link]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), root);
    wait_until(cx, &view, "symlinked app listed", loaded(root));
    cx.simulate_keystrokes("down enter");
    wait_shell_in(cx, "symlinked app opened", || {
        !shell.opened.lock().is_empty()
    });
    assert_eq!(*shell.opened.lock(), [Path::new(root).join("Safari.app")]);
    assert!(view.update(cx, |view, _| loaded(root)(view)));
}

#[gpui::test]
fn document_packages_open_as_documents_and_expose_contents_explicitly(cx: &mut TestAppContext) {
    let (fs, shell, root) = directory_packages();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), &root);
    wait_until(cx, &view, "packages listed", loaded(&root));
    for (opened, name) in [
        "Project.xcodeproj",
        "Workspace.xcworkspace",
        "Resources.bundle",
        "Photos.photoslibrary",
        "Music.musiclibrary",
    ]
    .into_iter()
    .enumerate()
    {
        let row = view.update(cx, |v, _| {
            names(v).iter().position(|value| value == name).unwrap()
        });
        right_click(&view, cx, Some(row));
        assert!(
            menu_labels(&view, cx)
                .unwrap()
                .iter()
                .any(|label| label == "Show package contents"),
            "{name}"
        );
        run_command(&view, cx, MenuCommand::Open);
        wait_shell_in(cx, "document package handed to default application", || {
            shell.opened.lock().len() == opened + 1
        });
        assert_eq!(
            shell.opened.lock().last(),
            Some(&Path::new(&root).join(name))
        );
        assert!(view.update(cx, |v, _| loaded(&root)(v)));

        right_click(&view, cx, Some(row));
        run_command(&view, cx, MenuCommand::ShowPackageContents);
        let package = Path::new(&root).join(name);
        wait_until(
            cx,
            &view,
            "document package contents listed",
            loaded(package.to_str().unwrap()),
        );
        assert_eq!(view.update(cx, |v, _| names(v)), ["Contents"]);
        view.update(cx, |v, cx| {
            v.navigate(PathBuf::from(&root), arke_core::NavKind::New, cx);
        });
        wait_until(cx, &view, "returned to package parent", loaded(&root));
    }

    let row = view.update(cx, |v, _| {
        names(v).iter().position(|name| name == "Music").unwrap()
    });
    right_click(&view, cx, Some(row));
    assert!(
        !menu_labels(&view, cx)
            .unwrap()
            .iter()
            .any(|label| label == "Show package contents")
    );
    run_command(&view, cx, MenuCommand::Open);
    let music = Path::new(&root).join("Music");
    wait_until(
        cx,
        &view,
        "ordinary Music folder listed",
        loaded(music.to_str().unwrap()),
    );
    assert_eq!(view.update(cx, |v, _| names(v)), ["track.mp3"]);
}

#[gpui::test]
fn multiple_packages_open_with_files_and_skip_ordinary_directories(cx: &mut TestAppContext) {
    let (fs, shell, root) = directory_packages();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), &root);
    wait_until(cx, &view, "packages listed", loaded(&root));
    cx.dispatch_action(crate::explorer::SelectAll);
    cx.dispatch_action(crate::explorer::OpenSelected);
    wait_shell_in(cx, "selected applications opened", || {
        shell.opened_batches.lock().len() == 1
    });
    right_click(&view, cx, Some(0));
    assert!(
        !menu_labels(&view, cx)
            .unwrap()
            .iter()
            .any(|label| label == "Show package contents")
    );
    run_command(&view, cx, MenuCommand::Open);
    wait_shell_in(cx, "selected applications opened from menu", || {
        shell.opened_batches.lock().len() == 2
    });
    let expected: Vec<_> = [
        "Editor.app",
        "Music.musiclibrary",
        "Other.APP",
        "Photos.photoslibrary",
        "Project.xcodeproj",
        "Resources.bundle",
        "Workspace.xcworkspace",
        "readme.txt",
    ]
    .into_iter()
    .map(|name| Path::new(&root).join(name))
    .collect();
    assert_eq!(*shell.opened_batches.lock(), vec![expected; 2]);
    assert!(view.update(cx, |v, _| loaded(&root)(v)));
}

#[gpui::test]
fn ordinary_directories_have_no_package_command_and_still_open_in_place(cx: &mut TestAppContext) {
    let (fs, shell, root) = directory_packages();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), &root);
    wait_until(cx, &view, "packages listed", loaded(&root));
    for name in ["ordinary", "Module.framework"] {
        let row = view.update(cx, |v, _| {
            names(v).iter().position(|item| item == name).unwrap()
        });
        right_click(&view, cx, Some(row));
        assert!(
            !menu_labels(&view, cx)
                .unwrap()
                .iter()
                .any(|label| label == "Show package contents"),
            "{name}"
        );
        run_command(&view, cx, MenuCommand::Open);
        let directory = Path::new(&root).join(name);
        wait_until(
            cx,
            &view,
            "ordinary directory entered",
            loaded(directory.to_str().unwrap()),
        );
        assert!(shell.opened.lock().is_empty());
        view.update(cx, |v, cx| {
            v.navigate(PathBuf::from(&root), arke_core::NavKind::New, cx);
        });
        wait_until(cx, &view, "returned to directory parent", loaded(&root));
    }
}

#[gpui::test]
fn directory_packages_in_search_results_open_without_entering_their_contents(
    cx: &mut TestAppContext,
) {
    let (fs, shell, root) = directory_packages();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), &root);
    wait_until(cx, &view, "packages listed", loaded(&root));
    for (opened, name) in [
        "Editor.app",
        "Other.APP",
        "Project.xcodeproj",
        "Workspace.xcworkspace",
        "Resources.bundle",
        "Photos.photoslibrary",
        "Music.musiclibrary",
    ]
    .into_iter()
    .enumerate()
    {
        cx.dispatch_action(FocusSearch);
        cx.simulate_input(name);
        wait_until(cx, &view, "package search result", |v| {
            v.search.results.as_ref().is_some_and(|results| {
                !results.searching
                    && results.hits.len() == 1
                    && &*results.hits[0].entry.name == name
            })
        });
        assert!(
            view.update(cx, |v, _| v.search.results.as_ref().unwrap().hits[0]
                .entry
                .is_package()),
            "{name}"
        );
        cx.simulate_keystrokes("down enter");
        wait_shell_in(cx, "package search result opened", || {
            shell.opened.lock().len() == opened + 1
        });
        assert_eq!(
            shell.opened.lock().last(),
            Some(&Path::new(&root).join(name))
        );
        assert!(view.update(cx, |v, _| v.search.mode));
    }
}

#[gpui::test]
fn package_favorites_keep_document_opening_instead_of_directory_navigation(
    cx: &mut TestAppContext,
) {
    let (fs, shell, root) = directory_packages();
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), &root);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "packages listed", loaded(&root));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1000.)));
    for (opened, name) in [
        "Editor.app",
        "Project.xcodeproj",
        "Resources.bundle",
        "Photos.photoslibrary",
    ]
    .into_iter()
    .enumerate()
    {
        let path = Path::new(&root).join(name);
        let row = view.update(cx, |v, _| {
            names(v).iter().position(|value| value == name).unwrap()
        });
        right_click(&view, cx, Some(row));
        run_command(&view, cx, MenuCommand::TogglePin);
        assert!(cx.update(|_, cx| {
            SettingsStore::global(cx)
                .read(cx)
                .settings
                .is_favorite_file(&path)
        }));
        let pin = cx.update(|_, cx| {
            SettingsStore::global(cx)
                .read(cx)
                .settings
                .pinned
                .iter()
                .position(|item| item == &path)
                .unwrap()
        });
        let bounds = cx
            .debug_bounds(["pin-row-0", "pin-row-1", "pin-row-2", "pin-row-3"][pin])
            .unwrap();
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        wait_shell_in(cx, "favorite package opened", || {
            shell.opened.lock().len() == opened + 1
        });
        assert_eq!(shell.opened.lock().last(), Some(&path));
        assert!(view.update(cx, |v, _| loaded(&root)(v)));
    }
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn a_vanished_application_reports_the_launch_failure_without_navigation(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let fs = FakeFs::new();
    fs.insert_dir(temp.path(), vec![dir("Gone.app").with_package(true)]);
    let services = Services {
        fs,
        shell: Arc::new(crate::platform::SystemShell),
        remotes: crate::remote_shell::test_remotes(),
    };
    let (ws, cx) = setup_workspace_services(cx, services, temp.path().to_owned());
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(
        cx,
        &view,
        "application listed before removal",
        loaded(temp.path().to_str().unwrap()),
    );
    cx.simulate_keystrokes("down enter");
    wait_until(cx, &view, "launch failure reported", |v| v.error.is_some());
    assert!(view.update(cx, |v, _| loaded(temp.path().to_str().unwrap())(v)));
    assert!(view.update(cx, |v, _| v.error.as_ref().unwrap().contains("Gone.app")));
}

fn paths(names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(PathBuf::from).collect()
}

/// The file type's handler, by extension, as the stand-in for the Shell's program lookup.
fn by_extension(path: &Path) -> Option<String> {
    Some(path.extension()?.to_string_lossy().to_lowercase())
}

#[test]
fn files_with_one_program_in_one_folder_form_one_group() {
    let groups = open_groups(
        &paths(&[r"C:\v\a.mp4", r"C:\v\b.MP4", r"C:\v\c.mp4"]),
        by_extension,
    );
    assert_eq!(
        groups,
        [paths(&[r"C:\v\a.mp4", r"C:\v\b.MP4", r"C:\v\c.mp4"])]
    );
}

#[test]
fn different_programs_make_different_groups_in_first_seen_order() {
    let groups = open_groups(
        &paths(&[
            r"C:\v\a.mp4",
            r"C:\v\doc.pdf",
            r"C:\v\b.mp4",
            r"C:\v\other.pdf",
        ]),
        by_extension,
    );
    assert_eq!(
        groups,
        [
            paths(&[r"C:\v\a.mp4", r"C:\v\b.mp4"]),
            paths(&[r"C:\v\doc.pdf", r"C:\v\other.pdf"]),
        ]
    );
}

/// #1979: search results from many folders that open with one program go to it in one call, as
/// File Explorer hands them over, not one call per folder.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn files_in_different_folders_with_one_program_form_one_group() {
    let groups = open_groups(
        &paths(&[
            r"C:\v\1\a.mp4",
            r"C:\v\2\b.mp4",
            r"C:\v\2\doc.pdf",
            r"C:\w\c.MP4",
            r"D:\other.pdf",
        ]),
        by_extension,
    );
    assert_eq!(
        groups,
        [
            paths(&[r"C:\v\1\a.mp4", r"C:\v\2\b.mp4", r"C:\w\c.MP4"]),
            paths(&[r"C:\v\2\doc.pdf", r"D:\other.pdf"]),
        ]
    );
}

/// With the folder in the key, each folder's files are a group of their own: what a program that
/// can't take several folders at once gets, and what Windows falls back to when files from
/// several folders couldn't go together (#1979).
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_folder_in_the_key_keeps_folders_apart() {
    let by_folder_and_program = |path: &Path| {
        let program = by_extension(path)?;
        Some((path.parent().map(Path::to_path_buf), program))
    };
    let groups = open_groups(
        &paths(&[r"C:\v\a.mp4", r"C:\w\b.mp4", r"C:\v\c.mp4", r"C:\w\d.mp4"]),
        by_folder_and_program,
    );
    assert_eq!(
        groups,
        [
            paths(&[r"C:\v\a.mp4", r"C:\v\c.mp4"]),
            paths(&[r"C:\w\b.mp4", r"C:\w\d.mp4"]),
        ]
    );
}

/// The fallback splits a group by folder alone, in the group's order.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_group_splits_by_folder_in_its_order() {
    let group = paths(&[r"C:\w\b.mp4", r"C:\v\a.mp4", r"C:\w\d.mp4"]);
    let folders = open_groups(&group, |p| p.parent().map(Path::to_path_buf));
    assert_eq!(
        folders,
        [
            paths(&[r"C:\w\b.mp4", r"C:\w\d.mp4"]),
            paths(&[r"C:\v\a.mp4"]),
        ]
    );
}

#[test]
fn files_without_a_program_open_alone() {
    let groups = open_groups(
        &paths(&[r"C:\v\a", r"C:\v\b", r"C:\v\c.mp4", r"C:\v\d.mp4"]),
        by_extension,
    );
    assert_eq!(
        groups,
        [
            paths(&[r"C:\v\a"]),
            paths(&[r"C:\v\b"]),
            paths(&[r"C:\v\c.mp4", r"C:\v\d.mp4"]),
        ]
    );
}

#[test]
fn nothing_gives_no_groups() {
    assert!(open_groups(&[], by_extension).is_empty());
}

#[test]
fn programs_and_shortcuts_are_never_opened_together() {
    for name in [
        r"C:\a\x.exe",
        r"C:\a\x.BAT",
        r"C:\a\x.lnk",
        r"C:\a\x.msi",
        r"C:\a\x.ps1",
        r"C:\a\noextension",
    ] {
        assert!(runs_itself(Path::new(name)), "{name}");
    }
    for name in [r"C:\a\x.mp4", r"C:\a\x.pdf", r"C:\a\x.txt", r"C:\a\x.jpg"] {
        assert!(!runs_itself(Path::new(name)), "{name}");
    }
}

fn three_videos() -> (Arc<FakeFs>, Arc<FakeShell>) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\v",
        vec![file("a.mp4", 1), file("b.mp4", 1), file("c.mp4", 1)],
    );
    (fs, Arc::new(FakeShell::default()))
}

fn select_three(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    view.update(cx, |v, cx| {
        v.selection
            .select_names(["a.mp4".into(), "b.mp4".into(), "c.mp4".into()]);
        cx.notify();
    });
}

fn the_one_call() -> Vec<PathBuf> {
    paths(&[r"C:\v\a.mp4", r"C:\v\b.mp4", r"C:\v\c.mp4"])
}

/// Menu > Open on three selected files: one call to the shell with all three.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn menu_open_hands_all_selected_files_over_at_once(cx: &mut TestAppContext) {
    let (fs, shell) = three_videos();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\v");
    wait_until(cx, &view, "load", loaded(r"C:\v"));
    select_three(&view, cx);

    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::Open);
    wait_shell_in(cx, "opened", || !shell.opened_batches.lock().is_empty());
    assert_eq!(*shell.opened_batches.lock(), [the_one_call()]);
}

/// Enter on three selected files does the same.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn enter_opens_all_selected_files_at_once(cx: &mut TestAppContext) {
    let (fs, shell) = three_videos();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\v");
    wait_until(cx, &view, "load", loaded(r"C:\v"));
    select_three(&view, cx);

    cx.simulate_keystrokes("enter");
    wait_shell_in(cx, "opened", || !shell.opened_batches.lock().is_empty());
    assert_eq!(*shell.opened_batches.lock(), [the_one_call()]);
}

/// One file keeps the way it always opened: `open`, with the view's order, no batch.
#[gpui::test]
fn one_file_still_opens_on_its_own(cx: &mut TestAppContext) {
    let (fs, shell) = three_videos();
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\v");
    wait_until(cx, &view, "load", loaded(r"C:\v"));

    cx.simulate_keystrokes("down enter");
    wait_shell_in(cx, "opened", || !shell.opened.lock().is_empty());
    assert_eq!(shell.opened.lock().len(), 1);
    assert!(shell.opened_batches.lock().is_empty());
}
