// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of roots that can't be listed (#1499): the rest is indexed, and nothing rebuilds over and
//! over because of them.

use std::io;

use super::*;
use crate::fs::WatchEvent;
use crate::index::RootFailure;
use crate::index_service::left_out::retry_wait;

fn roots() -> [&'static Path; 2] {
    if cfg!(windows) {
        [Path::new(r"C:\"), Path::new(r"S:\")]
    } else {
        [Path::new("/work-drive"), Path::new("/logs-drive\narchive")]
    }
}

fn path_text(path: impl AsRef<Path>) -> String {
    path.as_ref().display().to_string()
}

/// A report on each of two independently available roots.
fn two_drives() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    let file = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);
    fs.insert_dir(roots()[0].join("work"), vec![file("report.txt")]);
    fs.insert_dir(roots()[1].join("logs"), vec![file("report-log.txt")]);
    fs
}

fn start(fs: &Arc<FakeFs>, cache: Option<&Path>) -> IndexService {
    let options = IndexOptions {
        roots: roots().into_iter().map(Path::to_path_buf).collect(),
        refresh_after: Duration::from_hours(1),
        ..opts(cache.map(Path::to_path_buf))
    };
    IndexService::start(Arc::clone(fs) as Arc<dyn Fs>, options, || {})
}

fn idle(svc: &IndexService) -> bool {
    !svc.shared.building.load(Ordering::Acquire)
}

/// A drive there is no permission to list: the other one is indexed and saved without it, the
/// next start takes that index as it is, and the drive is indexed once it can be read.
#[test]
fn a_drive_without_permission_is_left_out_and_the_rest_saved() {
    let (_, cache, _tmp) = temp_cache("denied");
    let s = roots()[1];
    let fs = two_drives();
    fs.fail(s, io::ErrorKind::PermissionDenied);
    {
        let svc = start(&fs, Some(&cache));
        wait("built without it", || ready(&svc));
        assert_eq!(
            found(&svc, "report"),
            [path_text(roots()[0].join("work").join("report.txt"))]
        );
        assert_eq!(svc.shared.root_failure(1), Some(RootFailure::Denied));
        assert!(
            svc.shared.watch_alive.load(Ordering::Acquire),
            "the other one is watched as usual"
        );
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(svc.rebuilds(), 1, "not tried again by itself");
    }
    {
        let svc = start(&fs, Some(&cache));
        wait("loaded", || ready(&svc));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(svc.rebuilds(), 0, "no rebuild because of it");
        assert_eq!(
            found(&svc, "report"),
            [path_text(roots()[0].join("work").join("report.txt"))]
        );

        fs.stop_failing(s);
        svc.drives_changed();
        // Both drives, a folder in each and a file in each. (No search meanwhile: one could hold
        // on to the old file, which goes as the new index comes in.)
        wait("indexed now", || svc.status().count == Some(6));
        assert_eq!(
            found(&svc, "report-log"),
            [path_text(roots()[1].join("logs").join("report-log.txt"))]
        );
        assert_eq!(svc.last_rebuild(), Some(Rebuild::RootReadable));
        assert_eq!(fs.watcher_count(s), 1, "and watched");
    }
    let svc = start(&fs, Some(&cache));
    wait("loaded with both", || ready(&svc));
    assert_eq!(found(&svc, "report").len(), 2);
    assert_eq!(svc.rebuilds(), 0);
}

/// A drive left out of the saved index that can be read at the next start is indexed then.
#[test]
fn a_drive_left_out_is_indexed_at_the_next_start() {
    let (_, cache, _tmp) = temp_cache("denied-start");
    let s = roots()[1];
    let fs = two_drives();
    fs.fail(s, io::ErrorKind::PermissionDenied);
    {
        let svc = start(&fs, Some(&cache));
        wait("built without it", || ready(&svc));
    }
    fs.stop_failing(s);
    let svc = start(&fs, Some(&cache));
    wait("indexed now", || found(&svc, "report-log").len() == 1);
    assert_eq!(svc.last_rebuild(), Some(Rebuild::RootReadable));
}

