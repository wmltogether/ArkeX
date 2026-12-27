// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The bundled archive previewer extension.
//!
//! The archive engine stays in `arke-core`; this library owns only previewer state and behavior.
//! It runs inside one `arkex` extension-host process and draws no UI itself.

use std::collections::HashMap;
use std::fs::File;
#[cfg(test)]
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::SystemTime;

mod operations;

use arke_core::archive::{
    self, ArchiveError, ArchiveItem, ArchiveKind, ArchiveListing, ArchiveStamp, ArchiveTree, Clash,
    ExtractOptions, NodeId, TreeOptions, ZipChange,
};
#[cfg(test)]
use arke_extension_api::ContextMenuAction;
use arke_extension_api::{
    BUILD_STAMP, ContextMenuView, DropTarget, Extension, ExtensionError, ExtensionSession,
    HostRequest, ImageFormat, ImagePreview, MenuOption, MenuView, MutationReport, OpenRequest,
    ProgressView, PromptView, SearchInput, SemanticIcon, SplitAxis, TableRow, ToolbarAction,
    ToolbarItem, TreeNode, UiCommand, ViewNode, WindowView,
};

/// Most entries kept in memory for one preview. The engine still counts the rest and marks the
/// listing incomplete.
const MAX_ENTRIES: usize = 200_000;
/// Largest encoded image entry read from an archive for inline preview.
const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
/// Legacy filename bytes fed to content detection before opening the preview. The detector's
/// evidence saturates quickly; bounding the probe keeps huge central directories responsive.
const MAX_DETECT_BYTES: usize = 256 * 1024;
/// The archive extension's synthetic root folder id.
const ROOT_ID: u64 = 0;

/// Data symbol read by the host before any Rust call. Must keep its exported name.
#[unsafe(no_mangle)]
pub static ARKEX_EXTENSION_STAMP: arke_extension_api::BuildStamp = BUILD_STAMP;

/// Rust loader entry. The host validates [`ARKEX_EXTENSION_STAMP`] before calling it.
#[unsafe(no_mangle)]
pub extern "Rust" fn arke_extension_entry() -> Box<dyn Extension> {
    Box::new(ArchiverExtension)
}

struct ArchiverExtension;

impl Extension for ArchiverExtension {
    fn open(&self, request: OpenRequest) -> Result<Box<dyn ExtensionSession>, ExtensionError> {
        use std::sync::Once;
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            arke_core::archive::set_free_space(arke_core::fs::available_space);
        });
        rust_i18n::set_locale(&request.locale);
        ArchiverSession::open(request).map(|session| Box::new(session) as Box<dyn ExtensionSession>)
    }
}

#[derive(Clone)]
struct Node {
    id: u64,
    path: String,
    /// Lowercase display name for allocation-free search comparisons.
    lower_name: String,
    name: String,
    is_dir: bool,
    compressed_size: Option<u64>,
    original_size: u64,
    modified: Option<i64>,
    cells: Vec<arke_extension_api::UiText>,
}

struct ExportJob {
    handle: std::thread::JoinHandle<Result<JobOutcome, ArchiveError>>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    retry: operations::Pending,
}

enum JobOutcome {
    Extracted(archive::ExtractSummary),
    Changed(archive::ChangeSummary),
    Materialized {
        paths: Vec<PathBuf>,
        cut: bool,
        open: bool,
    },
    Incomplete,
    Cancelled,
}

struct ArchiverSession {
    target: PathBuf,
    locale: String,
    kind: ArchiveKind,
    code_page: Option<String>,
    /// Encoding guessed from all legacy ZIP name bytes when the user has not chosen a code page.
    detected_code_page: Option<&'static encoding_rs::Encoding>,
    listing: ArchiveListing,
    nodes: Vec<Node>,
    /// Direct folder rows by parent archive path; navigation no longer scans every entry.
    children_by_path: HashMap<String, Vec<u64>>,
    path_to_id: HashMap<String, u64>,
    current_folder: u64,
    selected_row: Option<u64>,
    search: String,
    image: ImagePreview,
    notice: Option<String>,
    context_item: Option<u64>,
    tree: Option<Arc<ArchiveTree>>,
    password: Option<String>,
    cache_dir: PathBuf,
    local_time: fn(SystemTime) -> Option<[u16; 6]>,
    selection: Vec<u64>,
    prompt: Option<PromptView>,
    pending: Option<operations::Pending>,
    request: Option<HostRequest>,
    next_request: u64,
    cut_selection: Option<(u32, ArchiveStamp, Vec<String>)>,
    undo: Vec<Vec<ZipChange>>,
    undo_stamp: Option<ArchiveStamp>,
    job: Option<ExportJob>,
}

impl Drop for ArchiverSession {
    fn drop(&mut self) {
        self.close();
    }
}

impl ArchiverSession {
    fn open(request: OpenRequest) -> Result<Self, ExtensionError> {
        let name = request
            .target
            .file_name()
            .map_or_else(|| "Archive".into(), |n| n.to_string_lossy().into_owned());
        let kind = archive::archive_kind(&name).ok_or_else(|| {
            ExtensionError::new(arkex_plugin_archiver_metadata::text(
                &request.locale,
                "preview.unsupported_archive",
            ))
        })?;
        let mut session = Self {
            target: request.target,
            locale: request.locale,
            kind,
            code_page: None,
            detected_code_page: None,
            listing: ArchiveListing::default(),
            nodes: Vec::new(),
            children_by_path: HashMap::new(),
            path_to_id: HashMap::new(),
            current_folder: ROOT_ID,
            selected_row: None,
            search: String::new(),
            image: ImagePreview::Empty,
            notice: None,
            context_item: None,
            tree: None,
            password: None,
            cache_dir: request.cache_dir,
            local_time: request.local_time,
            selection: Vec::new(),
            prompt: None,
            pending: None,
            request: None,
            next_request: 0,
            cut_selection: None,
            undo: Vec::new(),
            undo_stamp: None,
            job: None,
        };
        if let Err(error) = session.reload()
            && session.prompt.is_none()
        {
            return Err(error);
        }
        Ok(session)
    }

