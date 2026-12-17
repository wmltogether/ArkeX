//! Deferred receipt starts during AppKit's drop callback. Workers only wait and copy results.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::CStr;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use gpui::ExternalPaths;
use objc2::{ClassType as _, rc::Retained};
use objc2_app_kit::{NSFilePromiseReceiver, NSPasteboard, NSPasteboardTypeFileURL};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSOperationQueue, NSString, NSURL};
use parking_lot::Mutex;

static NEXT: AtomicU64 = AtomicU64::new(1);
static PREPARING: AtomicBool = AtomicBool::new(false);
static STAGING: OnceLock<Mutex<Vec<Arc<Staging>>>> = OnceLock::new();
thread_local! {
    static INPUTS: RefCell<HashMap<u64, Input>> = RefCell::new(HashMap::new());
    static DRAG: RefCell<Option<(usize, isize, u64)>> = const { RefCell::new(None) };
}

struct Staging(Option<tempfile::TempDir>);
impl Staging {
    fn path(&self) -> &Path {
        self.0.as_ref().expect("live staging").path()
    }
}
impl Drop for Staging {
    fn drop(&mut self) {
        if let Some(directory) = self.0.take() {
            let path = directory.keep();
            let _ = std::thread::Builder::new()
                .name("file promise cleanup".into())
                .spawn(move || {
                    let _ = std::fs::remove_dir_all(path);
                });
        }
    }
}

/// Prepares empty, privately owned destinations off the UI thread before accepting a drop.
pub(crate) fn prepare() {
    let pool = STAGING.get_or_init(Mutex::default);
    if pool.lock().len() >= 2 || PREPARING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("file promise staging".into())
        .spawn(|| {
            while STAGING.get().expect("initialized staging").lock().len() < 2 {
                let directory = match std::env::temp_dir().canonicalize().and_then(|parent| {
                    tempfile::Builder::new()
                        .prefix("gpui-file-promise-")
                        .tempdir_in(parent)
                }) {
                    Ok(directory) => directory,
                    Err(error) => {
                        log::warn!("file promise staging unavailable: {error}");
                        break;
                    }
                };
                STAGING
                    .get()
                    .expect("initialized staging")
                    .lock()
                    .push(Arc::new(Staging(Some(directory))));
            }
            PREPARING.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        PREPARING.store(false, Ordering::Release);
    }
}

struct Input {
    receivers: Vec<Retained<NSFilePromiseReceiver>>,
    locals: Vec<PathBuf>,
    stage: Arc<Staging>,
    expected: Option<usize>,
    completed: usize,
}

/// A started native receipt. It owns staging until both late writers and its consumer finish.
pub struct FilePromises {
    count: usize,
    receive: mpsc::Receiver<Event>,
    stage: Arc<Staging>,
}

pub struct ReceivedFiles {
    pub paths: Vec<PathBuf>,
    pub error: Option<io::Error>,
    _stage: Arc<Staging>,
}

impl FilePromises {
    pub fn count(&self) -> usize {
        self.count
    }

    /// Waits off the main thread. Cancellation never deletes a directory a native source still owns.
    pub fn receive(self, cancelled: impl Fn() -> bool) -> io::Result<ReceivedFiles> {
        if objc2::MainThreadMarker::new().is_some() {
            return Err(io::Error::other(
                "File promise receipt must run off the main thread",
            ));
        }
        let began = Instant::now();
        let mut expected = None;
        let mut results = Vec::new();
        loop {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            match self.receive.recv_timeout(Duration::from_millis(50)) {
                Ok(Event::Expected(count)) => expected = Some(count),
                Ok(Event::Ready(result)) => results.push(result),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("File promise source did not finish"));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if began.elapsed() > Duration::from_secs(30 * 60) {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                }
            }
            if expected.is_some_and(|count| results.len() >= count) {
                let mut paths = Vec::new();
                let mut error = None;
                for result in results {
                    match result {
                        Ok(path) => paths.push(path),
                        Err(failure) => {
                            error.get_or_insert(failure);
                        }
                    }
                }
                return Ok(ReceivedFiles {
                    paths,
                    error,
                    _stage: self.stage,
                });
            }
        }
    }
}

enum Event {
    Expected(usize),
    Ready(io::Result<PathBuf>),
}

