// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the Properties window (`properties.rs`): what it shows for one item, several
//! items, folders and drives, and that every change applies at once and reports failures.

use arke_core::format::format_size;
use gpui::Modifiers;

use super::screen::Screen;
use super::*;
use crate::properties::{Properties, Tri};
use crate::shell::{ATTR_HIDDEN, ATTR_READONLY};

pub(super) const PLACEHOLDER: u32 = 0x40_0000;

pub(super) fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

pub(super) fn services(fs: &Arc<FakeFs>, shell: &Arc<FakeShell>) -> Services {
    Services {
        fs: Arc::clone(fs) as Arc<dyn arke_core::fs::Fs>,
        shell: Arc::clone(shell) as Arc<dyn Shell>,
        remotes: crate::remote_shell::test_remotes(),
    }
}

/// A Properties window for `targets` (path, is a folder).
pub(super) fn props<'a>(
    cx: &'a mut TestAppContext,
    fs: &Arc<FakeFs>,
    shell: &Arc<FakeShell>,
    targets: &[(&str, bool)],
) -> (Entity<Properties>, &'a mut VisualTestContext) {
    props_with(cx, services(fs, shell), targets)
}

/// [`props`] with other services than a disk's.
pub(super) fn props_with<'a>(
    cx: &'a mut TestAppContext,
    services: Services,
    targets: &[(&str, bool)],
) -> (Entity<Properties>, &'a mut VisualTestContext) {
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::text_input::bind_keys(cx);
        crate::explorer::bind_keys(cx);
    });
    let targets: Vec<(PathBuf, bool)> = targets
        .iter()
        .map(|(p, dir)| (PathBuf::from(p), *dir))
        .collect();
    cx.add_window_view(move |window, cx| Properties::new(services, targets, window, cx))
}

pub(super) fn wait_for(
    cx: &mut VisualTestContext,
    view: &Entity<Properties>,
    what: &str,
    pred: impl Fn(&Properties) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if view.update(cx, |v, _| pred(v)) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub(super) fn ready(cx: &mut VisualTestContext, view: &Entity<Properties>) {
    wait_for(
        cx,
        view,
        "the items to be read",
        Properties::is_loaded_for_test,
    );
}

pub(super) fn click(cx: &mut VisualTestContext, id: &'static str) {
    let bounds = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("{id} should be drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

/// The window as a screen reader reads it.
pub(super) fn read(cx: &mut VisualTestContext) -> Screen {
    screen::connect(cx);
    Screen::read(cx)
}

/// What the row labelled `label` says, as a screen reader reads it ("Size, 4.9 KB" is "4.9 KB"):
/// its text, else the link or button it holds (Location, Target, Unblock).
pub(super) fn info(cx: &mut VisualTestContext, label: &str) -> Option<String> {
    let screen = read(cx);
    let prefix = format!("{label}, ");
    let value = |role: &str| {
        screen
            .with_role(role)
            .find_map(|n| n.label().strip_prefix(prefix.as_str()).map(str::to_owned))
    };
    value("Label").or_else(|| value("Button"))
}

/// The errors the window reads out: each one is an alert.
pub(super) fn errors(cx: &mut VisualTestContext) -> Vec<String> {
    read(cx)
        .with_role("Alert")
        .map(|n| n.label().to_owned())
        .collect()
}

/// The texts a screen reader reads in the window (a row's is "Size, 4.9 KB"; the lines under the
/// name are read as they are).
pub(super) fn texts(cx: &mut VisualTestContext) -> Vec<String> {
    read(cx).labels("Label")
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn package_general_page_shows_native_metadata_and_opens_through_the_shell(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir("/packages", vec![dir("Sample.bundle").with_package(true)]);
    fs.insert_dir("/packages/Sample.bundle", vec![file("payload", 5)]);
    let shell = Arc::new(FakeShell::default());
    let path = PathBuf::from("/packages/Sample.bundle");
    shell.bundles.lock().insert(
        path.clone(),
        crate::shell::BundleInfo {
            kind: Some("Plug-in".into()),
            name: Some("Native sample".into()),
            identifier: Some("com.arkex.bundle-fixture".into()),
            version: Some("1.2.3".into()),
            copyright: Some("Owned copyright".into()),
            architectures: vec!["arm64".into()],
            ..Default::default()
        },
    );
    let (view, cx) = props(cx, &fs, &shell, &[(path.to_str().unwrap(), true)]);
    ready(cx, &view);
    assert_eq!(info(cx, "Type").as_deref(), Some("Plug-in (arm64)"));
    assert_eq!(info(cx, "Bundle name").as_deref(), Some("Native sample"));
    assert_eq!(
        info(cx, "Bundle ID").as_deref(),
        Some("com.arkex.bundle-fixture")
    );
    assert_eq!(info(cx, "Version").as_deref(), Some("1.2.3"));
    assert_eq!(info(cx, "Copyright").as_deref(), Some("Owned copyright"));
    assert!(cx.debug_bounds("props-icon").is_some());
    assert!(shell.icons.lock().contains(&path));
    click(cx, "props-act-open");
    wait_shell_in(cx, "bundle opened", || !shell.opened.lock().is_empty());
    assert_eq!(*shell.opened.lock(), [path]);
    click(cx, "props-tab-permissions");
    assert!(cx.debug_bounds("props-bundle-kind").is_none());
    click(cx, "props-tab-general");
    assert_eq!(info(cx, "Version").as_deref(), Some("1.2.3"));
}

/// The window's title, as a screen reader names the window.
fn title(cx: &mut VisualTestContext) -> String {
    read(cx)
        .with_role("Window")
        .next()
        .map_or_default(|n| n.label().to_owned())
}

/// The size counted so far, once there is one ("Calculating…" before).
fn counted(cx: &mut VisualTestContext) -> Option<String> {
    info(cx, "Size").filter(|size| *size != t!("props.calculating"))
}

/// What a Properties window opened from the main window shows the item as, read by a screen
/// reader: the window's title and the folder the item is in.
fn shown_item(window: gpui::WindowHandle<Properties>, cx: &VisualTestContext) -> (String, String) {
    let mut cx = VisualTestContext::from_window(window.into(), &cx.cx);
    let cx = &mut cx;
    wait_screen(cx, "the Properties window to load", |cx| {
        info(cx, "Location").is_some()
    });
    (title(cx), info(cx, "Location").unwrap_or_default())
}

pub(super) fn file_fs() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\p",
        vec![
            Entry::new("a.txt", EntryKind::File, 5000, Some(at(1_600_000_000)), 0)
                .with_created(Some(at(1_500_000_000))),
            Entry::new(
                "b.txt",
                EntryKind::File,
                100,
                Some(at(1_600_000_000)),
                ATTR_HIDDEN,
            ),
            Entry::new("c.txt", EntryKind::File, 200, Some(at(1_600_000_000)), 0),
            dir("sub"),
        ],
    );
    fs
}

#[cfg(unix)]
#[gpui::test]
fn posix_properties_copies_path_and_checksum(cx: &mut TestAppContext) {
    let path = "/資料 folder/a\\b.txt";
    let fs = FakeFs::new();
    fs.insert_dir("/資料 folder", vec![file(r"a\b.txt", 3)]);
    fs.set_content(path, b"abc".to_vec());
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(path, false)]);
    ready(cx, &view);
    click(cx, "props-act-copy");
    wait_shell("property path copied", || {
        shell.clipboard_text.lock().is_some()
    });
    assert_eq!(shell.clipboard_text.lock().take().as_deref(), Some(path));
    click(cx, "props-hash");
    wait_screen(cx, "checksum available", |cx| {
        cx.debug_bounds("props-hash-copy").is_some()
    });
    click(cx, "props-hash-copy");
    wait_shell("checksum copied", || shell.clipboard_text.lock().is_some());
    assert_eq!(
        shell.clipboard_text.lock().as_deref(),
        Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
    );
    assert!(errors(cx).is_empty());
}

/// One file: name, type, where it is, both sizes, the three times and the program it opens with,
/// all from the listing and the shell; nothing is changed by looking.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_file_shows_its_details(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);

    assert_eq!(
        info(cx, "Location").as_deref(),
        Some(r"C:\p"),
        "the folder it is in"
    );
    assert_eq!(info(cx, "Size").as_deref(), Some("4.9 KB (5,000 bytes)"));
    assert_eq!(
        info(cx, "Size on disk").as_deref(),
        Some("8.0 KB (8,192 bytes)"),
        "Windows' own number for the space it takes"
    );
    for label in ["Date created", "Date modified", "Date accessed"] {
        assert_eq!(
            info(cx, label).as_deref(),
            Some("2026-01-01 00:00"),
            "{label}"
        );
    }
    assert_eq!(info(cx, "Opens with").as_deref(), Some("Notepad"));
    let name = view.update(cx, |v, cx| {
        v.name_input_for_test().read(cx).text().to_owned()
    });
    assert_eq!(name, "a.txt");
    assert!(cx.debug_bounds("props-change-app").is_some());
    assert!(cx.debug_bounds("props-readonly").is_some());
    assert!(
        shell.attribute_calls.lock().is_empty(),
        "looking changes nothing"
    );
    assert!(shell.ops().is_empty());
}

/// The window has the keyboard from the start, and a screen reader is told where: in the item's
/// Properties, not in a window with nothing focused (#795).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_screen_reader_is_in_the_properties_from_the_start(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    super::screen::connect(cx);
    let screen = super::screen::Screen::read(cx);
    let on = screen.focused().expect("something has the focus");
    assert_eq!(on.json()["aria"]["role"], "Dialog");
    assert_eq!(
        on.json()["aria"]["label"].as_str(),
        Some(format!("a.txt - {}", t!("menu.properties")).as_str())
    );
}

