//! macOS Finder Services receiver for "Open in ArkeX".
//!
//! Registers an owned AppKit services provider implementing `openInArkeX:userData:error:`.
//! Incoming pasteboard URLs are decoded synchronously on AppKit's callback thread, queued as
//! owned paths to avoid reentrant GPUI `App` borrows, validated as real local directories on a
//! background worker, and routed through [`crate::open_request::open_target`].

use std::path::{Component, Path, PathBuf};

use arke_core::takeover::Target;
use gpui::{App, Global, Task};
use objc2::rc::{Retained, autoreleasepool};
#[cfg(not(test))]
use objc2::runtime::AnyObject;
use objc2::{ClassType as _, DefinedClass as _, MainThreadOnly, define_class};
#[cfg(not(test))]
use objc2::{MainThreadMarker, msg_send};
#[cfg(not(test))]
use objc2_app_kit::NSApplication;
use objc2_app_kit::NSPasteboard;
use objc2_foundation::{NSArray, NSObject, NSString, NSURL};
use rust_i18n::t;

use crate::app_windows::last_window;
use crate::explorer::Services;
use crate::open_request::open_target;

/// Bounded queue depth between AppKit's synchronous service callback and the GPUI task.
const QUEUE_CAPACITY: usize = 64;
/// Upper bound on a single serialized file URL accepted from the service pasteboard.
const MAX_URL_BYTES: usize = 4 * 4096;

/// Decoded file-URL candidates from one Finder Services invocation.
#[derive(Debug, Default, PartialEq, Eq)]
struct ServicePayload {
    candidates: Vec<PathBuf>,
    rejected: usize,
}

impl ServicePayload {
    const fn is_empty(&self) -> bool {
        self.candidates.is_empty() && self.rejected == 0
    }
}

/// Directory paths verified on a background worker, plus the total skipped count.
#[derive(Debug, Default, PartialEq, Eq)]
struct ValidatedBatch {
    folders: Vec<PathBuf>,
    skipped: usize,
}

struct ProviderIvars {
    tx: flume::Sender<ServicePayload>,
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements and `FinderServiceProvider` does not
    // implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ProviderIvars]
    struct FinderServiceProvider;

    impl FinderServiceProvider {
        #[unsafe(method(openInArkeX:userData:error:))]
        fn open_in_arkex(
            &self,
            pasteboard: Option<&NSPasteboard>,
            _user_data: Option<&NSString>,
            _error: *mut *mut NSString,
        ) {
            let Some(pasteboard) = pasteboard else {
                return;
            };
            let payload = read_service_payload(pasteboard);
            if !payload.is_empty() && self.ivars().tx.try_send(payload).is_err() {
                log::warn!("finder service: request queue full or closed");
            }
        }
    }
);

#[cfg(not(test))]
impl FinderServiceProvider {
    fn new(mtm: MainThreadMarker, tx: flume::Sender<ServicePayload>) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(ProviderIvars { tx });
        // SAFETY: `NSObject`'s `init` is its designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// Keeps the registered AppKit services provider and background routing task alive on `App`.
struct Installed {
    _provider: Option<Retained<FinderServiceProvider>>,
    _task: Task<()>,
}

impl Global for Installed {}

/// Registers the macOS "Open in ArkeX" Services provider once on `cx`.
pub(crate) fn init(services: &Services, cx: &mut App) {
    if cx.has_global::<Installed>() {
        return;
    }
    let (tx, task) = spawn_consumer(services, cx);
    let provider = install_provider(tx);
    let registered = provider.is_some();
    cx.set_global(Installed {
        _provider: provider,
        _task: task,
    });
    cx.on_app_quit(move |cx| {
        if registered {
            clear_provider();
        }
        if cx.has_global::<Installed>() {
            let _ = cx.remove_global::<Installed>();
        }
        async {}
    })
    .detach();
}

#[cfg(not(test))]
fn install_provider(tx: flume::Sender<ServicePayload>) -> Option<Retained<FinderServiceProvider>> {
    let Some(mtm) = MainThreadMarker::new() else {
        log::warn!("finder service: skipped registration outside the main thread");
        return None;
    };
    let provider = FinderServiceProvider::new(mtm, tx);
    let app = NSApplication::sharedApplication(mtm);
    let object: &AnyObject = provider.as_ref();
    // SAFETY: `provider` is retained in `Installed` for the lifetime of the registration and
    // cleared on app quit.
    unsafe {
        app.setServicesProvider(Some(object));
    }
    Some(provider)
}

#[cfg(test)]
fn install_provider(_tx: flume::Sender<ServicePayload>) -> Option<Retained<FinderServiceProvider>> {
    None
}

#[cfg(not(test))]
fn clear_provider() {
    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        // SAFETY: Clearing the services provider on the main thread detaches our retained object.
        unsafe {
            app.setServicesProvider(None);
        }
    }
}

