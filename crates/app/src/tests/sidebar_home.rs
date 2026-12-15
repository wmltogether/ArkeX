//! GPUI tests: the sidebar and the Home page.

use super::*;
use crate::settings::SettingsStore;

#[gpui::test]
fn switching_language_reloads_place_labels_and_keeps_custom_favorites(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let documents = root.path().join("Documents");
    let project = root.path().join("Project");
    let fs = FakeFs::new();
    fs.insert_dir(root.path(), vec![dir("Documents"), dir("Project")]);
    let shell = Arc::new(FakeShell::default());
    shell.extra_places.lock().push(Place {
        path: documents.clone(),
        label: "文稿".into(),
        kind: PlaceKind::Folder(KnownFolder::Documents),
    });
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), root.path().to_str().unwrap());
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "initial place label", |v| {
        v.places
            .iter()
            .any(|p| p.path == documents && p.label == "文稿")
    });
    let custom = crate::place_names::key(&project);
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.language = crate::settings::Language::ZhCn;
                    st.favorites = Some(vec![documents.clone(), project.clone()]);
                    st.favorite_names.insert(custom.clone(), "My studio".into());
                },
                cx,
            );
        });
    });
    rust_i18n::set_locale("zh-CN");
    cx.cx.update(|cx| {
        let store = crate::settings::SettingsStore::global(cx);
        crate::follow_language_setting(&store, cx);
        assert_eq!(&*rust_i18n::locale(), "zh-CN");
    });
    shell.extra_places.lock()[0].label = "Documents".into();
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.language = crate::settings::Language::En, cx);
        });
    });
    wait_until(cx, &view, "translated place label", |v| {
        v.places
            .iter()
            .any(|p| p.path == documents && p.label == "Documents")
    });
    cx.update(|_, cx| {
        assert_eq!(&*rust_i18n::locale(), "en");
        let store = crate::settings::SettingsStore::global(cx);
        let settings = &store.read(cx).settings;
        assert_eq!(settings.favorites.as_ref().unwrap(), &[documents, project]);
        assert_eq!(settings.favorite_names.get(&custom).unwrap(), "My studio");
    });
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn pin_folders_favorites_and_expand_the_tree(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("a"), dir("b"), file("f.txt", 1)]);
    fs.insert_dir(
        r"C:\p\b",
        vec![dir("y"), dir("x"), dir("Z"), file("g.txt", 1)],
    );
    fs.insert_dir(r"C:\p\b\x", vec![dir("deep")]);
    fs.insert_many(r"C:\p\a", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\p");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    wait_until(cx, &view, "sidebar", |v| !v.places.is_empty());
    let b = PathBuf::from(r"C:\p\b");

    // Folder context menu: add to the sidebar's favorites.
    right_click(&view, cx, Some(1));
    let labels = menu_labels(&view, cx).expect("menu should be open");
    assert!(
        labels.contains(&t!("sidebar.add_favorite").into_owned()),
        "{labels:?}"
    );
    run_command(&view, cx, MenuCommand::TogglePin);
    // One entry: goes to a free tile (one after the default Desktop), not the list.
    assert_eq!(
        labels
            .iter()
            .filter(|l| l.to_lowercase().contains("favorite"))
            .count(),
        1,
        "a single \"Add to favorites\" item: {labels:?}"
    );
    assert_eq!(
        settings(cx).favorites,
        Some(vec![PathBuf::from(r"C:\home\Desktop"), b.clone()])
    );
    assert!(settings(cx).pinned.is_empty());
    // Already a favorite: the menu shows "Remove from favorites", which takes it off the tiles.
    right_click(&view, cx, Some(1));
    let labels = menu_labels(&view, cx).unwrap();
    assert!(
        labels.contains(&t!("sidebar.remove_favorite").into_owned()),
        "{labels:?}"
    );
    run_command(&view, cx, MenuCommand::TogglePin);
    assert_eq!(
        settings(cx).favorites,
        Some(vec![PathBuf::from(r"C:\home\Desktop")])
    );

    // Tree: expanding b lists subfolders (no files) in the background, in case-insensitive natural
    // order. Folders without subfolders are detected up front (no expand chevron).
    // Pinned to the list, b's row has a chevron to click.
    let pin = b.clone();
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .update(cx, |s, cx| s.update(move |st| st.pinned = vec![pin], cx));
    });
    let chevron: &'static str = format!("fchev-0-{}", b.display()).leak();
    let deadline = Instant::now() + Duration::from_secs(20);
    while cx.debug_bounds(chevron).is_none() {
        assert!(Instant::now() < deadline, "{chevron} never drawn");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    click_drawn(cx, chevron);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if let Some(children) = ws.update(cx, |ws, cx| {
            ws.sidebar().read(cx).tree().children(&b).cloned().flatten()
        }) {
            assert_eq!(*children, [b.join("x"), b.join("y"), b.join("Z")]);
            ws.update(cx, |ws, cx| {
                assert!(
                    !ws.sidebar().read(cx).tree().is_leaf(&b.join("x")),
                    "x has subfolders"
                );
                assert!(ws.sidebar().read(cx).tree().is_leaf(&b.join("y")));
                assert!(ws.sidebar().read(cx).tree().is_leaf(&b.join("Z")));
            });
            break;
        }
        assert!(Instant::now() < deadline, "subfolders not listed");
        std::thread::sleep(Duration::from_millis(5));
    }

    // Entering a folder records it in Recent (for Ctrl+T).
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\p\a"), NavKind::New, cx);
    });
    wait_until(cx, &view, "load", loaded(r"C:\p\a"));
    assert_eq!(settings(cx).recent.first(), Some(&PathBuf::from(r"C:\p\a")));
}

