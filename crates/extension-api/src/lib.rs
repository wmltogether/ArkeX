// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Rust boundary between `arkex`'s extension-host mode and bundled extension libraries.
//!
//! ArkeX builds the host and every extension from one workspace, toolchain and release. This is
//! intentionally not a stable third-party ABI: the loader compares [`BUILD_STAMP`] before calling
//! into the library, and every application update rebuilds all extensions together.
//!
//! The host knows no preview, archive, Git or media concepts. An extension returns a [`WindowView`]
//! containing its own toolbar, menus and generic view tree; the host only renders those primitives
//! with ArkeX's design system and brokers native window system integration.

use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A target predicate owned by an extension and referenced from its manifest by matcher id.
pub type TargetMatcher = fn(&Path) -> bool;

/// A bundled extension's own manifest, locale resources and target matchers.
///
/// The application registry parses `manifest_json` and resolves localized strings from
/// `locales_json`; neither the extension's name, description nor contribution labels live in host
/// locale files. Matcher ids in the manifest map to extension-owned predicates in `matchers`.
#[derive(Clone, Copy)]
pub struct ExtensionPackage {
    /// The extension-owned manifest.json source.
    pub manifest_json: &'static str,
    /// Extension-owned locale table, keyed by ArkeX locale name and then message key.
    pub locales_json: &'static str,
    /// Extension-owned target predicates referenced by manifest contribution `matcher` ids.
    pub matchers: &'static [(&'static str, TargetMatcher)],
}

/// Fixed size build fact exported by an extension library as data, before any Rust call.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildStamp {
    /// Always [`STAMP_MAGIC`]; distinguishes a wrong library before comparing strings.
    pub magic: [u8; 8],
    /// Bumped when the trait or model layout changes.
    pub interface_generation: u32,
    /// Non-zero when the artifact was built with `panic = "abort"`.
    pub panic_abort: u32,
    /// `rustc --version`.
    pub rustc: [u8; 48],
    /// The target triple.
    pub target: [u8; 40],
    /// Version of this interface package in the application build.
    pub host_version: [u8; 24],
}

/// The only accepted stamp magic.
pub const STAMP_MAGIC: [u8; 8] = *b"ARKEXEXT";

/// Layout generation of the Rust interface in this source tree.
pub const INTERFACE_GENERATION: u32 = 2;

const fn bytes<const N: usize>(text: &str) -> [u8; N] {
    let src = text.as_bytes();
    let mut out = [0; N];
    let mut i = 0;
    while i < src.len() && i < N {
        out[i] = src[i];
        i += 1;
    }
    out
}

const fn make_stamp() -> BuildStamp {
    BuildStamp {
        magic: STAMP_MAGIC,
        interface_generation: INTERFACE_GENERATION,
        panic_abort: cfg!(panic = "abort") as u32,
        rustc: bytes(env!("ARKEX_RUSTC_VERSION")),
        target: bytes(env!("ARKEX_TARGET")),
        host_version: bytes(env!("CARGO_PKG_VERSION")),
    }
}

/// Build facts compiled into both host and bundle in one ArkeX release.
pub const BUILD_STAMP: BuildStamp = make_stamp();

/// A failure reported by an extension without unwinding across the library boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionError {
    /// A user-presentable message, already in the extension's selected locale when possible.
    pub message: String,
}

impl ExtensionError {
    /// Creates a failure from display text.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ExtensionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ExtensionError {}

/// What the host asks an extension to open.
#[derive(Clone, Debug)]
pub struct OpenRequest {
    /// A local file or directory chosen by the user.
    pub target: PathBuf,
    /// The active ArkeX UI locale (`en`, `zh-CN`, ...).
    pub locale: String,
    /// The contribution selected from the registry, namespaced by extension ID where needed.
    pub contribution: String,
    /// Private cache root supplied by the host for materialized document resources.
    pub cache_dir: PathBuf,
    /// The host's native local date conversion. Called only by extension workers.
    pub local_time: fn(std::time::SystemTime) -> Option<[u16; 6]>,
}

/// A bundled extension's entry object. The host owns and eventually drops this value.
pub trait Extension: Send + Sync {
    /// Opens one extension window session. Called on a host worker thread, never the GPUI thread.
    fn open(&self, request: OpenRequest) -> Result<Box<dyn ExtensionSession>, ExtensionError>;
}

/// One open extension window session. The host serializes calls; methods never run concurrently.
pub trait ExtensionSession: Send {
    /// Returns the current window description without doing filesystem work.
    fn view(&self) -> WindowView;

