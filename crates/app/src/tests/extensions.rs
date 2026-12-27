// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for bundled extension enablement and metadata-driven UI.

use super::screen::Screen;
use super::*;

#[gpui::test]
fn extensions_page_shows_manifest_metadata_and_switch_updates_registry(cx: &mut TestAppContext) {
    use crate::settings::{Language, SettingsStore};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\e", vec![file("sample.zip", 10)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\e");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\e"));
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |settings| settings.language = Language::of("en").unwrap(),
                cx,
            );
        });
    });
    rust_i18n::set_locale("en");
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    settings_category(cx, &t!("settings.page_extensions"));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("arkex-plugin-archiver").is_some(),
        "the archive extension's manifest switch is drawn"
    );
    assert!(
        Screen::read(cx)
            .find(&t!("extensions.status_ready"))
            .is_some(),
        "the bundled health status is shown beside the extension"
    );
    cx.update(|_, cx| {
        crate::extensions::set_health_for_test(
            cx,
            "arkex-plugin-archiver",
            crate::extensions::ExtensionHealth::Running,
        );
    });
    cx.run_until_parked();
    assert!(
        Screen::read(cx)
            .find(&t!("extensions.status_running"))
            .is_some(),
        "the supervisor status repaint follows the global health snapshot"
    );
    assert!(
        Screen::read(cx)
            .find(&t!("extensions.status_ready"))
            .is_none(),
        "only the current health status is shown"
    );
    cx.update(|_, cx| {
        crate::extensions::set_health_for_test(
            cx,
            "arkex-plugin-archiver",
            crate::extensions::ExtensionHealth::Unavailable,
        );
    });
    cx.run_until_parked();
    assert!(
        Screen::read(cx)
            .find(&t!("extensions.status_unavailable"))
            .is_some(),
        "a missing bundled library is reported as unavailable"
    );

    // Its displayed strings are resolved from the extension's own locale table.
    cx.update(|_, cx| {
        let extension = crate::extensions::bundled_extensions()
            .iter()
            .find(|extension| extension.id == "arkex-plugin-archiver")
            .unwrap();
        assert_eq!(
            crate::extensions::extension_name(extension, cx),
            "Archive previewer"
        );
        assert!(
            crate::extensions::extension_description(extension, cx).contains("separate process")
        );
        let contribution = &extension.contributions[0];
        assert_eq!(
            crate::extensions::contribution_label(extension, contribution, cx),
            "Preview"
        );
    });

    click_drawn(cx, "arkex-plugin-archiver");
    assert_eq!(
        settings(cx).disabled_extensions,
        vec!["arkex-plugin-archiver".to_owned()]
    );
    let disabled = settings(cx);
    assert!(
        crate::extensions::matching_contributions_in(&disabled, Path::new(r"C:\e\sample.zip"))
            .is_empty()
    );

    click_drawn(cx, "arkex-plugin-archiver");
    assert!(settings(cx).disabled_extensions.is_empty());
    let enabled = settings(cx);
    assert_eq!(
        crate::extensions::matching_contributions_in(&enabled, Path::new(r"C:\e\sample.zip")).len(),
        1
    );
}

fn enable_archiver(cx: &mut VisualTestContext, enabled: bool) {
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |settings| {
                    settings
                        .disabled_extensions
                        .retain(|id| id != "arkex-plugin-archiver");
                    if !enabled {
                        settings
                            .disabled_extensions
                            .push("arkex-plugin-archiver".to_owned());
                    }
                },
                cx,
            );
        });
    });
}

fn record_launches(cx: &mut VisualTestContext) {
    cx.update(|_, cx| crate::extensions::record_launches_for_test(cx));
    enable_archiver(cx, true);
}

fn take_launches(cx: &mut VisualTestContext) -> Vec<PathBuf> {
    cx.update(|_, cx| crate::extensions::take_launches_for_test(cx))
}

