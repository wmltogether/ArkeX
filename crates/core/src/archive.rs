//! Archives: zip, tar, gzip and 7z in Rust; RAR through bundled libarchive.
//! Background threads only (heavy file I/O).
//!
//! Split sets (`x.7z.001`, `x.zip.001`, and `x.zip` with `x.z01`...) are read as one file (`split`).
//! Every format's entries go through the same `safe_relative_path` and `write_new_file` below, so
//! the rules are the same for all of them.
//!
//! Safety rules:
//! - Every entry path is rechecked: absolute paths, `..` and drive letters are rejected (zip slip).
//!   Characters Windows forbids become `_`; reserved names (CON, NUL...) get a `_` prefix.
//! - **Existing files are never overwritten**: name clashes are skipped and counted.
//! - Symlinks, hard links and device files are skipped.
//! - Cancellable at any time; already extracted files are kept (as in Explorer) and the caller
//!   reports them.
//!
//! File names: valid UTF-8 is used as is, otherwise the caller's legacy decoder is used (the system
//! ANSI code page on Windows), so names in old non-UTF-8 zips stay readable.

use rust_i18n::t;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

mod compressed_tar;
mod dates;
mod gzip;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod libarchive;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
use libarchive as rar;
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod rar;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod rar_sums;
mod sevenz;
mod split;
mod zip_parallel;
mod zstd;

use split::Source;

/// Why an archive could not be extracted, compressed or listed.
///
/// Display is the localized, user-facing message (`archive.*` keys in `core.yml`). Cancellation is
/// not an error: it is reported through `cancelled` in the summaries.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    /// The destination archive already exists; compressing never overwrites.
    #[error("{}", t!("archive.exists", path = .path.display()))]
    Exists {
        /// The existing destination.
        path: PathBuf,
    },
    /// A folder or the archive file could not be created.
    #[error("{}", t!("archive.create_failed", path = .path.display(), error = .source))]
    Create {
        /// What was being created.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// The archive file could not be opened.
    #[error("{}", t!("archive.open_failed", error = .source))]
    Open {
        /// The archive.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// A part of a split archive (`x.7z.002`, `x.z01`...) isn't there.
    #[error("{}", t!("archive.missing_part", name = .path.display()))]
    MissingPart {
        /// The part that is missing.
        path: PathBuf,
    },
    /// An extracted file could not be written.
    #[error("{}", t!("archive.write_failed", path = .path.display(), error = .source))]
    Write {
        /// The file being written.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// An entry's data could not be read from the archive.
    #[error("{}", t!("archive.read_failed", name = .path.display(), error = .source))]
    Read {
        /// Where the entry was being extracted to.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// The file is not a valid zip.
    #[error("{}", t!("archive.not_zip", error = .source))]
    NotZip {
        /// Underlying error.
        #[source]
        source: zip::result::ZipError,
    },
    /// The file is not a valid tar.
    #[error("{}", t!("archive.not_tar", error = .source))]
    NotTar {
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// A zip entry is damaged.
    #[error("{}", t!("archive.corrupt", error = .source))]
    CorruptZip {
        /// Underlying error.
        #[source]
        source: zip::result::ZipError,
    },
    /// A tar entry is damaged.
    #[error("{}", t!("archive.corrupt", error = .source))]
    CorruptTar {
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// The zip writer failed while compressing.
    #[error("{}", t!("archive.zip_failed", error = .source))]
    Zip {
        /// Underlying error.
        #[source]
        source: zip::result::ZipError,
    },
    /// A source file could not be read while compressing.
    #[error("{}", t!("archive.zip_failed", error = .source))]
    ReadSource {
        /// The file being added.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// The zip being created could not be written.
    #[error("{}", t!("archive.zip_failed", error = .source))]
    WriteZip {
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// The file is not a valid 7z archive.
    #[error("{}", t!("archive.not_format", format = "7z", error = .source))]
    NotSevenZip {
        /// Underlying error.
        #[source]
        source: sevenz_rust2::Error,
    },
    /// A 7z entry is damaged (bad CRC, truncated stream...).
    #[error("{}", t!("archive.corrupt", error = .source))]
    CorruptSevenZip {
        /// Underlying error.
        #[source]
        source: sevenz_rust2::Error,
    },
    /// The archive (or an entry in it) is password-protected and no password was given.
    #[error("{}", t!("archive.encrypted"))]
    Encrypted,
    /// The password given doesn't open the archive (or the encrypted data is damaged: the two
    /// can't be told apart).
    #[error("{}", t!("archive.wrong_password"))]
    WrongPassword,
    /// The archive uses a compression method the reader doesn't implement.
    #[error("{}", t!("archive.unsupported_method", method = .method))]
    UnsupportedMethod {
        /// Method name as reported by the decoder.
        method: String,
    },
    /// The archive reader doesn't recognize the file as the expected format.
    #[error("{}", t!("archive.not_format", format = .format, error = .source))]
    NotSystemFormat {
        /// Format label.
        format: &'static str,
        /// What libarchive reported.
        #[source]
        source: LibarchiveError,
    },
    /// The archive reader failed in the middle of the archive.
    #[error("{}", t!("archive.corrupt", error = .source))]
    CorruptSystem {
        /// What libarchive reported.
        #[source]
        source: LibarchiveError,
    },
    /// An archive reader for this format is unavailable in this build.
    #[error("{}", t!("archive.reader_missing", format = .format))]
    SystemReaderMissing {
        /// Format label.
        format: &'static str,
    },
    /// The archive reader cannot read this format or compression method.
    #[error("{}", t!("archive.reader_unsupported", format = .format, error = .source))]
    SystemUnsupported {
        /// Format label.
        format: &'static str,
        /// What the reader reported.
        #[source]
        source: LibarchiveError,
    },
    /// [`list`] was given a stream for a kind that can only be read from a file
    /// ([`ArchiveKind::needs_path`]); use [`list_path`].
    #[error("{}", t!("archive.needs_file", format = .format))]
    NeedsFile {
        /// Format label.
        format: &'static str,
    },
}

/// An error reported by bundled libarchive.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct LibarchiveError {
    /// libarchive's status code.
    pub code: i32,
    /// The message as reported (libarchive's text is English, decoded from UTF-8 or the legacy decoder).
    pub message: String,
}

/// Archive format, detected from the file name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveKind {
    /// `.zip` (stored or deflate).
    Zip,
    /// Uncompressed `.tar`.
    Tar,
    /// Gzip-compressed tar (`.tar.gz`, `.tgz`).
    TarGz,
    /// A standalone gzip stream (`.gz`).
    Gzip,
    /// xz-compressed tar (`.tar.xz`, `.txz`).
    TarXz,
    /// bzip2-compressed tar (`.tar.bz2`, `.tbz2`, `.tbz`).
    TarBz2,
    /// Zstandard-compressed tar (`.tar.zst`, `.tzst`).
    TarZst,
    /// `.7z`, decoded in-process (sevenz-rust2).
    SevenZip,
    /// `.rar` (RAR4, RAR5 and the first volume of a split set).
    Rar,
}

impl ArchiveKind {
    /// Whether the archive reader needs a file path or gzip needs its source filename.
    pub const fn needs_path(self) -> bool {
        matches!(self, Self::Gzip | Self::Rar)
    }

    /// Short format name for messages.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
            Self::Gzip => "gzip",
            Self::TarXz => "tar.xz",
            Self::TarBz2 => "tar.bz2",
            Self::TarZst => "tar.zst",
            Self::SevenZip => "7z",
            Self::Rar => "RAR",
        }
    }
}

/// Supported extensions, longest first (`.tar.gz` must match before `.tar`).
const SUFFIXES: &[(&str, ArchiveKind)] = &[
    (".tar.gz", ArchiveKind::TarGz),
    (".tar.xz", ArchiveKind::TarXz),
    (".tar.bz2", ArchiveKind::TarBz2),
    (".tar.zst", ArchiveKind::TarZst),
    (".tbz2", ArchiveKind::TarBz2),
    (".tzst", ArchiveKind::TarZst),
    (".tgz", ArchiveKind::TarGz),
    (".txz", ArchiveKind::TarXz),
    (".tbz", ArchiveKind::TarBz2),
    (".zip", ArchiveKind::Zip),
    (".tar", ArchiveKind::Tar),
    (".rar", ArchiveKind::Rar),
    (".7z", ArchiveKind::SevenZip),
    (".gz", ArchiveKind::Gzip),
];

/// Most volumes looked for in a multi-volume RAR set.
const MAX_VOLUMES: u32 = 9999;

/// Case-insensitive suffix match (`get` avoids slicing inside a multibyte char).
fn suffix_len(name: &str) -> Option<(usize, ArchiveKind)> {
    if let Some(split) = byte_split(name) {
        // The set is opened from its first volume; the others aren't offered on their own.
        return (split.number == 1).then_some((split.suffix_len, split.kind));
    }
    let (len, kind) = SUFFIXES.iter().find_map(|(suffix, kind)| {
        let start = name.len().checked_sub(suffix.len())?;
        name.get(start..)?
            .eq_ignore_ascii_case(suffix)
            .then_some((suffix.len(), *kind))
    })?;
    if kind == ArchiveKind::Rar
        && let Some(part) = rar_part(&name[..name.len() - len])
    {
        // libarchive can only read a set from its first volume, so later parts aren't offered;
        // the folder name drops ".part1" too.
        return (part.number == 1).then_some((len + part.suffix_len, kind));
    }
    Some((len, kind))
}

/// The `.001` in `name.7z.001` or `name.zip.001`: 7-Zip's "split to volumes", one archive cut
/// into pieces.
#[derive(Debug, PartialEq, Eq)]
struct ByteSplit {
    kind: ArchiveKind,
    /// Length of `.7z.001`.
    suffix_len: usize,
    /// Length of the name up to the volume number.
    prefix_len: usize,
    /// Number of digits (`001` → 3), kept when naming the next volumes.
    width: usize,
    number: u32,
}

/// A plain `x.001` isn't one: it has to say what the pieces make.
fn byte_split(name: &str) -> Option<ByteSplit> {
    let dot = name.rfind('.')?;
    let digits = &name[dot + 1..];
    if !(3..=6).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let stem = &name[..dot];
    let (inner, kind) = [(".7z", ArchiveKind::SevenZip), (".zip", ArchiveKind::Zip)]
        .into_iter()
        .find(|(inner, _)| {
            stem.len()
                .checked_sub(inner.len())
                .and_then(|start| stem.get(start..))
                .is_some_and(|tail| tail.eq_ignore_ascii_case(inner))
        })?;
    Some(ByteSplit {
        kind,
        suffix_len: inner.len() + 1 + digits.len(),
        prefix_len: dot + 1,
        width: digits.len(),
        number: digits.parse().ok()?,
    })
}

/// The `.partN` in `name.partN.rar` (the stem passed here has `.rar` removed).
#[derive(Debug, PartialEq, Eq)]
struct RarPart {
    /// Length of `.partN`.
    suffix_len: usize,
    /// Number of digits (`part01` → 2), kept when naming the next volumes.
    width: usize,
    number: u32,
}

fn rar_part(stem: &str) -> Option<RarPart> {
    let dot = stem.rfind('.')?;
    let tail = &stem[dot + 1..];
    if !tail.get(..4)?.eq_ignore_ascii_case("part") {
        return None;
    }
    let digits = tail.get(4..)?;
    if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(RarPart {
        suffix_len: stem.len() - dot,
        width: digits.len(),
        number: digits.parse().ok()?,
    })
}

/// Byte range of the last run of ASCII digits in `stem` (at most 9 digits, so it fits a `u64`).
#[cfg(any(windows, target_os = "macos", target_os = "linux", test))]
fn last_digit_run(stem: &str) -> Option<(usize, usize)> {
    let bytes = stem.as_bytes();
    let end = bytes.iter().rposition(u8::is_ascii_digit)? + 1;
    let start = bytes[..end]
        .iter()
        .rposition(|b| !b.is_ascii_digit())
        .map_or(0, |i| i + 1);
    (end - start <= 9).then_some((start, end))
}

/// Every volume of the RAR set starting at `first` (`x.part1.rar`, `x.part2.rar`... or the older
/// `x.rar`, `x.r00`, `x.r01`...), in order and stopping at the first missing one. Just `first` for a
/// single-volume archive.
#[cfg(any(windows, target_os = "macos", target_os = "linux", test))]
fn rar_volumes(first: &Path) -> Vec<PathBuf> {
    let mut out = vec![first.to_path_buf()];
    let Some(name) = first.file_name().and_then(|n| n.to_str()) else {
        return out;
    };
    let Some(stem) = name.len().checked_sub(4).and_then(|cut| name.get(..cut)) else {
        return out;
    };
    let ext = &name[stem.len()..];
    let next_names: Box<dyn Iterator<Item = String>> = if let Some(part) = rar_part(stem) {
        let base = &stem[..stem.len() - part.suffix_len];
        // Keep the original spelling of ".part" (5 ASCII bytes).
        let word = &stem[base.len()..base.len() + 5];
        Box::new(
            (part.number + 1..=MAX_VOLUMES)
                .map(move |n| format!("{base}{word}{n:0width$}{ext}", width = part.width)),
        )
    } else {
        let old_style = first.with_file_name(format!("{stem}.r00"));
        match last_digit_run(stem) {
            // WinRAR's "last number + 1" naming, only when the old `.r00` set isn't there.
            Some((start, end)) if !old_style.is_file() => {
                let (head, tail) = (&stem[..start], &stem[end..]);
                let width = end - start;
                let number: u64 = stem[start..end].parse().unwrap_or(0);
                Box::new(
                    (number + 1..number + u64::from(MAX_VOLUMES))
                        .map(move |n| format!("{head}{n:0width$}{tail}{ext}")),
                )
            }
            _ => Box::new((0..100).map(move |n| format!("{stem}.r{n:02}"))),
        }
    };
    for next in next_names {
        let path = first.with_file_name(next);
        if !path.is_file() {
            break;
        }
        out.push(path);
    }
    out
}

/// Whether a file can be extracted, by name.
pub fn archive_kind(name: &str) -> Option<ArchiveKind> {
    suffix_len(name).map(|(_, kind)| kind)
}

/// Folder name for "Extract to <name>\": the archive name without its extension.
pub fn folder_name_for(archive_name: &str) -> String {
    let cut = suffix_len(archive_name).map_or(0, |(len, _)| len);
    let stem = archive_name[..archive_name.len() - cut].trim_end_matches(['.', ' ']);
    if stem.is_empty() {
        t!("archive.folder_fallback").into_owned()
    } else {
        stem.to_owned()
    }
}

/// Progress report passed to [`ExtractOptions::progress`] and [`CompressOptions::progress`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtractProgress {
    /// Progress and total (uncompressed size for zip and 7z; compressed bytes read for tar and the
    /// other compressed tar streams).
    pub done: u64,
    /// Final value of `done` (same unit).
    pub total: u64,
    /// Files written so far.
    pub files: u64,
}

/// Result of [`extract`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtractSummary {
    /// Files extracted.
    pub files: u64,
    /// Folder entries created (or already present).
    pub dirs: u64,
    /// Skipped because the destination already had that name (no overwrite).
    pub skipped_existing: u64,
    /// Skipped as unsafe path or unsupported type (links etc.).
    pub skipped_unsafe: u64,
    /// Stopped by `cancel`; files extracted before that are kept.
    pub cancelled: bool,
}

/// Callbacks and cancellation for [`extract`].
pub struct ExtractOptions<'a> {
    /// Set from another thread to stop as soon as possible.
    pub cancel: &'a AtomicBool,
    /// Called periodically from the extracting thread.
    pub progress: &'a (dyn Fn(ExtractProgress) + Sync),
    /// Decoder for non-UTF-8 names.
    pub decode_legacy: &'a (dyn Fn(&[u8]) -> String + Sync),
    /// Converts to local (year, month, day, hour, minute, second), as for [`CompressOptions`]: a
    /// zip may have its dates in local time only.
    pub local_time: &'a (dyn Fn(std::time::SystemTime) -> Option<[u16; 6]> + Sync),
    /// For a password-protected zip or 7z (#346); `None` until the user gives one.
    pub password: Option<&'a str>,
    /// Most threads a zip with many files is extracted on, this one included; 1 extracts entry
    /// by entry on this thread. Other formats always use one. The caller passes more only where
    /// writing in parallel pays (solid-state drives).
    pub workers: usize,
}

