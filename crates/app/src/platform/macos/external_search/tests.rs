// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use super::*;
use crate::global_search::{
    Roots, SearchIntent, indexed_tree, network_search_state, search_published, still_published,
};
use arke_core::RealFs;
use arke_core::fake::FakeFs;
use arke_platform::macos::volumes::mounted_volume;
use gpui::{Entity, TestAppContext};
use std::time::Instant;

struct Fixture {
    _temp: tempfile::TempDir,
    home: PathBuf,
    a: Root,
    b: Root,
    global: Entity<GlobalSearch>,
    fs: Arc<dyn Fs>,
    mount: MountedVolume,
}

impl Fixture {
    fn new(cx: &mut TestAppContext, fs: Arc<dyn Fs>) -> Self {
        Self::with_home(cx, fs, Vec::new())
    }

    fn with_home(cx: &mut TestAppContext, fs: Arc<dyn Fs>, entries: Vec<arke_core::Entry>) -> Self {
        cx.executor().allow_parking();
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let home = base.join("home");
        for folder in ["home", "Alpha", "Beta"] {
            std::fs::create_dir(base.join(folder)).unwrap();
        }
        let a = Root::select(&base.join("Alpha"), &home, &[]).unwrap();
        let b = Root::select(&base.join("Beta"), &home, std::slice::from_ref(&a)).unwrap();
        let mount = mounted_volume(&a.path).unwrap();
        let global = cx.update(|cx| {
            GlobalSearch::enable(cx);
            let local = FakeFs::new();
            local.insert_dir(&home, entries);
            GlobalSearch::init(
                local,
                Arc::new(crate::platform::SystemShell),
                Roots::Fixed(vec![home.clone()]),
                None,
                cx,
            )
        });
        let fixture = Self {
            _temp: temp,
            home,
            a,
            b,
            global,
            fs,
            mount,
        };
        fixture.wait(cx, |g| g.status.count.is_some());
        fixture
    }

    fn apply(&self, cx: &mut TestAppContext, roots: &[Root], mounts: &[MountedVolume]) {
        let snapshot = MountSnapshot::fixture(mounts.to_vec());
        self.global.update(cx, |g, cx| {
            let searches = Arc::clone(g.searches());
            g.external.reconcile(
                roots,
                false,
                &self.fs,
                &searches,
                &snapshot,
                Some(&self.home),
                cx,
            );
            g.publish_services();
        });
    }