fn next_launch(cx: &mut VisualTestContext) -> PathBuf {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        let paths = take_launches(cx);
        if !paths.is_empty() {
            assert_eq!(paths.len(), 1, "one extension host request per open");
            return paths.into_iter().next().unwrap();
        }
        assert!(Instant::now() < deadline, "the extension was not opened");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn typed_path(cx: &mut VisualTestContext, path: &Path) {
    cx.dispatch_action(FocusPathBar);
    cx.simulate_input(&path.to_string_lossy());
    cx.simulate_keystrokes("enter");
}

#[gpui::test]
fn enabled_archive_extension_owns_enter_double_click_and_open_menus(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, point, px};
    let world = super::archive_out::World::new();
    let archive = world.path("pack.zip");
    let (_ws, view, cx) = world.window(cx, world.dir.path());
    record_launches(cx);
    click_drawn(cx, "name:pack.zip");
    cx.simulate_keystrokes("enter");
    assert_eq!(next_launch(cx), archive);

    let ix = view.update(cx, |v, _| {
        view_names(v)
            .iter()
            .position(|name| name == "pack.zip")
            .unwrap()
    });
    right_click(&view, cx, Some(ix));
    run_command(&view, cx, MenuCommand::Open);
    assert_eq!(next_launch(cx), archive);

    let (bounds, height) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let position = point(
        bounds.left() + px(60.),
        bounds.top() + height * (ix as f32 + 0.5),
    );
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
    assert_eq!(next_launch(cx), archive);

    let extension = crate::extensions::find_extension("arkex-plugin-archiver").unwrap();
    let command = MenuCommand::ExtensionContribution {
        extension: extension.id,
        contribution: extension.contributions[0].id,
    };
    right_click(&view, cx, Some(ix));
    run_command(&view, cx, command);
    assert_eq!(next_launch(cx), archive);
    assert!(world.shell.opened.lock().is_empty());
    assert!(view.update(cx, |v, _| loaded(&world.dir.path().to_string_lossy())(v)));
}

#[gpui::test]
fn typed_archive_paths_follow_extensions_and_explicit_folder_intent(cx: &mut TestAppContext) {
    let world = super::archive_out::World::new();
    let archive = world.path("pack.zip");
    let root = world.root("pack.zip");
    let (_ws, view, cx) = world.window(cx, world.dir.path());
    record_launches(cx);
    typed_path(cx, &archive);
    assert_eq!(next_launch(cx), archive);
    wait_until(
        cx,
        &view,
        "the extension leaves the archive selected",
        loaded(&world.dir.path().to_string_lossy()),
    );

    enable_archiver(cx, false);
    typed_path(cx, &archive);
    wait_until(
        cx,
        &view,
        "the disabled extension falls back to the browser",
        loaded(&root.to_string_lossy()),
    );
    assert!(take_launches(cx).is_empty());

    super::archive_out::go(&view, cx, world.dir.path());
    enable_archiver(cx, true);
    let ix = view.update(cx, |v, _| {
        view_names(v)
            .iter()
            .position(|name| name == "pack.zip")
            .unwrap()
    });
    right_click(&view, cx, Some(ix));
    run_command(&view, cx, MenuCommand::OpenAsFolder);
    wait_until(
        cx,
        &view,
        "explicit Open as folder uses the browser",
        loaded(&root.to_string_lossy()),
    );
    assert!(take_launches(cx).is_empty());

    super::archive_out::go(&view, cx, world.dir.path());
    enable_archiver(cx, false);
    typed_path(cx, &archive);
    wait_until(
        cx,
        &view,
        "the browser owns archives despite a third-party default association",
        loaded(&root.to_string_lossy()),
    );
    assert!(world.shell.opened.lock().is_empty());
    assert!(take_launches(cx).is_empty());
}