/// Extracts into `dest`, creating it if needed.
pub fn extract(
    archive: &Path,
    dest: &Path,
    kind: ArchiveKind,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    crate::fs::debug_assert_not_ui_thread("extract", archive);
    fs::create_dir_all(dest).map_err(|source| ArchiveError::Create {
        path: dest.to_path_buf(),
        source,
    })?;
    let file = File::open(archive).map_err(|source| ArchiveError::Open {
        path: archive.to_path_buf(),
        source,
    })?;
    match kind {
        ArchiveKind::Zip => extract_zip(Source::open(file, archive, kind)?, archive, dest, opts),
        ArchiveKind::Tar => {
            let total = file.metadata().map_or(0, |m| m.len());
            extract_tar(CountingReader::new(file), total, dest, opts)
        }
        ArchiveKind::TarGz | ArchiveKind::TarXz | ArchiveKind::TarBz2 | ArchiveKind::TarZst => {
            let total = file.metadata().map_or(0, |m| m.len());
            let counting = CountingReader::new(file);
            let read = counting.read_counter();
            let tar = compressed_tar::decode(kind, BufReader::new(counting))?;
            let summary = extract_tar_with_counter(
                tar,
                &|| read.load(Ordering::Relaxed),
                total,
                None,
                dest,
                opts,
            )?;
            if !summary.cancelled {
                (opts.progress)(ExtractProgress {
                    done: total,
                    total,
                    files: summary.files,
                });
            }
            Ok(summary)
        }
        ArchiveKind::Gzip => gzip::extract(file, archive, dest, opts),
        ArchiveKind::SevenZip => sevenz::extract(Source::open(file, archive, kind)?, dest, opts),
        ArchiveKind::Rar => {
            // Opened above only to report a missing or locked file the same way for every kind.
            drop(file);
            rar::extract(archive, dest, opts)
        }
    }
}

/// After extracting into a new folder: when the folder holds exactly one item and it is a folder
/// (an archive with a single top-level folder, #450), moves that folder's contents up into `dest`
/// and removes it, so the result isn't `name\name\`. Archives with several top-level items, or
/// with a single file, are left as they are. Returns whether anything moved. Only call it on a
/// folder that was empty before the extraction, so nothing the user already had is touched.
///
/// Renames only, on one volume, so it costs next to nothing. If it fails part way, everything is
/// still under `dest` (some of it one level down).
pub fn flatten_single_folder(dest: &Path) -> io::Result<bool> {
    let mut items = fs::read_dir(dest)?;
    let Some(only) = items.next().transpose()? else {
        return Ok(false);
    };
    if items.next().is_some() || !only.file_type()?.is_dir() {
        return Ok(false);
    }
    drop(items);
    let mut inner = only.path();
    let inner_name = only.file_name();
    let mut children = Vec::new();
    for child in fs::read_dir(&inner)? {
        children.push(child?.file_name());
    }
    // A child named like its folder (`a\a`) would be in the way of moving it up; the folder
    // steps aside first. Otherwise the folder itself is never renamed, which a scanner holding
    // a file inside could refuse.
    let clash = children
        .iter()
        .any(|c| c.to_string_lossy().to_lowercase() == inner_name.to_string_lossy().to_lowercase());
    if clash {
        let aside = dest.join(format!("{}.arke-flatten", inner_name.to_string_lossy()));
        fs::rename(&inner, &aside)?;
        inner = aside;
    }
    for name in &children {
        fs::rename(inner.join(name), dest.join(name))?;
    }
    fs::remove_dir(&inner)?;
    Ok(true)
}

// ───────────────────────── Compress ─────────────────────────

/// Result of compressing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompressSummary {
    /// Files added.
    pub files: u64,
    /// Folders added.
    pub dirs: u64,
    /// Skipped links and unreadable items.
    pub skipped: u64,
    /// Cancelled by the user (no partial archive is left).
    pub cancelled: bool,
}

/// Callbacks and cancellation for compressing.
pub struct CompressOptions<'a> {
    /// Set from another thread to stop; the partial archive is deleted.
    pub cancel: &'a AtomicBool,
    /// Progress in bytes compressed / total (same `ExtractProgress` type, shared by the toast).
    pub progress: &'a (dyn Fn(ExtractProgress) + Sync),
    /// Converts a modified time to local (year, month, day, hour, minute, second); zip stores local
    /// time.
    pub local_time: &'a (dyn Fn(std::time::SystemTime) -> Option<[u16; 6]> + Sync),
}

/// One item to put in the archive.
enum Entry {
    Dir {
        name: String,
        modified: Option<std::time::SystemTime>,
    },
    File {
        path: PathBuf,
        name: String,
        size: u64,
        modified: Option<std::time::SystemTime>,
    },
}

/// Compresses `sources` (files and folders in one folder) into `dest` (.zip).
///
/// - Writes to `dest.partial` and renames on success; deleted on cancel or failure, so no
///   broken archive is left behind.
/// - Fails if `dest` exists (no overwrite); the caller picks a unique name first.
/// - Links and junctions are skipped and counted, never followed (no whole drives or cycles).
pub fn compress(
    sources: &[PathBuf],
    dest: &Path,
    opts: &CompressOptions<'_>,
) -> Result<CompressSummary, ArchiveError> {
    crate::fs::debug_assert_not_ui_thread("compress", dest);
    let mut summary = CompressSummary::default();
    let mut entries = Vec::new();
    #[cfg(target_os = "macos")]
    let mut system_paths = crate::entry::macos::SystemPaths::default();
    for source in sources {
        let Some(name) = source.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        collect(
            source,
            &name,
            &mut entries,
            &mut summary,
            opts.cancel,
            #[cfg(target_os = "macos")]
            &mut system_paths,
        );
    }
    if opts.cancel.load(Ordering::Relaxed) {
        summary.cancelled = true;
        return Ok(summary);
    }
    let total: u64 = entries
        .iter()
        .map(|e| match e {
            Entry::File { size, .. } => *size,
            Entry::Dir { .. } => 0,
        })
        .sum();
    if dest.exists() {
        return Err(ArchiveError::Exists {
            path: dest.to_path_buf(),
        });
    }
    let partial = dest.with_extension("zip.partial");
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)
        .map_err(|source| ArchiveError::Create {
            path: partial.clone(),
            source,
        })?;
    let result = write_zip(file, &entries, total, &mut summary, opts);
    match result {
        Ok(()) if !summary.cancelled => {
            fs::rename(&partial, dest).map_err(|source| {
                let _ = fs::remove_file(&partial);
                ArchiveError::Create {
                    path: dest.to_path_buf(),
                    source,
                }
            })?;
            Ok(summary)
        }
        Ok(()) => {
            let _ = fs::remove_file(&partial);
            Ok(summary)
        }
        Err(e) => {
            let _ = fs::remove_file(&partial);
            Err(e)
        }
    }
}

/// Lists items under `path` to compress (names `/`-separated, relative to the source's folder).
fn collect(
    path: &Path,
    name: &str,
    out: &mut Vec<Entry>,
    summary: &mut CompressSummary,
    cancel: &AtomicBool,
    #[cfg(target_os = "macos")] system_paths: &mut crate::entry::macos::SystemPaths,
) {
    if cancel.load(Ordering::Relaxed)
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(crate::entry::is_archive_junk)
    {
        return;
    }
    #[cfg(target_os = "macos")]
    if system_paths.contains(path) {
        return;
    }
    // symlink_metadata: don't follow links (junctions and symlinks both count as links).
    let Ok(meta) = fs::symlink_metadata(path) else {
        summary.skipped += 1;
        return;
    };
    if meta.file_type().is_symlink() || is_reparse_point(&meta) {
        summary.skipped += 1;
        return;
    }
    if meta.is_dir() {
        out.push(Entry::Dir {
            name: format!("{name}/"),
            modified: meta.modified().ok(),
        });
        let Ok(read) = fs::read_dir(path) else {
            summary.skipped += 1;
            return;
        };
        let mut children: Vec<_> = read.filter_map(Result::ok).collect();
        children.sort_by_key(fs::DirEntry::file_name);
        for child in children {
            let child_name = format!("{name}/{}", child.file_name().to_string_lossy());
            collect(
                &child.path(),
                &child_name,
                out,
                summary,
                cancel,
                #[cfg(target_os = "macos")]
                system_paths,
            );
        }
    } else {
        out.push(Entry::File {
            path: path.to_path_buf(),
            name: name.to_owned(),
            size: meta.len(),
            modified: meta.modified().ok(),
        });
    }
}

#[cfg(windows)]
fn is_reparse_point(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_: &fs::Metadata) -> bool {
    false
}

/// Stores the local modified time (zip format); falls back to the default if conversion fails.
fn with_time(
    options: zip::write::SimpleFileOptions,
    modified: Option<std::time::SystemTime>,
    opts: &CompressOptions<'_>,
) -> zip::write::SimpleFileOptions {
    if let Some([y, mo, d, h, mi, se]) = modified.and_then(|m| (opts.local_time)(m))
        && let (Ok(mo), Ok(d), Ok(h), Ok(mi), Ok(se)) = (
            u8::try_from(mo),
            u8::try_from(d),
            u8::try_from(h),
            u8::try_from(mi),
            u8::try_from(se),
        )
        && let Ok(time) = zip::DateTime::from_date_and_time(y, mo, d, h, mi, se)
    {
        options.last_modified_time(time)
    } else {
        options
    }
}

/// Extensions of formats that are already compressed (images, video, audio, archives, Office and
/// similar zip containers). Deflating them costs time and saves next to nothing, so they are
/// stored. Lowercase, without the dot. PDF is left out on purpose: some are mostly text.
const PRECOMPRESSED: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "avif", "mp4", "m4v", "mkv", "mov", "avi",
    "webm", "wmv", "mp3", "aac", "m4a", "ogg", "opus", "flac", "wma", "zip", "7z", "rar", "gz",
    "tgz", "bz2", "xz", "zst", "lz4", "docx", "xlsx", "pptx", "odt", "ods", "odp", "epub", "jar",
    "apk", "msix", "whl", "nupkg",
];

/// Bytes of a file tried with deflate to see if it is worth compressing.
const SAMPLE_LEN: usize = 64 * 1024;

/// The deflated sample must be at least this much smaller (here 5%) for a file to be deflated.
const MIN_SAVING_PERCENT: usize = 5;

