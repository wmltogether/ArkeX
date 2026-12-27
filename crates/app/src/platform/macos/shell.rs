// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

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

    fn known_folder_path(kind: KnownFolder) -> Option<PathBuf> {
        if kind == KnownFolder::Profile {
            return Self::home_directory();
        }
        let directory = match kind {
            KnownFolder::Profile => unreachable!(),
            KnownFolder::Desktop => Directory::DesktopDirectory,
            KnownFolder::Downloads => Directory::DownloadsDirectory,
            KnownFolder::Documents => Directory::DocumentDirectory,
            KnownFolder::Pictures => Directory::PicturesDirectory,
            KnownFolder::Music => Directory::MusicDirectory,
            KnownFolder::Videos => Directory::MoviesDirectory,
        };
        objc2::rc::autoreleasepool(|_| {
            NSFileManager::defaultManager()
                .URLsForDirectory_inDomains(directory, Domain::UserDomainMask)
                .firstObject()
                .and_then(|url| url.to_file_path())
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
            // Standard-directory resolution already knows the system URLs. Checking `.is_dir()`
            // here touches TCC-protected folders (Desktop, Documents, Downloads, Pictures, ...)
            // on startup and asks for folder access even when the user opened nothing there.
            let path = resolve(directory, domain)?;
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
    fn bundle_info(&self, path: &Path) -> Option<crate::shell::BundleInfo> {
        arke_platform::macos::bundles::info(path)
    }
    fn cloud_menu_capability(&self) -> crate::shell::CloudMenuCapability {
        crate::shell::CloudMenuCapability::Download
    }

    fn beep(&self) {
        arke_platform::macos::system::beep();
    }

    fn supports_native_disk_tools(&self) -> bool {
        true
    }
    fn native_disk_tools_for(&self, root: &Path) -> bool {
        arke_platform::macos::disk_tools::volume(root)
            .is_ok_and(|volume| volume.is_some_and(|volume| !volume.actions.is_empty()))
    }
    fn native_disk_volume(
        &self,
        root: &Path,
    ) -> Result<Option<arke_platform::disk_tools::Volume>, ShellError> {
        arke_platform::macos::disk_tools::volume(root).map_err(Into::into)
    }
    fn refresh_native_disk(
        &self,
        volume: &arke_platform::disk_tools::Volume,
    ) -> Result<arke_platform::disk_tools::Volume, ShellError> {
        arke_platform::macos::disk_tools::refresh(volume).map_err(Into::into)
    }
    fn native_disk_action(
        &self,
        volume: &arke_platform::disk_tools::Volume,
        action: arke_platform::disk_tools::Action,
    ) -> Result<arke_platform::disk_tools::Volume, ShellError> {
        arke_platform::macos::disk_tools::perform(volume, action).map_err(Into::into)
    }
    fn open_native_disk_manager(&self) -> Result<(), ShellError> {
        arke_platform::macos::disk_tools::open_manager().map_err(Into::into)
    }

    fn open_video(&self, path: &Path, max: (u32, u32)) -> Option<crate::video_host::VideoSession> {
        super::video::open(path, max)
    }

    fn supports_smb_client(&self) -> bool {
        true
    }

    fn supports_system_smb_mount(&self) -> bool {
        true
    }

    fn mount_smb_share(
        &self,
        url: &arke_core::remote::RemoteUrl,
        password: &str,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<PathBuf, ShellError> {
        arke_platform::macos::network_mount::mount_smb(url, password, cancelled)
            .map_err(ShellError::from)
    }

    fn network_capabilities(&self) -> crate::shell::NetworkCapabilities {
        crate::shell::NetworkCapabilities {
            webdav: true,
            remember_passwords: true,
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
                        media: volume.media,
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
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "open must not run on the UI thread"
        );
        open_single_with(
            path,
            |target| Ok(arke_platform::macos::open_file(target)?),
            record_opened_paths,
        )
    }

    fn open_many(
        &self,
        paths: &[PathBuf],
        sort: Option<arke_core::SortSpec>,
    ) -> Vec<(PathBuf, ShellError)> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "open_many must not run on the UI thread"
        );
        open_many_with(
            paths,
            |path| {
                (!arke_platform::macos::opens_individually(path))
                    .then(|| arke_platform::macos::default_application_path(path))
                    .flatten()
            },
            |app, chunk| {
                run_with_files_with(
                    app,
                    chunk,
                    |bundle, batch| Ok(arke_platform::macos::open_with_application(bundle, batch)?),
                    record_opened_paths,
                )
            },
            |path| self.open(path, sort),
        )
    }

    fn opens_with_arke(&self, path: &Path) -> bool {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "opens_with_arke must not run on the UI thread"
        );
        arke_platform::macos::opens_with_current_app(path)
    }

    fn default_app(&self, path: &Path) -> Option<String> {
        arke_platform::macos::default_application_name(path)
    }

    fn set_default_application(&self, path: &Path, application: &Path) -> Result<(), ShellError> {
        arke_platform::macos::set_default_application(path, application).map_err(ShellError::from)
    }

    fn sets_default_app(&self) -> bool {
        true
    }

    fn connects_smb(&self) -> bool {
        true
    }

    fn open_terminal(&self, dir: &Path) -> Result<(), ShellError> {
        arke_platform::macos::open_terminal(dir).map_err(ShellError::from)
    }

    fn run_script(&self, path: &Path) -> Result<(), ShellError> {
        arke_platform::macos::run_shell_script(path).map_err(ShellError::from)
    }

    fn run_command(
        &self,
        program: &Path,
        args: &std::ffi::OsStr,
        dir: &Path,
    ) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "run_command must not run on the UI thread"
        );
        arke_platform::macos::run_command(program, args, dir).map_err(ShellError::from)
    }

    fn font_weights(&self, family: &str, _locale: &str) -> Vec<(u16, String)> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "font_weights must not run on the UI thread"
        );
        arke_platform::macos::system::font_weights(family)
    }

    fn refuses_new(&self, folder: &Path, _files: bool, _folders: bool) -> Option<std::io::Error> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "refuses_new must not run on the UI thread"
        );
        arke_platform::macos::system::refuses_new(folder)
    }

    fn recycle_bin_holds_any(&self) -> bool {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "recycle_bin_holds_any must not run on the UI thread"
        );
        arke_platform::macos::system::trash_holds_any()
    }

    fn drive_look(&self, root: &Path) -> crate::drive_looks::DriveLook {
        use crate::drive_looks::DriveLook;
        use crate::shell::DriveMedia;
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "drive_look must not run on the UI thread"
        );
        match arke_platform::macos::volumes::desktop_volume(root) {
            Ok(volume) => match volume.media {
                DriveMedia::Optical => DriveLook::Disc,
                DriveMedia::MemoryCard => DriveLook::Stick,
                DriveMedia::Disk if volume.ejectable => DriveLook::External,
                DriveMedia::Disk => DriveLook::Fixed,
            },
            Err(_) => DriveLook::Fixed,
        }
    }

    fn system_icon(
        &self,
        of: &crate::shell::SystemIcon,
        px: u32,
    ) -> Option<arke_core::thumbs::Thumbnail> {
        use crate::shell::{KnownFolder, SystemIcon};
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "system_icon must not run on the UI thread"
        );
        match of {
            SystemIcon::Folder => arke_platform::macos::icons::folder_icon(px),
            SystemIcon::Known(kind) => {
                let path = match kind {
                    KnownFolder::Profile => Self::home_directory(),
                    KnownFolder::Desktop => Self::known_folder_path(KnownFolder::Desktop),
                    KnownFolder::Downloads => Self::known_folder_path(KnownFolder::Downloads),
                    KnownFolder::Documents => Self::known_folder_path(KnownFolder::Documents),
                    KnownFolder::Pictures => Self::known_folder_path(KnownFolder::Pictures),
                    KnownFolder::Music => Self::known_folder_path(KnownFolder::Music),
                    KnownFolder::Videos => Self::known_folder_path(KnownFolder::Videos),
                };
                path.and_then(|path| arke_platform::macos::icons::file_icon(&path, px))
                    .or_else(|| arke_platform::macos::icons::folder_icon(px))
            }
            SystemIcon::Type(ext) if ext.is_empty() => {
                arke_platform::macos::icons::generic_file_icon(px)
            }
            SystemIcon::Type(ext) => arke_platform::macos::icons::type_icon(ext, px),
            SystemIcon::Drive(root) => arke_platform::macos::icons::file_icon(root, px),
        }
    }

    fn program_version(&self, path: &Path) -> Option<crate::shell::ProgramVersion> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "program_version must not run on the UI thread"
        );
        let bundle = self.bundle_info(path)?;
        let version = crate::shell::ProgramVersion {
            version: bundle.version.unwrap_or_default(),
            description: bundle.name.unwrap_or_default(),
            company: bundle.copyright.unwrap_or_default(),
        };
        if version.description.is_empty()
            && version.version.is_empty()
            && version.company.is_empty()
        {
            None
        } else {
            Some(version)
        }
    }

    fn kept_tags(&self, path: &Path) -> Vec<crate::shell::Mark> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "kept_tags must not run on the UI thread"
        );
        arke_platform::macos::tag_mark::read(path)
    }

    fn keep_tags(&self, path: &Path, now: &[crate::shell::Mark], ours: &dyn Fn(&str) -> bool) {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "keep_tags must not run on the UI thread"
        );
        if let Err(err) = arke_platform::macos::tag_mark::write(path, now, ours) {
            log::debug!("tags aren't kept with the item itself: {err}");
        }
    }

    fn file_id(&self, path: &Path) -> Option<crate::shell::FileId> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "file_id must not run on the UI thread"
        );
        arke_platform::macos::tag_mark::file_id(path)
    }

    fn locate(&self, id: crate::shell::FileId, last: &Path) -> crate::shell::Whereabouts {
        arke_platform::macos::tag_mark::locate(id, last)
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

    fn logical_volume_id(&self, path: &Path, lookup: crate::shell::VolumeLookup) -> Option<String> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "logical_volume_id must not run on the UI thread"
        );
        let query = match lookup {
            crate::shell::VolumeLookup::Source => {
                arke_platform::macos::volumes::VolumeQuery::SourceItem
            }
            crate::shell::VolumeLookup::Destination => {
                arke_platform::macos::volumes::VolumeQuery::DestinationDir
            }
        };
        arke_platform::macos::volumes::logical_volume_id(path, query).ok()
    }

    fn same_logical_volume(&self, source: &Path, dest: &Path) -> bool {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "same_logical_volume must not run on the UI thread"
        );
        match (
            self.logical_volume_id(source, crate::shell::VolumeLookup::Source),
            self.logical_volume_id(dest, crate::shell::VolumeLookup::Destination),
        ) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    }

    fn uses_async_logical_volumes(&self) -> bool {
        true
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

    fn is_optical(&self, root: &Path) -> bool {
        arke_platform::macos::volumes::is_optical(root)
    }

    fn net_disconnect(&self, root: &Path) -> Result<(), ShellError> {
        arke_platform::macos::volumes::disconnect_network_drive(root).map_err(ShellError::Eject)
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

    fn open_with_type_app(
        &self,
        path: &Path,
        id: &str,
        _sort: Option<arke_core::sort::SortSpec>,
    ) -> Result<bool, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "open_with_type_app must not run on the UI thread"
        );
        open_with_type_app_with(
            path,
            id,
            |bundle, batch| Ok(arke_platform::macos::open_with_application(bundle, batch)?),
            record_opened_paths,
        )
    }

    fn run_with_files(&self, program: &Path, files: &[PathBuf]) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "run_with_files must not run on the UI thread"
        );
        run_with_files_with(
            program,
            files,
            |bundle, batch| Ok(arke_platform::macos::open_with_application(bundle, batch)?),
            record_opened_paths,
        )
    }

    fn recent_files_enabled(&self) -> bool {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "recent_files_enabled must not run on the UI thread"
        );
        arke_platform::macos::recent::enabled()
    }

    fn recent_files(&self, limit: usize) -> Vec<crate::home::RecentFile> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "recent_files must not run on the UI thread"
        );
        arke_platform::macos::recent::files(limit)
            .into_iter()
            .map(|doc| crate::home::RecentFile {
                path: doc.path,
                used: doc.used,
            })
            .collect()
    }

    fn remove_recent_file(&self, path: &Path) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "remove_recent_file must not run on the UI thread"
        );
        Ok(arke_platform::macos::recent::remove(path)?)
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
        use arke_platform::macos::regional::{DateLength, date_time};
        let locale = rust_i18n::locale();
        super::super::posix::format_time_with(time, |wall| {
            date_time(wall, DateLength::Short, Some(&locale))
        })
    }

    fn format_time_long(&self, time: SystemTime) -> String {
        use arke_platform::macos::regional::{DateLength, date_time};
        let locale = rust_i18n::locale();
        super::super::posix::format_time_with(time, |wall| {
            date_time(wall, DateLength::Long, Some(&locale))
        })
    }

    fn format_time_short(&self, time: SystemTime) -> String {
        use arke_platform::macos::regional::{DateLength, date, month_day, time_of_day};
        let locale = rust_i18n::locale();
        super::super::posix::format_time_short_with(time, |wall, part| match part {
            crate::shell::RegionalPart::Time => time_of_day(wall, Some(&locale)),
            crate::shell::RegionalPart::Date => date(wall, DateLength::Short, Some(&locale)),
            crate::shell::RegionalPart::MonthDay => month_day(wall, Some(&locale)),
        })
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

    fn supports_mixed_remote_clipboard(&self) -> bool {
        true
    }

    fn set_clipboard_remote(
        &self,
        items: &Arc<crate::remote_shell::RemoteItems>,
    ) -> Result<u32, ShellError> {
        super::clipboard::write_remote(items)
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

    fn clipboard_has_paths(&self) -> bool {
        clipboard::general().has_paths()
    }

    fn clipboard_has_data(&self) -> bool {
        clipboard::general().has_data()
    }

    fn clipboard_data(&self) -> Result<Option<crate::shell::ClipboardData>, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "clipboard_data must not run on the UI thread"
        );
        clipboard::general().read_data().map_err(ShellError::from)
    }

    fn clipboard_data_if(
        &self,
        seq: u32,
    ) -> Result<Option<crate::shell::ClipboardData>, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "clipboard_data_if must not run on the UI thread"
        );
        clipboard::general()
            .read_data_for_sequence(seq)
            .map_err(ShellError::from)
    }

    fn fill_new_file(&self, path: &Path, fill: &crate::shell::NewFill) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "fill_new_file must not run on the UI thread"
        );
        arke_platform::macos::fileops::fill_new_file(path, fill).map_err(ShellError::from)
    }

    fn create_filled_file(
        &self,
        parent: &Path,
        name: &str,
        fill: &crate::shell::NewFill,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "create_filled_file must not run on the UI thread"
        );
        let (result, undo) =
            arke_platform::macos::fileops::create_filled_file(parent, name, fill, progress);
        (result.map_err(ShellError::from), undo)
    }

    fn cloud_action(&self, path: &Path) -> Option<crate::shell::CloudAction> {
        arke_platform::macos::cloud::action(path)
    }

    fn download_cloud_file(
        &self,
        path: &Path,
        action: &crate::shell::CloudAction,
    ) -> Result<(), ShellError> {
        arke_platform::macos::cloud::download(path, action).map_err(ShellError::from)
    }

    fn supports_file_list_media(&self) -> bool {
        true
    }

    fn supports_network_thumbnails(&self) -> bool {
        false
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

    fn file_location(&self, path: &Path) -> Option<crate::shell::FileLocation> {
        let mounts = arke_platform::macos::volumes::cached_mounts();
        Some(if mounts.containing(path)?.info.local {
            crate::shell::FileLocation::Local
        } else {
            crate::shell::FileLocation::Network
        })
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

    fn icon_resource(
        &self,
        path: &Path,
        index: i32,
        px: u32,
    ) -> Option<arke_core::thumbs::Thumbnail> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "icon_resource must not run on the UI thread"
        );
        if index != 0 {
            return None;
        }
        if path.is_absolute() {
            return arke_platform::macos::icons::file_icon(path, px);
        }
        let resolved = std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join(path))
                .find(|candidate| candidate.is_file())
        })?;
        arke_platform::macos::icons::file_icon(&resolved, px)
    }

    fn type_icon(&self, ext: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        arke_platform::macos::icons::type_icon(ext, if px == 0 { 256 } else { px })
    }

    fn app_icon(&self, ext: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        arke_platform::macos::icons::default_app_icon(ext, if px == 0 { 64 } else { px })
    }

    fn video_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<Option<arke_core::thumbs::Thumbnail>, ShellError> {
        self.video_thumbnail_cancellable(path, max_side, &|| false)
    }

    fn video_thumbnail_cancellable(
        &self,
        path: &Path,
        max_side: u32,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<arke_core::thumbs::Thumbnail>, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "video_thumbnail must not run on the UI thread"
        );
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        if ext
            .as_deref()
            .is_some_and(arke_core::filetype::is_shell_image_extension)
        {
            return match arke_platform::macos::images::load_rgba(path, max_side, cancelled) {
                Ok((width, height, rgba)) => Ok(Some(arke_core::thumbs::Thumbnail {
                    width,
                    height,
                    rgba,
                })),
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => Ok(None),
                Err(_) => Ok(None),
            };
        }
        arke_platform::macos::media::video_thumbnail_cancellable(path, max_side, cancelled)
            .map_err(ShellError::from)
    }

    fn media_details(
        &self,
        path: &Path,
    ) -> Result<Option<arke_core::media_info::MediaDetails>, ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "media_details must not run on the UI thread"
        );
        arke_platform::macos::media::media_details(path).map_err(ShellError::from)
    }

    fn drive_key(&self, path: &Path) -> String {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "drive_key must not run on the UI thread"
        );
        arke_platform::macos::volumes::drive_key(path).unwrap_or_default()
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

