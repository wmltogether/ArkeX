// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of recording changes from folder watches and the journal.

use std::collections::HashSet;

use super::*;
use crate::fs::WatchEvent;

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires delivery from the native macOS event stream"]
fn macos_index_service_follows_native_renames() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let initial = root.join("original-record.txt");
    let renamed = root.join("updated-record.txt");
    std::fs::write(&initial, b"fixture").unwrap();
    let opts = IndexOptions {
        roots: vec![root],
        refresh_after: Duration::from_hours(24),
        ..opts(None)
    };
    let service = IndexService::start(Arc::new(crate::fs::RealFs), opts, || {});
    wait("native index built", || ready(&service));
    assert_eq!(
        found(&service, "original-record"),
        [initial.to_str().unwrap()]
    );

    std::fs::rename(&initial, &renamed).unwrap();
    wait("rename incorporated by the native watcher", || {
        found(&service, "updated-record") == [renamed.to_str().unwrap()]
            && found(&service, "original-record").is_empty()
    });

    std::fs::remove_file(&renamed).unwrap();
    wait("removal incorporated by the native watcher", || {
        found(&service, "updated-record").is_empty()
    });
}

#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn builds_in_background_then_follows_changes() {
    let fs = FakeFs::new();
    let me = Path::new(r"C:\Users\me");
    fs.insert_dir(
        me,
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts(None), || {});
    wait("index built", || ready(&svc));
    assert_eq!(found(&svc, "report"), [r"C:\Users\me\report.docx"]);

    // Created: watch event -> background stat -> searchable.
    fs.add_file(me, "new-report.md", 1);
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![me.join("new-report.md")]),
    );
    wait("new file appears", || found(&svc, "new-report").len() == 1);

    // Deleted: no longer found.
    fs.remove(me, "report.docx");
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![me.join("report.docx")]),
    );
    wait("deleted file gone", || {
        !found(&svc, "report")
            .iter()
            .any(|p| p.ends_with("report.docx"))
    });

    // Changes inside the recycle bin are ignored.
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![PathBuf::from(r"C:\$Recycle.Bin\S-1\$R1.docx")]),
    );
    std::thread::sleep(Duration::from_millis(50));
    assert!(found(&svc, "$R1").is_empty());
}

/// Without the journal, what the watcher saw while Arke ran is saved with the index: a file
/// added then is found after a restart that loads the saved index as is (fresh enough, no
/// walk), whether a periodic checkpoint or the one at quit (`save_changes`) has it.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn watched_changes_are_found_after_a_restart() {
    let (dir, cache, _tmp) = temp_cache("watched");
    let me = Path::new(r"C:\Users\me");
    let fs = FakeFs::new();
    fs.insert_dir(
        me,
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let fresh = || IndexOptions {
        refresh_after: Duration::from_hours(24),
        ..opts(Some(cache.clone()))
    };
    let add = |name: &str| {
        fs.add_file(me, name, 1);
        fs.emit(Path::new(r"C:\"), &WatchEvent::Changed(vec![me.join(name)]));
    };
    {
        let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, fresh(), || {});
        wait("index built", || ready(&svc));
        add("new-report.md");
        wait("new file appears", || found(&svc, "new-report").len() == 1);
        wait("periodic checkpoint", || svc.checkpoint_is_current());
        assert!(dir.join("index.delta").exists());
        // Just before quitting: the periodic one would wait, the one at quit doesn't.
        add("late-note.txt");
        wait("late file appears", || found(&svc, "late-note").len() == 1);
        // Skipped while the stat of a change is still being applied: asked again then.
        wait("saved at quit", || {
            svc.save_changes();
            svc.checkpoint_is_current()
        });
    }
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, fresh(), || {});
    wait("loaded", || ready(&svc));
    assert_eq!(svc.last_rebuild(), None, "the saved index, as is, no walk");
    assert_eq!(found(&svc, "new-report"), [r"C:\Users\me\new-report.md"]);
    assert_eq!(found(&svc, "late-note"), [r"C:\Users\me\late-note.txt"]);
    assert_eq!(found(&svc, "report.docx"), [r"C:\Users\me\report.docx"]);
}

/// Temporary files made and deleted since the build leave no removal records behind; a file
/// the index has stays gone, and a new folder removed with what it held leaves nothing in
/// search.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn removals_of_what_the_index_never_had_are_dropped() {
    let fs = FakeFs::new();
    let me = Path::new(r"C:\Users\me");
    fs.insert_dir(
        me,
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts(None), || {});
    wait("index built", || ready(&svc));
    // Items of the delta taken out again (made and deleted since the build).
    let removed = || svc.shared.delta.read().as_ref().map_or(0, |d| d.dead_len());
    let emit = |paths: Vec<PathBuf>| fs.emit(Path::new(r"C:\"), &WatchEvent::Changed(paths));

    // A folder made after the build, with a file in it, then removed: its record stays, so the
    // file inside isn't found.
    let made = me.join("made");
    fs.add_entry(me, Entry::new("made", EntryKind::Dir, 0, None, 0));
    fs.insert_dir(
        &made,
        vec![Entry::new("inside.txt", EntryKind::File, 1, None, 0)],
    );
    emit(vec![made.clone(), made.join("inside.txt")]);
    wait("inside found", || found(&svc, "inside").len() == 1);
    fs.remove(me, "made");
    fs.remove_dir(&made);
    emit(vec![made]);
    wait("the removed folder's file gone", || {
        found(&svc, "inside").is_empty()
    });
    // The indexed file is deleted too.
    fs.remove(me, "report.docx");
    emit(vec![me.join("report.docx")]);
    wait("the indexed file gone", || found(&svc, "report").is_empty());

    // Temporary files: made, seen, deleted.
    for i in 0..6 {
        let name = format!("~tmp{i}.tmp");
        fs.add_file(me, &name, 1);
        emit(vec![me.join(&name)]);
        wait("seen", || found(&svc, &format!("~tmp{i}")).len() == 1);
        fs.remove(me, &name);
        emit(vec![me.join(&name)]);
        wait("gone", || found(&svc, &format!("~tmp{i}")).is_empty());
    }
    wait("the temporary ones forgotten", || removed() <= 2);
    assert!(
        found(&svc, "report").is_empty(),
        "the indexed file stays gone"
    );
    assert!(
        found(&svc, "inside").is_empty(),
        "nothing of the removed folder"
    );
    assert!(found(&svc, "~tmp").is_empty());
}

/// #310: renamed to change only the case, reported under the old spelling (which Windows
/// still finds). Search shows the name it has now, once.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_case_only_rename_is_found_under_its_new_name() {
    let fs = FakeFs::new();
    let me = Path::new(r"C:\Users\me");
    fs.insert_dir(
        me,
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts(None), || {});
    wait("index built", || ready(&svc));
    fs.remove(me, "report.docx");
    fs.add_file(me, "Report.docx", 1);
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![me.join("report.docx")]),
    );
    wait("the new spelling", || {
        found(&svc, "report") == [r"C:\Users\me\Report.docx"]
    });
}

