// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! App-scoped recent document history for macOS.
//!
//! Persists a bounded list of documents successfully opened through ArkeX in
//! `~/Library/Application Support/ArkeX/recent_files.json`. Listing reads only
//! the history file and performs no target filesystem I/O.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

/// Persisted file name under Application Support.
const FILE_NAME: &str = "recent_files.json";
/// On-disk schema version.
const FILE_VERSION: u32 = 1;
/// Maximum persisted history entries kept on disk.
pub const MAX_STORED_ENTRIES: usize = 64;
/// Upper bound on store file size to guard against corrupted giant inputs.
const MAX_STORE_BYTES: u64 = 1024 * 1024;

static RECORDING_ENABLED: AtomicBool = AtomicBool::new(true);
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static STORE_LOCKS: Mutex<Option<HashMap<PathBuf, Arc<Mutex<()>>>>> = Mutex::new(None);

/// One persisted recent document opened through ArkeX on macOS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentDocument {
    /// Absolute local path to the opened document.
    pub path: PathBuf,
    /// Last time the document was opened through ArkeX.
    pub used: SystemTime,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredEntry {
    path: String,
    used_secs: u64,
    #[serde(default)]
    used_nanos: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredHistory {
    version: u32,
    entries: Vec<StoredEntry>,
}

/// Default storage location (`~/Library/Application Support/ArkeX/recent_files.json`).
pub fn default_path() -> Option<PathBuf> {
    crate::paths::roaming_file(FILE_NAME)
}

/// Whether recording newly opened documents is enabled.
pub fn recording_enabled() -> bool {
    RECORDING_ENABLED.load(Ordering::Relaxed)
}

/// Updates whether newly opened documents are recorded into the default history.
pub fn set_recording_enabled(enabled: bool) {
    RECORDING_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Whether the default macOS recent history backend location is available.
/// Background thread only.
pub fn enabled() -> bool {
    debug_assert!(
        !arke_core::fs::is_ui_thread(),
        "recent::enabled must not run on the UI thread"
    );
    let Some(path) = default_path() else {
        return false;
    };
    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file.metadata().is_ok_and(|meta| meta.file_type().is_file()),
        Err(err) => err.kind() == io::ErrorKind::NotFound,
    }
}

/// Lists recent documents from the default store, newest first, up to `limit`.
/// Performs no target filesystem I/O. Background thread only.
pub fn files(limit: usize) -> Vec<RecentDocument> {
    debug_assert!(
        !arke_core::fs::is_ui_thread(),
        "recent::files must not run on the UI thread"
    );
    let Some(path) = default_path() else {
        return Vec::new();
    };
    match RecentHistory::at(path).list(limit) {
        Ok(entries) => entries,
        Err(err) => {
            log::warn!("macOS recent history unavailable: {}", err.kind());
            Vec::new()
        }
    }
}

/// Records successfully opened documents into the default store when recording is enabled.
/// Background thread only.
pub fn record_opened(paths: &[PathBuf]) -> io::Result<()> {
    debug_assert!(
        !arke_core::fs::is_ui_thread(),
        "recent::record_opened must not run on the UI thread"
    );
    if !recording_enabled() || paths.is_empty() {
        return Ok(());
    }
    let Some(path) = default_path() else {
        return Ok(());
    };
    RecentHistory::at(path).record_many_at(paths, SystemTime::now())
}

/// Removes `path` from the default history store without touching the document itself.
/// Background thread only.
pub fn remove(path: &Path) -> io::Result<()> {
    debug_assert!(
        !arke_core::fs::is_ui_thread(),
        "recent::remove must not run on the UI thread"
    );
    let Some(store) = default_path() else {
        return Ok(());
    };
    RecentHistory::at(store).remove(path)
}

/// File-backed bounded recent document history.
#[derive(Clone, Debug)]
pub struct RecentHistory {
    path: PathBuf,
    max_entries: usize,
}

impl RecentHistory {
    /// Opens a history store at `path` with the default entry bound.
    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            max_entries: MAX_STORED_ENTRIES,
        }
    }

    /// Opens a history store at `path` with an explicit entry bound (at least 1).
    pub fn with_limit(path: PathBuf, max_entries: usize) -> Self {
        Self {
            path,
            max_entries: max_entries.max(1),
        }
    }

    /// Lists up to `limit` persisted entries, newest first, without target filesystem I/O.
    /// Returns an empty list when the store file does not yet exist.
    pub fn list(&self, limit: usize) -> io::Result<Vec<RecentDocument>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let lock = store_lock(&self.path);
        let _guard = lock.lock();
        let mut entries = match read_entries(&self.path, self.max_entries) {
            Ok(entries) => entries,
            Err(ReadError::NotFound) => return Ok(Vec::new()),
            Err(ReadError::Corrupt(err) | ReadError::Io(err)) => return Err(err),
        };
        entries.truncate(limit);
        Ok(entries)
    }

    /// Records a single opened document at the current time.
    pub fn record(&self, document: &Path) -> io::Result<()> {
        self.record_at(document, SystemTime::now())
    }

    /// Records a single opened document with an explicit timestamp.
    pub fn record_at(&self, document: &Path, used: SystemTime) -> io::Result<()> {
        self.record_many_at(&[document.to_path_buf()], used)
    }

    /// Records opened documents with an explicit timestamp, deduplicating and preserving order.
    pub fn record_many_at(&self, documents: &[PathBuf], used: SystemTime) -> io::Result<()> {
        if documents.is_empty() {
            return Ok(());
        }
        let mut batch = Vec::with_capacity(documents.len());
        for doc in documents {
            let normalized = normalize_path(doc)?;
            if !batch.contains(&normalized) {
                batch.push(normalized);
            }
        }
        let lock = store_lock(&self.path);
        let _guard = lock.lock();
        let mut entries = match read_entries(&self.path, self.max_entries) {
            Ok(entries) => entries,
            Err(ReadError::NotFound) => Vec::new(),
            Err(ReadError::Corrupt(_)) => {
                log::warn!("macOS recent history store was corrupted; replacing with fresh record");
                Vec::new()
            }
            Err(ReadError::Io(err)) => return Err(err),
        };
        entries.retain(|entry| !batch.contains(&entry.path));
        let mut updated = Vec::with_capacity(batch.len() + entries.len());
        for path in batch {
            updated.push(RecentDocument { path, used });
        }
        updated.extend(entries);
        sort_and_bound(&mut updated, self.max_entries);
        write_entries(&self.path, &updated)
    }

    /// Removes `document` from persisted history without touching the document on disk.
    pub fn remove(&self, document: &Path) -> io::Result<()> {
        let normalized = normalize_path(document)?;
        let lock = store_lock(&self.path);
        let _guard = lock.lock();
        let mut entries = match read_entries(&self.path, self.max_entries) {
            Ok(entries) => entries,
            Err(ReadError::NotFound) => return Ok(()),
            Err(ReadError::Corrupt(err) | ReadError::Io(err)) => return Err(err),
        };
        let before = entries.len();
        entries.retain(|entry| entry.path != normalized);
        if entries.len() == before {
            return Ok(());
        }
        write_entries(&self.path, &entries)
    }
}

