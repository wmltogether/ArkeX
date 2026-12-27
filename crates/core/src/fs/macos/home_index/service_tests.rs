// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use crate::fs::{DirIter, WatchCallback, WatchEvent};
use crate::index_query::Clock;
use crate::index_service::{IndexOptions, IndexService};
use crate::{Entry, Fs};
use parking_lot::Mutex;

use super::*;

/// Wraps `RealFs` with a manually driven `watch_tree` so macOS home index tests stay
/// deterministic without waiting on kernel FSEvents delivery.
#[derive(Default)]
struct ControlledWatchFs {
    watchers: Mutex<Vec<Weak<WatchCallback>>>,
}

impl ControlledWatchFs {
    fn emit(&self, paths: Vec<PathBuf>) {
        let callbacks: Vec<Arc<WatchCallback>> = {
            let mut watchers = self.watchers.lock();
            watchers.retain(|w| w.strong_count() > 0);
            watchers.iter().filter_map(Weak::upgrade).collect()
        };
        for cb in callbacks {
            cb(WatchEvent::Changed(paths.clone()));
        }
    }
}

impl Fs for ControlledWatchFs {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        crate::RealFs.read_dir(path)
    }

    fn stat(&self, path: &Path) -> io::Result<Entry> {
        crate::RealFs.stat(path)
    }

    fn watch(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
        crate::RealFs.watch(path, on_event)
    }

    fn watch_tree(&self, _path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
        let cb = Arc::new(on_event);
        self.watchers.lock().push(Arc::downgrade(&cb));
        Ok(Box::new(cb))
    }

    fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
        crate::RealFs.read(path, max_len)
    }

    fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>> {
        crate::RealFs.read_head(path, len)
    }
}

fn wait_for(what: &str, ok: impl Fn() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(5), "timeout: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn found_paths(service: &IndexService, query: &str) -> Vec<PathBuf> {
    let mut hits: Vec<PathBuf> = service
        .search(query, Clock::default(), 20, false)
        .into_iter()
        .map(|hit| hit.path)
        .collect();
    hits.sort();
    hits
}