/// A folder replaced by a new one at the same path (`rm -rf build && mkdir build`, or an
/// updater moving a new `app` in place of the old one): the journal reports the folder itself,
/// but not the old contents, whose records name a parent that no longer exists. None of the
/// old contents may come back, after catching up or live.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_replaced_at_the_same_path_leaves_nothing_behind() {
    let (_, cache, _tmp) = temp_cache("replaced");
    let me = Path::new(r"C:\Users\me");
    let build = me.join("build");
    let app = me.join("app");
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);
    let fs = FakeFs::new();
    fs.insert_dir(
        &build,
        vec![
            file("old-report.txt"),
            Entry::new("sub", EntryKind::Dir, 0, None, 0),
        ],
    );
    fs.insert_dir(build.join("sub"), vec![file("old-nested-report.txt")]);
    fs.insert_dir(&app, vec![file("old-app-report.txt")]);
    let journal = FakeJournal::new(5);
    {
        let svc = IndexService::start(
            Arc::clone(&fs) as Arc<dyn Fs>,
            journal_opts(&cache, &journal),
            || {},
        );
        wait("first build", || ready(&svc));
        wait("journal caught up", || svc.status().live);
        assert_eq!(found(&svc, "report").len(), 3);
    }
    // While Arke is closed: `build` is deleted and made again, `app` is swapped for a new
    // folder moved in under the same name.
    fs.remove_dir(&build);
    journal.push(&build, false);
    fs.insert_dir(&build, vec![file("new-report.txt")]);
    journal.push(&build, false);
    journal.push(build.join("new-report.txt"), false);
    fs.remove_dir(&app);
    fs.insert_dir(&app, vec![file("new-app-report.txt")]);
    journal.push(&app, true);

    let svc = IndexService::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    wait("offline changes replayed", || {
        let f = found(&svc, "report");
        f.iter().any(|p| p.ends_with("new-report.txt"))
            && f.iter().any(|p| p.ends_with("new-app-report.txt"))
    });
    // Give any leftover a chance to show (the drain runs after a short settle).
    std::thread::sleep(Duration::from_millis(400));
    let mut f = found(&svc, "report");
    f.sort();
    assert_eq!(
        f,
        [
            app.join("new-app-report.txt").display().to_string(),
            build.join("new-report.txt").display().to_string(),
        ],
        "the old contents are gone after catching up"
    );

    // While running: replaced once more.
    fs.remove_dir(&build);
    journal.push(&build, false);
    fs.insert_dir(&build, vec![file("third-report.txt")]);
    journal.push(&build, false);
    journal.push(build.join("third-report.txt"), false);
    wait("live replacement", || {
        found(&svc, "report")
            .iter()
            .any(|p| p.ends_with("third-report.txt"))
    });
    std::thread::sleep(Duration::from_millis(400));
    assert!(
        !found(&svc, "report")
            .iter()
            .any(|p| p.ends_with(r"build\new-report.txt")),
        "the previous contents are gone live too"
    );
    drop(svc);
}