/// The attribute check boxes work from the keyboard: Tab reaches them, Space toggles them, and a
/// screen reader reads each as a check box with its state, "some" included (#795).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_attribute_check_boxes_work_from_the_keyboard(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(
        cx,
        &fs,
        &shell,
        &[(r"C:\p\a.txt", false), (r"C:\p\b.txt", false)],
    );
    ready(cx, &view);
    let hidden = t!("props.hidden").into_owned();
    let is_hidden = |n: &super::screen::Node<'_>| n.role() == "CheckBox" && n.label() == hidden;
    {
        let screen = read(cx);
        let node = screen
            .nodes()
            .find(|n| is_hidden(n))
            .expect("Hidden is read as a check box");
        // One of the two items is hidden.
        assert_eq!(node.json()["aria"]["toggled"], "Mixed");
    }
    let mut reached = false;
    for _ in 0..30 {
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        if read(cx).focused().is_some_and(|n| is_hidden(&n)) {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab never reaches Hidden");
    cx.simulate_keystrokes("space");
    super::dialog_keys::release(cx, "space");
    wait_for(cx, &view, "the change", |v| {
        v.attribute(ATTR_HIDDEN) == Tri::On && !shell.attribute_calls.lock().is_empty()
    });
    let screen = read(cx);
    let node = screen.focused().expect("the keyboard stays on it");
    assert!(is_hidden(&node), "{}", node.label());
    assert_eq!(node.json()["aria"]["toggled"], "True");
}

/// Several items: the total of their sizes, check boxes that say "some" when the items differ, and
/// a click that sets the attribute on all of them (and only that attribute).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn several_items_share_attributes(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(
        cx,
        &fs,
        &shell,
        &[
            (r"C:\p\a.txt", false),
            (r"C:\p\b.txt", false),
            (r"C:\p\c.txt", false),
        ],
    );
    ready(cx, &view);
    wait_for(cx, &view, "the total", |v| !v.is_counting_for_test());

    assert_eq!(info(cx, "Size").as_deref(), Some("5.2 KB (5,300 bytes)"));
    assert_eq!(info(cx, "Location").as_deref(), Some(r"C:\p"));
    assert!(
        cx.debug_bounds("props-name").is_none(),
        "several items have no name to edit"
    );
    assert!(cx.debug_bounds("props-change-app").is_none());
    assert_eq!(view.update(cx, |v, _| v.attribute(ATTR_HIDDEN)), Tri::Mixed);
    assert_eq!(view.update(cx, |v, _| v.attribute(ATTR_READONLY)), Tri::Off);

    click(cx, "props-hidden");
    wait_for(cx, &view, "the change", |v| {
        // The change runs on its own thread: wait for it to reach the shell too.
        v.attribute(ATTR_HIDDEN) == Tri::On && !shell.attribute_calls.lock().is_empty()
    });
    assert_eq!(
        *shell.attribute_calls.lock(),
        vec![(
            vec![
                PathBuf::from(r"C:\p\a.txt"),
                PathBuf::from(r"C:\p\b.txt"),
                PathBuf::from(r"C:\p\c.txt"),
            ],
            ATTR_HIDDEN,
            0
        )],
        "only the attribute that was clicked, on every item"
    );

    click(cx, "props-hidden");
    wait_for(cx, &view, "the change back", |v| {
        v.attribute(ATTR_HIDDEN) == Tri::Off && shell.attribute_calls.lock().len() == 2
    });
    assert_eq!(
        shell.attribute_calls.lock().last().map(|c| (c.1, c.2)),
        Some((0, ATTR_HIDDEN))
    );
    click(cx, "props-readonly");
    assert_eq!(view.update(cx, |v, _| v.attribute(ATTR_READONLY)), Tri::On);
    wait_for(cx, &view, "the read-only change", |_| {
        shell.attribute_calls.lock().len() == 3
    });
    assert_eq!(
        shell.attribute_calls.lock().last().map(|c| (c.1, c.2)),
        Some((ATTR_READONLY, 0))
    );
    assert!(errors(cx).is_empty());
}

/// A refused change puts the check box back and says why under it.
#[gpui::test]
fn a_refused_attribute_shows_the_error(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    shell.fail_attributes.store(true, Ordering::Relaxed);
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    #[cfg(target_os = "macos")]
    click(cx, "props-tab-permissions");

    click(cx, "props-readonly");
    wait_screen(cx, "the error", |cx| !errors(cx).is_empty());
    assert_eq!(view.update(cx, |v, _| v.attribute(ATTR_READONLY)), Tri::Off);
    let shown = errors(cx);
    assert_eq!(shown.len(), 1);
    assert!(shown[0].contains("access denied"), "{shown:?}");
    assert!(
        cx.debug_bounds("props-attr-error").is_some(),
        "drawn under the check boxes"
    );
}

/// A folder is counted in the background: the numbers arrive, with files, folders and the space
/// they take.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_is_counted_in_the_background(cx: &mut TestAppContext) {
    let fs = file_fs();
    fs.insert_dir(
        r"C:\p\sub",
        vec![
            dir("deep"),
            Entry::new("x", EntryKind::File, 4097, None, 0),
            Entry::new("cloud", EntryKind::File, 9000, None, PLACEHOLDER),
        ],
    );
    fs.insert_dir(r"C:\p\sub\deep", vec![file("y", 10)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\sub", true)]);
    ready(cx, &view);
    wait_for(cx, &view, "the count", |v| !v.is_counting_for_test());

    assert_eq!(info(cx, "Size").as_deref(), Some("13 KB (13,107 bytes)"));
    // 4097 -> 8192, a cloud file that is not here -> 0, 10 -> 4096 (4 KB clusters)
    assert_eq!(
        info(cx, "Size on disk").as_deref(),
        Some("12 KB (12,288 bytes)")
    );
    assert_eq!(info(cx, "Contains").as_deref(), Some("3 files, 1 folder"));
    assert!(
        cx.debug_bounds("props-stop").is_none(),
        "nothing left to stop"
    );
}

/// While a folder is being walked its size counts up; Stop ends it and what arrives late is
/// ignored.
#[gpui::test]
fn counting_can_be_stopped(cx: &mut TestAppContext) {
    let root = if cfg!(windows) { r"C:\big" } else { "/big" };
    let slow = Path::new(root).join("slow");
    let fs = FakeFs::new();
    fs.insert_dir(root, vec![dir("slow"), file("top", 1000)]);
    fs.insert_dir(&slow, vec![file("late", 5)]);
    fs.hang(&slow);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(root, true)]);
    wait_screen(cx, "the first count", |cx| counted(cx).is_some());

    assert!(view.update(cx, |v, _| v.is_counting_for_test()));
    assert_eq!(
        counted(cx).as_deref(),
        Some("1000 bytes …"),
        "what is counted so far shows while the rest is walked"
    );
    click(cx, "props-stop");
    assert!(view.update(cx, |v, _| v.is_stopped_for_test()));
    let stopped = counted(cx).unwrap();
    assert!(stopped.starts_with("1000 bytes"), "{stopped}");

    fs.release(&slow);
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    assert_eq!(counted(cx), Some(stopped), "the walk ended");
    assert!(view.update(cx, |v, _| v.is_stopped_for_test()));
    assert!(cx.debug_bounds("props-stop").is_none());
}

/// A disk that never answers (the first listing of the folder hangs) holds up the count, never
/// the window: it is built, drawn and takes clicks, and Stop ends the wait.
#[gpui::test]
fn a_hung_disk_never_freezes_the_window(cx: &mut TestAppContext) {
    let root = if cfg!(windows) { r"C:\big" } else { "/big" };
    let fs = FakeFs::new();
    fs.insert_dir(root, vec![file("top", 1000)]);
    fs.hang(root);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(root, true)]);
    ready(cx, &view);

    assert!(view.update(cx, |v, _| v.is_counting_for_test()));
    assert!(cx.debug_bounds("props-hero").is_some(), "drawn");
    cx.run_until_parked();
    click(cx, "props-stop");
    assert!(view.update(cx, |v, _| v.is_stopped_for_test()));
    assert!(cx.debug_bounds("props-stop").is_none());

    // The listing is let go: the worker ends, and nothing it says changes the window.
    fs.release(Path::new(root));
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.is_stopped_for_test()));
}

/// A cloud file that is not on this device: no icon is read for it, no program is asked about its
/// content, and it takes no space on disk.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_cloud_placeholder_is_never_opened(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\cloud",
        vec![Entry::new(
            "setup.exe",
            EntryKind::File,
            7_000_000,
            Some(at(1)),
            PLACEHOLDER,
        )],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\cloud\setup.exe", false)]);
    ready(cx, &view);
    wait_for(cx, &view, "the count", |v| !v.is_counting_for_test());

    assert!(
        shell.icons.lock().is_empty(),
        "an .exe placeholder gets no icon read from it"
    );
    assert_eq!(
        info(cx, "Size on disk").as_deref(),
        Some("0 bytes"),
        "even if the shell offered a number"
    );
    assert_eq!(
        info(cx, "Size").as_deref(),
        Some("6.7 MB (7,000,000 bytes)")
    );
}

/// Enter renames through the same file operation as the list (so it can be undone), after the
/// name was checked; a bad name is explained under the box and nothing runs.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_name_is_edited_in_place(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    let input = view.update(cx, |v, _| v.name_input_for_test());
    let focus = input.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, cx| window.focus(&focus, cx));

    input.update(cx, |i, cx| i.set_text("a/b.txt", cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(shell.ops().is_empty(), "a name with a slash is not used");
    assert_eq!(errors(cx).len(), 1);
    assert!(cx.debug_bounds("props-name-error").is_some());

    // Esc puts the old name back and the message goes.
    cx.simulate_keystrokes("escape");
    assert_eq!(input.read_with(cx, |i, _| i.text().to_owned()), "a.txt");
    assert!(errors(cx).is_empty());
    assert_eq!(title(cx), "a.txt - Properties");

    input.update(cx, |i, cx| i.set_text("renamed.txt", cx));
    cx.simulate_keystrokes("enter");
    // The window now stands for the renamed file: it is named after it.
    wait_screen(cx, "the new name", |cx| {
        title(cx) == "renamed.txt - Properties"
    });
    assert_eq!(
        shell.ops(),
        vec![FileOp::Rename {
            path: PathBuf::from(r"C:\p\a.txt"),
            new_name: "renamed.txt".into()
        }]
    );
    assert!(errors(cx).is_empty());
}

/// Types `name` in the window's name box and presses Enter.
fn rename_to(cx: &mut VisualTestContext, view: &Entity<Properties>, name: &'static str) {
    let input = view.update(cx, |v, _| v.name_input_for_test());
    let focus = input.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, cx| window.focus(&focus, cx));
    input.update(cx, |i, cx| i.set_text(name, cx));
    cx.simulate_keystrokes("enter");
}

