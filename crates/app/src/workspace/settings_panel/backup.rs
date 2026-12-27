// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings > General > Settings data > Backup: export settings to `.json` for another machine, or
//! import a backup.
//!
//! - On Windows, exports go directly to Downloads under a unique name and can be revealed in Arke
//!   afterwards.
//! - On macOS, export opens a window-owned AppKit Save sheet starting in Downloads when available
//!   and atomically writes the chosen `.json` file off the UI thread.
//! - Import with Browse (on Windows, the "Open" dialog in its own process so shell extensions
//!   never load into Arke, see `platform/src/windows/picker.rs`; on macOS, a window-owned AppKit
//!   Open sheet), by pasting a path and pressing Enter, or via the `.json` context menu entry. The
//!   previous settings are kept so the import can be undone.
//! - File I/O runs on background threads; the UI thread only gets the result.
//! - Tabs, window placement and recent folders are per machine. They are not exported and survive an import.

use std::borrow::Cow;
#[cfg(target_os = "macos")]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, SharedString, WeakEntity, Window, div,
    prelude::*, svg,
};
use rust_i18n::t;

use super::rows::{readable, row_desc};
use super::{Browse, SettingsEvent, SettingsPanel};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::settings::{BackupError, Programs, Settings, SettingsStore};
use crate::shell::{KnownFolder, PlaceKind};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::workspace::Workspace;

/// What the last backup action did, shown in the card.
pub(super) enum BackupNote {
    Exported(PathBuf),
    /// Imported file name, the settings from before the import, for undo, and what the file would
    /// have Arke run that isn't here: only shown until the user adds it.
    Imported {
        name: String,
        before: Box<Settings>,
        programs: Programs,
    },
    Undone,
    Failed(String),
}

#[cfg(all(target_os = "macos", test))]
struct TestSavePicker {
    requests: Arc<parking_lot::Mutex<Vec<(crate::platform::SaveRequest, gpui::AnyWindowHandle)>>>,
    responses:
        Arc<parking_lot::Mutex<std::collections::VecDeque<std::io::Result<Option<PathBuf>>>>>,
}

#[cfg(all(target_os = "macos", test))]
impl gpui::Global for TestSavePicker {}

impl Workspace {
    /// Installs a scripted Save-sheet responder for macOS backup export tests.
    #[cfg(all(target_os = "macos", test))]
    pub(crate) fn set_export_save_picker_for_test(
        responses: Vec<std::io::Result<Option<PathBuf>>>,
        cx: &mut App,
    ) -> Arc<parking_lot::Mutex<Vec<(crate::platform::SaveRequest, gpui::AnyWindowHandle)>>> {
        let requests = Arc::new(parking_lot::Mutex::new(Vec::new()));
        cx.set_global(TestSavePicker {
            requests: Arc::clone(&requests),
            responses: Arc::new(parking_lot::Mutex::new(responses.into())),
        });
        requests
    }

