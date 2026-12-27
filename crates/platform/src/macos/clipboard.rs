// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Images, plain text, and local file URLs on the macOS general pasteboard.

use std::ffi::CString;
use std::io::{self, Cursor};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};

use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder as _, ImageFormat, ImageReader, Limits};
use objc2::runtime::ProtocolObject;
use objc2::{
    ClassType as _, msg_send,
    rc::{Retained, autoreleasepool},
};
use objc2_app_kit::{
    NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypePNG,
    NSPasteboardTypeString, NSPasteboardTypeTIFF, NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSData, NSString, NSURL};
use parking_lot::Mutex;

use crate::error::PlatformError;
use crate::types::{ClipboardData, ClipboardFiles};

#[cfg(test)]
mod tests;

const HAS_FILES: u64 = 1 << 32;
const HAS_DATA: u64 = 1 << 33;
const HAS_PATHS: u64 = 1 << 34;
const MAX_CLIPBOARD_BYTES: usize = arke_core::filetype::MAX_THUMBNAIL_SOURCE as usize;
const MAX_IMAGE_DIMENSION: u32 = 16_384;
const MAX_IMAGE_PIXELS: u64 = 64 * 1024 * 1024;
const MAX_DECODE_ALLOC: u64 = 512 * 1024 * 1024;

static GENERAL: FileClipboard = FileClipboard::new();

/// The process's view of the shared file clipboard.
pub const fn general() -> &'static FileClipboard {
    &GENERAL
}

/// Pasteboard ownership and the formats available for display in the app.
pub struct FileClipboard {
    state: Mutex<State>,
    snapshot: AtomicU64,
}

struct State {
    observed: Option<isize>,
    ownership: Ownership,
}

#[derive(Eq, PartialEq)]
enum Ownership {
    External,
    Written { generation: isize, cut: bool },
    Deferred { generation: isize, cut: bool },
    Consumed(isize),
}