/// The entry's name ends in an extension of an already compressed format.
fn is_precompressed(name: &str) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    PRECOMPRESSED.iter().any(|e| ext.eq_ignore_ascii_case(e))
}

/// Whether deflate saves enough on `sample` (the start of a file) to be worth it.
fn compresses_well(sample: &[u8]) -> bool {
    use flate2::Compression;
    use flate2::write::DeflateEncoder;
    let mut enc = DeflateEncoder::new(Vec::with_capacity(sample.len() / 2), Compression::fast());
    if enc.write_all(sample).is_err() {
        return true;
    }
    let Ok(out) = enc.finish() else {
        return true;
    };
    out.len() * 100 <= sample.len() * (100 - MIN_SAVING_PERCENT)
}

/// Reads the first [`SAMPLE_LEN`] bytes of `src` into `buf` and judges them with
/// [`compresses_well`], then rewinds. Anything that goes wrong answers `true`, which is what
/// happened to every file before.
fn samples_well(src: &mut File, buf: &mut [u8]) -> bool {
    use std::io::{Seek, SeekFrom};
    let len = SAMPLE_LEN.min(buf.len());
    let mut got = 0;
    while got < len {
        match src.read(&mut buf[got..len]) {
            Ok(0) | Err(_) => break,
            Ok(n) => got += n,
        }
    }
    if src.seek(SeekFrom::Start(0)).is_err() {
        return true;
    }
    got == 0 || compresses_well(&buf[..got])
}

fn write_zip(
    file: File,
    entries: &[Entry],
    total: u64,
    summary: &mut CompressSummary,
    opts: &CompressOptions<'_>,
) -> Result<(), ArchiveError> {
    use zip::write::SimpleFileOptions;
    let zip_err = |source| ArchiveError::Zip { source };
    let write_err = |source| ArchiveError::WriteZip { source };
    let mut zip = zip::ZipWriter::new(BufWriter::new(file));
    let base = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let mut done = 0u64;
    let mut buf = vec![0u8; 256 * 1024];
    for entry in entries {
        if opts.cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            return Ok(());
        }
        match entry {
            Entry::Dir { name, modified } => {
                zip.add_directory(name.as_str(), with_time(base, *modified, opts))
                    .map_err(zip_err)?;
                summary.dirs += 1;
            }
            Entry::File {
                path,
                name,
                size,
                modified,
            } => {
                let Ok(mut src) = File::open(path) else {
                    summary.skipped += 1;
                    continue;
                };
                let method = if is_precompressed(name)
                    || (*size >= SAMPLE_LEN as u64 && !samples_well(&mut src, &mut buf))
                {
                    zip::CompressionMethod::Stored
                } else {
                    zip::CompressionMethod::Deflated
                };
                let options = with_time(
                    base.compression_method(method)
                        .large_file(*size >= u64::from(u32::MAX)),
                    *modified,
                    opts,
                );
                zip.start_file(name.as_str(), options).map_err(zip_err)?;
                loop {
                    if opts.cancel.load(Ordering::Relaxed) {
                        summary.cancelled = true;
                        return Ok(());
                    }
                    let n = src
                        .read(&mut buf)
                        .map_err(|source| ArchiveError::ReadSource {
                            path: path.clone(),
                            source,
                        })?;
                    if n == 0 {
                        break;
                    }
                    zip.write_all(&buf[..n]).map_err(write_err)?;
                    done += n as u64;
                    (opts.progress)(ExtractProgress {
                        done,
                        total,
                        files: summary.files,
                    });
                }
                summary.files += 1;
            }
        }
    }
    let mut out = zip.finish().map_err(zip_err)?;
    out.flush().map_err(write_err)?;
    Ok(())
}

/// One item in an archive (for previews).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveItem {
    /// Path in the archive (`/`-separated, no trailing `/` for folders).
    pub path: String,
    /// Uncompressed size in bytes (0 for folders).
    pub size: u64,
    /// Folder entry.
    pub is_dir: bool,
    /// Compressed size in bytes where the format stores it per entry.
    pub compressed_size: Option<u64>,
    /// Modified time as seconds since the Unix epoch where the format supplies it.
    pub modified: Option<i64>,
    /// The format's own entry ordinal where reading one entry needs it (ZIP).
    pub entry_index: Option<usize>,
}

/// Archive contents listing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchiveListing {
    /// First `max` items in archive order ([`Self::into_tree_order`] sorts them for display).
    pub items: Vec<ArchiveItem>,
    /// Files counted (all of them only if `complete`).
    pub files: usize,
    /// Folders counted (all of them only if `complete`).
    pub dirs: usize,
    /// Total uncompressed size.
    pub size: u64,
    /// Whether the whole archive was read (tar needs a full read for totals; we stop when there are
    /// too many).
    pub complete: bool,
}

impl ArchiveListing {
    /// Counts `item` and keeps it if fewer than `max` are kept.
    fn push(&mut self, item: ArchiveItem, max: usize) {
        if item.path.split('/').any(crate::entry::is_archive_junk) {
            return;
        }
        if item.is_dir {
            self.dirs += 1;
        } else {
            self.files += 1;
            self.size = self.size.saturating_add(item.size);
        }
        if self.items.len() < max {
            self.items.push(item);
        }
    }

    /// Whether streaming listers should stop (the totals are then incomplete).
    const fn is_full(&self, max: usize) -> bool {
        self.files + self.dirs >= max
    }

    /// Puts the kept items in tree order, like File Explorer's folder tree: each folder right
    /// before its contents, folders before files at every level, names in natural order. Archives
    /// store entries in whatever order they were added (often a folder's files before the folder
    /// itself, or no folder records at all), so folders that only appear in paths are added too.
    #[must_use]
    pub fn into_tree_order(mut self) -> Self {
        let mut known: std::collections::HashSet<String> = self
            .items
            .iter()
            .filter(|i| i.is_dir)
            .map(|i| i.path.clone())
            .collect();
        let mut implied = Vec::new();
        for item in &self.items {
            let mut end = 0;
            while let Some(slash) = item.path[end..].find('/') {
                end += slash;
                let parent = &item.path[..end];
                if !parent.is_empty() && known.insert(parent.to_owned()) {
                    implied.push(ArchiveItem {
                        path: parent.to_owned(),
                        size: 0,
                        is_dir: true,
                        compressed_size: None,
                        modified: None,
                        entry_index: None,
                    });
                }
                end += 1;
            }
        }
        self.dirs += implied.len();
        self.items.extend(implied);
        let mut keyed: Vec<(Vec<String>, ArchiveItem)> = self
            .items
            .into_iter()
            .map(|item| {
                let parts = item.path.split('/').map(str::to_lowercase).collect();
                (parts, item)
            })
            .collect();
        keyed.sort_by(|(a, x), (b, y)| tree_cmp(a, x, b, y));
        self.items = keyed.into_iter().map(|(_, item)| item).collect();
        self
    }
}

/// Tree order of two archive items, given their lowercased path components.
fn tree_cmp(a: &[String], x: &ArchiveItem, b: &[String], y: &ArchiveItem) -> std::cmp::Ordering {
    let x_raw: Vec<&str> = x.path.split('/').collect();
    let y_raw: Vec<&str> = y.path.split('/').collect();
    for (k, (pa, pb)) in a.iter().zip(b).enumerate() {
        // A component is a folder when more follow it, or when it ends a folder's own path.
        let a_dir = k + 1 < a.len() || x.is_dir;
        let b_dir = k + 1 < b.len() || y.is_dir;
        let order = b_dir
            .cmp(&a_dir)
            .then_with(|| crate::sort::natural_cmp(pa, pb))
            .then_with(|| x_raw[k].cmp(y_raw[k]));
        if order.is_ne() {
            return order;
        }
    }
    // One path contains the other: the folder comes before what's in it.
    a.len().cmp(&b.len())
}

/// A raw entry name for display: UTF-8 or the legacy code page, `/`-separated, no trailing `/`.
fn display_name(raw: &[u8], decode_legacy: &dyn Fn(&[u8]) -> String) -> String {
    let name = match std::str::from_utf8(raw) {
        Ok(s) => s.to_owned(),
        Err(_) => decode_legacy(raw),
    };
    name.replace('\\', "/").trim_end_matches('/').to_owned()
}

/// ZIP states whether a name is UTF-8 or uses the legacy code page in its general-purpose flags.
fn display_zip_name(raw: &[u8], flags: u16, decode_legacy: &dyn Fn(&[u8]) -> String) -> String {
    let name = if flags & 0x0800 != 0 {
        String::from_utf8_lossy(raw).into_owned()
    } else {
        decode_legacy(raw)
    };
    name.replace('\\', "/").trim_end_matches('/').to_owned()
}

/// Lists an archive file of any kind without extracting it; see [`list`].
pub fn list_path(
    kind: ArchiveKind,
    path: &Path,
    max: usize,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> Result<ArchiveListing, ArchiveError> {
    crate::fs::debug_assert_not_ui_thread("list_path", path);
    if kind == ArchiveKind::Rar {
        return rar::list(path, max, decode_legacy);
    }
    let file = File::open(path).map_err(|source| ArchiveError::Open {
        path: path.to_path_buf(),
        source,
    })?;
    if kind == ArchiveKind::Gzip {
        return gzip::list(file, path, max);
    }
    // Split sets are read as one file. The other kinds go through `Source` too, so the zip and 7z
    // readers aren't compiled a second time for a plain file.
    let source = if matches!(kind, ArchiveKind::Zip | ArchiveKind::SevenZip) {
        Source::open(file, path, kind)?
    } else {
        Source::Plain(file)
    };
    list(kind, BufReader::new(source), max, decode_legacy)
}

/// Lists archive contents without extracting. zip and 7z read only their directory; tar
/// stops at item `max`. Kinds that [need a path](ArchiveKind::needs_path) fail with
/// [`ArchiveError::NeedsFile`]; use [`list_path`] for those.
pub fn list(
    kind: ArchiveKind,
    reader: impl Read + io::Seek + 'static,
    max: usize,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> Result<ArchiveListing, ArchiveError> {
    let mut listing = ArchiveListing::default();
    let push = |listing: &mut ArchiveListing, item: ArchiveItem| listing.push(item, max);
    match kind {
        ArchiveKind::Zip => {
            let mut zip =
                zip::ZipArchive::new(reader).map_err(|source| ArchiveError::NotZip { source })?;
            for i in 0..zip.len() {
                let entry = zip
                    .by_index_raw(i)
                    .map_err(|source| ArchiveError::CorruptZip { source })?;
                let item = ArchiveItem {
                    path: display_zip_name(entry.name_raw(), entry.flags().as_u16(), decode_legacy),
                    size: entry.size(),
                    is_dir: entry.is_dir(),
                    compressed_size: Some(entry.compressed_size()),
                    modified: entry.last_modified().and_then(|t| {
                        let days = crate::time::days_from_civil(
                            i64::from(t.year()),
                            i64::from(t.month()),
                            i64::from(t.day()),
                        );
                        days.checked_mul(86_400)?
                            .checked_add(i64::from(t.hour()) * 3600)
                            .and_then(|v| v.checked_add(i64::from(t.minute()) * 60))
                            .and_then(|v| v.checked_add(i64::from(t.second())))
                    }),
                    entry_index: Some(i),
                };
                push(&mut listing, item);
            }
            listing.complete = true;
        }
        ArchiveKind::Tar => return list_tar(reader, max, decode_legacy, false),
        ArchiveKind::TarGz | ArchiveKind::TarXz | ArchiveKind::TarBz2 | ArchiveKind::TarZst => {
            let tar = compressed_tar::decode(kind, BufReader::new(reader))?;
            return list_tar(tar, max, decode_legacy, kind != ArchiveKind::TarGz);
        }
        ArchiveKind::SevenZip => return sevenz::list(reader, max, decode_legacy),
        ArchiveKind::Gzip | ArchiveKind::Rar => {
            return Err(ArchiveError::NeedsFile {
                format: kind.label(),
            });
        }
    }
    Ok(listing)
}

/// Lists a tar stream, stopping at item `max`.
fn list_tar(
    reader: impl Read,
    max: usize,
    decode_legacy: &dyn Fn(&[u8]) -> String,
    regular_only: bool,
) -> Result<ArchiveListing, ArchiveError> {
    let mut archive = tar::Archive::new(reader);
    let entries = archive
        .entries()
        .map_err(|source| ArchiveError::NotTar { source })?;
    let mut listing = ArchiveListing {
        complete: true,
        ..ArchiveListing::default()
    };
    for entry in entries {
        if listing.is_full(max) {
            listing.complete = false;
            break;
        }
        let entry = entry.map_err(|source| ArchiveError::CorruptTar { source })?;
        let kind = entry.header().entry_type();
        let is_dir = kind == tar::EntryType::Directory;
        if regular_only && !is_dir && !kind.is_file() && kind != tar::EntryType::Continuous {
            continue;
        }
        let item = ArchiveItem {
            path: display_name(&entry.path_bytes(), decode_legacy),
            size: entry.header().size().unwrap_or(0),
            is_dir,
            compressed_size: None,
            modified: entry
                .header()
                .mtime()
                .ok()
                .and_then(|time| i64::try_from(time).ok()),
            entry_index: None,
        };
        listing.push(item, max);
    }
    Ok(listing)
}

/// Turns a name inside an archive into a safe relative path; `None` if unsafe.
pub fn safe_relative_path(raw: &[u8], decode_legacy: &dyn Fn(&[u8]) -> String) -> Option<PathBuf> {
    let name = match std::str::from_utf8(raw) {
        Ok(s) => s.to_owned(),
        Err(_) => decode_legacy(raw),
    };
    safe_relative_decoded_path(&name)
}

fn safe_relative_decoded_path(name: &str) -> Option<PathBuf> {
    if name.contains('\0') {
        return None;
    }
    let unified = name.replace('\\', "/");
    if unified.starts_with('/') {
        return None;
    }
    let mut out = PathBuf::new();
    for part in unified.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            // A drive letter or alternate data stream (`C:`, `a:stream`) would escape the
            // destination on Windows.
            p if p.len() >= 2 && p.as_bytes()[1] == b':' && out.as_os_str().is_empty() => {
                return None;
            }
            p => out.push(sanitize_component(p)),
        }
    }
    if out.as_os_str().is_empty() {
        return None;
    }
    // Final check: plain relative components only.
    out.components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then_some(out)
}