    /// Exports settings: via a window-owned Save sheet on macOS, or directly to Downloads on
    /// Windows (falling back to the user profile folder).
    pub(super) fn export_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        self.export_settings_with_sheet(window, cx);
        #[cfg(not(target_os = "macos"))]
        {
            let _ = window;
            self.export_settings_to_default_folder(cx);
        }
    }

    #[cfg(target_os = "macos")]
    fn export_settings_with_sheet(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(page) = self.pages.settings.as_mut() else {
            return;
        };
        if page.export_pending {
            return;
        }
        page.export_pending = true;
        let panel_id = page.panel.entity_id();
        let explorer = self.active_view().read(cx);
        let places = Arc::clone(&explorer.places);
        let shell = Arc::clone(&explorer.services.shell);
        let settings = SettingsStore::global(cx).read(cx).settings.clone();
        let owner = window.window_handle();
        let title = t!("backup.title").into_owned();
        let prompt = t!("backup.export_title").into_owned();
        cx.spawn(async move |this, cx| {
            let (folder, stem) = cx
                .background_executor()
                .spawn(async move {
                    let home = arke_platform::paths::home_dir();
                    let folder = export_initial_directory(&places, home.as_deref(), Path::is_dir);
                    let stem = export_stem(shell.as_ref());
                    (folder, stem)
                })
                .await;
            let owner_is_current = this.read_with(cx, |workspace, _| {
                workspace
                    .pages
                    .settings
                    .as_ref()
                    .is_some_and(|page| page.panel.entity_id() == panel_id)
            });
            if !owner_is_current.unwrap_or(false) {
                return;
            }
            let request =
                crate::platform::SaveRequest::settings_export(title, prompt, &stem, folder);
            #[cfg(not(test))]
            let picked = crate::platform::save_file(&request, owner, cx).await;
            #[cfg(test)]
            let picked = save_settings_path(&request, owner, cx);
            let note = match picked {
                Ok(Some(path)) => {
                    let (tx, rx) = flume::bounded(1);
                    crate::explorer::spawn_thread("settings-export", move || {
                        let _ = tx.send(write_settings_export(&settings, path));
                    });
                    rx.recv_async().await.ok().map(export_note)
                }
                Ok(None) => None,
                Err(err) => {
                    log::warn!("settings save dialog failed: {err}");
                    Some(BackupNote::Failed(
                        t!("backup.export_failed", error = err).into_owned(),
                    ))
                }
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(page) = this.pages.settings.as_mut()
                    && page.panel.entity_id() == panel_id
                {
                    page.export_pending = false;
                    if let Some(note) = note {
                        page.panel
                            .update(cx, |panel, cx| panel.set_backup_note(note, cx));
                    }
                }
            });
        })
        .detach();
    }

    /// Exports to Downloads, falling back to the user profile folder.
    #[cfg(not(target_os = "macos"))]
    fn export_settings_to_default_folder(&mut self, cx: &mut Context<Self>) {
        let explorer = self.active_view().read(cx);
        let places = Arc::clone(&explorer.places);
        let shell = Arc::clone(&explorer.services.shell);
        let folder = places
            .iter()
            .find(|p| matches!(p.kind, PlaceKind::Folder(KnownFolder::Downloads)))
            .or_else(|| {
                places
                    .iter()
                    .find(|p| matches!(p.kind, PlaceKind::Folder(KnownFolder::Profile)))
            })
            .map(|p| p.path.clone());
        let Some(folder) = folder else {
            self.note_backup(BackupNote::Failed(t!("backup.no_folder").into_owned()), cx);
            return;
        };
        let settings = SettingsStore::global(cx).read(cx).settings.clone();
        let (tx, rx) = flume::bounded::<Result<PathBuf, BackupError>>(1);
        crate::explorer::spawn_thread("settings-export", move || {
            let result = (|| {
                let bytes = crate::settings::export_json(&settings)?;
                let stem = export_stem(shell.as_ref());
                let name =
                    arke_core::path::unique_file_name(&stem, "json", |n| folder.join(n).exists());
                let path = folder.join(name);
                std::fs::write(&path, bytes).map_err(|source| BackupError::Write {
                    path: path.clone(),
                    source,
                })?;
                Ok(path)
            })();
            let _ = tx.send(result);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.note_backup(export_note(result), cx);
            });
        })
        .detach();
    }

    /// Shows `note` in the backup card, while Settings is open.
    #[cfg(not(target_os = "macos"))]
    fn note_backup(&self, note: BackupNote, cx: &mut Context<Self>) {
        if let Some(page) = &self.pages.settings {
            page.panel
                .update(cx, |panel, cx| panel.set_backup_note(note, cx));
        }
    }

    /// Context menu "Import Arke settings" on a `.json`: opens Settings > General and imports it.
    pub(in crate::workspace) fn import_settings_from_menu(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings(&super::OpenSettings, window, cx);
        let panel = self.pages.settings.as_ref().map(|page| {
            page.panel.update(cx, |panel, cx| {
                panel.category = super::GENERAL;
                panel.expanded.insert("backup");
                cx.notify();
            });
            page.panel.downgrade()
        });
        import_settings(path, panel, cx);
    }
}

