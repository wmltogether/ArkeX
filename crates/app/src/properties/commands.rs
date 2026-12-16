//! What the window does when asked: renaming, the attribute check boxes, the quick actions,
//! the checksum and closing.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use arke_core::EntryKind;
use arke_core::takeover::Target;
use gpui::{App, Context, Window};

use super::hash::hash_file;
use super::{
    ApplicationRequest, CloseProperties, Counting, HashState, Msg, PosixPermState, Properties,
    RenameOutcome, Tri, is_drive_root,
};
use crate::explorer::{Explorer, spawn_thread};
use crate::platform::application::{self, ApplicationAction, ApplicationSelection};
use crate::settings::SettingsStore;
use crate::shell::{FileOp, OpOutcome, ShellError};

impl Properties {
    // ───────────────────────────── Name ─────────────────────────────

    pub(super) fn revert_name(&mut self, cx: &mut Context<Self>) {
        let name = self.name.clone();
        self.name_input
            .update(cx, |input, cx| input.set_text(name, cx));
        self.name_error = None;
        cx.notify();
    }

    /// Renames to what is typed, if that is a change.
    pub(super) fn commit_name(&mut self, cx: &mut Context<Self>) {
        if self.is_drive()
            || self.renaming
            || self.is_saving_permissions()
            || self.app_request.is_some()
        {
            return;
        }
        let Some(row) = self
            .single()
            .filter(|r| r.path.parent().is_some() && !is_drive_root(&r.path))
        else {
            return;
        };
        let typed = self.name_input.read(cx).text().trim().to_owned();
        if typed.is_empty() || typed == self.name {
            return;
        }
        if let Some(problem) = crate::explorer::commit_problem(row.path.parent(), &typed) {
            self.name_error = Some(problem.to_string());
            cx.notify();
            return;
        }
        let from = row.path.clone();
        let to = from.with_file_name(&typed);
        let op = FileOp::Rename {
            path: from,
            new_name: typed,
        };
        self.renaming = true;
        self.rename_generation += 1;
        let generation = self.rename_generation;
        self.name_error = None;
        let shell = Arc::clone(&self.services.shell);
        let tx = self.tx.clone();
        spawn_thread("properties-rename", move || {
            let (result, undo) = shell.file_op_undoable(&op, None);
            let result = match result {
                Ok(OpOutcome::Done) => Ok(RenameOutcome::Done(undo)),
                // Cancelled in Windows' own dialog (a name that is taken, say): nothing changed.
                Ok(OpOutcome::Cancelled) => Ok(RenameOutcome::Cancelled),
                Err(err) => Err(err.to_string()),
            };
            let _ = tx.send(Msg::Renamed {
                generation,
                op,
                to,
                result,
            });
        });
        cx.notify();
    }

    // ───────────────────────────── Attributes ─────────────────────────────

    pub(crate) fn attribute(&self, bit: u32) -> Tri {
        let Some(loaded) = self.loaded.as_ref() else {
            return Tri::Off;
        };
        let have = loaded
            .rows
            .iter()
            .filter(|r| r.entry.attributes & bit != 0)
            .count();
        match have {
            0 => Tri::Off,
            n if n == loaded.rows.len() => Tri::On,
            _ => Tri::Mixed,
        }
    }

    /// A click on a check box: on for all unless it is on for all already. With "apply to items
    /// inside" on, folders pass it on to everything in them.
    pub(super) fn toggle_attribute(&mut self, bit: u32, cx: &mut Context<Self>) {
        let on = self.attribute(bit) != Tri::On;
        let recursive = self.recursive;
        let Some(loaded) = self.loaded.as_mut() else {
            return;
        };
        let before: Vec<u32> = loaded.rows.iter().map(|r| r.entry.attributes).collect();
        let roots: Vec<(PathBuf, bool)> = loaded
            .rows
            .iter()
            .map(|r| (r.path.clone(), r.entry.is_dir_like()))
            .collect();
        for row in &mut loaded.rows {
            if on {
                row.entry.attributes |= bit;
            } else {
                row.entry.attributes &= !bit;
            }
        }
        self.attr_error = None;
        let (set, clear) = if on { (bit, 0) } else { (0, bit) };
        let shell = Arc::clone(&self.services.shell);
        let fs = Arc::clone(&self.services.fs);
        let tx = self.tx.clone();
        spawn_thread("properties-attributes", move || {
            let mut paths: Vec<PathBuf> = roots.iter().map(|(p, _)| p.clone()).collect();
            if recursive {
                for (path, is_dir) in &roots {
                    if *is_dir {
                        paths.extend(descendants(&*fs, path));
                    }
                }
            }
            let result = shell
                .set_attributes(&paths, set, clear)
                .map_err(|e| e.to_string());
            let _ = tx.send(Msg::Attribute { before, result });
        });
        cx.notify();
    }