    /// Applies one generic host UI event and returns the updated window description.
    fn command(&mut self, command: UiCommand) -> WindowView;

    /// Writes selected items to `destination` for a native drag promise or external export.
    ///
    /// Items are owned by this session; an empty selection means the whole document. The
    /// destination is the exact file or directory the receiver chose and must not be overwritten.
    fn export(&mut self, _item_ids: &[u64], _destination: &Path) -> Result<(), ExtensionError> {
        Err(ExtensionError::new("Export is not supported"))
    }

    /// Polls a running background operation. `None` means nothing changed; `Some(view)` reports
    /// new progress or the final result. Called quickly; long work belongs on an extension thread.
    fn poll(&mut self) -> Option<WindowView> {
        None
    }

    /// Requests cancellation of the active background operation.
    fn cancel(&mut self) -> bool {
        false
    }

    /// Imports local files or directories dropped by the user into `container`, if the surface
    /// has a current container item, else at its root.
    fn import(
        &mut self,
        _paths: &[PathBuf],
        _container: Option<u64>,
    ) -> Result<MutationReport, ExtensionError> {
        Err(ExtensionError::new("Import is not supported"))
    }

    /// Refreshes mutable state after an external change and returns the current view.
    fn refresh(&mut self) -> WindowView {
        self.view()
    }

    /// Releases resources owned by this session.
    fn close(&mut self) {}
}

/// Outcome of importing or adding resources to an extension document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MutationReport {
    /// The operation was accepted and is reported through progress/poll until terminal.
    pub pending: bool,
    /// Items added.
    pub added: u64,
    /// Items skipped because of conflicts or unsupported input.
    pub skipped: u64,
}

/// A semantic icon the host maps to its own design-system icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SemanticIcon {
    /// Export or extract an item.
    Export,
    /// Search/find.
    Search,
    /// Text or character settings.
    Text,
    /// A generic action.
    Action,
    /// A collection/container root.
    Container,
    /// A folder.
    Folder,
    /// A regular file.
    File,
    /// An image or media item.
    Image,
}

/// What pressing one toolbar button means. The host implements only these generic behaviors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolbarAction {
    /// Send [`UiCommand::Toolbar`] with this id to the extension.
    Invoke {
        /// Action id chosen by the extension.
        id: String,
    },
    /// Show or hide the extension's menu with this id; a chosen option returns `UiCommand::Choice`.
    ToggleMenu {
        /// Menu id from [`WindowView::menus`].
        menu_id: String,
    },
    /// Reveal and focus the extension's search input; text changes return `UiCommand::Input`.
    ToggleSearch {
        /// Input id from [`WindowView::search`].
        input_id: String,
    },
    /// Ask the user for a directory, then send [`UiCommand::Export`] with that destination.
    Export {
        /// Action id returned with the chosen directory.
        id: String,
        /// Session item ids to export; empty means the extension's whole document.
        item_ids: Vec<u64>,
        /// Optional localized prompt for the native folder chooser.
        prompt: Option<String>,
    },
}

/// One toolbar button in the extension's own window. The host draws icon + label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolbarItem {
    /// Unique id inside this window.
    pub id: String,
    /// Visible localized label.
    pub label: String,
    /// Semantic icon mapped to an `arke-ui` icon by the host.
    pub icon: SemanticIcon,
    /// Whether the button is currently available.
    pub enabled: bool,
    /// Generic action performed when pressed.
    pub action: ToolbarAction,
}