fn export_note(result: Result<PathBuf, BackupError>) -> BackupNote {
    match result {
        Ok(path) => BackupNote::Exported(path),
        Err(error) => BackupNote::Failed(t!("backup.export_failed", error = error).into_owned()),
    }
}

fn export_stem(shell: &dyn crate::shell::Shell) -> String {
    match shell.local_parts(std::time::SystemTime::now()) {
        Some([y, m, d, ..]) => t!(
            "backup.file_stem_dated",
            date = format!("{y}-{m:02}-{d:02}")
        )
        .into_owned(),
        None => t!("backup.file_stem").into_owned(),
    }
}

#[cfg(target_os = "macos")]
fn export_initial_directory(
    places: &[crate::shell::Place],
    home: Option<&Path>,
    is_dir: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(downloads) = places
        .iter()
        .find(|p| matches!(p.kind, PlaceKind::Folder(KnownFolder::Downloads)))
        .filter(|p| is_dir(&p.path))
    {
        return Some(downloads.path.clone());
    }
    let profile = places
        .iter()
        .find(|p| matches!(p.kind, PlaceKind::Folder(KnownFolder::Profile)))
        .map(|p| p.path.as_path())
        .or(home)?;
    let downloads = profile.join("Downloads");
    if is_dir(&downloads) {
        Some(downloads)
    } else if is_dir(profile) {
        Some(profile.to_path_buf())
    } else {
        None
    }
}

#[cfg(all(target_os = "macos", test))]
fn save_settings_path(
    request: &crate::platform::SaveRequest,
    owner: gpui::AnyWindowHandle,
    cx: &mut gpui::AsyncApp,
) -> std::io::Result<Option<PathBuf>> {
    cx.update(|cx| {
        let Some(picker) = cx.try_global::<TestSavePicker>() else {
            return Ok(None);
        };
        picker.requests.lock().push((request.clone(), owner));
        let next = picker.responses.lock().pop_front();
        next.unwrap_or(Ok(None))
    })
}

#[cfg(target_os = "macos")]
fn write_settings_export(settings: &Settings, path: PathBuf) -> Result<PathBuf, BackupError> {
    let bytes = crate::settings::export_json(settings)?;
    write_export_atomic(&path, &bytes).map_err(|source| BackupError::Write {
        path: path.clone(),
        source,
    })?;
    Ok(path)
}

#[cfg(target_os = "macos")]
fn write_export_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let staging = tempfile::Builder::new()
        .prefix(".arkex-export-")
        .tempdir_in(parent)?;
    arke_core::fs::replace_file(path, &staging.path().join("backup.json"), bytes)
}

/// Imports from `path` on a background thread after checking it is an Arke settings file.
/// On success applies it and keeps the previous settings; `panel` notes how it went.
pub(super) fn import_settings(
    path: PathBuf,
    panel: Option<WeakEntity<SettingsPanel>>,
    cx: &mut App,
) {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let (tx, rx) = flume::bounded::<Result<Settings, BackupError>>(1);
    crate::explorer::spawn_thread("settings-import", move || {
        let result = std::fs::read(&path)
            .map_err(|source| match source.kind() {
                std::io::ErrorKind::NotFound => BackupError::Missing { path: path.clone() },
                _ => BackupError::Read {
                    path: path.clone(),
                    source,
                },
            })
            .and_then(|bytes| crate::settings::parse_export(&bytes));
        let _ = tx.send(result);
    });
    cx.spawn(async move |cx| {
        let Ok(result) = rx.recv_async().await else {
            return;
        };
        cx.update(|cx| {
            let note = match result {
                Ok(imported) => {
                    let store = SettingsStore::global(cx);
                    let before = store.read(cx).settings.clone();
                    let programs = before.offered_by(&imported);
                    store.update(cx, |s, cx| {
                        s.update(|st| *st = st.imported(imported), cx);
                    });
                    BackupNote::Imported {
                        name,
                        before: Box::new(before),
                        programs,
                    }
                }
                Err(e) => BackupNote::Failed(
                    t!("backup.import_failed", name = name, error = e).into_owned(),
                ),
            };
            if let Some(panel) = panel {
                let _ = panel.update(cx, |panel, cx| panel.set_backup_note(note, cx));
            }
        });
    })
    .detach();
}