fn open_single_with(
    path: &Path,
    mut launch: impl FnMut(&Path) -> Result<(), ShellError>,
    mut record: impl FnMut(&[PathBuf]),
) -> Result<(), ShellError> {
    launch(path)?;
    record(&[path.to_path_buf()]);
    Ok(())
}

fn run_with_files_with(
    program: &Path,
    files: &[PathBuf],
    mut launch: impl FnMut(&Path, &[PathBuf]) -> Result<(), ShellError>,
    mut record: impl FnMut(&[PathBuf]),
) -> Result<(), ShellError> {
    launch(program, files)?;
    record(files);
    Ok(())
}

fn open_with_type_app_with(
    path: &Path,
    id: &str,
    launch: impl FnMut(&Path, &[PathBuf]) -> Result<(), ShellError>,
    record: impl FnMut(&[PathBuf]),
) -> Result<bool, ShellError> {
    run_with_files_with(Path::new(id), &[path.to_path_buf()], launch, record)?;
    Ok(true)
}

fn record_opened_paths(paths: &[PathBuf]) {
    record_opened_with(
        paths,
        &std::env::temp_dir(),
        arke_platform::macos::recent::record_opened,
    );
}

fn record_opened_with(
    paths: &[PathBuf],
    temp: &Path,
    record: impl FnOnce(&[PathBuf]) -> std::io::Result<()>,
) {
    debug_assert!(
        !arke_core::fs::is_ui_thread(),
        "recent recording must not run on the UI thread"
    );
    let mut eligible = Vec::with_capacity(paths.len());
    for path in paths {
        if records_as_recent(path, temp) && !eligible.contains(path) {
            eligible.push(path.clone());
        }
    }
    if eligible.is_empty() {
        return;
    }
    if let Err(err) = record(&eligible) {
        log::debug!("macOS recent files not updated: {}", err.kind());
    }
}