/// What the window's open question asks (its title), if one is open.
fn question(cx: &mut VisualTestContext) -> Option<String> {
    read(cx)
        .with_role("AlertDialog")
        .next()
        .map(|n| n.label().to_owned())
}

/// A new extension is asked about first, as in the list: No leaves the file and puts the old name
/// back, Yes renames it.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_new_extension_is_asked_about(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    let asked = Some(t!("confirm.ext_title").into_owned());

    rename_to(cx, &view, "a.pdf");
    wait_screen(cx, "the question, or the rename", |cx| {
        question(cx).is_some() || !shell.ops().is_empty()
    });
    assert!(shell.ops().is_empty(), "renamed without asking");
    assert_eq!(question(cx), asked);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(question(cx), None);
    let input = view.update(cx, |v, _| v.name_input_for_test());
    assert_eq!(input.read_with(cx, |i, _| i.text().to_owned()), "a.txt");
    assert!(shell.ops().is_empty());

    rename_to(cx, &view, "a.pdf");
    cx.run_until_parked();
    assert_eq!(question(cx), asked);
    cx.simulate_keystrokes("enter");
    wait_screen(cx, "the new name", |cx| title(cx) == "a.pdf - Properties");
    assert_eq!(
        shell.ops(),
        [FileOp::Rename {
            path: PathBuf::from(r"C:\p\a.txt"),
            new_name: "a.pdf".into()
        }]
    );
    assert_eq!(question(cx), None);
}

/// A rename refused for lack of permission is offered as administrator, as in the list: a "no" at
/// the system's prompt asks again, a yes renames it, and no error shows either way.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_refused_rename_is_offered_as_administrator(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    shell.elevation.store(true, Ordering::Relaxed);
    let path = PathBuf::from(r"C:\p\a.txt");
    shell
        .fail_delete
        .lock()
        .push((path.clone(), FailReason::AccessDenied, Vec::new()));
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);

    rename_to(cx, &view, "b2.txt");
    wait_screen(cx, "the question, or the error", |cx| {
        question(cx).is_some() || !errors(cx).is_empty()
    });
    let asked = Some(t!("elevate.title_rename", name = "a.txt").into_owned());
    assert_eq!(question(cx), asked, "{:?}", errors(cx));

    // A no at the prompt: the question stays, for another try.
    shell.refuse_elevation.store(true, Ordering::Relaxed);
    cx.simulate_keystrokes("enter");
    wait_screen(cx, "the question again", |cx| {
        cx.debug_bounds("confirm-admin-waiting").is_none()
    });
    assert_eq!(question(cx), asked);
    assert!(shell.elevated.lock().is_empty());

    shell.refuse_elevation.store(false, Ordering::Relaxed);
    cx.simulate_keystrokes("enter");
    wait_screen(cx, "the new name", |cx| title(cx) == "b2.txt - Properties");
    let rename = FileOp::Rename {
        path,
        new_name: "b2.txt".into(),
    };
    let ran: Vec<FileOp> = shell.elevated.lock().iter().map(|o| o.op.clone()).collect();
    assert_eq!(ran, [rename]);
    assert_eq!(question(cx), None);
    assert!(errors(cx).is_empty());
}

/// The same name is no change: nothing runs.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_unchanged_name_runs_nothing(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    let input = view.update(cx, |v, _| v.name_input_for_test());
    let focus = input.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, cx| window.focus(&focus, cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(shell.ops().is_empty());
}

/// "Windows properties..." hands the items to Windows' own window; "Change..." opens Windows'
/// "Choose another app" and shows the program picked.
#[gpui::test]
#[cfg_attr(
    not(windows),
    ignore = "Windows' own Properties dialog, shown on Windows only"
)]
fn windows_own_dialogs_are_one_button_away(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(
        cx,
        &fs,
        &shell,
        &[(r"C:\p\a.txt", false), (r"C:\p\c.txt", false)],
    );
    ready(cx, &view);
    click(cx, "props-native");
    wait_for(cx, &view, "the call", |_| {
        !shell.native_properties.lock().is_empty()
    });
    assert_eq!(
        *shell.native_properties.lock(),
        vec![vec![
            PathBuf::from(r"C:\p\a.txt"),
            PathBuf::from(r"C:\p\c.txt")
        ]]
    );
}

/// A folder says whether it is shared on the network, and "Share..." opens Windows' window for
/// it (#2141); files, several items and places without sharing have no such row.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_is_shared_through_windows(app: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let none_here = |app: &mut TestAppContext, items: &[(&str, bool)]| {
        let (view, cx) = props(app, &fs, &shell, items);
        ready(cx, &view);
        cx.run_until_parked();
        assert!(cx.debug_bounds("props-share").is_none(), "{items:?}");
    };
    none_here(app, &[(r"C:\p\sub", false)]);
    *shell.network_shares.lock() = Some(Vec::new());
    none_here(app, &[(r"C:\p\a.txt", false)]);
    none_here(app, &[(r"C:\p\sub", false), (r"C:\p\a.txt", false)]);

    let (view, cx) = props(app, &fs, &shell, &[(r"C:\p\sub", false)]);
    ready(cx, &view);
    assert_eq!(info(cx, "Network sharing").as_deref(), Some("Not shared"));
    click(cx, "props-share");
    wait_screen(cx, "shared", |cx| {
        info(cx, "Network sharing").as_deref() == Some("Shared")
    });
    assert_eq!(
        *shell.network_shares.lock(),
        Some(vec![PathBuf::from(r"C:\p\sub")])
    );
}