/// One choice in an extension-provided menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuOption {
    /// Stable value returned in [`UiCommand::Choice`]. `None` may represent automatic.
    pub value: Option<String>,
    /// Localized option label.
    pub label: String,
    /// Whether this option is selected.
    pub selected: bool,
}

/// A menu contributed by the extension. The host only opens, closes and reports a choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuView {
    /// Stable menu id referenced by [`ToolbarAction::ToggleMenu`].
    pub id: String,
    /// Options in display order.
    pub options: Vec<MenuOption>,
}

/// A search/text input owned by the extension but rendered by the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchInput {
    /// Stable id returned in [`UiCommand::Input`].
    pub id: String,
    /// Placeholder text from the extension's locale.
    pub placeholder: String,
    /// Current text controlled by the extension.
    pub value: String,
}

/// Text roles the host maps to its theme typography.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextRole {
    /// Window or empty-state heading.
    Title,
    /// Regular body text.
    Body,
    /// Secondary text such as a path or summary.
    Muted,
    /// Small hint or caption.
    Caption,
}

/// One folder/node in a generic tree control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeNode {
    /// Stable item id returned in [`UiCommand::Select`].
    pub id: u64,
    /// Visible localized label.
    pub label: String,
    /// Indentation from the root.
    pub depth: u16,
    /// Whether the node is a directory/folder (chooses host icon).
    pub is_dir: bool,
    /// Whether this node is selected/current.
    pub selected: bool,
}

/// Shared immutable UI text; cloning it never allocates.
pub type UiText = Arc<str>;

/// One row of a generic table control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRow {
    /// Stable item id returned in select/activate events.
    pub id: u64,
    /// Leading semantic icon.
    pub icon: SemanticIcon,
    /// Already-formatted cell strings in column order.
    pub cells: Vec<UiText>,
    /// Semantic date cells: `(column index, seconds since Unix epoch)`. The host formats these
    /// with ArkeX's own date style instead of the extension inventing a format.
    pub cell_dates: Vec<(usize, i64)>,
}

/// State of an image view. The extension decides which image is shown and when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImagePreview {
    /// No image is selected.
    Empty,
    /// Encoded bytes for GPUI's native decoders.
    Ready {
        /// Encoded image bytes.
        bytes: Vec<u8>,
        /// Encoding the host must decode.
        format: ImageFormat,
    },
    /// Image bytes requiring a generic host platform decoder (for example HEIC through ImageIO).
    Native {
        /// Encoded image bytes.
        bytes: Vec<u8>,
        /// Format hint passed to the host decoder.
        hint: String,
    },
    /// Straight RGBA pixels decoded by the extension (for HEIC or other native formats).
    Rgba {
        /// Pixel width.
        width: u32,
        /// Pixel height.
        height: u32,
        /// Tightly packed row-major RGBA bytes, `width * height * 4` long.
        pixels: Vec<u8>,
    },
    /// The selected image could not be shown.
    Error(String),
}

/// Encoded image formats GPUI can decode directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    /// PNG bytes.
    Png,
    /// JPEG bytes.
    Jpeg,
    /// BMP bytes.
    Bmp,
}

/// Axis of a generic split layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitAxis {
    /// First child on the left, second on the right.
    Horizontal,
    /// First child above, second below.
    Vertical,
}

/// Generic UI primitives an extension composes into its own window. The host makes no
/// assumptions about which primitives belong together or what the resulting window means.
#[derive(Clone, Debug, PartialEq)]
pub enum ViewNode {
    /// Lay children out in a row.
    Row {
        /// Children in order.
        children: Vec<Self>,
    },
    /// Lay children out in a column.
    Column {
        /// Children in order.
        children: Vec<Self>,
    },
    /// Split available space between two children. `fraction` is the first child's share (0..1).
    Split {
        /// Horizontal or vertical.
        axis: SplitAxis,
        /// First child's share of the available width/height.
        fraction: f32,
        /// First child.
        first: Box<Self>,
        /// Second child.
        second: Box<Self>,
    },
    /// A hierarchical list; selection returns `UiCommand::Select` with the control id.
    Tree {
        /// Control id.
        id: String,
        /// Nodes in display order.
        nodes: Vec<TreeNode>,
    },
    /// A virtualized table; selection and double-click return generic item commands.
    Table {
        /// Control id.
        id: String,
        /// Column headings in order. Each row's `cells` lines up with these.
        columns: Vec<String>,
        /// Rows in display order.
        rows: Vec<TableRow>,
        /// Selected row id, if any.
        selected: Option<u64>,
        /// Complete selection, including the primary row. Empty for no selection.
        selection: Vec<u64>,
    },
    /// An image pane.
    Image {
        /// What the pane currently shows.
        state: ImagePreview,
    },
    /// A single piece of text.
    Text {
        /// Text to draw.
        text: String,
        /// Theme role.
        role: TextRole,
    },
    /// Empty flexible space.
    Spacer,
    /// A one-pixel divider.
    Divider,
}