impl FileClipboard {
    const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                observed: None,
                ownership: Ownership::External,
            }),
            snapshot: AtomicU64::new(0),
        }
    }

    /// Sequence and file availability from the latest observation. Safe to read while drawing.
    pub fn snapshot(&self) -> u64 {
        self.snapshot.load(Ordering::Acquire)
    }

    /// The cached sequence used by the UI to identify its cut marks.
    pub fn sequence(&self) -> u32 {
        self.snapshot() as u32
    }

    /// Checks the live generation before following an application-local clipboard record.
    pub fn matches_sequence(&self, sequence: u32) -> bool {
        autoreleasepool(|_| general_board().is_ok_and(|board| self.matches_on(&board, sequence)))
    }

    fn matches_on(&self, board: &NSPasteboard, sequence: u32) -> bool {
        let state = self.state.lock();
        let generation = board.changeCount();
        generation as u32 == sequence && state.ownership != Ownership::Consumed(generation)
    }

    /// Whether the observed pasteboard offers file URLs. Does not ask AppKit for data.
    pub fn has_files(&self) -> bool {
        self.snapshot() & HAS_FILES != 0
    }

    /// Whether files have stable paths that a Finder alias can reference. No payload is read.
    pub fn has_paths(&self) -> bool {
        self.snapshot() & HAS_PATHS != 0
    }

    /// Whether the observed pasteboard offers an image or plain text without file URLs.
    /// Does not ask AppKit for payload data.
    pub fn has_data(&self) -> bool {
        self.snapshot() & HAS_DATA != 0
    }

    /// Observes the ownership and advertised formats on a worker. File data is read only on paste.
    pub fn refresh(&self) -> u64 {
        autoreleasepool(|_| {
            if let Ok(board) = general_board() {
                return self.refresh_on(&board);
            }
            let mut state = self.state.lock();
            state.observed = None;
            state.ownership = Ownership::External;
            self.snapshot.store(0, Ordering::Release);
            drop(state);
            0
        })
    }

    fn refresh_on(&self, board: &NSPasteboard) -> u64 {
        let mut state = self.state.lock();
        let generation = board.changeCount();
        if state.ownership != Ownership::Consumed(generation) {
            let (has_files, has_data) = advertised_kinds(board);
            if board.changeCount() == generation {
                if state.observed != Some(generation) {
                    state.ownership = Ownership::External;
                }
                self.record(&mut state, generation, has_files, has_data);
            }
        }
        drop(state);
        self.snapshot()
    }

    /// Records a cooperating helper's completed write without requesting deferred file data.
    pub fn adopt_file_write(&self, sequence: u32, cut: bool) -> Result<(), PlatformError> {
        autoreleasepool(|_| {
            let board = general_board()?;
            self.adopt_on(&board, sequence, cut)
        })
    }

    fn adopt_on(
        &self,
        board: &NSPasteboard,
        sequence: u32,
        cut: bool,
    ) -> Result<(), PlatformError> {
        let mut state = self.state.lock();
        let generation = board.changeCount();
        if generation as u32 != sequence
            || !board
                .types()
                .is_some_and(|types| types.containsObject(file_type()))
        {
            return Err(PlatformError::ClipboardBusy);
        }
        state.ownership = Ownership::Deferred { generation, cut };
        self.record(&mut state, generation, true, false);
        drop(state);
        Ok(())
    }

    /// Writes one standard pasteboard item for each file and remembers cut intent locally.
    pub fn write(&self, files: &ClipboardFiles) -> Result<u32, PlatformError> {
        autoreleasepool(|_| {
            let board = general_board()?;
            self.write_on(&board, files)
        })
    }

    /// Replaces the pasteboard with text and releases any file-cut ownership.
    pub fn write_text(&self, text: &str) -> Result<(), PlatformError> {
        autoreleasepool(|_| {
            let board = general_board()?;
            self.write_text_on(&board, text)
        })
    }

    fn write_text_on(&self, board: &NSPasteboard, text: &str) -> Result<(), PlatformError> {
        let text = NSString::from_str(text);
        let mut state = self.state.lock();
        state.ownership = Ownership::External;
        state.observed = None;
        self.snapshot.store(0, Ordering::Release);
        let generation = board.clearContents();
        if board.changeCount() != generation
            || !board.setString_forType(&text, text_type())
            || board.changeCount() != generation
        {
            return Err(PlatformError::ClipboardBusy);
        }
        self.record(&mut state, generation, false, true);
        drop(state);
        Ok(())
    }

    fn write_on(&self, board: &NSPasteboard, files: &ClipboardFiles) -> Result<u32, PlatformError> {
        if files.paths.is_empty() {
            return Err(PlatformError::ClipboardEmpty);
        }
        let items = files
            .paths
            .iter()
            .map(|path| file_item(path))
            .collect::<Result<Vec<_>, _>>()?;
        let items = NSArray::from_retained_slice(&items);
        let mut state = self.state.lock();
        let generation = board.clearContents();
        state.ownership = Ownership::External;
        state.observed = None;
        if board.changeCount() != generation
            || !board.writeObjects(&items)
            || board.changeCount() != generation
        {
            return Err(PlatformError::ClipboardBusy);
        }
        state.ownership = Ownership::Written {
            generation,
            cut: files.cut,
        };
        self.record(&mut state, generation, true, false);
        drop(state);
        Ok(generation as u32)
    }

    /// Reads the current file URLs and associates a cut only with a generation written by ArkeX.
    pub fn read(&self) -> Result<Option<(ClipboardFiles, u32)>, PlatformError> {
        autoreleasepool(|_| {
            let board = general_board()?;
            self.read_on(&board)
        })
    }

    fn read_on(
        &self,
        board: &NSPasteboard,
    ) -> Result<Option<(ClipboardFiles, u32)>, PlatformError> {
        let state = self.state.lock();
        let generation = board.changeCount();
        if state.ownership == Ownership::Consumed(generation) {
            return Ok(None);
        }
        let has_files = board
            .types()
            .is_some_and(|types| types.containsObject(file_type()));
        if !has_files {
            return if board.changeCount() == generation {
                Ok(None)
            } else {
                Err(PlatformError::ClipboardBusy)
            };
        }
        drop(state);
        let items = board
            .pasteboardItems()
            .ok_or(PlatformError::ClipboardBusy)?;
        let mut paths = Vec::new();
        for item in &*items {
            if item.types().containsObject(file_type()) {
                let serialized = item
                    .stringForType(file_type())
                    .ok_or(PlatformError::ClipboardBusy)?;
                paths.push(file_path(&serialized)?);
            }
        }
        if board.changeCount() != generation {
            return Err(PlatformError::ClipboardBusy);
        }
        if paths.is_empty() {
            return Err(PlatformError::ClipboardBusy);
        }
        let state = self.state.lock();
        if state.ownership == Ownership::Consumed(generation) {
            return Ok(None);
        }
        let cut = matches!(state.ownership,
            Ownership::Written { generation: written, cut: true }
                | Ownership::Deferred { generation: written, cut: true } if written == generation);
        drop(state);
        Ok(Some((ClipboardFiles { paths, cut }, generation as u32)))
    }

    /// Reads image or plain-text data when no file URLs are advertised. Background thread only.
    pub fn read_data(&self) -> Result<Option<ClipboardData>, PlatformError> {
        autoreleasepool(|_| {
            let board = general_board()?;
            self.read_data_on(&board, None)
        })
    }

    /// Reads image or plain-text data only when the pasteboard still matches `sequence`.
    pub fn read_data_for_sequence(
        &self,
        sequence: u32,
    ) -> Result<Option<ClipboardData>, PlatformError> {
        autoreleasepool(|_| {
            let board = general_board()?;
            self.read_data_on(&board, Some(sequence))
        })
    }

    fn read_data_on(
        &self,
        board: &NSPasteboard,
        expected: Option<u32>,
    ) -> Result<Option<ClipboardData>, PlatformError> {
        self.read_data_with(board, expected, decode_payload)
    }

    fn read_data_with(
        &self,
        board: &NSPasteboard,
        expected: Option<u32>,
        decode: impl FnOnce(RawPayload) -> Result<Option<ClipboardData>, PlatformError>,
    ) -> Result<Option<ClipboardData>, PlatformError> {
        let generation = {
            let state = self.state.lock();
            let generation = board.changeCount();
            if expected.is_some_and(|seq| generation as u32 != seq) {
                return Err(PlatformError::ClipboardBusy);
            }
            if state.ownership == Ownership::Consumed(generation) {
                return Ok(None);
            }
            drop(state);
            generation
        };
        let Some(payload) = read_raw_payload(board, generation)? else {
            return Ok(None);
        };
        let decoded = decode(payload)?;
        let state = self.state.lock();
        let still_valid =
            board.changeCount() == generation && state.ownership != Ownership::Consumed(generation);
        drop(state);
        if !still_valid {
            return Err(PlatformError::ClipboardBusy);
        }
        Ok(decoded)
    }

    /// Completes a cut without risking removal of a newer pasteboard owner.
    pub fn consume_cut(&self, sequence: u32) {
        autoreleasepool(|_| {
            if let Ok(board) = general_board() {
                self.consume_on(&board, sequence);
            }
        });
    }

    fn consume_on(&self, board: &NSPasteboard, sequence: u32) {
        let mut state = self.state.lock();
        let generation = board.changeCount();
        if generation as u32 == sequence
            && matches!(state.ownership, Ownership::Written { generation: written, .. } | Ownership::Deferred { generation: written, .. } if written == generation)
        {
            let generation = if matches!(state.ownership, Ownership::Deferred { cut: true, .. }) {
                board.clearContents()
            } else {
                generation
            };
            state.ownership = Ownership::Consumed(generation);
            self.record(&mut state, generation, false, false);
        }
        drop(state);
    }

    fn record(&self, state: &mut State, generation: isize, has_files: bool, has_data: bool) {
        state.observed = Some(generation);
        let flags = if has_files {
            HAS_FILES
                | if matches!(state.ownership, Ownership::Deferred { .. }) {
                    0
                } else {
                    HAS_PATHS
                }
        } else if has_data {
            HAS_DATA
        } else {
            0
        };
        let status = if flags != 0 {
            flags | u64::from(generation as u32)
        } else {
            0
        };
        self.snapshot.store(status, Ordering::Release);
    }
}

