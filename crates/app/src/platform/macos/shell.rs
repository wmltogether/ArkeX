//! Native [`Shell`] implementation for macOS.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use arke_platform::macos::clipboard;

use crate::shell::{
    ClipboardFiles, FileOp, KnownFolder, OpOutcome, OpProgress, Place, PlaceKind, SettledOp, Shell,
    ShellError, ShellMenu, TypeApp, Undo, WindowRef,
};

#[derive(Default)]
pub(crate) struct MacShell;

impl MacShell {
    fn home_directory() -> Option<PathBuf> {
        arke_platform::paths::home_dir().filter(|home| {
            home.parent().is_some()
                && !home
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
        })
    }

    fn perform_file_op(
        op: &SettledOp,
        progress: &OpProgress,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        let (result, undo) = arke_platform::macos::fileops::perform(op, progress);
        (result.map_err(ShellError::from), undo)
    }

    fn restore_file_op(undo: &Undo, progress: &OpProgress) -> Result<OpOutcome, ShellError> {
        arke_platform::macos::fileops::restore(undo, progress).map_err(ShellError::from)
    }
}

impl Shell for MacShell {
    fn load_places(&self) -> Vec<Place> {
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

    fn open(&self, path: &Path, _sort: Option<arke_core::SortSpec>) -> Result<(), ShellError> {
        Ok(arke_platform::macos::open_file(path)?)
    }

    fn type_apps(&self, path: &Path, _icon_px: u32) -> Vec<TypeApp> {
        arke_platform::macos::associated_apps(path)
    }

    fn open_with_type_app(&self, path: &Path, id: &str) -> Result<bool, ShellError> {
        self.run_with_files(Path::new(id), &[path.to_path_buf()])?;
        Ok(true)
    }

    fn run_with_files(&self, program: &Path, files: &[PathBuf]) -> Result<(), ShellError> {
        Ok(arke_platform::macos::open_with_application(program, files)?)
    }

    fn expand_env(&self, input: &str) -> String {
        let Ok(rest) = Path::new(input).strip_prefix("~") else {
            return input.to_owned();
        };
        Self::home_directory().map_or_else(
            || input.to_owned(),
            |home| home.join(rest).to_string_lossy().into_owned(),
        )
    }

    fn format_time(&self, time: SystemTime) -> String {
        crate::platform::format_utc_time(time)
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
        clipboard::general().write(files).map_err(ShellError::from)
    }

    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        clipboard::general().read().map_err(ShellError::from)
    }

    fn clear_clipboard_if(&self, seq: u32) {
        clipboard::general().consume_cut(seq);
    }

    fn clipboard_seq(&self) -> u32 {
        clipboard::general().sequence()
    }

    fn clipboard_matches_sequence(&self, seq: u32) -> bool {
        clipboard::general().matches_sequence(seq)
    }

    fn clipboard_has_files(&self) -> bool {
        clipboard::general().has_files()
    }

    /// Volume probing is not wired for macOS yet, so report the cautious answer.
    fn is_local_disk(&self, _path: &Path) -> bool {
        false
    }

    /// Volume probing is not wired for macOS yet, so report the cautious answer.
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
        Ok(arke_platform::macos::show_in_finder(path, select)?)
    }

    /// macOS paths and archive names default to UTF-8 rather than a Windows ANSI code page.
    fn decode_ansi(&self, bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::any::TypeId;
    use std::sync::Arc;
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    #[test]
    fn system_shell_is_mac_shell_and_executes_native_file_ops_through_trait() {
        assert_eq!(
            TypeId::of::<crate::platform::SystemShell>(),
            TypeId::of::<MacShell>()
        );

        let shell: &dyn Shell = &crate::platform::SystemShell;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let progress = Arc::new(OpProgress::default());

        let create = SettledOp::unchecked(FileOp::NewFile {
            parent: root.clone(),
            name: "sample.txt".into(),
        });
        let (created, undo_create) = shell.file_op_settled(&create, None, &progress);
        assert_eq!(created.unwrap(), OpOutcome::Done);
        assert!(undo_create.is_some());

        let original = root.join("sample.txt");
        let renamed = root.join("renamed.txt");
        assert!(original.is_file());

        let rename = FileOp::Rename {
            path: original.clone(),
            new_name: "renamed.txt".into(),
        };
        let (rename_result, undo_rename) = shell.file_op_undoable(&rename, None);
        assert_eq!(rename_result.unwrap(), OpOutcome::Done);
        assert!(!original.exists());
        assert!(renamed.is_file());

        let undo = undo_rename.expect("rename returns undo metadata");
        assert_eq!(
            shell.undo_tracked(&undo, None, &progress).unwrap(),
            OpOutcome::Done
        );
        assert!(original.is_file());
        assert!(!renamed.exists());

        let perm_delete = FileOp::Delete {
            paths: vec![original],
            recycle: false,
        };
        assert!(matches!(
            shell.file_op(&perm_delete, None),
            Err(ShellError::Unsupported)
        ));
    }

    #[test]
    fn mac_shell_reports_places_utc_time_and_explicit_unsupported_ops() {
        let shell: &dyn Shell = &crate::platform::SystemShell;

        let places = shell.load_places();
        assert!(places.iter().any(|place| {
            place.path == Path::new("/")
                && place.kind
                    == PlaceKind::Drive {
                        remote: false,
                        space: None,
                    }
        }));
        if let Some(home) = MacShell::home_directory() {
            assert!(places.iter().any(|place| {
                place.path == home && place.kind == PlaceKind::Folder(KnownFolder::Profile)
            }));
            assert_eq!(
                shell.expand_env("~/notes.txt"),
                home.join("notes.txt").to_string_lossy()
            );
        }
        assert_eq!(shell.expand_env("/tmp/plain.txt"), "/tmp/plain.txt");

        assert_eq!(shell.format_time(UNIX_EPOCH), "1970-01-01 00:00");
        assert_eq!(
            shell.format_time(UNIX_EPOCH + Duration::from_secs(90_060)),
            "1970-01-02 01:01"
        );
        assert_eq!(shell.format_time(UNIX_EPOCH - Duration::from_secs(1)), "");

        assert!(!shell.has_shell_menu());
        assert!(matches!(
            shell.shell_menu(&[], false, false),
            Err(ShellError::Unsupported)
        ));
        assert!(matches!(
            shell.invoke_shell_menu(0, 0, (0, 0), None),
            Err(ShellError::Unsupported)
        ));
        assert!(matches!(
            shell.set_clipboard_text("hello"),
            Err(ShellError::Unsupported)
        ));
        assert!(shell.file_icon(Path::new("/"), 16).is_none());
        assert!(!shell.is_local_disk(Path::new("/")));
        assert!(!shell.is_fixed_disk(Path::new("/")));
    }
}
