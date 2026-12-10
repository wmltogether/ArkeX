use std::path::{Path, PathBuf};

use arke_platform::macos::clipboard;

use crate::shell::{
    ClipboardFiles, KnownFolder, OpOutcome, OpProgress, Place, PlaceKind, SettledOp, ShellError,
    Undo,
};

#[derive(Default)]
pub(crate) struct MacShell;

impl MacShell {
    pub(in crate::platform) fn write_file_clipboard(
        files: &ClipboardFiles,
    ) -> Result<u32, ShellError> {
        clipboard::general().write(files).map_err(ShellError::from)
    }

    pub(in crate::platform) fn read_file_clipboard()
    -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        clipboard::general().read().map_err(ShellError::from)
    }

    pub(in crate::platform) fn consume_file_clipboard_cut(seq: u32) {
        clipboard::general().consume_cut(seq);
    }

    pub(in crate::platform) fn file_clipboard_sequence() -> u32 {
        clipboard::general().sequence()
    }

    pub(in crate::platform) fn file_clipboard_matches_sequence(seq: u32) -> bool {
        clipboard::general().matches_sequence(seq)
    }

    pub(in crate::platform) fn file_clipboard_available() -> bool {
        clipboard::general().has_files()
    }

    pub(in crate::platform) fn perform_file_op(
        op: &SettledOp,
        progress: &OpProgress,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        let (result, undo) = arke_platform::macos::fileops::perform(op, progress);
        (result.map_err(ShellError::from), undo)
    }

    pub(in crate::platform) fn restore_file_op(
        undo: &Undo,
        progress: &OpProgress,
    ) -> Result<OpOutcome, ShellError> {
        arke_platform::macos::fileops::restore(undo, progress).map_err(ShellError::from)
    }

    pub(in crate::platform) fn open_file(path: &Path) -> Result<(), ShellError> {
        Ok(arke_platform::macos::open_file(path)?)
    }

    pub(in crate::platform) fn show_in_file_manager(
        path: &Path,
        select: bool,
    ) -> Result<(), ShellError> {
        Ok(arke_platform::macos::show_in_finder(path, select)?)
    }

    fn home_directory() -> Option<PathBuf> {
        arke_platform::paths::home_dir().filter(|home| {
            home.parent().is_some()
                && !home
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
        })
    }

    pub(in crate::platform) fn places() -> Vec<Place> {
        let mut places = vec![Place {
            label: "/".to_owned(),
            path: "/".into(),
            kind: PlaceKind::Drive {
                remote: false,
                space: None,
            },
        }];
        if let Some(home) = Self::home_directory() {
            places.push(Place {
                label: home
                    .file_name()
                    .unwrap_or(home.as_os_str())
                    .to_string_lossy()
                    .into_owned(),
                path: home,
                kind: PlaceKind::Folder(KnownFolder::Profile),
            });
        }
        places
    }

    pub(in crate::platform) fn expand_path(input: &str) -> String {
        let Ok(rest) = Path::new(input).strip_prefix("~") else {
            return input.to_owned();
        };
        Self::home_directory().map_or_else(
            || input.to_owned(),
            |home| home.join(rest).to_string_lossy().into_owned(),
        )
    }
}
