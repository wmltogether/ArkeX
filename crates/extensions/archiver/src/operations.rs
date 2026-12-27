// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Archive commands use the shared tree, extraction and transactional ZIP-change engine.

use super::{ArchiverSession, ExportJob, JobOutcome, ROOT_ID, decode_name, unique_folder};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use arke_core::archive::{
    self, ArchiveError, ArchiveStamp, Clash, ExtractOptions, ExtractProgress, NodeId, ZipChange,
};
use arke_extension_api::{
    ContextMenuAction, ContextMenuItem, ContextMenuView, ExtensionError, ExtensionSession,
    HostAction, HostReply, HostRequest, ImagePreview, MutationReport, PromptChoice, PromptInput,
    PromptView, UiCommand, WindowView,
};
#[cfg(test)]
mod tests;

#[derive(Clone)]
pub(super) enum Pending {
    Reload,
    Select(Vec<u64>),
    Extract {
        items: Vec<u64>,
        destination: PathBuf,
        all: bool,
    },
    Open(Vec<u64>, bool),
    Copy(Vec<u64>, bool),
    Change {
        changes: Vec<ZipChange>,
        stamp: ArchiveStamp,
    },
    Undo {
        changes: Vec<ZipChange>,
        stamp: ArchiveStamp,
    },
    Import {
        inputs: Vec<PathBuf>,
        container: Option<u64>,
        clash: Clash,
    },
    Edit {
        action: String,
        items: Vec<u64>,
    },
}