impl SettingsPanel {
    /// Undo: restores the pre-import settings, keeping the current tabs, window placement and recent folders.
    fn undo_import(&mut self, cx: &mut Context<Self>) {
        let Some(BackupNote::Imported { before, .. }) = self.backup.take() else {
            return;
        };
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| *st = st.before_import(*before), cx);
        });
        self.set_backup_note(BackupNote::Undone, cx);
    }

    /// "Add these commands": what the imported file runs joins the user's own.
    fn add_imported_programs(&mut self, cx: &mut Context<Self>) {
        let Some(BackupNote::Imported { programs, .. }) = &mut self.backup else {
            return;
        };
        let programs = std::mem::take(programs);
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.take_programs(programs), cx);
        });
        cx.notify();
    }

    fn set_backup_note(&mut self, note: BackupNote, cx: &mut Context<Self>) {
        self.backup = Some(note);
        self.expanded.insert("backup");
        cx.notify();
    }

    /// Import path field. Enter imports (quotes from Explorer's "Copy as path" are stripped), Esc cancels.
    pub(super) fn on_import_input(
        &mut self,
        input: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if *event == InputEvent::Changed {
            return;
        }
        if *event == InputEvent::Confirm {
            let text = input.read(cx).committed_text();
            let text = text.trim().trim_matches('"').trim().to_string();
            if !text.is_empty() {
                input.update(cx, |input, cx| input.set_text("", cx));
                import_settings(PathBuf::from(text), Some(cx.entity().downgrade()), cx);
            }
        }
        window.focus(&self.focus, cx);
    }
}

/// Summary text on the right side of the card.
pub(super) fn backup_summary() -> AnyElement {
    div()
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(t!("backup.summary").to_string())
        .into_any_element()
}

/// Expanded card content: export, import and result.
pub(super) fn backup_body(
    note: Option<&BackupNote>,
    input: &Entity<TextInput>,
    window: &Window,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    let field = crate::components::field(input, window, cx)
        .flex_1()
        .min_w_0();
    #[cfg(target_os = "macos")]
    let export_label = t!("macos.backup.export");
    #[cfg(not(target_os = "macos"))]
    let export_label = t!("backup.export");
    div()
        .flex()
        .flex_col()
        .gap(theme::s_12())
        .child(section(
            t!("backup.export_title"),
            t!("backup.export_desc"),
            button(
                "backup-export",
                export_label,
                true,
                cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SettingsEvent::Export)),
            ),
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(theme::s_6())
                .child(section_text(
                    t!("backup.import_title"),
                    t!("backup.import_desc"),
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme::s_8())
                        .child(field)
                        .child(button(
                            "backup-browse",
                            t!("settings.browse"),
                            false,
                            cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(SettingsEvent::Browse(Browse::ImportSettings));
                            }),
                        )),
                ),
        )
        .children(note.map(|note| note_line(note, cx)))
        .children(match note {
            Some(BackupNote::Imported { programs, .. }) if *programs != Programs::default() => {
                Some(offered_programs(programs, cx))
            }
            _ => None,
        })
        .into_any_element()
}

/// What an imported file would have Arke run, each with its name and all of its command line: the
/// custom commands under their own names, the others under their settings'.
fn program_rows(programs: &Programs) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = (programs.commands.iter())
        .map(|command| (command.name.clone(), command.run.clone()))
        .collect();
    let mut add = |setting: Cow<'static, str>, line: &str| {
        if !line.trim().is_empty() {
            rows.push((setting.into_owned(), line.to_owned()));
        }
    };
    if let Some(line) = &programs.external_copy {
        add(t!("settings.external_copy"), line);
    }
    if let Some((line, switch)) = &programs.external_preview {
        add(t!("settings.external_preview"), line);
        add(t!("settings.external_preview_switch"), switch);
    }
    for program in &programs.open_with {
        let name = program.file_stem().unwrap_or_default().to_string_lossy();
        add(
            t!("menu.open_with", name = name),
            &program.to_string_lossy(),
        );
    }
    rows
}