fn store_lock(path: &Path) -> Arc<Mutex<()>> {
    let key: PathBuf = path.components().collect();
    Arc::clone(
        STORE_LOCKS
            .lock()
            .get_or_insert_with(HashMap::new)
            .entry(key)
            .or_insert_with(|| Arc::new(Mutex::new(()))),
    )
}

/// Validates and lexically normalizes a local absolute UTF-8 path without filesystem I/O.
/// Explicitly rejects relative paths, parent traversal, NUL bytes, remote URIs and non-UTF-8
/// inputs rather than lossily transforming them.
fn normalize_path(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute()
        || arke_core::site::off_disk(path)
        || path.as_os_str().as_bytes().contains(&0)
        || path.components().any(|part| part == Component::ParentDir)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "recent document path must be an absolute local path",
        ));
    }
    let Some(_) = path.to_str() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "recent document path must be valid UTF-8",
        ));
    };
    let cleaned: PathBuf = path.components().collect();
    if cleaned.parent().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "recent document path must not be filesystem root",
        ));
    }
    Ok(cleaned)
}

fn sort_and_bound(entries: &mut Vec<RecentDocument>, max_entries: usize) {
    // Stable sort keeps the most recently inserted entry first when timestamps tie.
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.used));
    entries.truncate(max_entries);
}

