// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Reader backed by the statically linked libarchive release.
//!
//! Only the reading side is used, and entries are written by the shared code in `archive.rs`, so
//! libarchive never touches the destination. Only the RAR formats are enabled, with no external
//! compression programs.
//!
//! The archive's own files are opened here too ([`Input`]) so helper processes started during
//! extraction do not inherit open archive handles (#2889).

use super::contents::{Each, Found, FoundKind};
use super::{
    ArchiveError, ArchiveKind, ArchiveListing, ExtractOptions, ExtractProgress, ExtractSummary,
    LibarchiveError, Place, Places, Verified, Watch, cancelled, dates,
    rar_sums::{self, Stated},
    rar_volumes, shortlist,
    split::SplitFile,
};
use std::ffi::{CStr, c_int};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
mod bindings;
use bindings as ffi;

const AE_IFMT: ffi::mode_t = 0o170_000;
const AE_IFREG: ffi::mode_t = 0o100_000;
const AE_IFDIR: ffi::mode_t = 0o040_000;
const FORMAT: &str = ArchiveKind::Rar.label();
/// libarchive's read buffer per volume.
const BLOCK_SIZE: usize = 64 * 1024;

/// The files libarchive reads, one after the other.
struct Input {
    file: SplitFile,
    /// What libarchive was given last; it stays as it is until libarchive asks for more.
    block: Vec<u8>,
    /// Why reading failed, which libarchive isn't told.
    failed: Option<io::Error>,
}

impl Input {
    fn new(volumes: Vec<PathBuf>) -> Result<Self, ArchiveError> {
        Ok(Self {
            file: SplitFile::joined(volumes)?,
            block: vec![0; BLOCK_SIZE],
            failed: None,
        })
    }

    unsafe extern "C" fn read(
        _: *mut ffi::archive,
        data: *mut std::ffi::c_void,
        block: *mut *const std::ffi::c_void,
    ) -> isize {
        // SAFETY: `data` is the `Input` the archive was opened with. It outlives the archive, and
        // is used by nothing else while libarchive runs.
        let input = unsafe { &mut *data.cast::<Self>() };
        let read = loop {
            match input.file.read(&mut input.block) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                read => break read,
            }
        };
        match read {
            Ok(n) => {
                // SAFETY: libarchive passes a valid place for the pointer.
                unsafe { block.write(input.block.as_ptr().cast()) };
                isize::try_from(n).unwrap_or(-1)
            }
            Err(e) => {
                input.failed = Some(e);
                -1
            }
        }
    }

    unsafe extern "C" fn seek(
        _: *mut ffi::archive,
        data: *mut std::ffi::c_void,
        offset: i64,
        whence: c_int,
    ) -> i64 {
        // SAFETY: as in `read`.
        let input = unsafe { &mut *data.cast::<Self>() };
        let to = match whence {
            1 => SeekFrom::Current(offset),
            2 => SeekFrom::End(offset),
            _ => SeekFrom::Start(u64::try_from(offset).unwrap_or(0)),
        };
        match input.file.seek(to) {
            Ok(at) => i64::try_from(at).unwrap_or_else(|_| i64::from(ffi::ARCHIVE_FATAL)),
            Err(e) => {
                input.failed = Some(e);
                i64::from(ffi::ARCHIVE_FATAL)
            }
        }
    }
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
    /// What `raw` reads, from `Box::into_raw`; freed after it.
    input: *mut Input,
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
        // SAFETY: `input` came from Box::into_raw, and `raw`, the only other user, is gone.
        drop(unsafe { Box::from_raw(self.input) });
    }
}

impl<'a> Reader<'a> {
    fn open(
        volumes: &[PathBuf],
        decode_legacy: &'a dyn Fn(&[u8]) -> String,
    ) -> Result<Self, ArchiveError> {
        let input = Box::new(Input::new(volumes.to_vec())?);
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
            input: Box::into_raw(input),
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
        // Lets it pass over content instead of reading it.
        // SAFETY: `raw` is an unopened read handle.
        unsafe { ffi::archive_read_set_seek_callback(raw, Input::seek) };
        // SAFETY: as above. `input` lives until after `raw` is freed; there is nothing to do as it
        // is opened or closed, so those callbacks are null.
        let status = unsafe {
            ffi::archive_read_open(
                raw,
                reader.input.cast(),
                std::ptr::null(),
                Input::read,
                std::ptr::null(),
            )
        };
        if status != ffi::ARCHIVE_OK && status != ffi::ARCHIVE_WARN {
            reader.fatal |= status == ffi::ARCHIVE_FATAL;
            return Err(reader.classify(status, true));
        }
        Ok(reader)
    }

