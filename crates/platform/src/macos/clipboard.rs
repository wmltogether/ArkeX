//! Text and local file URLs on the macOS general pasteboard.

use std::ffi::{CStr, CString, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};

use objc2::runtime::ProtocolObject;
use objc2::{
    ClassType as _, msg_send,
    rc::{Retained, autoreleasepool},
};
use objc2_app_kit::{
    NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypeString,
    NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSString, NSURL};
use parking_lot::Mutex;

use crate::error::PlatformError;
use crate::types::ClipboardFiles;

#[cfg(test)]
mod tests;

const HAS_FILES: u64 = 1 << 32;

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
            let has_files = board
                .types()
                .is_some_and(|types| types.containsObject(file_type()));
            if board.changeCount() == generation {
                if state.observed != Some(generation) {
                    state.ownership = Ownership::External;
                }
                self.record(&mut state, generation, has_files);
            }
        }
        drop(state);
        self.snapshot()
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
        self.record(&mut state, generation, false);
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
        self.record(&mut state, generation, true);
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
        let cut = state.ownership
            == (Ownership::Written {
                generation,
                cut: true,
            });
        drop(state);
        Ok(Some((ClipboardFiles { paths, cut }, generation as u32)))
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
            && matches!(state.ownership, Ownership::Written { generation: written, .. } if written == generation)
        {
            state.ownership = Ownership::Consumed(generation);
            self.record(&mut state, generation, false);
        }
        drop(state);
    }

    fn record(&self, state: &mut State, generation: isize, has_files: bool) {
        state.observed = Some(generation);
        let status = if has_files {
            HAS_FILES | u64::from(generation as u32)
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
    let text = serialized.to_string();
    if text.contains('\0') || text.contains("%00") {
        return Err(invalid_url());
    }
    let url = NSURL::URLWithString(serialized).ok_or_else(invalid_url)?;
    if !url.isFileURL()
        || url.host().is_some_and(|host| {
            let host = host.to_string();
            !host.is_empty() && !host.eq_ignore_ascii_case("localhost")
        })
    {
        return Err(invalid_url());
    }
    let url = url.filePathURL().ok_or_else(invalid_url)?;
    let mut bytes = [0_u8; libc::PATH_MAX as usize];
    // SAFETY: The byte buffer is writable for the length supplied to Foundation.
    let decoded = unsafe {
        url.getFileSystemRepresentation_maxLength(
            NonNull::from(bytes.as_mut_slice()).cast(),
            bytes.len(),
        )
    };
    if !decoded {
        return Err(invalid_url());
    }
    let decoded = CStr::from_bytes_until_nul(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let path = Path::new(OsStr::from_bytes(decoded.to_bytes()));
    if !local_path(path) {
        return Err(invalid_url());
    }
    Ok(path.components().collect())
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