fn sanitize_component(part: &str) -> String {
    let mut s: String = part
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    while s.ends_with(['.', ' ']) {
        s.pop();
    }
    if s.is_empty() {
        s.push('_');
    }
    if crate::path::validate_file_name(&s).is_err() {
        // Only reserved names (CON, NUL, COM1...) are left.
        s.insert(0, '_');
    }
    s
}

fn cancelled(opts: &ExtractOptions<'_>) -> bool {
    opts.cancel.load(Ordering::Relaxed)
}

/// What became of one file of an archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Written {
    Done,
    /// Something by that name was there already; it is left alone.
    Exists,
    /// The job was cancelled partway; the part written is gone again.
    Cancelled,
}

impl Written {
    /// Counts it in `summary` (a cancelled file counts as neither).
    pub(super) const fn count(self, summary: &mut ExtractSummary) {
        match self {
            Self::Done => summary.files += 1,
            Self::Exists => summary.skipped_existing += 1,
            Self::Cancelled => {}
        }
    }
}

/// Where entries go in a destination that may hold things already: never into or over a link that
/// is there. The destination itself may be one.
struct Places<'a> {
    dest: &'a Path,
    /// What the destination held at the start, ASCII lowercase: an entry under any other name
    /// needs no look at the disk.
    there: std::collections::HashSet<String>,
    /// The last folder found to be no link, so its other entries only look at themselves.
    plain: std::cell::RefCell<Option<PathBuf>>,
    /// The folders made, with the dates they are to get.
    folders: std::cell::RefCell<Vec<(PathBuf, std::time::SystemTime)>>,
}

impl<'a> Places<'a> {
    fn new(dest: &'a Path) -> Self {
        let there = fs::read_dir(dest).map_or_default(|items| {
            items
                .flatten()
                .map(|item| item.file_name().to_string_lossy().to_ascii_lowercase())
                .collect()
        });
        Self {
            dest,
            there,
            plain: std::cell::RefCell::default(),
            folders: std::cell::RefCell::default(),
        }
    }

    /// [`safe_relative_path`] of an entry, unless something on the way there is a link.
    fn relative(&self, raw: &[u8], decode_legacy: &dyn Fn(&[u8]) -> String) -> Option<PathBuf> {
        self.relative_decoded(&display_name(raw, decode_legacy))
    }

    /// [`Self::relative`] for ZIP entries, whose header states whether the name is UTF-8.
    fn relative_zip(
        &self,
        raw: &[u8],
        flags: u16,
        decode_legacy: &dyn Fn(&[u8]) -> String,
    ) -> Option<PathBuf> {
        self.relative_decoded(&display_zip_name(raw, flags, decode_legacy))
    }

    fn relative_decoded(&self, name: &str) -> Option<PathBuf> {
        safe_relative_decoded_path(name).filter(|rel| {
            !rel.components().any(|part| {
                part.as_os_str()
                    .to_str()
                    .is_some_and(crate::entry::is_archive_junk)
            }) && self.clear(rel)
        })
    }

    fn clear(&self, rel: &Path) -> bool {
        let Some(first) = rel.iter().next().map(|n| n.to_string_lossy()) else {
            return true;
        };
        // Windows finds an item by its short name (`LONGNA~1`) too, and has case rules of its own
        // for other letters: those are looked up.
        let listed = first.is_ascii() && !first.contains('~');
        if listed && !self.there.contains(&first.to_ascii_lowercase()) {
            return true;
        }
        let link = |path: &Path| fs::symlink_metadata(path).map(|m| m.is_symlink());
        let parent = rel.parent().unwrap_or(rel);
        if self.plain.borrow().as_deref() != Some(parent) {
            let mut at = self.dest.to_path_buf();
            for name in parent {
                at.push(name);
                match link(&at) {
                    Ok(true) => return false,
                    Ok(false) => {}
                    // Not there yet, so nothing below it is either.
                    Err(_) => return true,
                }
            }
            *self.plain.borrow_mut() = Some(parent.to_path_buf());
        }
        !link(&self.dest.join(rel)).unwrap_or(false)
    }

    /// Whether the folder `rel` is one the extraction makes: nothing was there by the name of the
    /// topmost folder it is in (or it is itself).
    fn makes(&self, rel: &Path) -> bool {
        rel.iter().next().is_some_and(|first| {
            let first = first.to_string_lossy().to_ascii_lowercase();
            !self.there.contains(&first)
        })
    }

    /// The folder `rel` gets this date at the end ([`Self::set_folder_dates`]), unless it was
    /// there before.
    fn date_folder(&self, rel: PathBuf, modified: Option<std::time::SystemTime>) {
        if let Some(time) = modified.filter(|_| self.makes(&rel)) {
            self.folders.borrow_mut().push((rel, time));
        }
    }

    /// Call once everything is extracted.
    fn set_folder_dates(&self) {
        dates::set_folders(self.dest, &self.folders.borrow());
    }
}

/// How much room is left for the user on the drive holding an existing folder. Core can't ask the
/// system, so the app says how ([`set_free_space`]); not knowing never stops an extraction.
static FREE_SPACE: std::sync::OnceLock<fn(&Path) -> Option<u64>> = std::sync::OnceLock::new();

/// Tells extraction how to learn the room left on a drive (the app, once at startup).
pub fn set_free_space(free_space: fn(&Path) -> Option<u64>) {
    let _ = FREE_SPACE.set(free_space);
}

/// Room an extraction leaves on its drive: it stops rather than fill the drive, which would leave
/// Windows and every other program without room.
const SPACE_RESERVE: u64 = 256 * 1024 * 1024;
/// How often the room left is asked about while writing: each thread after this many bytes,
/// whichever entries they went to. Asking for every one of many small files would slow them down.
const SPACE_CHECK_EVERY: u64 = 64 * 1024 * 1024;

thread_local! {
    /// Bytes this thread wrote since it last asked about the room left.
    static SINCE_SPACE_CHECK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Whether the drive holding `dir` has room for `more` bytes and [`SPACE_RESERVE`] besides;
/// `true` when that isn't known.
fn has_room(dir: &Path, more: u64) -> bool {
    FREE_SPACE
        .get()
        .and_then(|free_space| free_space(dir))
        .is_none_or(|free| free >= more.saturating_add(SPACE_RESERVE))
}

/// The system's "disk full" error, in the system's words.
fn disk_full() -> io::Error {
    /// `ERROR_DISK_FULL` on Windows, `ENOSPC` elsewhere.
    const DISK_FULL: i32 = if cfg!(windows) { 112 } else { 28 };
    io::Error::from_raw_os_error(DISK_FULL)
}

/// Writes a file, skipping it if the destination exists. `expected`: the entry's size, when the
/// archive states it reliably; fewer bytes means it broke off, more that it isn't what it says.
/// Stops when the drive would be left without room ([`has_room`]). `modified`: the entry's date.
fn write_new_file(
    path: &Path,
    mut reader: impl Read,
    expected: Option<u64>,
    modified: Option<std::time::SystemTime>,
    on_bytes: &mut dyn FnMut(u64),
    opts: &ExtractOptions<'_>,
) -> Result<Written, ArchiveError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| ArchiveError::Create {
            path: parent.to_path_buf(),
            source,
        })?;
        // A big entry is asked about before it starts; smaller ones as they are written.
        if expected.is_some_and(|size| size >= SPACE_CHECK_EVERY)
            && !has_room(parent, expected.unwrap_or(0))
        {
            return Err(ArchiveError::Write {
                path: path.to_path_buf(),
                source: disk_full(),
            });
        }
    }
    // create_new: atomic create-if-absent, never overwrites the user's file.
    let file = match File::options().write(true).create_new(true).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(Written::Exists),
        Err(source) => {
            return Err(ArchiveError::Write {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let copied = copy_entry(&file, path, &mut reader, expected, on_bytes, opts);
    if matches!(copied, Ok(true)) {
        dates::set_file(&file, modified);
    }
    drop(file);
    match copied {
        Ok(true) => Ok(Written::Done),
        Ok(false) => {
            let _ = fs::remove_file(path);
            Ok(Written::Cancelled)
        }
        Err(e) => {
            let _ = fs::remove_file(path);
            Err(e)
        }
    }
}

/// Copies one entry into the new `file`. `Ok(false)`: cancelled before the end.
fn copy_entry(
    file: &File,
    path: &Path,
    reader: &mut impl Read,
    expected: Option<u64>,
    on_bytes: &mut dyn FnMut(u64),
    opts: &ExtractOptions<'_>,
) -> Result<bool, ArchiveError> {
    let mut out = BufWriter::new(file);
    let mut buf = vec![0u8; 256 * 1024];
    let mut written = 0u64;
    let dir = path.parent().unwrap_or(path);
    loop {
        if cancelled(opts) {
            return Ok(false);
        }
        let n = reader.read(&mut buf).map_err(|source| ArchiveError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        if n == 0 {
            break;
        }
        if expected.is_some_and(|size| written + n as u64 > size) {
            return Err(ArchiveError::Read {
                path: path.to_path_buf(),
                source: io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the item is bigger than the archive says",
                ),
            });
        }
        let since = SINCE_SPACE_CHECK.get() + n as u64;
        if since >= SPACE_CHECK_EVERY {
            SINCE_SPACE_CHECK.set(0);
            if !has_room(dir, 0) {
                return Err(ArchiveError::Write {
                    path: path.to_path_buf(),
                    source: disk_full(),
                });
            }
        } else {
            SINCE_SPACE_CHECK.set(since);
        }
        out.write_all(&buf[..n])
            .map_err(|source| ArchiveError::Write {
                path: path.to_path_buf(),
                source,
            })?;
        written += n as u64;
        on_bytes(n as u64);
    }
    // A tar stream that ends early just reads as the end of the entry.
    if expected.is_some_and(|size| written < size) {
        return Err(ArchiveError::Read {
            path: path.to_path_buf(),
            source: io::ErrorKind::UnexpectedEof.into(),
        });
    }
    out.flush().map_err(|source| ArchiveError::Write {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(true)
}

/// What the first pass learns about a zip entry, from the central directory alone.
#[derive(Default)]
struct ZipEntryInfo {
    /// Needs the password (folders never do).
    encrypted: bool,
    /// Its compression method's id, to name one Arke can't read.
    method: u16,
    /// Where it goes under the destination; `None` for a name that isn't safe.
    rel: Option<PathBuf>,
    /// A folder entry.
    dir: bool,
    /// ... of a folder that isn't there before the extraction ([`Places::makes`]).
    makes: bool,
}

/// What became of one zip entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ZipOutcome {
    /// Unsafe name or a link: skipped.
    Unsafe,
    /// A folder, made (or already there), and the date it is to get.
    Dir(Option<std::time::SystemTime>),
    File(Written),
}

impl ZipOutcome {
    const fn count(self, summary: &mut ExtractSummary) {
        match self {
            Self::Unsafe => summary.skipped_unsafe += 1,
            Self::Dir(_) => summary.dirs += 1,
            Self::File(written) => written.count(summary),
        }
    }

    /// The folder of entry `info` and the date it is to get, for [`dates::set_folders`].
    fn folder_date(self, info: &ZipEntryInfo) -> Option<(PathBuf, std::time::SystemTime)> {
        match self {
            Self::Dir(Some(time)) => Some((info.rel.clone()?, time)),
            _ => None,
        }
    }
}

fn extract_zip(
    source: Source,
    archive: &Path,
    dest: &Path,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    let reopen = source.reopen_handle(archive);
    let mut zip = zip::ZipArchive::new(BufReader::new(source))
        .map_err(|source| ArchiveError::NotZip { source })?;
    let mut progress = ExtractProgress::default();
    let places = Places::new(dest);
    let entries: Vec<ZipEntryInfo> = (0..zip.len())
        .map(|i| {
            let Ok(entry) = zip.by_index_data(i) else {
                return ZipEntryInfo::default();
            };
            progress.total = progress.total.saturating_add(entry.size());
            #[expect(
                deprecated,
                reason = "the number names the methods the crate has no constant for"
            )]
            let method = entry.compression().to_u16();
            let rel =
                places.relative_zip(entry.name_raw(), entry.flags().as_u16(), opts.decode_legacy);
            ZipEntryInfo {
                encrypted: entry.encrypted() && !entry.is_dir(),
                method,
                dir: entry.is_dir(),
                makes: entry.is_dir() && rel.as_ref().is_some_and(|rel| places.makes(rel)),
                rel,
            }
        })
        .collect();
    // A password-protected entry: ask for the password instead of calling the archive damaged
    // (#282), and check it against every such entry (each has its own check value, read without
    // decoding anything) before anything is written, so a mixed archive isn't left half extracted.
    if entries.iter().any(|e| e.encrypted) {
        let password = opts.password.ok_or(ArchiveError::Encrypted)?;
        for (i, entry) in entries.iter().enumerate().filter(|(_, e)| e.encrypted) {
            zip.by_index_decrypt(i, password.as_bytes())
                .map_err(|source| zip_error(source, true, entry.method))?;
        }
    }
    (opts.progress)(progress);
    let workers = zip_parallel::workers(&entries, opts.workers);
    if workers > 1 {
        return zip_parallel::extract(zip, &reopen, &entries, dest, opts, progress, workers);
    }
    let mut summary = ExtractSummary::default();
    let mut folders = Vec::new();
    for (i, info) in entries.iter().enumerate() {
        if cancelled(opts) {
            summary.cancelled = true;
            return Ok(summary);
        }
        let mut on_bytes = |n: u64| {
            progress.done = progress.done.saturating_add(n);
            (opts.progress)(progress);
        };
        let outcome = extract_zip_entry(&mut zip, i, info, dest, opts, &mut on_bytes)?;
        outcome.count(&mut summary);
        folders.extend(outcome.folder_date(info));
        progress.files = summary.files;
    }
    dates::set_folders(dest, &folders);
    summary.cancelled = cancelled(opts);
    Ok(summary)
}

/// Extracts entry `i` of `zip` (described by `info`) under `dest`. The same for one thread and
/// for several (`zip_parallel`).
fn extract_zip_entry<R: Read + io::Seek>(
    zip: &mut zip::ZipArchive<R>,
    i: usize,
    info: &ZipEntryInfo,
    dest: &Path,
    opts: &ExtractOptions<'_>,
    on_bytes: &mut dyn FnMut(u64),
) -> Result<ZipOutcome, ArchiveError> {
    let encrypted = info.encrypted;
    // zstd is decoded here, from the raw bytes (`zstd.rs`); encrypted, it is left to the
    // zip crate, which says it can't.
    let zstd = info.method == zstd::ZIP_ZSTD && !encrypted;
    let entry = match opts.password.filter(|_| encrypted) {
        Some(password) => zip.by_index_decrypt(i, password.as_bytes()),
        None if zstd => zip.by_index_raw(i),
        None => zip.by_index(i),
    };
    let mut entry = entry.map_err(|source| zip_error(source, encrypted, info.method))?;
    let Some(rel) = &info.rel else {
        return Ok(ZipOutcome::Unsafe);
    };
    if entry.is_symlink() {
        return Ok(ZipOutcome::Unsafe);
    }
    let target = dest.join(rel);
    let modified = dates::of_zip(&entry, opts.local_time);
    if entry.is_dir() {
        fs::create_dir_all(&target).map_err(|source| ArchiveError::Create {
            path: target.clone(),
            source,
        })?;
        return Ok(ZipOutcome::Dir(modified.filter(|_| info.makes)));
    }
    let size = Some(entry.size());
    let written = if zstd {
        let (packed, crc) = (entry.compressed_size(), entry.crc32());
        match zstd::ZstdEntry::new(&mut entry, packed, crc) {
            Ok(mut file) => write_new_file(&target, &mut file, size, modified, on_bytes, opts),
            Err(source) => Err(ArchiveError::Read {
                path: target.clone(),
                source,
            }),
        }
    } else {
        write_new_file(&target, &mut entry, size, modified, on_bytes, opts)
    };
    // ZipCrypto's check value is one byte: one wrong password in 256 passes it and decodes
    // to garbage, which fails here (bad data or CRC).
    let written = match written {
        // The zip crate says it can't decode a method only once it is read.
        Err(ArchiveError::Read { source, .. }) if source.kind() == io::ErrorKind::Unsupported => {
            Err(ArchiveError::UnsupportedMethod {
                method: zip_method_name(info.method),
            })
        }
        Err(ArchiveError::Read { .. }) if encrypted => Err(ArchiveError::WrongPassword),
        written => written,
    };
    Ok(ZipOutcome::File(written?))
}

/// Maps a zip error for an entry (`encrypted`: a password was needed for it; `method`: its
/// compression method's id).
fn zip_error(source: zip::result::ZipError, encrypted: bool, method: u16) -> ArchiveError {
    use zip::result::ZipError;
    match source {
        ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) => ArchiveError::Encrypted,
        ZipError::InvalidPassword => ArchiveError::WrongPassword,
        // A method Arke doesn't decode (old PKZIP ones, JPEG, WavPack...): said so by name, not
        // called damage, so the app can offer another program (#341).
        ZipError::UnsupportedArchive(_) => ArchiveError::UnsupportedMethod {
            method: zip_method_name(method),
        },
        // Garbage from a wrong password (see above) can also fail as the stream starts.
        ZipError::Io(_) if encrypted => ArchiveError::WrongPassword,
        source => ArchiveError::CorruptZip { source },
    }
}