    fn wait(&self, cx: &mut TestAppContext, ready: impl Fn(&GlobalSearch) -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            if self.global.read_with(cx, |g, _| ready(g)) {
                break;
            }
            assert!(Instant::now() < until, "index transition timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

// A synthetic listing does not carry Finder visibility. Provide an owned
// metadata entry for the same check as an opaque backend.
fn add_visible_file(fs: &FakeFs, folder: &Path, name: &str, size: u64) {
    std::fs::write(folder.join(name), []).unwrap();
    fs.add_file(folder, name, size);
}

fn hits() -> Vec<PathBuf> {
    let response = search_published("needle", 30, &AtomicBool::new(false)).unwrap();
    let mut paths: Vec<_> = response.hits.into_iter().map(|hit| hit.path).collect();
    paths.sort();
    paths
}

struct SwappingFs;

impl Fs for SwappingFs {
    fn read_dir(&self, path: &Path) -> io::Result<arke_core::fs::DirIter> {
        match path.file_name().and_then(|name| name.to_str()) {
            Some("alias") => {
                std::fs::remove_dir(path)?;
                std::os::unix::fs::symlink(path.parent().unwrap().with_file_name("Beta"), path)?;
            }
            Some("replaced") => {
                std::fs::rename(path, path.parent().unwrap().with_file_name("original"))?;
                std::fs::create_dir(path)?;
                std::fs::write(path.join("needle-replacement"), [])?;
            }
            Some("marked") => std::fs::write(path.join(".noindex"), [])?,
            _ => (),
        }
        RealFs.read_dir(path)
    }

    fn stat(&self, path: &Path) -> io::Result<arke_core::Entry> {
        RealFs.stat(path)
    }

    fn watch(&self, _: &Path, _: arke_core::fs::WatchCallback) -> io::Result<Box<dyn Send>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn read(&self, _: &Path, _: u64) -> io::Result<Vec<u8>> {
        panic!("unexpected content read")
    }

    fn read_head(&self, _: &Path, _: u64) -> io::Result<Vec<u8>> {
        panic!("unexpected content read")
    }
}

#[gpui::test]
fn external_selection_preserves_disabled_home_search(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let temp = tempfile::Builder::new()
        .prefix("owned-search-")
        .tempdir()
        .unwrap();
    let folder = temp.path().canonicalize().unwrap().join("selected");
    std::fs::create_dir(&folder).unwrap();
    let fs = FakeFs::new();
    let global = cx.update(|cx| {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|s| s.global_search = false, cx);
        });
        let global = GlobalSearch::init(
            Arc::clone(&fs) as Arc<dyn Fs>,
            Arc::new(crate::platform::SystemShell),
            Roots::Fixed(vec![temp.path().join("unselected")]),
            None,
            cx,
        );
        add(folder.clone(), None, cx);
        global
    });
    let until = Instant::now() + Duration::from_secs(5);
    while global.read_with(cx, |g, _| g.external.pending) {
        cx.run_until_parked();
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.run_until_parked();
    global.update(cx, |g, cx| {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        assert_eq!(settings.search_external_roots[0].path, folder);
        assert!(!settings.global_search);
        assert!(!g.enabled());
        assert!(g.external.slots.is_empty());
    });
    assert_eq!(fs.read_dir_calls(), 0);
}

#[gpui::test]
fn redirected_known_media_folders_remain_leaves_inside_external_roots(cx: &mut TestAppContext) {
    let f = Fixture::new(cx, Arc::new(RealFs));
    let mut expected = Vec::new();
    for name in ["Music", "Pictures"] {
        let target = f.a.path.join(format!("needle-{name}"));
        std::fs::create_dir_all(target.join("child")).unwrap();
        std::fs::write(target.join("needle-private"), []).unwrap();
        std::os::unix::fs::symlink(&target, f.home.join(name)).unwrap();
        expected.push(target);
    }
    let mounts = std::slice::from_ref(&f.mount);
    f.apply(cx, std::slice::from_ref(&f.a), mounts);
    f.wait(cx, |g| g.external.services().count() == 1);
    assert_eq!(hits(), expected);
    for target in expected {
        assert!(Root::select(&target, &f.home, &[]).is_err());
        assert!(Root::select(&target.join("child"), &f.home, &[]).is_err());
    }
    f.apply(cx, &[], mounts);
}

#[gpui::test]
fn external_media_libraries_are_searchable_leaves(cx: &mut TestAppContext) {
    let f = Fixture::new(cx, Arc::new(RealFs));
    for name in [
        "needle.photoslibrary",
        "needle.musiclibrary",
        "needle.APP",
        "needle.bundle",
        ".hidden",
        "App.app.backup",
        "Music",
        "Pictures",
    ] {
        let folder = f.a.path.join(name);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("needle-child"), []).unwrap();
    }
    std::fs::write(f.a.path.join(".needle"), []).unwrap();
    std::fs::write(f.a.path.join("needle-plain.app"), []).unwrap();
    let mounts = std::slice::from_ref(&f.mount);
    f.apply(cx, std::slice::from_ref(&f.a), mounts);
    f.wait(cx, |g| g.external.services().count() == 1);
    assert_eq!(
        hits(),
        [
            f.a.path.join("App.app.backup/needle-child"),
            f.a.path.join("Music/needle-child"),
            f.a.path.join("Pictures/needle-child"),
            f.a.path.join("needle-plain.app"),
            f.a.path.join("needle.APP"),
            f.a.path.join("needle.bundle"),
            f.a.path.join("needle.musiclibrary"),
            f.a.path.join("needle.photoslibrary"),
        ]
    );
    f.global.read_with(cx, |g, _| {
        let service = g.external.services().next().unwrap();
        assert_eq!(
            service
                .search("needle", arke_core::index_query::Clock::default(), 30, true)
                .len(),
            8
        );
    });
    f.apply(cx, &[], mounts);
}

#[test]
fn external_watch_ignores_media_library_contents_but_keeps_sibling_changes() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let home = base.join("home");
    let folder = base.join("selected");
    std::fs::create_dir(&home).unwrap();
    std::fs::create_dir_all(folder.join("Album.photoslibrary")).unwrap();
    std::fs::create_dir_all(folder.join("Tool.app")).unwrap();
    let root = Root::select(&folder, &home, &[]).unwrap();
    let mount = mounted_volume(&folder).unwrap();
    let fs = FakeFs::new();
    fs.insert_dir(&folder, vec![]);
    let (updates, received) = flume::unbounded();
    let (wake, _) = flume::bounded(1);
    let changes = Arc::new(Changes {
        sample: Arc::default(),
        updates: parking_lot::Mutex::new(Some(updates.downgrade())),
        wake,
    });
    let scope = scope::Scope::new(
        Arc::clone(&fs) as Arc<dyn Fs>,
        root,
        mount.clone(),
        arke_core::fs::macos::MediaFolders::for_home(&home).unwrap(),
        std::slice::from_ref(&mount),
        Arc::default(),
        changes,
    );
    let _watch = scope.watch(&folder, Box::new(|_| unreachable!())).unwrap();
    fs.emit_changed(
        &folder,
        &[
            "Album.photoslibrary/file",
            "Tool.app/.noindex",
            ".hidden/note",
            ".dotfile",
        ],
    );
    assert!(received.is_empty());
    fs.emit_changed(&folder, &["Album.photoslibrary/file", "other"]);
    assert!(matches!(
        received.try_recv().unwrap().state,
        State::Building(_)
    ));
}