/// Lost watch events soon after a rebuild schedule one for later instead of being ignored
/// (until the next daily refresh, changes they hid stayed missing).
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn lost_watch_events_soon_after_a_rebuild_are_caught_up_later() {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\a",
        vec![Entry::new("report.docx", EntryKind::File, 1, None, 0)],
    );
    let mut o = opts(None);
    o.refresh_after = Duration::from_hours(24);
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, o, || {});
    wait("first build", || ready(&svc));
    // A change the watcher missed, then its overflow, right after the build.
    fs.add_file(Path::new(r"C:\a"), "missed-report.txt", 1);
    fs.emit(Path::new(r"C:\"), &WatchEvent::Rescan);
    wait("caught up once the gap is up", || {
        found(&svc, "missed-report").len() == 1
    });
    assert_eq!(svc.last_rebuild(), Some(Rebuild::WatchOverflow));
}

/// #884: a folder reported changed over and over (a program adding to it every few seconds) is
/// listed again to find what left it at most once per wait, not on every change; what left is
/// still found once the wait is over.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_changing_all_the_time_is_listed_once_per_wait() {
    let me = Path::new(r"C:\Users\me");
    let big = me.join("big");
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);
    let fs = FakeFs::new();
    fs.insert_dir(me, vec![Entry::new("big", EntryKind::Dir, 0, None, 0)]);
    fs.insert_dir(&big, vec![file("alpha.txt"), file("beta.txt")]);
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, opts(None), || {});
    wait("index built", || ready(&svc));
    let folder_changed = || fs.emit(Path::new(r"C:\"), &WatchEvent::Changed(vec![big.clone()]));

    // Gone without a record of its own: found by listing the folder.
    fs.remove(&big, "beta.txt");
    folder_changed();
    wait("beta gone", || found(&svc, "beta").is_empty());

    // Listed a moment ago (as a folder of a million entries would make it wait): more changes
    // come, and none lists it before its turn.
    svc.shared
        .relist_after
        .lock()
        .insert(big.clone(), Instant::now() + Duration::from_secs(1));
    let calls = fs.read_dir_calls();
    fs.remove(&big, "alpha.txt");
    for _ in 0..5 {
        folder_changed();
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(fs.read_dir_calls(), calls, "not listed before its turn");
    assert_eq!(found(&svc, "alpha").len(), 1, "not yet");
    wait("alpha gone once its turn came", || {
        found(&svc, "alpha").is_empty()
    });
    assert_eq!(
        fs.read_dir_calls() - calls,
        1,
        "listed once for all the changes"
    );
}

/// Opt-in subtree discovery reconciles a newly visible directory from a plain top-dir event,
/// restores after hide/unhide (tombstone -> visible), handles same-name replacement, respects
/// exclusions/build dirs and avoids recursing into unchanged existing subdirectories.
#[test]
fn opt_in_watch_discovers_newly_visible_subtrees_and_respects_skips() {
    let fake = FakeFs::new();
    let root = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/fake" });
    let me = root.join("Users").join("me");
    let existing = me.join("existing");
    let existing_sub = existing.join("deep");
    let revealed = me.join("revealed");
    let excluded = revealed.join("secret");
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);

    fake.insert_dir(&existing_sub, vec![file("keep-deep.txt")]);
    fake.insert_dir(&existing, vec![file("keep.txt")]);

    let fs: Arc<dyn Fs> = Arc::new(PartialReadFs::new(Arc::clone(&fake), true));
    let o = IndexOptions {
        roots: vec![root.clone()],
        excluded: vec![excluded.clone()],
        skip_build_dirs: true,
        refresh_after: Duration::from_hours(24),
        ..opts(None)
    };
    let svc = IndexService::start(fs, o, || {});
    wait("index built", || ready(&svc));
    assert_eq!(
        found(&svc, "keep-deep"),
        [existing_sub.join("keep-deep.txt").display().to_string()]
    );

    // Newly visible directory reported only as the top directory: descendants are discovered,
    // while excluded and build-dir contents stay out (the skipped dirs themselves stay findable).
    let revealed_sub = revealed.join("sub");
    fake.insert_dir(&revealed_sub, vec![file("nested-reveal.txt")]);
    fake.insert_dir(&excluded, vec![file("secret-inside.txt")]);
    fake.insert_dir(revealed.join("node_modules"), vec![file("pkg-inside.js")]);
    fake.emit(&root, &WatchEvent::Changed(vec![revealed.clone()]));
    wait("nested revealed file found", || {
        found(&svc, "nested-reveal")
            == [revealed_sub.join("nested-reveal.txt").display().to_string()]
    });
    assert!(found(&svc, "secret-inside").is_empty());
    assert!(found(&svc, "pkg-inside").is_empty());
    assert_eq!(found(&svc, "secret"), [excluded.display().to_string()]);

    // Ordinary write in an already-known directory does not recurse into existing unchanged subdirs.
    let calls_before = fake.read_dir_calls();
    fake.add_file(&existing, "ordinary.txt", 1);
    fake.emit(
        &root,
        &WatchEvent::Changed(vec![existing.clone(), existing.join("ordinary.txt")]),
    );
    wait("ordinary file found and changed directory relisted", || {
        found(&svc, "ordinary") == [existing.join("ordinary.txt").display().to_string()]
            && fake.read_dir_calls() > calls_before
    });
    // Drain finishes after forget_what_is_gone; wait for drain to go idle before asserting count.
    wait("drain finished", || {
        !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        fake.read_dir_calls() - calls_before,
        1,
        "only the changed directory itself is listed, not existing unchanged subdirs"
    );

    // Hide (tombstone) suppresses descendants; unhide (tombstone -> visible) reconciles changes
    // made while hidden.
    fake.remove_dir(&revealed);
    fake.emit(&root, &WatchEvent::Changed(vec![revealed.clone()]));
    wait("hidden descendants suppressed", || {
        found(&svc, "nested-reveal").is_empty()
    });
    fake.insert_dir(&revealed_sub, vec![file("after-unhide.txt")]);
    fake.emit(&root, &WatchEvent::Changed(vec![revealed]));
    wait("unhidden descendants reconciled", || {
        found(&svc, "after-unhide") == [revealed_sub.join("after-unhide.txt").display().to_string()]
            && found(&svc, "nested-reveal").is_empty()
    });

    // Same-name replacement within one settle batch (no intermediate tombstone drain): old child
    // is dropped and newly revealed child/subdir are discovered.
    fake.remove_dir(&existing);
    let existing_fresh = existing.join("fresh");
    fake.insert_dir(&existing_fresh, vec![file("swapped-nested.txt")]);
    fake.emit(&root, &WatchEvent::Changed(vec![existing]));
    wait("same-name replacement converged", || {
        found(&svc, "swapped-nested")
            == [existing_fresh
                .join("swapped-nested.txt")
                .display()
                .to_string()]
            && found(&svc, "keep.txt").is_empty()
            && found(&svc, "keep-deep").is_empty()
    });
}

/// Without opt-in, a plain watched directory event keeps existing behavior (no subtree walk).
#[test]
fn default_watch_does_not_walk_unannounced_subtrees() {
    let fs = FakeFs::new();
    let root = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/fake" });
    let me = root.join("Users").join("me");
    fs.insert_dir(
        &me,
        vec![Entry::new("initial.txt", EntryKind::File, 1, None, 0)],
    );
    let o = IndexOptions {
        roots: vec![root.clone()],
        ..opts(None)
    };
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, o, || {});
    wait("index built", || ready(&svc));

    let added = me.join("added");
    fs.insert_dir(
        &added,
        vec![Entry::new("unannounced.txt", EntryKind::File, 1, None, 0)],
    );
    fs.emit(&root, &WatchEvent::Changed(vec![added.clone()]));
    wait("directory itself indexed", || {
        found(&svc, "added") == [added.display().to_string()]
    });
    assert!(found(&svc, "unannounced").is_empty());
}

/// Opt-in subtree discovery reuses the bounded `MOVED_IN_MAX` limit and falls back to a rebuild
/// when a newly visible directory holds too many items.
#[test]
fn opt_in_watch_large_newly_visible_dir_falls_back_to_rebuild() {
    let fake = FakeFs::new();
    let root = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/fake" });
    let me = root.join("Users").join("me");
    fake.insert_dir(
        &me,
        vec![Entry::new("initial.txt", EntryKind::File, 1, None, 0)],
    );
    let fs: Arc<dyn Fs> = Arc::new(PartialReadFs::new(Arc::clone(&fake), true));
    let o = IndexOptions {
        roots: vec![root.clone()],
        refresh_after: Duration::from_hours(24),
        ..opts(None)
    };
    let svc = IndexService::start(fs, o, || {});
    wait("index built", || ready(&svc));

    let bulk = me.join("bulk");
    fake.insert_many(&bulk, MOVED_IN_MAX + 2);
    fake.emit(&root, &WatchEvent::Changed(vec![bulk]));
    wait("large newly visible dir triggered rebuild", || {
        svc.last_rebuild() == Some(Rebuild::LargeMoveIn(MOVED_IN_MAX))
            && ready(&svc)
            && found(&svc, "file_000011").len() == 1
    });
}

/// Wraps `FakeFs` with configurable subtree discovery and injectable `read_dir` open/entry errors
/// for selected directories.
struct PartialReadFs {
    inner: Arc<FakeFs>,
    discover_subtrees: bool,
    omit_with_err: Mutex<HashMap<PathBuf, HashSet<String>>>,
    fail_open: Mutex<HashSet<PathBuf>>,
    read_dir_attempts: AtomicUsize,
}

impl PartialReadFs {
    fn new(inner: Arc<FakeFs>, discover_subtrees: bool) -> Self {
        Self {
            inner,
            discover_subtrees,
            omit_with_err: Mutex::new(HashMap::new()),
            fail_open: Mutex::new(HashSet::new()),
            read_dir_attempts: AtomicUsize::new(0),
        }
    }

    fn inject_partial_error(&self, dir: &Path, omitted_name: &str) {
        self.omit_with_err
            .lock()
            .entry(dir.to_path_buf())
            .or_default()
            .insert(omitted_name.to_owned());
    }

    fn clear_partial_error(&self, dir: &Path) {
        self.omit_with_err.lock().remove(dir);
    }

    fn inject_open_error(&self, dir: &Path) {
        self.fail_open.lock().insert(dir.to_path_buf());
    }

    fn clear_open_error(&self, dir: &Path) {
        self.fail_open.lock().remove(dir);
    }

    fn read_dir_attempts(&self) -> usize {
        self.read_dir_attempts.load(Ordering::SeqCst)
    }
}

impl Fs for PartialReadFs {
    fn read_dir(&self, path: &Path) -> std::io::Result<crate::fs::DirIter> {
        self.read_dir_attempts.fetch_add(1, Ordering::SeqCst);
        if self.fail_open.lock().contains(path) {
            return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        }
        let omitted = self.omit_with_err.lock().get(path).cloned();
        let iter = self.inner.read_dir(path)?;
        let Some(omitted) = omitted else {
            return Ok(iter);
        };
        Ok(Box::new(iter.map(move |item| match item {
            Ok(entry) if omitted.contains(&*entry.name) => {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            }
            other => other,
        })))
    }

    fn stat(&self, path: &Path) -> std::io::Result<Entry> {
        self.inner.stat(path)
    }

    fn listed_name(&self, path: &Path) -> Option<String> {
        self.inner.listed_name(path)
    }

    fn watch(
        &self,
        path: &Path,
        on_event: crate::fs::WatchCallback,
    ) -> std::io::Result<Box<dyn Send>> {
        self.inner.watch(path, on_event)
    }

    fn watch_tree(
        &self,
        path: &Path,
        on_event: crate::fs::WatchCallback,
    ) -> std::io::Result<Box<dyn Send>> {
        self.inner.watch_tree(path, on_event)
    }

    fn watch_discovers_subtrees(&self) -> bool {
        self.discover_subtrees
    }

    fn read(&self, path: &Path, max_len: u64) -> std::io::Result<Vec<u8>> {
        self.inner.read(path, max_len)
    }

    fn read_head(&self, path: &Path, len: u64) -> std::io::Result<Vec<u8>> {
        self.inner.read_head(path, len)
    }
}

/// An incomplete `read_dir` iterator (yielding an `Err` item) must not tombstone existing entries
/// absent from that partial listing — neither on a direct changed-folder relist nor during
/// opt-in `record_tree` discovery — while still discovering readable siblings.
#[test]
fn opt_in_watch_partial_read_dir_preserves_existing_entries() {
    let fake = FakeFs::new();
    let root = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/fake" });
    let me = root.join("Users").join("me");
    let direct_dir = me.join("direct");
    let tomb_dir = me.join("tomb");
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);

    fake.insert_dir(&direct_dir, vec![file("payload-oracle.txt")]);
    fake.insert_dir(&tomb_dir, vec![file("tomb-oracle.txt")]);

    let partial = Arc::new(PartialReadFs::new(Arc::clone(&fake), true));
    let o = IndexOptions {
        roots: vec![root.clone()],
        refresh_after: Duration::from_hours(24),
        ..opts(None)
    };
    let svc = IndexService::start(Arc::clone(&partial) as Arc<dyn Fs>, o, || {});
    wait("index built", || ready(&svc));
    assert_eq!(
        found(&svc, "payload-oracle"),
        [direct_dir.join("payload-oracle.txt").display().to_string()]
    );
    assert_eq!(
        found(&svc, "tomb-oracle"),
        [tomb_dir.join("tomb-oracle.txt").display().to_string()]
    );

    // 1. Direct changed-folder relist yields Err for `payload-oracle.txt` while a new sibling is
    //    readable: the new sibling is discovered and `payload-oracle.txt` is NOT tombstoned.
    fake.add_file(&direct_dir, "readable-sibling.txt", 1);
    partial.inject_partial_error(&direct_dir, "payload-oracle.txt");
    fake.emit(&root, &WatchEvent::Changed(vec![direct_dir.clone()]));
    wait("readable sibling discovered on direct relist", || {
        found(&svc, "readable-sibling")
            == [direct_dir
                .join("readable-sibling.txt")
                .display()
                .to_string()]
            && !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        found(&svc, "payload-oracle"),
        [direct_dir.join("payload-oracle.txt").display().to_string()],
        "partial direct relist must not tombstone omitted existing entry"
    );

    // Once the listing is complete and the file is genuinely deleted, pruning works normally.
    partial.clear_partial_error(&direct_dir);
    fake.remove(&direct_dir, "payload-oracle.txt");
    fake.emit(&root, &WatchEvent::Changed(vec![direct_dir]));
    wait("complete direct relist prunes removed entry", || {
        found(&svc, "payload-oracle").is_empty()
    });

    // 2. Coarse `record_tree` on an existing directory: an incomplete `read_dir` on `tomb_dir`
    //    records readable siblings without pruning `tomb-oracle.txt`.
    fake.add_file(&tomb_dir, "tomb-sibling.txt", 1);
    partial.inject_partial_error(&tomb_dir, "tomb-oracle.txt");
    fake.emit(&root, &WatchEvent::Changed(vec![tomb_dir.clone()]));
    wait("record_tree discovers readable sibling", || {
        found(&svc, "tomb-sibling") == [tomb_dir.join("tomb-sibling.txt").display().to_string()]
            && !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        found(&svc, "tomb-oracle"),
        [tomb_dir.join("tomb-oracle.txt").display().to_string()],
        "partial record_tree listing must not tombstone omitted existing entry"
    );
}

/// Without subtree discovery, a partial or failed `read_dir` must not prune unseen baseline or
/// overlay children while confirmed change events still apply; a subsequent complete relist prunes
/// actual absences.
#[test]
fn non_discovering_partial_read_dir_preserves_unseen_entries_until_complete_relist() {
    let fake = FakeFs::new();
    let root = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/fake" });
    let dir = root.join("Users").join("me").join("folder");
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);

    fake.insert_dir(
        &dir,
        vec![
            file("baseline-kept.txt"),
            file("baseline-gone.txt"),
            file("confirmed-gone.txt"),
        ],
    );
    let partial = Arc::new(PartialReadFs::new(Arc::clone(&fake), false));
    let o = IndexOptions {
        roots: vec![root.clone()],
        refresh_after: Duration::from_hours(24),
        ..opts(None)
    };
    let svc = IndexService::start(Arc::clone(&partial) as Arc<dyn Fs>, o, || {});
    wait("index built", || ready(&svc));

    // Record overlay children before testing partial relist pruning.
    fake.add_file(&dir, "overlay-kept.txt", 1);
    fake.add_file(&dir, "overlay-gone.txt", 1);
    fake.emit(
        &root,
        &WatchEvent::Changed(vec![
            dir.join("overlay-kept.txt"),
            dir.join("overlay-gone.txt"),
        ]),
    );
    wait("overlay entries indexed", || {
        found(&svc, "overlay-kept") == [dir.join("overlay-kept.txt").display().to_string()]
            && found(&svc, "overlay-gone") == [dir.join("overlay-gone.txt").display().to_string()]
            && !svc.shared.draining.load(Ordering::Acquire)
    });

    // Partial iterator error: confirmed deletion applies, unseen baseline & overlay children stay.
    partial.inject_partial_error(&dir, "baseline-kept.txt");
    partial.inject_partial_error(&dir, "overlay-kept.txt");
    fake.remove(&dir, "baseline-gone.txt");
    fake.remove(&dir, "overlay-gone.txt");
    fake.remove(&dir, "confirmed-gone.txt");
    let attempts = partial.read_dir_attempts();
    fake.emit(
        &root,
        &WatchEvent::Changed(vec![dir.clone(), dir.join("confirmed-gone.txt")]),
    );
    wait("partial relist drained", || {
        found(&svc, "confirmed-gone").is_empty()
            && partial.read_dir_attempts() > attempts
            && !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        found(&svc, "baseline-kept"),
        [dir.join("baseline-kept.txt").display().to_string()]
    );
    assert_eq!(
        found(&svc, "baseline-gone"),
        [dir.join("baseline-gone.txt").display().to_string()]
    );
    assert_eq!(
        found(&svc, "overlay-kept"),
        [dir.join("overlay-kept.txt").display().to_string()]
    );
    assert_eq!(
        found(&svc, "overlay-gone"),
        [dir.join("overlay-gone.txt").display().to_string()]
    );

    // Open error on `read_dir` also preserves all unseen children.
    partial.clear_partial_error(&dir);
    partial.inject_open_error(&dir);
    let attempts = partial.read_dir_attempts();
    fake.emit(&root, &WatchEvent::Changed(vec![dir.clone()]));
    wait("open-error relist drained", || {
        partial.read_dir_attempts() > attempts && !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        found(&svc, "baseline-gone"),
        [dir.join("baseline-gone.txt").display().to_string()]
    );
    assert_eq!(
        found(&svc, "overlay-gone"),
        [dir.join("overlay-gone.txt").display().to_string()]
    );

    // Subsequent complete relist prunes actual baseline and overlay absences while keeping present ones.
    partial.clear_open_error(&dir);
    fake.emit(&root, &WatchEvent::Changed(vec![dir.clone()]));
    wait("complete relist prunes absences", || {
        found(&svc, "baseline-gone").is_empty()
            && found(&svc, "overlay-gone").is_empty()
            && !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        found(&svc, "baseline-kept"),
        [dir.join("baseline-kept.txt").display().to_string()]
    );
    assert_eq!(
        found(&svc, "overlay-kept"),
        [dir.join("overlay-kept.txt").display().to_string()]
    );
}

/// Move-in (`record_tree` with `respect_skips == false`) must not cache an incomplete listing in
/// `listed` or prune unseen entries when `read_dir` yields an entry error; a subsequent complete
/// relist prunes actual absences.
#[test]
fn moved_in_partial_read_dir_preserves_unseen_entries_until_complete_relist() {
    let fake = FakeFs::new();
    let root = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/fake" });
    let dir = root.join("Users").join("me").join("moved");
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);

    fake.insert_dir(&dir, vec![file("moved-kept.txt"), file("moved-gone.txt")]);
    let partial = Arc::new(PartialReadFs::new(Arc::clone(&fake), false));
    let o = IndexOptions {
        roots: vec![root.clone()],
        refresh_after: Duration::from_hours(24),
        ..opts(None)
    };
    let svc = IndexService::start(Arc::clone(&partial) as Arc<dyn Fs>, o, || {});
    wait("index built", || ready(&svc));

    // Partial move-in listing records readable siblings without caching partial names or pruning.
    fake.add_file(&dir, "moved-readable.txt", 1);
    fake.remove(&dir, "moved-gone.txt");
    partial.inject_partial_error(&dir, "moved-kept.txt");
    let attempts = partial.read_dir_attempts();
    svc.shared.enqueue([(dir.clone(), true)].into_iter());
    wait("partial move-in drained", || {
        found(&svc, "moved-readable") == [dir.join("moved-readable.txt").display().to_string()]
            && partial.read_dir_attempts() >= attempts + 2
            && !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        found(&svc, "moved-kept"),
        [dir.join("moved-kept.txt").display().to_string()]
    );
    assert_eq!(
        found(&svc, "moved-gone"),
        [dir.join("moved-gone.txt").display().to_string()]
    );

    // A move-in whose folder can't be opened also prunes nothing.
    partial.inject_open_error(&dir);
    let attempts = partial.read_dir_attempts();
    svc.shared.enqueue([(dir.clone(), true)].into_iter());
    wait("open-error move-in drained", || {
        partial.read_dir_attempts() >= attempts + 2 && !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        found(&svc, "moved-gone"),
        [dir.join("moved-gone.txt").display().to_string()]
    );

    // Subsequent complete relist prunes the genuinely removed entry while keeping present ones.
    partial.clear_open_error(&dir);
    partial.clear_partial_error(&dir);
    fake.emit(&root, &WatchEvent::Changed(vec![dir.clone()]));
    wait("complete relist prunes moved-gone", || {
        found(&svc, "moved-gone").is_empty() && !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        found(&svc, "moved-kept"),
        [dir.join("moved-kept.txt").display().to_string()]
    );
    assert_eq!(
        found(&svc, "moved-readable"),
        [dir.join("moved-readable.txt").display().to_string()]
    );
}

/// Coalesced same-name nested directory replacement: when an opt-in watcher reports only an outer
/// directory whose nested directory names survived while their contents changed, old nested hits
/// are pruned, current nested hits are indexed, exclusions/build dirs are preserved, and
/// unrelated sibling subtrees are not walked.
#[test]
fn opt_in_watch_coalesced_same_name_nested_replacement_reconciles_subtree() {
    let fake = FakeFs::new();
    let root = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/fake" });
    let me = root.join("Users").join("me");
    let outer = me.join("outer");
    let sub = outer.join("sub");
    let deeper = sub.join("deeper");
    let vanished = sub.join("vanished");
    let excluded = outer.join("secret");
    let build_dir = outer.join("node_modules");
    let sibling = me.join("sibling");
    let sibling_sub = sibling.join("stay");
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);

    fake.insert_dir(&deeper, vec![file("old-deep-item.txt")]);
    fake.insert_dir(&vanished, vec![file("old-vanished-item.txt")]);
    fake.insert_dir(&sub, vec![file("old-nested-item.txt")]);
    fake.insert_dir(&excluded, vec![file("secret-old-item.txt")]);
    fake.insert_dir(&build_dir, vec![file("pkg-old-item.js")]);
    fake.insert_dir(&outer, vec![file("keep-outer-item.txt")]);
    fake.insert_dir(&sibling_sub, vec![file("sibling-item.txt")]);

    let fs: Arc<dyn Fs> = Arc::new(PartialReadFs::new(Arc::clone(&fake), true));
    let o = IndexOptions {
        roots: vec![root.clone()],
        excluded: vec![excluded.clone()],
        skip_build_dirs: true,
        refresh_after: Duration::from_hours(24),
        ..opts(None)
    };
    let svc = IndexService::start(fs, o, || {});
    wait("index built", || ready(&svc));

    // Add a live overlay entry under `sub` so pruning covers both base-indexed and overlay hits.
    fake.add_file(&sub, "overlay-old-item.txt", 1);
    fake.emit(
        &root,
        &WatchEvent::Changed(vec![sub.join("overlay-old-item.txt")]),
    );
    wait("overlay nested entry indexed", || {
        found(&svc, "overlay-old-item") == [sub.join("overlay-old-item.txt").display().to_string()]
            && !svc.shared.draining.load(Ordering::Acquire)
    });

    let mut initial_hits = found(&svc, "item");
    initial_hits.sort();
    let mut expected_initial = vec![
        deeper.join("old-deep-item.txt").display().to_string(),
        outer.join("keep-outer-item.txt").display().to_string(),
        sibling_sub.join("sibling-item.txt").display().to_string(),
        sub.join("old-nested-item.txt").display().to_string(),
        sub.join("overlay-old-item.txt").display().to_string(),
        vanished.join("old-vanished-item.txt").display().to_string(),
    ];
    expected_initial.sort();
    assert_eq!(initial_hits, expected_initial);

    // Replace `outer` with a new tree reusing the exact nested directory names `sub` and `deeper`
    // while changing their contents; emit only the coalesced outer directory event.
    fake.remove_dir(&outer);
    fake.insert_dir(&deeper, vec![file("new-deep-item.txt")]);
    fake.insert_dir(&sub, vec![file("new-nested-item.txt")]);
    fake.insert_dir(&excluded, vec![file("secret-new-item.txt")]);
    fake.insert_dir(&build_dir, vec![file("pkg-new-item.js")]);
    fake.insert_dir(&outer, vec![file("keep-outer-item.txt")]);

    let calls_before = fake.read_dir_calls();
    fake.emit(&root, &WatchEvent::Changed(vec![outer.clone()]));
    wait("coalesced outer replacement converged", || {
        found(&svc, "new-nested-item") == [sub.join("new-nested-item.txt").display().to_string()]
            && found(&svc, "new-deep-item")
                == [deeper.join("new-deep-item.txt").display().to_string()]
            && found(&svc, "old-nested-item").is_empty()
            && found(&svc, "overlay-old-item").is_empty()
            && found(&svc, "old-deep-item").is_empty()
            && found(&svc, "old-vanished-item").is_empty()
            && !svc.shared.draining.load(Ordering::Acquire)
    });

    let mut final_hits = found(&svc, "item");
    final_hits.sort();
    let mut expected_final = vec![
        deeper.join("new-deep-item.txt").display().to_string(),
        outer.join("keep-outer-item.txt").display().to_string(),
        sibling_sub.join("sibling-item.txt").display().to_string(),
        sub.join("new-nested-item.txt").display().to_string(),
    ];
    expected_final.sort();
    assert_eq!(final_hits, expected_final);
    assert!(found(&svc, "secret-new-item").is_empty());
    assert!(found(&svc, "pkg-new-item").is_empty());
    assert_eq!(
        fake.read_dir_calls() - calls_before,
        3,
        "only outer, sub, and deeper are listed (not excluded, build_dir, or sibling trees)"
    );

    // A bare event on an indexed root itself must stay bounded to listing only the root, not
    // walking the entire root tree.
    let calls_before_root = fake.read_dir_calls();
    fake.emit(&root, &WatchEvent::Changed(vec![root.clone()]));
    wait("root bare event relisted", || {
        fake.read_dir_calls() > calls_before_root && !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        fake.read_dir_calls() - calls_before_root,
        1,
        "bare root event lists only the root itself, not existing subdirectories"
    );
}

/// A pending synthetic `ShallowRetry` on a nested directory in the same drain batch must not
/// downgrade an actual coalesced `Changed(outer)` event to shallow; deep same-name replacements
/// still converge without double-listing the nested directory.
#[test]
fn opt_in_watch_coalesced_outer_replacement_ignores_pending_shallow_retry() {
    let fake = FakeFs::new();
    let root = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/fake" });
    let outer = root.join("Users").join("me").join("outer");
    let sub = outer.join("sub");
    let deeper = sub.join("deeper");
    let excluded = outer.join("secret");
    let build_dir = outer.join("node_modules");
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);

    fake.insert_dir(&deeper, vec![file("old-deep-item.txt")]);
    fake.insert_dir(&sub, vec![file("old-nested-item.txt")]);
    fake.insert_dir(&excluded, vec![file("secret-old-item.txt")]);
    fake.insert_dir(&build_dir, vec![file("pkg-old-item.js")]);
    fake.insert_dir(&outer, vec![file("keep-outer-item.txt")]);

    let fs: Arc<dyn Fs> = Arc::new(PartialReadFs::new(Arc::clone(&fake), true));
    let o = IndexOptions {
        roots: vec![root.clone()],
        excluded: vec![excluded.clone()],
        skip_build_dirs: true,
        refresh_after: Duration::from_hours(24),
        ..opts(None)
    };
    let svc = IndexService::start(fs, o, || {});
    wait("index built", || ready(&svc));

    fake.remove_dir(&outer);
    fake.insert_dir(&deeper, vec![file("retry-deep-item.txt")]);
    fake.insert_dir(&sub, vec![file("retry-nested-item.txt")]);
    fake.insert_dir(&excluded, vec![file("secret-retry-item.txt")]);
    fake.insert_dir(&build_dir, vec![file("pkg-retry-item.js")]);
    fake.insert_dir(&outer, vec![file("keep-outer-item.txt")]);

    let calls_before_retry = fake.read_dir_calls();
    svc.shared
        .pending
        .lock()
        .push(crate::index_service::changes::Queued::Path(
            sub.clone(),
            PendingKind::ShallowRetry,
        ));
    fake.emit(&root, &WatchEvent::Changed(vec![outer]));
    wait(
        "coalesced outer replacement converged despite pending shallow retry on sub",
        || {
            found(&svc, "retry-nested-item")
                == [sub.join("retry-nested-item.txt").display().to_string()]
                && found(&svc, "retry-deep-item")
                    == [deeper.join("retry-deep-item.txt").display().to_string()]
                && found(&svc, "old-nested-item").is_empty()
                && found(&svc, "old-deep-item").is_empty()
                && !svc.shared.draining.load(Ordering::Acquire)
        },
    );
    assert!(found(&svc, "secret-retry-item").is_empty());
    assert!(found(&svc, "pkg-retry-item").is_empty());
    assert_eq!(
        fake.read_dir_calls() - calls_before_retry,
        3,
        "outer, sub, and deeper are each listed once even with sub's synthetic ShallowRetry queued"
    );
}

/// An incomplete or unreadable nested directory listing during a coalesced outer directory
/// replacement must preserve last-known nested hits while recording readable siblings, and a
/// subsequent complete listing must prune genuine absences.
#[test]
fn opt_in_watch_coalesced_replacement_preserves_hits_on_partial_nested_listing() {
    let fake = FakeFs::new();
    let root = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/fake" });
    let outer = root.join("Users").join("me").join("outer");
    let sub = outer.join("sub");
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);

    fake.insert_dir(&sub, vec![file("keep-nested.txt"), file("gone-nested.txt")]);
    fake.insert_dir(&outer, vec![file("outer-keep.txt")]);

    let partial = Arc::new(PartialReadFs::new(Arc::clone(&fake), true));
    let o = IndexOptions {
        roots: vec![root.clone()],
        refresh_after: Duration::from_hours(24),
        ..opts(None)
    };
    let svc = IndexService::start(Arc::clone(&partial) as Arc<dyn Fs>, o, || {});
    wait("index built", || ready(&svc));

    // Replace `outer` reusing `sub`, with a per-entry read error omitting `keep-nested.txt` and
    // removing `gone-nested.txt`: readable new sibling is indexed while existing nested hits stay.
    fake.remove_dir(&outer);
    fake.insert_dir(
        &sub,
        vec![file("keep-nested.txt"), file("readable-new-nested.txt")],
    );
    fake.insert_dir(&outer, vec![file("outer-keep.txt")]);
    partial.inject_partial_error(&sub, "keep-nested.txt");

    let attempts = partial.read_dir_attempts();
    fake.emit(&root, &WatchEvent::Changed(vec![outer.clone()]));
    wait("partial nested listing drained", || {
        found(&svc, "readable-new-nested")
            == [sub.join("readable-new-nested.txt").display().to_string()]
            && partial.read_dir_attempts() >= attempts + 2
            && !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        found(&svc, "keep-nested"),
        [sub.join("keep-nested.txt").display().to_string()],
        "partial nested listing must preserve omitted existing hit"
    );
    assert_eq!(
        found(&svc, "gone-nested"),
        [sub.join("gone-nested.txt").display().to_string()],
        "partial nested listing must not prune unseen nested hits"
    );

    // An open error on the nested directory also preserves last-known hits.
    partial.clear_partial_error(&sub);
    partial.inject_open_error(&sub);
    let attempts = partial.read_dir_attempts();
    fake.emit(&root, &WatchEvent::Changed(vec![outer.clone()]));
    wait("nested open-error relist drained", || {
        partial.read_dir_attempts() >= attempts + 2 && !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        found(&svc, "keep-nested"),
        [sub.join("keep-nested.txt").display().to_string()]
    );
    assert_eq!(
        found(&svc, "gone-nested"),
        [sub.join("gone-nested.txt").display().to_string()]
    );

    // Once the nested directory lists cleanly, genuine absences are pruned.
    partial.clear_open_error(&sub);
    fake.emit(&root, &WatchEvent::Changed(vec![outer]));
    wait("complete nested listing prunes gone-nested", || {
        found(&svc, "gone-nested").is_empty() && !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        found(&svc, "keep-nested"),
        [sub.join("keep-nested.txt").display().to_string()]
    );
    assert_eq!(
        found(&svc, "readable-new-nested"),
        [sub.join("readable-new-nested.txt").display().to_string()]
    );
}

/// A coalesced replacement of an already-known directory whose subtree exceeds `MOVED_IN_MAX`
/// stays bounded and falls back to `Rebuild::LargeMoveIn`.
#[test]
fn opt_in_watch_large_coalesced_replacement_falls_back_to_rebuild() {
    let fake = FakeFs::new();
    let root = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/fake" });
    let outer = root.join("Users").join("me").join("outer");
    let sub = outer.join("sub");
    fake.insert_dir(
        &sub,
        vec![Entry::new("old-nested.txt", EntryKind::File, 1, None, 0)],
    );

    let fs: Arc<dyn Fs> = Arc::new(PartialReadFs::new(Arc::clone(&fake), true));
    let o = IndexOptions {
        roots: vec![root.clone()],
        refresh_after: Duration::from_hours(24),
        ..opts(None)
    };
    let svc = IndexService::start(fs, o, || {});
    wait("index built", || ready(&svc));
    assert_eq!(
        found(&svc, "old-nested"),
        [sub.join("old-nested.txt").display().to_string()]
    );

    fake.remove_dir(&outer);
    fake.insert_many(&sub, MOVED_IN_MAX + 2);
    fake.emit(&root, &WatchEvent::Changed(vec![outer]));
    wait("large coalesced replacement triggered rebuild", || {
        svc.last_rebuild() == Some(Rebuild::LargeMoveIn(MOVED_IN_MAX))
            && ready(&svc)
            && found(&svc, "old-nested").is_empty()
            && found(&svc, "file_000011").len() == 1
    });
}

/// A shallow directory+leaf relist deferred by `relist_after` must stay shallow when retried by
/// `hand_back_relists` (listing only the affected directory, not unrelated descendant subtrees),
/// while a deferred coarse directory walk must stay coarse on retry.
#[test]
fn opt_in_watch_deferred_shallow_relist_stays_shallow_on_retry() {
    let fake = FakeFs::new();
    let root = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/fake" });
    let outer = root.join("Users").join("me").join("outer");
    let sub = outer.join("sub");
    let deeper = sub.join("deeper");
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);

    fake.insert_dir(&deeper, vec![file("deep-keep.txt")]);
    fake.insert_dir(&sub, vec![file("nested-keep.txt")]);
    fake.insert_dir(&outer, vec![file("outer-keep.txt"), file("outer-gone.txt")]);

    let fs: Arc<dyn Fs> = Arc::new(PartialReadFs::new(Arc::clone(&fake), true));
    let o = IndexOptions {
        roots: vec![root.clone()],
        refresh_after: Duration::from_hours(24),
        ..opts(None)
    };
    let svc = IndexService::start(fs, o, || {});
    wait("index built", || ready(&svc));

    // Put `outer` in cooldown, then deliver an ordinary directory+leaf event: the initial drain
    // indexes the leaf and defers the shallow relist; when the timer retries `outer`, only
    // `outer` itself is listed (never `sub` or `deeper`).
    svc.shared
        .relist_after
        .lock()
        .insert(outer.clone(), Instant::now() + Duration::from_millis(120));
    let calls_before = fake.read_dir_calls();
    fake.remove(&outer, "outer-gone.txt");
    fake.add_file(&outer, "ordinary-leaf.txt", 1);
    fake.emit(
        &root,
        &WatchEvent::Changed(vec![outer.clone(), outer.join("ordinary-leaf.txt")]),
    );
    wait("leaf indexed while relist is deferred", || {
        found(&svc, "ordinary-leaf") == [outer.join("ordinary-leaf.txt").display().to_string()]
            && !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        fake.read_dir_calls(),
        calls_before,
        "deferred shallow relist must wait for cooldown"
    );
    assert_eq!(
        found(&svc, "outer-gone").len(),
        1,
        "deferred shallow relist has not run yet"
    );

    wait("deferred shallow relist ran on timer retry", || {
        found(&svc, "outer-gone").is_empty() && !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        fake.read_dir_calls() - calls_before,
        1,
        "deferred shallow retry must list only outer, not unrelated descendant subtrees"
    );
    assert_eq!(
        found(&svc, "nested-keep"),
        [sub.join("nested-keep.txt").display().to_string()]
    );
    assert_eq!(
        found(&svc, "deep-keep"),
        [deeper.join("deep-keep.txt").display().to_string()]
    );

    // Conversely, a coalesced outer-only event deferred by cooldown preserves coarse retry intent
    // (even if a direct child event arrives in the same retry batch) and reconciles nested hits.
    svc.shared
        .relist_after
        .lock()
        .insert(outer.clone(), Instant::now() + Duration::from_millis(120));
    let calls_before_coarse = fake.read_dir_calls();
    fake.remove_dir(&outer);
    fake.insert_dir(&deeper, vec![file("deep-swapped.txt")]);
    fake.insert_dir(&sub, vec![file("nested-swapped.txt")]);
    fake.insert_dir(&outer, vec![file("outer-keep.txt")]);
    fake.emit(&root, &WatchEvent::Changed(vec![outer]));
    wait("deferred coarse event drained without listing yet", || {
        !svc.shared.draining.load(Ordering::Acquire)
    });
    assert_eq!(
        fake.read_dir_calls(),
        calls_before_coarse,
        "deferred coarse walk must wait for cooldown"
    );

    wait(
        "deferred coarse retry reconciled nested replacement",
        || {
            found(&svc, "nested-swapped") == [sub.join("nested-swapped.txt").display().to_string()]
                && found(&svc, "deep-swapped")
                    == [deeper.join("deep-swapped.txt").display().to_string()]
                && found(&svc, "nested-keep").is_empty()
                && found(&svc, "deep-keep").is_empty()
                && !svc.shared.draining.load(Ordering::Acquire)
        },
    );
}

/// Multiple disjoint isolated known-directory events in one drained batch share a batch-level
/// `MOVED_IN_MAX` budget: once combined walks exceed the budget, a rebuild is requested once,
/// unfinished and remaining subtrees are not immediately shallow-relisted, and the rebuild
/// converges all affected subtrees.
#[test]
fn opt_in_watch_coalesced_batch_budget_caps_combined_walks_and_rebuilds() {
    let fake = FakeFs::new();
    let root = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/fake" });
    let me = root.join("Users").join("me");
    let outer_a = me.join("outer-a");
    let outer_b = me.join("outer-b");
    let outer_c = me.join("outer-c");
    let sub_a = outer_a.join("sub");
    let sub_b = outer_b.join("sub");
    let sub_c = outer_c.join("sub");
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);

    fake.insert_dir(&sub_a, vec![file("old-a.txt")]);
    fake.insert_dir(&sub_b, vec![file("old-b.txt")]);
    fake.insert_dir(&sub_c, vec![file("old-c.txt")]);

    let allow_build = Arc::new(AtomicBool::new(true));
    let can_build = Arc::clone(&allow_build);
    let fs: Arc<dyn Fs> = Arc::new(PartialReadFs::new(Arc::clone(&fake), true));
    let o = IndexOptions {
        roots: vec![root.clone()],
        refresh_after: Duration::from_hours(24),
        can_build: Arc::new(move || can_build.load(Ordering::Acquire)),
        ..opts(None)
    };
    let svc = IndexService::start(fs, o, || {});
    wait("index built", || ready(&svc));

    // Pause rebuild execution so we can observe the drain batch's exact read_dir work and
    // deferred rebuild request before the rebuild runs.
    allow_build.store(false, Ordering::Release);

    // Each subtree individually has 6 entries (1 subdir + 5 files <= MOVED_IN_MAX = 10),
    // while `outer_a` + `outer_b` combined exceed `MOVED_IN_MAX` (12 > 10).
    let five_files = |prefix: &str| {
        (0..5)
            .map(|i| file(&format!("{prefix}-new-{i}.txt")))
            .collect::<Vec<_>>()
    };
    fake.remove_dir(&outer_a);
    fake.insert_dir(&sub_a, five_files("batcha"));
    fake.remove_dir(&outer_b);
    fake.insert_dir(&sub_b, five_files("batchb"));
    fake.remove_dir(&outer_c);
    fake.insert_dir(&sub_c, vec![file("batchc-new-0.txt")]);

    let calls_before = fake.read_dir_calls();
    fake.emit(&root, &WatchEvent::Changed(vec![outer_a, outer_b, outer_c]));
    wait(
        "combined-budget drain finished and deferred rebuild",
        || svc.status().waiting && !svc.shared.draining.load(Ordering::Acquire),
    );
    assert_eq!(
        *svc.shared.deferred_reason.lock(),
        Some(Rebuild::LargeMoveIn(MOVED_IN_MAX))
    );
    assert_eq!(
        fake.read_dir_calls() - calls_before,
        4,
        "only outer-a, outer-a/sub, outer-b, and outer-b/sub are read; unfinished outer-b/sub and remaining outer-c are not shallow-relisted"
    );

    // Resume builds: the queued rebuild converges all three subtrees cleanly.
    allow_build.store(true, Ordering::Release);
    wait("rebuild converged all subtrees", || {
        svc.last_rebuild() == Some(Rebuild::LargeMoveIn(MOVED_IN_MAX))
            && ready(&svc)
            && !svc.status().waiting
            && found(&svc, "old-a").is_empty()
            && found(&svc, "old-b").is_empty()
            && found(&svc, "old-c").is_empty()
            && found(&svc, "batcha-new-4").len() == 1
            && found(&svc, "batchb-new-4").len() == 1
            && found(&svc, "batchc-new-0").len() == 1
    });
}

/// Linux's tree watch running out of inotify watches: the status says so and the index isn't
/// current, but nothing is rebuilt for it (a walk would only watch as much again), the folders
/// still watched keep working, and the next walk watches again and clears it.
#[test]
#[cfg_attr(windows, ignore = "written with Unix paths")]
fn a_partial_watch_is_shown_and_not_rebuilt_for() {
    let root = Path::new("/data");
    let fs = FakeFs::new();
    fs.insert_dir(
        root,
        vec![Entry::new("plan.txt", EntryKind::File, 1, None, 0)],
    );
    let o = IndexOptions {
        roots: vec![root.to_path_buf()],
        refresh_after: Duration::from_hours(24),
        ..opts(None)
    };
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, o, || {});
    wait("index built", || ready(&svc));
    assert!(!svc.status().partial);

    fs.emit(root, &WatchEvent::Partial);
    wait("shown", || svc.status().partial);
    fs.add_file(root, "new-plan.txt", 1);
    fs.emit(root, &WatchEvent::Changed(vec![root.join("new-plan.txt")]));
    wait("a watched change still arrives", || {
        found(&svc, "new-plan").len() == 1
    });
    assert_eq!(svc.last_rebuild(), Some(Rebuild::NoIndex), "not rebuilt");

    svc.rebuild();
    wait("watched again by the walk", || {
        !svc.status().partial && svc.last_rebuild() == Some(Rebuild::Requested)
    });
}

/// #2009, #2007: a change inside a folder the build doesn't go into is dropped before it is
/// stat'ed, by the same rules the build went by: a hidden system folder, and with "skip build
/// folders" a `bin` beside a `.csproj`. Nothing of them is recorded or counted, and a batch of
/// nothing but such changes starts no thread (#2006).
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn changes_inside_folders_the_build_skips_are_dropped() {
    let fs = FakeFs::new();
    let hidden_system = 0x2 | 0x4;
    let proj = Path::new(r"C:\proj");
    fs.insert_dir(
        r"C:\",
        vec![
            Entry::new("$Extend", EntryKind::Dir, 0, None, hidden_system),
            Entry::new("proj", EntryKind::Dir, 0, None, 0),
        ],
    );
    fs.insert_dir(
        r"C:\$Extend",
        vec![Entry::new(
            "$Deleted",
            EntryKind::Dir,
            0,
            None,
            hidden_system,
        )],
    );
    fs.insert_dir(
        proj,
        vec![
            Entry::new("app.csproj", EntryKind::File, 1, None, 0),
            Entry::new("bin", EntryKind::Dir, 0, None, 0),
        ],
    );
    fs.insert_dir(
        proj.join("bin"),
        vec![Entry::new("app.dll", EntryKind::File, 1, None, 0)],
    );
    let o = IndexOptions {
        skip_build_dirs: true,
        ..opts(None)
    };
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, o, || {});
    wait("index built", || ready(&svc));
    assert!(found(&svc, "app.dll").is_empty(), "the build skipped bin");

    // Inside a build folder: dropped as it comes, so nothing is queued and no thread starts.
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![proj.join(r"bin\new.dll")]),
    );
    assert!(!svc.shared.draining.load(Ordering::Acquire));
    assert!(svc.shared.pending.lock().is_empty());

    // Inside a hidden system folder: dropped before the stat. Then a change that is recorded,
    // to know the batch went through.
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![PathBuf::from(r"C:\$Extend\$Deleted\00000001")]),
    );
    fs.add_file(proj, "readme.txt", 1);
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![proj.join("readme.txt")]),
    );
    wait("the recorded change found", || {
        found(&svc, "readme").len() == 1
    });
    assert_eq!(
        svc.shared.delta.read().as_ref().map(|d| d.len()),
        Some(1),
        "only the readme"
    );
    assert_eq!(svc.hot_folders(0, 10), [(proj.to_path_buf(), 1)]);
}