/// A zip compression method's name (APPNOTE 4.4.5), or its number.
fn zip_method_name(id: u16) -> String {
    match id {
        1 => "Shrink".into(),
        2..=5 => "Reduce".into(),
        6 => "Implode".into(),
        10 => "PKWARE DCL Implode".into(),
        18 => "IBM TERSE".into(),
        19 => "IBM LZ77".into(),
        93 => "zstd".into(),
        96 => "JPEG".into(),
        97 => "WavPack".into(),
        id => format!("#{id}"),
    }
}

fn extract_tar(
    reader: CountingReader<File>,
    total: u64,
    dest: &Path,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    let counter = reader.read_counter();
    extract_tar_with_counter(
        reader,
        &|| counter.load(Ordering::Relaxed),
        total,
        None,
        dest,
        opts,
    )
}

/// Says whether a file of this size and CRC-32 is one the archive has.
type KnownFile<'a> = &'a dyn Fn(u64, u32) -> bool;

/// Reads an entry through, and fails at its end if what came isn't a file the archive has. The
/// writer then takes the file away again, as for any other entry that can't be read.
struct Verified<'a, R> {
    inner: R,
    size: u64,
    crc: crc32fast::Hasher,
    known: KnownFile<'a>,
}

impl<'a, R> Verified<'a, R> {
    fn new(inner: R, known: KnownFile<'a>) -> Self {
        Self {
            inner,
            size: 0,
            crc: crc32fast::Hasher::new(),
            known,
        }
    }
}

impl<R: Read> Read for Verified<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.size += n as u64;
        self.crc.update(&buf[..n]);
        if n == 0 && !buf.is_empty() && !(self.known)(self.size, self.crc.clone().finalize()) {
            return Err(damaged());
        }
        Ok(n)
    }
}

/// A file came out of an archive other than the archive says it is.
fn damaged() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "it doesn't match the archive's checksum",
    )
}

fn extract_tar_with_counter(
    reader: impl Read,
    // Compressed position so far, the progress unit for tar streams.
    read: &dyn Fn() -> u64,
    total: u64,
    // Every file is held against this, where the archive behind the stream states its sums.
    known: Option<KnownFile<'_>>,
    dest: &Path,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    let mut archive = tar::Archive::new(reader);
    let mut summary = ExtractSummary::default();
    let mut progress = ExtractProgress {
        total,
        ..ExtractProgress::default()
    };
    (opts.progress)(progress);
    let entries = archive
        .entries()
        .map_err(|source| ArchiveError::NotTar { source })?;
    let places = Places::new(dest);
    for entry in entries {
        if cancelled(opts) {
            summary.cancelled = true;
            return Ok(summary);
        }
        let mut entry = entry.map_err(|source| ArchiveError::CorruptTar { source })?;
        let Some(rel) = places.relative(&entry.path_bytes(), opts.decode_legacy) else {
            summary.skipped_unsafe += 1;
            continue;
        };
        let target = dest.join(&rel);
        let secs = entry.header().mtime().ok();
        let modified = secs.and_then(|s| dates::from_unix(i64::try_from(s).ok()?, 0));
        match entry.header().entry_type() {
            tar::EntryType::Directory => {
                fs::create_dir_all(&target).map_err(|source| ArchiveError::Create {
                    path: target.clone(),
                    source,
                })?;
                places.date_folder(rel, modified);
                summary.dirs += 1;
            }
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                let mut on_bytes = |_: u64| {
                    progress.done = read();
                    (opts.progress)(progress);
                };
                let size = Some(entry.size());
                match known {
                    Some(known) => {
                        let entry = Verified::new(&mut entry, known);
                        write_new_file(&target, entry, size, modified, &mut on_bytes, opts)
                    }
                    None => {
                        write_new_file(&target, &mut entry, size, modified, &mut on_bytes, opts)
                    }
                }?
                .count(&mut summary);
                progress.files = summary.files;
            }
            // pax / GNU long names are handled by the tar crate; links and device files are
            // skipped.
            tar::EntryType::XGlobalHeader | tar::EntryType::XHeader => {}
            _ => summary.skipped_unsafe += 1,
        }
    }
    places.set_folder_dates();
    summary.cancelled = cancelled(opts);
    Ok(summary)
}