#[gpui::test]
fn the_program_can_be_changed(cx: &mut TestAppContext) {
    let folder = if cfg!(windows) { r"C:\p" } else { "/p" };
    let path = Path::new(folder).join("a.txt");
    let fs = FakeFs::new();
    fs.insert_dir(folder, vec![file("a.txt", 5000)]);
    let shell = Arc::new(FakeShell::default());
    #[cfg(target_os = "macos")]
    shell
        .picks
        .lock()
        .push(Some(PathBuf::from("/Applications/Test Editor.app")));
    let (view, cx) = props(cx, &fs, &shell, &[(path.to_str().unwrap(), false)]);
    ready(cx, &view);
    assert_eq!(info(cx, "Opens with").as_deref(), Some("Notepad"));
    click(cx, "props-change-app");
    wait_screen(cx, "the new program", |cx| {
        info(cx, "Opens with").as_deref() == Some("Paint")
    });
    // "Change..." sets the default app; it must not open the file or use "Open with...".
    assert_eq!(*shell.set_default_app_calls.lock(), vec![path]);
    #[cfg(target_os = "macos")]
    assert_eq!(
        shell.selected_default_apps.lock()[0].1,
        Path::new("/Applications/Test Editor.app")
    );
    assert!(shell.chose_app.lock().is_empty());
    assert!(shell.opened.lock().is_empty());
    assert!(shell.native_properties.lock().is_empty());
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn macos_properties_one_off_app_selection_does_not_change_the_default(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir("/p", vec![file("a.txt", 12)]);
    let shell = Arc::new(FakeShell::default());
    shell
        .picks
        .lock()
        .push(Some("/Applications/Test Editor.app".into()));
    let (view, cx) = props(cx, &fs, &shell, &[("/p/a.txt", false)]);
    ready(cx, &view);
    click(cx, "props-act-with");
    wait_for(cx, &view, "the app action", |_| {
        !shell.programs_run.lock().is_empty() || !shell.chose_app.lock().is_empty()
    });
    wait_for(cx, &view, "the app action to settle", |view| {
        !view.is_choosing_application_for_test()
    });
    assert_eq!(
        *shell.programs_run.lock(),
        [(
            PathBuf::from("/Applications/Test Editor.app"),
            vec![PathBuf::from("/p/a.txt")]
        )]
    );
    assert!(shell.set_default_app_calls.lock().is_empty());
    assert_eq!(info(cx, "Opens with").as_deref(), Some("Notepad"));
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn macos_properties_cancelled_application_selection_keeps_the_default(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir("/p", vec![file("a.txt", 12)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[("/p/a.txt", false)]);
    ready(cx, &view);
    click(cx, "props-change-app");
    wait_for(cx, &view, "the chooser", |_| {
        !shell.pick_requests.lock().is_empty() || !shell.set_default_app_calls.lock().is_empty()
    });
    wait_for(cx, &view, "the cancellation to settle", |view| {
        !view.is_choosing_application_for_test()
    });
    assert!(shell.programs_run.lock().is_empty());
    assert!(shell.set_default_app_calls.lock().is_empty());
    assert_eq!(info(cx, "Opens with").as_deref(), Some("Notepad"));
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn macos_properties_reports_a_denied_association_change_without_changing_the_display(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir("/p", vec![file("a.txt", 12)]);
    let shell = Arc::new(FakeShell {
        application_error: Some(std::io::ErrorKind::PermissionDenied),
        ..Default::default()
    });
    shell
        .picks
        .lock()
        .push(Some("/Applications/Test Editor.app".into()));
    let (view, cx) = props(cx, &fs, &shell, &[("/p/a.txt", false)]);
    ready(cx, &view);
    click(cx, "props-change-app");
    wait_for(cx, &view, "the failed change to settle", |view| {
        !view.is_choosing_application_for_test()
    });
    assert!(cx.debug_bounds("props-app-error").is_some());
    assert_eq!(info(cx, "Opens with").as_deref(), Some("Notepad"));
    assert!(shell.programs_run.lock().is_empty());
}

#[cfg(unix)]
#[gpui::test]
fn posix_mounted_volume_properties_show_capacity_and_protect_the_mount_root(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir("/Volumes/Image", Vec::new());
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        label: "Fixture Image".into(),
        path: "/Volumes/Image".into(),
        kind: PlaceKind::Drive {
            remote: false,
            space: Some((40, 100)),
            media: crate::shell::DriveMedia::Disk,
        },
    });
    shell
        .disk_free
        .lock()
        .push(("/Volumes/Image".into(), (40, 100)));
    let (view, cx) = props(cx, &fs, &shell, &[("/Volumes/Image", true)]);
    ready(cx, &view);
    assert_eq!(info(cx, "Capacity").as_deref(), Some("100 bytes"));
    assert_eq!(info(cx, "Free").as_deref(), Some("40 bytes"));
    assert!(
        cx.debug_bounds("props-name").is_none(),
        "a mount root is not renamed as a folder"
    );
}

#[cfg(unix)]
#[gpui::test]
fn volume_properties_do_not_report_unknown_capacity_as_zero(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir("/Volumes/Image", Vec::new());
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        label: "Fixture Image".into(),
        path: "/Volumes/Image".into(),
        kind: PlaceKind::Drive {
            remote: false,
            space: None,
            media: crate::shell::DriveMedia::Disk,
        },
    });
    let (view, cx) = props(cx, &fs, &shell, &[("/Volumes/Image", true)]);
    ready(cx, &view);
    assert!(info(cx, "Capacity").is_none());
    assert!(info(cx, "Free").is_none());
    assert_eq!(info(cx, "File system").as_deref(), Some("NTFS"));
    assert!(cx.debug_bounds("props-name").is_none());
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn closing_properties_while_choosing_an_application_drops_the_late_selection(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir("/p", vec![file("a.txt", 12)]);
    let shell = Arc::new(FakeShell::default());
    let (release, gate) = flume::bounded(1);
    *shell.pick_gate.lock() = Some(gate);
    shell
        .picks
        .lock()
        .push(Some("/Applications/Test Editor.app".into()));
    let (view, cx) = props(cx, &fs, &shell, &[("/p/a.txt", false)]);
    ready(cx, &view);
    click(cx, "props-change-app");
    wait_for(cx, &view, "the chooser to start", |_| {
        !shell.pick_requests.lock().is_empty()
    });
    cx.update(|window, _| window.remove_window());
    release.send(()).unwrap();
    wait_for(cx, &view, "the late selection to be discarded", |view| {
        !view.is_choosing_application_for_test()
    });
    assert!(shell.programs_run.lock().is_empty());
    assert!(shell.selected_default_apps.lock().is_empty());
    assert!(shell.set_default_app_calls.lock().is_empty());
}

#[gpui::test]
fn the_default_app_is_shown_without_a_change_action(cx: &mut TestAppContext) {
    let folder = if cfg!(windows) { r"C:\p" } else { "/p" };
    let path = Path::new(folder).join("a.txt");
    let fs = FakeFs::new();
    fs.insert_dir(folder, vec![file("a.txt", 5000)]);
    let shell = Arc::new(FakeShell {
        properties_caps: Some(crate::shell::PropertiesCapabilities {
            read_default_app: true,
            change_default_app: false,
            ..Default::default()
        }),
        ..FakeShell::default()
    });
    let (view, cx) = props(cx, &fs, &shell, &[(path.to_str().unwrap(), false)]);
    ready(cx, &view);

    assert_eq!(info(cx, "Opens with").as_deref(), Some("Notepad"));
    assert_eq!(*shell.default_app_reads.lock(), vec![path]);
    assert!(cx.debug_bounds("props-change-app").is_none());
    assert!(cx.debug_bounds("props-act-with").is_none());
    assert!(shell.set_default_app_calls.lock().is_empty());
}

#[gpui::test]
fn an_unavailable_default_app_query_is_skipped(cx: &mut TestAppContext) {
    let folder = if cfg!(windows) { r"C:\p" } else { "/p" };
    let path = Path::new(folder).join("a.txt");
    let fs = FakeFs::new();
    fs.insert_dir(folder, vec![file("a.txt", 5000)]);
    let shell = Arc::new(FakeShell {
        properties_caps: Some(crate::shell::PropertiesCapabilities::default()),
        ..FakeShell::default()
    });
    let (view, cx) = props(cx, &fs, &shell, &[(path.to_str().unwrap(), false)]);
    ready(cx, &view);

    assert_eq!(info(cx, "Opens with"), None);
    assert!(shell.default_app_reads.lock().is_empty());
    assert!(cx.debug_bounds("props-change-app").is_none());
    assert!(shell.set_default_app_calls.lock().is_empty());
}

/// Where the system has no chooser for the default app (Linux), the program is shown and there is
/// no "Change..." to fail with an error (#2325).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn no_change_button_where_the_default_app_cannot_be_set(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    shell
        .no_default_app_change
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    assert_eq!(info(cx, "Opens with").as_deref(), Some("Notepad"));
    assert!(cx.debug_bounds("props-change-app").is_none());
}

/// A shortcut shows where it points.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_shortcut_shows_its_target(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("go.lnk", 900)]);
    let shell = Arc::new(FakeShell::default());
    shell.shortcuts.lock().push((
        PathBuf::from(r"C:\p\go.lnk"),
        PathBuf::from(r"D:\tools\app.exe"),
        false,
    ));
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\go.lnk", false)]);
    ready(cx, &view);
    assert_eq!(
        info(cx, "Target").as_deref(),
        Some(r"D:\tools\app.exe"),
        "a link to where it points"
    );
    assert!(cx.debug_bounds("props-target").is_some());
}

/// A symbolic link or junction shows where it points in the General card, not only behind
/// "Windows properties"; an item that is not a link has no such row.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_link_shows_where_it_points(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\p",
        vec![Entry::new(
            "jump",
            EntryKind::Link { is_dir: true },
            0,
            None,
            0,
        )],
    );
    fs.insert_link(r"C:\p\jump", r"D:\real\place");
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\jump", true)]);
    ready(cx, &view);
    assert_eq!(
        info(cx, "Link target").as_deref(),
        Some(r"D:\real\place"),
        "where the junction points"
    );
    assert!(cx.debug_bounds("props-link-target").is_some());
    assert_eq!(info(cx, "Target"), None, "not a shortcut");
}

/// An item that is not a link has no Link target row.
#[gpui::test]
fn a_plain_file_has_no_link_target(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    assert_eq!(info(cx, "Link target"), None);
}

/// A drive: capacity bar with used and free space and the file system, no attributes.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "Windows drive letters")]
fn a_drive_shows_its_capacity(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let shell = Arc::new(FakeShell::default());
    shell
        .disk_free
        .lock()
        .push((PathBuf::from(r"C:\"), (250_000_000_000, 1_000_000_000_000)));
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\", true)]);
    ready(cx, &view);
    assert_eq!(
        read(cx).labels("Heading"),
        [r"Data (C:\)"],
        "named by its label"
    );
    let size = |bytes: u64, count: &str| format!("{} ({count} bytes)", format_size(bytes));
    assert_eq!(info(cx, "File system").as_deref(), Some("NTFS"));
    assert_eq!(
        info(cx, "Used"),
        Some(size(750_000_000_000, "750,000,000,000"))
    );
    assert_eq!(
        info(cx, "Free"),
        Some(size(250_000_000_000, "250,000,000,000"))
    );
    assert_eq!(
        info(cx, "Capacity"),
        Some(size(1_000_000_000_000, "1,000,000,000,000"))
    );
    assert!(cx.debug_bounds("props-capacity").is_some());
    let used = cx.debug_bounds("props-capacity-used").unwrap();
    let whole = cx.debug_bounds("props-capacity").unwrap();
    let share = used.size.width / whole.size.width;
    assert!((share - 0.75).abs() < 0.02, "75% used, drawn {share}");
    assert!(cx.debug_bounds("props-file-system").is_some());
    assert!(
        cx.debug_bounds("props-readonly").is_none(),
        "a drive has no attributes here"
    );
    assert!(
        cx.debug_bounds("props-name").is_none(),
        "nor a name to edit"
    );
}

/// Esc closes the window.
#[gpui::test]
fn escape_closes_the_window(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.windows().is_empty(), "the window is gone");
}

/// Cmd+W on macOS (Ctrl+W elsewhere) closes the window too, like Esc (#566).
#[gpui::test]
fn ctrl_w_closes_the_window(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\p\a.txt", false)]);
    ready(cx, &view);
    #[cfg(target_os = "macos")]
    {
        cx.simulate_keystrokes("ctrl-w");
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1, "Ctrl+W does not close on macOS");
        cx.simulate_keystrokes("cmd-w");
    }
    #[cfg(not(target_os = "macos"))]
    cx.simulate_keystrokes("ctrl-w");
    cx.run_until_parked();
    assert!(cx.windows().is_empty(), "the window is gone");
}

/// A window cancels a count that is still running when it closes.
#[gpui::test]
fn closing_the_window_stops_the_count(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\big", vec![dir("slow"), file("top", 1)]);
    fs.insert_dir(r"C:\big\slow", vec![file("late", 5)]);
    fs.hang(r"C:\big\slow");
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = props(cx, &fs, &shell, &[(r"C:\big", true)]);
    wait_screen(cx, "the first count", |cx| counted(cx).is_some());
    let cancel = view.update(cx, |v, _| v.cancel_for_test());
    assert!(!cancel.load(Ordering::Relaxed));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.run_until_parked();
    assert!(cancel.load(Ordering::Relaxed));
    fs.release(Path::new(r"C:\big\slow"));
}

/// Alt+Enter in a folder routes directly to the native Windows Properties shell dialog; with
/// nothing selected it targets the folder itself.
#[cfg(windows)]
#[gpui::test]
fn alt_enter_dispatches_to_native_properties(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "the folder", loaded(r"C:\p"));
    assert!(properties_windows(cx).is_empty());

    let row = cx.debug_bounds("name:a.txt").expect("the row is drawn");
    cx.simulate_click(row.center(), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("alt-enter");
    wait_shell_in(cx, "native properties call", || {
        shell.native_properties.lock().len() == 1
    });
    assert!(properties_windows(cx).is_empty());
    assert_eq!(
        *shell.native_properties.lock(),
        vec![vec![PathBuf::from(r"C:\p\a.txt")]]
    );

    // The list still has the focus; a second request dispatches again, including with AltGr.
    cx.simulate_keystrokes("ctrl-alt-enter");
    wait_shell_in(cx, "second native properties call", || {
        shell.native_properties.lock().len() == 2
    });
    assert!(properties_windows(cx).is_empty());
}

/// #337: Alt+double-click dispatches Windows native Properties for the item, instead of opening it.
#[gpui::test]
fn alt_double_click_opens_the_window(cx: &mut TestAppContext) {
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent};
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "the folder", loaded(r"C:\p"));
    let row = cx
        .debug_bounds("name:a.txt")
        .expect("the row is drawn")
        .center();
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    cx.simulate_click(row, alt);
    cx.simulate_event(MouseDownEvent {
        position: row,
        modifiers: alt,
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position: row,
        modifiers: alt,
        button: MouseButton::Left,
        click_count: 2,
    });
    wait_shell_in(cx, "native properties call", || {
        !shell.native_properties.lock().is_empty()
    });
    assert!(properties_windows(cx).is_empty());
    assert_eq!(
        *shell.native_properties.lock(),
        vec![vec![PathBuf::from(r"C:\p").join("a.txt")]]
    );
    assert!(shell.opened.lock().is_empty(), "not opened");
}

