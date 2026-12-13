//! Native [`Shell`] implementation for macOS.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use arke_platform::macos::clipboard;
use objc2_foundation::{
    NSFileManager, NSSearchPathDirectory as Directory, NSSearchPathDomainMask as Domain,
};

use crate::shell::{
    ClipboardFiles, FileOp, KnownFolder, OpOutcome, OpProgress, Place, PlaceKind, PosixPermissions,
    PropertiesCapabilities, SettledOp, Shell, ShellError, ShellMenu, TypeApp, Undo, WindowRef,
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

    fn sidebar_folders(resolve: impl Fn(Directory, Domain) -> Option<PathBuf>) -> Vec<Place> {
        let user = Domain::UserDomainMask;
        let local = Domain::LocalDomainMask;
        [
            (
                PlaceKind::Applications,
                "place.applications",
                Directory::ApplicationDirectory,
                local,
            ),
            (
                PlaceKind::Folder(KnownFolder::Desktop),
                "place.desktop",
                Directory::DesktopDirectory,
                user,
            ),
            (
                PlaceKind::Folder(KnownFolder::Documents),
                "place.macos_documents",
                Directory::DocumentDirectory,
                user,
            ),
            (
                PlaceKind::Folder(KnownFolder::Downloads),
                "place.downloads",
                Directory::DownloadsDirectory,
                user,
            ),
            (
                PlaceKind::Folder(KnownFolder::Pictures),
                "place.pictures",
                Directory::PicturesDirectory,
                user,
            ),
            (
                PlaceKind::Folder(KnownFolder::Music),
                "place.music",
                Directory::MusicDirectory,
                user,
            ),
            (
                PlaceKind::Folder(KnownFolder::Videos),
                "place.movies",
                Directory::MoviesDirectory,
                user,
            ),
        ]
        .into_iter()
        .filter_map(|(kind, key, directory, domain)| {
            let path = resolve(directory, domain).filter(|p| p.is_dir())?;
            Some(Place {
                label: rust_i18n::t!(key).into_owned(),
                path,
                kind,
            })
        })
        .collect()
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
    fn supports_smb_client(&self) -> bool {
        true
    }

    fn network_capabilities(&self) -> crate::shell::NetworkCapabilities {
        crate::shell::NetworkCapabilities {
            webdav: true,
            ..Default::default()
        }
    }

    fn supports_shortcuts(&self) -> bool {
        true
    }

    fn create_shortcuts(
        &self,
        sources: &[PathBuf],
        dest: &Path,
    ) -> Result<Vec<PathBuf>, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "create_shortcuts must not run on the UI thread"
        );
        Ok(arke_platform::macos::fileops::create_aliases(
            sources,
            dest,
            |name| rust_i18n::t!("dnd.shortcut_name", name = name).into_owned(),
        )?)
    }

    fn shortcut_target(&self, path: &Path) -> Option<(PathBuf, bool)> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "shortcut_target must not run on the UI thread"
        );
        let target = arke_platform::macos::fileops::alias_target(path).ok()?;
        let directory = std::fs::metadata(&target).ok()?.is_dir();
        Some((target, directory))
    }

    fn properties_capabilities(&self) -> PropertiesCapabilities {
        PropertiesCapabilities {
            native_dialog: false,
            dos_attributes: false,
            choose_app: true,
            read_default_app: true,
            change_default_app: true,
            posix_permissions: true,
        }
    }

    fn read_posix_permissions(&self, path: &Path) -> Result<PosixPermissions, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "read_posix_permissions must not run on the UI thread"
        );
        arke_platform::macos::permissions::read(path).map_err(ShellError::from)
    }

    fn set_posix_permissions(
        &self,
        path: &Path,
        expected: PosixPermissions,
        mode: u16,
    ) -> Result<PosixPermissions, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "set_posix_permissions must not run on the UI thread"
        );
        arke_platform::macos::permissions::set(path, expected, mode).map_err(ShellError::from)
    }

    fn load_places(&self) -> Vec<Place> {
        let mut places = match arke_platform::macos::volumes::desktop_volumes() {
            Ok(volumes) => volumes
                .into_iter()
                .map(|volume| Place {
                    label: volume.info.label,
                    path: volume.root,
                    kind: PlaceKind::Drive {
                        remote: !volume.local,
                        space: volume.space,
                    },
                })
                .collect(),
            Err(error) => {
                log::warn!("macOS volumes unavailable: {error}");
                Vec::new()
            }
        };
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
        objc2::rc::autoreleasepool(|_| {
            let manager = NSFileManager::defaultManager();
            places.extend(Self::sidebar_folders(|directory, domain| {
                manager
                    .URLsForDirectory_inDomains(directory, domain)
                    .firstObject()
                    .and_then(|url| url.to_file_path())
            }));
        });
        places
    }

    fn open(&self, path: &Path, _sort: Option<arke_core::SortSpec>) -> Result<(), ShellError> {
        Ok(arke_platform::macos::open_file(path)?)
    }

    fn default_app(&self, path: &Path) -> Option<String> {
        arke_platform::macos::default_application_name(path)
    }

    fn set_default_application(&self, path: &Path, application: &Path) -> Result<(), ShellError> {
        arke_platform::macos::set_default_application(path, application).map_err(ShellError::from)
    }

    fn open_terminal(&self, dir: &Path) -> Result<(), ShellError> {
        arke_platform::macos::open_terminal(dir).map_err(ShellError::from)
    }

    fn volume_info(&self, path: &Path) -> Option<crate::shell::VolumeInfo> {
        arke_platform::macos::volumes::desktop_volume(path)
            .ok()
            .map(|volume| volume.info)
    }
    fn volume_root(&self, path: &Path) -> Option<PathBuf> {
        arke_platform::macos::volumes::volume_info(path)
            .ok()
            .map(|volume| volume.mount_point)
    }

    fn disk_spaces(&self, roots: &[PathBuf]) -> Vec<(PathBuf, (u64, u64))> {
        roots
            .iter()
            .filter_map(|root| {
                let volume = arke_platform::macos::volumes::desktop_volume(root).ok()?;
                Some((root.clone(), volume.space?))
            })
            .collect()
    }

    fn is_ejectable(&self, root: &Path) -> bool {
        arke_platform::macos::volumes::is_ejectable(root)
    }

    fn eject_drive(&self, root: &Path) -> Result<(), ShellError> {
        arke_platform::macos::volumes::eject_drive(root).map_err(ShellError::Eject)
    }

    fn type_apps(&self, path: &Path, icon_px: u32) -> Vec<TypeApp> {
        let mut apps = arke_platform::macos::associated_apps(path);
        for app in &mut apps {
            app.icon = self.file_icon(Path::new(&app.id), icon_px);
        }
        apps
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
        super::super::posix::format_time(time)
    }

    fn format_time_short(&self, time: SystemTime) -> String {
        super::super::posix::format_time_short(time)
    }

    fn local_parts(&self, time: SystemTime) -> Option<[u16; 6]> {
        super::super::posix::local_parts(time)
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

    fn supports_file_list_media(&self) -> bool {
        true
    }

    fn supports_folder_pictures(&self) -> bool {
        false
    }

    fn supports_explorer_folder_sizes(&self) -> bool {
        false
    }

    fn folder_size_fs(&self, fs: Arc<dyn arke_core::Fs>) -> Arc<dyn arke_core::Fs> {
        arke_platform::macos::volumes::folder_size_fs(fs)
    }

    fn is_local_disk(&self, path: &Path) -> bool {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "volume probes must run off the UI thread"
        );
        arke_platform::macos::volumes::volume_info(path).is_ok_and(|volume| volume.local)
    }

    fn is_fixed_disk(&self, _path: &Path) -> bool {
        // This enables the Windows writable-bit workaround in drag and drop.
        false
    }

    fn icon_workers(&self) -> usize {
        2
    }

    fn native_image_has_original_dimensions(&self) -> bool {
        true
    }

    fn supports_native_thumbnail(&self, entry: &arke_core::Entry) -> bool {
        use arke_core::filetype::{FileKind, file_kind, is_svg_extension};
        entry.kind == arke_core::EntryKind::File
            && entry.size > 0
            && !entry.is_cloud_placeholder()
            && matches!(file_kind(entry), FileKind::Image | FileKind::Pdf)
            && !is_svg_extension(entry.extension())
            && !arke_core::raw::is_raw_extension(entry.extension())
            && arke_core::filetype::design_file(entry.extension()).is_none()
    }

    fn native_image(
        &self,
        path: &Path,
        side: u32,
        purpose: crate::shell::ImagePurpose,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<crate::shell::NativeImage> {
        use crate::shell::{ImagePurpose, NativeImage};
        use arke_platform::macos::images;
        if !super::is_local_path(path) {
            return None;
        }
        let buffer = images::load(path, side, purpose == ImagePurpose::Icon, cancelled).ok()?;
        if cancelled() {
            return None;
        }
        // SAFETY: Core Image has completed all writes to a fresh buffer. Ownership transfers
        // to GPUI and the producer keeps no writable alias or pool reference.
        let image = unsafe { gpui::RenderImage::from_pixel_buffer(buffer) }.ok()?;
        let original_size = (purpose == ImagePurpose::Preview)
            .then(|| images::original_size(path))
            .flatten();
        Some(NativeImage {
            image: Arc::new(image),
            original_size,
        })
    }

    fn file_icon(&self, path: &Path, size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        arke_platform::macos::icons::file_icon(path, size)
    }

    fn type_icon(&self, ext: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        arke_platform::macos::icons::type_icon(ext, if px == 0 { 256 } else { px })
    }

    fn app_icon(&self, ext: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        arke_platform::macos::icons::default_app_icon(ext, if px == 0 { 64 } else { px })
    }

    fn drive_key(&self, path: &Path) -> String {
        self.volume_root(path)
            .map_or_else(String::new, |root| root.to_string_lossy().into_owned())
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

    fn set_clipboard_text(&self, text: &str) -> Result<(), ShellError> {
        clipboard::general()
            .write_text(text)
            .map_err(ShellError::from)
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
    use std::sync::Arc;
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::shell::PosixPermissionsUnsupported;

    #[test]
    fn native_media_through_remote_shell_keeps_local_dimensions_and_skips_remote_files() {
        use crate::shell::ImagePurpose;
        use arke_core::{Entry, EntryKind};
        let shell = crate::remote_shell::RemoteShell::new(
            Arc::new(MacShell),
            crate::remote_shell::test_remotes(),
        );
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("image.png");
        image::RgbaImage::from_pixel(320, 160, image::Rgba([220, 120, 10, 255]))
            .save(&path)
            .unwrap();
        let preview = shell
            .native_image(&path, 128, ImagePurpose::Preview, &|| false)
            .unwrap();
        assert_eq!(preview.original_size, Some((320, 160)));
        assert_eq!(preview.image.frame_count(), 1);
        assert!(preview.image.as_bytes(0).is_none());
        assert!(preview.image.byte_len(0) >= 128 * 64 * 4);
        assert!(
            shell
                .native_image(
                    Path::new("sftp://host/photo.jpg"),
                    64,
                    ImagePurpose::Thumbnail,
                    &|| false
                )
                .is_none()
        );
        for ext in ["heic", "heif", "avif", "webp", "jpg", "png", "pdf", "ico"] {
            let entry = Entry::new(format!("test.{ext}"), EntryKind::File, 50, None, 0);
            assert!(shell.supports_native_thumbnail(&entry), "{ext}");
        }
        assert!(shell.native_image_has_original_dimensions());
        assert!(!shell.supports_native_thumbnail(&Entry::new(
            "image.svg",
            EntryKind::File,
            50,
            None,
            0
        )));
        let folder = Entry::new("folder.png", EntryKind::Dir, 0, None, 0);
        assert!(!shell.supports_native_thumbnail(&folder));
    }

    #[test]
    fn system_shell_executes_native_file_ops_through_trait() {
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
    fn sidebar_folders_skip_missing_paths_and_files_without_creating_folders() {
        let temp = tempfile::tempdir().unwrap();
        let expected = [
            (Directory::ApplicationDirectory, PlaceKind::Applications),
            (
                Directory::DesktopDirectory,
                PlaceKind::Folder(KnownFolder::Desktop),
            ),
            (
                Directory::DocumentDirectory,
                PlaceKind::Folder(KnownFolder::Documents),
            ),
            (
                Directory::DownloadsDirectory,
                PlaceKind::Folder(KnownFolder::Downloads),
            ),
            (
                Directory::PicturesDirectory,
                PlaceKind::Folder(KnownFolder::Pictures),
            ),
            (
                Directory::MusicDirectory,
                PlaceKind::Folder(KnownFolder::Music),
            ),
            (
                Directory::MoviesDirectory,
                PlaceKind::Folder(KnownFolder::Videos),
            ),
        ];
        let path = |dir: Directory| temp.path().join(dir.0.to_string());
        for (dir, _) in expected {
            std::fs::create_dir(path(dir)).unwrap();
        }
        let resolve = |dir, domain| {
            let expected_domain = if dir == Directory::ApplicationDirectory {
                Domain::LocalDomainMask
            } else {
                Domain::UserDomainMask
            };
            assert_eq!(domain, expected_domain);
            Some(path(dir))
        };
        let places = MacShell::sidebar_folders(resolve);
        let settings = crate::settings::Settings::default();
        assert_eq!(
            settings.tiles(&places),
            &expected.map(|(dir, _)| path(dir))[1..]
        );
        for (place, (_, kind)) in places.iter().zip(expected) {
            assert_eq!(place.kind, kind);
            assert!(!place.label.starts_with("place."));
        }
        let desktop = path(Directory::DesktopDirectory);
        let docs = path(Directory::DocumentDirectory);
        std::fs::remove_dir(&desktop).unwrap();
        std::fs::remove_dir(&docs).unwrap();
        std::fs::write(&docs, b"").unwrap();
        let remaining = MacShell::sidebar_folders(|dir, domain| {
            if dir == Directory::MusicDirectory {
                None
            } else {
                resolve(dir, domain)
            }
        });
        assert_eq!(
            settings.tiles(&remaining),
            [
                path(Directory::DownloadsDirectory),
                path(Directory::PicturesDirectory),
                path(Directory::MoviesDirectory),
            ]
        );
        assert!(!desktop.exists());
    }

    #[test]
    fn mac_shell_reports_places_utc_time_and_explicit_unsupported_ops() {
        let shell: &dyn Shell = &crate::platform::SystemShell;

        let places = shell.load_places();
        assert!(places.iter().any(|place| {
            place.path == Path::new("/")
                && matches!(place.kind, PlaceKind::Drive { remote: false, space: Some((_, total)) } if total > 0)
        }), "places: {places:?}; native snapshot: {:?}", arke_platform::macos::volumes::desktop_volumes());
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

        assert_eq!(shell.format_time(UNIX_EPOCH - Duration::from_secs(1)), "");

        assert!(!shell.supports_shell_menu());
        assert!(!shell.supports_virtual_file_paste());
        assert!(!shell.is_drive_locked(Path::new("/")));
        assert!(!shell.has_shell_menu(&[], true));
        assert!(matches!(
            shell.shell_menu(&[], false, false),
            Err(ShellError::Unsupported)
        ));
        assert!(matches!(
            shell.invoke_shell_menu(0, 0, (0, 0), None),
            Err(ShellError::Unsupported)
        ));
        assert!(shell.file_icon(Path::new("/"), 16).is_some());
    }

    #[test]
    fn mac_shell_reports_real_local_volumes_and_rejects_unavailable_paths() {
        let shell: &dyn Shell = &MacShell;
        let fixture = tempfile::tempdir().unwrap();
        let volume = arke_platform::macos::volumes::volume_info(fixture.path()).unwrap();
        assert!(volume.local);
        assert!(shell.supports_file_list_media());
        assert!(!shell.supports_folder_pictures());
        assert!(!shell.supports_explorer_folder_sizes());
        assert!(shell.is_local_disk(fixture.path()));
        assert!(!shell.is_fixed_disk(fixture.path()));
        for unavailable in [
            fixture.path().join("missing"),
            PathBuf::from("relative/path"),
            PathBuf::from("sftp://host/path"),
        ] {
            assert!(!shell.is_local_disk(&unavailable));
            assert!(!shell.is_fixed_disk(&unavailable));
        }
    }

    #[test]
    fn mac_shell_creates_and_resolves_native_finder_aliases() {
        let shell = crate::remote_shell::RemoteShell::new(
            Arc::new(crate::platform::SystemShell),
            crate::remote_shell::test_remotes(),
        );
        assert!(shell.supports_shortcuts());
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("報告.txt");
        let folder = temp.path().join("Documents");
        std::fs::write(&file, b"payload").unwrap();
        std::fs::create_dir(&folder).unwrap();
        let made = shell
            .create_shortcuts(&[file.clone(), folder.clone()], temp.path())
            .unwrap();
        for (alias, (target, directory)) in made.iter().zip([(&file, false), (&folder, true)]) {
            let (resolved, is_directory) = shell.shortcut_target(alias).unwrap();
            assert_eq!(
                resolved.canonicalize().unwrap(),
                target.canonicalize().unwrap()
            );
            assert_eq!(is_directory, directory);
            assert!(std::fs::symlink_metadata(alias).unwrap().is_file());
        }
        assert_eq!(shell.shortcut_target(&file), None);
        assert!(matches!(
            shell.create_shortcuts(&[PathBuf::from("sftp://host/file.txt")], temp.path()),
            Err(ShellError::NotOnRemote)
        ));
    }

    #[test]
    fn mac_shell_exposes_posix_properties_and_remote_shell_rejects_remote_paths() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let shell: &dyn Shell = &crate::platform::SystemShell;
        let caps = shell.properties_capabilities();
        assert!(!caps.native_dialog);
        assert!(!caps.dos_attributes);
        assert!(caps.choose_app);
        assert!(caps.read_default_app);
        assert!(caps.change_default_app);
        assert!(!shell.supports_disk_tools());
        assert!(caps.posix_permissions);

        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("note.txt");
        std::fs::write(&file, b"hello").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();

        let initial = shell.read_posix_permissions(&file).unwrap();
        assert_eq!(initial.mode, 0o640);
        assert!(!initial.is_dir);

        let updated = shell.set_posix_permissions(&file, initial, 0o600).unwrap();
        assert_eq!(updated.mode, 0o600);
        assert_eq!(
            std::fs::symlink_metadata(&file)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        let link = temp.path().join("note-link");
        symlink(&file, &link).unwrap();
        assert!(matches!(
            shell.read_posix_permissions(&link),
            Err(ShellError::PosixUnsupported(
                PosixPermissionsUnsupported::Symlink
            ))
        ));
        assert!(matches!(
            shell.read_posix_permissions(Path::new("/")),
            Err(ShellError::PosixUnsupported(
                PosixPermissionsUnsupported::RootOrVolume
            ))
        ));

        let remote_shell = crate::remote_shell::RemoteShell::new(
            Arc::new(crate::platform::SystemShell),
            crate::remote_shell::test_remotes(),
        );
        assert_eq!(remote_shell.properties_capabilities(), caps);
        assert!(remote_shell.supports_file_list_media());
        assert!(!remote_shell.supports_folder_pictures());
        assert!(!remote_shell.supports_explorer_folder_sizes());
        assert!(matches!(
            remote_shell.read_posix_permissions(Path::new("sftp://example.com/file.txt")),
            Err(ShellError::NotOnRemote)
        ));
        assert!(matches!(
            remote_shell.set_posix_permissions(
                Path::new("sftp://example.com/file.txt"),
                updated,
                0o644
            ),
            Err(ShellError::NotOnRemote)
        ));
    }
}
