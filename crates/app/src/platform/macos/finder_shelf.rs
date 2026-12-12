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

use std::collections::HashSet;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use gpui::{App, Application, Global, Task};
#[cfg(not(test))]
use objc2::rc::autoreleasepool;
#[cfg(not(test))]
use objc2_foundation::{NSBundle, NSFileManager, NSString};
use serde::{Deserialize, Serialize};

use crate::shelf::{MAX_ITEMS, ShelfStore};

/// Main bundle `Info.plist` key holding the signed App Group identifier.
#[cfg(not(test))]
const INFO_PLIST_GROUP_KEY: &str = "ArkeXFinderApplicationGroup";
/// Exact wake-only custom URL recognized by the host; carries no path payload.
const WAKE_URL: &str = "arkex-finder-shelf://wake";
/// Scope configuration filename inside the App Group container.
const SCOPES_FILE_NAME: &str = "finder-shelf-scopes.json";
/// Inbox subdirectory name inside the App Group container.
const INBOX_DIR_NAME: &str = "finder-shelf-inbox";
/// Schema version expected for both scope config and inbox batch files.
const SCHEMA_VERSION: u32 = 1;
/// Bounded wake signal queue between `on_open_urls` and the GPUI drain task.
const WAKE_QUEUE_CAPACITY: usize = 8;
/// Maximum size accepted for `finder-shelf-scopes.json`.
const MAX_SCOPES_FILE_BYTES: u64 = 256 * 1024;
/// Maximum number of configured root directories accepted from `finder-shelf-scopes.json`.
const MAX_SCOPE_ROOTS: usize = 64;
/// Maximum size accepted for one inbox batch file.
const MAX_BATCH_FILE_BYTES: u64 = 1024 * 1024;
/// Maximum number of paths accepted in one inbox batch file.
const MAX_PATHS_PER_BATCH: usize = MAX_ITEMS;
/// Maximum UTF-8 byte length accepted for a single serialized path string.
const MAX_PATH_BYTES: usize = 4096;
/// Maximum number of inbox batch files processed in one drain pass.
const MAX_BATCHES_PER_DRAIN: usize = 64;
/// Maximum number of directory entries inspected in one drain pass.
const MAX_INBOX_ENTRIES_SCANNED: usize = 512;
/// Upper bound on automatic continuation passes per wake to prevent runaway requeues.
const MAX_CONTINUATIONS_PER_WAKE: usize = 16;

#[derive(Debug, Serialize, Deserialize)]
struct ScopeFile {
    version: u32,
    roots: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct BatchFile {
    version: u32,
    paths: Vec<String>,
}

/// Errors returned by the macOS App Group Finder Sync scope accessor/writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FinderShelfScopeError {
    /// No entitled App Group container is configured for this build.
    Unavailable,
    /// Scope list exceeds the configured root limit.
    TooManyRoots,
    /// Existing scope file or container path is malformed or not a regular file/directory.
    Invalid,
    /// Filesystem I/O failure (kind only, never carries file paths).
    Io(std::io::ErrorKind),
    /// JSON serialization failed.
    Encode,
}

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

enum ScopeLoad {
    /// Missing or valid scope file (empty when no directories are configured).
    Loaded(Vec<PathBuf>),
    /// Transient filesystem read failure; retain inbox batches for retry.
    TransientError,
    /// Permanently malformed, unsupported, oversized, or non-regular scope file.
    Invalid,
}

/// Summary of one background inbox drain pass.
#[derive(Debug, Default, PartialEq, Eq)]
struct DrainResult {
    items: Vec<(PathBuf, bool)>,
    /// Valid batch files with accepted paths: unlink only after durable Shelf persistence.
    ack_batches: Vec<PathBuf>,
    /// Number of permanently invalid or zero-accepted batches already unlinked during scan.
    unlinked_during_scan: usize,
    skipped: usize,
    /// True when more than `MAX_BATCHES_PER_DRAIN` eligible batch files were present.
    truncated: bool,
}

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
    for _ in 0..=MAX_CONTINUATIONS_PER_WAKE {
        if !run_drain_pass(container_dir, cx).await {
            break;
        }
    }
}

