// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Home's title row clears the native controls when the sidebar narrows or disappears.

use gpui::{Bounds, Pixels, px, size};

use super::*;
use crate::settings::{Settings, SettingsStore, SidebarSection, TabLayout, TabStripPlace};
use crate::theme;

fn settle(cx: &mut VisualTestContext) {
    for _ in 0..4 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

fn change(cx: &mut VisualTestContext, change: impl FnOnce(&mut Settings) + 'static) {
    cx.update(|_, cx| SettingsStore::global(cx).update(cx, |store, cx| store.update(change, cx)));
    settle(cx);
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

fn assert_caption_clearance(cx: &mut VisualTestContext, selector: &'static str) {
    let row = bounds(cx, selector);
    let toggle = bounds(cx, "sidebar-toggle");
    assert!(
        row.left() >= toggle.right() + theme::s_8(),
        "{row:?} clears {toggle:?}"
    );
    assert!((row.center().y - toggle.center().y).abs() < px(0.5));
    assert!(row.size.width > px(0.));
}

fn open(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_many("/home-title-fixture", 1);
    let (ws, cx) = setup_workspace(cx, fs, "/home-title-fixture");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(
        cx,
        &view,
        "the folder is listed",
        loaded("/home-title-fixture"),
    );
    cx.simulate_resize(size(px(1500.), px(900.)));
    change(cx, |settings| {
        settings.tab_layout = TabLayout::Horizontal;
        settings.tab_strip_place = TabStripPlace::OwnRow;
    });
    (ws, cx)
}

#[gpui::test]
fn collapsed_home_title_clears_the_native_controls(cx: &mut TestAppContext) {
    let (_ws, cx) = open(cx);
    cx.dispatch_action(crate::workspace::GoHome);
    settle(cx);
    change(cx, |settings| settings.sidebar_collapsed = true);
    assert!(theme::sidebar_collapsed());
    assert_caption_clearance(cx, "home-title-row");
}

#[gpui::test]
fn the_active_split_home_uses_the_same_native_title_inset(cx: &mut TestAppContext) {
    let (ws, cx) = open(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    view.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    settle(cx);
    assert_eq!(ws.update(cx, |ws, _| ws.pane_views().len()), 2);
    cx.dispatch_action(crate::workspace::GoHome);
    settle(cx);
    change(cx, |settings| settings.sidebar_collapsed = true);
    assert!(ws.update(cx, |ws, cx| ws.home_recent_completions(cx).is_some()));
    assert!(
        cx.debug_bounds("file-list").is_some(),
        "the other side remains a folder"
    );
    assert_caption_clearance(cx, "home-title-row");
}

#[gpui::test]
fn hiding_the_whole_sidebar_closes_home_and_keeps_native_title_clearance(cx: &mut TestAppContext) {
    let (ws, cx) = open(cx);
    cx.dispatch_action(crate::workspace::GoHome);
    settle(cx);
    assert!(cx.debug_bounds("home-title-row").is_some());
    change(cx, |settings| {
        settings.sidebar_collapsed = false;
        settings.hidden_sections = vec![
            SidebarSection::Home,
            SidebarSection::Favorites,
            SidebarSection::ThisPc,
            SidebarSection::Network,
            SidebarSection::Shelf,
        ];
        settings.recycle_pinned = false;
    });
    assert!(theme::sidebar_gone());
    assert!(cx.debug_bounds("home-title-row").is_none());
    assert!(ws.update(cx, |ws, cx| ws.home_recent_completions(cx).is_none()));
    assert_caption_clearance(cx, "title-row");
}