/// Home lists only the ten most recent files, newest first, even if the shell returns more.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn home_lists_the_ten_most_recent_files(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\t", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let now = SystemTime::now();
    *shell.recent.lock() = (0..15)
        .map(|i| crate::home::RecentFile {
            path: PathBuf::from(format!(r"C:\docs\file{i}.txt")),
            used: now - Duration::from_secs(60 * i),
        })
        .collect();
    let (_ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\t");
    // Tall enough that every row is on the page.
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1600.)));
    screen::connect(cx);
    open_home(cx, false);
    // The recent files as Home lists them, by name ("file0.txt, docs": name, folder).
    let rows = |cx: &mut VisualTestContext| -> Vec<String> {
        screen::Screen::read(cx)
            .in_order()
            .into_iter()
            .filter(|n| n.role() == "Button" && n.element().contains("\"home-recent\""))
            .map(|n| n.label().split(", ").next().unwrap_or_default().to_owned())
            .collect()
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let listed = loop {
        let listed = rows(cx);
        if !listed.is_empty() {
            break listed;
        }
        assert!(Instant::now() < deadline, "recent files never loaded");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(*shell.recent_limit.lock(), Some(crate::home::RECENT_MAX));
    assert_eq!(listed.len(), 10, "{listed:?}");
    assert_eq!(listed[0], "file0.txt");
    assert_eq!(listed[9], "file9.txt");
}

/// #330: a drive plugged in while Arke runs shows in the sidebar of every window right away,
/// not only after a restart, and goes away when pulled out.
#[gpui::test]
fn a_drive_plugged_in_shows_in_the_sidebar(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\d", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\d");
    cx.run_until_parked();
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let has_usb = |v: &Explorer| v.places.iter().any(|p| p.path == Path::new(r"E:\"));
    assert!(!view.update(cx, |v, _| has_usb(v)));

    shell.extra_places.lock().push(Place {
        label: "USB Drive (E:)".into(),
        path: PathBuf::from(r"E:\"),
        kind: PlaceKind::Drive {
            remote: false,
            space: None,
        },
    });
    cx.cx.update(crate::workspace::reload_places_everywhere);
    wait_until(cx, &view, "the new drive", has_usb);

    shell.extra_places.lock().clear();
    cx.cx.update(crate::workspace::reload_places_everywhere);
    wait_until(cx, &view, "the drive gone", |v| !has_usb(v));
}

fn home_recent_rows(cx: &mut VisualTestContext) -> Vec<String> {
    screen::Screen::read(cx)
        .in_order()
        .into_iter()
        .filter(|n| n.role() == "Button" && n.element().contains("\"home-recent\""))
        .map(|n| n.label().split(", ").next().unwrap_or_default().to_owned())
        .collect()
}

fn has_recent_heading(cx: &mut VisualTestContext) -> bool {
    let title = t!("home.recent");
    screen::Screen::read(cx)
        .with_role("Heading")
        .any(|n| n.label() == title.as_ref())
}

fn settle_home(
    cx: &mut VisualTestContext,
    what: &str,
    check: impl Fn(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !check(cx) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn recent_item(path: PathBuf, secs_ago: u64) -> crate::home::RecentFile {
    crate::home::RecentFile {
        path,
        used: SystemTime::now() - Duration::from_secs(secs_ago),
    }
}

fn wait_recent_completions(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    what: &str,
    min_reloads: u64,
    min_removes: u64,
) {
    settle_home(cx, what, |cx| {
        ws.read_with(cx, Workspace::home_recent_completions)
            .is_some_and(|(reloads, removes)| reloads >= min_reloads && removes >= min_removes)
    });
}

/// Home lists at most ten recent files on POSIX paths; keyboard context-menu removal hides the
/// row immediately without touching the file and rehydrates the next entry, Enter opens via
/// `Shell::open`, and `"Open file location"` navigates to the file's folder.
#[gpui::test]
fn home_recent_posix_cap_open_reveal_and_remove_rehydrates(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let docs = root.path().join("docs");
    std::fs::create_dir(&docs).unwrap();
    let files: Vec<PathBuf> = (0..12)
        .map(|i| {
            let p = docs.join(format!("file{i:02}.txt"));
            std::fs::write(&p, b"keep").unwrap();
            p
        })
        .collect();
    let fs = FakeFs::new();
    fs.insert_dir(root.path(), vec![dir("docs")]);
    fs.insert_dir(
        &docs,
        (0..12)
            .map(|i| file(&format!("file{i:02}.txt"), 4))
            .collect(),
    );
    let shell = Arc::new(FakeShell::default());
    *shell.recent.lock() = files
        .iter()
        .enumerate()
        .map(|(i, p)| recent_item(p.clone(), 60 * i as u64))
        .collect();
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), root.path().to_str().unwrap());
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1600.)));
    screen::connect(cx);
    open_home(cx, false);
    settle_home(cx, "ten recent rows", |cx| home_recent_rows(cx).len() == 10);
    assert_eq!(*shell.recent_limit.lock(), Some(crate::home::RECENT_MAX));
    let listed = home_recent_rows(cx);
    assert_eq!(listed[0], "file00.txt");
    assert_eq!(listed[9], "file09.txt");

    // Focus the last recent row (`file09.txt`), remove it via context menu: vanishes, leaves
    // file intact, and rehydrates `file10.txt`.
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    let labels = ws
        .update(cx, |ws, _| ws.menu_labels())
        .expect("recent file menu is open");
    assert_eq!(
        labels.last().cloned(),
        Some(t!("menu.remove_recent").into_owned())
    );
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    settle_home(cx, "file10 rehydrated", |cx| {
        let current = home_recent_rows(cx);
        current.len() == 10
            && !current.contains(&"file09.txt".to_owned())
            && current[9] == "file10.txt"
    });
    assert_eq!(*shell.recent_removed.lock(), vec![files[9].clone()]);
    assert_eq!(std::fs::read(&files[9]).unwrap(), b"keep");

    // Enter on the focused last recent row (`file10.txt`) opens it through Shell::open.
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    settle_home(cx, "open file10", |_| {
        shell.opened.lock().contains(&files[10])
    });

    // Open file location from the recent row's menu navigates to `docs`.
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    let labels = ws
        .update(cx, |ws, _| ws.menu_labels())
        .expect("recent file menu is open");
    assert_eq!(
        labels.get(1).cloned(),
        Some(t!("menu.open_file_location").into_owned())
    );
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "navigated to docs", |v| {
        v.current_path() == Some(docs.as_path())
    });
}