#[cfg(test)]
fn clear_provider() {}

fn spawn_consumer(services: &Services, cx: &mut App) -> (flume::Sender<ServicePayload>, Task<()>) {
    let (tx, rx) = flume::bounded::<ServicePayload>(QUEUE_CAPACITY);
    let services = services.clone();
    let task = cx.spawn(async move |cx| {
        while let Ok(payload) = rx.recv_async().await {
            let batch = cx
                .background_executor()
                .spawn(async move { validate_payload(payload) })
                .await;
            cx.update(|cx| {
                let _ = route_validated_batch(cx, &services, batch);
            });
        }
    });
    (tx, task)
}

fn read_service_payload(pasteboard: &NSPasteboard) -> ServicePayload {
    autoreleasepool(|_| {
        let classes = NSArray::from_slice(&[NSURL::class()]);
        // SAFETY: `NSURL` conforms to `NSPasteboardReading`, and no reading options are passed.
        let objects = unsafe { pasteboard.readObjectsForClasses_options(&classes, None) };
        let Some(objects) = objects else {
            return ServicePayload::default();
        };
        let mut payload = ServicePayload::default();
        for item in &*objects {
            let decoded = item
                .downcast::<NSURL>()
                .ok()
                .and_then(|url| decode_local_file_url(&url));
            match decoded {
                Some(path) => payload.candidates.push(path),
                None => payload.rejected += 1,
            }
        }
        payload
    })
}

fn decode_local_file_url(url: &NSURL) -> Option<PathBuf> {
    if !url.isFileURL() {
        return None;
    }
    let serialized = url.absoluteString()?;
    if serialized.len() > MAX_URL_BYTES {
        return None;
    }
    let text = serialized.to_string();
    if text.contains('\0') || text.contains("%00") {
        return None;
    }
    if url.host().is_some_and(|host| {
        let host = host.to_string();
        !host.is_empty() && !host.eq_ignore_ascii_case("localhost")
    }) {
        return None;
    }
    let file_url = url.filePathURL()?;
    let path = file_url.to_file_path()?;
    validate_local_path(&path)?;
    Some(path.components().collect())
}

fn validate_local_path(path: &Path) -> Option<()> {
    if !path.is_absolute()
        || path.as_os_str().as_encoded_bytes().contains(&0)
        || path.components().any(|part| part == Component::ParentDir)
        || arke_core::remote::is_remote(path)
    {
        return None;
    }
    Some(())
}

fn validate_payload(payload: ServicePayload) -> ValidatedBatch {
    let mut folders = Vec::with_capacity(payload.candidates.len());
    let mut skipped = payload.rejected;
    for path in payload.candidates {
        if is_local_directory(&path) {
            folders.push(path);
        } else {
            skipped += 1;
        }
    }
    ValidatedBatch { folders, skipped }
}

fn is_local_directory(path: &Path) -> bool {
    validate_local_path(path).is_some() && std::fs::read_dir(path).is_ok()
}

fn route_validated_batch(cx: &mut App, services: &Services, batch: ValidatedBatch) -> usize {
    let mut opened = 0;
    let mut skipped = batch.skipped;
    for folder in batch.folders {
        if open_target(cx, services, Target::Folder(folder), &[], None) {
            opened += 1;
        } else {
            skipped += 1;
        }
    }
    if skipped > 0 {
        let notice = if opened == 0 {
            t!("finder_service.none_valid").into_owned()
        } else {
            tn!("finder_service.skipped", skipped).into_owned()
        };
        report_notice(cx, notice);
        log::info!(
            "finder service: opened {opened} folder(s), skipped {skipped} invalid or unavailable item(s)"
        );
    }
    opened
}