#[gpui::test]
fn changed_listings_are_discarded_before_publication_without_a_watch(cx: &mut TestAppContext) {
    let f = Fixture::new(cx, Arc::new(SwappingFs));
    for dir in ["alias", "replaced", "marked", "healthy"] {
        std::fs::create_dir(f.a.path.join(dir)).unwrap();
    }
    std::fs::write(f.b.path.join("needle-outside"), []).unwrap();
    std::fs::write(f.a.path.join("marked/needle-hidden"), []).unwrap();
    let healthy = f.a.path.join("healthy/needle");
    std::fs::write(&healthy, []).unwrap();
    let mounts = std::slice::from_ref(&f.mount);
    f.apply(cx, std::slice::from_ref(&f.a), mounts);
    f.wait(
        cx,
        |g| matches!(g.external.state(&f.a.path), Some(State::Ready(s)) if s.partial),
    );
    assert!(f.a.path.join("alias").is_symlink());
    assert!(f.a.path.join("replaced/needle-replacement").exists());
    assert!(f.a.path.join("marked/.noindex").exists());
    assert_eq!(hits(), [healthy]);
    f.apply(cx, &[], mounts);
}

#[gpui::test]
fn explicit_rebuild_retries_terminal_slots_with_fresh_identity(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let f = Fixture::new(cx, Arc::clone(&fs) as Arc<dyn Fs>);
    for root in [&f.a, &f.b] {
        fs.insert_dir(&root.path, vec![]);
        add_visible_file(&fs, &root.path, "needle", 1);
    }
    let mounts = std::slice::from_ref(&f.mount);
    let original = f.a.path.with_file_name("original");
    std::fs::rename(&f.a.path, &original).unwrap();
    f.apply(cx, &[f.a.clone(), f.b.clone()], mounts);
    f.wait(cx, |g| {
        g.external.state(&f.a.path) == Some(State::Offline) && g.external.services().count() == 1
    });
    let (old, sibling) = f.global.read_with(cx, |g, _| {
        (
            Arc::clone(&g.external.slots[0].cancel),
            Arc::clone(&g.external.slots[1].cancel),
        )
    });
    std::fs::rename(&original, &f.a.path).unwrap();
    fs.fail(&f.a.path, io::ErrorKind::PermissionDenied);
    f.global.update(cx, |g, cx| {
        g.rebuild(cx);
        assert!(old.load(Ordering::Acquire));
        assert!(
            g.external
                .receive(&old, Update::revoked(State::Changed))
                .is_none()
        );
    });
    f.wait(cx, |g| g.external.state(&f.a.path) == Some(State::Failed));
    fs.stop_failing(&f.a.path);
    f.global.update(cx, GlobalSearch::rebuild);
    f.wait(cx, |g| g.external.services().count() == 2);
    assert_eq!(hits(), [f.a.path.join("needle"), f.b.path.join("needle")]);
    fs.fail(&f.a.path, io::ErrorKind::PermissionDenied);
    f.global.update(cx, GlobalSearch::rebuild);
    f.wait(cx, |g| g.external.state(&f.a.path) == Some(State::Failed));
    fs.stop_failing(&f.a.path);
    std::fs::rename(&f.a.path, &original).unwrap();
    std::fs::create_dir(&f.a.path).unwrap();
    f.global.update(cx, GlobalSearch::rebuild);
    f.wait(cx, |g| {
        g.external.state(&f.a.path) == Some(State::Changed) && g.external.services().count() == 1
    });
    f.global.update(cx, |g, cx| {
        g.rebuild(cx);
        assert_eq!(g.external.state(&f.a.path), Some(State::Changed));
        assert!(Arc::ptr_eq(&sibling, &g.external.slots[1].cancel));
    });
    f.wait(cx, |g| g.external.services().count() == 1);
    assert_eq!(hits(), [f.b.path.join("needle")]);
    f.apply(cx, &[], mounts);
}