pub(crate) fn paths(board: &NSPasteboard, owner: usize) -> Option<ExternalPaths> {
    let promised = NSFilePromiseReceiver::readableDraggedTypes();
    if !board
        .types()
        .is_some_and(|types| promised.iter().any(|kind| types.containsObject(&kind)))
    {
        return None;
    }
    let generation = board.changeCount();
    if let Some(id) = DRAG.with(|drag| {
        drag.borrow()
            .filter(|(_, known, _)| *known == generation)
            .map(|(_, _, id)| id)
    }) {
        DRAG.with(|drag| *drag.borrow_mut() = Some((owner, generation, id)));
        return Some(marker(id));
    }
    clear_drag_any();
    prepare();
    let stage = STAGING.get()?.lock().pop()?;
    prepare();
    let classes = NSArray::from_slice(&[NSFilePromiseReceiver::class()]);
    // SAFETY: the requested class implements NSPasteboardReading and options are absent.
    let objects = unsafe { board.readObjectsForClasses_options(&classes, None) }?;
    let receivers: Vec<_> = objects
        .iter()
        .map(|object| object.downcast::<NSFilePromiseReceiver>().ok())
        .collect::<Option<_>>()?;
    if receivers.is_empty() || receivers.len() > 4096 {
        return None;
    }
    // SAFETY: AppKit exports this immutable, process-lifetime type identifier.
    let file_url = unsafe { NSPasteboardTypeFileURL };
    let locals = board.pasteboardItems().map_or_else(Vec::new, |items| {
        items
            .iter()
            .filter(|item| {
                !promised
                    .iter()
                    .any(|kind| item.types().containsObject(&kind))
            })
            .filter_map(|item| item.stringForType(file_url))
            .filter_map(|url| crate::file_drop::local_file_url(&url))
            .collect()
    });
    if board.changeCount() != generation {
        return None;
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    INPUTS.with(|inputs| {
        inputs.borrow_mut().insert(
            id,
            Input {
                receivers,
                locals,
                stage,
                expected: None,
                completed: 0,
            },
        )
    });
    DRAG.with(|drag| *drag.borrow_mut() = Some((owner, generation, id)));
    Some(marker(id))
}

pub fn is_file_promise_drag(paths: &[PathBuf]) -> bool {
    DRAG.with(|drag| {
        drag.borrow()
            .is_some_and(|(_, _, id)| marker(id).paths() == paths)
    })
}

/// Must be called synchronously while AppKit handles performDragOperation (or prepare/conclude).
pub fn take_file_promise_drag() -> Option<FilePromises> {
    let (_, _, id) = DRAG.with(|drag| drag.borrow_mut().take())?;
    start(id)
}

pub(crate) fn changed(board: &NSPasteboard) -> bool {
    DRAG.with(|drag| {
        drag.borrow()
            .is_some_and(|(_, generation, _)| generation != board.changeCount())
    })
}

pub(crate) fn clear_drag(owner: usize) {
    if DRAG.with(|drag| drag.borrow().is_some_and(|(known, _, _)| known == owner)) {
        clear_drag_any();
    }
}
fn clear_drag_any() {
    if let Some((_, _, id)) = DRAG.with(|drag| drag.borrow_mut().take()) {
        INPUTS.with(|inputs| inputs.borrow_mut().remove(&id));
    }
}
fn marker(id: u64) -> ExternalPaths {
    ExternalPaths(
        [PathBuf::from(format!("arkex-native-file-promise:{id}"))]
            .into_iter()
            .collect(),
    )
}

fn start(id: u64) -> Option<FilePromises> {
    let (receivers, stage, locals) = INPUTS.with(|inputs| {
        inputs.borrow().get(&id).map(|input| {
            (
                input.receivers.clone(),
                Arc::clone(&input.stage),
                input.locals.clone(),
            )
        })
    })?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(stage.path().to_str()?));
    let queue = NSOperationQueue::new();
    queue.setMaxConcurrentOperationCount(1);
    let (send, receive) = mpsc::channel();
    let mut expected = 0;
    for receiver in receivers {
        let tx = send.clone();
        let owned = Arc::clone(&stage);
        let reader = RcBlock::new(move |url: NonNull<NSURL>, error: *mut NSError| {
            let result = if error.is_null() {
                // SAFETY: AppKit supplies a live URL for the duration of this callback.
                let url = unsafe { url.as_ref() };
                received_path(url, owned.path())
            } else {
                Err(io::Error::other(
                    "The source could not provide the promised file",
                ))
            };
            let _ = tx.send(Event::Ready(result));
            DispatchQueue::main().exec_async(move || {
                INPUTS.with(|inputs| {
                    let mut inputs = inputs.borrow_mut();
                    if let Some(input) = inputs.get_mut(&id) {
                        input.completed += 1;
                        if input
                            .expected
                            .is_some_and(|expected| input.completed >= expected)
                        {
                            inputs.remove(&id);
                        }
                    }
                });
            });
        });
        // SAFETY: this runs inside the native drop callback, options are empty, and the reader
        // runs off-main. Its staging lease survives cancellation and source-view destruction.
        unsafe {
            receiver.receivePromisedFilesAtDestination_options_operationQueue_reader(
                &url,
                &NSDictionary::new(),
                &queue,
                &reader,
            )
        };
        let names = receiver.fileNames().len();
        expected += if names == 0 {
            receiver.fileTypes().len().max(1)
        } else {
            names
        };
    }
    INPUTS.with(|inputs| {
        let mut inputs = inputs.borrow_mut();
        if let Some(input) = inputs.get_mut(&id) {
            input.expected = Some(expected);
            if input.completed >= expected {
                inputs.remove(&id);
            }
        }
    });
    for local in &locals {
        let _ = send.send(Event::Ready(Ok(local.clone())));
    }
    expected += locals.len();
    let _ = send.send(Event::Expected(expected));
    Some(FilePromises {
        count: expected,
        receive,
        stage,
    })
}

