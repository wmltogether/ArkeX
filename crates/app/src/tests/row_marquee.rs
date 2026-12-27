// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Where a press and drag on a row starts decides what it does, as in File Explorer (#917, #871):
//! on the item's icon or on the text of one of its cells it drags the item; on the row's blank
//! space (after a short name, the empty part of the right-aligned Size cell) it draws a marquee,
//! unless the row was selected already: a selected row drags from anywhere (#973).

use super::*;
use crate::prefs::Col;
use gpui::{Bounds, Modifiers, MouseButton, Pixels, Point, point, px};

const NAMES: [&str; 5] = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];

/// A wide window on a folder of five short-named files with a date, in Details.
fn open_rows(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs.insert_dir(
        r"C:\r",
        NAMES
            .iter()
            .map(|n| Entry::new(*n, EntryKind::File, 1, Some(modified), 0))
            .collect(),
    );
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::default(), r"C:\r");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    cx.simulate_resize(gpui::size(px(1400.), px(800.)));
    cx.run_until_parked();
    (view, cx)
}

fn drawn(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} not drawn"))
}

/// The middle of list row `row` (counted from 0) at `x`.
fn on_row(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    x: Pixels,
    row: f32,
) -> Point<Pixels> {
    let (list, height) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    point(x, list.top() + height * (row + 0.5))
}

/// Where `col` starts, in window coordinates, and how wide it is.
fn column(view: &Entity<Explorer>, cx: &mut VisualTestContext, col: Col) -> (Pixels, Pixels) {
    view.update(cx, |v, _| v.header_columns_for_test())
        .into_iter()
        .find(|(c, _, _)| *c == col)
        .map_or_else(
            || panic!("{col:?} should be shown"),
            |(_, left, width)| (left, width),
        )
}