/// The complete description of an extension's window. The extension chooses its title, size,
/// toolbar, menus, search input and content tree.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowView {
    /// Window title.
    pub title: String,
    /// Preferred initial window width in logical pixels.
    pub preferred_width: f32,
    /// Preferred initial window height in logical pixels.
    pub preferred_height: f32,
    /// Minimum window size in logical pixels.
    pub minimum_size: (f32, f32),
    /// Toolbar from left to right.
    pub toolbar: Vec<ToolbarItem>,
    /// Menus that toolbar buttons or the extension may expose.
    pub menus: Vec<MenuView>,
    /// Search input shown by a `ToggleSearch` toolbar action.
    pub search: Option<SearchInput>,
    /// Main content composed by the extension.
    pub content: ViewNode,
    /// Left status-bar text.
    pub status_left: String,
    /// Right status-bar text.
    pub status_right: String,
    /// Non-fatal message shown above the content.
    pub notice: Option<String>,
    /// Table/tree control ids whose selected rows the extension allows dragging out.
    pub drag_sources: Vec<String>,
    /// Optional file drop target for this window. The extension receives imported paths through
    /// [`ExtensionSession::import`] and then refreshes its view.
    pub drop_target: Option<DropTarget>,
    /// Context menu currently requested by the extension for a right-clicked item.
    pub context_menu: Option<ContextMenuView>,
    /// Active long-running operation, if any. The host polls [`ExtensionSession::poll`] while
    /// this is present and offers cancellation.
    pub progress: Option<ProgressView>,
    /// An extension-owned generic prompt. The host owns focus and masked input handling.
    pub prompt: Option<PromptView>,
    /// A host operation with a monotonically increasing id; acknowledged with HostResult.
    pub request: Option<HostRequest>,
}

/// A field in an extension-owned prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptInput {
    /// Initial value. Password prompts should start empty.
    pub value: String,
    /// Placeholder owned by the extension.
    pub placeholder: String,
    /// Mask the text and disable copying/cutting it.
    pub secret: bool,
}

/// One possible answer to a prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptChoice {
    /// Value returned with the answer.
    pub value: String,
    /// Localized button label.
    pub label: String,
    /// Whether this answer performs a destructive operation.
    pub destructive: bool,
}

/// A generic, modal question or text input supplied by an extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptView {
    /// Stable id for this question.
    pub id: String,
    /// Localized title.
    pub title: String,
    /// Localized message.
    pub message: String,
    /// Optional text field.
    pub input: Option<PromptInput>,
    /// Available answers, in display order.
    pub choices: Vec<PromptChoice>,
    /// Localized cancellation label.
    pub cancel: String,
}

/// A generic operating-system service requested by an extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRequest {
    /// Session-local increasing request id. Repeated descriptions do not repeat an operation.
    pub id: u64,
    /// Operation to perform on materialized local resources.
    pub action: HostAction,
}

/// Services that require the application's platform integration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostAction {
    /// Open owned local resources using the application's current opening policy.
    Open(Vec<PathBuf>),
    /// Publish local copies; document-source moves remain the extension's responsibility.
    Copy(Vec<PathBuf>),
    /// Read the current file clipboard and its sequence.
    ReadClipboard,
}