/// What an imported file would have Arke run, and "Add these commands".
fn offered_programs(programs: &Programs, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let title = t!("owncmd.import_title").into_owned();
    div()
        .id("backup-commands")
        .debug_selector(|| "backup-commands".to_owned())
        .a11y_live(gpui::Role::Status, title.clone())
        .px(theme::s_12())
        .py(theme::s_12())
        .flex()
        .flex_col()
        .gap(theme::s_8())
        .rounded(theme::r_8())
        .bg(theme::wash())
        .child(div().text_size(theme::fs_12()).child(title))
        .children(program_rows(programs).into_iter().map(|(name, line)| {
            div()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .child(readable(name))
                .child(row_desc(line.into()))
        }))
        .child(div().flex().justify_end().child(button(
            "backup-add-commands",
            t!("owncmd.import_add"),
            false,
            cx.listener(|this, _: &ClickEvent, _, cx| this.add_imported_programs(cx)),
        )))
        .into_any_element()
}

fn section(title: Cow<'static, str>, desc: Cow<'static, str>, control: AnyElement) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(theme::s_12())
        .child(div().flex_1().min_w_0().child(section_text(title, desc)))
        .child(div().flex_none().child(control))
        .into_any_element()
}

fn section_text(title: Cow<'static, str>, desc: Cow<'static, str>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(theme::s_2())
        .child(
            div()
                .text_size(theme::fs_14())
                .child(readable(title.into_owned())),
        )
        .child(row_desc(desc))
        .into_any_element()
}

fn button(
    id: &'static str,
    label: Cow<'static, str>,
    primary: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    use crate::components::{Button, ButtonVariant};
    Button::new(id, label)
        .variant(if primary {
            ButtonVariant::Primary
        } else {
            ButtonVariant::Standard
        })
        .key_stop()
        .on_click(on_click)
        .into_any_element()
}

/// Result line: what happened, plus follow-up actions (reveal, undo).
fn note_line(note: &BackupNote, cx: &mut Context<SettingsPanel>) -> AnyElement {
    // A failure interrupts the screen reader; the rest wait their turn.
    let role = if matches!(note, BackupNote::Failed(_)) {
        gpui::Role::Alert
    } else {
        gpui::Role::Status
    };
    let (icon, color, text, action): (Icon, gpui::Rgba, String, Option<AnyElement>) = match note {
        BackupNote::Exported(path) => {
            let path = path.clone();
            (
                Icon::Check,
                theme::signal(),
                t!("backup.exported", path = path.display().to_string()).into_owned(),
                Some(button(
                    "backup-reveal",
                    t!("backup.reveal"),
                    false,
                    cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::Reveal(path.clone()));
                    }),
                )),
            )
        }
        BackupNote::Imported { name, .. } => (
            Icon::Check,
            theme::signal(),
            t!("backup.imported", name = name).into_owned(),
            Some(button(
                "backup-undo",
                t!("backup.undo"),
                false,
                cx.listener(|this, _: &ClickEvent, _, cx| this.undo_import(cx)),
            )),
        ),
        BackupNote::Undone => (
            Icon::Restore,
            theme::text_muted(),
            t!("backup.undone").into_owned(),
            None,
        ),
        BackupNote::Failed(why) => (Icon::Close, theme::danger(), why.clone(), None),
    };
    let text = SharedString::from(text);
    div()
        .id("backup-note")
        // Read out as it appears: a screen reader hears how the export or import went.
        .a11y_live(role, text.clone())
        .px(theme::s_12())
        .py(theme::s_8())
        .flex()
        .items_center()
        .gap(theme::s_8())
        .rounded(theme::r_8())
        .bg(theme::wash())
        .child(
            svg()
                .path(icon.path())
                .flex_none()
                .size(theme::icon_sm())
                .text_color(color),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(theme::fs_12())
                .child(text),
        )
        .children(action)
        .min_h(crate::theme::scaled_px(36.))
        .into_any_element()
}

