//! [`Shell`] where Arke isn't ported: no places, system menus, icons or clipboard, and every
//! action the user asks for fails as unsupported. What the trait answers by default (most of
//! it: nothing found, or unsupported) stays as it is.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::shell::{
    ClipboardFiles, FileOp, OpOutcome, OpProgress, Place, SettledOp, Shell, ShellError, ShellMenu,
    Undo, WindowRef,
};

/// The operating system's shell, where Arke has none yet.
#[cfg(not(target_os = "macos"))]
#[derive(Default)]
pub(crate) struct SystemShell;

#[cfg(not(target_os = "macos"))]
impl SystemShell {
    fn places() -> Vec<Place> {
        Vec::new()
    }

    fn expand_path(input: &str) -> String {
        input.to_owned()
    }

    fn open_file(_: &Path) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }

    fn show_in_file_manager(_: &Path, _: bool) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }

    fn perform_file_op(
        _: &SettledOp,
        _: &OpProgress,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        (Err(ShellError::Unsupported), None)
    }

    fn restore_file_op(_: &Undo, _: &OpProgress) -> Result<OpOutcome, ShellError> {
        Err(ShellError::Unsupported)
    }

    fn write_file_clipboard(_: &ClipboardFiles) -> Result<u32, ShellError> {
        Err(ShellError::Unsupported)
    }

    fn read_file_clipboard() -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        Ok(None)
    }

    fn consume_file_clipboard_cut(_: u32) {}

    const fn file_clipboard_sequence() -> u32 {
        0
    }

    fn file_clipboard_matches_sequence(seq: u32) -> bool {
        Self::file_clipboard_sequence() == seq
    }

    const fn file_clipboard_available() -> bool {
        false
    }
}

#[cfg(target_os = "macos")]
use crate::platform::macos::MacShell as SystemShell;

impl Shell for SystemShell {
    fn load_places(&self) -> Vec<Place> {
        Self::places()
    }

    fn open(&self, path: &Path, _sort: Option<arke_core::SortSpec>) -> Result<(), ShellError> {
        Self::open_file(path)
    }

    #[cfg(target_os = "macos")]
    fn type_apps(&self, path: &Path, _icon_px: u32) -> Vec<crate::shell::TypeApp> {
        arke_platform::macos::associated_apps(path)
    }

    #[cfg(target_os = "macos")]
    fn open_with_type_app(&self, path: &Path, id: &str) -> Result<bool, ShellError> {
        self.run_with_files(Path::new(id), &[path.to_path_buf()])?;
        Ok(true)
    }

    #[cfg(target_os = "macos")]
    fn run_with_files(&self, program: &Path, files: &[PathBuf]) -> Result<(), ShellError> {
        Ok(arke_platform::macos::open_with_application(program, files)?)
    }

    fn expand_env(&self, input: &str) -> String {
        Self::expand_path(input)
    }

    fn format_time(&self, time: SystemTime) -> String {
        utc_text(time)
    }

    fn file_op(&self, op: &FileOp, owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        self.file_op_undoable(op, owner).0
    }

    fn file_op_undoable(
        &self,
        op: &FileOp,
        _owner: Option<WindowRef>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        Self::perform_file_op(&SettledOp::unchecked(op.clone()), &OpProgress::default())
    }

    fn file_op_tracked(
        &self,
        op: &FileOp,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        Self::perform_file_op(&SettledOp::unchecked(op.clone()), progress)
    }

    fn file_op_settled(
        &self,
        op: &SettledOp,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        Self::perform_file_op(op, progress)
    }

    fn undo(&self, undo: &Undo, _owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        Self::restore_file_op(undo, &OpProgress::default())
    }

    fn undo_tracked(
        &self,
        undo: &Undo,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        Self::restore_file_op(undo, progress)
    }

    fn set_clipboard_files(&self, files: &ClipboardFiles) -> Result<u32, ShellError> {
        Self::write_file_clipboard(files)
    }

    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        Self::read_file_clipboard()
    }

    fn clear_clipboard_if(&self, seq: u32) {
        Self::consume_file_clipboard_cut(seq);
    }

    fn clipboard_seq(&self) -> u32 {
        Self::file_clipboard_sequence()
    }

    fn clipboard_matches_sequence(&self, seq: u32) -> bool {
        Self::file_clipboard_matches_sequence(seq)
    }

    fn clipboard_has_files(&self) -> bool {
        Self::file_clipboard_available()
    }

    /// Not told here, so no path counts as a local disk (the cautious answer).
    fn is_local_disk(&self, _path: &Path) -> bool {
        false
    }

    /// Not told here, so no path counts as a fixed disk (the cautious answer).
    fn is_fixed_disk(&self, _path: &Path) -> bool {
        false
    }

    fn file_icon(&self, _path: &Path, _size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        None
    }

    fn shell_menu(
        &self,
        _paths: &[PathBuf],
        _background: bool,
        _extended: bool,
    ) -> Result<ShellMenu, ShellError> {
        Err(ShellError::Unsupported)
    }

    fn invoke_shell_menu(
        &self,
        _session: u64,
        _id: u32,
        _client_point: (i32, i32),
        _owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }

    fn release_shell_menu(&self, _session: u64) {}

    fn set_clipboard_text(&self, _text: &str) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }

    fn reveal_in_explorer(&self, path: &Path, select: bool) -> Result<(), ShellError> {
        Self::show_in_file_manager(path, select)
    }

    /// No ANSI code page here: the bytes are read as UTF-8.
    fn decode_ansi(&self, bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// `time` as `YYYY-MM-DD HH:MM` in UTC (the local time zone isn't read here, as in
/// `sys::clock`); empty before 1970.
fn utc_text(time: SystemTime) -> String {
    let Some(secs) = time
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_secs()).ok())
    else {
        return String::new();
    };
    let (year, month, day) = arke_core::time::civil_from_days(secs.div_euclid(86_400));
    let of_day = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        of_day / 3600,
        of_day % 3600 / 60
    )
}
