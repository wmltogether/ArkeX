use crate::shelf::MAX_ITEMS;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub(super) const SCOPES_FILE_NAME: &str = "finder-shelf-scopes.json";
pub(super) const INBOX_DIR_NAME: &str = "finder-shelf-inbox";
const SCHEMA_VERSION: u32 = 1;
const MAX_SCOPES_FILE_BYTES: u64 = 256 * 1024;
const MAX_SCOPE_ROOTS: usize = 64;
const MAX_BATCH_FILE_BYTES: u64 = 1024 * 1024;
const MAX_PATHS_PER_BATCH: usize = MAX_ITEMS;
const MAX_PATH_BYTES: usize = 4096;
pub(super) const MAX_BATCHES_PER_DRAIN: usize = 64;
const MAX_INBOX_ENTRIES_SCANNED: usize = 512;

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
pub(super) struct DrainResult {
    pub(super) items: Vec<(PathBuf, bool)>,
    /// Valid batch files with accepted paths: unlink only after durable Shelf persistence.
    pub(super) ack_batches: Vec<PathBuf>,
    /// Number of permanently invalid or zero-accepted batches already unlinked during scan.
    pub(super) unlinked_during_scan: usize,
    pub(super) skipped: usize,
    /// Pending batches or unread directory entries remain in this scan.
    pub(super) has_more: bool,
}

pub(super) fn validate_lexical_local_path(path: &Path) -> Option<()> {
    let raw_len = path.as_os_str().as_encoded_bytes().len();
    (raw_len <= MAX_PATH_BYTES && super::super::is_local_path(path)).then_some(())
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

pub(super) fn read_scopes_in(container_dir: &Path) -> Result<Vec<PathBuf>, FinderShelfScopeError> {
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

pub(super) fn write_scopes_in(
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

#[derive(Default)]
pub(super) struct Scan {
    entries: Option<std::iter::Peekable<std::fs::ReadDir>>,
    pending: std::collections::VecDeque<PathBuf>,
}

fn open_inbox(container: &Path) -> std::io::Result<std::fs::ReadDir> {
    let inbox = container.join(INBOX_DIR_NAME);
    for path in [container, inbox.as_path()] {
        if !std::fs::symlink_metadata(path)?.is_dir() {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
    }
    std::fs::read_dir(inbox)
}

impl Scan {
    pub(super) fn drain(&mut self, container: &Path) -> DrainResult {
        let roots = match load_canonical_scopes(container) {
            ScopeLoad::Loaded(roots) => roots,
            ScopeLoad::TransientError => return DrainResult::default(),
            ScopeLoad::Invalid => Vec::new(),
        };
        let entries = match &mut self.entries {
            Some(entries) => entries,
            empty => match open_inbox(container) {
                Ok(entries) => empty.insert(entries.peekable()),
                Err(error) => {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        log::warn!("finder shelf: inbox unavailable ({:?})", error.kind());
                    }
                    return DrainResult::default();
                }
            },
        };
        if self.pending.is_empty() {
            let mut candidates = Vec::new();
            for entry in entries.by_ref().take(MAX_INBOX_ENTRIES_SCANNED) {
                let Ok(entry) = entry else { continue };
                let file_name = entry.file_name();
                let Some(name) = file_name
                    .to_str()
                    .filter(|name| is_valid_inbox_filename(name))
                else {
                    continue;
                };
                let path = entry.path();
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.is_file() {
                    candidates.push((meta.modified().unwrap_or(UNIX_EPOCH), name.to_owned(), path));
                }
            }
            candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            self.pending
                .extend(candidates.into_iter().map(|(_, _, path)| path));
        }
        let mut result = DrainResult::default();
        let mut seen = HashSet::new();
        for path in self
            .pending
            .drain(..self.pending.len().min(MAX_BATCHES_PER_DRAIN))
        {
            drain_batch(path, &roots, &mut seen, &mut result);
        }
        result.has_more = !self.pending.is_empty() || entries.peek().is_some();
        result
    }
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

pub(super) fn remove_batch_files(paths: &[PathBuf]) -> usize {
    paths.iter().filter(|path| remove_batch_file(path)).count()
}

#[cfg(test)]
pub(super) mod tests;