    fn reload(&mut self) -> Result<(), ExtensionError> {
        let selected_paths: Vec<_> = self
            .selection
            .iter()
            .filter_map(|id| self.node(*id))
            .map(|node| node.path.clone())
            .collect();
        let current_path = self.node(self.current_folder).map(|node| node.path.clone());
        let cancel = AtomicBool::new(false);
        let code_page = self.code_page.clone();
        let locale = self.locale.clone();
        if self.kind == ArchiveKind::Zip {
            self.detected_code_page = detect_zip_code_page(&self.target);
        }
        let mut detected = self.detected_code_page;
        let decode = |bytes: &[u8]| decode_name(bytes, code_page.as_deref(), detected, &locale);
        let tree = archive::read_tree(
            &self.target,
            self.kind,
            &TreeOptions {
                cancel: &cancel,
                progress: &|_| {},
                partial: &|_| {},
                partial_every: std::time::Duration::from_secs(1),
                decode_legacy: &decode,
                local_time: &self.local_time,
                password: self.password.as_deref(),
            },
        );
        let tree = match tree {
            Ok(tree) => tree,
            Err(error) => return Err(self.archive_error(error, operations::Pending::Reload)),
        };
        let tree = if tree.kind() == ArchiveKind::Zip && detected.is_none() && code_page.is_none() {
            detected = detect_zip_code_page(&self.target);
            let decode = |bytes: &[u8]| decode_name(bytes, None, detected, &locale);
            archive::read_tree(
                &self.target,
                tree.kind(),
                &TreeOptions {
                    cancel: &cancel,
                    progress: &|_| {},
                    partial: &|_| {},
                    partial_every: std::time::Duration::from_secs(1),
                    decode_legacy: &decode,
                    local_time: &self.local_time,
                    password: self.password.as_deref(),
                },
            )
            .map_err(|error| self.archive_error(error, operations::Pending::Reload))?
        } else {
            tree
        };
        let external_change = self
            .tree
            .as_ref()
            .is_some_and(|old| old.stamp() != tree.stamp())
            && self.undo_stamp != Some(tree.stamp());
        if external_change {
            self.prompt = None;
            self.pending = None;
            self.request = None;
            self.cut_selection = None;
        }
        if self.undo_stamp.is_some_and(|stamp| stamp != tree.stamp()) {
            self.undo.clear();
            self.undo_stamp = None;
        }
        self.install_tree(tree, detected, selected_paths, current_path);
        Ok(())
    }

    fn install_tree(
        &mut self,
        tree: ArchiveTree,
        detected: Option<&'static encoding_rs::Encoding>,
        selected_paths: Vec<String>,
        current_path: Option<String>,
    ) {
        self.detected_code_page = detected;
        self.kind = tree.kind();
        let totals = tree.totals(NodeId::ROOT);
        let mut items = Vec::new();
        let mut pending: Vec<_> = tree.children(NodeId::ROOT).collect();
        pending.reverse();
        while let Some(id) = pending.pop() {
            if items.len() == MAX_ENTRIES {
                break;
            }
            let node = tree.node(id);
            let mut children: Vec<_> = tree.children(id).collect();
            children.reverse();
            pending.extend(children);
            items.push(ArchiveItem {
                path: tree.path(id),
                size: node.size,
                is_dir: node.is_dir,
                compressed_size: node.packed,
                modified: node
                    .modified
                    .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
                    .and_then(|time| i64::try_from(time.as_secs()).ok()),
                entry_index: tree.entry(id),
            });
        }
        self.listing = ArchiveListing {
            items,
            files: totals.files as usize,
            dirs: totals.dirs as usize,
            size: totals.size,
            complete: tree.is_complete() && tree.len() <= MAX_ENTRIES,
        }
        .into_tree_order();
        self.tree = Some(Arc::new(tree));
        self.build_nodes();
        self.current_folder = current_path
            .and_then(|path| self.path_to_id.get(&path).copied())
            .unwrap_or(ROOT_ID);
        self.selection = selected_paths
            .iter()
            .filter_map(|path| self.path_to_id.get(path).copied())
            .collect();
        self.selected_row = self.selection.last().copied();
        self.notice = (!self.listing.complete).then(|| self.text("preview.listing_truncated"));
    }

    fn build_nodes(&mut self) {
        self.nodes.clear();
        self.children_by_path.clear();
        self.path_to_id.clear();
        let root_name = self
            .target
            .file_name()
            .map_or_else(|| "Archive".into(), |n| n.to_string_lossy().into_owned());
        let mut nodes = vec![Node {
            id: ROOT_ID,
            path: String::new(),
            lower_name: String::new(),
            name: root_name,
            is_dir: true,
            compressed_size: None,
            original_size: 0,
            modified: None,
            cells: Vec::new(),
        }];
        let items = std::mem::take(&mut self.listing.items);
        for (index, item) in items.into_iter().enumerate() {
            let ArchiveItem {
                path,
                size,
                is_dir,
                compressed_size,
                modified,
                entry_index: _,
            } = item;
            let (parent, name) = path.rsplit_once('/').unwrap_or(("", path.as_str()));
            let id = index as u64 + 1;
            self.children_by_path
                .entry(parent.to_owned())
                .or_default()
                .push(id);
            nodes.push(Node {
                id,
                lower_name: name.to_lowercase(),
                name: name.to_owned(),
                path,
                is_dir,
                compressed_size,
                original_size: size,
                modified,
                cells: Vec::new(),
            });
        }
        self.path_to_id = nodes.iter().map(|n| (n.path.clone(), n.id)).collect();
        self.nodes = nodes;
        for index in 0..self.nodes.len() {
            let cells = self.cells_for(&self.nodes[index]);
            self.nodes[index].cells = cells;
        }
    }

    fn text(&self, key: &str) -> String {
        arkex_plugin_archiver_metadata::text(&self.locale, key)
    }

    fn node(&self, id: u64) -> Option<&Node> {
        usize::try_from(id)
            .ok()
            .and_then(|index| self.nodes.get(index))
            .filter(|node| node.id == id)
    }

    fn current_path(&self) -> &str {
        self.node(self.current_folder)
            .map_or("", |n| n.path.as_str())
    }

    fn cells_for(&self, node: &Node) -> Vec<arke_extension_api::UiText> {
        let kind_label = if node.is_dir {
            self.text("preview.folder")
        } else {
            type_label(&self.locale, &node.name)
        };
        vec![
            archive::one_line(&node.name).into_owned().into(),
            node.compressed_size
                .map_or_else(|| "—".into(), Self::format_size)
                .into(),
            Self::format_size(node.original_size).into(),
            kind_label.into(),
            node.modified
                .map_or_else(|| "—".into(), |_| String::new())
                .into(),
        ]
    }

    fn visible_nodes(&self) -> Vec<&Node> {
        let query = self.search.trim().to_lowercase();
        if query.is_empty() {
            let Some(ids) = self.children_by_path.get(self.current_path()) else {
                return Vec::new();
            };
            ids.iter()
                .filter_map(|id| self.nodes.get(*id as usize))
                .collect()
        } else {
            self.nodes
                .iter()
                .skip(1)
                .filter(|n| n.lower_name.contains(&query))
                .collect()
        }
    }

    fn select(&mut self, id: u64) -> bool {
        self.context_item = None;
        let Some(node) = self.node(id).cloned() else {
            return false;
        };
        self.selected_row = Some(id);
        self.selection = vec![id];
        if !self.unlock_selection(id) {
            self.image = ImagePreview::Empty;
            return true;
        }
        if node.is_dir {
            self.image = ImagePreview::Empty;
        } else {
            self.image = self.load_image(&node);
        }
        true
    }

    fn open_row(&mut self, id: u64) -> bool {
        self.context_item = None;
        let Some(node) = self.node(id).cloned() else {
            return false;
        };
        if node.is_dir {
            self.current_folder = id;
            self.selected_row = None;
            self.selection.clear();
            self.search.clear();
            self.image = ImagePreview::Empty;
            true
        } else {
            self.run_pending(operations::Pending::Open(vec![id], false));
            true
        }
    }