/// Whether opening `path` on macOS records it as a recent document: only existing regular local
/// UTF-8 files outside ArkeX's own temporary staging, excluding folders, `.app` bundles,
/// launchers, scripts, installers and executables. Must run off the UI thread.
fn records_as_recent(path: &Path, temp: &Path) -> bool {
    if !super::is_local_path(path) || path.to_str().is_none() {
        return false;
    }
    if arke_platform::macos::opens_individually(path) {
        return false;
    }
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk") || ext.eq_ignore_ascii_case("desktop"))
    {
        return false;
    }
    if in_arke_temp(path, temp) {
        return false;
    }
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

fn in_arke_temp(path: &Path, temp: &Path) -> bool {
    let mut roots = vec![temp.join(crate::paths::APP_DIR), temp.join("ArkeX drops")];
    if let Ok(canon_temp) = std::fs::canonicalize(temp)
        && canon_temp != temp
    {
        roots.push(canon_temp.join(crate::paths::APP_DIR));
        roots.push(canon_temp.join("ArkeX drops"));
    }
    let canonical = path.parent().and_then(|parent| {
        let name = path.file_name()?;
        std::fs::canonicalize(parent).ok().map(|dir| dir.join(name))
    });
    roots.iter().any(|root| {
        (path != root && path.starts_with(root))
            || canonical
                .as_ref()
                .is_some_and(|canon| canon != root && canon.starts_with(root))
    })
}

fn open_many_with(
    paths: &[PathBuf],
    mut handler_for: impl FnMut(&Path) -> Option<PathBuf>,
    mut open_chunk: impl FnMut(&Path, &[PathBuf]) -> Result<(), ShellError>,
    mut open_single: impl FnMut(&Path) -> Result<(), ShellError>,
) -> Vec<(PathBuf, ShellError)> {
    let handlers: Vec<Option<PathBuf>> = paths.iter().map(|p| handler_for(p)).collect();
    let handler_of = |path: &Path| {
        paths
            .iter()
            .position(|p| p == path)
            .and_then(|i| handlers[i].clone())
    };
    let groups = crate::shell::open_groups(paths, &handler_of);
    let mut failed = Vec::new();
    for group in groups {
        if let [single] = group.as_slice() {
            if let Err(error) = open_single(single) {
                failed.push((single.clone(), error));
            }
            continue;
        }
        let Some(app) = group.first().and_then(|first| handler_of(first)) else {
            for path in &group {
                if let Err(error) = open_single(path) {
                    failed.push((path.clone(), error));
                }
            }
            continue;
        };
        // Open chunk-by-chunk so completed chunks are preserved and only a failing chunk's
        // unresolved items are retried individually.
        for chunk in arke_platform::macos::open_batch_chunks(&group) {
            if let [single] = chunk {
                if let Err(error) = open_single(single) {
                    failed.push((single.clone(), error));
                }
                continue;
            }
            if let Err(error) = open_chunk(&app, chunk) {
                log::debug!("macOS batched open chunk failed, retrying unresolved items: {error}");
                for path in chunk {
                    if let Err(error) = open_single(path) {
                        failed.push((path.clone(), error));
                    }
                }
            }
        }
    }
    failed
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
    fn sidebar_folders_use_resolved_paths_without_probing_protected_folders() {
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
            if matches!(
                dir,
                Directory::DesktopDirectory
                    | Directory::DocumentDirectory
                    | Directory::MusicDirectory
            ) {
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
        assert!(docs.is_file(), "existing entries stay untouched");
    }

    #[test]
    fn mac_shell_reports_places_utc_time_and_explicit_unsupported_ops() {
        let shell: &dyn Shell = &crate::platform::SystemShell;

        let places = shell.load_places();
        assert!(places.iter().any(|place| {
            place.path == Path::new("/")
                && matches!(place.kind, PlaceKind::Drive { remote: false, space: Some((_, total)), .. } if total > 0)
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
        assert!(!shell.supports_cloud_thumbnails());
        assert!(!shell.supports_virtual_file_paste());
        let wrapped = crate::remote_shell::RemoteShell::new(
            Arc::new(MacShell),
            crate::remote_shell::test_remotes(),
        );
        assert!(!wrapped.supports_cloud_thumbnails());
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
        assert!(shell.uses_async_logical_volumes());
        assert!(!shell.supports_network_thumbnails());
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

    #[test]
    fn mac_shell_formats_regional_dates_and_preserves_language_and_unsupported_capabilities() {
        use arke_core::{Entry, EntryKind};
        const CLOUD_PLACEHOLDER_ATTR: u32 = 0x40_0000;

        let shell: &dyn Shell = &MacShell;
        let sample = UNIX_EPOCH + Duration::from_secs(1_797_253_569);
        assert!(!shell.format_time(sample).is_empty());
        assert!(!shell.format_time_long(sample).is_empty());
        assert!(!shell.format_time_short(sample).is_empty());
        // A date earlier this year (more than two days away) formats through macOS' regional
        // month-day helper rather than ignoring the system region (#1494).
        let now = SystemTime::now();
        let this_year_other = if let Some([_, m, d, ..]) = shell.local_parts(now) {
            if m == 1 && d <= 2 {
                now + Duration::from_hours(240)
            } else {
                now - Duration::from_hours(72)
            }
        } else {
            sample
        };
        rust_i18n::set_locale("en");
        let short_this_year = shell.format_time_short(this_year_other);
        assert!(!short_this_year.is_empty());
        assert!(
            !short_this_year.starts_with("Today") && !short_this_year.starts_with("Yesterday"),
            "{short_this_year}"
        );
        assert_eq!(shell.format_time(UNIX_EPOCH - Duration::from_secs(1)), "");
        assert_eq!(
            shell.format_time_long(UNIX_EPOCH - Duration::from_secs(1)),
            ""
        );
        assert_eq!(
            shell.format_time_short(UNIX_EPOCH - Duration::from_secs(1)),
            ""
        );

        // Explicit language settings stay honored independently of macOS preferred languages.
        // SAFETY: nextest isolates each test in its own process.
        unsafe { std::env::remove_var("ARKE_LANG") };
        assert_eq!(crate::settings::Language::of("th").unwrap().locale(), "th");
        assert_eq!(crate::settings::Language::of("en").unwrap().locale(), "en");
        assert_eq!(
            crate::settings::Language::System.locale(),
            crate::platform::sys::ui_locale()
        );

        // Windows-only capabilities and non-hydrating placeholder boundaries remain intact.
        assert!(!shell.supports_shell_menu());
        assert!(!shell.supports_cloud_thumbnails());
        assert!(!shell.supports_virtual_file_paste());
        let wrapped = crate::remote_shell::RemoteShell::new(
            Arc::new(MacShell),
            crate::remote_shell::test_remotes(),
        );
        assert!(!wrapped.supports_cloud_thumbnails());
        assert!(!shell.is_drive_locked(Path::new("/")));
        assert!(!crate::platform::sys::cloud_files_available());
        assert!(crate::platform::sys::report_drives().is_empty());
        assert!(crate::platform::sys::report_security().antivirus.is_none());
        assert!(crate::platform::sys::ui_activity().is_none());

        let placeholder = Entry::new(
            "remote-photo.jpg",
            EntryKind::File,
            4096,
            None,
            CLOUD_PLACEHOLDER_ATTR,
        );
        assert!(placeholder.is_cloud_placeholder());
        assert!(!shell.supports_native_thumbnail(&placeholder));
        assert_ne!(
            crate::media::MediaKey::listed(Path::new("/tmp"), &placeholder, Some(128), shell)
                .map(|key| key.kind),
            Some(crate::media::MediaKind::Cloud)
        );
        assert!(
            shell
                .cloud_thumbnail(Path::new("/tmp/remote-photo.jpg"), 128)
                .unwrap()
                .picture
                .is_none()
        );
    }

    #[test]
    fn mac_shell_batches_sibling_files_by_handler_and_falls_back_on_batch_error() {
        let player = PathBuf::from("/Applications/Player.app");
        let editor = PathBuf::from("/Applications/Editor.app");
        let a1 = PathBuf::from("/tmp/videos/01.mp4");
        let a2 = PathBuf::from("/tmp/videos/02.mp4");
        let other_dir = PathBuf::from("/tmp/other/03.mp4");
        let note = PathBuf::from("/tmp/videos/readme.txt");
        let app = PathBuf::from("/tmp/videos/Tool.app");

        let mut batches: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
        let mut singles: Vec<PathBuf> = Vec::new();
        let failed = open_many_with(
            &[
                a1.clone(),
                note.clone(),
                a2.clone(),
                other_dir.clone(),
                app.clone(),
            ],
            |p| match p.extension().and_then(|e| e.to_str()) {
                Some("mp4") => Some(player.clone()),
                Some("txt") => Some(editor.clone()),
                _ => None,
            },
            |app, group| {
                batches.push((app.to_path_buf(), group.to_vec()));
                Ok(())
            },
            |path| {
                singles.push(path.to_path_buf());
                Ok(())
            },
        );
        assert!(failed.is_empty());
        assert_eq!(
            batches,
            vec![(player.clone(), vec![a1.clone(), a2.clone(), other_dir])]
        );
        assert_eq!(singles, vec![note, app]);

        // When a batched call fails, each item retries individually so per-file errors surface.
        let mut retried = Vec::new();
        let failed = open_many_with(
            &[a1.clone(), a2.clone()],
            |_| Some(player.clone()),
            |_, _| Err(ShellError::from(std::io::Error::other("batch rejected"))),
            |path| {
                retried.push(path.to_path_buf());
                if path == a2 {
                    Err(ShellError::from(std::io::Error::from(
                        std::io::ErrorKind::NotFound,
                    )))
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(retried, vec![a1, a2.clone()]);
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, a2);
    }

    #[test]
    fn mac_shell_partial_chunk_failure_does_not_reopen_completed_chunks() {
        // When chunk 1 (256 files) succeeds and chunk 2 (44 files) fails, chunk 1 items are never
        // reopened and only chunk 2 items are retried individually.
        let player = PathBuf::from("/Applications/Player.app");
        let chunk_size = arke_platform::macos::OPEN_BATCH_MAX_FILES;
        let total = chunk_size + 44;
        let files: Vec<PathBuf> = (0..total)
            .map(|i| PathBuf::from(format!("/tmp/clips/clip-{i:04}.mp4")))
            .collect();
        let bad = files[chunk_size + 14].clone();
        let mut batch_attempts = std::collections::HashMap::<PathBuf, usize>::new();
        let mut single_attempts = std::collections::HashMap::<PathBuf, usize>::new();
        let mut chunk_index = 0usize;
        let failed = open_many_with(
            &files,
            |_| Some(player.clone()),
            |_, chunk| {
                for path in chunk {
                    *batch_attempts.entry(path.clone()).or_default() += 1;
                }
                chunk_index += 1;
                if chunk_index == 2 {
                    Err(ShellError::from(std::io::Error::other(
                        "second chunk rejected",
                    )))
                } else {
                    Ok(())
                }
            },
            |path| {
                *single_attempts.entry(path.to_path_buf()).or_default() += 1;
                if path == bad {
                    Err(ShellError::from(std::io::Error::from(
                        std::io::ErrorKind::NotFound,
                    )))
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(chunk_index, 2);
        for (i, path) in files.iter().enumerate() {
            assert_eq!(batch_attempts.get(path).copied(), Some(1), "item {i}");
            let expected_single = usize::from(i >= chunk_size);
            assert_eq!(
                single_attempts.get(path).copied().unwrap_or(0),
                expected_single,
                "item {i} should only retry if its chunk failed"
            );
        }
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, bad);
    }

    #[test]
    fn mac_shell_drive_keys_and_media_details_work_through_remote_shell() {
        let shell = crate::remote_shell::RemoteShell::new(
            Arc::new(MacShell),
            crate::remote_shell::test_remotes(),
        );
        let temp = tempfile::tempdir().unwrap();
        let root_key = shell.drive_key(Path::new("/"));
        let temp_key = shell.drive_key(temp.path());
        assert!(root_key.starts_with("disk:disk"), "{root_key}");
        assert_eq!(root_key, temp_key);
        assert!(!shell.supports_network_thumbnails());
        assert!(shell.uses_async_logical_volumes());
        let root_vol = shell
            .logical_volume_id(Path::new("/"), crate::shell::VolumeLookup::Destination)
            .expect("root logical volume");
        let temp_vol = shell
            .logical_volume_id(temp.path(), crate::shell::VolumeLookup::Destination)
            .expect("temp logical volume");
        assert_ne!(
            root_vol, temp_vol,
            "same physical disk but distinct logical APFS volumes"
        );
        assert_eq!(
            shell
                .logical_volume_id(
                    Path::new("sftp://nas.example/share/file.bin"),
                    crate::shell::VolumeLookup::Source
                )
                .as_deref(),
            Some("sftp://nas.example")
        );
        let keys = crate::op_queue::drive_keys(
            &shell,
            [
                temp.path().join("missing-dest.bin").as_path(),
                Path::new("sftp://nas.example/share/file.bin"),
            ],
        );
        assert_eq!(keys, vec![temp_key, "sftp://nas.example".to_owned()]);

        let plain = temp.path().join("plain.txt");
        std::fs::write(&plain, b"not media").unwrap();
        assert_eq!(shell.media_details(&plain).unwrap(), None);
        assert_eq!(
            shell
                .media_details(Path::new("sftp://nas.example/clip.mp4"))
                .unwrap(),
            None
        );
    }

    #[test]
    fn records_as_recent_filters_folders_bundles_launchers_and_arke_temp() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let fixture = tempfile::tempdir().unwrap();
        let fake_temp = fixture.path().join("tmp");
        let docs = fixture.path().join("docs");
        std::fs::create_dir_all(&fake_temp).unwrap();
        std::fs::create_dir_all(&docs).unwrap();

        let regular = docs.join("notes.pdf");
        std::fs::write(&regular, b"%PDF").unwrap();
        assert!(records_as_recent(&regular, &fake_temp));

        let file_link = docs.join("notes-link.pdf");
        symlink(&regular, &file_link).unwrap();
        assert!(records_as_recent(&file_link, &fake_temp));

        // Folders, app bundles, and symlinks to them are excluded.
        let folder = docs.join("Projects");
        let bundle = docs.join("Viewer.app");
        std::fs::create_dir(&folder).unwrap();
        std::fs::create_dir(&bundle).unwrap();
        let folder_link = docs.join("Projects-link");
        let bundle_link = docs.join("Viewer-link");
        symlink(&folder, &folder_link).unwrap();
        symlink(&bundle, &bundle_link).unwrap();
        for excluded in [&folder, &bundle, &folder_link, &bundle_link] {
            assert!(!records_as_recent(excluded, &fake_temp), "{excluded:?}");
        }

        // Launchers, scripts, installers, and extensionless executables are excluded.
        for name in [
            "site.url",
            "link.webloc",
            "run.command",
            "install.pkg",
            "disk.dmg",
            "script.sh",
            "shortcut.lnk",
            "entry.desktop",
            "fake.app",
        ] {
            let item = docs.join(name);
            std::fs::write(&item, b"x").unwrap();
            assert!(!records_as_recent(&item, &fake_temp), "{name}");
        }
        let bin = docs.join("toolbin");
        std::fs::write(&bin, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!records_as_recent(&bin, &fake_temp));

        // ArkeX-owned remote download cache and drag staging ("ArkeX drops") are excluded.
        let remote_copy = fake_temp
            .join(crate::paths::APP_DIR)
            .join("remote")
            .join("sftp")
            .join("report.pdf");
        let drop_copy = fake_temp.join("ArkeX drops").join("1").join("dropped.txt");
        std::fs::create_dir_all(remote_copy.parent().unwrap()).unwrap();
        std::fs::create_dir_all(drop_copy.parent().unwrap()).unwrap();
        std::fs::write(&remote_copy, b"cached").unwrap();
        std::fs::write(&drop_copy, b"dropped").unwrap();
        assert!(!records_as_recent(&remote_copy, &fake_temp));
        assert!(!records_as_recent(&drop_copy, &fake_temp));
        // Symlinked alias to temp dir (mirrors /var -> /private/var on macOS) is also excluded.
        let temp_alias = fixture.path().join("tmp-alias");
        symlink(&fake_temp, &temp_alias).unwrap();
        let aliased_remote = temp_alias
            .join(crate::paths::APP_DIR)
            .join("remote")
            .join("sftp")
            .join("report.pdf");
        assert!(!records_as_recent(&aliased_remote, &fake_temp));

        // Non-existent, relative, remote URI, and non-UTF-8 paths are excluded.
        for bad in [
            docs.join("missing.txt"),
            PathBuf::from("relative.txt"),
            PathBuf::from("sftp://host/file.txt"),
            PathBuf::from(OsStr::from_bytes(b"/tmp/non-utf8-\xff.txt")),
        ] {
            assert!(!records_as_recent(&bad, &fake_temp), "{bad:?}");
        }
    }

    #[test]
    fn mac_shell_single_and_open_with_routes_record_only_successful_opens() {
        use std::cell::RefCell;

        let fixture = tempfile::tempdir().unwrap();
        let fake_temp = fixture.path().join("tmp");
        let docs = fixture.path().join("docs");
        std::fs::create_dir_all(&fake_temp).unwrap();
        std::fs::create_dir_all(&docs).unwrap();

        let store =
            arke_platform::macos::recent::RecentHistory::at(fixture.path().join("recent.json"));
        let batches: RefCell<Vec<Vec<PathBuf>>> = RefCell::new(Vec::new());
        let sink = |paths: &[PathBuf]| {
            record_opened_with(paths, &fake_temp, |eligible| {
                batches.borrow_mut().push(eligible.to_vec());
                store.record_many_at(eligible, SystemTime::now())
            });
        };

        let (a, b, c) = (docs.join("a.txt"), docs.join("b.txt"), docs.join("c.txt"));
        for f in [&a, &b, &c] {
            std::fs::write(f, b"data").unwrap();
        }

        let err = open_single_with(
            &a,
            |_| Err(ShellError::from(std::io::Error::other("launch failed"))),
            &sink,
        );
        assert!(err.is_err());
        assert!(store.list(10).unwrap().is_empty());

        // History write failure never turns a successful launch into a launch error.
        let ok = open_single_with(
            &a,
            |_| Ok(()),
            |paths| {
                record_opened_with(paths, &fake_temp, |_| {
                    Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
                });
            },
        );
        assert!(ok.is_ok());

        open_single_with(&a, |_| Ok(()), &sink).unwrap();
        assert!(
            run_with_files_with(
                Path::new("/Applications/TextEdit.app"),
                std::slice::from_ref(&b),
                |_, _| Err(ShellError::from(std::io::Error::other("run failed"))),
                &sink,
            )
            .is_err()
        );
        run_with_files_with(
            Path::new("/Applications/TextEdit.app"),
            std::slice::from_ref(&b),
            |_, _| Ok(()),
            &sink,
        )
        .unwrap();
        assert!(
            open_with_type_app_with(
                &c,
                "/Applications/TextEdit.app",
                |_, _| Err(ShellError::from(std::io::Error::other("app failed"))),
                &sink,
            )
            .is_err()
        );
        assert!(
            open_with_type_app_with(&c, "/Applications/TextEdit.app", |_, _| Ok(()), &sink)
                .unwrap()
        );

        assert_eq!(
            *batches.borrow(),
            vec![vec![a.clone()], vec![b.clone()], vec![c.clone()]]
        );
        let listed: Vec<PathBuf> = store
            .list(10)
            .unwrap()
            .into_iter()
            .map(|d| d.path)
            .collect();
        assert_eq!(listed, vec![c, b, a]);
    }

    #[test]
    fn mac_shell_open_many_records_successful_chunks_and_fallback_without_duplicates() {
        use std::cell::RefCell;

        let fixture = tempfile::tempdir().unwrap();
        let fake_temp = fixture.path().join("tmp");
        let docs = fixture.path().join("docs");
        std::fs::create_dir_all(&fake_temp).unwrap();
        std::fs::create_dir_all(&docs).unwrap();

        let store =
            arke_platform::macos::recent::RecentHistory::at(fixture.path().join("recent.json"));
        let batches: RefCell<Vec<Vec<PathBuf>>> = RefCell::new(Vec::new());
        let sink = |paths: &[PathBuf]| {
            record_opened_with(paths, &fake_temp, |eligible| {
                batches.borrow_mut().push(eligible.to_vec());
                store.record_many_at(eligible, SystemTime::now())
            });
        };

        let survivor = docs.join("survivor.txt");
        let bad = docs.join("bad.txt");
        let dropped = fake_temp.join("ArkeX drops").join("1").join("temp.txt");
        let folder = docs.join("Sub");
        std::fs::create_dir_all(dropped.parent().unwrap()).unwrap();
        std::fs::create_dir(&folder).unwrap();
        for f in [&survivor, &bad, &dropped] {
            std::fs::write(f, b"data").unwrap();
        }

        let player = PathBuf::from("/Applications/Viewer.app");
        let chunk_size = arke_platform::macos::OPEN_BATCH_MAX_FILES;
        let mut files: Vec<PathBuf> = (0..chunk_size)
            .map(|i| {
                let p = docs.join(format!("clip-{i:04}.txt"));
                std::fs::write(&p, b"clip").unwrap();
                p
            })
            .collect();
        files.extend([
            survivor.clone(),
            bad.clone(),
            dropped.clone(),
            folder.clone(),
        ]);
        let mut chunk_no = 0usize;
        let failed = open_many_with(
            &files,
            |_| Some(player.clone()),
            |app, chunk| {
                chunk_no += 1;
                run_with_files_with(
                    app,
                    chunk,
                    |_, _| {
                        if chunk_no == 2 {
                            Err(ShellError::from(std::io::Error::other("chunk 2 failed")))
                        } else {
                            Ok(())
                        }
                    },
                    &sink,
                )
            },
            |path| {
                open_single_with(
                    path,
                    |target| {
                        if target == bad {
                            Err(ShellError::from(std::io::Error::other("bad item")))
                        } else {
                            Ok(())
                        }
                    },
                    &sink,
                )
            },
        );
        assert_eq!(chunk_no, 2);
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, bad);
        let batches = batches.borrow();
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].len(), chunk_size);
        assert_eq!(batches[1], vec![survivor.clone()]);

        let listed: Vec<PathBuf> = store
            .list(64)
            .unwrap()
            .into_iter()
            .map(|d| d.path)
            .collect();
        assert_eq!(listed[0], survivor);
        assert!(!listed.contains(&bad));
        assert!(!listed.contains(&dropped));
        assert!(!listed.contains(&folder));
    }

    #[test]
    fn mac_shell_open_many_batches_cross_folder_files_for_same_handler() {
        let fixture = tempfile::tempdir().unwrap();
        let a = fixture.path().join("first/one.jpg");
        let b = fixture.path().join("second/two.jpg");
        std::fs::create_dir_all(a.parent().unwrap()).unwrap();
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        std::fs::write(&a, b"1").unwrap();
        std::fs::write(&b, b"2").unwrap();

        let viewer = PathBuf::from("/Applications/Preview.app");
        let mut batched: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
        let mut singles: Vec<PathBuf> = Vec::new();
        let failed = open_many_with(
            &[a.clone(), b.clone()],
            |_| Some(viewer.clone()),
            |app, chunk| {
                batched.push((app.to_path_buf(), chunk.to_vec()));
                Ok(())
            },
            |path| {
                singles.push(path.to_path_buf());
                Ok(())
            },
        );
        assert!(failed.is_empty());
        assert!(singles.is_empty());
        assert_eq!(batched, vec![(viewer, vec![a, b])]);
    }

    #[gpui::test]
    fn follow_recent_files_setting_syncs_recording_preference(cx: &mut gpui::TestAppContext) {
        let store = cx.update(|cx| crate::settings::SettingsStore::init(None, cx));

        cx.update(|cx| crate::follow_settings::follow_recent_files_setting(&store, false, cx));
        assert!(!arke_platform::macos::recent::recording_enabled());

        cx.update(|cx| crate::follow_settings::follow_recent_files_setting(&store, true, cx));
        assert!(arke_platform::macos::recent::recording_enabled());

        cx.update(|cx| {
            store.update(cx, |s, cx| s.update(|st| st.home_recent_files = false, cx));
        });
        assert!(!arke_platform::macos::recent::recording_enabled());

        cx.update(|cx| {
            store.update(cx, |s, cx| s.update(|st| st.home_recent_files = true, cx));
        });
        assert!(arke_platform::macos::recent::recording_enabled());
    }
}