/// Executes one bounded inbox drain pass.
///
/// Returns `true` only when the inbox was truncated at `MAX_BATCHES_PER_DRAIN` AND this pass
/// actually unlinked at least one batch file, guaranteeing forward progress without busy-looping
/// on unreadable or unremovable entries.
async fn run_drain_pass(container_dir: &Path, cx: &mut gpui::AsyncApp) -> bool {
    let container = container_dir.to_path_buf();
    let result = cx
        .background_executor()
        .spawn(async move { drain_inbox(&container) })
        .await;

    let count = result.items.len();
    let skipped = result.skipped;
    let ack_batches = result.ack_batches;
    let mut unlinked = result.unlinked_during_scan;

    if !result.items.is_empty() {
        let (added, durable_rx) = cx.update(|cx| {
            ShelfStore::global(cx)
                .update(cx, |store, cx| store.add_and_track_save(result.items, cx))
        });
        let persisted = durable_rx.recv_async().await.unwrap_or(false);
        if persisted {
            if !ack_batches.is_empty() {
                unlinked += cx
                    .background_executor()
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

    result.truncated && unlinked > 0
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
        validate_lexical_local_path(&path)?;
        Some(path)
    })
}

#[cfg(test)]
fn resolve_app_group_container() -> Option<PathBuf> {
    None
}

fn validate_lexical_local_path(path: &Path) -> Option<()> {
    let raw_len = path.as_os_str().as_encoded_bytes().len();
    (raw_len <= MAX_PATH_BYTES && super::is_local_path(path)).then_some(())
}

fn is_valid_inbox_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && Path::new(name).extension() == Some(std::ffi::OsStr::new("json"))
        && !name.contains('\0')
        && !name.contains('/')
        && !name.contains('\\')
}

enum BoundedReadError {
    NotFound,
    NotRegularFile,
    Oversized,
    Io(std::io::ErrorKind),
}

fn read_bounded_regular_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>, BoundedReadError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(BoundedReadError::NotFound);
        }
        Err(err) => return Err(BoundedReadError::Io(err.kind())),
    };
    if !meta.file_type().is_file() {
        return Err(BoundedReadError::NotRegularFile);
    }
    if meta.len() > max_bytes {
        return Err(BoundedReadError::Oversized);
    }
    let file = File::open(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            BoundedReadError::NotFound
        } else {
            BoundedReadError::Io(err.kind())
        }
    })?;
    let opened_meta = file
        .metadata()
        .map_err(|err| BoundedReadError::Io(err.kind()))?;
    if !opened_meta.file_type().is_file() {
        return Err(BoundedReadError::NotRegularFile);
    }
    let cap = usize::try_from(opened_meta.len().min(max_bytes)).unwrap_or(0);
    let mut buf = Vec::with_capacity(cap);
    let limit = max_bytes.saturating_add(1);
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|err| BoundedReadError::Io(err.kind()))?;
    if buf.len() as u64 > max_bytes {
        return Err(BoundedReadError::Oversized);
    }
    Ok(buf)
}

fn canonicalize_scope_roots<'a>(candidates: impl IntoIterator<Item = &'a Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();
    let home = crate::paths::home_dir().and_then(|path| std::fs::canonicalize(path).ok());
    for candidate in candidates {
        if validate_lexical_local_path(candidate).is_none() {
            continue;
        }
        let Ok(canonical) = std::fs::canonicalize(candidate) else {
            continue;
        };
        if canonical == Path::new("/")
            || canonical == Path::new("/Volumes")
            || canonical == Path::new("/Users")
            || home.as_ref() == Some(&canonical)
        {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&canonical) else {
            continue;
        };
        if !meta.file_type().is_dir() {
            continue;
        }
        if seen.insert(canonical.clone()) {
            roots.push(canonical);
        }
    }
    roots
}

fn ensure_existing_container_dir(container_dir: &Path) -> Result<(), FinderShelfScopeError> {
    let meta = std::fs::symlink_metadata(container_dir).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            FinderShelfScopeError::Unavailable
        } else {
            FinderShelfScopeError::Io(err.kind())
        }
    })?;
    if !meta.file_type().is_dir() {
        return Err(FinderShelfScopeError::Invalid);
    }
    Ok(())
}