fn encode_time(used: SystemTime) -> (u64, u32) {
    match used.duration_since(UNIX_EPOCH) {
        Ok(duration) => (duration.as_secs(), duration.subsec_nanos()),
        Err(_) => (0, 0),
    }
}

fn decode_time(secs: u64, nanos: u32) -> Option<SystemTime> {
    if nanos >= 1_000_000_000 {
        return None;
    }
    UNIX_EPOCH.checked_add(Duration::new(secs, nanos))
}

enum ReadError {
    NotFound,
    Corrupt(io::Error),
    Io(io::Error),
}

fn read_entries(path: &Path, max_entries: usize) -> Result<Vec<RecentDocument>, ReadError> {
    use std::io::Read as _;

    // O_NOFOLLOW avoids following symlinks; O_NONBLOCK prevents blocking on a FIFO while
    // holding the per-store lock. The opened descriptor is then validated before reading.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                ReadError::NotFound
            } else {
                ReadError::Io(err)
            }
        })?;
    let meta = file.metadata().map_err(ReadError::Io)?;
    if !meta.file_type().is_file() {
        return Err(ReadError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "recent history store is not a regular file",
        )));
    }
    let mut bytes = Vec::new();
    file.take(MAX_STORE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(ReadError::Io)?;
    if bytes.len() as u64 > MAX_STORE_BYTES {
        return Err(ReadError::Corrupt(io::Error::new(
            io::ErrorKind::InvalidData,
            "recent history store exceeds maximum size",
        )));
    }
    parse_entries(&bytes, max_entries).map_err(ReadError::Corrupt)
}

fn parse_entries(bytes: &[u8], max_entries: usize) -> io::Result<Vec<RecentDocument>> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "recent history store is not valid JSON",
        )
    })?;
    let Some(object) = value.as_object() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "recent history store root is not an object",
        ));
    };
    let version = object.get("version").and_then(serde_json::Value::as_u64);
    if version != Some(u64::from(FILE_VERSION)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported recent history store version",
        ));
    }
    let Some(raw_entries) = object.get("entries").and_then(serde_json::Value::as_array) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "recent history store missing entries array",
        ));
    };
    let mut out: Vec<RecentDocument> = Vec::with_capacity(raw_entries.len().min(max_entries));
    for item in raw_entries {
        let Ok(stored) = serde_json::from_value::<StoredEntry>(item.clone()) else {
            continue;
        };
        let Ok(path) = normalize_path(Path::new(&stored.path)) else {
            continue;
        };
        let Some(used) = decode_time(stored.used_secs, stored.used_nanos) else {
            continue;
        };
        if let Some(existing) = out.iter_mut().find(|entry| entry.path == path) {
            if used > existing.used {
                existing.used = used;
            }
        } else {
            out.push(RecentDocument { path, used });
        }
    }
    sort_and_bound(&mut out, max_entries);
    Ok(out)
}

fn write_entries(path: &Path, entries: &[RecentDocument]) -> io::Result<()> {
    let stored = StoredHistory {
        version: FILE_VERSION,
        entries: entries
            .iter()
            .filter_map(|entry| {
                let text = entry.path.to_str()?.to_owned();
                let (used_secs, used_nanos) = encode_time(entry.used);
                Some(StoredEntry {
                    path: text,
                    used_secs,
                    used_nanos,
                })
            })
            .collect(),
    };
    let bytes = serde_json::to_vec(&stored).map_err(|_err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "failed to serialize recent history",
        )
    })?;
    write_file_atomic(path, &bytes)
}

struct OwnedTemp<'a> {
    path: &'a Path,
    active: bool,
}

impl Drop for OwnedTemp<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(self.path);
        }
    }
}

fn write_and_sync(file: &mut fs::File, bytes: &[u8]) -> io::Result<()> {
    file.write_all(bytes)?;
    file.sync_all()
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "recent history store path has no parent directory",
        ));
    };
    fs::create_dir_all(parent)?;
    let pid = std::process::id();
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{FILE_NAME}.{pid}.{seq}.tmp"));
    write_file_atomic_with(path, &tmp, bytes, write_and_sync, fs::rename)
}