/// Presses and releases the left button on `at` with this click count and modifiers.
fn press_release(
    cx: &mut VisualTestContext,
    at: gpui::Point<gpui::Pixels>,
    m: Modifiers,
    n: usize,
) {
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent};
    cx.simulate_event(MouseDownEvent {
        position: at,
        modifiers: m,
        button: MouseButton::Left,
        click_count: n,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position: at,
        modifiers: m,
        button: MouseButton::Left,
        click_count: n,
    });
    cx.run_until_parked();
}

fn properties_windows(cx: &mut VisualTestContext) -> Vec<gpui::WindowHandle<Properties>> {
    cx.windows()
        .into_iter()
        .filter_map(|w| w.downcast::<Properties>())
        .collect()
}

fn set_single_click(on: bool, cx: &TestAppContext) {
    cx.update(|cx| {
        crate::prefs::apply(
            &crate::settings::Settings {
                single_click: on,
                ..crate::settings::Settings::default()
            },
            cx,
        );
    });
}

/// #493: with "Open items with a single click", Alt+click dispatches Windows native Properties
/// for the item, without opening it.
#[gpui::test]
fn alt_click_opens_the_window_in_single_click_mode(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "the folder", loaded(r"C:\p"));
    set_single_click(true, cx);
    let row = cx
        .debug_bounds("name:a.txt")
        .expect("the row is drawn")
        .center();
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    press_release(cx, row, alt, 1);
    wait_shell_in(cx, "native properties call", || {
        !shell.native_properties.lock().is_empty()
    });
    let windows = properties_windows(cx);
    set_single_click(false, cx);
    assert!(windows.is_empty());
    assert_eq!(
        *shell.native_properties.lock(),
        vec![vec![PathBuf::from(r"C:\p").join("a.txt")]]
    );
    assert!(shell.opened.lock().is_empty(), "not opened");
    assert!(view.update(cx, |v, _| loaded(r"C:\p")(v)), "not navigated");
}

/// #493: Alt+double-click in single-click mode dispatches native Properties once, not twice, and
/// does not open the item.
#[gpui::test]
fn alt_double_click_opens_one_window_in_single_click_mode(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "the folder", loaded(r"C:\p"));
    set_single_click(true, cx);
    let row = cx
        .debug_bounds("name:a.txt")
        .expect("the row is drawn")
        .center();
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    press_release(cx, row, alt, 1);
    press_release(cx, row, alt, 2);
    wait_shell_in(cx, "native properties call", || {
        !shell.native_properties.lock().is_empty()
    });
    let count = properties_windows(cx).len();
    set_single_click(false, cx);
    assert_eq!(count, 0);
    assert_eq!(
        *shell.native_properties.lock(),
        vec![vec![PathBuf::from(r"C:\p").join("a.txt")]],
        "one native Properties call"
    );
    assert!(shell.opened.lock().is_empty(), "not opened");
}

/// #493: a plain click in single-click mode still opens the item, and opens no Properties.
#[gpui::test]
fn plain_click_still_opens_in_single_click_mode(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "the folder", loaded(r"C:\p"));
    set_single_click(true, cx);
    let row = cx
        .debug_bounds("name:a.txt")
        .expect("the row is drawn")
        .center();
    press_release(cx, row, Modifiers::default(), 1);
    let windows = properties_windows(cx).len();
    set_single_click(false, cx);
    assert_eq!(windows, 0, "no Properties window");
    assert!(shell.native_properties.lock().is_empty());
    wait_shell_in(cx, "a.txt opened", || !shell.opened.lock().is_empty());
}

/// The folder background menu routes Windows Properties directly to the native shell for the
/// folder shown (as Alt+Enter with nothing selected).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_background_menu_opens_the_folders_window(cx: &mut TestAppContext) {
    let fs = file_fs();
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "the folder", loaded(r"C:\p"));
    right_click(&view, cx, None);
    let labels = menu_labels(&view, cx).unwrap_or_default();
    assert!(
        labels.contains(&t!("menu.properties").into_owned()),
        "{labels:?}"
    );
    run_command(&view, cx, MenuCommand::Properties);
    wait_shell_in(cx, "native properties call", || {
        !shell.native_properties.lock().is_empty()
    });
    assert!(properties_windows(cx).is_empty());
    assert_eq!(
        *shell.native_properties.lock(),
        vec![vec![PathBuf::from(r"C:\p")]]
    );
}

#[cfg(target_os = "macos")]
mod macos_native {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use arke_core::fs::RealFs;

    use super::*;