/// Stale async reloads processed on the UI thread never overwrite a newer reload.
#[gpui::test]
fn home_recent_reload_generation_drops_stale_response(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let docs = root.path().join("docs");
    let (a, b, c) = (docs.join("a.txt"), docs.join("b.txt"), docs.join("c.txt"));
    let fs = FakeFs::new();
    fs.insert_dir(root.path(), vec![dir("docs")]);
    let shell = Arc::new(FakeShell::default());

    let (r1_entered_tx, r1_entered_rx) = flume::bounded::<()>(1);
    let (r1_release_tx, r1_release_rx) = flume::bounded::<()>(1);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    *shell.recent_hook.lock() = Some(Arc::new(move |_| {
        if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            let _ = r1_entered_tx.send(());
            let _ = r1_release_rx.recv_timeout(Duration::from_secs(10));
            vec![recent_item(a.clone(), 10), recent_item(b.clone(), 20)]
        } else {
            vec![recent_item(c.clone(), 5)]
        }
    }));

    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), root.path().to_str().unwrap());
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1200.)));
    screen::connect(cx);
    open_home(cx, false);
    r1_entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();

    // Newer reload #2 finishes and applies while reload #1 is still blocked.
    ws.update(cx, |ws, cx| ws.home_refresh(cx));
    wait_recent_completions(&ws, cx, "reload #2 applied", 1, 0);
    assert_eq!(home_recent_rows(cx), ["c.txt"]);

    // Release reload #1 and wait until Home actually processes its response on the UI thread.
    r1_release_tx.send(()).unwrap();
    wait_recent_completions(&ws, cx, "stale reload #1 processed", 2, 0);
    assert_eq!(home_recent_rows(cx), ["c.txt"]);
    *shell.recent_hook.lock() = None;
}