fn general_board() -> Result<Retained<NSPasteboard>, PlatformError> {
    // SAFETY: AppKit declares this class method. Check for nil when the pasteboard server is unavailable.
    let board: Option<Retained<NSPasteboard>> =
        unsafe { msg_send![NSPasteboard::class(), generalPasteboard] };
    board.ok_or(PlatformError::ClipboardBusy)
}

fn file_type() -> &'static NSString {
    // SAFETY: AppKit exports this immutable, process-lifetime type identifier.
    unsafe { NSPasteboardTypeFileURL }
}

fn text_type() -> &'static NSString {
    // SAFETY: AppKit exports this immutable, process-lifetime type identifier.
    unsafe { NSPasteboardTypeString }
}

fn png_type() -> &'static NSString {
    // SAFETY: AppKit exports this immutable, process-lifetime type identifier.
    unsafe { NSPasteboardTypePNG }
}

fn tiff_type() -> &'static NSString {
    // SAFETY: AppKit exports this immutable, process-lifetime type identifier.
    unsafe { NSPasteboardTypeTIFF }
}

fn advertised_kinds(board: &NSPasteboard) -> (bool, bool) {
    let Some(types) = board.types() else {
        return (false, false);
    };
    let has_files = types.containsObject(file_type());
    let has_data = !has_files
        && (types.containsObject(png_type())
            || types.containsObject(tiff_type())
            || types.containsObject(text_type()));
    (has_files, has_data)
}