/// Presses at `from` and moves two rows down with the button held (not released).
fn press_and_move(view: &Entity<Explorer>, cx: &mut VisualTestContext, from: Point<Pixels>) {
    let row = view.update(cx, |v, _| v.row_height());
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        from + point(px(6.), px(4.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.simulate_mouse_move(
        from + point(px(6.), row * 2.),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
}

fn release(view: &Entity<Explorer>, cx: &mut VisualTestContext, from: Point<Pixels>) {
    let row = view.update(cx, |v, _| v.row_height());
    cx.simulate_mouse_up(
        from + point(px(6.), row * 2.),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
}

/// A press and drag from `from` drags the item: no marquee.
fn assert_drags(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    from: Point<Pixels>,
    what: &str,
) {
    press_and_move(view, cx, from);
    assert!(
        cx.update(|_, cx| cx.has_active_drag()),
        "a drag from {what} drags the item"
    );
    assert!(
        !view.update(cx, |v, _| v.marquee_started_for_test()),
        "and draws no marquee from {what}"
    );
    release(view, cx, from);
}

/// A press and drag from `from` (on row 0) draws a marquee over rows 0 to 2: no file drag.
fn assert_marquee(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    from: Point<Pixels>,
    what: &str,
) {
    press_and_move(view, cx, from);
    assert!(
        !cx.update(|_, cx| cx.has_active_drag()),
        "a drag from {what} drags no file"
    );
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)),
        ["a.txt", "b.txt", "c.txt"],
        "a drag from {what} selects the rows its box reaches"
    );
    release(view, cx, from);
    assert_eq!(
        view.update(cx, |v, _| selected_names(v)).len(),
        3,
        "letting go keeps the box's selection"
    );
}

/// #1313: once the list has scrolled while a marquee is drawn, where it started is far above what
/// is shown; its box stays inside the list instead of drawing over the tabs and the toolbar.
#[gpui::test]
fn a_marquee_box_stays_inside_the_list_once_it_scrolled(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs.insert_dir(
        r"C:\many",
        (0..300)
            .map(|i| {
                Entry::new(
                    format!("f{i:03}.txt").as_str(),
                    EntryKind::File,
                    1,
                    Some(modified),
                    0,
                )
            })
            .collect(),
    );
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::default(), r"C:\many");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\many"));
    cx.simulate_resize(gpui::size(px(1400.), px(800.)));
    cx.run_until_parked();
    let x = drawn(cx, "name:f000.txt").right() + px(40.);
    let from = on_row(&view, cx, x, 2.);
    press_and_move(&view, cx, from);
    assert!(view.update(cx, |v, _| v.marquee_started_for_test()));
    // The list scrolls far down under the held button, then the pointer moves on.
    view.update(cx, |v, _| v.set_list_scroll_for_test(px(3000.)));
    let list = view.update(cx, |v, _| v.list_bounds_for_test());
    cx.simulate_mouse_move(
        point(x + px(20.), list.bottom() - px(30.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.run_until_parked();
    let shown = drawn(cx, "marquee-box");
    assert!(
        shown.top() >= list.top() - px(0.5) && shown.bottom() <= list.bottom() + px(0.5),
        "the box {shown:?} stays in the list {list:?}"
    );
    cx.simulate_mouse_up(
        point(x + px(20.), list.bottom() - px(30.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
}

#[gpui::test]
fn a_drag_from_the_name_text_drags_the_item(cx: &mut TestAppContext) {
    let (view, cx) = open_rows(cx);
    let from = drawn(cx, "name:b.txt").center();
    assert_drags(&view, cx, from, "the name");
}

#[gpui::test]
fn a_drag_from_the_blank_after_a_short_name_draws_a_marquee(cx: &mut TestAppContext) {
    let (view, cx) = open_rows(cx);
    let name = drawn(cx, "name:a.txt");
    let (left, width) = column(&view, cx, Col::Name);
    let x = name.right() + px(40.);
    assert!(x < left + width, "still in the Name column");
    let from = point(x, name.center().y);
    assert_marquee(&view, cx, from, "the blank after the name");
}

/// #973: files selected with a marquee drag together from the blank space of any of their rows,
/// and a single selected one does too; a row that isn't selected still draws a new marquee.
#[gpui::test]
fn a_selected_row_drags_from_its_blank_space(cx: &mut TestAppContext) {
    let (view, cx) = open_rows(cx);
    let x = drawn(cx, "name:a.txt").right() + px(40.);
    let blank = |cx: &mut VisualTestContext, row: f32| on_row(&view, cx, x, row);
    let first = blank(cx, 0.);
    assert_marquee(&view, cx, first, "the blank of an unselected row");

    let second = blank(cx, 1.);
    press_and_move(&view, cx, second);
    assert!(cx.update(|_, cx| cx.has_active_drag()), "the files drag");
    assert!(!view.update(cx, |v, _| v.marquee_started_for_test()));
    let dragged = view.update(cx, |v, _| v.dragged(1, None).paths.len());
    assert_eq!(dragged, 3, "all the selected files");
    release(&view, cx, second);

    // One selected file, by a click on its row.
    let fourth = blank(cx, 3.);
    cx.simulate_click(fourth, Modifiers::none());
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["d.txt"]);
    assert_drags(&view, cx, fourth, "the blank of the selected row");

    // The others are not selected: a marquee again, in place of that selection.
    assert_marquee(&view, cx, first, "the blank of another row");
}

/// The secondary modifier held before dragging selected files keeps all of them selected: the
/// press unselects none, and a modifier+click without a drag takes the item out on release.
#[gpui::test]
fn a_ctrl_drag_takes_the_whole_selection(cx: &mut TestAppContext) {
    let (view, cx) = open_rows(cx);
    let names = |cx: &mut VisualTestContext| view.update(cx, |v, _| selected_names(v));
    let secondary = cx.update(|_, cx| Modifiers::secondary_key(cx));
    let first = drawn(cx, "name:a.txt").center();
    let second = drawn(cx, "name:b.txt").center();
    let third = drawn(cx, "name:c.txt").center();
    cx.simulate_click(first, Modifiers::none());
    cx.simulate_click(second, secondary);
    cx.simulate_click(third, secondary);
    assert_eq!(names(cx), ["a.txt", "b.txt", "c.txt"]);

    // From the name, and from the row's blank space.
    for from in [second, point(second.x + px(80.), second.y)] {
        let to = from + point(px(30.), px(4.));
        cx.simulate_mouse_down(from, MouseButton::Left, secondary);
        cx.simulate_mouse_move(
            from + point(px(8.), px(2.)),
            Some(MouseButton::Left),
            secondary,
        );
        cx.simulate_mouse_move(to, Some(MouseButton::Left), secondary);
        cx.run_until_parked();
        assert!(cx.update(|_, cx| cx.has_active_drag()), "the files drag");
        assert_eq!(view.update(cx, |v, _| v.dragged(1, None).paths.len()), 3);
        cx.simulate_keystrokes("escape");
        cx.simulate_mouse_up(to, MouseButton::Left, secondary);
        cx.run_until_parked();
        assert_eq!(names(cx), ["a.txt", "b.txt", "c.txt"], "still selected");
    }

    cx.simulate_mouse_down(second, MouseButton::Left, secondary);
    assert_eq!(names(cx).len(), 3, "not before the release");
    cx.simulate_mouse_up(second, MouseButton::Left, secondary);
    assert_eq!(names(cx), ["a.txt", "c.txt"]);
}

#[gpui::test]
fn a_drag_from_the_date_text_drags_the_item(cx: &mut TestAppContext) {
    let (view, cx) = open_rows(cx);
    let (left, _) = column(&view, cx, Col::Modified);
    let from = on_row(&view, cx, left + px(6.), 1.);
    assert_drags(&view, cx, from, "the date");
}

#[gpui::test]
fn a_drag_from_the_empty_left_of_the_size_draws_a_marquee(cx: &mut TestAppContext) {
    let (view, cx) = open_rows(cx);
    let (left, _) = column(&view, cx, Col::Size);
    let from = on_row(&view, cx, left + px(3.), 0.);
    assert_marquee(&view, cx, from, "the empty left part of the Size cell");
}

#[gpui::test]
fn a_drag_from_the_icon_drags_the_item(cx: &mut TestAppContext) {
    let (view, cx) = open_rows(cx);
    let (left, _) = column(&view, cx, Col::Name);
    let from = on_row(&view, cx, left + crate::theme::icon() / 2., 1.);
    assert_drags(&view, cx, from, "the icon");
}

/// The column view's current column: beside a short name the row is blank too.
#[gpui::test]
fn the_column_view_draws_a_marquee_from_beside_a_name(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\m", vec![dir("one")]);
    fs.insert_dir(r"C:\m\one", NAMES.iter().map(|n| file(n, 1)).collect());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::default(), r"C:\m\one");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\m\one"));
    cx.simulate_resize(gpui::size(px(1400.), px(800.)));
    cx.dispatch_action(crate::explorer::ViewColumns);
    wait_until(cx, &view, "the column view", Explorer::columns_active);
    cx.run_until_parked();
    let name = drawn(cx, "name:a.txt");
    assert_marquee(
        &view,
        cx,
        point(name.right() + px(30.), name.center().y),
        "beside the name",
    );
    let name = drawn(cx, "name:b.txt");
    assert_drags(&view, cx, name.center(), "the name");
}

#[cfg(target_os = "macos")]
fn assert_command_double_click_opens_background_tab(
    ws: &Entity<Workspace>,
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    root: &str,
    sub: &Path,
) {
    use gpui::{MouseDownEvent, MouseUpEvent};
    let names = |cx: &mut VisualTestContext| view.update(cx, |v, _| selected_names(v));
    let secondary = cx.update(|_, cx| Modifiers::secondary_key(cx));
    let row0 = drawn(cx, "name:dir_a").center();
    let row1 = drawn(cx, "name:b.txt").center();
    cx.simulate_click(row1, Modifiers::none());
    assert_eq!(names(cx), ["b.txt"]);
    for click_count in [1, 2] {
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: row0,
            modifiers: secondary,
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: row0,
            modifiers: secondary,
            click_count,
        });
    }
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| loaded(root)(v)),
        "Cmd+double-click must keep the current tab in the original folder"
    );
    ws.update(cx, |ws, cx| {
        assert_eq!(
            tab_paths(ws, cx),
            [Some(PathBuf::from(root)), Some(sub.to_path_buf())],
            "Cmd+double-click opens exactly one background directory tab"
        );
        assert_eq!(ws.active, 0, "new tab opens in the background");
    });
    assert_eq!(
        names(cx),
        ["dir_a", "b.txt"],
        "Cmd+double-click keeps the clicked folder selected"
    );
}

