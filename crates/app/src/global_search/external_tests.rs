// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use super::*;
use crate::platform::external_search::MenuFixture;

#[gpui::test]
fn stale_share_action_cannot_enable_legacy_search(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        apply_network_search(
            PathBuf::from("smb://example.test/share"),
            SearchIntent::Add,
            cx,
        );
        let settings = &SettingsStore::global(cx).read(cx).settings;
        assert!(settings.search_network.is_empty());
        assert!(!settings.global_search);
    });
}

#[gpui::test]
fn stale_removal_cannot_select_the_replacement_folder(cx: &mut gpui::TestAppContext) {
    let fixture = MenuFixture::new(cx);
    let intent = cx.update(|cx| {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        folder_search_state(settings, &[], &fixture.path, cx).unwrap()
    });
    assert_eq!(intent, SearchIntent::Remove);
    fixture.replace_after_removal(cx);
    cx.update(|cx| apply_folder_search(fixture.path.clone(), intent, cx));
    MenuFixture::assert_no_opt_in(cx);
}