    fn load_image(&mut self, node: &Node) -> ImagePreview {
        let Some(format) = image_format(&node.name) else {
            return ImagePreview::Empty;
        };
        let extension = Path::new(&node.name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let Some(tree) = self.tree.clone() else {
            return ImagePreview::Empty;
        };
        let Some(id) = tree.find(&node.path) else {
            return ImagePreview::Empty;
        };
        if tree.node(id).size > MAX_IMAGE_BYTES {
            return ImagePreview::Error(self.text("preview.image_too_large"));
        }
        let cancel = AtomicBool::new(false);
        let code_page = self.code_page.clone();
        let locale = self.locale.clone();
        let detected = self.detected_code_page;
        let decode = |bytes: &[u8]| decode_name(bytes, code_page.as_deref(), detected, &locale);
        let result = archive::read_item(
            &self.target,
            &tree,
            id,
            MAX_IMAGE_BYTES as usize + 1,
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
            Ok(Some(read)) if read.whole && read.bytes.len() as u64 <= MAX_IMAGE_BYTES => {
                if matches!(extension.as_str(), "heic" | "heif") {
                    ImagePreview::Native {
                        bytes: read.bytes,
                        hint: extension,
                    }
                } else {
                    ImagePreview::Ready {
                        bytes: read.bytes,
                        format,
                    }
                }
            }
            Ok(Some(_)) => ImagePreview::Error(self.text("preview.image_too_large")),
            Ok(None) => ImagePreview::Empty,
            Err(error) => {
                let message = self
                    .archive_error(error, operations::Pending::Select(self.selection.clone()))
                    .message;
                if self.prompt.is_some() {
                    ImagePreview::Empty
                } else {
                    ImagePreview::Error(message)
                }
            }
        }
    }

    fn format_size(value: u64) -> String {
        const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
        let mut size = value as f64;
        let mut unit = 0;
        while size >= 1024. && unit + 1 < UNITS.len() {
            size /= 1024.;
            unit += 1;
        }
        if unit == 0 {
            format!("{value} B")
        } else {
            format!("{size:.1} {}", UNITS[unit])
        }
    }
}

impl ArchiverSession {
    fn context_menu(&self) -> Option<ContextMenuView> {
        self.operation_context_menu()
    }

    fn progress_view(&self) -> Option<ProgressView> {
        let job = self.job.as_ref()?;
        Some(ProgressView {
            label: self.text("preview.working"),
            done: job.done.load(Ordering::Relaxed),
            total: job.total.load(Ordering::Relaxed),
        })
    }
}

impl ExtensionSession for ArchiverSession {
    #[expect(
        clippy::too_many_lines,
        reason = "the extension composes its complete window description in one place"
    )]
    fn view(&self) -> WindowView {
        let mut tree_nodes = Vec::new();
        for node in self.nodes.iter().filter(|node| node.is_dir) {
            let depth = if node.id == ROOT_ID {
                0
            } else {
                node.path.bytes().filter(|&b| b == b'/').count() as u16 + 1
            };
            tree_nodes.push(TreeNode {
                id: node.id,
                label: archive::one_line(&node.name).into_owned(),
                depth,
                is_dir: true,
                selected: node.id == self.current_folder,
            });
        }
        let rows = self
            .visible_nodes()
            .into_iter()
            .map(|node| TableRow {
                id: node.id,
                icon: if node.is_dir {
                    SemanticIcon::Folder
                } else if image_format(&node.name).is_some() {
                    SemanticIcon::Image
                } else {
                    SemanticIcon::File
                },
                cells: node.cells.clone(),
                cell_dates: node.modified.map_or_else(Vec::new, |time| vec![(4, time)]),
            })
            .collect::<Vec<_>>();
        let title = self.nodes.first().map_or_else(
            || "Archive".into(),
            |node| archive::one_line(&node.name).into_owned(),
        );
        let search = self.search.trim().to_owned();
        let selected_node = self.selected_row.and_then(|id| self.node(id));
        let status_left = if search.is_empty() {
            selected_node.map_or_else(
                || self.text("preview.no_selection"),
                |node| {
                    format!(
                        "{}  ·  {}",
                        archive::one_line(&node.name),
                        Self::format_size(node.original_size)
                    )
                },
            )
        } else {
            format!("{} {search}", self.text("preview.search_prefix"))
        };
        let status_right = format!(
            "{}: {}  ·  {}: {}  ·  {}",
            self.text("preview.files"),
            self.listing.files,
            self.text("preview.folders"),
            self.listing.dirs,
            Self::format_size(self.listing.size)
        );
        let toolbar = vec![
            ToolbarItem {
                id: "extract".into(),
                label: self.text("preview.extract"),
                icon: SemanticIcon::Export,
                enabled: true,
                action: ToolbarAction::Export {
                    id: "extract".into(),
                    item_ids: Vec::new(),
                    prompt: Some(self.text("preview.extract_prompt")),
                },
            },
            ToolbarItem {
                id: "find".into(),
                label: self.text("preview.find"),
                icon: SemanticIcon::Search,
                enabled: true,
                action: ToolbarAction::ToggleSearch {
                    input_id: "names".into(),
                },
            },
            ToolbarItem {
                id: "codepage".into(),
                label: self.text("preview.code_page"),
                icon: SemanticIcon::Text,
                enabled: self.kind == ArchiveKind::Zip,
                action: ToolbarAction::ToggleMenu {
                    menu_id: "code_pages".into(),
                },
            },
        ];
        let menus = vec![MenuView {
            id: "code_pages".into(),
            options: self.code_page_options(),
        }];
        let tree = ViewNode::Tree {
            id: "folders".into(),
            nodes: tree_nodes,
        };
        let image = ViewNode::Image {
            state: self.image.clone(),
        };
        let previewable = matches!(
            self.image,
            ImagePreview::Ready { .. } | ImagePreview::Native { .. } | ImagePreview::Rgba { .. }
        );
        let tree_or_preview = if previewable {
            ViewNode::Split {
                axis: SplitAxis::Vertical,
                fraction: 0.5,
                first: Box::new(tree),
                second: Box::new(image),
            }
        } else {
            tree
        };
        let table = ViewNode::Table {
            id: "files".into(),
            columns: vec![
                self.text("preview.name"),
                self.text("preview.compressed"),
                self.text("preview.original"),
                self.text("preview.type"),
                self.text("preview.modified"),
            ],
            rows,
            selected: self.selected_row,
            selection: self.selection.clone(),
        };
        let content = ViewNode::Split {
            axis: SplitAxis::Horizontal,
            fraction: 0.25,
            first: Box::new(tree_or_preview),
            second: Box::new(ViewNode::Column {
                children: vec![table],
            }),
        };
        WindowView {
            title,
            preferred_width: 1080.,
            preferred_height: 700.,
            minimum_size: (820., 520.),
            toolbar,
            menus,
            search: Some(SearchInput {
                id: "names".into(),
                placeholder: self.text("preview.search_placeholder"),
                value: self.search.clone(),
            }),
            content,
            status_left,
            status_right,
            notice: self.notice.clone(),
            drag_sources: if self.prompt.is_none() && self.request.is_none() && self.job.is_none() {
                vec!["files".into()]
            } else {
                Vec::new()
            },
            drop_target: self
                .tree
                .as_ref()
                .filter(|tree| {
                    self.prompt.is_none()
                        && self.request.is_none()
                        && self.job.is_none()
                        && tree.changeable().is_ok()
                })
                .map(|_| DropTarget {
                    container: Some(self.current_folder),
                }),
            context_menu: self.context_menu(),
            progress: self.progress_view(),
            prompt: self.prompt.clone(),
            request: self.request.clone(),
        }
    }

    fn command(&mut self, command: UiCommand) -> WindowView {
        self.handle_command(command);
        self.view()
    }

    fn poll(&mut self) -> Option<WindowView> {
        self.poll_job()
    }

    fn cancel(&mut self) -> bool {
        let Some(job) = self.job.as_ref() else {
            return false;
        };
        job.cancel.store(true, Ordering::Release);
        true
    }

    fn close(&mut self) {
        self.prompt = None;
        self.pending = None;
        self.request = None;
        self.cut_selection = None;
        self.password = None;
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Release);
            // The host closes sessions on its shutdown worker before unloading the library.
            let _ = job.handle.join();
        }
    }

    fn export(&mut self, item_ids: &[u64], destination: &Path) -> Result<(), ExtensionError> {
        self.export_items(item_ids, destination)
    }

    fn import(
        &mut self,
        inputs: &[PathBuf],
        container: Option<u64>,
    ) -> Result<MutationReport, ExtensionError> {
        self.import_items(inputs, container, Clash::Fail)
    }

    fn refresh(&mut self) -> WindowView {
        if let Err(error) = self.reload() {
            self.notice = Some(error.message);
        }
        self.view()
    }
}