fn assert_single_click_secondary_selection(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    root: &str,
    sub: &Path,
) {
    let names = |cx: &mut VisualTestContext| view.update(cx, |v, _| selected_names(v));
    let secondary = cx.update(|_, cx| Modifiers::secondary_key(cx));
    let row0 = drawn(cx, "name:dir_a").center();
    // Single-click mode: secondary+click selects/toggles without entering the folder, even if
    // Command is released between press and release on macOS; a plain click still opens it.
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.single_click = true, cx));
        crate::prefs::apply(
            &crate::settings::SettingsStore::global(cx)
                .read(cx)
                .settings
                .clone(),
            cx,
        );
    });
    cx.run_until_parked();
    cx.simulate_click(row0, secondary);
    assert!(
        view.update(cx, |v, _| loaded(root)(v)),
        "secondary+click in single-click mode must not open the folder"
    );
    assert_eq!(names(cx), ["dir_a"]);
    cx.simulate_click(row0, secondary);
    assert!(names(cx).is_empty(), "second secondary+click unselects");
    #[cfg(target_os = "macos")]
    {
        cx.simulate_mouse_down(row0, MouseButton::Left, secondary);
        cx.simulate_mouse_up(row0, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert!(
            view.update(cx, |v, _| loaded(root)(v)),
            "releasing Cmd before mouse-up must not open in single-click mode"
        );
        assert_eq!(names(cx), ["dir_a"]);
        cx.simulate_mouse_down(row0, MouseButton::Left, secondary);
        cx.simulate_mouse_up(row0, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert!(
            view.update(cx, |v, _| loaded(root)(v)),
            "releasing Cmd before mouse-up on a selected row must not open"
        );
        assert!(names(cx).is_empty(), "release still unselects dir_a");
    }
    cx.simulate_click(row0, Modifiers::none());
    wait_until(
        cx,
        view,
        "plain click opens folder in single-click mode",
        loaded(sub.to_str().expect("utf-8 path")),
    );
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(|st| st.single_click = false, cx));
        crate::prefs::apply(
            &crate::settings::SettingsStore::global(cx)
                .read(cx)
                .settings
                .clone(),
            cx,
        );
    });
}