fn write_file_atomic_with<'a>(
    path: &'a Path,
    tmp: &'a Path,
    bytes: &[u8],
    write_fn: impl FnOnce(&mut fs::File, &[u8]) -> io::Result<()>,
    rename_fn: impl FnOnce(&'a Path, &'a Path) -> io::Result<()>,
) -> io::Result<()> {
    // Cleanup ownership starts strictly after exclusive creation succeeds so a preexisting
    // colliding file or symlink is never unlinked.
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(tmp)?;
    let mut owned = OwnedTemp {
        path: tmp,
        active: true,
    };
    write_fn(&mut file, bytes)?;
    drop(file);
    rename_fn(tmp, path)?;
    owned.active = false;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn ts(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn persists_order_dedup_limits_and_private_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("sub").join("recent_files.json");
        let store = RecentHistory::with_limit(store_path.clone(), 3);

        assert!(store.list(10).unwrap().is_empty());

        let a = dir.path().join("alpha.txt");
        let b = dir.path().join("beta.txt");
        let c = dir.path().join("gamma.txt");
        let d = dir.path().join("delta.txt");

        store.record_at(&a, ts(10)).unwrap();
        store.record_at(&b, ts(20)).unwrap();
        store.record_at(&c, ts(30)).unwrap();
        // Re-opening `a` deduplicates and promotes it to the front.
        store.record_at(&a, ts(40)).unwrap();
        // Recording `d` evicts the oldest entry (`b`) under limit 3.
        store.record_at(&d, ts(50)).unwrap();

        let listed = store.list(10).unwrap();
        assert_eq!(
            listed,
            vec![
                RecentDocument {
                    path: d,
                    used: ts(50),
                },
                RecentDocument {
                    path: a,
                    used: ts(40),
                },
                RecentDocument {
                    path: c,
                    used: ts(30),
                },
            ]
        );
        assert_eq!(store.list(2).unwrap().len(), 2);
        assert_eq!(store.list(0).unwrap().len(), 0);

        let mode = fs::symlink_metadata(&store_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        // No leftover temporary files beside the store.
        let names: Vec<_> = fs::read_dir(store_path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![OsStr::new("recent_files.json")]);
    }

    #[test]
    fn batch_record_deduplicates_preserves_order_and_unicode_paths() {
        let dir = tempfile::tempdir().unwrap();
        let store = RecentHistory::at(dir.path().join("recent_files.json"));
        let nfc = dir.path().join("caf\u{00e9}-報告-📄.txt");
        let nfd = dir.path().join("cafe\u{0301}-日本語.md");

        store
            .record_many_at(&[nfc.clone(), nfd.clone(), nfc.clone()], ts(100))
            .unwrap();

        let listed = store.list(10).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].path, nfc);
        assert_eq!(listed[1].path, nfd);
    }

    #[test]
    fn rejects_unsupported_and_non_utf8_paths_without_lossy_merge() {
        let dir = tempfile::tempdir().unwrap();
        let store = RecentHistory::at(dir.path().join("recent_files.json"));

        for invalid in [
            PathBuf::from("relative/doc.txt"),
            PathBuf::from("/tmp/../etc/passwd"),
            PathBuf::from("/"),
            PathBuf::from("sftp://host/doc.txt"),
            PathBuf::from("webdav://host/doc.txt"),
            PathBuf::from(OsStr::from_bytes(b"/tmp/bad\0name.txt")),
            PathBuf::from(OsStr::from_bytes(b"/tmp/raw-\xff-a.txt")),
            PathBuf::from(OsStr::from_bytes(b"/tmp/raw-\xfe-b.txt")),
        ] {
            let err = store.record_at(&invalid, ts(1)).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{invalid:?}");
        }
        assert!(store.list(10).unwrap().is_empty());
    }

    #[test]
    fn remove_leaves_document_intact_and_listing_does_no_target_io() {
        let dir = tempfile::tempdir().unwrap();
        let store = RecentHistory::at(dir.path().join("recent_files.json"));
        let doc = dir.path().join("keep-me.txt");
        fs::write(&doc, b"important contents").unwrap();
        // Unreachable/unmounted synthetic path proves listing performs no target stat/open.
        let unmounted = PathBuf::from("/Volumes/UnmountedNasFixture/report.pdf");
        let unreadable = dir.path().join("no-read.txt");
        fs::write(&unreadable, b"secret").unwrap();
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();

        store.record_at(&doc, ts(10)).unwrap();
        store.record_at(&unmounted, ts(20)).unwrap();
        store.record_at(&unreadable, ts(30)).unwrap();

        let listed = store.list(10).unwrap();
        assert_eq!(
            listed.iter().map(|d| d.path.clone()).collect::<Vec<_>>(),
            vec![unreadable.clone(), unmounted.clone(), doc.clone()]
        );

        store.remove(&doc).unwrap();
        assert_eq!(fs::read(&doc).unwrap(), b"important contents");
        // Removing an absent entry is a clean no-op.
        store.remove(&doc).unwrap();
        assert_eq!(
            store
                .list(10)
                .unwrap()
                .iter()
                .map(|d| d.path.clone())
                .collect::<Vec<_>>(),
            vec![unreadable.clone(), unmounted]
        );
        // Restore mode so tempdir cleanup always succeeds.
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn handles_corruption_and_read_write_io_failures() {
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("recent_files.json");
        let store = RecentHistory::at(store_path.clone());
        let doc = dir.path().join("doc.txt");

        // Corrupted JSON: list and remove report InvalidData; record recovers cleanly.
        fs::write(&store_path, b"{not valid json").unwrap();
        assert_eq!(
            store.list(10).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            store.remove(&doc).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        store.record_at(&doc, ts(42)).unwrap();
        assert_eq!(
            store.list(10).unwrap(),
            vec![RecentDocument {
                path: doc.clone(),
                used: ts(42),
            }]
        );

        // Wrong schema version fails validation cleanly.
        fs::write(&store_path, br#"{"version":999,"entries":[]}"#).unwrap();
        assert_eq!(
            store.list(10).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        // Store path occupied by a directory fails read/write cleanly.
        let dir_store_path = dir.path().join("as-dir");
        fs::create_dir(&dir_store_path).unwrap();
        let dir_store = RecentHistory::at(dir_store_path);
        assert!(dir_store.list(10).is_err());
        assert!(dir_store.record_at(&doc, ts(1)).is_err());

        // Read-only parent directory fails write cleanly with no temp leftovers.
        let ro_dir = dir.path().join("readonly");
        fs::create_dir(&ro_dir).unwrap();
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o500)).unwrap();
        let ro_store = RecentHistory::at(ro_dir.join("recent_files.json"));
        let err = ro_store.record_at(&doc, ts(1)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read_dir(&ro_dir).unwrap().count(), 0);
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn concurrent_record_and_remove_preserve_store_integrity() {
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("recent_files.json");
        let keep: Vec<PathBuf> = (0..12)
            .map(|i| dir.path().join(format!("keep-{i:02}.txt")))
            .collect();
        let drop_paths: Vec<PathBuf> = (0..6)
            .map(|i| dir.path().join(format!("drop-{i:02}.txt")))
            .collect();
        let initial = RecentHistory::at(store_path.clone());
        for (i, path) in drop_paths.iter().enumerate() {
            initial.record_at(path, ts(10 + i as u64)).unwrap();
        }

        std::thread::scope(|scope| {
            for (i, path) in keep.iter().enumerate() {
                let store = RecentHistory::at(store_path.clone());
                let path = path.clone();
                scope.spawn(move || {
                    store.record_at(&path, ts(100 + i as u64)).unwrap();
                });
            }
            for path in &drop_paths {
                let store = RecentHistory::at(store_path.clone());
                let path = path.clone();
                scope.spawn(move || {
                    store.remove(&path).unwrap();
                });
            }
        });

        let listed = initial.list(MAX_STORED_ENTRIES).unwrap();
        assert_eq!(listed.len(), keep.len());
        for path in &keep {
            assert!(listed.iter().any(|entry| &entry.path == path), "{path:?}");
        }
        for path in &drop_paths {
            assert!(!listed.iter().any(|entry| &entry.path == path), "{path:?}");
        }
    }

    #[test]
    fn atomic_write_preserves_colliding_temp_file_and_symlink() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("recent_files.json");
        fs::write(&store_path, b"original-store").unwrap();

        // Preexisting colliding regular file at exact temp path stays intact.
        let existing_tmp = dir.path().join(".recent_files.json.collide.tmp");
        fs::write(&existing_tmp, b"preexisting-file").unwrap();
        let err = write_file_atomic_with(
            &store_path,
            &existing_tmp,
            b"new-store",
            write_and_sync,
            fs::rename,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&existing_tmp).unwrap(), b"preexisting-file");
        assert_eq!(fs::read(&store_path).unwrap(), b"original-store");

        // Preexisting colliding symlink at exact temp path stays intact, along with its target.
        let target = dir.path().join("victim.txt");
        fs::write(&target, b"victim-data").unwrap();
        let symlink_tmp = dir.path().join(".recent_files.json.symlink.tmp");
        symlink(&target, &symlink_tmp).unwrap();
        let err = write_file_atomic_with(
            &store_path,
            &symlink_tmp,
            b"new-store",
            write_and_sync,
            fs::rename,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(
            fs::symlink_metadata(&symlink_tmp)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read(&target).unwrap(), b"victim-data");
        assert_eq!(fs::read(&store_path).unwrap(), b"original-store");
    }

    #[test]
    fn atomic_write_cleans_owned_temp_and_preserves_store_on_write_or_rename_failure() {
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("recent_files.json");
        fs::write(&store_path, b"original-store").unwrap();

        let write_tmp = dir.path().join(".owned-write-fail.tmp");
        let err = write_file_atomic_with(
            &store_path,
            &write_tmp,
            b"new-store",
            |_, _| Err(io::Error::other("injected write error")),
            fs::rename,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert!(!write_tmp.exists());
        assert_eq!(fs::read(&store_path).unwrap(), b"original-store");

        let rename_tmp = dir.path().join(".owned-rename-fail.tmp");
        let err = write_file_atomic_with(
            &store_path,
            &rename_tmp,
            b"new-store",
            write_and_sync,
            |_, _| Err(io::Error::other("injected rename error")),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert!(!rename_tmp.exists());
        assert_eq!(fs::read(&store_path).unwrap(), b"original-store");
    }

    #[test]
    fn rejects_symlink_and_fifo_stores_promptly_without_mutating_targets() {
        use std::ffi::CString;
        use std::os::unix::fs::{FileTypeExt as _, symlink};

        let dir = tempfile::tempdir().unwrap();
        let doc = dir.path().join("doc.txt");

        // Symlink store pointing to a valid JSON file: rejected on list/record/remove, target untouched.
        let target = dir.path().join("target.json");
        let sentinel = br#"{"version":1,"entries":[{"path":"/tmp/existing.txt","used_secs":1}]}"#;
        fs::write(&target, sentinel).unwrap();
        let link_store = dir.path().join("link_recent.json");
        symlink(&target, &link_store).unwrap();
        let via_link = RecentHistory::at(link_store.clone());
        assert!(via_link.list(10).is_err());
        assert!(via_link.record_at(&doc, ts(5)).is_err());
        assert!(via_link.remove(&doc).is_err());
        assert!(
            fs::symlink_metadata(&link_store)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read(&target).unwrap(), sentinel);

        // FIFO store: O_NONBLOCK + descriptor check returns promptly without blocking or replacing.
        let fifo_store = dir.path().join("fifo_recent.json");
        let c_fifo = CString::new(fifo_store.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c_fifo` is a valid NUL-terminated path in an owned temp directory.
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        let via_fifo = RecentHistory::at(fifo_store.clone());
        assert_eq!(
            via_fifo.list(10).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            via_fifo.record_at(&doc, ts(5)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            via_fifo.remove(&doc).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(
            fs::symlink_metadata(&fifo_store)
                .unwrap()
                .file_type()
                .is_fifo()
        );
    }
}