#[gpui::test]
fn explicit_selection_matches_traversal_without_mount_or_marker_crawl(cx: &mut TestAppContext) {
    let mut f = Fixture::new(cx, Arc::new(RealFs));
    let base = &f.a.path;
    for name in ["nested", "marked", "Skip", "Project.noindex", "Visible"] {
        let path = base.join(name);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("needle.txt"), []).unwrap();
    }
    std::fs::write(base.join("marked/.noindex"), []).unwrap();
    std::fs::write(f.b.path.join("needle-other.txt"), []).unwrap();
    let mut nested = f.mount.clone();
    nested.info.mount_point = base.join("nested");
    nested.fsid[0] ^= 1;
    let mounts = [f.mount.clone(), nested];
    f.apply(cx, &[], &mounts);
    assert!(hits().is_empty());
    f.a.excluded
        .push(f.a.exclusion(&base.join("Skip"), &f.home).unwrap());
    let settings = Settings {
        search_external_roots: vec![f.a.clone()],
        ..Settings::default()
    };
    let loaded: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
    assert_eq!(loaded.search_external_roots, settings.search_external_roots);
    f.apply(cx, &loaded.search_external_roots, &mounts);
    f.wait(cx, |g| g.external.services().count() == 1);
    let fresh: Vec<_> = std::fs::read_dir(base.join("Visible"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(hits(), fresh);
    assert!(
        indexed_tree(base, false, &AtomicBool::new(false), &mut |_| panic!(
            "filtered tree escaped"
        ))
        .is_none()
    );
    f.apply(cx, &[], &mounts);
    assert!(hits().is_empty());
}

#[gpui::test]
fn stale_equal_count_offline_and_replaced_mount_cannot_publish(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let f = Fixture::new(cx, Arc::clone(&fs) as Arc<dyn Fs>);
    for root in [&f.a, &f.b] {
        fs.insert_dir(&root.path, vec![]);
        add_visible_file(&fs, &root.path, "needle.txt", 1);
    }
    let mounts = std::slice::from_ref(&f.mount);
    f.apply(cx, std::slice::from_ref(&f.a), mounts);
    f.wait(cx, |g| g.external.services().count() == 1);
    let old = search_published("needle", 30, &AtomicBool::new(false)).unwrap();
    let (token, service, count) = f.global.read_with(cx, |g, _| {
        let slot = &g.external.slots[0];
        (
            Arc::clone(&slot.cancel),
            slot.service.clone().unwrap(),
            g.total_count(),
        )
    });
    f.apply(cx, std::slice::from_ref(&f.b), mounts);
    f.wait(cx, |g| g.external.services().count() == 1);
    assert_eq!(count, f.global.read_with(cx, |g, _| g.total_count()));
    assert!(!still_published(old.revision));
    assert!(
        f.global
            .update(cx, |g, _| {
                g.external.receive(
                    &token,
                    Update {
                        state: State::Ready(service.status()),
                        generation: service.snapshot_status().1,
                        service: Some(service),
                    },
                )
            })
            .is_none()
    );
    assert_eq!(hits(), [f.b.path.join("needle.txt")]);
    let selected = std::slice::from_ref(&f.b);
    f.apply(cx, selected, &[]);
    assert!(hits().is_empty());
    assert_eq!(
        f.global.read_with(cx, |g, _| g.external.state(&f.b.path)),
        Some(State::Offline)
    );
    let mut replacement = f.mount.clone();
    replacement.fsid[0] ^= 1;
    f.apply(cx, selected, &[replacement]);
    f.wait(cx, |g| g.external.state(&f.b.path) == Some(State::Changed));
    assert!(hits().is_empty());
    assert_eq!(fs.read_dir_calls(), 2);
    f.apply(cx, selected, mounts);
    f.wait(cx, |g| g.external.services().count() == 1);
    assert_eq!(fs.read_dir_calls(), 3);
    assert_eq!(hits(), [f.b.path.join("needle.txt")]);
    f.apply(cx, &[], mounts);
}

#[gpui::test]
fn removing_a_blocked_walk_preserves_a_partial_sibling(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let f = Fixture::new(cx, Arc::clone(&fs) as Arc<dyn Fs>);
    let denied = f.b.path.join("denied");
    std::fs::create_dir(&denied).unwrap();
    fs.insert_dir(&denied, vec![]);
    fs.fail(&denied, io::ErrorKind::PermissionDenied);
    add_visible_file(&fs, &f.b.path, "needle.txt", 2);
    fs.insert_dir(&f.a.path, vec![]);
    fs.hang(&f.a.path);
    let mounts = std::slice::from_ref(&f.mount);
    f.apply(cx, &[f.a.clone(), f.b.clone()], mounts);
    f.wait(cx, |g| {
        fs.read_dir_calls() >= 3
            && g.external.services().count() == 1
            && g.external.slots[0].service.is_some()
    });
    let old = f
        .global
        .read_with(cx, |g, _| g.external.slots[0].service.clone().unwrap());
    f.apply(cx, std::slice::from_ref(&f.b), mounts);
    fs.release_all();
    f.wait(
        cx,
        |g| matches!(g.external.state(&f.b.path), Some(State::Ready(s)) if s.partial),
    );
    f.wait(cx, |_| fs.watcher_count(&f.a.path) == 0);
    assert!(old.status().scanning.is_none());
    assert_eq!(hits(), [f.b.path.join("needle.txt")]);
    assert_eq!(fs.read_dir_calls(), 3);
    drop(old);
    f.apply(cx, &[], mounts);
}

#[gpui::test]
fn explorer_discards_displayed_hits_and_repeats_the_query_for_equal_counts(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new();
    let f = Fixture::new(cx, Arc::clone(&fs) as Arc<dyn Fs>);
    for root in [&f.a, &f.b] {
        fs.insert_dir(&root.path, vec![]);
        add_visible_file(&fs, &root.path, "needle.txt", 1);
    }
    fs.insert_dir("/fixture", vec![]);
    let (ws, cx) = crate::tests::setup_workspace(cx, Arc::clone(&fs), "/fixture");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    cx.run_until_parked();
    cx.dispatch_action(crate::explorer::FocusFilter);
    cx.simulate_input("needle");
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_scope(crate::explorer::scope::Scope::Computer, cx);
            v.keep_filter_focus(window, cx);
            v.run_global(cx);
        });
    });
    let mounts = std::slice::from_ref(&f.mount);
    for (root, name) in [
        (&f.a, "needle.txt"),
        (&f.b, "needle.txt"),
        (&f.b, "needle-new.txt"),
    ] {
        if name == "needle.txt" {
            f.apply(cx, std::slice::from_ref(root), mounts);
        } else {
            rename_while_monitor_paused(&f, &fs, cx);
        }
        let expected = root.path.join(name);
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            if view.read_with(cx, |v, _| {
                v.search.results.as_ref().is_some_and(|r| {
                    r.hits.len() == 1 && Path::new(r.hits[0].rel.as_ref()) == expected
                })
            }) {
                break;
            }
            assert!(
                Instant::now() < until,
                "Explorer did not refresh its displayed hits"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    f.apply(cx, &[], mounts);
    cx.run_until_parked();
    assert!(view.read_with(cx, |v, _| {
        v.search.results.as_ref().is_none_or(|r| r.hits.is_empty())
    }));
}

#[gpui::test]
fn unexpected_listing_failure_reaches_a_terminal_state(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let f = Fixture::new(cx, Arc::clone(&fs) as Arc<dyn Fs>);
    fs.insert_dir(&f.a.path, vec![]);
    fs.crash(&f.a.path);
    let mounts = std::slice::from_ref(&f.mount);
    f.apply(cx, std::slice::from_ref(&f.a), mounts);
    f.wait(cx, |g| g.external.state(&f.a.path) == Some(State::Failed));
    assert!(hits().is_empty());
    f.apply(cx, &[], mounts);
}

#[gpui::test]
fn periodic_check_revokes_same_path_replacement_without_mount_event(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let f = Fixture::new(cx, Arc::clone(&fs) as Arc<dyn Fs>);
    fs.insert_dir(&f.a.path, vec![]);
    add_visible_file(&fs, &f.a.path, "needle.txt", 1);
    let mounts = std::slice::from_ref(&f.mount);
    f.apply(cx, std::slice::from_ref(&f.a), mounts);
    f.wait(cx, |g| g.external.services().count() == 1);
    let prior = search_published("needle", 30, &AtomicBool::new(false)).unwrap();
    std::fs::rename(&f.a.path, f.home.join("old")).unwrap();
    std::fs::create_dir(&f.a.path).unwrap();
    f.wait(cx, |g| g.external.state(&f.a.path) == Some(State::Changed));
    assert!(!still_published(prior.revision));
    assert!(hits().is_empty());
    assert_eq!(fs.read_dir_calls(), 1);
}

#[gpui::test]
fn failed_rebuild_revokes_the_previous_snapshot(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let f = Fixture::new(cx, Arc::clone(&fs) as Arc<dyn Fs>);
    fs.insert_dir(&f.a.path, vec![]);
    add_visible_file(&fs, &f.a.path, "needle.txt", 1);
    let mounts = std::slice::from_ref(&f.mount);
    f.apply(cx, std::slice::from_ref(&f.a), mounts);
    f.wait(cx, |g| g.external.services().count() == 1);
    assert_eq!(hits().len(), 1);
    fs.crash(&f.a.path);
    f.global.update(cx, GlobalSearch::rebuild);
    f.wait(cx, |g| g.external.state(&f.a.path) == Some(State::Failed));
    assert!(hits().is_empty());
}

#[gpui::test]
fn uncertain_events_revoke_only_the_affected_scope_before_rewalking(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let f = Fixture::new(cx, Arc::clone(&fs) as Arc<dyn Fs>);
    for root in [&f.a, &f.b] {
        fs.insert_dir(&root.path, vec![]);
        add_visible_file(&fs, &root.path, "needle.txt", 1);
    }
    let mounts = std::slice::from_ref(&f.mount);
    f.apply(cx, &[f.a.clone(), f.b.clone()], mounts);
    f.wait(cx, |g| g.external.services().count() == 2);
    let prior = search_published("needle", 30, &AtomicBool::new(false)).unwrap();
    fs.hang(&f.a.path);
    fs.emit(&f.a.path, &arke_core::fs::WatchEvent::Rescan);
    f.wait(cx, |g| g.external.services().count() == 1);
    assert!(!still_published(prior.revision));
    assert_eq!(hits(), [f.b.path.join("needle.txt")]);
    fs.release_all();
    f.wait(cx, |g| g.external.services().count() == 2);
    assert_eq!(hits().len(), 2);
    let prior = search_published("needle", 30, &AtomicBool::new(false)).unwrap();
    std::fs::write(f.a.path.join(".noindex"), []).unwrap();
    fs.emit_changed(&f.a.path, &[".noindex"]);
    f.wait(cx, |g| {
        !still_published(prior.revision) && g.external.services().count() == 2
    });
    assert_eq!(hits(), [f.b.path.join("needle.txt")]);
    assert_eq!(fs.read_dir_calls(), 3);
    f.apply(cx, &[], mounts);
}

struct BlockingWatch {
    fs: Arc<FakeFs>,
    entered: flume::Sender<()>,
    release: flume::Receiver<()>,
}

struct BlockDrop(flume::Sender<()>, flume::Receiver<()>);

impl Drop for BlockDrop {
    fn drop(&mut self) {
        let _ = self.0.send(());
        let _ = self.1.recv_timeout(Duration::from_secs(15));
    }
}

impl Fs for BlockingWatch {
    fn read_dir(&self, path: &Path) -> io::Result<arke_core::fs::DirIter> {
        self.fs.read_dir(path)
    }

    fn stat(&self, path: &Path) -> io::Result<arke_core::Entry> {
        self.fs.stat(path)
    }

    fn watch(&self, _: &Path, _: arke_core::fs::WatchCallback) -> io::Result<Box<dyn Send>> {
        Ok(Box::new(BlockDrop(
            self.entered.clone(),
            self.release.clone(),
        )))
    }

    fn read(&self, _: &Path, _: u64) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn read_head(&self, _: &Path, _: u64) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[gpui::test]
fn replacement_is_revoked_before_watcher_teardown_finishes(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let (entered, dropping) = flume::bounded(1);
    let (resume, release) = flume::bounded(1);
    let f = Fixture::new(
        cx,
        Arc::new(BlockingWatch {
            fs: Arc::clone(&fs),
            entered,
            release,
        }),
    );
    fs.insert_dir(&f.a.path, vec![]);
    add_visible_file(&fs, &f.a.path, "needle.txt", 1);
    f.apply(
        cx,
        std::slice::from_ref(&f.a),
        std::slice::from_ref(&f.mount),
    );
    f.wait(cx, |g| g.external.services().count() == 1);
    let prior = search_published("needle", 30, &AtomicBool::new(false)).unwrap();
    let retained = f
        .global
        .read_with(cx, |g, _| Arc::clone(g.external.services().next().unwrap()));
    std::fs::rename(&f.a.path, f.home.join("old")).unwrap();
    std::fs::create_dir(&f.a.path).unwrap();
    dropping.recv_timeout(Duration::from_secs(8)).unwrap();
    cx.run_until_parked();
    assert!(!still_published(prior.revision));
    assert!(hits().is_empty());
    assert!(
        retained
            .search(
                "needle",
                arke_core::index_query::Clock::default(),
                10,
                false
            )
            .is_empty()
    );
    resume.send(()).unwrap();
}

/// Hold the real monitor across both notifications so it cannot see Building.
fn rename_while_monitor_paused(f: &Fixture, fs: &FakeFs, cx: &TestAppContext) {
    let (sample, service, path) = f.global.read_with(cx, |g, _| {
        let slot = &g.external.slots[0];
        (
            Arc::clone(&slot.sample),
            slot.service.clone().unwrap(),
            slot.root.path.clone(),
        )
    });
    let pause = sample.lock();
    let (status, generation) = service.snapshot_status();
    fs.remove(&path, "needle.txt");
    add_visible_file(fs, &path, "needle-new.txt", 1);
    service.rebuild();
    let until = Instant::now() + Duration::from_secs(5);
    while service.snapshot_status().1 == generation || service.status().scanning.is_some() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(service.status(), status);
    drop(pause);
}

#[gpui::test]
fn coalesced_same_size_snapshot_advances_published_revision(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let f = Fixture::new(cx, Arc::clone(&fs) as Arc<dyn Fs>);
    fs.insert_dir(&f.a.path, vec![]);
    add_visible_file(&fs, &f.a.path, "needle.txt", 1);
    f.apply(
        cx,
        std::slice::from_ref(&f.a),
        std::slice::from_ref(&f.mount),
    );
    f.wait(cx, |g| g.external.services().count() == 1);
    let prior = search_published("needle", 30, &AtomicBool::new(false)).unwrap();
    rename_while_monitor_paused(&f, &fs, cx);
    f.wait(cx, |_| !still_published(prior.revision));
    assert_eq!(hits(), [f.a.path.join("needle-new.txt")]);
}

#[gpui::test]
fn partial_and_offline_coverage_never_promises_a_pending_index(cx: &mut TestAppContext) {
    use rust_i18n::t;
    let fs = FakeFs::new();
    let f = Fixture::with_home(
        cx,
        Arc::clone(&fs) as Arc<dyn Fs>,
        vec![arke_core::Entry::new(
            "needle-home.txt",
            arke_core::EntryKind::File,
            1,
            None,
            0,
        )],
    );
    let denied = f.a.path.join("blocked");
    std::fs::create_dir(&denied).unwrap();
    fs.insert_dir(&denied, vec![]);
    fs.fail(&denied, io::ErrorKind::PermissionDenied);
    add_visible_file(&fs, &f.a.path, "needle.txt", 1);
    fs.insert_dir("/fixture", vec![]);
    let (ws, cx) = crate::tests::setup_workspace(cx, Arc::clone(&fs), "/fixture");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    cx.run_until_parked();
    cx.dispatch_action(crate::explorer::FocusFilter);
    for offline in [false, true] {
        let mounts = if offline {
            &[][..]
        } else {
            std::slice::from_ref(&f.mount)
        };
        f.apply(cx, std::slice::from_ref(&f.a), mounts);
        f.wait(cx, |g| {
            if offline {
                g.external.state(&f.a.path) == Some(State::Offline)
            } else {
                matches!(g.external.state(&f.a.path), Some(State::Ready(s)) if s.partial)
            }
        });
        let count = f.global.read_with(cx, |g, _| g.total_count().unwrap());
        for query in ["needle", "missing"] {
            cx.update(|window, cx| {
                view.update(cx, |v, cx| {
                    v.query = query.to_owned();
                    v.set_scope(crate::explorer::scope::Scope::Computer, cx);
                    v.keep_filter_focus(window, cx);
                    v.run_global(cx);
                });
            });
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                cx.run_until_parked();
                if view.read_with(cx, |v, _| {
                    v.search.results.as_ref().is_some_and(|r| {
                        !r.searching
                            && r.hits.len()
                                == usize::from(query == "needle") * if offline { 1 } else { 2 }
                    })
                }) {
                    break;
                }
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(5));
            }
            view.read_with(cx, |v, cx| {
                let parts = v.info_parts(cx);
                assert!(!v.shows_building_state(cx), "{parts:?}");
                assert!(
                    !parts.contains(&t!("scope.results_incomplete").into_owned()),
                    "{parts:?}"
                );
                assert!(
                    parts.iter().any(|p| p
                        .contains(t!("macos.settings.external_partial").as_ref())
                        && p.contains(t!("search.index_ready", count = count).as_ref())),
                    "{parts:?}"
                );
            });
        }
        if !offline {
            fs.stop_failing(&denied);
            f.global
                .read_with(cx, |g, _| g.external.services().next().unwrap().rebuild());
            f.wait(
                cx,
                |g| matches!(g.external.state(&f.a.path), Some(State::Ready(s)) if !s.partial),
            );
        }
    }
}