/// Secondary+click, Shift+click, secondary+Shift+click, additive marquee starts, and single-click
/// mode follow the platform secondary modifier (Cmd on macOS, Ctrl elsewhere) without opening
/// items on secondary clicks.
#[gpui::test]
fn secondary_modifier_click_and_marquee_selection_in_folder_list(cx: &mut TestAppContext) {
    let root = if cfg!(windows) { r"C:\m" } else { "/m" };
    let sub = std::path::Path::new(root).join("dir_a");
    let fs = FakeFs::new();
    fs.insert_dir(
        root,
        vec![
            dir("dir_a"),
            file("b.txt", 1),
            file("c.txt", 1),
            file("d.txt", 1),
        ],
    );
    fs.insert_many(sub.to_str().expect("utf-8 path"), 1);
    let (ws, cx) = setup_workspace(cx, fs, root);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(root));
    cx.run_until_parked();

    let names = |cx: &mut VisualTestContext| view.update(cx, |v, _| selected_names(v));
    let secondary = cx.update(|_, cx| Modifiers::secondary_key(cx));
    let secondary_shift = Modifiers {
        shift: true,
        ..secondary
    };
    let row0 = drawn(cx, "name:dir_a").center();
    let row1 = drawn(cx, "name:b.txt").center();
    let row2 = drawn(cx, "name:c.txt").center();
    let row3 = drawn(cx, "name:d.txt").center();

    // Empty start: Shift+click selects and anchors, then Shift+click extends.
    let (bounds, row_h) = view.update(cx, |v, _| (v.list_bounds_for_test(), v.row_height()));
    let empty = point(bounds.left() + px(200.), bounds.top() + row_h * 6.5);
    cx.simulate_click(empty, Modifiers::none());
    assert!(names(cx).is_empty());

    cx.simulate_click(row1, Modifiers::shift());
    assert_eq!(names(cx), ["b.txt"]);
    cx.simulate_click(row3, Modifiers::shift());
    assert_eq!(names(cx), ["b.txt", "c.txt", "d.txt"]);

    // Secondary+click toggles unselected row in and selected row out on release.
    cx.simulate_click(row0, secondary);
    assert_eq!(names(cx), ["dir_a", "b.txt", "c.txt", "d.txt"]);
    cx.simulate_click(row2, secondary);
    assert_eq!(names(cx), ["dir_a", "b.txt", "d.txt"]);

    // Secondary+Shift extends additively from the anchor (c.txt) to d.txt, keeping dir_a and b.txt.
    cx.simulate_click(row3, secondary_shift);
    assert_eq!(names(cx), ["dir_a", "b.txt", "c.txt", "d.txt"]);

    // Cmd+double-click preserves the current tab and selection while opening in the background.
    #[cfg(target_os = "macos")]
    assert_command_double_click_opens_background_tab(&ws, &view, cx, root, &sub);

    // Additive marquee from blank space of an unselected row keeps the existing selection.
    cx.simulate_click(row0, Modifiers::none());
    assert_eq!(names(cx), ["dir_a"]);
    let blank_x = drawn(cx, "name:b.txt").right() + px(40.);
    let from = on_row(&view, cx, blank_x, 2.);
    let to = on_row(&view, cx, blank_x + px(20.), 3.);
    cx.simulate_mouse_down(from, MouseButton::Left, secondary);
    cx.simulate_mouse_move(
        from + point(px(8.), px(2.)),
        Some(MouseButton::Left),
        secondary,
    );
    cx.simulate_mouse_move(to, Some(MouseButton::Left), secondary);
    cx.simulate_mouse_up(to, MouseButton::Left, secondary);
    cx.run_until_parked();
    assert_eq!(names(cx), ["dir_a", "c.txt", "d.txt"]);

    // Additive marquee from empty space preserves existing selection; on macOS, Control does not.
    cx.simulate_click(row0, Modifiers::none());
    cx.simulate_mouse_down(empty, MouseButton::Left, secondary);
    cx.simulate_mouse_move(
        point(empty.x + px(20.), row3.y),
        Some(MouseButton::Left),
        secondary,
    );
    cx.simulate_mouse_up(
        point(empty.x + px(20.), row3.y),
        MouseButton::Left,
        secondary,
    );
    cx.run_until_parked();
    assert_eq!(names(cx), ["dir_a", "d.txt"]);

    #[cfg(target_os = "macos")]
    {
        cx.simulate_click(empty, Modifiers::control());
        assert!(
            names(cx).is_empty(),
            "Control+click on empty space does not preserve macOS selection"
        );
    }

    assert_single_click_secondary_selection(&view, cx, root, &sub);
}
