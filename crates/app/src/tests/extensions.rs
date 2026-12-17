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
            store.update(|settings| settings.language = Language::En, cx);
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