pub(crate) struct MenuFixture {
    _temp: tempfile::TempDir,
    pub(crate) path: PathBuf,
}

impl MenuFixture {
    pub(crate) fn new(cx: &mut TestAppContext) -> Self {
        let temp = tempfile::Builder::new()
            .prefix("owned-search-")
            .tempdir()
            .unwrap();
        let base = temp.path().canonicalize().unwrap();
        let path = base.join("Selected");
        std::fs::create_dir(&path).unwrap();
        let root = Root::select(&path, &crate::paths::home_dir().unwrap(), &[]).unwrap();
        let mut volume = mounted_volume(&path).unwrap();
        volume.info.mount_point = base;
        MENU_MOUNTS.set(Some(MountSnapshot::fixture(vec![volume])));
        cx.update(|cx| {
            SettingsStore::global(cx).update(cx, |store, cx| {
                store.update(
                    |s| {
                        s.global_search = false;
                        s.search_external_roots = vec![root];
                    },
                    cx,
                );
            });
            GlobalSearch::init(
                FakeFs::new(),
                Arc::new(crate::platform::SystemShell),
                Roots::Fixed(Vec::new()),
                None,
                cx,
            );
        });
        Self { _temp: temp, path }
    }

    pub(crate) fn replace_after_removal(&self, cx: &mut TestAppContext) {
        cx.update(|cx| {
            SettingsStore::global(cx).update(cx, |store, cx| {
                store.update(|s| s.search_external_roots.clear(), cx);
            });
            let settings = &SettingsStore::global(cx).read(cx).settings;
            assert_eq!(
                network_search_state(settings, &[], &self.path),
                Some(SearchIntent::Add)
            );
        });
        std::fs::rename(&self.path, self.path.with_file_name("Old")).unwrap();
        std::fs::create_dir(&self.path).unwrap();
    }