pub(super) fn chflags(flag: &str, path: &Path) {
    assert!(
        std::process::Command::new("/usr/bin/chflags")
            .arg(flag)
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

pub(super) fn set_finder_invisible(path: &Path) {
    assert!(
        std::process::Command::new("/usr/bin/xattr")
            .args([
                "-wx",
                "com.apple.FinderInfo",
                "0000000000000000400000000000000000000000000000000000000000000000",
            ])
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

fn clear_finder_invisible(path: &Path) {
    assert!(
        std::process::Command::new("/usr/bin/xattr")
            .args([
                "-wx",
                "com.apple.FinderInfo",
                "0000000000000000000000000000000000000000000000000000000000000000",
            ])
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn home_watch_preserves_rescan_and_partial_coverage_events() {
    let home = tempfile::tempdir().unwrap();
    let inner = Arc::new(ControlledWatchFs::default());
    let backend = Arc::clone(&inner);
    let view = home_index_fs(backend, home.path().to_path_buf());
    let (tx, rx) = flume::unbounded();
    let _watch = view
        .watch_tree(home.path(), Box::new(move |event| tx.send(event).unwrap()))
        .unwrap();
    let callback = inner.watchers.lock()[0].upgrade().unwrap();
    callback(WatchEvent::Partial);
    callback(WatchEvent::Rescan);
    assert!(matches!(rx.try_recv().unwrap(), WatchEvent::Partial));
    assert!(matches!(rx.try_recv().unwrap(), WatchEvent::Rescan));
}

#[test]
fn home_view_skips_dot_names_hidden_flags_finder_info_and_symlink_contents() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let home = root.join("home");
    let outside = root.join("outside");
    std::fs::create_dir_all(home.join(".private")).unwrap();
    std::fs::create_dir_all(home.join("HiddenFolder")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    for path in [
        home.join("visible"),
        home.join(".secret"),
        home.join(".private/note"),
        home.join("HiddenFolder/note"),
        home.join("finder-hidden"),
        outside.join("note"),
    ] {
        std::fs::write(path, "fixture").unwrap();
    }
    std::os::unix::fs::symlink(&outside, home.join("linked")).unwrap();
    assert!(
        std::process::Command::new("/usr/bin/chflags")
            .arg("hidden")
            .arg(home.join("HiddenFolder"))
            .status()
            .unwrap()
            .success()
    );
    assert!(
        std::process::Command::new("/usr/bin/xattr")
            .args([
                "-wx",
                "com.apple.FinderInfo",
                "0000000000000000400000000000000000000000000000000000000000000000"
            ])
            .arg(home.join("finder-hidden"))
            .status()
            .unwrap()
            .success()
    );
    let fs = home_index_fs(Arc::new(crate::RealFs), home.clone());
    let mut names: Vec<_> = fs
        .read_dir(&home)
        .unwrap()
        .map(|entry| entry.unwrap().name)
        .collect();
    names.sort_unstable();
    assert_eq!(
        names.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
        ["linked", "visible"]
    );
    for path in [
        ".private/note",
        "HiddenFolder/note",
        "finder-hidden",
        "linked/note",
    ] {
        assert_eq!(
            fs.stat(&home.join(path)).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
}

#[test]
fn home_index_reconciles_unhide_dot_rename_hide_and_visible_move() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (home, outside) = (root.join("home"), root.join("outside"));
    let (bsd_hidden, finder_hidden) = (home.join("BsdHidden"), home.join("FinderHidden"));
    let (dot_hidden, dot_revealed) = (home.join(".dot-hidden"), home.join("DotRevealed"));
    let (movable, moved) = (home.join("Movable"), home.join("Moved"));
    let excluded_dir = dot_revealed.join("Excluded");

    for file in [
        bsd_hidden.join("sub/bsd-secret.txt"),
        finder_hidden.join("sub/finder-secret.txt"),
        dot_hidden.join("sub/dot-secret.txt"),
        dot_hidden.join("Excluded/excluded-secret.txt"),
        movable.join("sub/movable-note.txt"),
        outside.join("outside-target.txt"),
    ] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "fixture").unwrap();
    }
    std::os::unix::fs::symlink(&outside, bsd_hidden.join("linked")).unwrap();

    chflags("hidden", &bsd_hidden);
    set_finder_invisible(&finder_hidden);

    let controlled = Arc::new(ControlledWatchFs::default());
    let fs = home_index_fs(Arc::clone(&controlled) as Arc<dyn Fs>, home.clone());
    let opts = IndexOptions {
        roots: vec![home.clone()],
        drives: Vec::new(),
        cache: None,
        threads: 2,
        thread_init: Arc::new(|| {}),
        refresh_after: Duration::from_hours(24),
        journal: None,
        can_build: Arc::new(|| true),
        skip_build_dirs: true,
        passive: false,
        excluded: vec![excluded_dir],
        max_items: None,
        incremental: false,
        defaults: crate::index::DefaultExclusions::default(),
        private_bytes: || None,
        searches: Arc::default(),
    };
    let service = IndexService::start(fs, opts, || {});
    wait_for("initial home index ready", || {
        let status = service.status();
        status.count.is_some() && status.scanning.is_none()
    });
    assert!(found_paths(&service, "bsd-secret").is_empty());
    assert!(found_paths(&service, "finder-secret").is_empty());
    assert!(found_paths(&service, "dot-secret").is_empty());
    assert_eq!(
        found_paths(&service, "movable-note"),
        vec![movable.join("sub/movable-note.txt")]
    );

    // 1. Clear UF_HIDDEN: only the top directory event arrives. Descendants appear while
    //    symlink targets stay unindexed.
    chflags("nohidden", &bsd_hidden);
    controlled.emit(vec![bsd_hidden.clone()]);
    wait_for("bsd-unhidden descendant found", || {
        found_paths(&service, "bsd-secret") == vec![bsd_hidden.join("sub/bsd-secret.txt")]
    });
    assert_eq!(
        found_paths(&service, "linked"),
        vec![bsd_hidden.join("linked")]
    );
    assert!(found_paths(&service, "outside-target").is_empty());

    clear_finder_invisible(&finder_hidden);
    controlled.emit(vec![finder_hidden.clone()]);
    wait_for("finder-unhidden descendant found", || {
        found_paths(&service, "finder-secret") == vec![finder_hidden.join("sub/finder-secret.txt")]
    });

    std::fs::rename(&dot_hidden, &dot_revealed).unwrap();
    controlled.emit(vec![dot_hidden, dot_revealed.clone()]);
    wait_for("dot-renamed descendant found", || {
        found_paths(&service, "dot-secret") == vec![dot_revealed.join("sub/dot-secret.txt")]
    });
    assert!(found_paths(&service, "excluded-secret").is_empty());

    chflags("hidden", &bsd_hidden);
    controlled.emit(vec![bsd_hidden.clone()]);
    wait_for("re-hidden descendants suppressed", || {
        found_paths(&service, "bsd-secret").is_empty()
    });
    std::fs::remove_file(bsd_hidden.join("sub/bsd-secret.txt")).unwrap();
    std::fs::write(bsd_hidden.join("sub/bsd-restored.txt"), "fixture").unwrap();
    chflags("nohidden", &bsd_hidden);
    controlled.emit(vec![bsd_hidden.clone()]);
    wait_for("re-unhidden descendants reconciled", || {
        found_paths(&service, "bsd-restored") == vec![bsd_hidden.join("sub/bsd-restored.txt")]
            && found_paths(&service, "bsd-secret").is_empty()
    });

    std::fs::rename(&movable, &moved).unwrap();
    controlled.emit(vec![movable, moved.clone()]);
    wait_for("visible-to-visible move converged", || {
        found_paths(&service, "movable-note") == vec![moved.join("sub/movable-note.txt")]
    });

    // 6. Move out into hidden dot-directory suppresses old descendants.
    let moved_out = home.join(".archived");
    std::fs::rename(&moved, &moved_out).unwrap();
    controlled.emit(vec![moved, moved_out]);
    wait_for("moved-out descendants suppressed", || {
        found_paths(&service, "movable-note").is_empty()
    });
}

#[test]
fn home_index_reconciles_noindex_markers_and_suffix_renames() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let project = home.join("Project");
    let ignored = home.join("Project.noindex");
    let restored = home.join("Restored");
    let sibling = home.join("Sibling");
    for file in [
        project.join("nested/private-note.txt"),
        sibling.join("sibling-note.txt"),
        home.join("Cache.noindex/never-note.txt"),
    ] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "fixture").unwrap();
    }
    let controlled = Arc::new(ControlledWatchFs::default());
    let fs = home_index_fs(Arc::clone(&controlled) as Arc<dyn Fs>, home.clone());
    let service = IndexService::start(
        fs,
        IndexOptions {
            roots: vec![home.clone()],
            drives: Vec::new(),
            cache: None,
            threads: 2,
            thread_init: Arc::new(|| {}),
            refresh_after: Duration::from_hours(24),
            journal: None,
            can_build: Arc::new(|| true),
            skip_build_dirs: true,
            passive: false,
            excluded: Vec::new(),
            max_items: None,
            incremental: false,
            defaults: crate::index::DefaultExclusions::default(),
            private_bytes: || None,
            searches: Arc::default(),
        },
        || {},
    );
    wait_for("initial noindex scope ready", || {
        let status = service.status();
        status.count.is_some() && status.scanning.is_none()
    });
    assert_eq!(
        found_paths(&service, "private-note"),
        [project.join("nested/private-note.txt")]
    );
    assert!(found_paths(&service, "never-note").is_empty());

    let marker = project.join(".noindex");
    std::fs::write(&marker, []).unwrap();
    controlled.emit(vec![marker.clone()]);
    wait_for("marker removes existing indexed descendants", || {
        found_paths(&service, "private-note").is_empty()
    });
    assert_eq!(
        found_paths(&service, "sibling-note"),
        [sibling.join("sibling-note.txt")]
    );
    std::fs::remove_file(&marker).unwrap();
    controlled.emit(vec![marker]);
    wait_for("marker removal restores descendants", || {
        found_paths(&service, "private-note") == [project.join("nested/private-note.txt")]
    });

    std::fs::rename(&project, &ignored).unwrap();
    controlled.emit(vec![ignored.clone()]);
    wait_for("suffix rename removes the old indexed subtree", || {
        found_paths(&service, "private-note").is_empty()
    });
    std::fs::rename(&ignored, &restored).unwrap();
    controlled.emit(vec![restored.clone()]);
    wait_for("visible rename restores the current subtree", || {
        found_paths(&service, "private-note") == [restored.join("nested/private-note.txt")]
    });

    let marker = home.join(".noindex");
    std::fs::write(&marker, []).unwrap();
    controlled.emit(vec![marker.clone()]);
    wait_for("home marker suppresses the existing index", || {
        found_paths(&service, "private-note").is_empty()
            && found_paths(&service, "sibling-note").is_empty()
    });
    std::fs::remove_file(&marker).unwrap();
    controlled.emit(vec![marker]);
    wait_for(
        "home marker removal restores indexing without restarting",
        || {
            found_paths(&service, "private-note") == [restored.join("nested/private-note.txt")]
                && found_paths(&service, "sibling-note") == [sibling.join("sibling-note.txt")]
        },
    );
}

#[test]
fn home_index_skips_unreadable_subdir_while_reconciling_readable_siblings() {
    use std::os::unix::fs::PermissionsExt as _;

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let revealed = home.join("Revealed");
    let readable = revealed.join("readable");
    let locked = revealed.join("locked");
    std::fs::create_dir_all(&readable).unwrap();
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::write(readable.join("ok-note.txt"), "fixture").unwrap();
    std::fs::write(locked.join("denied-note.txt"), "fixture").unwrap();
    chflags("hidden", &revealed);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

    let controlled = Arc::new(ControlledWatchFs::default());
    let fs = home_index_fs(Arc::clone(&controlled) as Arc<dyn Fs>, home.clone());
    let opts = IndexOptions {
        roots: vec![home],
        drives: Vec::new(),
        cache: None,
        threads: 2,
        thread_init: Arc::new(|| {}),
        refresh_after: Duration::from_hours(24),
        journal: None,
        can_build: Arc::new(|| true),
        skip_build_dirs: true,
        passive: false,
        excluded: Vec::new(),
        max_items: None,
        incremental: false,
        defaults: crate::index::DefaultExclusions::default(),
        private_bytes: || None,
        searches: Arc::default(),
    };
    let service = IndexService::start(fs, opts, || {});
    wait_for("initial home index ready", || {
        let status = service.status();
        status.count.is_some() && status.scanning.is_none()
    });

    chflags("nohidden", &revealed);
    controlled.emit(vec![revealed]);
    wait_for("readable sibling discovered despite unreadable dir", || {
        found_paths(&service, "ok-note") == vec![readable.join("ok-note.txt")]
    });
    assert!(found_paths(&service, "denied-note").is_empty());

    // Restore permissions so tempfile cleanup succeeds cleanly.
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Direct traversal oracle over `home_index_fs`, returning sorted visible file paths whose
/// names contain `needle` (respecting `excluded` directories and symlink boundaries).
fn oracle_matching_files(
    fs: &Arc<dyn Fs>,
    root: &Path,
    excluded: &[PathBuf],
    needle: &str,
) -> Vec<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    let mut out = Vec::new();
    while let Some(dir) = stack.pop() {
        for item in fs.read_dir(&dir).unwrap() {
            let entry = item.unwrap();
            let path = dir.join(&*entry.name);
            if entry.kind == crate::EntryKind::Dir {
                if !excluded.iter().any(|ex| ex == &path) {
                    stack.push(path);
                }
            } else if entry.name.contains(needle) {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Deterministic coalesced event injection on a real macOS APFS temp tree: replacing `Outer`
/// with a new physical directory that reuses `Sub` and `Sub/Deeper` reconciles all nested
/// paths against a fresh traversal oracle when only `Outer` is reported.
#[test]
fn home_index_reconciles_coalesced_same_name_nested_replacement() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let outer = home.join("Outer");
    let sub = outer.join("Sub");
    let deeper = sub.join("Deeper");
    let excluded = outer.join("Excluded");
    let sibling = home.join("Sibling/Stay");
    let staging = home.join(".staging");
    let retired = home.join(".retired");

    for dir in [&deeper, &excluded, &sibling] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(outer.join("keep-oracle.txt"), "fixture").unwrap();
    std::fs::write(sub.join("old-nested-oracle.txt"), "fixture").unwrap();
    std::fs::write(deeper.join("old-deep-oracle.txt"), "fixture").unwrap();
    std::fs::write(excluded.join("excluded-old-oracle.txt"), "fixture").unwrap();
    std::fs::write(sibling.join("sibling-oracle.txt"), "fixture").unwrap();

    let controlled = Arc::new(ControlledWatchFs::default());
    let fs = home_index_fs(Arc::clone(&controlled) as Arc<dyn Fs>, home.clone());
    let opts = IndexOptions {
        roots: vec![home.clone()],
        drives: Vec::new(),
        cache: None,
        threads: 2,
        thread_init: Arc::new(|| {}),
        refresh_after: Duration::from_hours(24),
        journal: None,
        can_build: Arc::new(|| true),
        skip_build_dirs: true,
        passive: false,
        excluded: vec![excluded.clone()],
        max_items: None,
        incremental: false,
        defaults: crate::index::DefaultExclusions::default(),
        private_bytes: || None,
        searches: Arc::default(),
    };
    let service = IndexService::start(Arc::clone(&fs), opts, || {});
    wait_for("initial home index ready", || {
        let status = service.status();
        status.count.is_some() && status.scanning.is_none()
    });
    assert_eq!(
        found_paths(&service, "oracle"),
        oracle_matching_files(&fs, &home, std::slice::from_ref(&excluded), "oracle")
    );

    // Prepare replacement tree under a hidden dot-directory, then swap it into `Outer` so
    // `Sub` and `Sub/Deeper` keep their names while their physical dirs and contents change.
    std::fs::create_dir_all(staging.join("Sub/Deeper")).unwrap();
    std::fs::create_dir_all(staging.join("Excluded")).unwrap();
    std::fs::write(staging.join("keep-oracle.txt"), "fixture").unwrap();
    std::fs::write(staging.join("Sub/new-nested-oracle.txt"), "fixture").unwrap();
    std::fs::write(staging.join("Sub/Deeper/new-deep-oracle.txt"), "fixture").unwrap();
    std::fs::write(staging.join("Sub/.dot-hidden-oracle.txt"), "fixture").unwrap();
    let bsd_hidden_file = staging.join("Sub/bsd-hidden-oracle.txt");
    std::fs::write(&bsd_hidden_file, "fixture").unwrap();
    chflags("hidden", &bsd_hidden_file);
    std::fs::write(staging.join("Excluded/excluded-new-oracle.txt"), "fixture").unwrap();

    std::fs::rename(&outer, &retired).unwrap();
    std::fs::rename(&staging, &outer).unwrap();

    // Inject only the coalesced outer directory event (no inner `Sub` or `Deeper` event).
    controlled.emit(vec![outer]);
    let expected = oracle_matching_files(&fs, &home, std::slice::from_ref(&excluded), "oracle");
    wait_for("coalesced replacement matches traversal oracle", || {
        found_paths(&service, "oracle") == expected
    });
}

/// Native macOS FSEvents fixture: performs a real same-name nested directory replacement under
/// a temporary home directory and verifies the live index converges to the traversal oracle.
#[test]
#[ignore = "requires delivery from the native macOS event stream"]
fn macos_home_index_reconciles_native_same_name_nested_replacement() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap().join("home");
    let outer = home.join("Outer");
    let sub = outer.join("Sub");
    let deeper = sub.join("Deeper");
    let staging = home.join(".staging");
    let retired = home.join(".retired");

    std::fs::create_dir_all(&deeper).unwrap();
    std::fs::write(sub.join("old-native-oracle.txt"), "fixture").unwrap();
    std::fs::write(deeper.join("old-deep-native-oracle.txt"), "fixture").unwrap();

    let fs = home_index_fs(Arc::new(crate::RealFs), home.clone());
    let opts = IndexOptions {
        roots: vec![home.clone()],
        drives: Vec::new(),
        cache: None,
        threads: 2,
        thread_init: Arc::new(|| {}),
        refresh_after: Duration::from_hours(24),
        journal: None,
        can_build: Arc::new(|| true),
        skip_build_dirs: true,
        passive: false,
        excluded: Vec::new(),
        max_items: None,
        incremental: false,
        defaults: crate::index::DefaultExclusions::default(),
        private_bytes: || None,
        searches: Arc::default(),
    };
    let service = IndexService::start(Arc::clone(&fs), opts, || {});
    wait_for("initial native home index ready", || {
        let status = service.status();
        status.count.is_some() && status.scanning.is_none()
    });
    assert_eq!(
        found_paths(&service, "native-oracle"),
        oracle_matching_files(&fs, &home, &[], "native-oracle")
    );

    std::fs::create_dir_all(staging.join("Sub/Deeper")).unwrap();
    std::fs::write(staging.join("Sub/new-native-oracle.txt"), "fixture").unwrap();
    std::fs::write(
        staging.join("Sub/Deeper/new-deep-native-oracle.txt"),
        "fixture",
    )
    .unwrap();
    std::fs::rename(&outer, &retired).unwrap();
    std::fs::rename(&staging, &outer).unwrap();

    let expected = oracle_matching_files(&fs, &home, &[], "native-oracle");
    wait_for(
        "native FSEvents replacement matches traversal oracle",
        || found_paths(&service, "native-oracle") == expected,
    );
}

#[test]
fn home_index_keeps_native_package_names_and_omits_hidden_items_even_in_hidden_queries() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().to_owned();
    let packages = [
        "Control.app",
        "Control.bundle",
        "OtherControl.APP",
        "OtherControl.BUNDLE",
    ];
    for name in packages.into_iter().chain([".hidden"]) {
        let folder = home.join(name).join("Contents/Resources");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("control-forbidden.txt"), "fixture").unwrap();
    }
    std::fs::write(home.join(".control-forbidden"), []).unwrap();
    std::fs::write(home.join("Control-file.app"), []).unwrap();
    std::fs::create_dir(home.join("Editor.app.backup")).unwrap();
    std::fs::write(home.join("Editor.app.backup/Control.txt"), []).unwrap();
    let service = IndexService::start(
        home_index_fs(Arc::new(crate::RealFs), home.clone()),
        IndexOptions {
            roots: vec![home.clone()],
            drives: Vec::new(),
            cache: None,
            threads: 2,
            thread_init: Arc::new(|| {}),
            refresh_after: Duration::from_hours(24),
            journal: None,
            can_build: Arc::new(|| true),
            skip_build_dirs: false,
            passive: false,
            excluded: Vec::new(),
            max_items: None,
            incremental: false,
            defaults: crate::index::DefaultExclusions::default(),
            private_bytes: || None,
            searches: Arc::default(),
        },
        || {},
    );
    wait_for("initial package scope ready", || {
        let status = service.status();
        status.count.is_some() && status.scanning.is_none()
    });
    assert!(!service.status().partial);
    assert!(
        service
            .search("forbidden", Clock::default(), 20, true)
            .is_empty()
    );
    let mut expected: Vec<_> = packages
        .into_iter()
        .chain(["Control-file.app", "Editor.app.backup/Control.txt"])
        .map(|name| home.join(name))
        .collect();
    expected.sort();
    assert_eq!(found_paths(&service, "control"), expected);
    service.stop();
}