/// A drive that is away during a rebuild keeps what the index had of it, changes seen since that
/// walk included, also after a restart; once it is back it is indexed again by itself.
#[test]
fn a_drive_that_is_away_keeps_its_items() {
    let (_, cache, _tmp) = temp_cache("away");
    let (work, logs) = (roots()[0].join("work"), roots()[1].join("logs"));
    let s = roots()[1];
    let fs = two_drives();
    {
        let svc = start(&fs, Some(&cache));
        wait("built", || ready(&svc));
        fs.add_file(&logs, "second-log.txt", 1);
        fs.emit(s, &WatchEvent::Changed(vec![logs.join("second-log.txt")]));
        wait("change recorded", || found(&svc, "second-log").len() == 1);

        fs.fail(s, io::ErrorKind::NotConnected);
        fs.add_file(&work, "new-report.txt", 1);
        svc.rebuild();
        wait("the other drive is rebuilt", || {
            ready(&svc) && found(&svc, "new-report").len() == 1
        });
        assert_eq!(svc.shared.root_failure(1), Some(RootFailure::Away));
        assert_eq!(
            found(&svc, "report-log"),
            [path_text(roots()[1].join("logs").join("report-log.txt"))]
        );
        assert_eq!(
            found(&svc, "second-log"),
            [path_text(roots()[1].join("logs").join("second-log.txt"))]
        );
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(svc.rebuilds(), 2, "only looked at, not rebuilt");
        svc.save_changes();
    }
    let svc = start(&fs, Some(&cache));
    wait("loaded", || ready(&svc));
    assert_eq!(
        found(&svc, "report-log"),
        [path_text(roots()[1].join("logs").join("report-log.txt"))]
    );
    assert_eq!(
        found(&svc, "second-log"),
        [path_text(roots()[1].join("logs").join("second-log.txt"))]
    );
    assert_eq!(svc.rebuilds(), 0);

    fs.add_file(&logs, "third-log.txt", 1);
    fs.stop_failing(s);
    wait("back", || found(&svc, "third-log").len() == 1);
    assert_eq!(svc.last_rebuild(), Some(Rebuild::RootReadable));
}

#[test]
fn a_new_permission_denial_removes_the_previous_roots_items() {
    let fs = two_drives();
    let svc = start(&fs, None);
    wait("built with both roots", || ready(&svc));
    assert_eq!(found(&svc, "report").len(), 2);
    fs.fail(roots()[1], io::ErrorKind::PermissionDenied);
    svc.rebuild();
    wait("denied root removed", || {
        ready(&svc)
            && svc.shared.root_failure(1) == Some(RootFailure::Denied)
            && found(&svc, "report").len() == 1
    });
    assert_eq!(
        found(&svc, "report"),
        [path_text(roots()[0].join("work").join("report.txt"))]
    );
    fs.stop_failing(roots()[1]);
    svc.drives_changed();
    wait("permission restored", || {
        ready(&svc) && found(&svc, "report").len() == 2
    });
}

#[test]
fn a_single_denied_root_drops_old_results_and_waits_for_access() {
    let fs = two_drives();
    let options = IndexOptions {
        roots: vec![roots()[0].to_path_buf()],
        refresh_after: Duration::from_hours(1),
        ..opts(None)
    };
    let svc = IndexService::start(Arc::clone(&fs) as Arc<dyn Fs>, options, || {});
    wait("built one root", || ready(&svc));
    assert_eq!(found(&svc, "report").len(), 1);
    fs.fail(roots()[0], io::ErrorKind::PermissionDenied);
    svc.rebuild();
    wait("old denied items removed", || {
        ready(&svc)
            && svc.shared.root_failure(0) == Some(RootFailure::Denied)
            && found(&svc, "report").is_empty()
    });
    assert!(found(&svc, "report").is_empty());
    let rebuilt = svc.rebuilds();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(svc.rebuilds(), rebuilt);
    fs.stop_failing(roots()[0]);
    svc.drives_changed();
    wait("readable again", || {
        ready(&svc) && found(&svc, "report").len() == 1
    });
}