fn read_scopes_in(container_dir: &Path) -> Result<Vec<PathBuf>, FinderShelfScopeError> {
    ensure_existing_container_dir(container_dir)?;
    let scopes_path = container_dir.join(SCOPES_FILE_NAME);
    let bytes = match read_bounded_regular_file(&scopes_path, MAX_SCOPES_FILE_BYTES) {
        Ok(bytes) => bytes,
        Err(BoundedReadError::NotFound) => return Ok(Vec::new()),
        Err(BoundedReadError::NotRegularFile | BoundedReadError::Oversized) => {
            return Err(FinderShelfScopeError::Invalid);
        }
        Err(BoundedReadError::Io(kind)) => return Err(FinderShelfScopeError::Io(kind)),
    };
    // JSON error text can contain configured paths; retain only its category in diagnostics.
    let parsed: ScopeFile = serde_json::from_slice(&bytes).map_err(|err| {
        log::warn!(
            "finder shelf: malformed scopes config ({:?})",
            err.classify()
        );
        FinderShelfScopeError::Invalid
    })?;
    if parsed.version != SCHEMA_VERSION {
        return Err(FinderShelfScopeError::Invalid);
    }
    if parsed.roots.len() > MAX_SCOPE_ROOTS {
        return Err(FinderShelfScopeError::TooManyRoots);
    }
    Ok(canonicalize_scope_roots(parsed.roots.iter().map(Path::new)))
}

fn write_scopes_in(
    container_dir: &Path,
    roots: &[PathBuf],
) -> Result<Vec<PathBuf>, FinderShelfScopeError> {
    ensure_existing_container_dir(container_dir)?;
    let canonical = canonicalize_scope_roots(roots.iter().map(PathBuf::as_path));
    if !roots.is_empty() && canonical.is_empty() {
        return Err(FinderShelfScopeError::Invalid);
    }
    if canonical.len() > MAX_SCOPE_ROOTS {
        return Err(FinderShelfScopeError::TooManyRoots);
    }
    let scopes_path = container_dir.join(SCOPES_FILE_NAME);
    if let Ok(meta) = std::fs::symlink_metadata(&scopes_path)
        && !meta.file_type().is_file()
    {
        return Err(FinderShelfScopeError::Invalid);
    }
    let mut serialized_roots = Vec::with_capacity(canonical.len());
    for root in &canonical {
        let Some(text) = root.to_str() else {
            return Err(FinderShelfScopeError::Invalid);
        };
        serialized_roots.push(text.to_owned());
    }
    let payload = ScopeFile {
        version: SCHEMA_VERSION,
        roots: serialized_roots,
    };
    let json = serde_json::to_vec_pretty(&payload).map_err(|err| {
        log::warn!(
            "finder shelf: failed to encode scopes config ({:?})",
            err.classify()
        );
        FinderShelfScopeError::Encode
    })?;
    if json.len() as u64 > MAX_SCOPES_FILE_BYTES {
        return Err(FinderShelfScopeError::Invalid);
    }
    let temporary = tempfile::NamedTempFile::new_in(container_dir)
        .map_err(|err| FinderShelfScopeError::Io(err.kind()))?;
    arke_core::fs::replace_file(&scopes_path, temporary.path(), json)
        .map_err(|err| FinderShelfScopeError::Io(err.kind()))?;
    Ok(canonical)
}

fn load_canonical_scopes(container_dir: &Path) -> ScopeLoad {
    match read_scopes_in(container_dir) {
        Ok(roots) => ScopeLoad::Loaded(roots),
        Err(err) => {
            log::warn!("finder shelf: failed to read scopes config ({err:?})");
            match err {
                FinderShelfScopeError::Unavailable | FinderShelfScopeError::Io(_) => {
                    ScopeLoad::TransientError
                }
                _ => ScopeLoad::Invalid,
            }
        }
    }
}

fn is_within_roots(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| path.starts_with(root))
}

