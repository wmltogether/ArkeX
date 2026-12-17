//! Reader backed by the statically linked libarchive release.
//!
//! Only the reading side is used, and entries are written by the shared code in `archive.rs`, so
//! libarchive never touches the destination. Only the RAR formats are enabled, with no external
//! compression programs.

use super::{
    ArchiveError, ArchiveItem, ArchiveKind, ArchiveListing, ExtractOptions, ExtractProgress,
    ExtractSummary, LibarchiveError, Places, Verified, cancelled, dates, display_name, rar_sums,
    rar_volumes, write_new_file,
};
use std::ffi::{CStr, c_int};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
mod bindings;
use bindings as ffi;

const AE_IFMT: ffi::mode_t = 0o170_000;
const AE_IFREG: ffi::mode_t = 0o100_000;
const AE_IFDIR: ffi::mode_t = 0o040_000;
const FORMAT: &str = ArchiveKind::Rar.label();
/// libarchive's read buffer per volume.
const BLOCK_SIZE: usize = 64 * 1024;

#[cfg(not(windows))]
use ffi::archive_read_open_filenames as open_filenames;
#[cfg(windows)]
use ffi::archive_read_open_filenames_w as open_filenames;

#[cfg(windows)]
use self::windows::filename;
#[cfg(windows)]
mod windows;

#[cfg(not(windows))]
fn filename(path: &Path) -> Option<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt as _;
    std::ffi::CString::new(path.as_os_str().as_bytes()).ok()
}

/// What an entry is, as far as extraction cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryType {
    File,
    Dir,
    /// Symlinks, hard links, devices: skipped.
    Other,
}

/// One entry's header, copied out before the next `next_header` invalidates it.
struct Header {
    /// UTF-8 when libarchive had a Unicode name, otherwise its ANSI bytes.
    name: Vec<u8>,
    size: u64,
    kind: EntryType,
    encrypted: bool,
    modified: Option<std::time::SystemTime>,
}

/// An open `struct archive`, freed on drop.
struct Reader<'a> {
    raw: *mut ffi::archive,
    /// Compressed bytes consumed so far, for progress (updated as data is read).
    position: Arc<AtomicU64>,
    /// A header has been read (errors before that mean "not this format").
    started: bool,
    /// A call returned ffi::ARCHIVE_FATAL: only error_string and free are allowed from now on.
    fatal: bool,
    decode_legacy: &'a dyn Fn(&[u8]) -> String,
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        // Its status is ignored: the handle is gone either way, and nothing is left to do.
        // SAFETY: `raw` came from archive_read_new and is freed exactly once, here.
        unsafe { ffi::archive_read_free(self.raw) };
    }
}