#[gpui::test]
fn archives_opened_from_another_archive_route_the_staged_copy_to_the_extension(
    cx: &mut TestAppContext,
) {
    use std::io::Write as _;
    let world = super::archive_out::World::new();
    let outer = world.path("box.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&outer).unwrap());
    zip.start_file("inner.zip", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(&std::fs::read(world.path("pack.zip")).unwrap())
        .unwrap();
    zip.finish().unwrap();
    let (_ws, view, cx) = world.window(cx, &world.root("box.zip"));
    record_launches(cx);
    click_drawn(cx, "name:inner.zip");
    cx.simulate_keystrokes("enter");
    let staged = next_launch(cx);
    assert_eq!(staged.file_name().unwrap(), "inner.zip");
    assert!(staged.starts_with(world.remotes.cache_dir()));
    assert!(staged.is_file());
    let extension = crate::extensions::find_extension("arkex-plugin-archiver").unwrap();
    right_click(&view, cx, Some(0));
    run_command(
        &view,
        cx,
        MenuCommand::ExtensionContribution {
            extension: extension.id,
            contribution: extension.contributions[0].id,
        },
    );
    assert_eq!(
        next_launch(cx),
        staged,
        "the explicit contribution also receives a staged copy"
    );
    // Typing the nested file first selects its parent; that internal navigation must keep
    // the staged open alive while a later user navigation still invalidates it.
    typed_path(cx, &world.root("box.zip").join("inner.zip"));
    assert_eq!(next_launch(cx), staged);
    assert!(world.shell.opened.lock().is_empty());
    wait_until(
        cx,
        &view,
        "the nested archive's parent remains selected",
        loaded(&world.root("box.zip").to_string_lossy()),
    );
    view.update_in(cx, |view, window, cx| {
        view.error_action = Some(crate::explorer::ErrorAction::OpenDefault(
            world.root("box.zip").join("inner.zip"),
        ));
        view.run_error_action(window, cx);
    });
    wait_shell_in(
        cx,
        "explicit system fallback opens the staged nested archive",
        || !world.shell.opened.lock().is_empty(),
    );
    assert_eq!(*world.shell.opened.lock(), [staged]);
    assert!(take_launches(cx).is_empty());
}

#[gpui::test]
fn delayed_archive_answers_recheck_extension_enablement(cx: &mut TestAppContext) {
    use crate::explorer::AppEvent;
    let world = super::archive_out::World::new();
    let archive = world.path("pack.zip");
    let root = world.root("pack.zip");
    let (_ws, view, cx) = world.window(cx, world.dir.path());
    record_launches(cx);

    enable_archiver(cx, false);
    view.update(cx, |v, _| {
        v.queue_event_for_test(AppEvent::OpenFolder {
            generation: v.listing_generation_for_test(),
            folder: root.clone(),
        });
    });
    enable_archiver(cx, true);
    assert_eq!(next_launch(cx), archive);

    enable_archiver(cx, false);
    view.update(cx, |v, _| {
        v.queue_event_for_test(AppEvent::ArchiveOpens {
            generation: v.listing_generation_for_test(),
            path: archive.clone(),
            folder: Some(root.clone()),
        });
    });
    enable_archiver(cx, true);
    assert_eq!(next_launch(cx), archive);
    wait_until(
        cx,
        &view,
        "the parent is restored after the typed archive opens",
        loaded(&world.dir.path().to_string_lossy()),
    );

    view.update(cx, |v, _| {
        v.queue_event_for_test(AppEvent::OpenFolder {
            generation: v.listing_generation_for_test(),
            folder: root.clone(),
        });
    });
    enable_archiver(cx, false);
    wait_until(
        cx,
        &view,
        "a disabled extension cannot take a late open",
        loaded(&root.to_string_lossy()),
    );
    assert!(take_launches(cx).is_empty());

    super::archive_out::go(&view, cx, world.dir.path());
    view.update(cx, |v, _| {
        v.queue_event_for_test(AppEvent::OpenCopiedFiles {
            generation: v.listing_generation_for_test(),
            paths: vec![archive.clone()],
        });
    });
    enable_archiver(cx, true);
    assert_eq!(next_launch(cx), archive);
    assert!(world.shell.opened.lock().is_empty());
}

#[gpui::test]
fn home_recent_archive_uses_extension_then_browser_without_association_lookup(
    cx: &mut TestAppContext,
) {
    let world = super::archive_out::World::new();
    let archive = world.path("pack.zip");
    world.shell.recent.lock().push(crate::home::RecentFile {
        path: archive.clone(),
        used: std::time::SystemTime::now(),
    });
    let (ws, view, cx) = world.window(cx, world.dir.path());
    record_launches(cx);
    open_home(cx, false);
    let deadline = Instant::now() + Duration::from_secs(20);
    while cx.debug_bounds("home-recent pack.zip").is_none() {
        cx.run_until_parked();
        assert!(Instant::now() < deadline, "recent archive was not drawn");
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.simulate_keystrokes("end");
    cx.simulate_keystrokes("enter");
    assert_eq!(next_launch(cx), archive);
    assert!(ws.update(cx, |ws, _| ws.home_view_for_test().is_some()));
    enable_archiver(cx, false);
    cx.simulate_keystrokes("enter");
    wait_until(
        cx,
        &view,
        "Home opens the archive in its owner",
        loaded(&world.root("pack.zip").to_string_lossy()),
    );
    assert!(world.shell.opened.lock().is_empty());
    assert!(take_launches(cx).is_empty());
}

#[gpui::test]
fn archive_folder_setting_overrides_extensions_for_items_paths_and_tabs(cx: &mut TestAppContext) {
    let world = super::archive_out::World::new();
    let archive = world.path("pack.zip");
    let root = world.root("pack.zip");
    let (ws, view, cx) = world.window(cx, world.dir.path());
    record_launches(cx);
    super::favorites::change(cx, |s| s.archives_as_folders = true);
    click_drawn(cx, "name:pack.zip");
    cx.simulate_keystrokes("enter");
    wait_until(
        cx,
        &view,
        "item opens inline",
        loaded(&root.to_string_lossy()),
    );
    super::archive_out::go(&view, cx, world.dir.path());
    typed_path(cx, &archive);
    wait_until(
        cx,
        &view,
        "typed archive opens inline",
        loaded(&root.to_string_lossy()),
    );
    super::archive_out::go(&view, cx, world.dir.path());
    middle_click_drawn(cx, "name:pack.zip");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ws.update(cx, |ws, cx| tab_paths(ws, cx).contains(&Some(root.clone()))) {
        assert!(Instant::now() < deadline, "archive tab did not open inline");
        cx.run_until_parked();
    }
    assert!(take_launches(cx).is_empty());
}

#[gpui::test]
fn archive_folder_setting_overrides_extensions_from_home(cx: &mut TestAppContext) {
    let world = super::archive_out::World::new();
    world.shell.recent.lock().push(crate::home::RecentFile {
        path: world.path("pack.zip"),
        used: std::time::SystemTime::now(),
    });
    let (_ws, view, cx) = world.window(cx, world.dir.path());
    record_launches(cx);
    super::favorites::change(cx, |s| s.archives_as_folders = true);
    open_home(cx, false);
    let deadline = Instant::now() + Duration::from_secs(20);
    while cx.debug_bounds("home-recent pack.zip").is_none() {
        cx.run_until_parked();
        assert!(Instant::now() < deadline, "recent archive was not drawn");
    }
    cx.simulate_keystrokes("end enter");
    wait_until(
        cx,
        &view,
        "Home honors the archive folder setting",
        loaded(&world.root("pack.zip").to_string_lossy()),
    );
    assert!(take_launches(cx).is_empty());
}

#[gpui::test]
fn delayed_archive_answers_recheck_the_archive_folder_setting(cx: &mut TestAppContext) {
    use crate::explorer::AppEvent;
    let world = super::archive_out::World::new();
    let root = world.root("pack.zip");
    let (_ws, view, cx) = world.window(cx, world.dir.path());
    record_launches(cx);
    view.update(cx, |v, _| {
        v.queue_event_for_test(AppEvent::ArchiveOpens {
            generation: v.listing_generation_for_test(),
            path: world.path("pack.zip"),
            folder: Some(root.clone()),
        });
    });
    super::favorites::change(cx, |s| s.archives_as_folders = true);
    wait_until(
        cx,
        &view,
        "late answer uses the current folder preference",
        loaded(&root.to_string_lossy()),
    );
    assert!(take_launches(cx).is_empty());
}

#[gpui::test]
fn a_home_event_from_an_inactive_or_navigated_owner_is_discarded(cx: &mut TestAppContext) {
    let world = super::archive_out::World::new();
    let other = world.folder("other");
    let (ws, owner, cx) = world.window(cx, world.dir.path());
    open_home(cx, false);
    let home = ws.update(cx, |ws, _| ws.home_view_for_test().unwrap());
    // The gated completion retains its source entity, like a background lookup would.
    let (release, gate) = flume::bounded(1);
    let stale_home = home.clone();
    let folder = world.root("pack.zip");
    cx.update(|_, cx| {
        cx.spawn(async move |cx| {
            let _ = gate.recv_async().await;
            stale_home.update(cx, |_, cx| {
                cx.emit(crate::home::HomeEvent::OpenFolder(folder));
            });
        })
        .detach();
    });
    ws.update_in(cx, |ws, window, cx| {
        ws.open_tab(other.clone(), 1, true, window, cx);
    });
    let active = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &active, "other tab", loaded(&other.to_string_lossy()));
    release.send(()).unwrap();
    cx.run_until_parked();
    assert!(active.update(cx, |view, _| loaded(&other.to_string_lossy())(view)));
    assert!(
        owner.update(cx, |view, _| loaded(&world.dir.path().to_string_lossy())(
            view
        ))
    );
    // Navigating the old owner invalidates its Home even before the next paint removes it.
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    owner.update(cx, |view, cx| {
        view.navigate(other.clone(), NavKind::New, cx);
    });
    home.update(cx, |_, cx| {
        cx.emit(crate::home::HomeEvent::OpenFolder(world.root("pack.zip")));
    });
    wait_until(
        cx,
        &owner,
        "owner navigated",
        loaded(&other.to_string_lossy()),
    );
    ws.update_in(cx, |ws, window, cx| ws.close_tab(0, window, cx));
    home.update(cx, |_, cx| {
        cx.emit(crate::home::HomeEvent::OpenFolder(world.root("pack.zip")));
    });
    cx.run_until_parked();
    assert!(active.update(cx, |view, _| loaded(&other.to_string_lossy())(view)));
}

#[gpui::test]
fn an_archive_open_waits_for_persisted_extension_settings(cx: &mut TestAppContext) {
    let world = super::archive_out::World::new();
    let settings_path = world.path("settings.json");
    let mut saved = crate::settings::Settings::default();
    saved
        .disabled_extensions
        .push("arkex-plugin-archiver".into());
    std::fs::write(&settings_path, serde_json::to_vec(&saved).unwrap()).unwrap();
    let store =
        cx.update(|cx| crate::settings::SettingsStore::reading_slowly(settings_path.clone(), cx));
    let (_ws, view, cx) = world.window(cx, world.dir.path());
    record_launches(cx);
    view.update(cx, |v, cx| {
        v.navigate(world.path("pack.zip"), NavKind::New, cx);
    });
    wait_until(cx, &view, "the archive stat waits for settings", |v| {
        v.archive_waiting_for_settings_for_test()
    });
    assert!(take_launches(cx).is_empty());
    store.update(cx, |store, cx| store.finish_reading(&settings_path, cx));
    wait_until(
        cx,
        &view,
        "persisted disablement opens the browser",
        loaded(&world.root("pack.zip").to_string_lossy()),
    );
    assert!(take_launches(cx).is_empty());
    assert!(world.shell.opened.lock().is_empty());
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn explicit_open_with_bypasses_archive_opening_policy(cx: &mut TestAppContext) {
    let world = super::archive_out::World::new();
    let archive = world.path("pack.zip");
    let app = PathBuf::from("/Applications/Archive Reader.app");
    let (_ws, view, cx) = world.window(cx, world.dir.path());
    record_launches(cx);
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |store, _| {
            store.settings.open_with_extra = vec![app.clone()];
        });
    });
    let ix = view.update(cx, |v, _| {
        view_names(v)
            .iter()
            .position(|name| name == "pack.zip")
            .unwrap()
    });
    for enabled in [true, false] {
        enable_archiver(cx, enabled);
        right_click(&view, cx, Some(ix));
        run_command(&view, cx, MenuCommand::OpenWith(0));
        let count = if enabled { 1 } else { 2 };
        wait_shell_in(cx, "the chosen external app receives the archive", || {
            world.shell.programs_run.lock().len() == count
        });
        assert_eq!(
            world.shell.programs_run.lock()[count - 1],
            (app.clone(), vec![archive.clone()])
        );
        assert!(take_launches(cx).is_empty());
    }
}