/// Counts bytes read (tar.gz uses the compressed read position as overall progress).
struct CountingReader<R> {
    inner: R,
    read: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl<R> CountingReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            read: std::sync::Arc::default(),
        }
    }

    fn read_counter(&self) -> std::sync::Arc<std::sync::atomic::AtomicU64> {
        Arc::clone(&self.read)
    }
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use zip::write::SimpleFileOptions;

    mod dates;
    mod flatten;
    mod formats;
    mod parallel;
    mod split_sets;
    mod stream_readers;

    /// Tests run only in their own folder under %TEMP%, deleted afterwards (also when a test
    /// panics). The second field is what deletes it.
    struct Sandbox(
        PathBuf,
        #[expect(dead_code, reason = "held for its Drop, which deletes the folder")]
        tempfile::TempDir,
    );

    impl Sandbox {
        fn new(tag: &str) -> Self {
            let guard = tempfile::Builder::new()
                .prefix(&format!("arke-archive-test-{tag}-"))
                .tempdir()
                .unwrap();
            Self(guard.path().to_path_buf(), guard)
        }
    }

    /// Fake "Big5" for tests: maps 0xA4 0xA4 to a single CJK char.
    fn fake_big5(bytes: &[u8]) -> String {
        if bytes == [0xA4, 0xA4, b'.', b't', b'x', b't'] {
            "中.txt".into()
        } else {
            String::from_utf8_lossy(bytes).into_owned()
        }
    }

    fn opts<'a>(
        cancel: &'a AtomicBool,
        progress: &'a (dyn Fn(ExtractProgress) + Sync),
    ) -> ExtractOptions<'a> {
        ExtractOptions {
            cancel,
            progress,
            decode_legacy: &fake_big5,
            local_time: &dates::east_of_utc,
            password: None,
            // Big enough zips take the parallel path (`zip_parallel`).
            workers: 4,
        }
    }

    fn write_zip(path: &Path, entries: &[(&[u8], &[u8])]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, body) in entries {
            if name.ends_with(b"/") {
                zip.add_directory(String::from_utf8_lossy(name), SimpleFileOptions::default())
                    .unwrap();
            } else {
                // Raw bytes as the name (an old zip without the UTF-8 flag).
                zip.start_file_from_path(unsafe_name(name), SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(body).unwrap();
            }
        }
        zip.finish().unwrap();
    }

    /// Clears the UTF-8 language flag in both ZIP headers, keeping the name bytes valid UTF-8.
    fn clear_zip_utf8_flags(path: &Path) {
        let mut bytes = fs::read(path).unwrap();
        let mut offset = 0;
        while offset + 10 <= bytes.len() {
            let (signature, flag_offset) = match &bytes[offset..offset + 4] {
                [0x50, 0x4b, 0x03, 0x04] => (&[0x50, 0x4b, 0x03, 0x04][..], 6),
                [0x50, 0x4b, 0x01, 0x02] => (&[0x50, 0x4b, 0x01, 0x02][..], 8),
                _ => {
                    offset += 1;
                    continue;
                }
            };
            debug_assert_eq!(&bytes[offset..offset + 4], signature);
            let flags =
                u16::from_le_bytes([bytes[offset + flag_offset], bytes[offset + flag_offset + 1]]);
            let cleared = flags & !0x0800;
            bytes[offset + flag_offset..offset + flag_offset + 2]
                .copy_from_slice(&cleared.to_le_bytes());
            offset += 4;
        }
        fs::write(path, bytes).unwrap();
    }

    fn unsafe_name(name: &[u8]) -> PathBuf {
        // The zip writer only takes strings; the non-UTF-8 case is tested separately in
        // safe_relative_path.
        PathBuf::from(String::from_utf8_lossy(name).into_owned())
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "matches the zip writer's time callback"
    )]
    fn fixed_local_time(_: std::time::SystemTime) -> Option<[u16; 6]> {
        Some([2026, 11, 10, 9, 30, 0])
    }

    #[test]
    fn compression_scopes_system_metadata_without_excluding_ordinary_lookalikes() {
        let root = tempfile::tempdir().unwrap();
        #[cfg(target_os = "macos")]
        let root = std::env::var_os("ARKEX_VOLUME_TEST_MOUNT")
            .map_or_else(|| Ok(root), tempfile::tempdir_in)
            .unwrap();
        let ordinary = root.path().join("ordinary");
        fs::create_dir(&ordinary).unwrap();
        fs::write(ordinary.join(".file"), b"ordinary file").unwrap();
        for name in [
            ".vol",
            ".nofollow",
            ".resolve",
            ".Spotlight-V100",
            ".fseventsd",
        ] {
            fs::create_dir(ordinary.join(name)).unwrap();
            fs::write(ordinary.join(name).join("payload.txt"), b"ordinary data").unwrap();
        }
        let sources = vec![ordinary];
        #[cfg(target_os = "macos")]
        let sources = {
            let mut sources = sources;
            let volume = std::env::var_os("ARKEX_VOLUME_TEST_MOUNT")
                .map_or_else(|| PathBuf::from("/"), PathBuf::from);
            sources.extend([
                PathBuf::from("/.file"),
                PathBuf::from("/.vol"),
                volume.join(".Spotlight-V100"),
                volume.join(".fseventsd"),
            ]);
            sources.extend(
                ["/.nofollow", "/.resolve"]
                    .into_iter()
                    .map(PathBuf::from)
                    .filter(|path| path.is_dir()),
            );
            sources
        };
        let dest = root.path().join("metadata.zip");
        let summary = compress(
            &sources,
            &dest,
            &CompressOptions {
                cancel: &AtomicBool::new(false),
                progress: &|_| {},
                local_time: &fixed_local_time,
            },
        )
        .unwrap();
        assert_eq!(summary.files, 4);
        assert_eq!(summary.skipped, 0);
        let archive = zip::ZipArchive::new(File::open(dest).unwrap()).unwrap();
        let mut names: Vec<_> = archive
            .file_names()
            .map(|name| name.unwrap().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "ordinary/",
                "ordinary/.file",
                "ordinary/.nofollow/",
                "ordinary/.nofollow/payload.txt",
                "ordinary/.resolve/",
                "ordinary/.resolve/payload.txt",
                "ordinary/.vol/",
                "ordinary/.vol/payload.txt"
            ]
        );
    }

    #[test]
    fn macos_compression_excludes_metadata_but_keeps_ordinary_dotfiles() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("project");
        fs::create_dir_all(source.join("sub")).unwrap();
        fs::create_dir(source.join("kept.noindex")).unwrap();
        for name in [
            ".DS_Store",
            ".localized",
            "sub/.DS_Store",
            "sub/.localized",
            "sub/keep.txt",
            ".keep",
            ".localized.txt",
            ".noindex",
            "kept.noindex/keep.txt",
        ] {
            fs::write(source.join(name), b"fixture").unwrap();
        }
        for name in [".DS_Store", ".localized"] {
            fs::write(root.path().join(name), b"fixture").unwrap();
        }
        let dest = root.path().join("archive.zip");
        let summary = compress(
            &[
                source,
                root.path().join(".DS_Store"),
                root.path().join(".localized"),
            ],
            &dest,
            &CompressOptions {
                cancel: &AtomicBool::new(false),
                progress: &|_| {},
                local_time: &fixed_local_time,
            },
        )
        .unwrap();
        assert_eq!(summary.files, 5);
        assert_eq!(summary.skipped, 0);
        let archive = zip::ZipArchive::new(File::open(dest).unwrap()).unwrap();
        let names: Vec<_> = archive
            .file_names()
            .map(|name| name.unwrap().into_owned())
            .collect();
        for name in [
            "project/sub/keep.txt",
            "project/.keep",
            "project/.localized.txt",
            "project/.noindex",
            "project/kept.noindex/keep.txt",
        ] {
            assert!(names.iter().any(|found| found == name));
        }
        for name in [
            "project/.DS_Store",
            "project/sub/.localized",
            ".DS_Store",
            ".localized",
        ] {
            assert!(!names.iter().any(|found| found == name));
        }
    }

    #[test]
    fn archive_preview_ignores_macos_and_linux_junk_entries_and_totals() {
        let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        for name in [
            "__MACOSX/._photo.jpg",
            "folder/.DS_Store",
            "folder/.localized",
            "folder/._photo.jpg",
            "folder/.directory",
            "folder/.Trash-1000/deleted.txt",
            ".Trash/removed.txt",
            "folder/keep.txt",
            "folder/.localized.txt",
            "folder/notes-__MACOSX.txt",
        ] {
            writer
                .start_file(name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"fixture").unwrap();
        }
        let listing = list(ArchiveKind::Zip, writer.finish().unwrap(), 100, &|bytes| {
            String::from_utf8_lossy(bytes).into_owned()
        })
        .unwrap();
        assert_eq!((listing.files, listing.dirs, listing.size), (3, 0, 21));
        assert_eq!(listing.items.len(), 3);
        assert!(
            listing
                .items
                .iter()
                .any(|item| item.path == "folder/keep.txt")
        );
        assert!(
            listing
                .items
                .iter()
                .any(|item| item.path == "folder/.localized.txt")
        );
    }

    #[test]
    fn junk_filter_covers_metadata_names_without_hiding_similar_user_files() {
        for name in [
            ".DS_Store",
            ".LOCALIZED",
            "__MACOSX",
            ".Trash",
            ".Trash-1000",
            ".Spotlight-V100",
            ".fseventsd",
            ".directory",
            ".gvfs",
            "._resource",
            "Icon\r",
        ] {
            assert!(crate::entry::is_archive_junk(name), "{name}");
        }
        for name in [
            ".keep",
            ".localized.txt",
            "notes-__MACOSX.txt",
            "._",
            "Trash",
        ] {
            assert!(!crate::entry::is_archive_junk(name), "{name}");
        }
    }

    #[test]
    fn compresses_folders_and_round_trips() {
        let sb = Sandbox::new("zip-make");
        let src = sb.0.join("project");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::create_dir_all(src.join("empty")).unwrap();
        fs::write(src.join("a.txt"), "aaa").unwrap();
        // Non-ASCII name: must survive the round trip (zip UTF-8 name flag).
        fs::write(src.join("sub").join("中文.md"), "# Title").unwrap();
        fs::write(sb.0.join("x.txt"), "xxx").unwrap();
        let dest = sb.0.join("project.zip");
        let cancel = AtomicBool::new(false);
        let progress = |_: ExtractProgress| {};
        let opts = CompressOptions {
            cancel: &cancel,
            progress: &progress,
            local_time: &fixed_local_time,
        };
        let summary = compress(&[src.clone(), sb.0.join("x.txt")], &dest, &opts).unwrap();
        assert_eq!(
            (summary.files, summary.dirs, summary.cancelled),
            (3, 3, false)
        );
        assert!(!sb.0.join("project.zip.partial").exists());
        // No overwrite.
        assert!(matches!(
            compress(&[sb.0.join("x.txt")], &dest, &opts),
            Err(ArchiveError::Exists { path }) if path == dest
        ));

        let mut names: Vec<String> = zip::ZipArchive::new(File::open(&dest).unwrap())
            .unwrap()
            .file_names()
            .map(|n| n.unwrap().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "project/",
                "project/a.txt",
                "project/empty/",
                "project/sub/",
                "project/sub/中文.md",
                "x.txt"
            ]
        );
        let out = sb.0.join("out");
        let noop = |_: ExtractProgress| {};
        extract(&dest, &out, ArchiveKind::Zip, &self::opts(&cancel, &noop)).unwrap();
        assert_eq!(
            fs::read_to_string(out.join("project").join("sub").join("中文.md")).unwrap(),
            "# Title"
        );
        assert!(out.join("project").join("empty").is_dir());

        // Cancel: leaves no files.
        cancel.store(true, Ordering::Relaxed);
        let dest2 = sb.0.join("cancelled.zip");
        let summary = compress(&[src], &dest2, &opts).unwrap();
        assert!(summary.cancelled);
        assert!(!dest2.exists() && !sb.0.join("cancelled.zip.partial").exists());
    }

    fn tree_paths(items: &[(&str, bool)]) -> Vec<String> {
        let listing = ArchiveListing {
            items: items
                .iter()
                .map(|&(path, is_dir)| ArchiveItem {
                    path: path.into(),
                    size: u64::from(!is_dir),
                    is_dir,
                    compressed_size: None,
                    modified: None,
                    entry_index: None,
                })
                .collect(),
            dirs: items.iter().filter(|i| i.1).count(),
            files: items.iter().filter(|i| !i.1).count(),
            ..ArchiveListing::default()
        };
        let ordered = listing.into_tree_order();
        assert_eq!(ordered.dirs + ordered.files, ordered.items.len());
        ordered
            .items
            .into_iter()
            .map(|i| {
                if i.is_dir {
                    format!("{}/", i.path)
                } else {
                    i.path
                }
            })
            .collect()
    }

    #[test]
    fn archive_items_are_listed_in_tree_order() {
        // Archive order: contents before their folders, and '-' (0x2D) sorting before '/'.
        let ordered = tree_paths(&[
            ("a/c/d.txt", false),
            ("a-b.txt", false),
            ("a/b.txt", false),
            ("a/c", true),
            ("a", true),
            ("Z.txt", false),
            ("file10.txt", false),
            ("file2.txt", false),
        ]);
        assert_eq!(
            ordered,
            [
                "a/",
                "a/c/",
                "a/c/d.txt",
                "a/b.txt",
                "a-b.txt",
                "file2.txt",
                "file10.txt",
                "Z.txt",
            ]
        );
    }

    #[test]
    fn folders_only_named_in_paths_are_listed() {
        // No folder records at all, as zips made by some tools are.
        let ordered = tree_paths(&[
            ("a/c/d.txt", false),
            ("a-b.txt", false),
            ("a/b.txt", false),
            ("b/x.txt", false),
        ]);
        assert_eq!(
            ordered,
            [
                "a/",
                "a/c/",
                "a/c/d.txt",
                "a/b.txt",
                "b/",
                "b/x.txt",
                "a-b.txt"
            ]
        );
    }

    #[test]
    fn lists_zip_without_extracting() {
        let sb = Sandbox::new("zip-list");
        let zip = sb.0.join("a.zip");
        write_zip(
            &zip,
            &[
                (b"dir/", b""),
                (b"dir/report.txt", b"hello"),
                (b"b.bin", b"xy"),
            ],
        );
        let listing = list(ArchiveKind::Zip, File::open(&zip).unwrap(), 2, &fake_big5).unwrap();
        assert!(listing.complete);
        assert_eq!((listing.files, listing.dirs, listing.size), (2, 1, 7));
        assert_eq!(
            listing.items,
            [
                ArchiveItem {
                    path: "dir".into(),
                    size: 0,
                    is_dir: true,
                    compressed_size: Some(0),
                    modified: Some(315532800),
                    entry_index: Some(0),
                },
                ArchiveItem {
                    path: "dir/report.txt".into(),
                    size: 5,
                    is_dir: false,
                    compressed_size: Some(7),
                    modified: Some(315532800),
                    entry_index: Some(1),
                },
            ]
        );
        assert!(!sb.0.join("dir").exists(), "listing extracts nothing");
    }

    #[test]
    fn zip_language_flag_selects_utf8_or_legacy_names_for_listing_and_extraction() {
        let sb = Sandbox::new("zip-language-flag");
        let legacy_zip = sb.0.join("legacy.zip");
        let mut writer = zip::ZipWriter::new(File::create(&legacy_zip).unwrap());
        writer
            .start_file("旧.txt", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"legacy").unwrap();
        writer.finish().unwrap();
        clear_zip_utf8_flags(&legacy_zip);

        let decode_legacy = |_: &[u8]| "decoded.txt".to_owned();
        let listing = list(
            ArchiveKind::Zip,
            File::open(&legacy_zip).unwrap(),
            10,
            &decode_legacy,
        )
        .unwrap();
        assert_eq!(listing.items[0].path, "decoded.txt");

        let destination = sb.0.join("out");
        let cancel = AtomicBool::new(false);
        let progress = |_| {};
        let mut options = opts(&cancel, &progress);
        options.decode_legacy = &decode_legacy;
        let summary = extract(&legacy_zip, &destination, ArchiveKind::Zip, &options).unwrap();
        assert_eq!(summary.files, 1);
        assert_eq!(
            fs::read(destination.join("decoded.txt")).unwrap(),
            b"legacy"
        );

        let utf8_zip = sb.0.join("utf8.zip");
        let mut writer = zip::ZipWriter::new(File::create(&utf8_zip).unwrap());
        writer
            .start_file("旧.txt", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"utf8").unwrap();
        writer.finish().unwrap();
        let reject_legacy =
            |_: &[u8]| panic!("a UTF-8 flagged entry must not use the legacy table");
        let listing = list(
            ArchiveKind::Zip,
            File::open(&utf8_zip).unwrap(),
            10,
            &reject_legacy,
        )
        .unwrap();
        assert_eq!(listing.items[0].path, "旧.txt");
    }

    #[test]
    fn extracts_zip_with_nested_dirs_and_chinese_names() {
        // CJK names are the point here: they must extract to the same Unicode paths.
        let sb = Sandbox::new("zip");
        let zip_path = sb.0.join("專案.zip");
        let big = vec![7u8; 300_000];
        write_zip(
            &zip_path,
            &[
                ("資料夾/".as_bytes(), b""),
                ("資料夾/報告.txt".as_bytes(), b"hello"),
                (b"a/b/c.bin", &big),
            ],
        );
        let dest = sb.0.join(folder_name_for("專案.zip"));
        let cancel = AtomicBool::new(false);
        let seen = Mutex::new(Vec::new());
        let progress = |p: ExtractProgress| seen.lock().push(p);
        let summary = extract(
            &zip_path,
            &dest,
            ArchiveKind::Zip,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert_eq!(summary.files, 2);
        assert!(!summary.cancelled);
        assert_eq!(
            fs::read_to_string(dest.join("資料夾/報告.txt")).unwrap(),
            "hello"
        );
        assert_eq!(fs::metadata(dest.join("a/b/c.bin")).unwrap().len(), 300_000);
        let last = *seen.lock().last().unwrap();
        assert_eq!(last.done, last.total);
        assert_eq!(last.total, 300_005);
    }

    #[test]
    fn never_overwrites_and_rejects_path_traversal() {
        let sb = Sandbox::new("safe");
        let zip_path = sb.0.join("evil.zip");
        // ZipWriter refuses `..`, so test the path check directly and "no overwrite" separately.
        write_zip(
            &zip_path,
            &[(b"keep.txt", b"from zip"), (b"new.txt", b"new")],
        );
        let dest = sb.0.join("dest");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("keep.txt"), "user data").unwrap();
        let cancel = AtomicBool::new(false);
        let progress = |_: ExtractProgress| {};
        let summary = extract(
            &zip_path,
            &dest,
            ArchiveKind::Zip,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert_eq!(summary.skipped_existing, 1);
        assert_eq!(summary.files, 1);
        assert_eq!(
            fs::read_to_string(dest.join("keep.txt")).unwrap(),
            "user data"
        );

        let none = |_: &[u8]| String::new();
        for bad in [
            &b"../evil.txt"[..],
            b"a/../../evil.txt",
            b"/etc/passwd",
            b"\\windows\\system32\\x.dll",
            b"C:/Windows/x.dll",
            b"C:x.dll",
            b"a\0b",
            b"",
            b"./",
        ] {
            assert_eq!(
                safe_relative_path(bad, &none),
                None,
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
        assert_eq!(
            safe_relative_path(b"a\\b/./c.txt", &none),
            Some(PathBuf::from("a").join("b").join("c.txt"))
        );
        assert_eq!(
            safe_relative_path(b"dir/CON.txt", &none),
            Some(PathBuf::from("dir").join("_CON.txt"))
        );
        assert_eq!(
            safe_relative_path(b"what?.txt", &none),
            Some(PathBuf::from("what_.txt"))
        );
        // Non-UTF-8 legacy names go through the decoder.
        assert_eq!(
            safe_relative_path(&[0xA4, 0xA4, b'.', b't', b'x', b't'], &fake_big5),
            Some(PathBuf::from("中.txt"))
        );
    }

    #[test]
    fn extracts_tar_gz_and_can_cancel() {
        let sb = Sandbox::new("tgz");
        let tgz = sb.0.join("backup.tar.gz");
        {
            let gz = flate2::write::GzEncoder::new(
                File::create(&tgz).unwrap(),
                flate2::Compression::fast(),
            );
            let mut builder = tar::Builder::new(gz);
            for i in 0..20 {
                let body = vec![b'x'; 10_000];
                let mut header = tar::Header::new_gnu();
                header.set_size(body.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder
                    .append_data(&mut header, format!("docs/file_{i}.txt"), &body[..])
                    .unwrap();
            }
            builder.into_inner().unwrap().finish().unwrap();
        }
        assert_eq!(archive_kind("backup.TAR.GZ"), Some(ArchiveKind::TarGz));
        assert_eq!(folder_name_for("backup.tar.gz"), "backup");
        // Preview: only the first few items; tar is not read further.
        let listing = list(ArchiveKind::TarGz, File::open(&tgz).unwrap(), 5, &fake_big5).unwrap();
        assert_eq!(listing.items.len(), 5);
        assert!(!listing.complete);
        assert_eq!(listing.items[0].path, "docs/file_0.txt");
        assert_eq!(listing.items[0].size, 10_000);

        let cancel = AtomicBool::new(false);
        let progress = |_: ExtractProgress| {};
        let dest = sb.0.join("all");
        let summary = extract(&tgz, &dest, ArchiveKind::TarGz, &opts(&cancel, &progress)).unwrap();
        assert_eq!(summary.files, 20);
        assert!(dest.join("docs").join("file_7.txt").exists());

        // Cancel at the third file.
        let cancel = AtomicBool::new(false);
        let progress = |p: ExtractProgress| {
            if p.files >= 3 {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let dest = sb.0.join("partial");
        let summary = extract(&tgz, &dest, ArchiveKind::TarGz, &opts(&cancel, &progress)).unwrap();
        assert!(summary.cancelled);
        assert!(summary.files < 20, "{summary:?}");
    }

    /// A truncated entry is removed and the files before it stay (#229).
    #[test]
    fn a_file_cut_off_is_not_left_half_written() {
        let sb = Sandbox::new("cut");
        let tar_path = sb.0.join("cut.tar");
        {
            let mut builder = tar::Builder::new(File::create(&tar_path).unwrap());
            for (name, len) in [("whole.docx", 5_000usize), ("cut.docx", 200_000)] {
                let body = vec![b'w'; len];
                let mut header = tar::Header::new_gnu();
                header.set_size(len as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, name, &body[..]).unwrap();
            }
            builder.finish().unwrap();
        }
        // Keep the first entry and part of the second.
        let bytes = fs::read(&tar_path).unwrap();
        fs::write(&tar_path, &bytes[..512 + 5_120 + 512 + 60_000]).unwrap();

        let cancel = AtomicBool::new(false);
        let progress = |_: ExtractProgress| {};
        let dest = sb.0.join("out");
        let result = extract(
            &tar_path,
            &dest,
            ArchiveKind::Tar,
            &opts(&cancel, &progress),
        );
        assert!(result.is_err(), "{result:?}");
        assert_eq!(fs::read(dest.join("whole.docx")).unwrap().len(), 5_000);
        assert!(!dest.join("cut.docx").exists(), "no half-written file");
    }

    /// Cancelling inside a big file removes that file instead of keeping part of it.
    #[test]
    fn cancelling_inside_a_file_removes_it() {
        let sb = Sandbox::new("cancel-mid");
        let tar_path = sb.0.join("big.tar");
        {
            let mut builder = tar::Builder::new(File::create(&tar_path).unwrap());
            let body = vec![b'b'; 4 * 1024 * 1024];
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, "big.bin", &body[..])
                .unwrap();
            builder.finish().unwrap();
        }
        let cancel = AtomicBool::new(false);
        let progress = |p: ExtractProgress| {
            if p.done > 0 {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let dest = sb.0.join("out");
        let summary = extract(
            &tar_path,
            &dest,
            ArchiveKind::Tar,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert!(summary.cancelled);
        assert_eq!(summary.files, 0);
        assert_eq!(summary.skipped_existing, 0, "not counted as already there");
        assert!(!dest.join("big.bin").exists());
    }

    #[test]
    fn garbage_is_a_clear_error() {
        let sb = Sandbox::new("bad");
        let path = sb.0.join("bad.zip");
        fs::write(&path, b"definitely not a zip").unwrap();
        let cancel = AtomicBool::new(false);
        let progress = |_: ExtractProgress| {};
        let err = extract(
            &path,
            &sb.0.join("out"),
            ArchiveKind::Zip,
            &opts(&cancel, &progress),
        )
        .unwrap_err();
        assert!(matches!(err, ArchiveError::NotZip { .. }), "{err:?}");
        assert!(err.to_string().contains("zip"), "{err}");
    }

    // ───────────────────────── 7z, RAR and compressed tars ─────────────────────────

    /// Names outside any one Windows legacy code page.
    const CJK_DIR: &str = "資料夾";
    const CJK_FILE: &str = "資料夾/報告.txt";
    const WIDE_FILE: &str = "한국어_简体_😀.txt";

    #[test]
    fn detects_new_formats_and_rar_volumes() {
        for (name, kind) in [
            ("a.7z", ArchiveKind::SevenZip),
            ("A.RAR", ArchiveKind::Rar),
            ("a.tar.xz", ArchiveKind::TarXz),
            ("a.TXZ", ArchiveKind::TarXz),
            ("a.tar.bz2", ArchiveKind::TarBz2),
            ("a.tbz", ArchiveKind::TarBz2),
            ("a.tar.zst", ArchiveKind::TarZst),
            ("a.tzst", ArchiveKind::TarZst),
            ("movie.part1.rar", ArchiveKind::Rar),
            ("movie.PART001.rar", ArchiveKind::Rar),
            ("a.party.rar", ArchiveKind::Rar),
        ] {
            assert_eq!(archive_kind(name), Some(kind), "{name}");
        }
        // Later volumes can't be opened on their own.
        assert_eq!(archive_kind("movie.part2.rar"), None);
        assert_eq!(archive_kind("movie.part02.RAR"), None);
        assert_eq!(folder_name_for("movie.part01.rar"), "movie");
        assert_eq!(folder_name_for("a.party.rar"), "a.party");
        assert_eq!(folder_name_for("資料.7z"), "資料");
        assert_eq!(folder_name_for("x.tar.zst"), "x");
        assert!(ArchiveKind::Rar.needs_path() && ArchiveKind::Gzip.needs_path());
        assert!(!ArchiveKind::TarXz.needs_path());
        assert!(!ArchiveKind::SevenZip.needs_path() && !ArchiveKind::TarGz.needs_path());
        assert!(matches!(
            list(ArchiveKind::Rar, io::Cursor::new(Vec::new()), 1, &fake_big5),
            Err(ArchiveError::NeedsFile { format: "RAR" })
        ));

        let sb = Sandbox::new("volumes");
        for name in [
            "set.part01.rar",
            "set.part02.rar",
            "set.part03.rar",
            "set.part05.rar",
        ] {
            fs::write(sb.0.join(name), b"").unwrap();
        }
        assert_eq!(
            rar_volumes(&sb.0.join("set.part01.rar")),
            ["set.part01.rar", "set.part02.rar", "set.part03.rar"].map(|n| sb.0.join(n))
        );
        for name in ["old.rar", "old.r00", "old.r01"] {
            fs::write(sb.0.join(name), b"").unwrap();
        }
        assert_eq!(
            rar_volumes(&sb.0.join("old.rar")),
            ["old.rar", "old.r00", "old.r01"].map(|n| sb.0.join(n))
        );
        assert_eq!(
            rar_volumes(&sb.0.join("single.rar")),
            [sb.0.join("single.rar")]
        );
    }

    #[test]
    fn rar_volumes_follow_winrars_last_number_rule() {
        let sb = Sandbox::new("rar-last-number");
        for name in [
            "迅雷Thunder 25.1.60.1785.1.rar",
            "迅雷Thunder 25.1.60.1785.2.rar",
            "pad.01.rar",
            "pad.02.rar",
            "pad.03.rar",
            "report2024.rar",
            "wrap.9.rar",
            "wrap.10.rar",
        ] {
            fs::write(sb.0.join(name), b"").unwrap();
        }
        assert_eq!(
            rar_volumes(&sb.0.join("迅雷Thunder 25.1.60.1785.1.rar")),
            [
                "迅雷Thunder 25.1.60.1785.1.rar",
                "迅雷Thunder 25.1.60.1785.2.rar"
            ]
            .map(|n| sb.0.join(n))
        );
        // Zero padding is kept.
        assert_eq!(
            rar_volumes(&sb.0.join("pad.01.rar")),
            ["pad.01.rar", "pad.02.rar", "pad.03.rar"].map(|n| sb.0.join(n))
        );
        // The number grows past its width.
        assert_eq!(
            rar_volumes(&sb.0.join("wrap.9.rar")),
            ["wrap.9.rar", "wrap.10.rar"].map(|n| sb.0.join(n))
        );
        // No next file: a lone "report2024.rar" is a single archive.
        assert_eq!(
            rar_volumes(&sb.0.join("report2024.rar")),
            [sb.0.join("report2024.rar")]
        );
        // Names without digits or with a huge digit run stay single.
        assert_eq!(archive_kind("report2024.rar"), Some(ArchiveKind::Rar));
        assert_eq!(last_digit_run("a.12.b"), Some((2, 4)));
        assert_eq!(last_digit_run("abc"), None);
        assert_eq!(last_digit_run("1234567890"), None);
    }

    /// Writes a 7z: `solid` entries go into one solid block, after the separate ones.
    fn write_7z(path: &Path, separate: Vec<(sevenz_rust2::ArchiveEntry, Vec<u8>)>, solid: usize) {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter, SourceReader};
        let mut writer = ArchiveWriter::create(path).unwrap();
        for (entry, body) in separate {
            writer.push_archive_entry(entry, Some(&body[..])).unwrap();
        }
        if solid > 0 {
            let bodies: Vec<Vec<u8>> = (0..solid)
                .map(|i| vec![b'a' + (i % 26) as u8; 10_000])
                .collect();
            let entries = (0..solid)
                .map(|i| ArchiveEntry::new_file(&format!("solid/檔案_{i}.txt")))
                .collect();
            let readers = bodies.iter().map(|b| SourceReader::new(&b[..])).collect();
            writer.push_archive_entries(entries, readers).unwrap();
        }
        writer.finish().unwrap();
    }

    fn sample_7z(path: &Path) {
        use sevenz_rust2::ArchiveEntry;
        let mut link = ArchiveEntry::new_file("link");
        link.has_windows_attributes = true;
        link.windows_attributes = 0x400;
        write_7z(
            path,
            vec![
                (ArchiveEntry::new_directory(CJK_DIR), Vec::new()),
                (ArchiveEntry::new_file(CJK_FILE), b"hello".to_vec()),
                (ArchiveEntry::new_file(WIDE_FILE), b"wide".to_vec()),
                (ArchiveEntry::new_file("../evil.txt"), b"evil".to_vec()),
                (link, b"C:\\Windows".to_vec()),
            ],
            4,
        );
    }

    #[test]
    fn lists_and_extracts_7z_with_cjk_names() {
        let sb = Sandbox::new("7z");
        let path = sb.0.join("專案.7z");
        sample_7z(&path);

        let listing = list_path(ArchiveKind::SevenZip, &path, 100, &fake_big5).unwrap();
        assert!(listing.complete);
        assert_eq!((listing.files, listing.dirs), (8, 1));
        let names: Vec<&str> = listing.items.iter().map(|i| i.path.as_str()).collect();
        assert!(
            names.contains(&CJK_FILE) && names.contains(&WIDE_FILE),
            "{names:?}"
        );
        assert!(names.contains(&"solid/檔案_3.txt"), "{names:?}");
        let short = list(
            ArchiveKind::SevenZip,
            File::open(&path).unwrap(),
            2,
            &fake_big5,
        )
        .unwrap();
        assert_eq!((short.items.len(), short.files + short.dirs), (2, 9));

        let dest = sb.0.join(folder_name_for("專案.7z"));
        let cancel = AtomicBool::new(false);
        let seen = Mutex::new(Vec::new());
        let progress = |p: ExtractProgress| seen.lock().push(p);
        let summary = extract(
            &path,
            &dest,
            ArchiveKind::SevenZip,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert_eq!(
            (summary.files, summary.dirs, summary.skipped_unsafe),
            (6, 1, 2),
            "{summary:?}"
        );
        assert_eq!(fs::read_to_string(dest.join(CJK_FILE)).unwrap(), "hello");
        assert_eq!(fs::read_to_string(dest.join(WIDE_FILE)).unwrap(), "wide");
        assert_eq!(
            fs::read(dest.join("solid").join("檔案_2.txt")).unwrap(),
            vec![b'c'; 10_000]
        );
        assert!(!dest.join("link").exists() && !sb.0.join("evil.txt").exists());
        let last = *seen.lock().last().unwrap();
        assert_eq!((last.done, last.total), (40_023, 40_023));

        // Again into the same folder: nothing is overwritten, even inside the solid block.
        fs::write(dest.join("solid").join("檔案_1.txt"), "user data").unwrap();
        let summary = extract(
            &path,
            &dest,
            ArchiveKind::SevenZip,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert_eq!((summary.files, summary.skipped_existing), (0, 6));
        assert_eq!(
            fs::read_to_string(dest.join("solid").join("檔案_1.txt")).unwrap(),
            "user data"
        );
    }

    #[test]
    fn cancels_7z_and_reports_garbage() {
        let sb = Sandbox::new("7z-cancel");
        let path = sb.0.join("many.7z");
        write_7z(&path, Vec::new(), 20);
        let cancel = AtomicBool::new(false);
        let progress = |p: ExtractProgress| {
            if p.files >= 3 {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let summary = extract(
            &path,
            &sb.0.join("out"),
            ArchiveKind::SevenZip,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert!(summary.cancelled);
        assert!(summary.files >= 3 && summary.files < 20, "{summary:?}");

        let bad = sb.0.join("bad.7z");
        fs::write(&bad, b"not a 7z at all").unwrap();
        let err = list_path(ArchiveKind::SevenZip, &bad, 10, &fake_big5).unwrap_err();
        assert!(matches!(err, ArchiveError::NotSevenZip { .. }), "{err:?}");
        assert!(err.to_string().contains("7z"), "{err}");
    }

    /// A password-protected zip says so (as a 7z does), not that the archive is damaged (#282).
    #[test]
    fn a_zip_with_a_password_says_so() {
        let sb = Sandbox::new("zip-password");
        let path = sb.0.join("secret.zip");
        write_zip(&path, &[(b"a.txt", b"hello")]);
        // Set "encrypted" (general purpose flag bit 0) in the local and central headers, as an
        // encrypting zip tool does.
        let mut bytes = fs::read(&path).unwrap();
        for (signature, flags_at) in [(0x0403_4b50_u32, 6), (0x0201_4b50, 8)] {
            let at = bytes
                .windows(4)
                .position(|w| w == signature.to_le_bytes())
                .unwrap();
            bytes[at + flags_at] |= 1;
        }
        fs::write(&path, bytes).unwrap();
        let cancel = AtomicBool::new(false);
        let err = extract(
            &path,
            &sb.0.join("out"),
            ArchiveKind::Zip,
            &opts(&cancel, &|_| {}),
        )
        .unwrap_err();
        assert!(matches!(err, ArchiveError::Encrypted), "{err:?}");
    }

    /// Only the second entry is password-protected: it fails before the first is written.
    #[test]
    fn a_zip_with_one_encrypted_entry_extracts_nothing() {
        let sb = Sandbox::new("zip-mixed-password");
        let path = sb.0.join("mixed.zip");
        write_zip(&path, &[(b"a.txt", b"hello"), (b"b.txt", b"secret")]);
        // Set the "encrypted" flag on the second entry's local and central headers only.
        let mut bytes = fs::read(&path).unwrap();
        for (signature, flags_at) in [(0x0403_4b50_u32, 6), (0x0201_4b50, 8)] {
            let sig = signature.to_le_bytes();
            let second = bytes
                .windows(4)
                .enumerate()
                .filter(|(_, w)| *w == sig)
                .nth(1)
                .unwrap()
                .0;
            bytes[second + flags_at] |= 1;
        }
        fs::write(&path, bytes).unwrap();
        let out = sb.0.join("out");
        let cancel = AtomicBool::new(false);
        let err = extract(&path, &out, ArchiveKind::Zip, &opts(&cancel, &|_| {})).unwrap_err();
        assert!(matches!(err, ArchiveError::Encrypted), "{err:?}");
        assert!(!out.join("a.txt").exists(), "nothing was written");
    }

    #[cfg(windows)]
    fn windows_tar() -> Option<PathBuf> {
        use std::os::windows::ffi::OsStringExt;
        use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

        let mut buf = [0u16; 512];
        // SAFETY: The buffer is writable for its whole length.
        let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
        if len == 0 || len >= buf.len() {
            return None;
        }
        Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])).join("tar.exe"))
    }

    #[cfg(windows)]
    #[test]
    fn reads_7z_made_by_windows_tar() {
        // libarchive's 7z writer (LZMA by default) and our reader must agree. ASCII names only:
        // tar.exe reads names from disk in the ANSI code page, which varies between machines.
        let sb = Sandbox::new("7z-bsdtar");
        let src = sb.0.join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub").join("a.txt"), "from bsdtar").unwrap();
        let path = sb.0.join("made.7z");
        let Some(tar) = windows_tar() else {
            return;
        };
        let made = std::process::Command::new(tar)
            .args([
                "--format".as_ref(),
                "7zip".as_ref(),
                "-cf".as_ref(),
                path.as_os_str(),
                "-C".as_ref(),
                src.as_os_str(),
                std::ffi::OsStr::new("sub"),
            ])
            .output()
            .is_ok_and(|output| output.status.success());
        if !made {
            return; // No tar.exe, or one without a 7z writer (Windows 10).
        }
        let cancel = AtomicBool::new(false);
        let progress = |_: ExtractProgress| {};
        let dest = sb.0.join("out");
        let summary = extract(
            &path,
            &dest,
            ArchiveKind::SevenZip,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert_eq!(summary.files, 1);
        assert_eq!(
            fs::read_to_string(dest.join("sub").join("a.txt")).unwrap(),
            "from bsdtar"
        );
    }

    enum Item<'a> {
        Dir(&'a str),
        File(&'a str, &'a [u8]),
        Symlink(&'a str, &'a str),
    }

    /// A pax tar with UTF-8 paths, including entries the extraction tests reject.
    fn write_pax_tar(path: &Path, items: &[Item<'_>]) {
        let mut builder = tar::Builder::new(File::create(path).unwrap());
        for item in items {
            let (name, kind, body): (&str, tar::EntryType, &[u8]) = match item {
                Item::Dir(name) => (name, tar::EntryType::Directory, b""),
                Item::File(name, body) => (name, tar::EntryType::Regular, body),
                Item::Symlink(name, _) => (name, tar::EntryType::Symlink, b""),
            };
            let mut records = vec![("path", name.as_bytes())];
            if let Item::Symlink(_, target) = item {
                records.push(("linkpath", target.as_bytes()));
            }
            builder.append_pax_extensions(records).unwrap();
            let mut header = tar::Header::new_ustar();
            header.set_entry_type(kind);
            // Placeholder; the pax path above is what readers use.
            header.set_path("placeholder").unwrap();
            header.set_size(body.len() as u64);
            header.set_mode(if kind == tar::EntryType::Directory {
                0o755
            } else {
                0o644
            });
            header.set_cksum();
            builder.append(&header, body).unwrap();
        }
        builder.into_inner().unwrap().flush().unwrap();
    }

    fn sample_pax_tar(path: &Path, extra_files: usize) {
        let bodies: Vec<(String, Vec<u8>)> = (0..extra_files)
            .map(|i| (format!("bulk/file_{i}.txt"), vec![b'x'; 10_000]))
            .collect();
        let mut items = vec![
            Item::Dir(CJK_DIR),
            Item::File(CJK_FILE, b"hello"),
            Item::File(WIDE_FILE, b"wide"),
            Item::File("../evil.txt", b"evil"),
            Item::Symlink("link", "../outside"),
        ];
        items.extend(bodies.iter().map(|(n, b)| Item::File(n, b)));
        write_pax_tar(path, &items);
    }

    #[test]
    fn tar_reader_keeps_unicode_names() {
        let sb = Sandbox::new("libarchive");
        // Preserve the former Windows reader's handling of uncompressed tar with an xz suffix.
        let path = sb.0.join("名前.tar.xz");
        sample_pax_tar(&path, 3);
        let listing = list_path(ArchiveKind::TarXz, &path, 100, &fake_big5).unwrap();
        let names: Vec<&str> = listing.items.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(
            names,
            [
                CJK_DIR,
                CJK_FILE,
                WIDE_FILE,
                "../evil.txt",
                "bulk/file_0.txt",
                "bulk/file_1.txt",
                "bulk/file_2.txt"
            ]
        );
        assert!(listing.complete);

        let dest = sb.0.join("out");
        let cancel = AtomicBool::new(false);
        let seen = Mutex::new(Vec::new());
        let progress = |p: ExtractProgress| seen.lock().push(p);
        let summary = extract(&path, &dest, ArchiveKind::TarXz, &opts(&cancel, &progress)).unwrap();
        assert_eq!(
            (summary.files, summary.dirs, summary.skipped_unsafe),
            (5, 1, 2),
            "{summary:?}"
        );
        assert_eq!(fs::read_to_string(dest.join(CJK_FILE)).unwrap(), "hello");
        assert_eq!(fs::read_to_string(dest.join(WIDE_FILE)).unwrap(), "wide");
        assert!(!dest.join("link").exists() && !sb.0.join("evil.txt").exists());
        let last = *seen.lock().last().unwrap();
        assert_eq!(last.done, last.total);

        fs::write(dest.join(WIDE_FILE), "user data").unwrap();
        let summary = extract(&path, &dest, ArchiveKind::TarXz, &opts(&cancel, &progress)).unwrap();
        assert_eq!((summary.files, summary.skipped_existing), (0, 5));
        assert_eq!(
            fs::read_to_string(dest.join(WIDE_FILE)).unwrap(),
            "user data"
        );

        // Cancel partway.
        let many = sb.0.join("many.tar.xz");
        sample_pax_tar(&many, 20);
        let cancel = AtomicBool::new(false);
        let progress = |p: ExtractProgress| {
            if p.files >= 3 {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let summary = extract(
            &many,
            &sb.0.join("partial"),
            ArchiveKind::TarXz,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert!(summary.cancelled && summary.files < 22, "{summary:?}");
    }

    #[test]
    fn precompressed_extensions_are_stored() {
        assert!(is_precompressed("photos/IMG_1.JPG"));
        assert!(is_precompressed("a.b.mp4"));
        assert!(is_precompressed("report.docx"));
        assert!(!is_precompressed("notes.txt"));
        assert!(!is_precompressed("doc.pdf"));
        assert!(!is_precompressed("jpg"));
    }

    #[test]
    fn sample_decides_between_stored_and_deflate() {
        // A xorshift stream does not compress; repeated text does.
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        let noise: Vec<u8> = (0..SAMPLE_LEN)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x.to_le_bytes()[0]
            })
            .collect();
        assert!(!compresses_well(&noise));
        let text = "the quick brown fox jumps over the lazy dog
"
        .repeat(2000);
        assert!(compresses_well(&text.as_bytes()[..SAMPLE_LEN]));
    }
}
