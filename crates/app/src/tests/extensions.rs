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
    world.shell.folder_types.lock().push("zip");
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
    world.shell.folder_types.lock().clear();
    typed_path(cx, &archive);
    wait_shell_in(
        cx,
        "a separately chosen application still opens the archive",
        || *world.shell.opened.lock() == [archive.clone()],
    );
    wait_until(
        cx,
        &view,
        "the parent stays visible",
        loaded(&world.dir.path().to_string_lossy()),
    );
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
    assert!(world.shell.opened.lock().is_empty());
    assert!(
        view.update(cx, |v, _| loaded(&world.root("box.zip").to_string_lossy())(
            v
        ))
    );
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
        v.queue_event_for_test(AppEvent::OpenFolder(root.clone()));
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
        v.queue_event_for_test(AppEvent::OpenFolder(root.clone()));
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
        v.queue_event_for_test(AppEvent::OpenCopiedFiles(vec![archive.clone()]));
    });
    enable_archiver(cx, true);
    assert_eq!(next_launch(cx), archive);
    assert!(world.shell.opened.lock().is_empty());
}