#[cfg(all(target_os = "macos", test))]
mod tests {
    use super::*;
    use crate::settings::Density;
    use crate::shell::Place;

    fn place(kind: PlaceKind, path: PathBuf) -> Place {
        Place {
            label: "place".to_owned(),
            path,
            kind,
        }
    }

    #[test]
    fn export_initial_directory_prefers_downloads_and_falls_back_to_profile() {
        let root = tempfile::tempdir().unwrap();
        let explicit_downloads = root.path().join("explicit-downloads");
        let profile = root.path().join("home");
        let profile_downloads = profile.join("Downloads");
        std::fs::create_dir(&explicit_downloads).unwrap();
        std::fs::create_dir_all(&profile_downloads).unwrap();

        let both = [
            place(PlaceKind::Folder(KnownFolder::Profile), profile.clone()),
            place(
                PlaceKind::Folder(KnownFolder::Downloads),
                explicit_downloads.clone(),
            ),
        ];
        assert_eq!(
            export_initial_directory(&both, None, Path::is_dir),
            Some(explicit_downloads)
        );

        let profile_only = [place(
            PlaceKind::Folder(KnownFolder::Profile),
            profile.clone(),
        )];
        assert_eq!(
            export_initial_directory(&profile_only, None, Path::is_dir),
            Some(profile_downloads.clone())
        );

        // When Downloads is not a directory, fall back to the profile folder.
        std::fs::remove_dir(&profile_downloads).unwrap();
        std::fs::write(&profile_downloads, b"not a directory").unwrap();
        assert_eq!(
            export_initial_directory(&profile_only, None, Path::is_dir),
            Some(profile)
        );

        // Without places, fall back to the resolved home directory's Downloads folder.
        let fallback_home = root.path().join("fallback-home");
        let fallback_downloads = fallback_home.join("Downloads");
        std::fs::create_dir_all(&fallback_downloads).unwrap();
        assert_eq!(
            export_initial_directory(&[], Some(&fallback_home), Path::is_dir),
            Some(fallback_downloads)
        );

        let missing = root.path().join("missing-home");
        assert_eq!(
            export_initial_directory(&[], Some(&missing), Path::is_dir),
            None
        );
    }

    #[test]
    fn write_settings_export_writes_atomically_and_reports_errors_without_leftover_temps() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Arke settings.json");
        let mut settings = Settings {
            density: Density::Compact,
            show_hidden: true,
            taskbar_pins_id: Some("machine-specific".to_owned()),
            ..Settings::default()
        };

        let written = write_settings_export(&settings, target.clone()).unwrap();
        assert_eq!(written, target);
        let parsed = crate::settings::parse_export(&std::fs::read(&target).unwrap()).unwrap();
        assert_eq!(parsed.density, Density::Compact);
        assert!(parsed.show_hidden);
        assert!(
            parsed.taskbar_pins_id.is_none(),
            "per-machine state is stripped"
        );

        // Replacing an existing file updates its contents and leaves no temp files behind.
        settings.density = Density::Comfortable;
        write_settings_export(&settings, target.clone()).unwrap();
        let replaced = crate::settings::parse_export(&std::fs::read(&target).unwrap()).unwrap();
        assert_eq!(replaced.density, Density::Comfortable);

        // Failing to rename over a directory reports BackupError::Write and cleans up its temp file.
        let subdir = dir.path().join("existing-dir");
        std::fs::create_dir(&subdir).unwrap();
        let dir_err = write_settings_export(&settings, subdir.clone()).unwrap_err();
        assert!(matches!(dir_err, BackupError::Write { path, .. } if path == subdir));

        // Missing parent directory reports BackupError::Write.
        let missing = dir.path().join("no-such-parent").join("backup.json");
        let missing_err = write_settings_export(&settings, missing.clone()).unwrap_err();
        assert!(matches!(missing_err, BackupError::Write { path, .. } if path == missing));

        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            entries
                .iter()
                .all(|name| !name.starts_with(".arkex-export-")),
            "unexpected temp files left behind: {entries:?}"
        );
    }
}