enum RawPayload {
    Png(Vec<u8>),
    Tiff(Vec<u8>),
    Utf8Text(Vec<u8>),
    Text(String),
}

fn check_same_generation(board: &NSPasteboard, generation: isize) -> Result<(), PlatformError> {
    if board.changeCount() == generation {
        Ok(())
    } else {
        Err(PlatformError::ClipboardBusy)
    }
}

fn read_bounded_data(
    board: &NSPasteboard,
    kind: &NSString,
    generation: isize,
) -> Result<Option<Vec<u8>>, PlatformError> {
    let data: Option<Retained<NSData>> = board.dataForType(kind);
    check_same_generation(board, generation)?;
    let Some(data) = data else {
        return Ok(None);
    };
    if data.len() > MAX_CLIPBOARD_BYTES {
        return Err(invalid_data(
            "clipboard payload exceeds the maximum supported size",
        ));
    }
    Ok(Some(data.to_vec()))
}

fn read_raw_payload(
    board: &NSPasteboard,
    generation: isize,
) -> Result<Option<RawPayload>, PlatformError> {
    let Some(types) = board.types() else {
        check_same_generation(board, generation)?;
        return Ok(None);
    };
    check_same_generation(board, generation)?;
    if types.containsObject(file_type()) {
        return Ok(None);
    }
    let has_png = types.containsObject(png_type());
    let has_tiff = types.containsObject(tiff_type());
    if has_png && let Some(bytes) = read_bounded_data(board, png_type(), generation)? {
        return Ok(Some(RawPayload::Png(bytes)));
    }
    if has_tiff && let Some(bytes) = read_bounded_data(board, tiff_type(), generation)? {
        return Ok(Some(RawPayload::Tiff(bytes)));
    }
    if has_png || has_tiff {
        return Err(PlatformError::ClipboardBusy);
    }
    if types.containsObject(text_type()) {
        if let Some(bytes) = read_bounded_data(board, text_type(), generation)? {
            return Ok(Some(RawPayload::Utf8Text(bytes)));
        }
        let Some(text) = board.stringForType(text_type()) else {
            return Err(PlatformError::ClipboardBusy);
        };
        check_same_generation(board, generation)?;
        if text.length() > MAX_CLIPBOARD_BYTES || text.len() > MAX_CLIPBOARD_BYTES {
            return Err(invalid_data(
                "clipboard text exceeds the maximum supported size",
            ));
        }
        let text = text.to_string();
        if text.len() > MAX_CLIPBOARD_BYTES {
            return Err(invalid_data(
                "clipboard text exceeds the maximum supported size",
            ));
        }
        return Ok(Some(RawPayload::Text(text)));
    }
    Ok(None)
}

fn file_item(
    path: &Path,
) -> Result<Retained<ProtocolObject<dyn NSPasteboardWriting>>, PlatformError> {
    if !local_path(path) {
        return Err(invalid_url());
    }
    let bytes = CString::new(path.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    // SAFETY: The path is absolute and the NUL-terminated bytes live through the call.
    let url = unsafe {
        NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(
            NonNull::from(bytes.as_bytes_with_nul()).cast(),
            false,
            None,
        )
    };
    let serialized = url.absoluteString().ok_or_else(invalid_url)?;
    let item = NSPasteboardItem::new();
    if !item.setString_forType(&serialized, file_type()) {
        return Err(PlatformError::ClipboardBusy);
    }
    Ok(ProtocolObject::from_retained(item))
}

fn file_path(serialized: &NSString) -> Result<PathBuf, PlatformError> {
    if serialized.len() > 4 * libc::PATH_MAX as usize {
        return Err(invalid_url());
    }
    let url = NSURL::URLWithString(serialized).ok_or_else(invalid_url)?;
    let path =
        super::local_file_url_path(&url, 4 * libc::PATH_MAX as usize).ok_or_else(invalid_url)?;
    if path.as_os_str().as_bytes().len() >= libc::PATH_MAX as usize {
        return Err(invalid_url());
    }
    Ok(path)
}

fn local_path(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|part| part == Component::ParentDir)
}