fn validate_requested_path(raw: &str, roots: &[PathBuf]) -> Option<(PathBuf, bool)> {
    if roots.is_empty() || raw.len() > MAX_PATH_BYTES {
        return None;
    }
    let candidate = Path::new(raw);
    validate_lexical_local_path(candidate)?;

    let canonical = std::fs::canonicalize(candidate).ok()?;
    if !is_within_roots(&canonical, roots) {
        return None;
    }

    let candidate_meta = std::fs::symlink_metadata(candidate).ok()?;
    // Ensure the requested location itself resides under a configured root rather than
    // reaching inside through an external symlink placed outside the scoped tree.
    let parent_allowed = if !candidate_meta.file_type().is_symlink()
        && roots.iter().any(|root| root == &canonical)
    {
        true
    } else {
        candidate
            .parent()
            .and_then(|parent| std::fs::canonicalize(parent).ok())
            .is_some_and(|canonical_parent| is_within_roots(&canonical_parent, roots))
    };
    if !parent_allowed {
        return None;
    }

    let meta = std::fs::symlink_metadata(&canonical).ok()?;
    let file_type = meta.file_type();
    if file_type.is_file() {
        Some((canonical, false))
    } else if file_type.is_dir() {
        Some((canonical, true))
    } else {
        None
    }
}

fn drain_inbox(container_dir: &Path) -> DrainResult {
    let Ok(container_meta) = std::fs::symlink_metadata(container_dir) else {
        return DrainResult::default();
    };
    if !container_meta.file_type().is_dir() {
        log::warn!("finder shelf: container path is not a directory");
        return DrainResult::default();
    }

    let inbox_dir = container_dir.join(INBOX_DIR_NAME);
    let inbox_meta = match std::fs::symlink_metadata(&inbox_dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return DrainResult::default(),
        Err(err) => {
            log::warn!(
                "finder shelf: failed to inspect inbox directory ({:?})",
                err.kind()
            );
            return DrainResult::default();
        }
    };
    if !inbox_meta.file_type().is_dir() {
        log::warn!("finder shelf: inbox path is not a directory");
        return DrainResult::default();
    }

    let entries = match std::fs::read_dir(&inbox_dir) {
        Ok(entries) => entries,
        Err(err) => {
            log::warn!(
                "finder shelf: failed to list inbox directory ({:?})",
                err.kind()
            );
            return DrainResult::default();
        }
    };

    let mut batch_files = Vec::new();
    for entry in entries.take(MAX_INBOX_ENTRIES_SCANNED) {
        let Ok(entry) = entry else {
            continue;
        };
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !is_valid_inbox_filename(name) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            log::warn!("finder shelf: skipped non-regular inbox entry");
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        batch_files.push((modified, name.to_owned(), path));
    }

    if batch_files.is_empty() {
        return DrainResult::default();
    }

    let roots = match load_canonical_scopes(container_dir) {
        ScopeLoad::Loaded(roots) => roots,
        ScopeLoad::TransientError => {
            // Retain batches when the scope file cannot be read transiently.
            return DrainResult::default();
        }
        ScopeLoad::Invalid => Vec::new(),
    };

    let mut truncated = false;
    batch_files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    if batch_files.len() > MAX_BATCHES_PER_DRAIN {
        batch_files.truncate(MAX_BATCHES_PER_DRAIN);
        truncated = true;
    }

    let mut result = DrainResult {
        truncated,
        ..DrainResult::default()
    };
    let mut seen_in_drain = HashSet::new();

    for (_, _, batch_path) in batch_files {
        drain_batch(batch_path, &roots, &mut seen_in_drain, &mut result);
    }

    result
}

