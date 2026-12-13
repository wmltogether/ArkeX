//! macOS Finder Sync receiver for "Add to Shelf" and App Group scope config helpers.
//!
//! Reads the App Group identifier from the main bundle's `Info.plist` key
//! `ArkeXFinderApplicationGroup`, resolves the entitled container directory via
//! `NSFileManager`, and registers GPUI's `Application::on_open_urls` hook for the
//! payload-free wake URL `arkex-finder-shelf://wake`.
//!
//! When woken (and once on startup for cold launches), the consumer waits for
//! [`crate::shelf::ShelfStore`] to finish loading, reads `finder-shelf-scopes.json`,
//! drains bounded versioned JSON batch files from `finder-shelf-inbox/*.json` off the UI
//! thread, applies valid items to `ShelfStore`, and unlinks valid batch files only after
//! the debounced Shelf persistence write succeeds on disk.

use std::path::{Path, PathBuf};

use gpui::{App, Application, Global, Task};
#[cfg(not(test))]
use objc2::rc::autoreleasepool;
#[cfg(not(test))]
use objc2_foundation::{NSBundle, NSFileManager, NSString};

use crate::shelf::ShelfStore;

mod inbox;
pub(crate) use inbox::FinderShelfScopeError;
use inbox::{Scan, read_scopes_in, remove_batch_files, write_scopes_in};

/// Main bundle `Info.plist` key holding the signed App Group identifier.
#[cfg(not(test))]
const INFO_PLIST_GROUP_KEY: &str = "ArkeXFinderApplicationGroup";
/// Exact wake-only custom URL recognized by the host; carries no path payload.
const WAKE_URL: &str = "arkex-finder-shelf://wake";
/// Bounded wake signal queue between `on_open_urls` and the GPUI drain task.
const WAKE_QUEUE_CAPACITY: usize = 8;
/// Yield periodically while a large inbox is drained without retrying failed files in this cycle.
const PASSES_BEFORE_YIELD: usize = 16;

/// Prepared receiver created before `Application::run` when the App Group is configured.
pub(crate) struct FinderShelfReceiver {
    container_dir: PathBuf,
    wake_rx: flume::Receiver<()>,
}

/// Keeps the background inbox consumer task alive on `App`.
struct Installed {
    _task: Task<()>,
}

impl Global for Installed {}

/// Prepares the Finder Sync shelf receiver before `app.run` if the main bundle declares
/// `ArkeXFinderApplicationGroup` and resolves its entitled App Group container.
///
/// Default builds without the Info.plist key stay disabled and do not register a URL handler.
pub(crate) fn prepare(app: &Application) -> Option<FinderShelfReceiver> {
    let container_dir = resolve_app_group_container()?;
    let (wake_tx, wake_rx) = flume::bounded::<()>(WAKE_QUEUE_CAPACITY);
    app.on_open_urls(move |urls| {
        if urls.iter().any(|url| is_wake_url(url)) {
            let _ = wake_tx.try_send(());
        }
    });
    Some(FinderShelfReceiver {
        container_dir,
        wake_rx,
    })
}

/// Starts the Finder Sync shelf receiver on `cx` and performs one initial startup drain.
pub(crate) fn start(receiver: FinderShelfReceiver, cx: &mut App) {
    if cx.has_global::<Installed>() {
        return;
    }
    let task = spawn_consumer(receiver, cx);
    cx.set_global(Installed { _task: task });
    cx.on_app_quit(|cx| {
        if cx.has_global::<Installed>() {
            let _ = cx.remove_global::<Installed>();
        }
        async {}
    })
    .detach();
}

/// Loads the configured Finder Sync root directories from the App Group container on a worker.
///
/// Missing config returns an empty list (`Ok(Vec::new())`).
pub(crate) fn load_scopes_async(cx: &App) -> Task<Result<Vec<PathBuf>, FinderShelfScopeError>> {
    cx.background_executor().spawn(async move {
        let container = resolve_app_group_container().ok_or(FinderShelfScopeError::Unavailable)?;
        read_scopes_in(&container)
    })
}

/// Atomically replaces `finder-shelf-scopes.json` in the existing App Group container on a worker.
///
/// Returns the canonicalized, deduplicated directories persisted.
pub(crate) fn save_scopes_async(
    roots: Vec<PathBuf>,
    cx: &App,
) -> Task<Result<Vec<PathBuf>, FinderShelfScopeError>> {
    cx.background_executor().spawn(async move {
        let container = resolve_app_group_container().ok_or(FinderShelfScopeError::Unavailable)?;
        write_scopes_in(&container, &roots)
    })
}

