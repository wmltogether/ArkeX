//! The bundled archive previewer extension.
//!
//! The archive engine stays in `arke-core`; this library owns only previewer state and behavior.
//! It runs inside one `arkex` extension-host process and draws no UI itself.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::SystemTime;

use arke_core::archive::{
    self, ArchiveItem, ArchiveKind, ArchiveListing, ExtractOptions, ExtractProgress,
};
use arke_extension_api::{
    BUILD_STAMP, ContextMenuAction, ContextMenuItem, ContextMenuView, DropTarget, Extension,
    ExtensionError, ExtensionSession, ImageFormat, ImagePreview, MenuOption, MenuView,
    MutationReport, OpenRequest, ProgressView, SearchInput, SemanticIcon, SplitAxis, TableRow,
    ToolbarAction, ToolbarItem, TreeNode, UiCommand, ViewNode, WindowView,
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
    entry_index: Option<usize>,
    cells: Vec<arke_extension_api::UiText>,
}

struct CachedZip {
    archive: zip::ZipArchive<File>,
    len: u64,
    modified: Option<SystemTime>,
}

struct ExportJob {
    handle: std::thread::JoinHandle<Result<JobOutcome, String>>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
}

enum JobOutcome {
    Extracted(u64),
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
    zip_cache: Option<CachedZip>,
    job: Option<ExportJob>,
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
            zip_cache: None,
            job: None,
        };
        session.reload()?;
        Ok(session)
    }

    fn reload(&mut self) -> Result<(), ExtensionError> {
        self.zip_cache = None;
        self.detected_code_page = if self.kind == ArchiveKind::Zip {
            detect_zip_code_page(&self.target)
        } else {
            None
        };
        let selected_path = self
            .selected_row
            .and_then(|id| self.node(id))
            .map(|n| n.path.clone());
        let current_path = self.node(self.current_folder).map(|n| n.path.clone());
        let decode = |bytes: &[u8]| {
            decode_name(
                bytes,
                self.code_page.as_deref(),
                self.detected_code_page,
                &self.locale,
            )
        };
        let listing = archive::list_path(self.kind, &self.target, MAX_ENTRIES, &decode)
            .map_err(|error| ExtensionError::new(error.to_string()))?
            .into_tree_order();
        self.listing = listing;
        self.build_nodes();
        self.current_folder = current_path
            .and_then(|p| self.path_to_id.get(&p).copied())
            .unwrap_or(ROOT_ID);
        self.selected_row = selected_path
            .and_then(|p| self.path_to_id.get(&p).copied())
            .filter(|id| self.node(*id).is_some_and(|node| !node.is_dir));
        self.notice = (!self.listing.complete).then(|| self.text("preview.listing_truncated"));
        if self.kind == ArchiveKind::Zip {
            let _ = self.zip_cache()?;
        }
        Ok(())
    }

    fn zip_cache(&mut self) -> Result<&mut zip::ZipArchive<File>, ExtensionError> {
        let metadata = std::fs::metadata(&self.target)
            .map_err(|error| ExtensionError::new(error.to_string()))?;
        let len = metadata.len();
        let modified = metadata.modified().ok();
        let valid = self
            .zip_cache
            .as_ref()
            .is_some_and(|cache| cache.len == len && cache.modified == modified);
        if !valid {
            let file =
                File::open(&self.target).map_err(|error| ExtensionError::new(error.to_string()))?;
            let archive = zip::ZipArchive::new(file)
                .map_err(|error| ExtensionError::new(error.to_string()))?;
            self.zip_cache = Some(CachedZip {
                archive,
                len,
                modified,
            });
        }
        self.zip_cache
            .as_mut()
            .map(|cache| &mut cache.archive)
            .ok_or_else(|| ExtensionError::new("ZIP cache is unavailable"))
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
            entry_index: None,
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
                entry_index,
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
                entry_index,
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
            node.name.clone().into(),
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
            self.search.clear();
            self.image = ImagePreview::Empty;
            true
        } else {
            self.select(id)
        }
    }

    fn load_image(&mut self, node: &Node) -> ImagePreview {
        let format = image_format(&node.name);
        let Some(format) = format else {
            return ImagePreview::Empty;
        };
        if self.kind != ArchiveKind::Zip {
            return ImagePreview::Error(self.text("preview.zip_images_only"));
        }
        let extension = Path::new(&node.name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let too_large = self.text("preview.image_too_large");
        let open_failed = self.text("preview.open_failed");
        let zip = match self.zip_cache() {
            Ok(zip) => zip,
            Err(error) => return ImagePreview::Error(error.message),
        };
        let Some(entry_index) = node.entry_index else {
            return ImagePreview::Error(open_failed);
        };
        let mut entry = match zip.by_index(entry_index) {
            Ok(entry) => entry,
            Err(error) => return ImagePreview::Error(error.to_string()),
        };
        if entry.size() > MAX_IMAGE_BYTES {
            return ImagePreview::Error(too_large);
        }
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        if let Err(error) = entry
            .by_ref()
            .take(MAX_IMAGE_BYTES + 1)
            .read_to_end(&mut bytes)
        {
            return ImagePreview::Error(error.to_string());
        }
        if bytes.len() as u64 > MAX_IMAGE_BYTES {
            return ImagePreview::Error(too_large);
        }
        if extension == "heic" || extension == "heif" {
            return ImagePreview::Native {
                bytes,
                hint: extension,
            };
        }
        ImagePreview::Ready { bytes, format }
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
        let node = self.context_item.and_then(|id| self.node(id))?;
        let key = if node.id == ROOT_ID {
            "preview.context_extract_all"
        } else if node.is_dir {
            "preview.context_extract_folder"
        } else {
            "preview.context_extract_file"
        };
        Some(ContextMenuView {
            items: vec![
                ContextMenuItem {
                    id: "extract_selected".into(),
                    label: self.text(key),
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
            ],
        })
    }

    fn progress_view(&self) -> Option<ProgressView> {
        let job = self.job.as_ref()?;
        Some(ProgressView {
            label: self.text("preview.extracting"),
            done: job.done.load(Ordering::Relaxed),
            total: job.total.load(Ordering::Relaxed),
        })
    }

    fn start_extract_job(&mut self, parent: &Path) -> Result<(), ExtensionError> {
        if self.job.is_some() {
            return Err(ExtensionError::new(self.text("preview.busy")));
        }
        let stem = self
            .target
            .file_stem()
            .map_or_else(|| "Archive".into(), |n| n.to_string_lossy().into_owned());
        let destination = unique_folder(parent, &stem);
        let target = self.target.clone();
        let kind = self.kind;
        let code_page = self.code_page.clone();
        let detected_code_page = self.detected_code_page;
        let locale = self.locale.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicU64::new(0));
        let total = Arc::new(AtomicU64::new(0));
        let worker_cancel = Arc::clone(&cancel);
        let worker_done = Arc::clone(&done);
        let worker_total = Arc::clone(&total);
        let handle = std::thread::spawn(move || {
            let decode = |bytes: &[u8]| {
                decode_name(bytes, code_page.as_deref(), detected_code_page, &locale)
            };
            let local_time = |_| None;
            let progress = |p: ExtractProgress| {
                worker_done.store(p.done, Ordering::Relaxed);
                worker_total.store(p.total, Ordering::Relaxed);
            };
            let summary = archive::extract(
                &target,
                &destination,
                kind,
                &ExtractOptions {
                    cancel: worker_cancel.as_ref(),
                    progress: &progress,
                    decode_legacy: &decode,
                    local_time: &local_time,
                    password: None,
                    workers: std::thread::available_parallelism()
                        .map_or(1, std::num::NonZeroUsize::get),
                },
            );
            match summary {
                Ok(summary) if summary.cancelled => Ok(JobOutcome::Cancelled),
                Ok(summary) => Ok(JobOutcome::Extracted(summary.files)),
                Err(error) => Err(error.to_string()),
            }
        });
        self.job = Some(ExportJob {
            handle,
            cancel,
            done,
            total,
        });
        Ok(())
    }

    fn start_extract_entry_job(
        &mut self,
        node: &Node,
        destination: PathBuf,
    ) -> Result<(), ExtensionError> {
        if self.job.is_some() {
            return Err(ExtensionError::new(self.text("preview.busy")));
        }
        if self.kind != ArchiveKind::Zip {
            return Err(ExtensionError::new(self.text("preview.zip_drag_only")));
        }
        if destination.exists() {
            return Err(ExtensionError::new(self.text("preview.destination_exists")));
        }
        let parent = destination
            .parent()
            .ok_or_else(|| ExtensionError::new(self.text("preview.destination_no_parent")))?
            .to_path_buf();
        let staging = parent.join(format!(
            ".arkex-extract-{}-{}-{}.tmp",
            std::process::id(),
            node.id,
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let target = self.target.clone();
        let node = node.clone();
        let nodes = self.nodes.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicU64::new(0));
        let total = Arc::new(AtomicU64::new(extract_entry_total(&nodes, &node)));
        let worker_cancel = Arc::clone(&cancel);
        let worker_done = Arc::clone(&done);
        let handle = std::thread::spawn(move || {
            let result = (|| -> Result<JobOutcome, String> {
                let file = File::open(&target).map_err(|error| error.to_string())?;
                let mut archive = zip::ZipArchive::new(file).map_err(|error| error.to_string())?;
                let cancelled = internal_materialize(
                    &mut archive,
                    &nodes,
                    &node,
                    &staging,
                    Some(&worker_cancel),
                    &|copied| {
                        worker_done.store(copied, Ordering::Relaxed);
                    },
                )?;
                if cancelled {
                    return Ok(JobOutcome::Cancelled);
                }
                std::fs::rename(&staging, &destination).map_err(|error| error.to_string())?;
                Ok(JobOutcome::Extracted(if node.is_dir {
                    nodes
                        .iter()
                        .filter(|candidate| {
                            !candidate.is_dir
                                && candidate.path.starts_with(&format!("{}/", node.path))
                        })
                        .count() as u64
                } else {
                    1
                }))
            })();
            if !matches!(result, Ok(JobOutcome::Extracted(_))) {
                remove_staged_path(&staging);
            }
            result
        });
        self.job = Some(ExportJob {
            handle,
            cancel,
            done,
            total,
        });
        Ok(())
    }

    fn start_context_extract_job(&mut self, destination: &Path) -> Result<(), ExtensionError> {
        let node = self
            .context_item
            .and_then(|id| self.node(id).cloned())
            .ok_or_else(|| ExtensionError::new(self.text("preview.one_entry_expected")))?;
        if node.id == ROOT_ID {
            self.start_extract_job(destination)
        } else {
            let target = destination.join(&node.name);
            self.start_extract_entry_job(&node, target)
        }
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
                label: node.name.clone(),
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
        let title = self
            .nodes
            .first()
            .map_or_else(|| "Archive".into(), |node| node.name.clone());
        let search = self.search.trim().to_owned();
        let selected_node = self.selected_row.and_then(|id| self.node(id));
        let status_left = if search.is_empty() {
            selected_node.map_or_else(
                || self.text("preview.no_selection"),
                |node| {
                    format!(
                        "{}  ·  {}",
                        node.name,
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
            drag_sources: vec!["files".into()],
            drop_target: Some(DropTarget {
                container: Some(self.current_folder),
            }),
            context_menu: self.context_menu(),
            progress: self.progress_view(),
        }
    }

    fn command(&mut self, command: UiCommand) -> WindowView {
        match command {
            UiCommand::Toolbar { id } => {
                if id == "refresh"
                    && let Err(error) = self.reload()
                {
                    self.notice = Some(error.message);
                }
            }
            UiCommand::Select { control, item } => match control.as_str() {
                "folders" => {
                    if self.nodes.iter().any(|node| node.id == item && node.is_dir) {
                        self.current_folder = item;
                        self.selected_row = None;
                        self.search.clear();
                        self.image = ImagePreview::Empty;
                    }
                }
                "files" => {
                    self.select(item);
                }
                _ => {}
            },
            UiCommand::Activate { control, item } => {
                if control == "files" {
                    self.open_row(item);
                }
            }
            UiCommand::Input { input, value, .. } => {
                if input == "names" {
                    self.search = value;
                }
            }
            UiCommand::Choice { menu_id, value } => {
                if menu_id == "code_pages" {
                    self.code_page = value.filter(|id| id != "auto");
                    if let Err(error) = self.reload() {
                        self.notice = Some(error.message);
                    }
                }
            }
            UiCommand::Export { id, destination } => {
                if id == "extract" {
                    let result = self.start_extract_job(&destination);
                    if let Err(error) = result {
                        self.notice = Some(error.message);
                    } else {
                        self.notice = None;
                    }
                } else if id == "extract_selected" {
                    match self.start_context_extract_job(&destination) {
                        Ok(()) => {
                            self.context_item = None;
                            self.notice = None;
                        }
                        Err(error) => {
                            self.notice = Some(error.message);
                        }
                    }
                }
            }
            UiCommand::Context { control, item } => {
                if control == "folders"
                    && self.nodes.iter().any(|node| node.id == item && node.is_dir)
                {
                    self.current_folder = item;
                    self.selected_row = None;
                    self.search.clear();
                    self.image = ImagePreview::Empty;
                    self.context_item = Some(item);
                } else if self.select(item) {
                    self.context_item = Some(item);
                }
            }
            UiCommand::Cancel => {
                self.cancel();
            }
            UiCommand::ContextAction { id } if id == "extract_selected_here" => {
                let Some(parent) = self.target.parent().map(Path::to_path_buf) else {
                    self.notice = Some(self.text("preview.destination_no_parent"));
                    return self.view();
                };
                match self.start_context_extract_job(&parent) {
                    Ok(()) => {
                        self.context_item = None;
                        self.notice = None;
                    }
                    Err(error) => self.notice = Some(error.message),
                }
            }
            UiCommand::ContextAction { .. } => {}
        }
        self.view()
    }

    fn poll(&mut self) -> Option<WindowView> {
        let finished = self.job.as_ref()?.handle.is_finished();
        if finished {
            let job = self.job.take()?;
            match job.handle.join() {
                Ok(Ok(JobOutcome::Extracted(count))) => {
                    self.notice = Some(arkex_plugin_archiver_metadata::text_with(
                        &self.locale,
                        "preview.extracted",
                        &[("count", count.to_string())],
                    ));
                }
                Ok(Ok(JobOutcome::Cancelled)) => self.notice = Some(self.text("preview.cancelled")),
                Ok(Err(error)) => self.notice = Some(error),
                Err(_) => self.notice = Some(self.text("preview.extract_failed")),
            }
            return Some(self.view());
        }
        Some(self.view())
    }

    fn cancel(&mut self) -> bool {
        let Some(job) = self.job.as_ref() else {
            return false;
        };
        job.cancel.store(true, Ordering::Release);
        true
    }

    fn export(&mut self, item_ids: &[u64], destination: &Path) -> Result<(), ExtensionError> {
        if self.kind != ArchiveKind::Zip {
            return Err(ExtensionError::new(self.text("preview.zip_drag_only")));
        }
        if destination.exists() {
            return Err(ExtensionError::new(self.text("preview.destination_exists")));
        }
        let selected: Vec<Node> = item_ids
            .iter()
            .filter_map(|id| self.node(*id).cloned())
            .collect();
        if selected.len() != 1 {
            return Err(ExtensionError::new(self.text("preview.one_entry_expected")));
        }
        let node = &selected[0];
        let parent = destination
            .parent()
            .ok_or_else(|| ExtensionError::new(self.text("preview.destination_no_parent")))?;
        let staging = parent.join(format!(".arkex-drag-{}-{}", std::process::id(), node.id));
        if staging.exists() {
            let _ = if staging.is_dir() {
                std::fs::remove_dir_all(&staging)
            } else {
                std::fs::remove_file(&staging)
            };
        }
        let result = (|| -> Result<(), String> {
            let Some(cache) = self.zip_cache.as_mut() else {
                return Err(self.text("preview.open_failed"));
            };
            internal_materialize(
                &mut cache.archive,
                &self.nodes,
                node,
                &staging,
                None,
                &|_| {},
            )?;
            std::fs::rename(&staging, destination).map_err(|e| e.to_string())?;
            Ok(())
        })();
        if result.is_err() {
            let _ = if staging.is_dir() {
                std::fs::remove_dir_all(&staging)
            } else {
                std::fs::remove_file(&staging)
            };
        }
        result.map_err(ExtensionError::new)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "transactional archive import keeps preflight, rewrite, verification and commit together"
    )]
    fn import(
        &mut self,
        inputs: &[PathBuf],
        container: Option<u64>,
    ) -> Result<MutationReport, ExtensionError> {
        let folder_id = container.unwrap_or(ROOT_ID);
        if self.kind != ArchiveKind::Zip {
            return Err(ExtensionError::new(self.text("preview.zip_add_only")));
        }
        let prefix = if folder_id == ROOT_ID {
            String::new()
        } else {
            self.nodes
                .iter()
                .find(|node| node.id == folder_id && node.is_dir)
                .map(|node| format!("{}/", node.path))
                .ok_or_else(|| ExtensionError::new(self.text("preview.target_folder_missing")))?
        };
        let mut additions = Vec::new();
        for input in inputs {
            let Some(name) = input.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.is_empty() || name == "." || name == ".." {
                continue;
            }
            collect_addition(input, format!("{prefix}{name}"), &mut additions)?;
        }
        // Release the read cache before any archive replacement so Windows can rename the file.
        self.zip_cache = None;
        let source = File::open(&self.target).map_err(|e| ExtensionError::new(e.to_string()))?;
        let mut archive =
            zip::ZipArchive::new(source).map_err(|e| ExtensionError::new(e.to_string()))?;
        let mut occupied: std::collections::HashSet<String> = self
            .nodes
            .iter()
            .skip(1)
            .map(|node| node.path.clone())
            .collect();
        let mut skipped = 0u64;
        additions.retain(|entry| {
            let key = entry.archive_path.trim_end_matches('/');
            if occupied.contains(key) {
                skipped += 1;
                return false;
            }
            occupied.insert(key.to_owned());
            true
        });
        if additions.is_empty() {
            return Ok(MutationReport { added: 0, skipped });
        }
        let temp = self.target.with_file_name(format!(
            ".{}.arkex-add-{}.tmp",
            self.target
                .file_name()
                .map_or_else(|| "archive".into(), |n| n.to_string_lossy().into_owned()),
            std::process::id()
        ));
        let _ = std::fs::remove_file(&temp);
        let result = (|| -> Result<MutationReport, String> {
            let output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
                .map_err(|e| e.to_string())?;
            let mut writer = zip::ZipWriter::new(output);
            for index in 0..archive.len() {
                let entry = archive.by_index_raw(index).map_err(|e| e.to_string())?;
                if entry.encrypted() {
                    return Err(self.text("preview.encrypted_add_unsupported"));
                }
                writer.raw_copy_file(entry).map_err(|e| e.to_string())?;
            }
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            let mut prepared = PreparedAppend::compress(&temp, &additions)?;
            for entry in &additions {
                if entry.source.is_none() {
                    writer
                        .add_directory(format!("{}/", entry.archive_path), options)
                        .map_err(|e| e.to_string())?;
                } else {
                    let &(worker, index) = prepared
                        .locations
                        .get(&entry.archive_path)
                        .ok_or_else(|| "Prepared append entry is missing".to_owned())?;
                    let compressed = prepared.archives[worker]
                        .by_index_raw(index)
                        .map_err(|e| e.to_string())?;
                    writer
                        .raw_copy_file_rename(compressed, entry.archive_path.clone())
                        .map_err(|e| e.to_string())?;
                }
            }
            prepared.cleanup();
            let output = writer.finish().map_err(|e| e.to_string())?;
            output.sync_all().map_err(|e| e.to_string())?;
            let original_permissions = std::fs::metadata(&self.target)
                .ok()
                .map(|meta| meta.permissions());
            if let Some(permissions) = original_permissions {
                let _ = output.set_permissions(permissions);
            }
            drop(output);
            verify_rewritten(&temp, archive.len(), &additions)?;
            replace_archive(&temp, &self.target).map_err(|e| e.to_string())?;
            Ok(MutationReport {
                added: additions.len() as u64,
                skipped,
            })
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        let report = result.map_err(ExtensionError::new)?;
        self.reload()?;
        self.notice = Some(arkex_plugin_archiver_metadata::text_with(
            &self.locale,
            "preview.added",
            &[("count", report.added.to_string())],
        ));
        Ok(report)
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

struct Addition {
    archive_path: String,
    source: Option<PathBuf>,
}

fn verify_rewritten(path: &Path, old_entries: usize, additions: &[Addition]) -> Result<(), String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|error| error.to_string())?;
    let expected = old_entries
        .checked_add(additions.len())
        .ok_or_else(|| "Rewritten archive entry count overflowed".to_owned())?;
    if archive.len() != expected {
        return Err(format!(
            "Rewritten archive has {} entries; expected {expected}",
            archive.len()
        ));
    }
    for addition in additions {
        let Some(source) = addition.source.as_ref() else {
            let directory = format!("{}/", addition.archive_path);
            let entry = archive
                .by_name(&directory)
                .map_err(|error| format!("{directory}: {error}"))?;
            if !entry.is_dir() {
                return Err(format!("{directory} is not a directory entry"));
            }
            continue;
        };
        let entry = archive
            .by_name(&addition.archive_path)
            .map_err(|error| format!("{}: {error}", addition.archive_path))?;
        let mut written = std::io::BufReader::new(entry);
        let mut original =
            std::io::BufReader::new(File::open(source).map_err(|error| error.to_string())?);
        loop {
            let expected = original.fill_buf().map_err(|error| error.to_string())?;
            let actual = written.fill_buf().map_err(|error| error.to_string())?;
            if expected.is_empty() || actual.is_empty() {
                if expected.len() != actual.len() {
                    return Err(format!(
                        "{} does not match its source after rewriting",
                        addition.archive_path
                    ));
                }
                break;
            }
            let compared = expected.len().min(actual.len());
            if expected[..compared] != actual[..compared] {
                return Err(format!(
                    "{} does not match its source after rewriting",
                    addition.archive_path
                ));
            }
            original.consume(compared);
            written.consume(compared);
        }
    }
    Ok(())
}

fn collect_addition(
    path: &Path,
    archive_path: String,
    out: &mut Vec<Addition>,
) -> Result<(), ExtensionError> {
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(arke_core::entry::is_archive_junk)
    {
        return Ok(());
    }
    let metadata =
        std::fs::symlink_metadata(path).map_err(|e| ExtensionError::new(e.to_string()))?;
    if metadata.file_type().is_symlink() {
        return Ok(());
    }
    if metadata.is_dir() {
        out.push(Addition {
            archive_path: archive_path.clone(),
            source: None,
        });
        let mut children = std::fs::read_dir(path)
            .map_err(|e| ExtensionError::new(e.to_string()))?
            .filter_map(Result::ok)
            .collect::<Vec<_>>();
        children.sort_by_key(std::fs::DirEntry::file_name);
        for child in children {
            let Some(name) = child.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            collect_addition(&child.path(), format!("{archive_path}/{name}"), out)?;
        }
        return Ok(());
    }
    if metadata.is_file() {
        out.push(Addition {
            archive_path,
            source: Some(path.to_path_buf()),
        });
    }
    Ok(())
}

fn internal_materialize<R: Read + std::io::Seek>(
    zip: &mut zip::ZipArchive<R>,
    nodes: &[Node],
    node: &Node,
    staging: &Path,
    cancel: Option<&AtomicBool>,
    on_bytes: &dyn Fn(u64),
) -> Result<bool, String> {
    let mut copied = 0u64;
    if node.is_dir {
        std::fs::create_dir_all(staging).map_err(|e| e.to_string())?;
        let prefix = format!("{}/", node.path);
        let mut descendants: Vec<&Node> = nodes
            .iter()
            .filter(|candidate| candidate.path.starts_with(&prefix))
            .collect();
        descendants.sort_by(|a, b| a.path.cmp(&b.path));
        for child in descendants {
            let relative = child.path.strip_prefix(&prefix).unwrap_or(&child.path);
            if relative.is_empty()
                || relative
                    .split('/')
                    .any(|part| part.is_empty() || part == "." || part == "..")
            {
                continue;
            }
            let target = staging.join(relative);
            if child.is_dir {
                std::fs::create_dir_all(&target).map_err(|e| e.to_string())?;
                continue;
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let index = child
                .entry_index
                .ok_or_else(|| format!("{}: missing zip entry index", child.name))?;
            let mut entry = zip
                .by_index(index)
                .map_err(|e| format!("{}: {e}", child.name))?;
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map_err(|e| e.to_string())?;
            if copy_entry(&mut entry, &mut output, cancel, &mut copied, on_bytes)? {
                return Ok(true);
            }
        }
    } else {
        let index = node
            .entry_index
            .ok_or_else(|| format!("{}: missing zip entry index", node.name))?;
        let mut entry = zip
            .by_index(index)
            .map_err(|e| format!("{}: {e}", node.name))?;
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(staging)
            .map_err(|e| e.to_string())?;
        if copy_entry(&mut entry, &mut output, cancel, &mut copied, on_bytes)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn copy_entry(
    reader: &mut impl Read,
    writer: &mut impl std::io::Write,
    cancel: Option<&AtomicBool>,
    copied: &mut u64,
    on_bytes: &dyn Fn(u64),
) -> Result<bool, String> {
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        if cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)) {
            return Ok(true);
        }
        let read = reader
            .read(&mut buffer)
            .map_err(|error| error.to_string())?;
        if read == 0 {
            return Ok(false);
        }
        writer
            .write_all(&buffer[..read])
            .map_err(|error| error.to_string())?;
        *copied = copied.saturating_add(read as u64);
        on_bytes(*copied);
    }
}

fn extract_entry_total(nodes: &[Node], node: &Node) -> u64 {
    if !node.is_dir {
        return node.original_size;
    }
    let prefix = format!("{}/", node.path);
    nodes
        .iter()
        .filter(|candidate| !candidate.is_dir && candidate.path.starts_with(&prefix))
        .fold(0u64, |total, candidate| {
            total.saturating_add(candidate.original_size)
        })
}

fn remove_staged_path(path: &Path) {
    let _ = match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(_) => Ok(()),
    };
}

struct PreparedAppend {
    archives: Vec<zip::ZipArchive<File>>,
    locations: HashMap<String, (usize, usize)>,
    temps: Vec<PathBuf>,
}

impl PreparedAppend {
    #[expect(
        clippy::too_many_lines,
        reason = "parallel compression, joining every worker and cleaning all part files on failure stay in one transaction"
    )]
    fn compress(final_temp: &Path, additions: &[Addition]) -> Result<Self, String> {
        let parent = final_temp
            .parent()
            .ok_or_else(|| "Archive has no parent directory".to_owned())?;
        let jobs: Vec<(String, PathBuf)> = additions
            .iter()
            .filter_map(|entry| {
                entry
                    .source
                    .as_ref()
                    .map(|source| (entry.archive_path.clone(), source.clone()))
            })
            .collect();
        if jobs.is_empty() {
            return Ok(Self {
                archives: Vec::new(),
                locations: HashMap::new(),
                temps: Vec::new(),
            });
        }
        let workers = std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .min(jobs.len())
            .max(1);
        let chunk = jobs.len().div_ceil(workers);
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let mut handles = Vec::new();
        let mut temps = Vec::with_capacity(workers);
        for (worker, slice) in jobs.chunks(chunk).enumerate() {
            let slice = slice.to_vec();
            let temp = parent.join(format!(
                ".arkex-part-{}-{nonce}-{worker}.tmp",
                std::process::id()
            ));
            temps.push(temp.clone());
            handles.push(std::thread::spawn(
                move || -> Result<Vec<(String, usize)>, String> {
                    let output = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&temp)
                        .map_err(|e| e.to_string())?;
                    let mut zip = zip::ZipWriter::new(output);
                    let options = zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated);
                    let mut names = Vec::with_capacity(slice.len());
                    for (index, (name, source)) in slice.into_iter().enumerate() {
                        zip.start_file(index.to_string(), options)
                            .map_err(|e| e.to_string())?;
                        let mut input = File::open(&source).map_err(|e| e.to_string())?;
                        std::io::copy(&mut input, &mut zip).map_err(|e| e.to_string())?;
                        names.push((name, index));
                    }
                    zip.finish().map_err(|e| e.to_string())?;
                    Ok(names)
                },
            ));
        }
        let mut archives = Vec::new();
        let mut locations = HashMap::new();
        let mut failure = None;
        for (worker, handle) in handles.into_iter().enumerate() {
            let joined = match handle.join() {
                Ok(Ok(names)) => Ok(names),
                Ok(Err(error)) => Err(error),
                Err(_) => Err("Append compression worker panicked".to_owned()),
            };
            match joined {
                Ok(names) if failure.is_none() => {
                    let opened = File::open(&temps[worker])
                        .map_err(|error| error.to_string())
                        .and_then(|file| {
                            zip::ZipArchive::new(file).map_err(|error| error.to_string())
                        });
                    match opened {
                        Ok(archive) => {
                            let worker = archives.len();
                            archives.push(archive);
                            for (name, index) in names {
                                locations.insert(name, (worker, index));
                            }
                        }
                        Err(error) => failure = Some(error),
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    if failure.is_none() {
                        failure = Some(error);
                    }
                }
            }
        }
        if let Some(error) = failure {
            archives.clear();
            for temp in &temps {
                let _ = std::fs::remove_file(temp);
            }
            return Err(error);
        }
        Ok(Self {
            archives,
            locations,
            temps,
        })
    }

    fn cleanup(mut self) {
        self.archives.clear();
        for temp in self.temps.drain(..) {
            let _ = std::fs::remove_file(temp);
        }
    }
}

impl Drop for PreparedAppend {
    fn drop(&mut self) {
        self.archives.clear();
        for temp in &self.temps {
            let _ = std::fs::remove_file(temp);
        }
    }
}

fn replace_archive(temp: &Path, target: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let backup = target.with_file_name(format!(
            ".{}.arkex-backup-{}.tmp",
            target
                .file_name()
                .map_or_else(|| "archive".into(), |n| n.to_string_lossy().into_owned()),
            std::process::id()
        ));
        let _ = std::fs::remove_file(&backup);
        std::fs::rename(target, &backup)?;
        match std::fs::rename(temp, target) {
            Ok(()) => {
                let _ = std::fs::remove_file(&backup);
                Ok(())
            }
            Err(error) => {
                let _ = std::fs::rename(&backup, target);
                Err(error)
            }
        }
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(temp, target)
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
            target: path,
            locale: locale.into(),
            contribution: "arkex-plugin-archiver:archive".into(),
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
        assert_eq!(report.added, 3, "new file, nested folder, nested file");
        assert_eq!(report.skipped, 1);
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
        assert_eq!((report.added, report.skipped), (1, 0));
        let mut now = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
        assert!(now.by_name("empty/").unwrap().is_dir());
        assert!(now.by_name("existing.txt").is_ok());
    }

    #[test]
    fn failed_parallel_preparation_removes_every_part_file() {
        let dir = tempfile::tempdir().unwrap();
        let additions = vec![
            Addition {
                archive_path: "first.txt".into(),
                source: Some(dir.path().join("missing-first.txt")),
            },
            Addition {
                archive_path: "second.txt".into(),
                source: Some(dir.path().join("missing-second.txt")),
            },
        ];
        let result = PreparedAppend::compress(&dir.path().join(".final.tmp"), &additions);
        assert!(result.is_err());
        assert!(
            dir.path()
                .read_dir()
                .unwrap()
                .filter_map(Result::ok)
                .all(|entry| !entry.file_name().to_string_lossy().contains(".arkex-part-"))
        );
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
            Ok(JobOutcome::Extracted(0))
        });
        let cancel = Arc::new(AtomicBool::new(false));
        session.job = Some(ExportJob {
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
        assert_eq!((report.added, report.skipped), (1, 0));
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
}