    // ───────────────────────────── POSIX permissions ─────────────────────────────

    pub(super) fn stage_posix_bits(&mut self, mask: u16, bits: u16, cx: &mut Context<Self>) {
        if self.renaming {
            return;
        }
        if let PosixPermState::Editable {
            draft,
            saving: false,
            ..
        } = &mut self.posix_perms
        {
            *draft = (*draft & !mask) | (bits & mask);
            self.perm_error = None;
            cx.notify();
        }
    }

    /// Reverts staged POSIX permission edits back to the last verified on-disk mode.
    pub(super) fn reset_posix_permissions(&mut self, cx: &mut Context<Self>) {
        if self.renaming {
            return;
        }
        if let PosixPermState::Editable {
            saved,
            draft,
            saving: false,
        } = &mut self.posix_perms
        {
            *draft = saved.mode;
            self.perm_error = None;
            cx.notify();
        }
    }

    /// Commits staged ordinary `0o777` permission bits through `Shell` on a background thread and
    /// refreshes actual state from disk on completion or error.
    pub(super) fn apply_posix_permissions(&mut self, cx: &mut Context<Self>) {
        if self.renaming {
            return;
        }
        let Some(path) = self.single().map(|r| r.path.clone()) else {
            return;
        };
        let (expected, mode) = match &mut self.posix_perms {
            PosixPermState::Editable {
                saved,
                draft,
                saving,
            } if !*saving && *draft != saved.mode => {
                *saving = true;
                (*saved, *draft)
            }
            _ => return,
        };
        self.perm_error = None;
        self.perm_generation += 1;
        let generation = self.perm_generation;
        let shell = Arc::clone(&self.services.shell);
        let tx = self.tx.clone();
        spawn_thread("properties-permissions", move || {
            let msg = match shell.set_posix_permissions(&path, expected, mode) {
                Ok(fresh) => Msg::PosixPermissions {
                    generation,
                    target: path,
                    result: Ok(fresh),
                    refreshed: None,
                },
                Err(err) => {
                    let refreshed = match shell.read_posix_permissions(&path) {
                        Ok(fresh)
                            if fresh.dev == expected.dev
                                && fresh.ino == expected.ino
                                && fresh.is_dir == expected.is_dir =>
                        {
                            Ok(fresh)
                        }
                        Ok(_) => Err(ShellError::PosixTargetChanged.to_string()),
                        Err(read_err) => Err(read_err.to_string()),
                    };
                    Msg::PosixPermissions {
                        generation,
                        target: path,
                        result: Err(err.to_string()),
                        refreshed: Some(refreshed),
                    }
                }
            };
            let _ = tx.send(msg);
        });
        cx.notify();
    }

    // ───────────────────────────── Actions ─────────────────────────────

    pub(super) fn stop_counting(&mut self, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.counting = Counting::Stopped;
        cx.notify();
    }

    pub(super) fn change_app(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.start_application_dialog(ApplicationAction::Open, window, cx);
    }

    pub(super) fn change_default_app(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.start_application_dialog(ApplicationAction::SetDefault, window, cx);
    }