fn spawn_consumer(receiver: FinderShelfReceiver, cx: &mut App) -> Task<()> {
    let FinderShelfReceiver {
        container_dir,
        wake_rx,
    } = receiver;
    cx.spawn(async move |cx| {
        if !wait_for_shelf_loaded(cx).await {
            return;
        }
        drain_until_idle(&container_dir, cx).await;
        while wake_rx.recv_async().await.is_ok() {
            while wake_rx.try_recv().is_ok() {}
            drain_until_idle(&container_dir, cx).await;
        }
    })
}

async fn wait_for_shelf_loaded(cx: &mut gpui::AsyncApp) -> bool {
    let (tx, rx) = flume::bounded::<()>(1);
    let subscription = cx.update(|cx| {
        let store = ShelfStore::global(cx);
        if store.read(cx).is_loaded() {
            let _ = tx.send(());
            return None;
        }
        let tx = tx.clone();
        Some(cx.observe(&store, move |store, cx| {
            if store.read(cx).is_loaded() {
                let _ = tx.try_send(());
            }
        }))
    });
    let ready = rx.recv_async().await.is_ok();
    drop(subscription);
    ready
}

async fn drain_until_idle(container_dir: &Path, cx: &mut gpui::AsyncApp) {
    let mut scan = Scan::default();
    let mut passes = 0;
    loop {
        let (next, more) = run_drain_pass(container_dir, scan, cx).await;
        scan = next;
        if !more {
            break;
        }
        passes += 1;
        if passes == PASSES_BEFORE_YIELD {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(100))
                .await;
            passes = 0;
        }
    }
}

async fn run_drain_pass(
    container_dir: &Path,
    mut scan: Scan,
    cx: &mut gpui::AsyncApp,
) -> (Scan, bool) {
    let container = container_dir.to_path_buf();
    let (result, scan) = cx
        .background_executor()
        .spawn(async move {
            let result = scan.drain(&container);
            (result, scan)
        })
        .await;
    let count = result.items.len();
    let skipped = result.skipped;
    let ack_batches = result.ack_batches;

    if !result.items.is_empty() {
        let (added, durable_rx) = cx.update(|cx| {
            ShelfStore::global(cx)
                .update(cx, |store, cx| store.add_and_track_save(result.items, cx))
        });
        let persisted = durable_rx.recv_async().await.unwrap_or(false);
        if persisted {
            if !ack_batches.is_empty() {
                cx.background_executor()
                    .spawn(async move { remove_batch_files(&ack_batches) })
                    .await;
            }
            if skipped > 0 {
                log::info!(
                    "finder shelf: processed {count} valid item(s) ({added} new), skipped {skipped} invalid or out-of-scope item(s)"
                );
            }
        } else {
            log::warn!(
                "finder shelf: shelf persistence failed; retaining {} batch(es) for retry",
                ack_batches.len()
            );
        }
    } else if skipped > 0 {
        log::info!("finder shelf: skipped {skipped} invalid or out-of-scope item(s)");
    }

    let more = result.has_more;
    (scan, more)
}

fn is_wake_url(url: &str) -> bool {
    url == WAKE_URL
}

fn validate_group_id(raw: &str) -> Option<&str> {
    if raw.is_empty()
        || raw.len() > 256
        || raw
            .bytes()
            .any(|b| b == 0 || b == b'/' || b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return None;
    }
    Some(raw)
}

#[cfg(not(test))]
fn bundle_group_identifier() -> Option<objc2::rc::Retained<NSString>> {
    autoreleasepool(|_| {
        let bundle = NSBundle::mainBundle();
        let key = NSString::from_str(INFO_PLIST_GROUP_KEY);
        let group = bundle
            .objectForInfoDictionaryKey(&key)?
            .downcast::<NSString>()
            .ok()?;
        validate_group_id(&group.to_string())?;
        Some(group)
    })
}

#[cfg(not(test))]
pub(crate) fn available() -> bool {
    bundle_group_identifier().is_some()
}

#[cfg(test)]
pub(crate) const fn available() -> bool {
    false
}

#[cfg(not(test))]
fn resolve_app_group_container() -> Option<PathBuf> {
    let group = bundle_group_identifier()?;
    autoreleasepool(|_| {
        let manager = NSFileManager::defaultManager();
        let Some(url) = manager.containerURLForSecurityApplicationGroupIdentifier(&group) else {
            log::warn!("finder shelf: app group container unavailable");
            return None;
        };
        let path = url
            .filePathURL()
            .and_then(|file_url| file_url.to_file_path())
            .or_else(|| url.to_file_path())?;
        inbox::validate_lexical_local_path(&path)?;
        Some(path)
    })
}