    pub(crate) fn assert_no_opt_in(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings = &SettingsStore::global(cx).read(cx).settings;
            assert!(settings.search_external_roots.is_empty());
            assert!(!settings.global_search);
            assert!(!GlobalSearch::global(cx).unwrap().read(cx).external.pending);
        });
    }
}

impl Drop for MenuFixture {
    fn drop(&mut self) {
        MENU_MOUNTS.set(None);
    }
}

#[test]
fn stale_external_policy_revokes_before_marker_stat_watch_and_event_checks() {
    for race in ["listing", "stat", "watch", "event"] {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let home = base.join("home");
        let folder = base.join("selected");
        let child = folder.join("pending");
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(child.join(".noindex"), []).unwrap();
        let root = Root::select(&folder, &home, &[]).unwrap();
        let mount = mounted_volume(&folder).unwrap();
        let fs = FakeFs::new();
        fs.insert_dir(&folder, vec![]);
        let (updates, received) = flume::unbounded();
        let (wake, _) = flume::bounded(1);
        let changes = Arc::new(Changes {
            sample: Arc::default(),
            updates: parking_lot::Mutex::new(Some(updates.downgrade())),
            wake,
        });
        let scope = scope::Scope::new(
            Arc::clone(&fs) as Arc<dyn Fs>,
            root,
            mount.clone(),
            arke_core::fs::macos::MediaFolders::for_home(&home).unwrap(),
            std::slice::from_ref(&mount),
            Arc::default(),
            changes,
        );
        let _watch =
            (race == "event").then(|| scope.watch(&folder, Box::new(|_| unreachable!())).unwrap());
        scope::MARKER_READS.set(0);
        std::os::unix::fs::symlink(&child, home.join("Music")).unwrap();
        match race {
            "listing" => {
                let result = scope.read_dir(&child);
                assert_eq!(scope::MARKER_READS.get(), 0);
                assert!(result.is_err());
                assert!(scope.partial());
            }
            "stat" => assert!(scope.stat(&folder).is_err()),
            "watch" => assert!(scope.watch(&folder, Box::new(|_| unreachable!())).is_err()),
            _ => fs.emit_changed(&folder, &["pending/.hidden"]),
        }
        assert!(matches!(
            received.try_recv().unwrap().state,
            State::Building(_)
        ));
    }
}