/// Overlapping removals keep pending items filtered from any refresh processed while removal is
/// still in flight, and a failing removal still completes cleanly without losing sibling removals.
#[gpui::test]
fn home_recent_pending_removal_filters_overlapping_refresh_and_handles_failure(
    cx: &mut TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let docs = root.path().join("docs");
    let (a, b, c, d) = (
        docs.join("a.txt"),
        docs.join("b.txt"),
        docs.join("c.txt"),
        docs.join("d.txt"),
    );
    let fs = FakeFs::new();
    fs.insert_dir(root.path(), vec![dir("docs")]);
    let shell = Arc::new(FakeShell::default());
    *shell.recent.lock() = vec![
        recent_item(a, 10),
        recent_item(b.clone(), 20),
        recent_item(c.clone(), 30),
        recent_item(d, 40),
    ];
    let weak_shell = Arc::downgrade(&shell);
    *shell.recent_hook.lock() = Some(Arc::new(move |_| {
        weak_shell
            .upgrade()
            .map_or_else(Vec::new, |s| s.recent.lock().clone())
    }));

    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), root.path().to_str().unwrap());
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1200.)));
    screen::connect(cx);
    open_home(cx, false);
    wait_recent_completions(&ws, cx, "initial 4 items", 1, 0);
    assert_eq!(home_recent_rows(cx), ["a.txt", "b.txt", "c.txt", "d.txt"]);

    // Gate two overlapping removals: `b` succeeds, `c` fails with an I/O error.
    let (b_entered_tx, b_entered_rx) = flume::bounded::<()>(1);
    let (b_release_tx, b_release_rx) = flume::bounded::<()>(1);
    let (c_entered_tx, c_entered_rx) = flume::bounded::<()>(1);
    let (c_release_tx, c_release_rx) = flume::bounded::<()>(1);
    let (b_match, c_match) = (b.clone(), c.clone());
    *shell.recent_remove_hook.lock() = Some(Arc::new(move |path| {
        if path == b_match {
            let _ = b_entered_tx.send(());
            let _ = b_release_rx.recv_timeout(Duration::from_secs(10));
            Ok(())
        } else if path == c_match {
            let _ = c_entered_tx.send(());
            let _ = c_release_rx.recv_timeout(Duration::from_secs(10));
            Err(ShellError::from(std::io::Error::other("remove failed")))
        } else {
            Ok(())
        }
    }));

    ws.update(cx, |ws, cx| {
        ws.remove_recent_on_home(&b, cx);
        ws.remove_recent_on_home(&c, cx);
    });
    cx.run_until_parked();
    assert_eq!(home_recent_rows(cx), ["a.txt", "d.txt"]);
    b_entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    c_entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();

    // Overlapping refresh reads `[a, b, c, d]` while both removals are pending; Home must filter both.
    ws.update(cx, |ws, cx| ws.home_refresh(cx));
    wait_recent_completions(&ws, cx, "overlapping refresh applied", 2, 0);
    assert_eq!(home_recent_rows(cx), ["a.txt", "d.txt"]);

    // Failing removal of `c` completes: `c` remains in backend, while `b` is STILL pending and filtered.
    c_release_tx.send(()).unwrap();
    wait_recent_completions(&ws, cx, "failed removal c + reload", 3, 1);
    assert_eq!(home_recent_rows(cx), ["a.txt", "c.txt", "d.txt"]);

    // Succeeding removal of `b` completes and triggers final reload cleanly.
    b_release_tx.send(()).unwrap();
    wait_recent_completions(&ws, cx, "succeeded removal b + reload", 4, 2);
    assert_eq!(home_recent_rows(cx), ["a.txt", "c.txt", "d.txt"]);
    assert_eq!(*shell.recent_removed.lock(), vec![b]);

    *shell.recent_hook.lock() = None;
    *shell.recent_remove_hook.lock() = None;
}