impl<'a> Reader<'a> {
    fn open(
        volumes: &[PathBuf],
        decode_legacy: &'a dyn Fn(&[u8]) -> String,
    ) -> Result<Self, ArchiveError> {
        // SAFETY: no preconditions; null is handled below.
        let raw = unsafe { ffi::archive_read_new() };
        if raw.is_null() {
            return Err(ArchiveError::CorruptSystem {
                source: LibarchiveError {
                    code: -30,
                    message: "archive_read_new failed".into(),
                },
            });
        }
        let mut reader = Self {
            raw,
            position: Arc::default(),
            started: false,
            fatal: false,
            decode_legacy,
        };
        for support in [
            ffi::archive_read_support_format_rar,
            ffi::archive_read_support_format_rar5,
        ] {
            // SAFETY: The reader owns a fresh handle and has not opened any volumes.
            let status = unsafe { support(raw) };
            if status != ffi::ARCHIVE_OK {
                return Err(ArchiveError::SystemUnsupported {
                    format: FORMAT,
                    source: reader.error(status),
                });
            }
        }
        let encoded = volumes
            .iter()
            .map(|path| {
                filename(path).ok_or_else(|| ArchiveError::Open {
                    path: path.clone(),
                    source: io::Error::new(io::ErrorKind::InvalidInput, "NUL in archive path"),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut names: Vec<_> = encoded.iter().map(|path| path.as_ptr()).collect();
        names.push(std::ptr::null());
        // SAFETY: The array and each string are NUL-terminated and live through the call.
        // libarchive copies the names when opening.
        let status = unsafe { open_filenames(raw, names.as_mut_ptr(), BLOCK_SIZE) };
        if status != ffi::ARCHIVE_OK && status != ffi::ARCHIVE_WARN {
            reader.fatal |= status == ffi::ARCHIVE_FATAL;
            return Err(reader.classify(status, true));
        }
        Ok(reader)
    }

    /// The current error as reported by libarchive.
    fn error(&self, code: c_int) -> LibarchiveError {
        // SAFETY: `raw` is valid; the string (if any) is NUL-terminated and owned by the handle.
        let text = unsafe { ffi::archive_error_string(self.raw) };
        let message = if text.is_null() {
            format!("libarchive error {code}")
        } else {
            // SAFETY: non-null and NUL-terminated (see above); copied before the next call.
            let bytes = unsafe { CStr::from_ptr(text) }.to_bytes();
            match std::str::from_utf8(bytes) {
                Ok(s) => s.to_owned(),
                Err(_) => (self.decode_legacy)(bytes),
            }
        };
        LibarchiveError { code, message }
    }

    /// Turns a failed open / header read into the most specific error.
    fn classify(&self, code: c_int, opening: bool) -> ArchiveError {
        let source = self.error(code);
        // SAFETY: `raw` is valid and not in the fatal state (checked first).
        let encrypted =
            !self.fatal && unsafe { ffi::archive_read_has_encrypted_entries(self.raw) } > 0;
        if encrypted || source.message.to_ascii_lowercase().contains("encrypt") {
            ArchiveError::Encrypted
        } else if opening {
            ArchiveError::NotSystemFormat {
                format: FORMAT,
                source,
            }
        } else {
            ArchiveError::CorruptSystem { source }
        }
    }

    fn next(&mut self) -> Result<Option<Header>, ArchiveError> {
        if self.fatal {
            return Err(ArchiveError::CorruptSystem {
                source: self.error(ffi::ARCHIVE_FATAL),
            });
        }
        let mut entry = std::ptr::null_mut();
        // SAFETY: `raw` is open and not fatal; `entry` receives a pointer owned by the handle.
        let status = unsafe { ffi::archive_read_next_header(self.raw, &raw mut entry) };
        self.fatal |= status == ffi::ARCHIVE_FATAL;
        self.update_position();
        match status {
            ffi::ARCHIVE_EOF => return Ok(None),
            // Some conversion warnings still leave a usable entry.
            ffi::ARCHIVE_OK | ffi::ARCHIVE_WARN if !entry.is_null() => {
                self.started = true;
            }
            // Failing on the first header means the format wasn't recognized after all.
            status => return Err(self.classify(status, !self.started)),
        }
        // SAFETY: `entry` is valid until the next next_header call, and every string it returns
        // is NUL-terminated and copied out before then.
        Ok(Some(unsafe { Self::header(entry) }))
    }

    /// Copies an entry's fields.
    ///
    /// # Safety
    /// `entry` must be the entry returned by the last successful `next_header` on this handle.
    unsafe fn header(entry: *mut ffi::archive_entry) -> Header {
        // SAFETY: `entry` is the current entry (the function contract); the wide and narrow
        // strings libarchive returns for it are NUL-terminated and owned by the entry.
        #[cfg(windows)]
        let name = {
            let wide = unsafe { ffi::archive_entry_pathname_w(entry) };
            if wide.is_null() {
                // No Unicode form: libarchive's bytes are in the ANSI code page, which
                // safe_relative_path decodes with the legacy decoder.
                // SAFETY: as above.
                let narrow = unsafe { ffi::archive_entry_pathname(entry) };
                if narrow.is_null() {
                    Vec::new()
                } else {
                    // SAFETY: as above; non-null.
                    unsafe { CStr::from_ptr(narrow) }.to_bytes().to_vec()
                }
            } else {
                let mut len = 0;
                // SAFETY: as above; every unit up to the terminating NUL is inside the name.
                while unsafe { wide.wrapping_add(len).read() } != 0 {
                    len += 1;
                }
                // SAFETY: the `len` units before the NUL were just read.
                String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(wide, len) })
                    .into_bytes()
            }
        };
        #[cfg(not(windows))]
        let name = {
            // SAFETY: The entry owns both strings until the next header.
            let utf8 = unsafe { ffi::archive_entry_pathname_utf8(entry) };
            let path = if utf8.is_null() {
                // SAFETY: The entry is still current.
                unsafe { ffi::archive_entry_pathname(entry) }
            } else {
                utf8
            };
            if path.is_null() {
                Vec::new()
            } else {
                // SAFETY: The non-null pointer names a NUL-terminated string in the entry.
                unsafe { CStr::from_ptr(path) }.to_bytes().to_vec()
            }
        };
        #[cfg(not(windows))]
        // SAFETY: The entry is still current, and only the presence of a link is queried.
        let hardlink = !unsafe { ffi::archive_entry_hardlink(entry) }.is_null();
        #[cfg(windows)]
        let hardlink = {
            // SAFETY: as above.
            let hardlink_w = unsafe { ffi::archive_entry_hardlink_w(entry) };
            // Asked only when there is no wide link name, as before.
            !hardlink_w.is_null() || {
                // SAFETY: as above.
                let narrow = unsafe { ffi::archive_entry_hardlink(entry) };
                !narrow.is_null()
            }
        };
        // SAFETY: as above.
        let filetype = unsafe { ffi::archive_entry_filetype(entry) };
        let kind = match filetype & AE_IFMT {
            _ if hardlink => EntryType::Other,
            AE_IFREG => EntryType::File,
            AE_IFDIR => EntryType::Dir,
            _ => EntryType::Other,
        };
        // SAFETY: as above.
        let size = unsafe { ffi::archive_entry_size(entry) };
        // SAFETY: as above.
        let encrypted = unsafe { ffi::archive_entry_is_encrypted(entry) } != 0;
        // SAFETY: as above.
        let dated = unsafe { ffi::archive_entry_mtime_is_set(entry) } != 0;
        // SAFETY: as above.
        let secs = unsafe { ffi::archive_entry_mtime(entry) };
        // SAFETY: as above.
        let nanos = unsafe { ffi::archive_entry_mtime_nsec(entry) };
        let modified = dated
            .then(|| dates::from_unix(secs, u32::try_from(nanos).unwrap_or(0)))
            .flatten();
        Header {
            name,
            size: u64::try_from(size).unwrap_or(0),
            kind,
            encrypted,
            modified,
        }
    }

    fn update_position(&self) {
        if self.fatal {
            return;
        }
        // SAFETY: `raw` is valid and not fatal; -1 is the raw (compressed) end of the filters.
        let bytes = unsafe { ffi::archive_filter_bytes(self.raw, -1) };
        self.position
            .store(u64::try_from(bytes).unwrap_or(0), Ordering::Relaxed);
    }
}

impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.fatal {
            return Err(io::Error::other(self.error(ffi::ARCHIVE_FATAL)));
        }
        // SAFETY: `buf` is valid for `buf.len()` writable bytes; libarchive writes at most that.
        let n = unsafe { ffi::archive_read_data(self.raw, buf.as_mut_ptr().cast(), buf.len()) };
        let Ok(n) = usize::try_from(n) else {
            let code = c_int::try_from(n).unwrap_or(ffi::ARCHIVE_FATAL);
            self.fatal |= code == ffi::ARCHIVE_FATAL;
            return Err(io::Error::other(self.error(code)));
        };
        self.update_position();
        Ok(n)
    }
}