fn received_path(url: &NSURL, directory: &Path) -> io::Result<PathBuf> {
    if !url.isFileURL() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let raw = url.fileSystemRepresentation();
    // SAFETY: Foundation supplies a live NUL-terminated filesystem representation.
    let bytes = unsafe { CStr::from_ptr(raw.as_ptr()) }.to_bytes();
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(bytes));
    // AppKit resolves `/var` to `/private/var` in returned file URLs while `tempfile` keeps
    // the TMPDIR spelling. Compare the real directories, not those lexical spellings.
    let parent_matches = match (path.parent(), directory.canonicalize()) {
        (Some(parent), Ok(expected)) => parent.canonicalize().is_ok_and(|parent| parent == expected),
        _ => false,
    };
    if !parent_matches
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        log::warn!(
            "file promise returned {} outside receiving directory {}",
            path.display(),
            directory.display()
        );
        return Err(io::Error::other(
            "The source returned a file outside the receiving directory",
        ));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn staging() -> Arc<Staging> {
        Arc::new(Staging(Some(tempfile::tempdir().unwrap())))
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_receipt_accepts_private_var_alias_of_staging_directory() {
        let stage = staging();
        let directory = stage.path();
        let canonical = directory.canonicalize().unwrap();
        if canonical == directory {
            return;
        }
        let file = directory.join("promise.txt");
        std::fs::write(&file, b"promise").unwrap();
        let alias_file = PathBuf::from("/private").join(file.strip_prefix("/").unwrap());
        let url = NSURL::fileURLWithPath(&NSString::from_str(alias_file.to_str().unwrap()));
        let received = received_path(&url, directory).unwrap();
        assert_eq!(received.file_name().unwrap(), "promise.txt");
    }

    #[test]
    fn native_receipt_accepts_only_direct_children_of_its_owned_destination() {
        let stage = staging();
        let owned = stage.path().join("資料 %.txt");
        let owned = NSURL::fileURLWithPath(&NSString::from_str(owned.to_str().unwrap()));
        assert_eq!(
            received_path(&owned, stage.path())
                .unwrap()
                .file_name()
                .unwrap(),
            "資料 %.txt"
        );
        let outside = NSURL::fileURLWithPath(&NSString::from_str("/tmp/outside.txt"));
        assert!(received_path(&outside, stage.path()).is_err());
        let web =
            NSURL::URLWithString(&NSString::from_str("https://example.invalid/file")).unwrap();
        assert!(received_path(&web, stage.path()).is_err());
    }

    #[test]
    fn cancelled_receipt_keeps_a_late_native_writers_directory_alive() {
        let stage = staging();
        let path = stage.path().to_owned();
        let writer = Arc::clone(&stage);
        let (_send, receive) = mpsc::channel();
        let promise = FilePromises {
            count: 1,
            receive,
            stage,
        };
        let error = std::thread::spawn(move || promise.receive(|| true))
            .join()
            .unwrap()
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(path.is_dir());
        std::fs::write(writer.path().join("late.txt"), b"late native completion").unwrap();
        assert_eq!(
            std::fs::read(path.join("late.txt")).unwrap(),
            b"late native completion"
        );
        drop(writer);
        let deadline = Instant::now() + Duration::from_secs(2);
        while path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!path.exists());
    }

    #[test]
    fn completed_receipt_retains_files_until_the_consumer_finishes() {
        let stage = staging();
        let path = stage.path().join("fixture.txt");
        std::fs::write(&path, b"fixture").unwrap();
        let (send, receive) = mpsc::channel();
        send.send(Event::Ready(Ok(path.clone()))).unwrap();
        send.send(Event::Expected(1)).unwrap();
        let receipt = std::thread::spawn(move || {
            FilePromises {
                count: 1,
                receive,
                stage,
            }
            .receive(|| false)
        })
        .join()
        .unwrap()
        .unwrap();
        assert_eq!(receipt.paths, [path.clone()]);
        assert_eq!(std::fs::read(path).unwrap(), b"fixture");
    }

    #[test]
    fn a_failed_item_does_not_discard_other_completed_files() {
        let stage = staging();
        let path = stage.path().join("ready.txt");
        let (send, receive) = mpsc::channel();
        send.send(Event::Ready(Ok(path.clone()))).unwrap();
        send.send(Event::Ready(Err(io::ErrorKind::PermissionDenied.into())))
            .unwrap();
        send.send(Event::Expected(2)).unwrap();
        let receipt = std::thread::spawn(move || {
            FilePromises {
                count: 2,
                receive,
                stage,
            }
            .receive(|| false)
        })
        .join()
        .unwrap()
        .unwrap();
        assert_eq!(receipt.paths, [path]);
        assert_eq!(
            receipt.error.unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn only_the_current_native_drag_owns_its_virtual_marker() {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        assert!(!is_file_promise_drag(marker(id).paths()));
        DRAG.with(|drag| *drag.borrow_mut() = Some((22, 9, id)));
        assert!(is_file_promise_drag(marker(id).paths()));
        clear_drag(11);
        assert!(is_file_promise_drag(marker(id).paths()));
        clear_drag(22);
        assert!(!is_file_promise_drag(marker(id).paths()));
    }
}