#[gpui::test]
fn a_late_archive_copy_cannot_navigate_the_next_location(cx: &mut TestAppContext) {
    use crate::explorer::AppEvent;
    let world = super::archive_out::World::new();
    let other = world.folder("other");
    let (_ws, view, cx) = world.window(cx, world.dir.path());
    let generation = view.update(cx, |v, _| v.listing_generation_for_test());
    super::archive_out::go(&view, cx, &other);
    view.update(cx, |v, _| {
        v.queue_event_for_test(AppEvent::OpenCopiedFiles {
            generation,
            paths: vec![world.path("pack.zip")],
        });
    });
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| loaded(&other.to_string_lossy())(v)));
}

#[gpui::test]
fn a_delayed_archive_open_keeps_its_home_pane_after_a_split_switch(cx: &mut TestAppContext) {
    use crate::explorer::AppEvent;
    let world = super::archive_out::World::new();
    let other = world.folder("other");
    let root = world.root("pack.zip");
    let (ws, owner, cx) = world.window(cx, world.dir.path());
    open_home(cx, false);
    let generation = owner.update(cx, |v, _| v.listing_generation_for_test());
    let (release, gate) = flume::bounded(1);
    let source = owner.clone();
    let folder = root.clone();
    cx.update(|_, cx| {
        cx.spawn(async move |cx| {
            let _ = gate.recv_async().await;
            source.update(cx, |v, _| {
                v.queue_event_for_test(AppEvent::OpenFolder { generation, folder });
            });
        })
        .detach();
    });
    ws.update_in(cx, |ws, window, cx| ws.split(0, other.clone(), window, cx));
    let active = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(
        cx,
        &active,
        "other split side",
        loaded(&other.to_string_lossy()),
    );
    release.send(()).unwrap();
    wait_until(
        cx,
        &owner,
        "the original pane opens its archive",
        loaded(&root.to_string_lossy()),
    );
    assert!(active.update(cx, |v, _| loaded(&other.to_string_lossy())(v)));
    assert_eq!(
        ws.update(cx, |ws, _| ws.active_view().entity_id()),
        active.entity_id()
    );
}

#[gpui::test]
fn explicit_default_fallback_does_not_relaunch_arke(cx: &mut TestAppContext) {
    let world = super::archive_out::World::new();
    let path = world.path("pack.zip");
    world.shell.arke_types.lock().push("zip".into());
    let (_ws, view, cx) = world.window(cx, world.dir.path());
    record_launches(cx);
    view.update_in(cx, |view, window, cx| {
        view.error_action = Some(crate::explorer::ErrorAction::OpenDefault(path));
        view.run_error_action(window, cx);
    });
    wait_until(cx, &view, "self-associated defaults are refused", |view| {
        view.error.as_ref().is_some_and(|error| {
            error.contains(&crate::shell::ShellError::OpensWithArke.to_string())
        })
    });
    assert!(world.shell.opened.lock().is_empty());
    assert!(take_launches(cx).is_empty());
}