#[test]
fn all_failed_roots_keep_only_offline_results() {
    let fs = two_drives();
    let svc = start(&fs, None);
    wait("built both", || ready(&svc));
    fs.fail(roots()[0], io::ErrorKind::PermissionDenied);
    fs.fail(roots()[1], io::ErrorKind::NotConnected);
    svc.rebuild();
    wait("both failures classified", || {
        ready(&svc)
            && svc.shared.root_failure(0) == Some(RootFailure::Denied)
            && svc.shared.root_failure(1) == Some(RootFailure::Away)
            && found(&svc, "report").len() == 1
    });
    assert_eq!(
        found(&svc, "report"),
        [path_text(roots()[1].join("logs").join("report-log.txt"))]
    );
}

/// After a build that could list nothing, what asks for a rebuild by itself waits, longer after
/// each failure; one the user asks for doesn't.
#[test]
fn rebuilds_wait_after_one_that_failed() {
    let [c, s] = roots();
    let fs = two_drives();
    fs.fail(c, io::ErrorKind::NotConnected);
    fs.fail(s, io::ErrorKind::NotConnected);
    let svc = start(&fs, None);
    // The waits before: 50, 100, 200, 400 and 800 ms. The next one is 1.6 s.
    wait("failed a few times", || {
        svc.shared.left_out.lock().failures == 6 && idle(&svc)
    });
    let tried = svc.rebuilds();
    for i in 0..20 {
        let count = OVERLAY_MAX + i;
        svc.shared.request_build(Rebuild::OverlayFull(count));
        svc.shared.request_build(Rebuild::TooManyChanges(count));
        svc.shared.request_build(Rebuild::JournalGap);
    }
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(svc.rebuilds(), tried, "they wait");
    assert_eq!(svc.status().count, None, "no empty index in its place");
    svc.rebuild();
    wait("asked for", || svc.rebuilds() == tried + 1 && idle(&svc));

    fs.stop_failing(c);
    svc.drives_changed();
    wait("built", || ready(&svc));
    assert_eq!(
        found(&svc, "report"),
        [path_text(roots()[0].join("work").join("report.txt"))]
    );
}

#[test]
fn each_failure_doubles_the_wait_up_to_a_limit() {
    assert_eq!(retry_wait(1), ROOT_RETRY);
    assert_eq!(retry_wait(2), ROOT_RETRY * 2);
    assert_eq!(retry_wait(3), ROOT_RETRY * 4);
    assert_eq!(retry_wait(u32::MAX), ROOT_RETRY_MAX);
}

/// Only a missing permission leaves a drive out; anything else means it is away for now.
#[test]
fn only_access_denied_counts_as_denied() {
    let of = |kind: io::ErrorKind| RootFailure::of(&io::Error::from(kind));
    assert_eq!(of(io::ErrorKind::PermissionDenied), RootFailure::Denied);
    assert_eq!(of(io::ErrorKind::NotFound), RootFailure::Away);
    assert_eq!(of(io::ErrorKind::NotConnected), RootFailure::Away);
    #[cfg(unix)]
    {
        let code = |code| RootFailure::of(&io::Error::from_raw_os_error(code));
        assert_eq!(code(libc::EACCES), RootFailure::Denied);
        assert_eq!(code(libc::EPERM), RootFailure::Denied);
        assert_eq!(code(libc::EIO), RootFailure::Away);
    }
    #[cfg(windows)]
    {
        let code = |code: u32| RootFailure::of(&io::Error::from_raw_os_error(code.cast_signed()));
        // ERROR_ACCESS_DENIED, also as the HRESULT listings fail with.
        assert_eq!(code(5), RootFailure::Denied);
        assert_eq!(code(0x8007_0005), RootFailure::Denied);
        // ERROR_PATH_NOT_FOUND, ERROR_NOT_READY, ERROR_IO_DEVICE.
        assert_eq!(code(3), RootFailure::Away);
        assert_eq!(code(21), RootFailure::Away);
        assert_eq!(code(1117), RootFailure::Away);
    }
}