    fn start_application_dialog(
        &mut self,
        action: ApplicationAction,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.app_request.is_some() || self.renaming || self.is_saving_permissions() {
            return;
        }
        let capabilities = self.services.shell.properties_capabilities();
        let supported = match action {
            ApplicationAction::Open => capabilities.choose_app,
            ApplicationAction::SetDefault => capabilities.change_default_app,
        };
        let Some(row) = self
            .single()
            .filter(|r| supported && !r.entry.is_dir_like())
        else {
            return;
        };
        let path = row.path.clone();
        self.app_generation += 1;
        let generation = self.app_generation;
        self.app_request = Some(ApplicationRequest {
            generation,
            target: path.clone(),
            #[cfg(target_os = "macos")]
            action,
        });
        self.app_error = None;
        let shell = Arc::clone(&self.services.shell);
        let owner = window.window_handle();
        let title = rust_i18n::t!("openwith.pick_title").into_owned();
        cx.spawn(async move |this, cx| {
            let selection =
                application::select_application(shell, path, action, title, owner, cx).await;
            let selection = if owner.update(cx, |_, _, _| ()).is_ok() {
                selection
            } else {
                Ok(ApplicationSelection::Cancelled)
            };
            let _ = this.update(cx, |this, cx| {
                this.accept_application_selection(generation, selection, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn accept_application_selection(
        &mut self,
        generation: u64,
        selection: Result<ApplicationSelection, ShellError>,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self
            .app_request
            .as_ref()
            .filter(|r| r.generation == generation)
        else {
            return;
        };
        if self.single().is_none_or(|row| row.path != request.target) {
            self.app_request = None;
            cx.notify();
            return;
        }
        match selection {
            Ok(ApplicationSelection::Cancelled) => {
                self.app_request = None;
            }
            Err(error) => {
                self.app_error = Some(error.to_string());
                self.app_request = None;
            }
            #[cfg(not(target_os = "macos"))]
            Ok(ApplicationSelection::Completed(app)) => {
                let target = request.target.clone();
                self.finish_application_request(generation, &target, Ok(app));
            }
            #[cfg(target_os = "macos")]
            Ok(ApplicationSelection::Picked(app)) => {
                let action = request.action;
                let target = request.target.clone();
                let shell = Arc::clone(&self.services.shell);
                let tx = self.tx.clone();
                spawn_thread("properties-application", move || {
                    let result = match action {
                        ApplicationAction::Open => {
                            shell.run_with_files(&app, std::slice::from_ref(&target))
                        }
                        ApplicationAction::SetDefault => {
                            shell.set_default_application(&target, &app)
                        }
                    }
                    .map(|()| shell.default_app(&target))
                    .map_err(|e| e.to_string());
                    let _ = tx.send(Msg::App {
                        generation,
                        target,
                        result,
                    });
                });
            }
        }
        cx.notify();
    }

    pub(super) fn finish_application_request(
        &mut self,
        generation: u64,
        target: &Path,
        result: Result<Option<String>, String>,
    ) {
        if self
            .app_request
            .as_ref()
            .is_none_or(|r| r.generation != generation || r.target != target)
        {
            return;
        }
        self.app_request = None;
        if self.single().is_none_or(|r| r.path != target) {
            return;
        }
        match result {
            Ok(app) => {
                self.app_error = None;
                if let Some(loaded) = self.loaded.as_mut() {
                    loaded.app = app;
                }
            }
            Err(error) => self.app_error = Some(error),
        }
    }

    pub(super) fn windows_properties(&self, window: &Window) {
        let paths: Vec<PathBuf> = self.targets.iter().map(|(p, _)| p.clone()).collect();
        let shell = Arc::clone(&self.services.shell);
        let tx = self.tx.clone();
        let owner = Explorer::owner_from(window);
        spawn_thread("properties-native", move || {
            let result = shell
                .show_properties(&paths, owner)
                .map_err(|e| e.to_string());
            let _ = tx.send(Msg::Native(result));
        });
    }

    /// Shows `path` in Arke: its folder in the window used last, with the item selected.
    pub(crate) fn reveal(path: &Path, cx: &mut Context<Self>) {
        let (folder, select) = match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => (
                parent.to_path_buf(),
                vec![Arc::<str>::from(name.to_string_lossy().as_ref())],
            ),
            _ => (path.to_path_buf(), Vec::new()),
        };
        cx.defer(move |cx| show_in_arke(folder, select, false, cx));
    }

    /// "Open": a file with its program, a folder or drive in Arke.
    pub(crate) fn open_item(&self, cx: &mut Context<Self>) {
        let Some(row) = self.single() else {
            return;
        };
        let path = row.path.clone();
        if row.entry.is_dir_like() {
            cx.defer(move |cx| show_in_arke(path, Vec::new(), false, cx));
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let tx = self.tx.clone();
        spawn_thread("properties-open", move || {
            let result = shell.open(&path, None).map_err(|e| e.to_string());
            let _ = tx.send(Msg::Action(result));
        });
    }

    /// "Open in new tab": the folder, in a tab of the window used last.
    pub(crate) fn open_in_new_tab(&self, cx: &mut Context<Self>) {
        if let Some(row) = self.single() {
            let path = row.path.clone();
            cx.defer(move |cx| show_in_arke(path, Vec::new(), true, cx));
        }
    }

    /// Copies path text using the same format as the file menu.
    pub(crate) fn copy_path(&self, cx: &gpui::App) {
        let style = crate::settings::SettingsStore::try_global(cx)
            .map_or_default(|s| s.read(cx).settings.copy_path_style);
        let text = style.format_paths(self.targets.iter().map(|(p, _)| p.as_path()));
        self.copy_text(text);
    }

    pub(super) fn copy_text(&self, text: String) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.tx.clone();
        spawn_thread("properties-copy", move || {
            let result = shell.set_clipboard_text(&text).map_err(|e| e.to_string());
            let _ = tx.send(Msg::Action(result));
        });
    }

    /// Pins the folder (or drive) to the favorites, or takes it off them.
    pub(crate) fn toggle_favorite(&self, cx: &mut Context<Self>) {
        let (Some(row), Some(loaded)) = (self.single(), self.loaded.as_ref()) else {
            return;
        };
        let path = row.path.clone();
        let places = loaded.places.clone();
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| {
                    s.toggle_pin(&path, &places);
                },
                cx,
            );
        });
    }

    pub(super) fn is_favorite(&self, cx: &mut App) -> bool {
        let (Some(row), Some(loaded)) = (self.single(), self.loaded.as_ref()) else {
            return false;
        };
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .is_pinned(&row.path, &loaded.places)
    }

    /// Removes the internet mark.
    pub(crate) fn unblock(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.single() else {
            return;
        };
        let path = row.path.clone();
        let shell = Arc::clone(&self.services.shell);
        let tx = self.tx.clone();
        self.unblock_error = None;
        spawn_thread("properties-unblock", move || {
            let result = shell.unblock(&path).map_err(|e| e.to_string());
            let _ = tx.send(Msg::Unblocked(result));
        });
        cx.notify();
    }

    /// Starts the SHA-256 of the file. Reads it in pieces, so it can be cancelled.
    pub(crate) fn start_hash(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self
            .single()
            .filter(|r| !r.entry.is_dir_like() && !r.entry.is_cloud_placeholder())
        else {
            return;
        };
        if matches!(self.hash, HashState::Running(_)) {
            return;
        }
        let path = row.path.clone();
        let total = row.entry.size;
        let fs = Arc::clone(&self.services.fs);
        let tx = self.tx.clone();
        self.hash_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.hash_cancel = Arc::clone(&cancel);
        self.hash = HashState::Running(0);
        spawn_thread("properties-hash", move || {
            let state = match hash_file(&*fs, &path, total, &cancel, &mut |percent| {
                let _ = tx.send(Msg::Hash(HashState::Running(percent)));
            }) {
                Ok(Some(hex)) => HashState::Done(hex),
                // Cancelled: the window already knows.
                Ok(None) => return,
                Err(err) => HashState::Failed(err.to_string()),
            };
            let _ = tx.send(Msg::Hash(state));
        });
        cx.notify();
    }

    pub(crate) fn cancel_hash(&mut self, cx: &mut Context<Self>) {
        self.hash_cancel.store(true, Ordering::Relaxed);
        if matches!(self.hash, HashState::Running(_)) {
            self.hash = HashState::Idle;
        }
        cx.notify();
    }

    pub(super) fn close(
        &mut self,
        _: &CloseProperties,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.close_window(window);
    }

    /// Closes the window; a folder still being counted stops with it.
    pub(super) fn close_window(&self, window: &mut Window) {
        if self.disk.blocks_close() {
            return;
        }
        self.cancel.store(true, Ordering::Relaxed);
        self.hash_cancel.store(true, Ordering::Relaxed);
        window.remove_window();
    }
}

/// Brings Arke's window used last to the front on `folder`, with `select` selected; `new_tab`
/// opens it in a tab of its own.
fn show_in_arke(folder: PathBuf, select: Vec<Arc<str>>, new_tab: bool, cx: &mut App) {
    let last = cx
        .try_global::<crate::workspace::LastActiveWindow>()
        .and_then(|l| l.0)
        .and_then(|w| w.downcast::<crate::workspace::Workspace>());
    let window = last.or_else(|| {
        cx.windows()
            .into_iter()
            .rev()
            .find_map(|w| w.downcast::<crate::workspace::Workspace>())
    });
    let Some(window) = window else {
        return;
    };
    let _ = window.update(cx, |workspace, window, cx| {
        if new_tab {
            workspace.open_tab(folder, usize::MAX, true, window, cx);
        } else {
            workspace.open_external(Target::Folder(folder), select, window, cx);
        }
        window.activate_window();
    });
}

/// Every file and folder below `root`, links not followed. Background thread.
fn descendants(fs: &dyn arke_core::Fs, root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs.read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = dir.join(&*entry.name);
            match entry.kind {
                EntryKind::Dir => {
                    stack.push(path.clone());
                    found.push(path);
                }
                EntryKind::File => found.push(path),
                EntryKind::Link { .. } => {}
            }
        }
    }
    found
}