fn prompt_id(kind: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("{kind}:{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

impl ArchiverSession {
    pub(super) fn archive_error(&mut self, error: ArchiveError, retry: Pending) -> ExtensionError {
        if matches!(error, ArchiveError::Encrypted | ArchiveError::WrongPassword) {
            let wrong = self.password.take().is_some();
            self.pending = Some(retry);
            self.prompt = Some(self.input_prompt(
                "password",
                "preview.password_title",
                if wrong {
                    "preview.password_wrong"
                } else {
                    "preview.password_message"
                },
                "",
                true,
            ));
        }
        ExtensionError::new(error.to_string())
    }

    fn input_prompt(
        &self,
        id: &str,
        title: &str,
        message: &str,
        value: &str,
        secret: bool,
    ) -> PromptView {
        PromptView {
            id: prompt_id(id),
            title: self.text(title),
            message: self.text(message),
            input: Some(PromptInput {
                value: value.into(),
                placeholder: String::new(),
                secret,
            }),
            choices: vec![PromptChoice {
                value: "confirm".into(),
                label: self.text("preview.confirm"),
                destructive: false,
            }],
            cancel: self.text("preview.cancel"),
        }
    }

    fn choice_prompt(&self, id: &str, message: &str, choices: &[(&str, &str, bool)]) -> PromptView {
        PromptView {
            id: prompt_id(id),
            title: self
                .target
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            message: self.text(message),
            input: None,
            choices: choices
                .iter()
                .map(|(value, label, destructive)| PromptChoice {
                    value: (*value).into(),
                    label: self.text(label),
                    destructive: *destructive,
                })
                .collect(),
            cancel: self.text("preview.cancel"),
        }
    }

    fn ask_edit(&mut self, action: &str) {
        let items = self.selection.clone();
        let initial = if action == "rename" {
            items
                .first()
                .and_then(|id| self.node(*id))
                .map_or("", |node| node.name.as_str())
        } else {
            ""
        };
        let prompt = if action == "delete" {
            self.choice_prompt(
                "edit",
                "preview.delete_message",
                &[("confirm", "preview.delete", true)],
            )
        } else {
            let key = match action {
                "rename" => "preview.rename",
                "move" => "preview.move",
                "new_folder" => "preview.new_folder",
                _ => "preview.new_file",
            };
            self.input_prompt(
                "edit",
                key,
                if action == "move" {
                    "preview.move_message"
                } else {
                    "preview.name_message"
                },
                initial,
                false,
            )
        };
        self.pending = Some(Pending::Edit {
            action: action.into(),
            items,
        });
        self.prompt = Some(prompt);
    }

    fn selected_ids(&self) -> Vec<u64> {
        if self.selection.is_empty() {
            self.context_item.into_iter().collect()
        } else {
            self.selection.clone()
        }
    }

    pub(super) fn run_pending(&mut self, pending: Pending) {
        if self.job.is_some() {
            self.notice = Some(self.text("preview.busy"));
            return;
        }
        let result = match pending.clone() {
            Pending::Reload => self.reload(),
            Pending::Select(items) => {
                self.select_many(items);
                Ok(())
            }
            Pending::Extract {
                items,
                destination,
                all,
            } => self.start_take(items, destination, all, None),
            Pending::Open(items, cut) => self.start_materialize(items, true, cut),
            Pending::Copy(items, cut) => self.start_materialize(items, false, cut),
            Pending::Change { changes, stamp } | Pending::Undo { changes, stamp } => {
                self.start_change(changes, stamp, pending)
            }
            Pending::Import {
                inputs,
                container,
                clash,
            } => self.import_items(&inputs, container, clash).map(|_| ()),
            Pending::Edit { .. } => Ok(()),
        };
        if let Err(error) = result {
            self.notice = Some(error.message);
        }
    }

    fn queue_request(&mut self, action: HostAction) {
        self.next_request += 1;
        self.request = Some(HostRequest {
            id: self.next_request,
            action,
        });
    }

    pub(super) fn handle_command(&mut self, command: UiCommand) {
        if self.request.is_some() && !matches!(command, UiCommand::HostResult { .. }) {
            return;
        }
        if self.prompt.is_some()
            && !matches!(
                command,
                UiCommand::Prompt { .. } | UiCommand::HostResult { .. } | UiCommand::Cancel
            )
        {
            return;
        }
        match command {
            UiCommand::Prompt { id, answer, input } => self.answer_prompt(&id, answer, input),
            UiCommand::HostResult { id, result } => self.host_result(id, result),
            UiCommand::SelectMany { control, items } if control == "files" => {
                self.select_many(items);
            }
            UiCommand::Select { control, item } => {
                if control == "folders" && self.node(item).is_some_and(|node| node.is_dir) {
                    self.current_folder = item;
                    self.selection.clear();
                    self.selected_row = None;
                    self.search.clear();
                    self.image = ImagePreview::Empty;
                } else if control == "files" {
                    self.select(item);
                }
            }
            UiCommand::Activate { control, item } if control == "files" => {
                self.open_row(item);
            }
            UiCommand::Input { input, value, .. } if input == "names" => {
                self.search = value;
            }
            UiCommand::Choice { menu_id, value } if menu_id == "code_pages" => {
                self.code_page = value.filter(|id| id != "auto");
                self.run_pending(Pending::Reload);
            }
            UiCommand::Export { id, destination } => {
                let result = if id == "extract" {
                    self.start_extract_job(&destination)
                } else {
                    self.start_context_extract_job(&destination)
                };
                if let Err(error) = result {
                    self.notice = Some(error.message);
                }
            }
            UiCommand::Context { control, item } => {
                if control == "folders" && self.node(item).is_some_and(|node| node.is_dir) {
                    self.current_folder = item;
                    self.selection.clear();
                    self.selected_row = None;
                    self.context_item = Some(item);
                    self.image = ImagePreview::Empty;
                } else if control == "files" && self.node(item).is_some() {
                    if !self.selection.contains(&item) {
                        self.select(item);
                    }
                    self.context_item = Some(item);
                }
            }
            UiCommand::Cancel => {
                self.cancel();
                self.prompt = None;
                self.pending = None;
            }
            UiCommand::Toolbar { id }
            | UiCommand::Shortcut { id }
            | UiCommand::ContextAction { id } => self.action(&id),
            _ => {}
        }
    }

    fn action(&mut self, id: &str) {
        match id {
            "refresh" => self.run_pending(Pending::Reload),
            "open" => {
                if let Some(id) = self.selected_ids().first().copied() {
                    self.open_row(id);
                }
            }
            "copy" | "cut" => self.run_pending(Pending::Copy(self.selected_ids(), id == "cut")),
            "paste" => self.queue_request(HostAction::ReadClipboard),
            "select_all" => {
                self.selection = self.visible_nodes().iter().map(|node| node.id).collect();
                self.selected_row = self.selection.last().copied();
            }
            "rename" | "delete" | "move" | "new_folder" | "new_file" => self.ask_edit(id),
            "undo" => {
                if let (Some(stamp), Some(changes)) = (self.undo_stamp, self.undo.last().cloned()) {
                    self.run_pending(Pending::Undo { changes, stamp });
                }
            }
            "extract_selected_here" => {
                if let Some(parent) = self.target.parent().map(Path::to_path_buf)
                    && let Err(error) = self.start_context_extract_job(&parent)
                {
                    self.notice = Some(error.message);
                }
            }
            _ => {}
        }
    }

    fn answer_prompt(&mut self, id: &str, answer: Option<String>, input: Option<String>) {
        if self.prompt.as_ref().is_none_or(|prompt| prompt.id != id) {
            return;
        }
        self.prompt = None;
        let Some(answer) = answer else {
            self.pending = None;
            return;
        };
        let Some(pending) = self.pending.take() else {
            return;
        };
        let kind = id.split(':').next().unwrap_or_default();
        if kind == "password" {
            self.password = input.filter(|value| !value.is_empty());
            if self.password.is_none() {
                self.archive_error(ArchiveError::Encrypted, pending);
                return;
            }
            self.run_pending(pending);
        } else if kind == "external_cut" {
            self.run_pending(pending);
        } else if kind == "conflict" {
            if let Pending::Import {
                inputs, container, ..
            } = pending
            {
                self.run_pending(Pending::Import {
                    inputs,
                    container,
                    clash: if answer == "replace" {
                        Clash::Replace
                    } else {
                        Clash::Skip
                    },
                });
            }
        } else if let Pending::Edit { action, items } = pending {
            match self.edit_changes(&action, &items, input.unwrap_or_default()) {
                Ok(changes) => {
                    if let Some(tree) = &self.tree {
                        self.run_pending(Pending::Change {
                            changes,
                            stamp: tree.stamp(),
                        });
                    }
                }
                Err(error) => self.notice = Some(error.message),
            }
        }
    }

    fn edit_changes(
        &self,
        action: &str,
        items: &[u64],
        value: String,
    ) -> Result<Vec<ZipChange>, ExtensionError> {
        let paths: Vec<_> = self
            .normalized_items(items)
            .into_iter()
            .filter_map(|id| self.node(id))
            .filter(|node| node.id != ROOT_ID)
            .map(|node| node.path.clone())
            .collect();
        if action == "delete" {
            return Ok(paths
                .into_iter()
                .map(|path| ZipChange::Delete { path })
                .collect());
        }
        let value = value.trim();
        if action == "move" {
            let folder = value.trim_matches('/');
            if !folder.is_empty()
                && self
                    .tree
                    .as_ref()
                    .and_then(|tree| tree.find(folder))
                    .is_none_or(|id| !self.tree.as_ref().is_some_and(|tree| tree.node(id).is_dir))
            {
                return Err(ExtensionError::new(
                    self.text("preview.target_folder_missing"),
                ));
            }
            return Ok(paths
                .into_iter()
                .map(|from| {
                    let leaf = from.rsplit('/').next().unwrap_or(&from);
                    let to = if folder.is_empty() {
                        leaf.to_owned()
                    } else {
                        format!("{folder}/{leaf}")
                    };
                    ZipChange::Move {
                        from,
                        to,
                        clash: Clash::Fail,
                    }
                })
                .collect());
        }
        arke_core::path::validate_file_name(value)
            .map_err(|error| ExtensionError::new(error.to_string()))?;
        if action == "rename" {
            let Some(from) = paths.first() else {
                return Err(ExtensionError::new(self.text("preview.no_selection")));
            };
            let to = from.rsplit_once('/').map_or_else(
                || value.to_owned(),
                |(parent, _)| format!("{parent}/{value}"),
            );
            return Ok(vec![ZipChange::Move {
                from: from.clone(),
                to,
                clash: Clash::Fail,
            }]);
        }
        let prefix = self.current_path();
        let path = if prefix.is_empty() {
            value.to_owned()
        } else {
            format!("{prefix}/{value}")
        };
        if action == "new_folder" {
            return Ok(vec![ZipChange::NewFolder { path }]);
        }
        let dir = self.new_cache_dir()?;
        let file = dir.join(value);
        std::fs::File::create(&file).map_err(|error| ExtensionError::new(error.to_string()))?;
        Ok(vec![ZipChange::Add {
            from: file,
            to: path,
            clash: Clash::Fail,
        }])
    }

    fn host_result(&mut self, id: u64, result: Result<HostReply, String>) {
        if self.request.as_ref().is_none_or(|request| request.id != id) {
            return;
        }
        let action = self.request.take().map(|request| request.action);
        match result {
            Err(error) => {
                self.notice = Some(error);
                self.cut_selection = None;
            }
            Ok(HostReply::Opened) => {}
            Ok(HostReply::Copied(sequence)) => {
                if let Some((_, stamp, paths)) = self.cut_selection.take() {
                    self.cut_selection = Some((sequence, stamp, paths));
                    self.notice = Some(self.text("preview.cut_ready"));
                } else {
                    let count = match action {
                        Some(HostAction::Copy(paths)) => paths.len(),
                        _ => 0,
                    };
                    self.notice = Some(arkex_plugin_archiver_metadata::text_with(
                        &self.locale,
                        "preview.clipboard_copied",
                        &[("count", count.to_string())],
                    ));
                }
            }
            Ok(HostReply::Clipboard {
                paths,
                cut,
                sequence,
            }) => {
                if paths.is_empty() {
                    self.notice = Some(self.text("preview.clipboard_empty"));
                    return;
                }
                // A same-window cut is one atomic move in the archive, never a delete after an
                // unverified external paste. External cut resources are imported as copies.
                if let Some((own_sequence, stamp, originals)) = &self.cut_selection
                    && *own_sequence == sequence
                {
                    let prefix = self.current_path().to_owned();
                    let changes = originals
                        .iter()
                        .map(|from| {
                            let leaf = from.rsplit('/').next().unwrap_or(from);
                            let to = if prefix.is_empty() {
                                leaf.to_owned()
                            } else {
                                format!("{prefix}/{leaf}")
                            };
                            ZipChange::Move {
                                from: from.clone(),
                                to,
                                clash: Clash::Fail,
                            }
                        })
                        .collect();
                    self.run_pending(Pending::Change {
                        changes,
                        stamp: *stamp,
                    });
                    return;
                }
                let pending = Pending::Import {
                    inputs: paths,
                    container: Some(self.current_folder),
                    clash: Clash::Fail,
                };
                if cut {
                    self.pending = Some(pending);
                    self.prompt = Some(self.choice_prompt(
                        "external_cut",
                        "preview.move_external",
                        &[("confirm", "preview.confirm", false)],
                    ));
                } else {
                    self.run_pending(pending);
                }
            }
        }
    }

    fn select_many(&mut self, items: Vec<u64>) {
        let mut seen = HashSet::new();
        self.selection = items
            .into_iter()
            .filter(|id| *id != ROOT_ID && self.node(*id).is_some() && seen.insert(*id))
            .collect();
        self.selected_row = self.selection.last().copied();
        self.context_item = None;
        self.image = if self
            .selected_row
            .is_some_and(|id| self.unlock_selection(id))
        {
            self.selected_row
                .and_then(|id| self.node(id).cloned())
                .map_or(ImagePreview::Empty, |node| self.load_image(&node))
        } else {
            ImagePreview::Empty
        };
    }

    pub(super) fn unlock_selection(&mut self, item: u64) -> bool {
        let Some(tree) = self.tree.clone() else {
            return false;
        };
        let Some(node) = self.node(item) else {
            return false;
        };
        let Some(id) = tree.find(&node.path) else {
            return false;
        };
        if !tree.node(id).encrypted || tree.node(id).is_dir {
            return true;
        }
        if self.password.is_none() {
            self.archive_error(
                ArchiveError::Encrypted,
                Pending::Select(self.selection.clone()),
            );
            return false;
        }
        let cancel = AtomicBool::new(false);
        let code_page = self.code_page.clone();
        let locale = self.locale.clone();
        let detected = self.detected_code_page;
        let decode = |bytes: &[u8]| decode_name(bytes, code_page.as_deref(), detected, &locale);
        match archive::read_item(
            &self.target,
            &tree,
            id,
            1,
            &ExtractOptions {
                cancel: &cancel,
                progress: &|_| {},
                decode_legacy: &decode,
                local_time: &self.local_time,
                password: self.password.as_deref(),
                workers: 1,
                taken: None,
            },
        ) {
            Ok(Some(_)) => true,
            Ok(None) => false,
            Err(error) => {
                self.notice = Some(
                    self.archive_error(error, Pending::Select(self.selection.clone()))
                        .message,
                );
                false
            }
        }
    }

    fn normalized_items(&self, items: &[u64]) -> Vec<u64> {
        let paths: HashSet<_> = items
            .iter()
            .filter_map(|id| self.node(*id))
            .map(|node| node.path.as_str())
            .collect();
        let mut seen = HashSet::new();
        items
            .iter()
            .copied()
            .filter(|id| {
                let Some(node) = self.node(*id) else {
                    return false;
                };
                if !seen.insert(*id) {
                    return false;
                }
                if node.id != ROOT_ID && paths.contains("") {
                    return false;
                }
                let mut path = node.path.as_str();
                while let Some((parent, _)) = path.rsplit_once('/') {
                    if paths.contains(parent) {
                        return false;
                    }
                    path = parent;
                }
                true
            })
            .collect()
    }

    fn new_cache_dir(&self) -> Result<PathBuf, ExtensionError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(&self.cache_dir)
            .map_err(|error| ExtensionError::new(error.to_string()))?;
        for _ in 0..128 {
            let folder = self.cache_dir.join(format!(
                "document-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&folder) {
                Ok(()) => return Ok(folder),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(ExtensionError::new(error.to_string())),
            }
        }
        Err(ExtensionError::new(self.text("preview.destination_exists")))
    }

    fn spawn_job(
        &mut self,
        retry: Pending,
        work: impl FnOnce(
            Arc<AtomicBool>,
            Arc<AtomicU64>,
            Arc<AtomicU64>,
        ) -> Result<JobOutcome, ArchiveError>
        + Send
        + 'static,
    ) -> Result<(), ExtensionError> {
        if self.job.is_some() {
            return Err(ExtensionError::new(self.text("preview.busy")));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicU64::new(0));
        let total = Arc::new(AtomicU64::new(0));
        let (worker_cancel, worker_done, worker_total) =
            (Arc::clone(&cancel), Arc::clone(&done), Arc::clone(&total));
        let handle = std::thread::Builder::new()
            .name("archive-document-job".into())
            .spawn(move || work(worker_cancel, worker_done, worker_total))
            .map_err(|error| ExtensionError::new(error.to_string()))?;
        self.job = Some(ExportJob {
            handle,
            cancel,
            done,
            total,
            retry,
        });
        self.notice = None;
        Ok(())
    }

    pub(super) fn start_extract_job(&mut self, parent: &Path) -> Result<(), ExtensionError> {
        let stem = self
            .target
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        self.start_take(vec![ROOT_ID], unique_folder(parent, &stem), true, None)
    }

    pub(super) fn start_context_extract_job(
        &mut self,
        destination: &Path,
    ) -> Result<(), ExtensionError> {
        let items = self.selected_ids();
        let result = if items == [ROOT_ID] {
            self.start_extract_job(destination)
        } else {
            self.start_take(items, destination.to_path_buf(), false, None)
        };
        if result.is_ok() {
            self.context_item = None;
        }
        result
    }

    fn start_materialize(
        &mut self,
        items: Vec<u64>,
        open: bool,
        cut: bool,
    ) -> Result<(), ExtensionError> {
        if items.is_empty() {
            return Err(ExtensionError::new(self.text("preview.no_selection")));
        }
        let destination = self.new_cache_dir()?;
        self.start_take(items, destination, false, Some((open, cut)))
    }

    fn start_take(
        &mut self,
        items: Vec<u64>,
        destination: PathBuf,
        all: bool,
        materialize: Option<(bool, bool)>,
    ) -> Result<(), ExtensionError> {
        let Some(tree) = self.tree.clone() else {
            return Err(ExtensionError::new(self.text("preview.open_failed")));
        };
        let items = self.normalized_items(&items);
        let selected: Vec<_> = items
            .iter()
            .filter_map(|id| self.node(*id))
            .map(|node| node.path.clone())
            .collect();
        let ids: Vec<_> = selected.iter().filter_map(|path| tree.find(path)).collect();
        if ids.is_empty() {
            return Err(ExtensionError::new(self.text("preview.no_selection")));
        }
        if let Some((_, true)) = materialize {
            self.cut_selection = Some((0, tree.stamp(), selected));
        } else if materialize.is_some() {
            self.cut_selection = None;
        }
        let retry = match materialize {
            Some((true, cut)) => Pending::Open(items, cut),
            Some((false, cut)) => Pending::Copy(items, cut),
            None => Pending::Extract {
                items,
                destination: destination.clone(),
                all,
            },
        };
        let target = self.target.clone();
        let password = self.password.clone();
        let code_page = self.code_page.clone();
        let detected = self.detected_code_page;
        let locale = self.locale.clone();
        let local_time = self.local_time;
        self.spawn_job(retry, move |cancel, done, total| {
            let decode = |bytes: &[u8]| decode_name(bytes, code_page.as_deref(), detected, &locale);
            let progress = |progress: ExtractProgress| {
                done.store(progress.done, Ordering::Relaxed);
                total.store(progress.total, Ordering::Relaxed);
            };
            let opts = ExtractOptions {
                cancel: &cancel,
                progress: &progress,
                decode_legacy: &decode,
                local_time: &local_time,
                password: password.as_deref(),
                workers: std::thread::available_parallelism()
                    .map_or(1, std::num::NonZeroUsize::get),
                taken: None,
            };
            if let Some((open, cut)) = materialize {
                let placements: Vec<_> = ids
                    .iter()
                    .enumerate()
                    .map(|(index, id)| {
                        (
                            *id,
                            destination
                                .join(index.to_string())
                                .join(tree.node(*id).name),
                        )
                    })
                    .collect();
                let summary = archive::extract_to(&target, &tree, &placements, &|_| {}, &opts)?;
                if summary.cancelled {
                    return Ok(JobOutcome::Cancelled);
                }
                if summary.skipped_existing > 0 || summary.skipped_unsafe > 0 {
                    return Ok(JobOutcome::Incomplete);
                }
                Ok(JobOutcome::Materialized {
                    paths: placements.into_iter().map(|(_, path)| path).collect(),
                    cut,
                    open,
                })
            } else {
                let summary = archive::extract_items(&target, &tree, &ids, &destination, &opts)?;
                if summary.cancelled {
                    Ok(JobOutcome::Cancelled)
                } else {
                    Ok(JobOutcome::Extracted(summary))
                }
            }
        })
    }

    fn start_change(
        &mut self,
        changes: Vec<ZipChange>,
        stamp: ArchiveStamp,
        retry: Pending,
    ) -> Result<(), ExtensionError> {
        let Some(tree) = &self.tree else {
            return Err(ExtensionError::new(self.text("preview.open_failed")));
        };
        tree.changeable()
            .map_err(|error| ExtensionError::new(error.to_string()))?;
        let target = self.target.clone();
        let password = self.password.clone();
        let code_page = self.code_page.clone();
        let detected = self.detected_code_page;
        let locale = self.locale.clone();
        let local_time = self.local_time;
        let needs_password = changes
            .iter()
            .any(|change| matches!(change, ZipChange::Add { .. }))
            && self.nodes.iter().any(|node| {
                tree.find(&node.path)
                    .is_some_and(|id| tree.node(id).encrypted)
            });
        if needs_password && password.is_none() {
            return Err(self.archive_error(ArchiveError::Encrypted, retry));
        }
        self.spawn_job(retry, move |cancel, done, total| {
            let decode = |bytes: &[u8]| decode_name(bytes, code_page.as_deref(), detected, &locale);
            let progress = |progress: ExtractProgress| {
                done.store(progress.done, Ordering::Relaxed);
                total.store(progress.total, Ordering::Relaxed);
            };
            let summary = archive::change_zip(
                &target,
                stamp,
                &changes,
                &archive::ChangeOptions {
                    cancel: &cancel,
                    progress: &progress,
                    decode_legacy: &decode,
                    local_time: &local_time,
                    password: password.as_deref(),
                },
            )?;
            if summary.cancelled {
                Ok(JobOutcome::Cancelled)
            } else {
                Ok(JobOutcome::Changed(summary))
            }
        })
    }

    pub(super) fn import_items(
        &mut self,
        inputs: &[PathBuf],
        container: Option<u64>,
        clash: Clash,
    ) -> Result<MutationReport, ExtensionError> {
        if self.job.is_some() || self.prompt.is_some() || self.request.is_some() {
            return Err(ExtensionError::new(self.text("preview.busy")));
        }
        let folder = container.unwrap_or(self.current_folder);
        let prefix = self
            .node(folder)
            .filter(|node| node.is_dir)
            .map(|node| node.path.clone())
            .ok_or_else(|| ExtensionError::new(self.text("preview.target_folder_missing")))?;
        let Some(tree) = &self.tree else {
            return Err(ExtensionError::new(self.text("preview.open_failed")));
        };
        let stamp = tree.stamp();
        let changes = inputs
            .iter()
            .map(|from| {
                std::fs::symlink_metadata(from)
                    .map_err(|error| ExtensionError::new(error.to_string()))?;
                let name = from
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or_else(|| ExtensionError::new(self.text("preview.unsupported_archive")))?;
                let to = if prefix.is_empty() {
                    name.to_owned()
                } else {
                    format!("{prefix}/{name}")
                };
                Ok(ZipChange::Add {
                    from: from.clone(),
                    to,
                    clash,
                })
            })
            .collect::<Result<Vec<_>, ExtensionError>>()?;
        let retry = Pending::Import {
            inputs: inputs.to_vec(),
            container,
            clash,
        };
        self.start_change(changes, stamp, retry)?;
        Ok(MutationReport {
            pending: true,
            added: 0,
            skipped: 0,
        })
    }

    pub(super) fn export_items(
        &mut self,
        item_ids: &[u64],
        destination: &Path,
    ) -> Result<(), ExtensionError> {
        if std::fs::symlink_metadata(destination).is_ok() {
            return Err(ExtensionError::new(self.text("preview.destination_exists")));
        }
        let Some(tree) = self.tree.clone() else {
            return Err(ExtensionError::new(self.text("preview.open_failed")));
        };
        let normalized = self.normalized_items(item_ids);
        let selected = if item_ids.is_empty() {
            vec![NodeId::ROOT]
        } else {
            normalized
                .iter()
                .filter_map(|id| self.node(*id))
                .filter_map(|node| tree.find(&node.path))
                .collect::<Vec<_>>()
        };
        if selected.is_empty() {
            return Err(ExtensionError::new(self.text("preview.no_selection")));
        }
        let placements = if selected.len() == 1 {
            vec![(selected[0], destination.to_path_buf())]
        } else {
            std::fs::create_dir(destination)
                .map_err(|error| ExtensionError::new(error.to_string()))?;
            let mut names = HashSet::new();
            selected
                .iter()
                .map(|id| {
                    let node = tree.node(*id);
                    let exists = |name: &str| names.contains(name);
                    let name = if !node.is_dir
                        && let Some((stem, extension)) = node.name.rsplit_once('.')
                        && !stem.is_empty()
                    {
                        arke_core::path::unique_file_name(stem, extension, exists)
                    } else {
                        arke_core::path::unique_name(node.name, exists)
                    };
                    names.insert(name.to_lowercase());
                    (*id, destination.join(name))
                })
                .collect()
        };
        let cancel = AtomicBool::new(false);
        let code_page = self.code_page.clone();
        let locale = self.locale.clone();
        let detected = self.detected_code_page;
        let decode = |bytes: &[u8]| decode_name(bytes, code_page.as_deref(), detected, &locale);
        let result = archive::extract_to(
            &self.target,
            &tree,
            &placements,
            &|_| {},
            &ExtractOptions {
                cancel: &cancel,
                progress: &|_| {},
                decode_legacy: &decode,
                local_time: &self.local_time,
                password: self.password.as_deref(),
                workers: 1,
                taken: None,
            },
        );
        match result {
            Ok(summary) if summary.skipped_existing == 0 && summary.skipped_unsafe == 0 => Ok(()),
            Ok(_) => Err(ExtensionError::new(self.text("preview.destination_exists"))),
            Err(error) => Err(self.archive_error(error, Pending::Reload)),
        }
    }

    pub(super) fn poll_job(&mut self) -> Option<WindowView> {
        if !self.job.as_ref()?.handle.is_finished() {
            return Some(self.view());
        }
        let job = self.job.take()?;
        match job.handle.join() {
            Ok(Ok(JobOutcome::Extracted(summary))) => {
                self.notice = Some(
                    if summary.skipped_existing > 0 || summary.skipped_unsafe > 0 {
                        self.text("preview.incomplete")
                    } else {
                        arkex_plugin_archiver_metadata::text_with(
                            &self.locale,
                            "preview.extracted",
                            &[("count", summary.files.to_string())],
                        )
                    },
                );
            }
            Ok(Ok(JobOutcome::Changed(summary))) => {
                if matches!(job.retry, Pending::Undo { .. }) {
                    self.undo.pop();
                } else if let Some(undo) = &summary.undo {
                    if !undo.is_empty() {
                        self.undo.push(undo.clone());
                    }
                } else {
                    self.undo.clear();
                }
                self.undo_stamp = summary.stamp;
                self.cut_selection = None;
                if let Err(error) = self.reload() {
                    self.notice = Some(error.message);
                } else {
                    self.notice = Some(if summary.skipped.is_empty() && summary.kept.is_empty() {
                        self.text("preview.changed")
                    } else {
                        self.text("preview.incomplete")
                    });
                }
            }
            Ok(Ok(JobOutcome::Materialized { paths, cut, open })) => {
                if !cut {
                    self.cut_selection = None;
                }
                self.queue_request(if open {
                    HostAction::Open(paths)
                } else {
                    HostAction::Copy(paths)
                });
            }
            Ok(Ok(JobOutcome::Incomplete)) => {
                self.cut_selection = None;
                self.notice = Some(self.text("preview.incomplete"));
            }
            Ok(Ok(JobOutcome::Cancelled)) => {
                self.cut_selection = None;
                self.notice = Some(self.text("preview.cancelled"));
            }
            Ok(Err(error)) => {
                if matches!(error, ArchiveError::ItemExists { .. })
                    && matches!(job.retry, Pending::Import { .. })
                {
                    self.pending = Some(job.retry);
                    self.prompt = Some(self.choice_prompt(
                        "conflict",
                        "preview.conflict_message",
                        &[
                            ("replace", "preview.replace", true),
                            ("skip", "preview.skip", false),
                        ],
                    ));
                } else {
                    self.notice = Some(self.archive_error(error, job.retry).message);
                }
            }
            Err(_) => {
                self.cut_selection = None;
                self.notice = Some(self.text("preview.extract_failed"));
            }
        }
        Some(self.view())
    }

    pub(super) fn operation_context_menu(&self) -> Option<ContextMenuView> {
        let node = self.context_item.and_then(|id| self.node(id))?;
        let editable = self
            .tree
            .as_ref()
            .is_some_and(|tree| tree.changeable().is_ok());
        let selected = !self.selection.is_empty() || node.id != ROOT_ID;
        let extract_label = if node.id == ROOT_ID {
            "preview.context_extract_all"
        } else if self.selection.len() > 1 {
            "preview.extract_selection"
        } else if node.is_dir {
            "preview.context_extract_folder"
        } else {
            "preview.context_extract_file"
        };
        let mut items = vec![
            ContextMenuItem {
                id: "extract_selected".into(),
                label: self.text(extract_label),
                enabled: true,
                action: ContextMenuAction::PickDirectory {
                    id: "extract_selected".into(),
                    prompt: None,
                },
            },
            ContextMenuItem {
                id: "extract_selected_here".into(),
                label: self.text("preview.context_extract_here"),
                enabled: true,
                action: ContextMenuAction::Invoke {
                    id: "extract_selected_here".into(),
                },
            },
        ];
        for (id, key, enabled) in [
            ("open", "preview.open", selected),
            ("copy", "preview.copy", selected),
            ("cut", "preview.cut", selected && editable),
            ("paste", "preview.paste", editable),
            (
                "rename",
                "preview.rename",
                editable && self.selection.len() == 1,
            ),
            ("move", "preview.move", selected && editable),
            ("delete", "preview.delete", selected && editable),
            ("new_folder", "preview.new_folder", editable),
            ("new_file", "preview.new_file", editable),
            ("undo", "preview.undo", !self.undo.is_empty()),
            ("select_all", "preview.select_all", true),
        ] {
            items.push(ContextMenuItem {
                id: id.into(),
                label: self.text(key),
                enabled,
                action: ContextMenuAction::Invoke { id: id.into() },
            });
        }
        Some(ContextMenuView { items })
    }
}