#[cfg(test)]
fn resolve_app_group_container() -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::Duration;

    use gpui::TestAppContext;
    use inbox::tests::{RestoreMode, write_batch, write_scopes};
    use inbox::{INBOX_DIR_NAME, MAX_BATCHES_PER_DRAIN};

    use super::*;

    #[test]
    fn group_id_validation_rejects_empty_whitespace_and_separators() {
        assert_eq!(
            validate_group_id("TEAM123456.com.arkex.finder"),
            Some("TEAM123456.com.arkex.finder")
        );
        for invalid in [
            "",
            " TEAM.com.arkex.finder",
            "TEAM.com.arkex.finder\n",
            "TEAM/com.arkex.finder",
            "TEAM\0com.arkex.finder",
        ] {
            assert_eq!(validate_group_id(invalid), None);
        }
    }

    #[test]
    fn wake_url_matches_exact_payload_free_url_only() {
        assert!(is_wake_url("arkex-finder-shelf://wake"));
        for rejected in [
            "",
            "arkex-finder-shelf://wake/",
            "arkex-finder-shelf://wake?path=/tmp/a",
            "arkex-finder-shelf://wake/extra",
            "ARKEX-FINDER-SHELF://wake",
            "file:///tmp/a",
        ] {
            assert!(!is_wake_url(rejected), "unexpected match for {rejected}");
        }
    }

    #[gpui::test]
    fn startup_drain_and_warm_wake_apply_to_shelf_and_dedup_replays(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let container = tmp.path().join("group");
        let scoped = tmp.path().join("scoped");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&container).unwrap();
        std::fs::create_dir_all(&scoped).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let first = scoped.join("01-first.txt");
        let second_dir = scoped.join("02-folder");
        let third = scoped.join("03-third.txt");
        let blocked = outside.join("blocked.txt");
        std::fs::write(&first, b"1").unwrap();
        std::fs::create_dir_all(&second_dir).unwrap();
        std::fs::write(&third, b"3").unwrap();
        std::fs::write(&blocked, b"no").unwrap();

        write_scopes(&container, &[&scoped]);
        // Cold launch batch queued before startup.
        write_batch(
            &container,
            "001-cold.json",
            &[
                first.to_string_lossy().into_owned(),
                blocked.to_string_lossy().into_owned(),
                second_dir.to_string_lossy().into_owned(),
            ],
        );

        let (wake_tx, wake_rx) = flume::bounded::<()>(WAKE_QUEUE_CAPACITY);
        let receiver = FinderShelfReceiver {
            container_dir: container.clone(),
            wake_rx,
        };

        cx.update(|cx| {
            ShelfStore::init(None, cx);
            start(receiver, cx);
        });
        cx.run_until_parked();

        let canon_first = std::fs::canonicalize(&first).unwrap();
        let canon_second = std::fs::canonicalize(&second_dir).unwrap();
        let canon_third = std::fs::canonicalize(&third).unwrap();

        cx.update(|cx| {
            let items: Vec<_> = ShelfStore::global(cx)
                .read(cx)
                .shelf()
                .items()
                .iter()
                .map(|i| (i.path.clone(), i.is_dir))
                .collect();
            assert_eq!(
                items,
                vec![(canon_first.clone(), false), (canon_second.clone(), true)]
            );
        });
        assert!(
            !container
                .join(INBOX_DIR_NAME)
                .join("001-cold.json")
                .exists()
        );

        // Warm wake with a replay of an already-shelved item plus a new item.
        write_batch(
            &container,
            "002-warm-replay.json",
            &[
                first.to_string_lossy().into_owned(),
                third.to_string_lossy().into_owned(),
            ],
        );
        wake_tx.send(()).unwrap();
        cx.run_until_parked();

        cx.update(|cx| {
            let items: Vec<_> = ShelfStore::global(cx)
                .read(cx)
                .shelf()
                .items()
                .iter()
                .map(|i| (i.path.clone(), i.is_dir))
                .collect();
            assert_eq!(
                items,
                vec![
                    (canon_first, false),
                    (canon_second, true),
                    (canon_third, false),
                ]
            );
        });
        assert!(
            !container
                .join(INBOX_DIR_NAME)
                .join("002-warm-replay.json")
                .exists()
        );
    }

    #[gpui::test]
    fn valid_batch_unlinks_only_after_durable_save_and_retries_on_save_failure(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let tmp = tempfile::tempdir().unwrap();
        let container = tmp.path().join("group");
        let scoped = tmp.path().join("scoped");
        let file_a = scoped.join("alpha.txt");
        let shelf_path = tmp.path().join("shelf.json");
        std::fs::create_dir_all(&container).unwrap();
        std::fs::create_dir_all(&scoped).unwrap();
        std::fs::write(&file_a, b"alpha").unwrap();

        write_scopes(&container, &[&scoped]);
        write_batch(
            &container,
            "001-durable.json",
            &[file_a.to_string_lossy().into_owned()],
        );
        let batch_file = container.join(INBOX_DIR_NAME).join("001-durable.json");
        let canon_a = std::fs::canonicalize(&file_a).unwrap();

        // Point shelf.json at a directory so the first persistence attempt fails.
        std::fs::create_dir_all(&shelf_path).unwrap();
        let (wake_tx, wake_rx) = flume::bounded::<()>(WAKE_QUEUE_CAPACITY);
        cx.update(|cx| {
            ShelfStore::init(Some(shelf_path.clone()), cx);
            start(
                FinderShelfReceiver {
                    container_dir: container.clone(),
                    wake_rx,
                },
                cx,
            );
        });

        // Wait for background shelf-load thread to finish and notify the consumer.
        let load_deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !cx.update(|cx| ShelfStore::global(cx).read(cx).is_loaded()) {
            assert!(std::time::Instant::now() < load_deadline);
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        cx.run_until_parked();
        // Before the debounced save delay elapses, the batch file must still be retained.
        assert!(batch_file.exists());

        cx.background_executor
            .advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(30));
        cx.run_until_parked();
        // Save failed because shelf_path is a directory: batch file MUST stay for retry.
        assert!(batch_file.exists());

        // Fix shelf_path (remove blocking directory) and re-wake the same running store to retry.
        std::fs::remove_dir(&shelf_path).unwrap();
        wake_tx.send(()).unwrap();
        cx.run_until_parked();
        assert!(
            batch_file.exists(),
            "batch must remain until debounced save finishes"
        );

        cx.background_executor
            .advance_clock(Duration::from_millis(500));
        cx.run_until_parked();

        let save_deadline = std::time::Instant::now() + Duration::from_secs(2);
        while batch_file.exists() {
            assert!(
                std::time::Instant::now() < save_deadline,
                "batch file was not unlinked after durable shelf save"
            );
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }

        let persisted: Vec<_> = crate::shelf::load(&shelf_path)
            .unwrap()
            .items()
            .iter()
            .map(|i| (i.path.clone(), i.is_dir))
            .collect();
        assert_eq!(persisted, vec![(canon_a, false)]);
        drop(wake_tx);
    }

    #[gpui::test]
    async fn unreadable_inbox_finishes_a_bounded_scan_without_requeueing(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let container = tmp.path().join("group");
        let scoped = tmp.path().join("scoped");
        let inbox = container.join(INBOX_DIR_NAME);
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::create_dir_all(&scoped).unwrap();
        write_scopes(&container, &[&scoped]);

        let mut guards = Vec::new();
        for ix in 0..(MAX_BATCHES_PER_DRAIN + 4) {
            let file = inbox.join(format!("{ix:03}-locked.json"));
            std::fs::write(&file, br#"{"version":1,"paths":[]}"#).unwrap();
            std::fs::set_permissions(&file, Permissions::from_mode(0o000)).unwrap();
            guards.push(file);
        }
        let restore_all = guards
            .iter()
            .map(|p| RestoreMode(p, 0o600))
            .collect::<Vec<_>>();
        if std::fs::read(&guards[0]).is_ok() {
            drop(restore_all);
            return;
        }

        cx.update(|cx| {
            ShelfStore::init(None, cx);
        });
        let passes = cx
            .spawn(async move |mut cx| {
                let mut scan = Scan::default();
                for pass in 1..=3 {
                    let (next, more) = run_drain_pass(&container, scan, &mut cx).await;
                    scan = next;
                    if !more {
                        return pass;
                    }
                }
                panic!("blocked batches must not be retried within one scan")
            })
            .await;
        assert_eq!(
            passes, 2,
            "scan reaches EOF without unlink progress and does not self-requeue"
        );
        drop(restore_all);
    }
}