    fn mac_permission_props<'a>(
        cx: &'a mut TestAppContext,
        targets: &[(PathBuf, bool)],
    ) -> (Entity<Properties>, &'a mut VisualTestContext) {
        arke_core::fs::mark_ui_thread();
        rust_i18n::set_locale("en");
        cx.executor().allow_parking();
        cx.update(|cx| {
            crate::text_input::bind_keys(cx);
            crate::explorer::bind_keys(cx);
        });
        let services = Services {
            fs: Arc::new(RealFs),
            shell: Arc::new(crate::platform::SystemShell),
            remotes: crate::remote_shell::test_remotes(),
        };
        let targets = targets.to_vec();
        let (view, cx) =
            cx.add_window_view(move |window, cx| Properties::new(services, targets, window, cx));
        cx.run_until_parked();
        click(cx, "props-tab-permissions");
        (view, cx)
    }

    fn mode_on_disk(path: &Path) -> u16 {
        (std::fs::symlink_metadata(path)
            .expect("target exists")
            .permissions()
            .mode()
            & 0o7777) as u16
    }

    #[gpui::test]
    fn macos_properties_dates_follow_language_changes_without_reopening(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("localized-dates.txt");
        std::fs::write(&path, b"owned fixture").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_797_253_569)),
            )
            .unwrap();
        let services = Services {
            fs: Arc::new(RealFs),
            shell: Arc::new(crate::platform::SystemShell),
            remotes: crate::remote_shell::test_remotes(),
        };
        let (view, cx) = props_with(cx, services, &[(path.to_str().unwrap(), false)]);
        ready(cx, &view);
        cx.update(|_, cx| {
            let store = crate::settings::SettingsStore::global(cx);
            crate::follow_language_setting(&store, cx);
        });
        for (locale, month) in [
            ("en", "December"),
            ("zh-CN", "月"),
            ("fr", "décembre"),
            ("en", "December"),
        ] {
            cx.update(|_, cx| {
                crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
                    store.update(
                        |settings| {
                            settings.language = crate::settings::Language::of(locale).unwrap();
                        },
                        cx,
                    );
                });
            });
            wait_screen(cx, "localized date after changing app language", |cx| {
                info(cx, &t!("col.modified")).is_some_and(|date| date.contains(month))
            });
        }
    }

    #[gpui::test]
    fn macos_properties_reclassifies_a_directory_package_after_rename(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let bundle = root.path().join("Sample.bundle");
        std::fs::create_dir(&bundle).unwrap();
        let services = Services {
            fs: Arc::new(RealFs),
            shell: Arc::new(crate::platform::SystemShell),
            remotes: crate::remote_shell::test_remotes(),
        };
        let (view, cx) = props_with(cx, services, &[(bundle.to_str().unwrap(), true)]);
        ready(cx, &view);
        assert!(cx.debug_bounds("props-bundle-kind").is_some());
        cx.update(|_, cx| {
            crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
                store.update(|settings| settings.warn_extension_change = false, cx);
            });
        });
        let input = view.update(cx, |view, _| view.name_input_for_test());
        let focus = input.read_with(cx, gpui::Focusable::focus_handle);
        for (name, package) in [("ordinary", false), ("Renamed.bundle", true)] {
            cx.update(|window, cx| window.focus(&focus, cx));
            input.update(cx, |input, cx| input.set_text(name, cx));
            cx.simulate_keystrokes("enter");
            wait_screen(cx, "renamed package classification", |cx| {
                title(cx) == format!("{name} - Properties")
                    && cx.debug_bounds("props-bundle-kind").is_some() == package
                    && cx.debug_bounds("props-icon").is_some() == package
            });
            assert!(root.path().join(name).is_dir());
        }
    }

    #[gpui::test]
    fn macos_properties_pages_keep_timestamps_and_permission_drafts_separate(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("page-test.txt");
        std::fs::write(&path, b"abc").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let services = Services {
            fs: Arc::new(RealFs),
            shell: Arc::new(crate::platform::SystemShell),
            remotes: crate::remote_shell::test_remotes(),
        };
        let target = path.to_str().unwrap();
        let (view, cx) = props_with(cx, services, &[(target, false)]);
        ready(cx, &view);
        assert_eq!(read(cx).with_role("Tab").count(), 3);
        assert!(cx.debug_bounds("props-modified").is_some());
        cx.simulate_resize(gpui::size(gpui::px(960.), gpui::px(900.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("props-col-right").is_none());
        let created = cx.debug_bounds("props-created").unwrap();
        let modified = cx.debug_bounds("props-modified").unwrap();
        assert!(modified.top() > created.top());
        let size = cx.debug_bounds("props-size").unwrap();
        let on_disk = cx.debug_bounds("props-ondisk").unwrap();
        assert!(
            modified.top() - created.top() <= on_disk.top() - size.top() + created.size.height,
            "timestamps remain content-sized when labels wrap: created={created:?}, modified={modified:?}, size={size:?}, on_disk={on_disk:?}"
        );
        assert!(cx.debug_bounds("props-perm-mode").is_none());
        assert!(cx.debug_bounds("props-perm-apply").is_none());
        click(cx, "props-tab-general");
        cx.simulate_keystrokes("right");
        assert!(cx.debug_bounds("props-perm-mode").is_some());
        assert!(cx.debug_bounds("props-modified").is_none());
        click(cx, "props-perm-u-x");
        assert_eq!(info(cx, "Mode").as_deref(), Some("rwxr----- (0740)"));
        click(cx, "props-tab-space");
        assert!(cx.debug_bounds("props-size").is_some());
        assert!(cx.debug_bounds("props-perm-mode").is_none());
        assert!(cx.debug_bounds("props-perm-apply").is_none());
        click(cx, "props-tab-general");
        assert!(cx.debug_bounds("props-modified").is_some());
        click(cx, "props-tab-permissions");
        assert_eq!(info(cx, "Mode").as_deref(), Some("rwxr----- (0740)"));
        assert_eq!(mode_on_disk(&path), 0o640);
        click(cx, "props-perm-apply");
        wait_screen(cx, "permission draft applied after changing pages", |_| {
            mode_on_disk(&path) == 0o740
        });
    }

    fn properties_menu_shortcut(
        view: &Entity<Explorer>,
        cx: &mut VisualTestContext,
    ) -> Option<String> {
        view.update(cx, |v, _| {
            v.context_menu.open.as_ref().and_then(|menu| {
                menu.entries.iter().find_map(|entry| match entry {
                    crate::explorer::MenuEntryForTest::Item(item)
                        if item.command == MenuCommand::Properties =>
                    {
                        item.shortcut.as_ref().map(ToString::to_string)
                    }
                    _ => None,
                })
            })
        })
    }

    #[gpui::test]
    fn macos_properties_copies_the_full_parent_and_digest_across_layouts(cx: &mut TestAppContext) {
        use gpui::{px, size};
        let parent = "/資料 folder/long folder name that does not fit in the Location row";
        let path = format!("{parent}/sample.txt");
        let fs = FakeFs::new();
        fs.insert_dir(parent, vec![file("sample.txt", 3)]);
        fs.set_content(&path, b"abc".to_vec());
        let shell = Arc::new(FakeShell::default());
        let (view, cx) = props(cx, &fs, &shell, &[(&path, false)]);
        ready(cx, &view);
        cx.simulate_resize(size(px(680.), px(840.)));
        cx.run_until_parked();
        let location = cx.debug_bounds("props-location").unwrap();
        cx.simulate_click(
            gpui::point(location.left() + px(28.), location.center().y),
            Modifiers::none(),
        );
        cx.run_until_parked();
        wait_shell("copied the containing folder", || {
            shell.clipboard_text.lock().is_some()
        });
        assert_eq!(shell.clipboard_text.lock().take().as_deref(), Some(parent));
        click(cx, "props-hash");
        wait_screen(cx, "checksum", |cx| {
            cx.debug_bounds("props-hash-value").is_some()
        });
        let digest = cx.debug_bounds("props-hash-value").unwrap();
        let copy = cx.debug_bounds("props-hash-copy").unwrap();
        assert!(digest.size.height <= px(42.) && digest.right() <= copy.left());
        assert!(copy.size.width <= px(26.));
        assert_eq!(
            info(cx, "SHA-256").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        let expected = info(cx, "SHA-256").unwrap();
        click(cx, "props-hash-copy");
        wait_shell("copied the full digest", || {
            shell.clipboard_text.lock().is_some()
        });
        assert_eq!(shell.clipboard_text.lock().take(), Some(expected.clone()));
        cx.simulate_resize(size(px(620.), px(900.)));
        cx.run_until_parked();
        let full = cx.debug_bounds("props-hash-value").unwrap();
        assert!(full.size.height <= px(42.));
        assert_eq!(info(cx, "SHA-256"), Some(expected));
    }

    #[gpui::test]
    fn macos_properties_aligns_permission_columns_and_footer(cx: &mut TestAppContext) {
        use gpui::{px, size};

        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("sample.txt");
        std::fs::write(&file, b"hello").unwrap();
        let (view, cx) = mac_permission_props(cx, &[(file, false)]);
        ready(cx, &view);
        let original_scale = crate::theme::scale_pct();
        for (locale, width, scale) in [
            ("zh-CN", 620., 100),
            ("en", 668., 100),
            ("fr", 680., 100),
            ("de", 760., 100),
            ("ru", 680., 150),
        ] {
            rust_i18n::set_locale(locale);
            crate::theme::set_scale(scale);
            cx.simulate_resize(size(
                crate::theme::scaled_px(width),
                crate::theme::scaled_px(1100.),
            ));
            cx.run_until_parked();
            let mut bounds = |id| {
                cx.debug_bounds(id)
                    .unwrap_or_else(|| panic!("missing {id}"))
            };
            let mode = bounds("props-perm-mode");
            assert!(mode.top() > bounds("props-hero").bottom());
            let mut last = mode.bottom();
            let first = bounds("props-perm-u");
            for (picker, execute) in [
                ("props-perm-u", "props-perm-u-x"),
                ("props-perm-g", "props-perm-g-x"),
                ("props-perm-o", "props-perm-o-x"),
            ] {
                let cell = bounds(picker);
                let check = bounds(execute);
                assert_eq!(cell.left(), first.left());
                assert_eq!(cell.right(), first.right());
                assert!(cell.right() <= check.left() + px(1.));
                assert!((cell.center().y - check.center().y).abs() < px(1.));
                assert!(cell.top() >= last);
                last = cell.bottom();
            }
            let close = bounds("props-close");
            let apply = bounds("props-perm-apply");
            let reset = bounds("props-perm-reset");
            assert!(last <= close.top());
            assert!(reset.right() < apply.left() && apply.right() < close.left());
            assert_eq!(reset.center().y, close.center().y);
            assert_eq!(apply.center().y, close.center().y);
        }
        crate::theme::set_scale(original_scale);
        rust_i18n::set_locale("en");
    }

    #[gpui::test]
    fn macos_properties_keeps_folder_totals_on_the_space_page(cx: &mut TestAppContext) {
        use gpui::{px, size};
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("sample.txt"), b"hello").unwrap();
        let (view, cx) = mac_permission_props(cx, &[(temp.path().to_owned(), true)]);
        ready(cx, &view);
        wait_for(cx, &view, "folder totals", |v| !v.is_counting_for_test());
        for width in [760., 620.] {
            cx.simulate_resize(size(px(width), px(900.)));
            click(cx, "props-tab-space");
            assert!(cx.debug_bounds("props-space-bar").is_some());
            assert!(cx.debug_bounds("props-perm-mode").is_none());
            assert!(cx.debug_bounds("props-perm-apply").is_none());
            click(cx, "props-tab-permissions");
            assert!(cx.debug_bounds("props-space-bar").is_none());
            assert!(cx.debug_bounds("props-perm-mode").is_some());
        }
    }

    #[gpui::test]
    fn macos_properties_access_choices_preserve_execute_and_cancel(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("sample.txt");
        std::fs::write(&file, b"hello").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o750)).unwrap();
        let (view, cx) = mac_permission_props(cx, &[(file.clone(), false)]);
        ready(cx, &view);
        click(cx, "props-perm-g");
        cx.simulate_keystrokes("down escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("props-perm-menu").is_none());
        assert_eq!(info(cx, "Mode").as_deref(), Some("rwxr-x--- (0750)"));
        click(cx, "props-perm-g");
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert_eq!(info(cx, "Mode").as_deref(), Some("rwx-wx--- (0730)"));
        for (id, expected) in [
            ("props-perm-choice-0", "rwxrwx--- (0770)"),
            ("props-perm-choice-1", "rwxr-x--- (0750)"),
            ("props-perm-choice-2", "rwx-wx--- (0730)"),
            ("props-perm-choice-3", "rwx--x--- (0710)"),
        ] {
            click(cx, "props-perm-g");
            click(cx, id);
            assert_eq!(info(cx, "Mode").as_deref(), Some(expected));
            assert_eq!(mode_on_disk(&file), 0o750);
        }
        click(cx, "props-perm-g");
        click(cx, "props-perm-apply");
        assert!(cx.debug_bounds("props-perm-menu").is_none());
        assert_eq!(mode_on_disk(&file), 0o750);
    }

    #[gpui::test]
    fn macos_properties_permission_grid_edits_a_draft_by_keyboard(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("sample.txt");
        std::fs::write(&file, b"hello").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        let (view, cx) = mac_permission_props(cx, &[(file.clone(), false)]);
        ready(cx, &view);
        for target in ["Owner, Execute", "Reset"] {
            let reached = (0..30).any(|_| {
                cx.simulate_keystrokes("tab");
                cx.run_until_parked();
                read(cx)
                    .focused()
                    .is_some_and(|node| node.label() == target)
            });
            assert!(reached, "Tab did not reach {target}");
            cx.simulate_keystrokes("space");
            super::super::dialog_keys::release(cx, "space");
            cx.run_until_parked();
            let mode = if target == "Reset" {
                "rw-r----- (0640)"
            } else {
                "rwxr----- (0740)"
            };
            assert_eq!(info(cx, "Mode").as_deref(), Some(mode));
            assert_eq!(mode_on_disk(&file), 0o640);
        }
    }

    /// On macOS, Properties hides Windows-only controls, preserves SHA-256 and inline rename, and
    /// edits ordinary POSIX permission bits with explicit Apply/Reset commit semantics.
    #[gpui::test]
    fn macos_properties_gates_windows_controls_edits_posix_bits_and_renames(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("sample.txt");
        std::fs::write(&file, b"hello").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();

        let (view, cx) = mac_permission_props(cx, &[(file.clone(), false)]);
        ready(cx, &view);

        click(cx, "props-tab-general");
        // Association controls use the macOS picker; Windows-only controls remain absent.
        for hidden in [
            "props-native",
            "props-readonly",
            "props-hidden",
            "props-recursive",
        ] {
            assert!(
                cx.debug_bounds(hidden).is_none(),
                "{hidden} should be hidden on macOS"
            );
        }
        assert!(cx.debug_bounds("props-act-with").is_some());
        assert!(cx.debug_bounds("props-change-app").is_some());
        assert!(cx.debug_bounds("props-close").is_some());
        assert!(cx.debug_bounds("props-hash").is_some());

        click(cx, "props-tab-permissions");
        // Each scope exposes a read/write combo and an independent execute checkbox.
        assert_eq!(info(cx, "Mode").as_deref(), Some("rw-r----- (0640)"));
        let screen = read(cx);
        assert!(screen.with_role("ComboBox").any(|n| n.label() == "Owner"));
        let owner_exec = screen
            .with_role("CheckBox")
            .find(|n| n.label() == "Owner, Execute")
            .expect("Owner, Execute checkbox is accessible");
        assert_eq!(owner_exec.json()["aria"]["toggled"], "False");

        // Toggling a bit updates the draft preview without writing until Apply.
        click(cx, "props-perm-u-x");
        assert_eq!(info(cx, "Mode").as_deref(), Some("rwxr----- (0740)"));
        assert_eq!(
            mode_on_disk(&file),
            0o640,
            "draft must not write before Apply"
        );

        // Reset restores the saved mode.
        click(cx, "props-perm-reset");
        assert_eq!(info(cx, "Mode").as_deref(), Some("rw-r----- (0640)"));
        assert_eq!(mode_on_disk(&file), 0o640);

        // Apply writes the requested 0o777 bits and refreshes on-disk state.
        click(cx, "props-perm-u-x");
        click(cx, "props-perm-o");
        click(cx, "props-perm-choice-1");
        click(cx, "props-perm-apply");
        wait_screen(cx, "applied POSIX mode", |cx| {
            mode_on_disk(&file) == 0o744 && info(cx, "Mode").as_deref() == Some("rwxr--r-- (0744)")
        });
        assert!(errors(cx).is_empty(), "{:?}", errors(cx));

        // Shared SHA-256 still works on the General page.
        click(cx, "props-tab-general");
        click(cx, "props-hash");
        wait_screen(cx, "SHA-256 hash", |cx| {
            cx.debug_bounds("props-hash-value").is_some()
        });

        // Existing inline rename path still works on macOS through MacShell.
        let input = view.update(cx, |v, _| v.name_input_for_test());
        let focus = input.read_with(cx, gpui::Focusable::focus_handle);
        cx.update(|window, cx| window.focus(&focus, cx));
        input.update(cx, |i, cx| i.set_text("renamed.txt", cx));
        cx.simulate_keystrokes("enter");
        wait_screen(cx, "renamed Properties window", |cx| {
            title(cx) == "renamed.txt - Properties"
        });
        let renamed = temp.path().join("renamed.txt");
        assert!(renamed.is_file());
        assert!(!file.exists());
        assert_eq!(mode_on_disk(&renamed), 0o744);
    }

    /// Directory special bits (sticky) are preserved when changing 0o777 bits; symlinks are refused
    /// without editing their target; a replaced target fails safely and refreshes to the new mode.
    #[gpui::test]
    fn macos_properties_preserves_special_bits_and_rejects_symlink_and_stale_target(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();

        // 1. Directory with sticky bit preserved.
        let dir = temp.path().join("sticky");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o1755)).unwrap();
        {
            let (view, vcx) = mac_permission_props(cx, &[(dir.clone(), true)]);
            ready(vcx, &view);
            assert_eq!(info(vcx, "Mode").as_deref(), Some("rwxr-xr-t (1755)"));
            click(vcx, "props-perm-o");
            click(vcx, "props-perm-choice-0");
            click(vcx, "props-perm-apply");
            wait_screen(vcx, "updated directory mode", |vcx| {
                mode_on_disk(&dir) == 0o1757
                    && info(vcx, "Mode").as_deref() == Some("rwxr-xrwt (1757)")
            });
            vcx.simulate_keystrokes("cmd-w");
            vcx.run_until_parked();
        }

        // 2. Symlink is marked unavailable and leaves its target untouched.
        let target = temp.path().join("target.txt");
        std::fs::write(&target, b"real").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        let link = temp.path().join("target-link");
        symlink(&target, &link).unwrap();
        {
            let (view, vcx) = mac_permission_props(cx, &[(link, false)]);
            ready(vcx, &view);
            assert!(vcx.debug_bounds("props-perm-unavailable").is_some());
            assert!(vcx.debug_bounds("props-perm-u").is_none());
            assert_eq!(mode_on_disk(&target), 0o644);
            vcx.simulate_keystrokes("cmd-w");
            vcx.run_until_parked();
        }

        // 3. External chmod on the same inode is retained, UI refreshes, and requires a new Apply.
        let drift = temp.path().join("drift.txt");
        std::fs::write(&drift, b"same").unwrap();
        std::fs::set_permissions(&drift, std::fs::Permissions::from_mode(0o644)).unwrap();
        {
            let (view, vcx) = mac_permission_props(cx, &[(drift.clone(), false)]);
            ready(vcx, &view);
            click(vcx, "props-perm-u-x");
            std::fs::set_permissions(&drift, std::fs::Permissions::from_mode(0o600)).unwrap();
            click(vcx, "props-perm-apply");
            wait_screen(vcx, "same-inode drift error and refreshed mode", |vcx| {
                vcx.debug_bounds("props-perm-error").is_some()
                    && info(vcx, "Mode").as_deref() == Some("rw------- (0600)")
            });
            assert_eq!(mode_on_disk(&drift), 0o600, "external chmod retained");
            // Apply is disabled until an explicit new edit is made.
            click(vcx, "props-perm-apply");
            assert_eq!(mode_on_disk(&drift), 0o600);
            click(vcx, "props-perm-u-x");
            click(vcx, "props-perm-apply");
            wait_screen(vcx, "explicit new Apply succeeds", |vcx| {
                mode_on_disk(&drift) == 0o700
                    && info(vcx, "Mode").as_deref() == Some("rwx------ (0700)")
            });
            vcx.simulate_keystrokes("cmd-w");
            vcx.run_until_parked();
        }

        // 4. Replaced inode fails safely and keeps editor unavailable until reload/reopen.
        let stale = temp.path().join("stale.txt");
        std::fs::write(&stale, b"old").unwrap();
        std::fs::set_permissions(&stale, std::fs::Permissions::from_mode(0o644)).unwrap();
        {
            let (view, vcx) = mac_permission_props(cx, &[(stale.clone(), false)]);
            ready(vcx, &view);
            click(vcx, "props-perm-u-x");
            std::fs::remove_file(&stale).unwrap();
            std::fs::write(&stale, b"new").unwrap();
            std::fs::set_permissions(&stale, std::fs::Permissions::from_mode(0o600)).unwrap();
            click(vcx, "props-perm-apply");
            wait_screen(vcx, "replaced inode marks editor unavailable", |vcx| {
                vcx.debug_bounds("props-perm-error").is_some()
                    && vcx.debug_bounds("props-perm-unavailable").is_some()
            });
            assert!(vcx.debug_bounds("props-perm-u").is_none());
            assert!(vcx.debug_bounds("props-perm-apply").is_none());
            assert_eq!(mode_on_disk(&stale), 0o600, "replacement inode untouched");
        }
    }

    /// Multi-selection on macOS omits the single-item POSIX editor and Windows controls while
    /// keeping the shared summary and location rows.
    #[gpui::test]
    fn macos_properties_multi_selection_hides_posix_editor_and_windows_controls(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a.txt");
        let b = temp.path().join("b.txt");
        std::fs::write(&a, b"abc").unwrap();
        std::fs::write(&b, b"defg").unwrap();

        let (view, cx) = mac_permission_props(cx, &[(a, false), (b, false)]);
        ready(cx, &view);
        click(cx, "props-tab-general");

        assert!(cx.debug_bounds("props-perm-mode").is_none());
        assert!(cx.debug_bounds("props-perm-unavailable").is_none());
        assert!(cx.debug_bounds("props-readonly").is_none());
        assert!(cx.debug_bounds("props-native").is_none());
        assert_eq!(
            info(cx, "Location").as_deref(),
            Some(temp.path().to_string_lossy().as_ref())
        );
    }

    /// Cmd+I opens Properties on macOS (Alt+Enter does not), and both item and background context
    /// menus show the macOS ⌘I shortcut hint.
    #[gpui::test]
    fn macos_cmd_i_opens_properties_and_menu_shows_cmd_i_hint(cx: &mut TestAppContext) {
        let fs = FakeFs::new();
        fs.insert_dir(
            "/p",
            vec![Entry::new(
                "a.txt",
                EntryKind::File,
                128,
                Some(at(1_600_000_000)),
                0,
            )],
        );
        let shell = Arc::new(FakeShell {
            properties_caps: Some(crate::shell::PropertiesCapabilities {
                posix_permissions: true,
                ..Default::default()
            }),
            ..FakeShell::default()
        });
        let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), "/p");
        wait_until(cx, &view, "the folder", loaded("/p"));

        // Item context menu hint.
        right_click(&view, cx, Some(0));
        assert_eq!(
            properties_menu_shortcut(&view, cx).as_deref(),
            Some("⌘I"),
            "item menu shows ⌘I on macOS"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        // Background context menu hint.
        right_click(&view, cx, None);
        assert_eq!(
            properties_menu_shortcut(&view, cx).as_deref(),
            Some("⌘I"),
            "background menu shows ⌘I on macOS"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        // Alt+Enter does not open Properties on macOS; Cmd+I does.
        let row = cx.debug_bounds("name:a.txt").expect("the row is drawn");
        cx.simulate_click(row.center(), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("alt-enter");
        cx.run_until_parked();
        assert!(
            properties_windows(cx).is_empty(),
            "Alt+Enter should not open Properties on macOS"
        );

        cx.simulate_keystrokes("cmd-i");
        cx.run_until_parked();
        let windows = properties_windows(cx);
        assert_eq!(windows.len(), 1, "Cmd+I opens Properties");
        assert_eq!(
            shown_item(windows[0], cx),
            ("a.txt - Properties".to_owned(), "/p".to_owned())
        );
    }

    fn apply_disabled(cx: &mut VisualTestContext) -> bool {
        read(cx)
            .with_role("Button")
            .find(|n| n.label() == "Apply")
            .is_some_and(|n| n.json()["aria"]["disabled"] == true)
    }

    fn mac_fake_shell(mode: u16) -> Arc<FakeShell> {
        let shell = Arc::new(FakeShell {
            properties_caps: Some(crate::shell::PropertiesCapabilities {
                posix_permissions: true,
                ..Default::default()
            }),
            ..FakeShell::default()
        });
        *shell.posix_perms.lock() = Some(crate::shell::PosixPermissions {
            mode,
            full_mode: mode,
            dev: 1,
            ino: 42,
            is_dir: false,
        });
        shell
    }

    /// Inline rename and POSIX permission Apply cannot race against different paths, and both
    /// recover cleanly after cancellation or failure.
    #[gpui::test]
    fn macos_properties_prevents_rename_and_permission_apply_race_and_recovers(
        cx: &mut TestAppContext,
    ) {
        let fs = FakeFs::new();
        fs.insert_dir(
            "/p",
            vec![Entry::new(
                "a.txt",
                EntryKind::File,
                128,
                Some(at(1_600_000_000)),
                0,
            )],
        );
        let shell = mac_fake_shell(0o644);
        let (view, cx) = props(cx, &fs, &shell, &[("/p/a.txt", false)]);
        ready(cx, &view);

        click(cx, "props-tab-permissions");
        // Stage a permission change, then start an in-flight rename that will be cancelled.
        click(cx, "props-perm-u-x");
        let (tx_rename, rx_rename) = flume::bounded(1);
        *shell.op_gate.lock() = Some(rx_rename);
        shell.cancel_file_ops.store(true, Ordering::Relaxed);
        let input = view.update(cx, |v, _| v.name_input_for_test());
        let focus = input.read_with(cx, gpui::Focusable::focus_handle);
        cx.update(|window, cx| window.focus(&focus, cx));
        input.update(cx, |i, cx| i.set_text("b.txt", cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        // While rename is in flight, Apply is disabled and must not fire.
        assert!(apply_disabled(cx), "Apply is disabled while renaming");
        click(cx, "props-perm-apply");
        assert!(shell.posix_perm_calls.lock().is_empty());

        // Cancel completes: both rename and Apply recover cleanly.
        let _ = tx_rename.send(());
        *shell.op_gate.lock() = None;
        wait_screen(cx, "Apply re-enabled after rename cancel", |cx| {
            !apply_disabled(cx)
        });
        shell.cancel_file_ops.store(false, Ordering::Relaxed);
        assert!(errors(cx).is_empty());

        // Rename error also clears the in-flight lock and keeps Apply usable.
        shell.fail_delete.lock().push((
            PathBuf::from("/p/a.txt"),
            arke_core::failure::FailReason::AccessDenied,
            Vec::new(),
        ));
        cx.update(|window, cx| window.focus(&focus, cx));
        cx.simulate_keystrokes("enter");
        wait_screen(cx, "rename failure alert", |cx| {
            cx.debug_bounds("props-name-error").is_some() && !apply_disabled(cx)
        });
        shell.fail_delete.lock().clear();
        // Revert the failed name edit before clicking Apply so blur doesn't retry the rename.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        // Hold permission Apply in flight: Enter must not dispatch a competing rename.
        let (tx_perm, rx_perm) = flume::bounded(1);
        *shell.posix_perm_gate.lock() = Some(rx_perm);
        click(cx, "props-perm-apply");
        assert!(apply_disabled(cx), "Apply is disabled while saving");
        let ops_before = shell.ops().len();
        cx.update(|window, cx| window.focus(&focus, cx));
        input.update(cx, |i, cx| i.set_text("b.txt", cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            shell.ops().len(),
            ops_before,
            "rename blocked while Apply is in flight: {:?}",
            shell.ops()
        );

        let _ = tx_perm.send(());
        *shell.posix_perm_gate.lock() = None;
        wait_screen(cx, "Apply finished", |cx| {
            info(cx, "Mode").as_deref() == Some("rwxr--r-- (0744)")
        });
        assert_eq!(
            *shell.posix_perm_calls.lock(),
            vec![(PathBuf::from("/p/a.txt"), 0o744)]
        );

        // Rename now completes and subsequent Apply targets the renamed path.
        cx.update(|window, cx| window.focus(&focus, cx));
        cx.simulate_keystrokes("enter");
        wait_screen(cx, "rename completes", |cx| {
            title(cx) == "b.txt - Properties"
        });
        click(cx, "props-perm-o");
        click(cx, "props-perm-choice-3");
        click(cx, "props-perm-apply");
        wait_shell_in(cx, "second Apply on renamed path", || {
            shell.posix_perm_calls.lock().len() == 2
        });
        assert_eq!(
            shell.posix_perm_calls.lock()[1],
            (PathBuf::from("/p/b.txt"), 0o740)
        );
    }
}

#[cfg(any(windows, target_os = "macos"))]
mod native_properties_dispatch {
    use super::*;

    #[cfg(windows)]
    const ROOT: &str = r"C:\p";
    #[cfg(not(windows))]
    const ROOT: &str = "/p";
    #[cfg(windows)]
    const FILE_A: &str = r"C:\p\a.txt";
    #[cfg(not(windows))]
    const FILE_A: &str = "/p/a.txt";
    #[cfg(windows)]
    const FILE_B: &str = r"C:\p\b.txt";
    #[cfg(not(windows))]
    const FILE_B: &str = "/p/b.txt";

    #[gpui::test]
    fn capabilities_select_native_controls_without_posix_editor(cx: &mut TestAppContext) {
        let fs = FakeFs::new();
        fs.insert_dir(
            ROOT,
            vec![Entry::new(
                "a.txt",
                EntryKind::File,
                128,
                Some(at(1_600_000_000)),
                0,
            )],
        );
        let shell = Arc::new(FakeShell::default());
        let (view, cx) = props(cx, &fs, &shell, &[(FILE_A, false)]);
        ready(cx, &view);

        for shown in [
            "props-native",
            "props-act-with",
            "props-change-app",
            "props-hash",
        ] {
            assert!(
                cx.debug_bounds(shown).is_some(),
                "{shown} should remain visible with Windows capabilities"
            );
        }
        #[cfg(target_os = "macos")]
        click(cx, "props-tab-permissions");
        for id in ["props-readonly", "props-hidden"] {
            assert!(cx.debug_bounds(id).is_some());
        }
        assert!(cx.debug_bounds("props-perm-mode").is_none());
        assert!(cx.debug_bounds("props-perm-unavailable").is_none());
    }

    #[gpui::test]
    fn native_dispatch_handles_entry_points_remote_targets_and_errors(cx: &mut TestAppContext) {
        let fs = FakeFs::new();
        fs.insert_dir(
            ROOT,
            vec![
                Entry::new("a.txt", EntryKind::File, 10, Some(at(1_600_000_000)), 0),
                Entry::new("b.txt", EntryKind::File, 20, Some(at(1_600_000_000)), 0),
            ],
        );
        let shell = Arc::new(FakeShell::default());
        let (view, cx) = setup(cx, Arc::clone(&fs), Arc::clone(&shell), ROOT);
        wait_until(cx, &view, "the folder", loaded(ROOT));

        // Item context menu -> single file.
        right_click(&view, cx, Some(0));
        run_command(&view, cx, MenuCommand::Properties);
        wait_shell_in(cx, "single native call", || {
            shell.native_properties.lock().len() == 1
        });
        assert_eq!(
            shell.native_properties.lock()[0],
            vec![PathBuf::from(FILE_A)]
        );
        assert!(properties_windows(cx).is_empty());

        // Background context menu -> current folder.
        right_click(&view, cx, None);
        run_command(&view, cx, MenuCommand::Properties);
        wait_shell_in(cx, "folder native call", || {
            shell.native_properties.lock().len() == 2
        });
        assert_eq!(shell.native_properties.lock()[1], vec![PathBuf::from(ROOT)]);

        // Multi-selection & sidebar/preview boundary -> direct open_properties dispatch.
        view.update_in(cx, |v, window, cx| {
            v.open_properties(
                vec![
                    (PathBuf::from(FILE_A), false),
                    (PathBuf::from(FILE_B), false),
                ],
                window,
                cx,
            );
        });
        wait_shell_in(cx, "multi-selection native call", || {
            shell.native_properties.lock().len() == 3
        });
        assert_eq!(
            shell.native_properties.lock()[2],
            vec![PathBuf::from(FILE_A), PathBuf::from(FILE_B)]
        );

        // Empty selection with no target -> no native call and no GPUI window.
        view.update_in(cx, |v, window, cx| {
            v.open_properties(Vec::new(), window, cx);
        });
        cx.run_until_parked();
        assert_eq!(shell.native_properties.lock().len(), 3);
        assert!(properties_windows(cx).is_empty());

        // Remote path -> never reaches native shell, reports NotOnRemote notice.
        view.update_in(cx, |v, window, cx| {
            v.open_properties(
                vec![(PathBuf::from("sftp://example.com/a.txt"), false)],
                window,
                cx,
            );
        });
        wait_until(cx, &view, "remote properties notice", |v| {
            v.error.as_deref() == Some(crate::shell::ShellError::NotOnRemote.to_string().as_str())
        });
        assert_eq!(shell.native_properties.lock().len(), 3);
        assert!(properties_windows(cx).is_empty());

        // Native shell error -> reported through existing Explorer notice.
        shell.fail_native_properties.store(true, Ordering::Relaxed);
        view.update_in(cx, |v, window, cx| {
            v.open_properties(vec![(PathBuf::from(FILE_A), false)], window, cx);
        });
        wait_until(cx, &view, "native failure notice", |v| {
            v.error
                .as_deref()
                .is_some_and(|text| text.contains("properties failed"))
        });
        assert_eq!(shell.native_properties.lock().len(), 4);
        assert!(properties_windows(cx).is_empty());
    }
}