fn invalid_url() -> PlatformError {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid local file URL on the pasteboard",
    )
    .into()
}

fn invalid_data(message: &'static str) -> PlatformError {
    io::Error::new(io::ErrorKind::InvalidData, message).into()
}

fn decode_payload(payload: RawPayload) -> Result<Option<ClipboardData>, PlatformError> {
    match payload {
        RawPayload::Png(bytes) => Ok(Some(ClipboardData::Png(validate_png(bytes)?))),
        RawPayload::Tiff(bytes) => Ok(Some(ClipboardData::Png(tiff_to_png(&bytes)?))),
        RawPayload::Utf8Text(bytes) => {
            if bytes.is_empty() {
                return Ok(None);
            }
            if bytes.len() > MAX_CLIPBOARD_BYTES {
                return Err(invalid_data(
                    "clipboard text exceeds the maximum supported size",
                ));
            }
            let text = String::from_utf8(bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            Ok(Some(ClipboardData::Text(text)))
        }
        RawPayload::Text(text) => Ok((!text.is_empty()).then_some(ClipboardData::Text(text))),
    }
}

fn validate_png(bytes: Vec<u8>) -> Result<Vec<u8>, PlatformError> {
    if bytes.is_empty() {
        return Err(invalid_data("empty PNG data on the pasteboard"));
    }
    if bytes.len() > MAX_CLIPBOARD_BYTES {
        return Err(invalid_data(
            "clipboard image exceeds the maximum supported size",
        ));
    }
    let _ = decode_bounded_image(&bytes, ImageFormat::Png)?;
    Ok(bytes)
}

fn tiff_to_png(bytes: &[u8]) -> Result<Vec<u8>, PlatformError> {
    if bytes.is_empty() {
        return Err(invalid_data("empty TIFF data on the pasteboard"));
    }
    if bytes.len() > MAX_CLIPBOARD_BYTES {
        return Err(invalid_data(
            "clipboard image exceeds the maximum supported size",
        ));
    }
    let image = decode_bounded_image(bytes, ImageFormat::Tiff)?;
    encode_png(&image)
}

fn decode_bounded_image(bytes: &[u8], format: ImageFormat) -> Result<DynamicImage, PlatformError> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let (width, height) = decoder.dimensions();
    let pixels = u64::from(width).checked_mul(u64::from(height));
    let rgba_bytes = pixels.and_then(|count| count.checked_mul(4));
    if width == 0
        || height == 0
        || width > MAX_IMAGE_DIMENSION
        || height > MAX_IMAGE_DIMENSION
        || pixels.is_none_or(|count| count > MAX_IMAGE_PIXELS)
        || rgba_bytes.is_none_or(|size| size > MAX_DECODE_ALLOC)
        || decoder.total_bytes() > MAX_DECODE_ALLOC
    {
        return Err(invalid_data(
            "clipboard image dimensions exceed the decode limit",
        ));
    }
    let orientation = decoder
        .orientation()
        .ok()
        .filter(|value| *value != Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    Ok(image)
}

fn encode_png(image: &DynamicImage) -> Result<Vec<u8>, PlatformError> {
    let mut png = Vec::new();
    let result = match image {
        DynamicImage::ImageRgb8(_)
        | DynamicImage::ImageRgba8(_)
        | DynamicImage::ImageLuma8(_)
        | DynamicImage::ImageLumaA8(_)
        | DynamicImage::ImageRgb16(_)
        | DynamicImage::ImageRgba16(_)
        | DynamicImage::ImageLuma16(_)
        | DynamicImage::ImageLumaA16(_) => {
            image.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        }
        other if other.color().has_alpha() => DynamicImage::ImageRgba8(other.to_rgba8())
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png),
        other => DynamicImage::ImageRgb8(other.to_rgb8())
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png),
    };
    result.map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if png.len() > MAX_CLIPBOARD_BYTES {
        return Err(invalid_data(
            "encoded clipboard image exceeds the maximum supported size",
        ));
    }
    Ok(png)
}