impl ArchiverSession {
    fn code_page_options(&self) -> Vec<MenuOption> {
        let pages: [(&str, Option<&str>); 7] = [
            ("auto", None),
            ("windows-1252", Some("windows-1252")),
            ("shift_jis", Some("Shift_JIS")),
            ("gb18030", Some("GB18030")),
            ("big5", Some("Big5")),
            ("euc-kr", Some("EUC-KR")),
            ("utf-8", Some("UTF-8")),
        ];
        pages
            .into_iter()
            .map(|(id, label)| MenuOption {
                value: (id != "auto").then(|| id.to_owned()),
                label: label.map_or_else(|| self.text("preview.automatic"), str::to_owned),
                selected: if id == "auto" {
                    self.code_page.is_none()
                } else {
                    self.code_page.as_deref() == Some(id)
                },
            })
            .collect()
    }
}

/// Guesses one legacy encoding for the raw names that lack ZIP's UTF-8 language flag.
///
/// Detecting over every name rather than one short filename at a time gives `chardetng` enough
/// evidence to distinguish GBK, Shift_JIS, Big5 and EUC-KR. Modern UTF-8 flagged names are left
/// to the ZIP flag and do not bias the legacy guess.
fn detect_zip_code_page(path: &Path) -> Option<&'static encoding_rs::Encoding> {
    let file = File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    let mut fed = 0usize;
    let mut fed_legacy_name = false;
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).ok()?;
        if entry.flags().as_u16() & 0x0800 != 0 {
            continue;
        }
        let name = entry.name_raw();
        if name.is_empty() {
            continue;
        }
        fed_legacy_name = true;
        detector.feed(name, false);
        detector.feed(b"\n", false);
        fed += name.len() + 1;
        if fed >= MAX_DETECT_BYTES {
            break;
        }
    }
    let saw_non_ascii = detector.feed(b"", true);
    if !fed_legacy_name || !saw_non_ascii {
        return None;
    }
    // Allowing UTF-8 lets unflagged UTF-8 archives keep their names; every other guess is used
    // consistently for all legacy names in this archive.
    Some(detector.guess(None, chardetng::Utf8Detection::Allow))
}