/// Disabling `home_recent_files` hides Home recents immediately and drops any late in-flight
/// reload even if re-enabled with a fresher reload first; opening while disabled skips backend I/O.
#[gpui::test]
fn home_recent_setting_disable_drops_late_reload_and_reenable_reloads(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let docs = root.path().join("docs");
    let (a, b, c) = (docs.join("a.txt"), docs.join("b.txt"), docs.join("c.txt"));
    let fs = FakeFs::new();
    fs.insert_dir(root.path(), vec![dir("docs")]);
    let shell = Arc::new(FakeShell::default());

    // 1. Open Home with setting disabled: backend is not queried until re-enabled.
    cx.update(|cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.home_recent_files = false, cx);
        });
    });
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), root.path().to_str().unwrap());
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(1200.)));
    screen::connect(cx);
    open_home(cx, false);
    cx.run_until_parked();
    assert!(!has_recent_heading(cx));
    assert_eq!(*shell.recent_limit.lock(), None);

    // 2. Enable with gated reload #1, disable while blocked, then re-enable so fresh reload #2
    // completes BEFORE older disabled-era reload #1 is released.
    let (r1_entered_tx, r1_entered_rx) = flume::bounded::<()>(1);
    let (r1_release_tx, r1_release_rx) = flume::bounded::<()>(1);
    let (r3_entered_tx, r3_entered_rx) = flume::bounded::<()>(1);
    let (r3_release_tx, r3_release_rx) = flume::bounded::<()>(1);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    *shell.recent_hook.lock() = Some(Arc::new(move |_| {
        match calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
            0 => {
                let _ = r1_entered_tx.send(());
                let _ = r1_release_rx.recv_timeout(Duration::from_secs(10));
                vec![recent_item(a.clone(), 10), recent_item(b.clone(), 20)]
            }
            1 => vec![recent_item(c.clone(), 5)],
            _ => {
                let _ = r3_entered_tx.send(());
                let _ = r3_release_rx.recv_timeout(Duration::from_secs(10));
                vec![recent_item(a.clone(), 10)]
            }
        }
    }));

    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.home_recent_files = true, cx);
        });
    });
    r1_entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();

    // Disable hides immediately; re-enabling without window refocus immediately runs reload #2.
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.home_recent_files = false, cx);
        });
    });
    cx.run_until_parked();
    assert!(!has_recent_heading(cx));

    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.home_recent_files = true, cx);
        });
    });
    wait_recent_completions(&ws, cx, "fresh reload #2 applied", 1, 0);
    assert!(has_recent_heading(cx));
    assert_eq!(home_recent_rows(cx), ["c.txt"]);

    // Release older disabled-era reload #1 and wait until Home processes (and drops) it.
    r1_release_tx.send(()).unwrap();
    wait_recent_completions(&ws, cx, "stale disabled-era reload #1 processed", 2, 0);
    assert_eq!(home_recent_rows(cx), ["c.txt"]);

    // 3. Disable while reload #3 is in flight, release it while still disabled -> stays hidden.
    ws.update(cx, |ws, cx| ws.home_refresh(cx));
    r3_entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.home_recent_files = false, cx);
        });
    });
    cx.run_until_parked();
    assert!(!has_recent_heading(cx));
    r3_release_tx.send(()).unwrap();
    wait_recent_completions(&ws, cx, "disabled reload #3 processed", 3, 0);
    assert!(!has_recent_heading(cx));
    assert!(home_recent_rows(cx).is_empty());
    *shell.recent_hook.lock() = None;
}