#[gpui::test]
fn external_scope_readiness_and_removal_notify_open_searches(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    let f = Fixture::new(cx, Arc::clone(&fs) as Arc<dyn Fs>);
    fs.insert_dir(&f.a.path, vec![]);
    add_visible_file(&fs, &f.a.path, "needle.txt", 1);

    let notified = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&notified);
    let searches = f.global.read_with(cx, |g, _| Arc::clone(g.searches()));
    let handle = searches.open(move || {
        count.fetch_add(1, Ordering::AcqRel);
    });
    handle.begin("needle", arke_core::index_query::Clock::default());

    let before = notified.load(Ordering::Acquire);
    f.apply(
        cx,
        std::slice::from_ref(&f.a),
        std::slice::from_ref(&f.mount),
    );
    f.wait(cx, |g| g.external.services().count() == 1);
    assert!(
        notified.load(Ordering::Acquire) > before,
        "readying an external scope must wake live whole-PC searches"
    );

    // Re-arm the open search as a rerun would, then remove the scope.
    handle.begin("needle", arke_core::index_query::Clock::default());
    let after_ready = notified.load(Ordering::Acquire);
    f.apply(cx, &[], std::slice::from_ref(&f.mount));
    assert!(
        notified.load(Ordering::Acquire) > after_ready,
        "removing an external scope must wake live whole-PC searches"
    );
}