fn decode_name(
    bytes: &[u8],
    code_page: Option<&str>,
    detected_code_page: Option<&'static encoding_rs::Encoding>,
    locale: &str,
) -> String {
    if let Some(code_page) = code_page {
        if code_page.eq_ignore_ascii_case("utf-8") {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        if let Some(encoding) = encoding_rs::Encoding::for_label(code_page.as_bytes()) {
            return encoding.decode(bytes).0.into_owned();
        }
    }
    if let Some(encoding) = detected_code_page {
        return encoding.decode(bytes).0.into_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let lower = locale.to_ascii_lowercase();
    let fallback = if lower.starts_with("zh-cn") || lower.starts_with("zh-sg") {
        "gb18030"
    } else if lower.starts_with("zh-tw") || lower.starts_with("zh-hk") {
        "big5"
    } else if lower.starts_with("ja") {
        "shift_jis"
    } else if lower.starts_with("ko") {
        "euc-kr"
    } else {
        "windows-1252"
    };
    encoding_rs::Encoding::for_label(fallback.as_bytes()).map_or_else(
        || String::from_utf8_lossy(bytes).into_owned(),
        |encoding| encoding.decode(bytes).0.into_owned(),
    )
}

fn image_format(name: &str) -> Option<ImageFormat> {
    let ext = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "bmp" | "heic" | "heif" => Some(ImageFormat::Bmp),
        _ => None,
    }
}

fn type_label(locale: &str, name: &str) -> String {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_uppercase();
    if ext.is_empty() {
        arkex_plugin_archiver_metadata::text(locale, "preview.file")
    } else {
        arkex_plugin_archiver_metadata::text_with(locale, "preview.type_file", &[("ext", ext)])
    }
}

fn unique_folder(parent: &Path, stem: &str) -> PathBuf {
    let first = parent.join(stem);
    if !first.exists() {
        return first;
    }
    for n in 2..10_000u32 {
        let candidate = parent.join(format!("{stem} ({n})"));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{stem}-{}", std::process::id()))
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::type_complexity,
    clippy::case_sensitive_file_extension_comparisons,
    clippy::redundant_clone,
    reason = "owned fixtures and state assertions in the archive extension tests"
)]
mod tests {
    use super::*;
    use std::io::Write;

    fn table(view: &WindowView) -> (&str, &[String], &[TableRow], Option<u64>) {
        fn find(node: &ViewNode) -> Option<(&str, &[String], &[TableRow], Option<u64>)> {
            match node {
                ViewNode::Table {
                    id,
                    columns,
                    rows,
                    selected,
                    ..
                } => Some((id, columns, rows, *selected)),
                ViewNode::Row { children } | ViewNode::Column { children } => {
                    children.iter().find_map(find)
                }
                ViewNode::Split { first, second, .. } => find(first).or_else(|| find(second)),
                _ => None,
            }
        }
        find(&view.content).expect("window has a table")
    }

    fn image_state(view: &WindowView) -> &ImagePreview {
        fn find(node: &ViewNode) -> Option<&ImagePreview> {
            match node {
                ViewNode::Image { state } => Some(state),
                ViewNode::Row { children } | ViewNode::Column { children } => {
                    children.iter().find_map(find)
                }
                ViewNode::Split { first, second, .. } => find(first).or_else(|| find(second)),
                _ => None,
            }
        }
        find(&view.content).expect("window has an image pane")
    }

    fn open(path: PathBuf) -> ArchiverSession {
        open_locale(path, "en")
    }

    fn open_locale(path: PathBuf, locale: &str) -> ArchiverSession {
        ArchiverSession::open(OpenRequest {
            target: path.clone(),
            locale: locale.into(),
            contribution: "arkex-plugin-archiver:archive".into(),
            cache_dir: path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("extension-cache"),
            local_time: |_| None,
        })
        .unwrap()
    }

    fn write_legacy_zip(path: &Path, entries: &[(&[u8], &[u8])]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, body) in entries {
            let options = zip::write::SimpleFileOptions::default().name(name);
            zip.start_file_with_options(options).unwrap();
            zip.write_all(body).unwrap();
        }
        zip.finish().unwrap();
        let mut check = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        assert!(
            (0..check.len())
                .all(|index| check.by_index_raw(index).unwrap().name_raw() == entries[index].0),
            "the fixture keeps the raw legacy filename bytes"
        );
    }

    fn extract_visible_file(
        session: &mut ArchiverSession,
        name: &str,
        destination: &Path,
    ) -> WindowView {
        let initial = session.view();
        let (_, _, rows, _) = table(&initial);
        let id = rows
            .iter()
            .find(|row| row.cells[0].as_ref() == name)
            .unwrap_or_else(|| panic!("visible row {name}"))
            .id;
        session.command(UiCommand::Select {
            control: "files".into(),
            item: id,
        });
        session.command(UiCommand::Context {
            control: "files".into(),
            item: id,
        });
        session.command(UiCommand::Export {
            id: "extract_selected".into(),
            destination: destination.to_path_buf(),
        });
        wait_for_job(session)
    }

    fn wait_for_job(session: &mut ArchiverSession) -> WindowView {
        for _ in 0..2000 {
            if let Some(view) = session.poll()
                && view.progress.is_none()
            {
                assert!(session.job.is_none());
                return view;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("archive job did not reach a terminal state");
    }

    fn clear_zip_utf8_flags(path: &Path) {
        let mut bytes = std::fs::read(path).unwrap();
        let mut offset = 0;
        while offset + 10 <= bytes.len() {
            let flag_offset = match &bytes[offset..offset + 4] {
                [0x50, 0x4b, 0x03, 0x04] => 6,
                [0x50, 0x4b, 0x01, 0x02] => 8,
                _ => {
                    offset += 1;
                    continue;
                }
            };
            let flags =
                u16::from_le_bytes([bytes[offset + flag_offset], bytes[offset + flag_offset + 1]]);
            let cleared = flags & !0x0800;
            bytes[offset + flag_offset..offset + flag_offset + 2]
                .copy_from_slice(&cleared.to_le_bytes());
            offset += 4;
        }
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn context_menu_extracts_selected_file_folder_or_everything() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.zip");
        let file = File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("docs/readme.txt", options).unwrap();
        zip.write_all(b"hello docs").unwrap();
        zip.start_file("photo.txt", options).unwrap();
        zip.write_all(b"photo bytes").unwrap();
        zip.finish().unwrap();

        let mut session = open(path);
        let view = session.view();
        assert!(view.context_menu.is_none());
        let (_, _, rows, _) = table(&view);
        let photo = rows
            .iter()
            .find(|row| row.cells[0].as_ref() == "photo.txt")
            .unwrap()
            .id;
        let docs = rows
            .iter()
            .find(|row| row.cells[0].as_ref() == "docs")
            .unwrap()
            .id;

        let file_view = session.command(UiCommand::Context {
            control: "files".into(),
            item: photo,
        });
        let menu = file_view.context_menu.unwrap();
        assert_eq!(menu.items[0].label, "Extract Selected Files…");
        assert!(matches!(
            &menu.items[0].action,
            ContextMenuAction::PickDirectory { id, .. } if id == "extract_selected"
        ));
        let file_destination = dir.path().join("file-out");
        std::fs::create_dir(&file_destination).unwrap();
        let view = session.command(UiCommand::Export {
            id: "extract_selected".into(),
            destination: file_destination.clone(),
        });
        assert!(view.progress.is_some());
        let view = wait_for_job(&mut session);
        assert!(view.notice.unwrap().contains("Extracted 1 files"));
        assert_eq!(
            std::fs::read(file_destination.join("photo.txt")).unwrap(),
            b"photo bytes"
        );
        assert!(!file_destination.join("docs").exists());
        assert!(view.context_menu.is_none());

        let folder_view = session.command(UiCommand::Context {
            control: "files".into(),
            item: docs,
        });
        assert_eq!(
            folder_view.context_menu.unwrap().items[0].label,
            "Extract Selected Folder…"
        );
        let folder_destination = dir.path().join("folder-out");
        std::fs::create_dir(&folder_destination).unwrap();
        session.command(UiCommand::Export {
            id: "extract_selected".into(),
            destination: folder_destination.clone(),
        });
        let view = wait_for_job(&mut session);
        assert!(view.notice.unwrap().contains("Extracted 1 files"));
        assert_eq!(
            std::fs::read(folder_destination.join("docs/readme.txt")).unwrap(),
            b"hello docs"
        );
        assert!(!folder_destination.join("photo.txt").exists());

        let root_view = session.command(UiCommand::Context {
            control: "folders".into(),
            item: ROOT_ID,
        });
        assert_eq!(
            root_view.context_menu.unwrap().items[0].label,
            "Extract All…"
        );
        let all_destination = dir.path().join("all-out");
        std::fs::create_dir(&all_destination).unwrap();
        session.command(UiCommand::Export {
            id: "extract_selected".into(),
            destination: all_destination.clone(),
        });
        let view = wait_for_job(&mut session);
        assert!(view.notice.unwrap().contains("Extracted 2 files"));
        assert_eq!(
            std::fs::read(all_destination.join("sample/docs/readme.txt")).unwrap(),
            b"hello docs"
        );
        assert_eq!(
            std::fs::read(all_destination.join("sample/photo.txt")).unwrap(),
            b"photo bytes"
        );
        assert!(
            dir.path()
                .read_dir()
                .unwrap()
                .filter_map(Result::ok)
                .all(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    !name.contains(".arkex-drag-") && !name.contains(".arkex-extract-")
                })
        );
    }

    #[test]
    fn opens_zip_lists_folders_and_navigates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.zip");
        let file = File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("docs/readme.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"hello").unwrap();
        zip.start_file("photo.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"world!").unwrap();
        zip.finish().unwrap();

        let mut session = open(path);
        let view = session.view();
        assert_eq!(view.title, "sample.zip");
        let (control, columns, rows, _) = table(&view);
        assert_eq!(control, "files");
        assert_eq!(columns[0], "Name");
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .any(|row| row.cells[0].as_ref() == "docs" && row.icon == SemanticIcon::Folder)
        );
        assert!(rows.iter().any(|row| row.cells[0].as_ref() == "photo.txt"));
        let docs = rows
            .iter()
            .find(|row| row.cells[0].as_ref() == "docs")
            .unwrap()
            .id;
        let view = session.command(UiCommand::Activate {
            control: "files".into(),
            item: docs,
        });
        let (_, _, rows, _) = table(&view);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells[0].as_ref(), "readme.txt");
        assert_eq!(rows[0].cells[2].as_ref(), "5 B");
    }

    #[test]
    fn search_finds_nested_files_and_code_page_menu_changes_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.zip");
        let file = File::create(&path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let name = zip::write::SimpleFileOptions::default();
        zip.start_file("folder/readme.txt", name).unwrap();
        zip.write_all(b"x").unwrap();
        zip.finish().unwrap();

        let mut session = open(path);
        let view = session.command(UiCommand::Input {
            input: "names".into(),
            value: "readme".into(),
            submitted: false,
        });
        let (_, _, rows, _) = table(&view);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells[0].as_ref(), "readme.txt");
        assert!(view.toolbar.iter().any(|item| item.label == "Find"));
        assert!(view.menus.iter().any(|menu| menu.id == "code_pages"));
        let view = session.command(UiCommand::Choice {
            menu_id: "code_pages".into(),
            value: Some("utf-8".into()),
        });
        let (_, columns, _, _) = table(&view);
        assert_eq!(columns[0], "Name");
        let menu = view.menus.iter().find(|m| m.id == "code_pages").unwrap();
        assert!(
            menu.options
                .iter()
                .any(|option| option.label == "UTF-8" && option.selected)
        );
    }

    #[test]
    fn explicit_code_page_changes_displayed_name_and_selected_extraction() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("legacy-name.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        zip.start_file("旧.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"legacy payload").unwrap();
        zip.finish().unwrap();
        clear_zip_utf8_flags(&archive);

        let mut session = open(archive);
        let initial = session.view();
        let (_, _, rows, _) = table(&initial);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells[0].as_ref(), "旧.txt");
        let id = rows[0].id;

        let view = session.command(UiCommand::Choice {
            menu_id: "code_pages".into(),
            value: Some("windows-1252".into()),
        });
        let (_, _, rows, _) = table(&view);
        let decoded = rows[0].cells[0].to_string();
        assert_ne!(decoded, "旧.txt");
        assert!(decoded.ends_with(".txt"));
        let id_after = rows[0].id;
        assert_eq!(id_after, id);

        session.command(UiCommand::Select {
            control: "files".into(),
            item: id,
        });
        session.command(UiCommand::Context {
            control: "files".into(),
            item: id,
        });
        let destination = dir.path().join("chosen");
        std::fs::create_dir(&destination).unwrap();
        session.command(UiCommand::Export {
            id: "extract_selected".into(),
            destination: destination.clone(),
        });
        let view = wait_for_job(&mut session);
        assert!(view.notice.unwrap().contains("Extracted 1 files"));
        assert_eq!(
            std::fs::read_to_string(destination.join(&decoded)).unwrap(),
            "legacy payload"
        );

        let view = session.command(UiCommand::Choice {
            menu_id: "code_pages".into(),
            value: Some("utf-8".into()),
        });
        let (_, _, rows, _) = table(&view);
        assert_eq!(rows[0].cells[0].as_ref(), "旧.txt");
    }

    #[test]
    fn legacy_gb2312_names_decode_automatically_and_with_the_gb18030_code_page() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("gb2312-legacy.zip");
        let entries: [(&[u8], &[u8]); 2] = [
            (
                &[0xd6, 0xd0, 0xce, 0xc4, 0x2e, b't', b'x', b't'],
                b"cn root",
            ),
            (
                &[
                    0xd7, 0xca, 0xc1, 0xcf, b'/', 0xcb, 0xb5, 0xc3, 0xf7, 0x2e, b't', b'x', b't',
                ],
                b"cn nested",
            ),
        ];
        write_legacy_zip(&archive, &entries);

        // English UI has a Windows-1252 locale fallback, so correct Chinese names here prove
        // automatic mode guessed the encoding from the archive's raw filename bytes.
        let mut automatic = open_locale(archive.clone(), "en");
        let view = automatic.view();
        let (_, _, rows, _) = table(&view);
        assert_eq!(
            rows.iter()
                .map(|row| row.cells[0].as_ref())
                .collect::<Vec<_>>(),
            ["资料", "中文.txt"]
        );
        let folder = rows
            .iter()
            .find(|row| row.cells[0].as_ref() == "资料")
            .unwrap()
            .id;
        let view = automatic.command(UiCommand::Activate {
            control: "files".into(),
            item: folder,
        });
        assert_eq!(table(&view).2[0].cells[0].as_ref(), "说明.txt");
        let automatic_destination = dir.path().join("cn-auto");
        std::fs::create_dir(&automatic_destination).unwrap();
        let view = extract_visible_file(&mut automatic, "说明.txt", &automatic_destination);
        let notice = view.notice.clone().unwrap_or_default();
        assert_eq!(
            notice,
            arkex_plugin_archiver_metadata::text_with(
                "en",
                "preview.extracted",
                &[("count", "1".to_owned())],
            )
        );
        assert_eq!(
            std::fs::read(automatic_destination.join("说明.txt")).unwrap(),
            b"cn nested"
        );

        let mut manual = open_locale(archive, "en");
        let view = manual.command(UiCommand::Choice {
            menu_id: "code_pages".into(),
            value: Some("gb18030".into()),
        });
        let (_, _, rows, _) = table(&view);
        assert_eq!(
            rows.iter()
                .map(|row| row.cells[0].as_ref())
                .collect::<Vec<_>>(),
            ["资料", "中文.txt"]
        );
        let manual_destination = dir.path().join("cn-manual");
        std::fs::create_dir(&manual_destination).unwrap();
        let view = extract_visible_file(&mut manual, "中文.txt", &manual_destination);
        assert!(view.notice.unwrap().contains("Extracted 1 files"));
        assert_eq!(
            std::fs::read(manual_destination.join("中文.txt")).unwrap(),
            b"cn root"
        );
    }

    #[test]
    fn legacy_shift_jis_names_decode_automatically_and_with_the_shift_jis_code_page() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("shift-jis-legacy.zip");
        let entries: [(&[u8], &[u8]); 2] = [
            (
                &[0x93, 0xfa, 0x96, 0x7b, 0x8c, 0xea, 0x2e, b't', b'x', b't'],
                b"jp root",
            ),
            (
                &[
                    0x8e, 0x91, 0x97, 0xbf, b'/', 0x83, 0x74, 0x83, 0x40, 0x83, 0x43, 0x83, 0x8b,
                    0x2e, b't', b'x', b't',
                ],
                b"jp nested",
            ),
        ];
        write_legacy_zip(&archive, &entries);

        // English UI has a Windows-1252 locale fallback, so correct Japanese names here prove
        // automatic mode guessed the encoding from the archive's raw filename bytes.
        let mut automatic = open_locale(archive.clone(), "en");
        let view = automatic.view();
        let (_, _, rows, _) = table(&view);
        assert_eq!(
            rows.iter()
                .map(|row| row.cells[0].as_ref())
                .collect::<Vec<_>>(),
            ["資料", "日本語.txt"]
        );
        let folder = rows
            .iter()
            .find(|row| row.cells[0].as_ref() == "資料")
            .unwrap()
            .id;
        let view = automatic.command(UiCommand::Activate {
            control: "files".into(),
            item: folder,
        });
        assert_eq!(table(&view).2[0].cells[0].as_ref(), "ファイル.txt");
        let automatic_destination = dir.path().join("jp-auto");
        std::fs::create_dir(&automatic_destination).unwrap();
        let view = extract_visible_file(&mut automatic, "ファイル.txt", &automatic_destination);
        let notice = view.notice.clone().unwrap_or_default();
        assert_eq!(
            notice,
            arkex_plugin_archiver_metadata::text_with(
                "en",
                "preview.extracted",
                &[("count", "1".to_owned())],
            )
        );
        assert_eq!(
            std::fs::read(automatic_destination.join("ファイル.txt")).unwrap(),
            b"jp nested"
        );

        let mut manual = open_locale(archive, "en");
        let view = manual.command(UiCommand::Choice {
            menu_id: "code_pages".into(),
            value: Some("shift_jis".into()),
        });
        let (_, _, rows, _) = table(&view);
        assert_eq!(
            rows.iter()
                .map(|row| row.cells[0].as_ref())
                .collect::<Vec<_>>(),
            ["資料", "日本語.txt"]
        );
        let manual_destination = dir.path().join("jp-manual");
        std::fs::create_dir(&manual_destination).unwrap();
        let view = extract_visible_file(&mut manual, "日本語.txt", &manual_destination);
        assert!(view.notice.unwrap().contains("Extracted 1 files"));
        assert_eq!(
            std::fs::read(manual_destination.join("日本語.txt")).unwrap(),
            b"jp root"
        );
    }

    #[test]
    fn search_matches_entry_names_not_parent_folder_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("names.zip");
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.add_directory("folder/", options).unwrap();
        zip.start_file("folder/readme.txt", options).unwrap();
        zip.write_all(b"x").unwrap();
        zip.start_file("other.txt", options).unwrap();
        zip.write_all(b"y").unwrap();
        zip.finish().unwrap();

        let mut session = open(path);
        let view = session.command(UiCommand::Input {
            input: "names".into(),
            value: "FOLDER".into(),
            submitted: false,
        });
        let (_, _, rows, _) = table(&view);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells[0].as_ref(), "folder");
        assert_eq!(rows[0].icon, SemanticIcon::Folder);
    }

    #[test]
    fn export_writes_a_promised_file_and_folder_without_touching_source() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("drag.zip");
        let file = File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.add_directory("folder/", options).unwrap();
        zip.start_file("folder/a.txt", options).unwrap();
        zip.write_all(b"alpha").unwrap();
        zip.start_file("folder/b.txt", options).unwrap();
        zip.write_all(b"beta").unwrap();
        zip.finish().unwrap();

        let mut session = open(archive);
        let view = session.view();
        let folder_id = table(&view)
            .2
            .iter()
            .find(|row| row.cells[0].as_ref() == "folder")
            .unwrap()
            .id;
        let folder_destination = dir.path().join("Dragged Folder");
        session.export(&[folder_id], &folder_destination).unwrap();
        assert_eq!(
            std::fs::read_to_string(folder_destination.join("a.txt")).unwrap(),
            "alpha"
        );
        assert_eq!(
            std::fs::read_to_string(folder_destination.join("b.txt")).unwrap(),
            "beta"
        );
    }

    #[test]
    fn import_rewrites_zip_preserving_old_entries_and_skips_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("append.zip");
        let file = File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("existing.txt", options).unwrap();
        zip.write_all(b"old").unwrap();
        zip.start_file(".DS_Store", options).unwrap();
        zip.write_all(b"metadata").unwrap();
        zip.finish().unwrap();

        let input_dir = dir.path().join("incoming");
        std::fs::create_dir_all(input_dir.join("nested")).unwrap();
        let incoming = input_dir.join("new.txt");
        std::fs::write(&incoming, b"new").unwrap();
        std::fs::write(input_dir.join("nested/inside.txt"), b"inside").unwrap();
        let conflict = dir.path().join("existing.txt");
        std::fs::write(&conflict, b"conflict").unwrap();

        let mut session = open(archive.clone());
        let report = session
            .import(&[conflict, incoming, input_dir.join("nested")], None)
            .unwrap();
        assert!(report.pending);
        let conflict_view = wait_for_job(&mut session);
        assert!(
            conflict_view
                .prompt
                .as_ref()
                .unwrap()
                .id
                .starts_with("conflict:")
        );
        session.command(UiCommand::Prompt {
            id: conflict_view.prompt.as_ref().unwrap().id.clone(),
            answer: Some("skip".into()),
            input: None,
        });
        wait_for_job(&mut session);
        let mut check = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
        let mut old = String::new();
        check
            .by_name("existing.txt")
            .unwrap()
            .read_to_string(&mut old)
            .unwrap();
        assert_eq!(old, "old");
        let mut new_text = String::new();
        check
            .by_name("new.txt")
            .unwrap()
            .read_to_string(&mut new_text)
            .unwrap();
        assert_eq!(new_text, "new");
        assert!(check.by_name("nested/inside.txt").is_ok());
        let mut metadata = String::new();
        check
            .by_name(".DS_Store")
            .unwrap()
            .read_to_string(&mut metadata)
            .unwrap();
        assert_eq!(metadata, "metadata");
        assert!(
            !dir.path()
                .read_dir()
                .unwrap()
                .filter_map(Result::ok)
                .any(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    name.contains(".arkex-add-") || name.contains(".arkex-part-")
                })
        );
    }

    #[test]
    fn generic_export_command_extracts_all_into_a_host_chosen_folder() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("extract.zip");
        let file = File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("inside.txt", options).unwrap();
        zip.write_all(b"payload").unwrap();
        zip.finish().unwrap();

        let chosen = dir.path().join("chosen");
        std::fs::create_dir(&chosen).unwrap();
        let mut session = open(archive);
        let view = session.command(UiCommand::Export {
            id: "extract".into(),
            destination: chosen.clone(),
        });
        assert!(view.progress.is_some());
        for _ in 0..200 {
            if let Some(view) = session.poll()
                && view.progress.is_none()
            {
                assert!(view.notice.unwrap().contains("Extracted 1 files"));
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(session.job.is_none());
        assert_eq!(
            std::fs::read_to_string(chosen.join("extract").join("inside.txt")).unwrap(),
            "payload"
        );
        let _ = view;
    }

    #[test]
    fn context_extract_here_writes_selected_entry_beside_archive() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("sample.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("inside.txt", options).unwrap();
        zip.write_all(b"payload").unwrap();
        zip.finish().unwrap();
        let mut session = open(archive.clone());
        let initial = session.view();
        let (_, _, rows, _) = table(&initial);
        let id = rows[0].id;
        let view = session.command(UiCommand::Context {
            control: "files".into(),
            item: id,
        });
        assert_eq!(view.context_menu.unwrap().items[1].label, "Extract Here");
        let view = session.command(UiCommand::ContextAction {
            id: "extract_selected_here".into(),
        });
        assert!(view.progress.is_some());
        let view = wait_for_job(&mut session);
        assert!(view.notice.unwrap().contains("Extracted 1 files"));
        assert_eq!(
            std::fs::read(archive.parent().unwrap().join("inside.txt")).unwrap(),
            b"payload"
        );
    }

    #[test]
    fn import_accepts_a_directory_only_addition() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("folders.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        zip.start_file("existing.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"old").unwrap();
        zip.finish().unwrap();
        let incoming = dir.path().join("empty");
        std::fs::create_dir(&incoming).unwrap();

        let mut session = open(archive.clone());
        let report = session.import(&[incoming], None).unwrap();
        assert!(report.pending);
        wait_for_job(&mut session);
        let mut now = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
        assert!(now.by_name("empty/").unwrap().is_dir());
        assert!(now.by_name("existing.txt").is_ok());
    }

    #[test]
    fn cancel_requests_worker_stop_and_poll_reaches_terminal_state() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("large.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for index in 0..256 {
            zip.start_file(format!("many/{index:03}.txt"), options)
                .unwrap();
            zip.write_all(&vec![b'x'; 4096]).unwrap();
        }
        zip.finish().unwrap();
        let chosen = dir.path().join("chosen");
        std::fs::create_dir(&chosen).unwrap();
        let mut session = open(archive);
        let view = session.command(UiCommand::Export {
            id: "extract".into(),
            destination: chosen.clone(),
        });
        assert!(view.progress.is_some());
        assert!(session.cancel());
        for _ in 0..1000 {
            if let Some(view) = session.poll()
                && view.progress.is_none()
            {
                let notice = view.notice.unwrap();
                assert!(notice.contains("Extracted 256 files") || notice.contains("cancelled"));
                assert!(session.job.is_none());
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("cancelled extraction worker did not reach a terminal state");
    }

    #[test]
    fn a_second_extraction_request_never_replaces_the_active_job() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("busy.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("inside.txt", options).unwrap();
        zip.write_all(b"payload").unwrap();
        zip.finish().unwrap();
        let mut session = open(archive);
        let release = Arc::new(AtomicBool::new(false));
        let worker_release = Arc::clone(&release);
        let handle = std::thread::spawn(move || {
            while !worker_release.load(Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Ok(JobOutcome::Extracted(archive::ExtractSummary::default()))
        });
        let cancel = Arc::new(AtomicBool::new(false));
        session.job = Some(ExportJob {
            retry: operations::Pending::Reload,
            handle,
            cancel: Arc::clone(&cancel),
            done: Arc::new(AtomicU64::new(1)),
            total: Arc::new(AtomicU64::new(10)),
        });
        let chosen = dir.path().join("chosen");
        std::fs::create_dir(&chosen).unwrap();

        let view = session.command(UiCommand::Export {
            id: "extract".into(),
            destination: chosen.clone(),
        });
        assert_eq!(
            view.notice.as_deref(),
            Some("Another extraction is already running")
        );
        let progress = view.progress.unwrap();
        assert_eq!((progress.done, progress.total), (1, 10));
        assert!(Arc::ptr_eq(&session.job.as_ref().unwrap().cancel, &cancel));
        assert!(
            chosen.read_dir().unwrap().next().is_none(),
            "the rejected request must not create a destination"
        );

        release.store(true, Ordering::Release);
        wait_for_job(&mut session);
    }

    #[test]
    fn selecting_a_heic_entry_returns_a_native_decode_request() {
        let directory = tempfile::tempdir().unwrap();
        let archive = directory.path().join("photos.zip");
        let file = File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("sample.heic", options).unwrap();
        let fixture = include_bytes!("../tests/fixtures/sample.heic");
        zip.write_all(fixture).unwrap();
        zip.finish().unwrap();

        let mut session = open(archive);
        let view = session.view();
        let id = table(&view).2[0].id;
        let view = session.command(UiCommand::Select {
            control: "files".into(),
            item: id,
        });
        match image_state(&view) {
            ImagePreview::Native { bytes, hint } => {
                assert_eq!(bytes.as_slice(), fixture);
                assert_eq!(hint, "heic");
            }
            other => panic!("expected native decode request, got {other:?}"),
        }
    }

    #[test]
    fn import_respects_current_folder_and_failure_leaves_original_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let archive = directory.path().join("folder-add.zip");
        let file = File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.add_directory("folder/", options).unwrap();
        zip.start_file("folder/old.txt", options).unwrap();
        zip.write_all(b"old").unwrap();
        zip.finish().unwrap();
        let original = std::fs::read(&archive).unwrap();

        let mut session = open(archive.clone());
        let folder_id = table(&session.view())
            .2
            .iter()
            .find(|row| row.cells[0].as_ref() == "folder")
            .unwrap()
            .id;
        let view = session.command(UiCommand::Select {
            control: "folders".into(),
            item: folder_id,
        });
        assert_eq!(
            table(&view)
                .2
                .iter()
                .map(|row| row.cells[0].as_ref())
                .collect::<Vec<_>>(),
            ["old.txt"]
        );
        let dropped = directory.path().join("new.txt");
        std::fs::write(&dropped, b"new").unwrap();
        let report = session.import(&[dropped], Some(folder_id)).unwrap();
        assert!(report.pending);
        wait_for_job(&mut session);
        let mut archive_now = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
        assert!(archive_now.by_name("folder/new.txt").is_ok());

        let after_success = std::fs::read(&archive).unwrap();
        let missing = directory.path().join("does-not-exist.txt");
        assert!(session.import(&[missing], Some(folder_id)).is_err());
        assert_eq!(std::fs::read(&archive).unwrap(), after_success);
        assert_ne!(after_success, original);
        assert!(
            !directory
                .path()
                .read_dir()
                .unwrap()
                .filter_map(Result::ok)
                .any(|entry| entry.file_name().to_string_lossy().contains(".arkex-add-"))
        );
    }

    #[test]
    fn control_characters_in_entry_names_render_on_one_line_and_extract_raw_name() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("weird\nname\there.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("inside.txt", options).unwrap();
        zip.write_all(b"ok").unwrap();
        zip.finish().unwrap();

        let session = open(archive);
        let initial = session.view();
        assert_eq!(initial.title, "weird name here.zip");
        assert_eq!(session.node(ROOT_ID).unwrap().name, "weird\nname\there.zip");

        let raw = Node {
            id: 99,
            path: "dir/two\nlines\there.txt".into(),
            lower_name: "two\nlines\there.txt".into(),
            name: "two\nlines\there.txt".into(),
            is_dir: false,
            compressed_size: Some(2),
            original_size: 2,
            modified: None,
            cells: Vec::new(),
        };
        let cells = session.cells_for(&raw);
        assert_eq!(cells[0].as_ref(), "two lines here.txt");
    }
}