    /// The current error as reported by libarchive.
    fn error(&self, code: c_int) -> LibarchiveError {
        // SAFETY: `input` is valid, and libarchive, its only other user, isn't running.
        if let Some(failed) = unsafe { &(*self.input).failed } {
            return LibarchiveError {
                code,
                message: failed.to_string(),
            };
        }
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

    /// Whether libarchive can tell encrypted entries of this format. Asked after an entry was read.
    fn knows_encryption(&self) -> bool {
        /// `ARCHIVE_READ_FORMAT_ENCRYPTION_UNSUPPORTED`
        const UNSUPPORTED: c_int = -2;
        // SAFETY: `raw` is valid and not in the fatal state (checked first).
        !self.fatal && unsafe { ffi::archive_read_has_encrypted_entries(self.raw) } != UNSUPPORTED
    }

    /// Turns a failed open / header read into the most specific error.
    fn classify(&self, code: c_int, opening: bool) -> ArchiveError {
        let source = self.error(code);
        // SAFETY: `raw` is valid and not in the fatal state (checked first).
        let encrypted =
            !self.fatal && unsafe { ffi::archive_read_has_encrypted_entries(self.raw) } > 0;
        if encrypted || source.message.to_ascii_lowercase().contains("encrypt") {
            ArchiveError::Locked { format: FORMAT }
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

    /// Decodes the rest of the current entry for nothing, where going on would do so anyway
    /// ([`reads_through`]): libarchive does it in one call, which neither stops nor says how far it
    /// is. What is wrong with the data is left for the next call to say.
    fn pass_over(&mut self, watch: Watch<'_>) {
        let mut buf = vec![0u8; BLOCK_SIZE];
        while !watch.cancel.load(Ordering::Relaxed) && self.read(&mut buf).is_ok_and(|n| n > 0) {
            (watch.tick)(self.position.load(Ordering::Relaxed));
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

/// Size of every RAR volume, for progress.
pub(super) fn size(path: &Path) -> Option<u64> {
    rar_volumes(path).iter().try_fold(0u64, |total, path| {
        Some(total.saturating_add(fs::metadata(path).ok()?.len()))
    })
}

/// Lists entries, stopping at item `max` (a solid RAR has to decode to skip, so the rest is not
/// read just for totals).
pub(super) fn list(
    path: &Path,
    max: usize,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> Result<ArchiveListing, ArchiveError> {
    let watch = Watch {
        cancel: &AtomicBool::new(false),
        tick: &|_| {},
    };
    shortlist(max, false, decode_legacy, |each| {
        let items: Each<'_> = &mut |found: Found<'_>| {
            if found.kind == FoundKind::Link {
                ControlFlow::Continue(())
            } else {
                each(found)
            }
        };
        scan(path, watch, decode_legacy, items)
    })
}

/// Goes through the entries.
pub(super) fn scan(
    path: &Path,
    watch: Watch<'_>,
    decode_legacy: &dyn Fn(&[u8]) -> String,
    each: Each<'_>,
) -> Result<(), ArchiveError> {
    let volumes = rar_volumes(path);
    let mut reader = Reader::open(&volumes, decode_legacy)?;
    let reads_through = reads_through(&volumes);
    let mut index = 0;
    while let Some(header) = reader.next()? {
        (watch.tick)(reader.position.load(Ordering::Relaxed));
        let found = Found {
            index,
            name: &header.name,
            kind: match header.kind {
                EntryType::File => FoundKind::File,
                EntryType::Dir => FoundKind::Folder,
                EntryType::Other => FoundKind::Link,
            },
            size: if header.kind == EntryType::Dir {
                0
            } else {
                header.size
            },
            packed: None,
            modified: header.modified,
            encrypted: header.encrypted,
            crc32: None,
            method: None,
        };
        if each(found).is_break() {
            break;
        }
        if reads_through && !header.encrypted {
            reader.pass_over(watch);
        }
        // Going on would decode what is left of the entry.
        if watch.cancel.load(Ordering::Relaxed) {
            break;
        }
        index += 1;
    }
    Ok(())
}

/// Whether getting to the next entry means decoding this one, whatever is made of it.
fn reads_through(volumes: &[PathBuf]) -> bool {
    volumes
        .first()
        .is_some_and(|first| rar_sums::is_solid(first))
}

/// Takes entries out with the shared rules; progress is compressed bytes read out of all volumes.
pub(super) fn extract(
    archive: &Path,
    places: &Places<'_>,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    let volumes = rar_volumes(archive);
    let total = size(archive).unwrap_or(0);
    let mut reader = Reader::open(&volumes, opts.decode_legacy)?;
    let stated = rar_sums::read(&volumes);
    let locked = matches!(stated, Stated::Locked);
    let sums = stated.sums();
    let known = sums.as_ref().map(|sums| |size, crc| sums.has(size, crc));
    let dest = places.dest;
    let reads_through = reads_through(&volumes);
    let mut summary = ExtractSummary::default();
    let mut progress = ExtractProgress {
        total,
        ..ExtractProgress::default()
    };
    (opts.progress)(progress);
    for index in 0..places.end() {
        // Asked first: going on may decode what is left of an entry.
        if cancelled(opts) {
            summary.cancelled = true;
            return Ok(summary);
        }
        let Some(header) = reader.next()? else {
            break;
        };
        progress.done = reader.position.load(Ordering::Relaxed).min(total);
        (opts.progress)(progress);
        let rel = match places.place(index, &header.name, opts.decode_legacy) {
            Place::At(rel) => rel,
            Place::Skip => {
                if reads_through && !header.encrypted {
                    let tick = |done: u64| {
                        (opts.progress)(ExtractProgress {
                            done: done.min(total),
                            ..progress
                        });
                    };
                    reader.pass_over(Watch {
                        cancel: opts.cancel,
                        tick: &tick,
                    });
                }
                continue;
            }
            Place::Unsafe => {
                summary.skipped_unsafe += 1;
                continue;
            }
        };
        match header.kind {
            EntryType::Dir => {
                dest.make_folder(&rel)?;
                places.date_folder(rel, header.modified);
                summary.dirs += 1;
            }
            EntryType::File => {
                // Of an archive with both kinds of files, only a DLL that knows encryption can say
                // which this is.
                if header.encrypted || (locked && !reader.knows_encryption()) {
                    return Err(ArchiveError::Locked { format: FORMAT });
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
                        dest.write(&rel, file, None, modified, &mut on_bytes, opts)
                    }
                    None => dest.write(&rel, &mut reader, None, modified, &mut on_bytes, opts),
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