#[test]
fn a_denied_root_stays_empty_after_existing_watcher_events() {
    let fs = two_drives();
    let svc = start(&fs, None);
    wait("both roots indexed", || ready(&svc));
    let denied = roots()[0];
    let work = denied.join("work");
    fs.fail(denied, io::ErrorKind::PermissionDenied);
    svc.rebuild();
    wait("denied root removed", || {
        ready(&svc)
            && svc.shared.root_failure(0) == Some(RootFailure::Denied)
            && found(&svc, "report").len() == 1
    });
    assert_eq!(fs.watcher_count(denied), 1);
    fs.add_file(&work, "late-report.txt", 1);
    fs.emit(
        denied,
        &WatchEvent::Changed(vec![work.join("late-report.txt")]),
    );
    wait("watch event drained", || {
        svc.shared.pending.lock().is_empty() && !svc.shared.draining.load(Ordering::Acquire)
    });
    assert!(
        found(&svc, "late-report").is_empty(),
        "a denied root must not be repopulated by its old watcher"
    );
    fs.stop_failing(denied);
    svc.drives_changed();
    wait("root recovered", || {
        ready(&svc) && found(&svc, "late-report").len() == 1
    });
}

#[test]
fn a_stat_started_before_root_denial_cannot_restore_its_result() {
    struct LateStat {
        inner: Arc<FakeFs>,
        target: PathBuf,
        reached: flume::Sender<()>,
        resume: flume::Receiver<()>,
    }
    impl Fs for LateStat {
        fn read_dir(&self, path: &Path) -> io::Result<crate::fs::DirIter> {
            self.inner.read_dir(path)
        }
        fn stat(&self, path: &Path) -> io::Result<Entry> {
            let entry = self.inner.stat(path);
            if path == self.target {
                self.reached.send(()).unwrap();
                self.resume.recv().unwrap();
            }
            entry
        }
        fn watch(
            &self,
            path: &Path,
            callback: crate::fs::WatchCallback,
        ) -> io::Result<Box<dyn Send>> {
            self.inner.watch(path, callback)
        }
        fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
            self.inner.read(path, max_len)
        }
        fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>> {
            self.inner.read_head(path, len)
        }
        fn watch_tree(
            &self,
            path: &Path,
            callback: crate::fs::WatchCallback,
        ) -> io::Result<Box<dyn Send>> {
            self.inner.watch_tree(path, callback)
        }
    }
    let fs = two_drives();
    let root = roots()[0];
    let work = root.join("work");
    let target = work.join("late-report.txt");
    let (reached, waiting) = flume::bounded(1);
    let (resume, paused) = flume::bounded(1);
    let adapter = Arc::new(LateStat {
        inner: Arc::clone(&fs),
        target: target.clone(),
        reached,
        resume: paused,
    });
    let options = IndexOptions {
        roots: roots().into_iter().map(Path::to_path_buf).collect(),
        refresh_after: Duration::from_hours(1),
        ..opts(None)
    };
    let svc = IndexService::start(adapter as Arc<dyn Fs>, options, || {});
    wait("initial index", || ready(&svc));
    fs.add_file(&work, "late-report.txt", 1);
    fs.emit(root, &WatchEvent::Changed(vec![target]));
    waiting.recv_timeout(Duration::from_secs(5)).unwrap();
    fs.fail(root, io::ErrorKind::PermissionDenied);
    svc.rebuild();
    wait("root denied during stat", || {
        ready(&svc)
            && svc.shared.root_failure(0) == Some(RootFailure::Denied)
            && found(&svc, "report").len() == 1
    });
    resume.send(()).unwrap();
    wait("late stat drained", || {
        !svc.shared.draining.load(Ordering::Acquire)
    });
    assert!(found(&svc, "late-report").is_empty());
}