fn drain_batch(
    batch_path: PathBuf,
    roots: &[PathBuf],
    seen_in_drain: &mut HashSet<PathBuf>,
    result: &mut DrainResult,
) {
    let bytes = match read_bounded_regular_file(&batch_path, MAX_BATCH_FILE_BYTES) {
        Ok(bytes) => bytes,
        Err(BoundedReadError::NotFound | BoundedReadError::NotRegularFile) => return,
        Err(BoundedReadError::Oversized) => {
            log::warn!("finder shelf: dropped oversized inbox batch");
            result.skipped += 1;
            if remove_batch_file(&batch_path) {
                result.unlinked_during_scan += 1;
            }
            return;
        }
        Err(BoundedReadError::Io(kind)) => {
            log::warn!("finder shelf: failed to read inbox batch ({kind:?})");
            result.skipped += 1;
            return;
        }
    };

    let parsed: BatchFile = match serde_json::from_slice(&bytes) {
        Ok(parsed) => parsed,
        Err(err) => {
            log::warn!(
                "finder shelf: dropped malformed inbox batch ({:?})",
                err.classify()
            );
            result.skipped += 1;
            if remove_batch_file(&batch_path) {
                result.unlinked_during_scan += 1;
            }
            return;
        }
    };

    if parsed.version != SCHEMA_VERSION || parsed.paths.len() > MAX_PATHS_PER_BATCH {
        log::warn!("finder shelf: dropped invalid inbox batch schema or path count");
        result.skipped += 1;
        if remove_batch_file(&batch_path) {
            result.unlinked_during_scan += 1;
        }
        return;
    }

    let mut accepted_in_batch = 0usize;
    for raw in parsed.paths {
        match validate_requested_path(&raw, roots) {
            Some((canonical, is_dir)) => {
                accepted_in_batch += 1;
                if seen_in_drain.insert(canonical.clone()) {
                    result.items.push((canonical, is_dir));
                }
            }
            None => {
                result.skipped += 1;
            }
        }
    }

    if accepted_in_batch > 0 {
        // Retain valid batches until ShelfStore durably saves the updated shelf.
        result.ack_batches.push(batch_path);
    } else if remove_batch_file(&batch_path) {
        result.unlinked_during_scan += 1;
    }
}

/// Removes `path` and returns `true` only when an existing file was actually unlinked.
fn remove_batch_file(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => {
            log::warn!(
                "finder shelf: failed to remove processed batch ({:?})",
                err.kind()
            );
            false
        }
    }
}