/// The result of a generic host service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostReply {
    /// Opening requests were handed over.
    Opened,
    /// Copies were published with this clipboard sequence.
    Copied(u32),
    /// Current clipboard files, their move intent and sequence.
    Clipboard {
        /// Local paths that can be imported.
        paths: Vec<PathBuf>,
        /// The clipboard requests a move.
        cut: bool,
        /// Sequence captured with the files.
        sequence: u32,
    },
}

/// Progress of an extension-owned background operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgressView {
    /// Localized operation label.
    pub label: String,
    /// Units completed so far.
    pub done: u64,
    /// Total units, or zero when indeterminate.
    pub total: u64,
}

/// A generic context menu shown at the pointer. The extension owns its entries and labels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextMenuView {
    /// Entries in display order.
    pub items: Vec<ContextMenuItem>,
}

/// One action in an extension-provided context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextMenuItem {
    /// Stable id inside this menu.
    pub id: String,
    /// Localized label from the extension's resources.
    pub label: String,
    /// Whether the entry is currently available.
    pub enabled: bool,
    /// Generic host behavior when chosen.
    pub action: ContextMenuAction,
}

/// Generic behaviors a context menu entry can ask the host to broker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextMenuAction {
    /// Send [`UiCommand::ContextAction`] with this id to the extension.
    Invoke {
        /// Extension action id.
        id: String,
    },
    /// Ask for a directory, then send [`UiCommand::Export`] with this action id.
    PickDirectory {
        /// Action id returned in the export command.
        id: String,
        /// Optional localized picker prompt.
        prompt: Option<String>,
    },
}

/// A generic place that accepts files dropped from outside the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropTarget {
    /// Control id under which dropped items are added, when the window has one.
    pub container: Option<u64>,
}

/// Generic UI events sent from the host into an extension session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiCommand {
    /// Complete table selection after additive/range selection in the host.
    SelectMany {
        /// Control id.
        control: String,
        /// Selected item ids in displayed order.
        items: Vec<u64>,
    },
    /// A current application shortcut, such as copy, paste, rename or undo.
    Shortcut {
        /// Application command id.
        id: String,
    },
    /// Answer to a prompt. None is cancellation; input is absent for button-only prompts.
    Prompt {
        /// Prompt id.
        id: String,
        /// Chosen answer value.
        answer: Option<String>,
        /// Text entered by the user. Never logged by the host.
        input: Option<String>,
    },
    /// Completion of a generic operating-system service.
    HostResult {
        /// Request id.
        id: u64,
        /// Operation outcome.
        result: Result<HostReply, String>,
    },
    /// A toolbar item with `ToolbarAction::Invoke` was pressed.
    Toolbar {
        /// Action id chosen by the extension.
        id: String,
    },
    /// A tree node or table row was clicked. `control` is the node's id from the view.
    Select {
        /// Control id.
        control: String,
        /// Item id.
        item: u64,
    },
    /// A table row was double-clicked or activated with the keyboard.
    Activate {
        /// Control id.
        control: String,
        /// Item id.
        item: u64,
    },
    /// Search/text input changed or was submitted. `input` is the input's view id.
    Input {
        /// Input id.
        input: String,
        /// Complete current text.
        value: String,
        /// Whether Enter/Return submitted the field.
        submitted: bool,
    },
    /// An option in a menu was chosen.
    Choice {
        /// Menu id.
        menu_id: String,
        /// Chosen option's value.
        value: Option<String>,
    },
    /// The host obtained a destination directory for a toolbar Export action.
    Export {
        /// Action id from `ToolbarAction::Export`.
        id: String,
        /// Chosen destination directory.
        destination: PathBuf,
    },
    /// A tree node or table row was right-clicked. The extension decides which entries its
    /// context menu offers for this item.
    Context {
        /// Control id.
        control: String,
        /// Item id.
        item: u64,
    },
    /// Cancel the active long-running operation.
    Cancel,
    /// A context menu entry with [`ContextMenuAction::Invoke`] was chosen.
    ContextAction {
        /// Action id chosen by the extension.
        id: String,
    },
}