fn report_notice(cx: &mut App, message: String) {
    let Some(host) = last_window(cx) else {
        return;
    };
    let _ = host.update(cx, |workspace, _, cx| {
        workspace.active_view().update(cx, |view, cx| {
            view.notice.text = Some(message);
            cx.notify();
        });
    });
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::sync::Arc;

    use arke_core::fake::FakeFs;
    use gpui::TestAppContext;

    use super::*;
    use crate::workspace::Workspace;

    fn test_services(fs: Arc<FakeFs>) -> Services {
        Services {
            fs,
            shell: Arc::new(crate::platform::SystemShell),
            remotes: crate::remote_shell::test_remotes(),
        }
    }

    fn init_app_stores(single_window: bool, cx: &mut App) {
        let store = crate::settings::SettingsStore::init(None, cx);
        store.update(cx, |s, cx| {
            s.update(
                |st| {
                    st.single_window = single_window;
                },
                cx,
            );
        });
        crate::folder_views::FolderViewStore::init(None, cx);
        crate::search_history::SearchHistory::init(None, cx);
        crate::saved_workspaces::WorkspaceStore::init(None, cx);
        crate::shelf::ShelfStore::init(None, cx);
    }

    fn workspace_tab_paths(cx: &App) -> Vec<Vec<PathBuf>> {
        cx.windows()
            .into_iter()
            .filter_map(|w| w.downcast::<Workspace>())
            .map(|handle| {
                handle
                    .read(cx)
                    .unwrap()
                    .api_state_for_test(cx)
                    .tabs
                    .into_iter()
                    .filter_map(|tab| match &tab.panes.first()?.location {
                        crate::api::Location::Folder(path) => Some(path.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn decodes_local_file_urls_and_rejects_unsafe_or_remote_urls() {
        autoreleasepool(|_| {
            let unicode = NSURL::URLWithString(&NSString::from_str(
                "file:///tmp/%E8%B3%87%E6%96%99%20%231/",
            ))
            .unwrap();
            assert_eq!(
                decode_local_file_url(&unicode),
                Some(PathBuf::from("/tmp/資料 #1"))
            );

            let localhost =
                NSURL::URLWithString(&NSString::from_str("file://localhost/tmp/folder")).unwrap();
            assert_eq!(
                decode_local_file_url(&localhost),
                Some(PathBuf::from("/tmp/folder"))
            );

            let backslash =
                NSURL::URLWithString(&NSString::from_str("file:///tmp/literal%5Cfolder")).unwrap();
            assert_eq!(
                decode_local_file_url(&backslash),
                Some(PathBuf::from(r"/tmp/literal\folder"))
            );

            for rejected in [
                "https://example.test/folder",
                "file://fileserver.local/share/folder",
                "file:///tmp/bad%00name",
                "file:///tmp/a/../b",
            ] {
                let url = NSURL::URLWithString(&NSString::from_str(rejected)).unwrap();
                assert_eq!(
                    decode_local_file_url(&url),
                    None,
                    "expected rejection for {rejected}"
                );
            }

            let oversized = format!("file:///tmp/{}", "a".repeat(MAX_URL_BYTES + 16));
            let url = NSURL::URLWithString(&NSString::from_str(&oversized)).unwrap();
            assert_eq!(decode_local_file_url(&url), None);
        });
    }

    struct RestoreDirMode<'a>(&'a Path);

    impl Drop for RestoreDirMode<'_> {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(self.0, Permissions::from_mode(0o700));
        }
    }

    #[test]
    fn validates_directories_in_order_and_skips_files_missing_and_broken_links() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("alpha folder");
        let second = temp.path().join("資料 #2");
        let linked_target = temp.path().join("linked target");
        let linked_dir = temp.path().join("link-to-dir");
        let unreadable = temp.path().join("no-access");
        let regular_file = temp.path().join("note.txt");
        let missing = temp.path().join("vanished");
        let broken_link = temp.path().join("broken-link");

        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        std::fs::create_dir(&linked_target).unwrap();
        symlink(&linked_target, &linked_dir).unwrap();
        std::fs::create_dir(&unreadable).unwrap();
        std::fs::set_permissions(&unreadable, Permissions::from_mode(0o000)).unwrap();
        let _restore = RestoreDirMode(&unreadable);
        std::fs::write(&regular_file, b"not a folder").unwrap();
        symlink(&missing, &broken_link).unwrap();

        let unreadable_enforced = std::fs::read_dir(&unreadable).is_err();
        let mut candidates = vec![
            first.clone(),
            regular_file,
            second.clone(),
            missing,
            broken_link,
            linked_dir.clone(),
            PathBuf::from("relative/folder"),
        ];
        let mut expected_skipped = 6;
        if unreadable_enforced {
            candidates.insert(3, unreadable.clone());
            expected_skipped += 1;
        }

        let payload = ServicePayload {
            candidates,
            rejected: 2,
        };

        let validated = validate_payload(payload);
        assert_eq!(validated.folders, vec![first, second, linked_dir]);
        assert_eq!(validated.skipped, expected_skipped);
    }

    #[gpui::test]
    fn single_window_routes_multiple_folders_in_order_and_reports_skipped_items(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("01 First Folder");
        let second = temp.path().join("02 資料夾");
        let file = temp.path().join("ignored.txt");
        let missing = temp.path().join("missing");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        std::fs::write(&file, b"file").unwrap();

        let fs = FakeFs::new();
        fs.insert_dir(&first, Vec::new());
        fs.insert_dir(&second, Vec::new());
        let services = test_services(fs);

        let (tx, _task) = cx.update(|cx| {
            init_app_stores(true, cx);
            spawn_consumer(&services, cx)
        });

        tx.send(ServicePayload {
            candidates: vec![first.clone(), file, second.clone(), missing],
            rejected: 1,
        })
        .unwrap();
        cx.run_until_parked();

        cx.update(|cx| {
            assert_eq!(workspace_tab_paths(cx), vec![vec![first, second]]);
            let host = last_window(cx).expect("window opened");
            let notice = host
                .read(cx)
                .unwrap()
                .active_view()
                .read(cx)
                .notice
                .text
                .clone();
            assert_eq!(notice, Some(tn!("finder_service.skipped", 3).into_owned()));
        });
    }

    #[gpui::test]
    fn multi_window_setting_opens_each_folder_in_its_own_window(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("one");
        let second = temp.path().join("two");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();

        let fs = FakeFs::new();
        fs.insert_dir(&first, Vec::new());
        fs.insert_dir(&second, Vec::new());
        let services = test_services(fs);

        let (tx, _task) = cx.update(|cx| {
            init_app_stores(false, cx);
            spawn_consumer(&services, cx)
        });

        tx.send(ServicePayload {
            candidates: vec![first.clone(), second.clone()],
            rejected: 0,
        })
        .unwrap();
        cx.run_until_parked();

        cx.update(|cx| {
            assert_eq!(workspace_tab_paths(cx), vec![vec![first], vec![second]]);
        });
    }

    #[gpui::test]
    fn invalid_only_request_keeps_existing_window_and_reports_notice(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let existing = temp.path().join("existing");
        let file = temp.path().join("plain.txt");
        std::fs::create_dir(&existing).unwrap();
        std::fs::write(&file, b"plain").unwrap();

        let fs = FakeFs::new();
        fs.insert_dir(&existing, Vec::new());
        let services = test_services(fs);

        let (tx, _task) = cx.update(|cx| {
            init_app_stores(true, cx);
            assert!(open_target(
                cx,
                &services,
                Target::Folder(existing.clone()),
                &[],
                None
            ));
            spawn_consumer(&services, cx)
        });

        tx.send(ServicePayload {
            candidates: vec![file, temp.path().join("gone")],
            rejected: 1,
        })
        .unwrap();
        cx.run_until_parked();

        cx.update(|cx| {
            assert_eq!(workspace_tab_paths(cx), vec![vec![existing]]);
            let host = last_window(cx).expect("existing window remains");
            let notice = host
                .read(cx)
                .unwrap()
                .active_view()
                .read(cx)
                .notice
                .text
                .clone();
            assert_eq!(notice, Some(t!("finder_service.none_valid").into_owned()));
        });
    }

    #[gpui::test]
    fn init_is_idempotent(cx: &mut TestAppContext) {
        let services = test_services(FakeFs::new());
        cx.update(|cx| {
            init_app_stores(true, cx);
            init(&services, cx);
            assert!(cx.has_global::<Installed>());
            init(&services, cx);
            assert!(cx.has_global::<Installed>());
        });
    }
}