fn remove_batch_files(paths: &[PathBuf]) -> usize {
    paths.iter().filter(|path| remove_batch_file(path)).count()
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::time::Duration;

    use gpui::TestAppContext;
    use serde_json::json;

    use super::*;

    struct RestoreMode<'a>(&'a Path, u32);

    impl Drop for RestoreMode<'_> {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(self.0, Permissions::from_mode(self.1));
        }
    }

    fn write_scopes(container: &Path, roots: &[&Path]) {
        let payload = json!({
            "version": 1,
            "roots": roots.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>(),
        });
        std::fs::write(
            container.join(SCOPES_FILE_NAME),
            serde_json::to_vec(&payload).unwrap(),
        )
        .unwrap();
    }

    fn write_batch(container: &Path, name: &str, paths: &[String]) {
        let inbox = container.join(INBOX_DIR_NAME);
        std::fs::create_dir_all(&inbox).unwrap();
        let payload = json!({
            "version": 1,
            "paths": paths,
        });
        std::fs::write(inbox.join(name), serde_json::to_vec(&payload).unwrap()).unwrap();
    }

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
    fn scope_accessor_reads_empty_default_and_writes_atomically_in_existing_group_only() {
        let tmp = tempfile::tempdir().unwrap();
        let missing_group = tmp.path().join("does-not-exist");
        assert_eq!(
            read_scopes_in(&missing_group),
            Err(FinderShelfScopeError::Unavailable)
        );
        assert_eq!(
            write_scopes_in(&missing_group, &[]),
            Err(FinderShelfScopeError::Unavailable)
        );
        assert!(!missing_group.exists());

        let container = tmp.path().join("group");
        let dir_a = tmp.path().join("alpha");
        let dir_b = tmp.path().join("beta");
        let regular = tmp.path().join("file.txt");
        std::fs::create_dir_all(&container).unwrap();
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::write(&regular, b"not a dir").unwrap();

        assert_eq!(read_scopes_in(&container), Ok(Vec::new()));

        let saved = write_scopes_in(
            &container,
            &[
                dir_a.clone(),
                regular,
                dir_b.clone(),
                dir_a.clone(),
                PathBuf::from("relative/dir"),
            ],
        )
        .unwrap();
        let canon_a = std::fs::canonicalize(&dir_a).unwrap();
        let canon_b = std::fs::canonicalize(&dir_b).unwrap();
        assert_eq!(saved, vec![canon_a.clone(), canon_b.clone()]);
        assert_eq!(read_scopes_in(&container), Ok(vec![canon_a, canon_b]));
        assert_eq!(std::fs::read_dir(&container).unwrap().count(), 1);
        assert_eq!(
            write_scopes_in(&container, &[PathBuf::from("/")]),
            Err(FinderShelfScopeError::Invalid)
        );
        assert_eq!(
            write_scopes_in(&container, &[PathBuf::from("/Users")]),
            Err(FinderShelfScopeError::Invalid)
        );
        assert_eq!(read_scopes_in(&container).unwrap().len(), 2);
    }

    #[test]
    fn empty_or_missing_scopes_rejects_all_requests() {
        let tmp = tempfile::tempdir().unwrap();
        let container = tmp.path().join("group");
        let file = tmp.path().join("allowed-nowhere.txt");
        std::fs::create_dir_all(&container).unwrap();
        std::fs::write(&file, b"hello").unwrap();

        write_batch(
            &container,
            "001-unscoped.json",
            &[file.to_string_lossy().into_owned()],
        );
        let result = drain_inbox(&container);
        assert!(result.items.is_empty());
        assert!(result.ack_batches.is_empty());
        assert_eq!(result.skipped, 1);
        assert!(
            !container
                .join(INBOX_DIR_NAME)
                .join("001-unscoped.json")
                .exists()
        );
    }

    #[test]
    fn transiently_unreadable_scopes_retains_valid_batches() {
        let tmp = tempfile::tempdir().unwrap();
        let container = tmp.path().join("group");
        let scoped = tmp.path().join("scoped");
        let file = scoped.join("keep.txt");
        std::fs::create_dir_all(&container).unwrap();
        std::fs::create_dir_all(&scoped).unwrap();
        std::fs::write(&file, b"keep").unwrap();

        write_scopes(&container, &[&scoped]);
        let scopes_path = container.join(SCOPES_FILE_NAME);
        std::fs::set_permissions(&scopes_path, Permissions::from_mode(0o000)).unwrap();
        let _restore = RestoreMode(&scopes_path, 0o600);
        if std::fs::read(&scopes_path).is_ok() {
            return;
        }

        write_batch(
            &container,
            "001-retained.json",
            &[file.to_string_lossy().into_owned()],
        );
        let result = drain_inbox(&container);
        assert!(result.items.is_empty());
        assert!(result.ack_batches.is_empty());
        assert!(
            container
                .join(INBOX_DIR_NAME)
                .join("001-retained.json")
                .exists()
        );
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

    #[test]
    fn inbox_filename_skips_hidden_and_partial_temp_files() {
        assert!(is_valid_inbox_filename("001-batch.json"));
        for skipped in [
            "",
            ".001-batch.json",
            ".DS_Store",
            "001-batch.json.tmp",
            "001-batch.part",
            "batch.txt",
            "nested/batch.json",
        ] {
            assert!(
                !is_valid_inbox_filename(skipped),
                "expected skip for {skipped}"
            );
        }
    }

    #[test]
    fn drain_accepts_scoped_mixed_selection_and_retains_valid_batch_until_ack() {
        let tmp = tempfile::tempdir().unwrap();
        let container = tmp.path().join("group");
        let scoped = tmp.path().join("scoped");
        let scoped_sibling = tmp.path().join("scoped-other");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&container).unwrap();
        std::fs::create_dir_all(&scoped).unwrap();
        std::fs::create_dir_all(&scoped_sibling).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let file_a = scoped.join("alpha.txt");
        let sub_dir = scoped.join("folder");
        let nested_file = sub_dir.join("beta.md");
        let sibling_file = scoped_sibling.join("sneaky.txt");
        let outside_file = outside.join("secret.txt");
        let link_escape = scoped.join("escape-link");
        let link_dir_escape = scoped.join("escape-dir-link");
        let link_from_outside = outside.join("link-into-scoped");
        let broken_link = scoped.join("broken-link");
        let link_internal = scoped.join("internal-link");

        std::fs::write(&file_a, b"alpha").unwrap();
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::write(&nested_file, b"beta").unwrap();
        std::fs::write(&sibling_file, b"sibling").unwrap();
        std::fs::write(&outside_file, b"secret").unwrap();
        symlink(&outside_file, &link_escape).unwrap();
        symlink(&outside, &link_dir_escape).unwrap();
        symlink(&file_a, &link_from_outside).unwrap();
        symlink(scoped.join("missing-target"), &broken_link).unwrap();
        symlink(&nested_file, &link_internal).unwrap();

        write_scopes(&container, &[&scoped]);

        let inbox = container.join(INBOX_DIR_NAME);
        std::fs::create_dir_all(&inbox).unwrap();
        // Partial temp and hidden staging files must remain untouched.
        std::fs::write(inbox.join(".staging.json"), b"partial").unwrap();
        std::fs::write(inbox.join("in-progress.json.tmp"), b"partial").unwrap();
        // Symlink inside inbox must never be read or followed.
        symlink(&outside_file, inbox.join("symlinked.json")).unwrap();
        // Malformed batch must be dropped without blocking valid batches.
        std::fs::write(inbox.join("000-malformed.json"), b"{not json").unwrap();
        // Unsupported version batch must be dropped.
        std::fs::write(
            inbox.join("001-bad-version.json"),
            br#"{"version":99,"paths":["/tmp"]}"#,
        )
        .unwrap();

        let traversal_path = format!("{}/../outside/secret.txt", scoped.display());
        write_batch(
            &container,
            "002-valid.json",
            &[
                file_a.to_string_lossy().into_owned(),
                outside_file.to_string_lossy().into_owned(),
                sibling_file.to_string_lossy().into_owned(),
                sub_dir.to_string_lossy().into_owned(),
                link_escape.to_string_lossy().into_owned(),
                link_dir_escape
                    .join("secret.txt")
                    .to_string_lossy()
                    .into_owned(),
                link_from_outside.to_string_lossy().into_owned(),
                broken_link.to_string_lossy().into_owned(),
                traversal_path,
                "relative/path.txt".to_owned(),
                format!("{}/bad\0name", scoped.display()),
                file_a.to_string_lossy().into_owned(),
                link_internal.to_string_lossy().into_owned(),
                nested_file.to_string_lossy().into_owned(),
                scoped.join("vanished.txt").to_string_lossy().into_owned(),
            ],
        );

        let result = drain_inbox(&container);
        let canon_a = std::fs::canonicalize(&file_a).unwrap();
        let canon_sub = std::fs::canonicalize(&sub_dir).unwrap();
        let canon_nested = std::fs::canonicalize(&nested_file).unwrap();
        assert_eq!(
            result.items,
            vec![(canon_a, false), (canon_sub, true), (canon_nested, false)]
        );
        // Valid batch is retained in ack_batches until durable Shelf persistence succeeds.
        assert_eq!(result.ack_batches, vec![inbox.join("002-valid.json")]);
        assert!(inbox.join("002-valid.json").exists());
        // 2 bad batch files + 10 invalid paths in 002-valid.json.
        assert_eq!(result.skipped, 12);
        assert_eq!(result.unlinked_during_scan, 2);
        assert!(!result.truncated);

        // Permanently malformed batches were dropped; temp/hidden/symlink entries stay untouched.
        assert!(!inbox.join("000-malformed.json").exists());
        assert!(!inbox.join("001-bad-version.json").exists());
        assert!(inbox.join(".staging.json").exists());
        assert!(inbox.join("in-progress.json.tmp").exists());
        assert!(std::fs::symlink_metadata(inbox.join("symlinked.json")).is_ok());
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
    async fn truncated_unreadable_inbox_does_not_busy_loop(cx: &mut TestAppContext) {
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
        let should_continue = cx
            .spawn(async move |mut cx| run_drain_pass(&container, &mut cx).await)
            .await;
        assert!(
            !should_continue,
            "truncated pass that made no unlink progress must not self-requeue"
        );
        drop(restore_all);
    }
}