/// Lists entries, stopping at item `max` (a solid RAR has to decode to skip, so the rest is not
/// read just for totals).
pub(super) fn list(
    path: &Path,
    max: usize,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> Result<ArchiveListing, ArchiveError> {
    let mut reader = Reader::open(&rar_volumes(path), decode_legacy)?;
    let mut listing = ArchiveListing {
        complete: true,
        ..ArchiveListing::default()
    };
    while let Some(header) = reader.next()? {
        if header.kind == EntryType::Other {
            continue;
        }
        if listing.is_full(max) {
            listing.complete = false;
            break;
        }
        let is_dir = header.kind == EntryType::Dir;
        let item = ArchiveItem {
            path: display_name(&header.name, decode_legacy),
            size: if is_dir { 0 } else { header.size },
            is_dir,
            compressed_size: None,
            modified: None,
            entry_index: None,
        };
        listing.push(item, max);
    }
    Ok(listing)
}

/// Extracts with the shared rules; progress is compressed bytes read out of all volumes.
pub(super) fn extract(
    archive: &Path,
    dest: &Path,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    let volumes = rar_volumes(archive);
    let total = volumes
        .iter()
        .filter_map(|p| fs::metadata(p).ok())
        .map(|m| m.len())
        .sum();
    let mut reader = Reader::open(&volumes, opts.decode_legacy)?;
    let sums = rar_sums::read(&volumes);
    let known = sums.as_ref().map(|sums| |size, crc| sums.has(size, crc));
    let places = Places::new(dest);
    let mut summary = ExtractSummary::default();
    let mut progress = ExtractProgress {
        total,
        ..ExtractProgress::default()
    };
    (opts.progress)(progress);
    while let Some(header) = reader.next()? {
        progress.done = reader.position.load(Ordering::Relaxed).min(total);
        (opts.progress)(progress);
        if cancelled(opts) {
            summary.cancelled = true;
            return Ok(summary);
        }
        let Some(rel) = places.relative(&header.name, opts.decode_legacy) else {
            summary.skipped_unsafe += 1;
            continue;
        };
        let target = dest.join(&rel);
        match header.kind {
            EntryType::Dir => {
                fs::create_dir_all(&target).map_err(|source| ArchiveError::Create {
                    path: target.clone(),
                    source,
                })?;
                places.date_folder(rel, header.modified);
                summary.dirs += 1;
            }
            EntryType::File => {
                if header.encrypted {
                    return Err(ArchiveError::Encrypted);
                }
                let position = Arc::clone(&reader.position);
                let mut on_bytes = |_: u64| {
                    progress.done = position.load(Ordering::Relaxed).min(total);
                    (opts.progress)(progress);
                };
                let modified = header.modified;
                match &known {
                    Some(known) => {
                        let file = Verified::new(&mut reader, known);
                        write_new_file(&target, file, None, modified, &mut on_bytes, opts)
                    }
                    None => {
                        write_new_file(&target, &mut reader, None, modified, &mut on_bytes, opts)
                    }
                }?
                .count(&mut summary);
                progress.files = summary.files;
            }
            EntryType::Other => summary.skipped_unsafe += 1,
        }
    }
    places.set_folder_dates();
    summary.cancelled = cancelled(opts);
    if !summary.cancelled {
        // The position stops short of the end (trailing headers are never read).
        progress.done = total;
        (opts.progress)(progress);
    }
    Ok(summary)
}

#[cfg(test)]
pub(super) fn version() -> (i32, i32) {
    // SAFETY: This version query takes no arguments and has no preconditions.
    (
        unsafe { ffi::archive_version_number() },
        ffi::ARCHIVE_VERSION_NUMBER,
    )
}
