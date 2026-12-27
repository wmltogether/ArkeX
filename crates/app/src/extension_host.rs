// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Internal host mode for bundled dynamic-library extensions.
//!
//! The host knows nothing about archives, Git, video or preview layouts. It initializes one GPUI
//! window runtime, loads one extension library, and renders the generic window primitives and
//! native services the extension asks for. The normal application never loads an extension.

mod prepared;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use arke_extension_api::{
    BUILD_STAMP, BuildStamp, ContextMenuAction, Extension, ExtensionSession, HostAction, HostReply,
    HostRequest, ImageFormat as ExtensionImage, ImagePreview, PromptView, SearchInput,
    SemanticIcon, SplitAxis, TableRow, TextRole, ToolbarAction, ToolbarItem, UiCommand, ViewNode,
    WindowView,
};
use arke_ui::a11y::{self, A11yExt as _};
use arke_ui::components::{Button, ButtonSize, ButtonVariant, Dialog, DialogButtons, MenuRow};
use arke_ui::text_input::{InputEvent, TextInput};
use arke_ui::theme::{self, UiFont as _};
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Entity, ExternalDragPayload, ExternalPaths,
    FocusHandle, Focusable as _, IntoElement, ObjectFit, QuitMode, Subscription, TitlebarOptions,
    Window, WindowBounds, WindowControlArea, WindowOptions, actions, div, img, prelude::*, px,
    relative, size, uniform_list,
};
use gpui_platform::application;
use parking_lot::Mutex;
use rust_i18n::t;

use self::prepared::{
    DragEntry, PreparedImage, PreparedNode, PreparedWindow, drag_entries_for_row,
    table as prepared_table, table_mut as prepared_table_mut,
    table_selection as prepared_table_selection,
};

use crate::assets::{Assets, Icon};
use crate::chrome::ChromeExt as _;
use crate::settings;
use crate::shell::{ClipboardFiles, Shell};

actions!(extension_host, [CancelProgress, CancelPrompt, SubmitPrompt]);

const PROGRESS_CONTEXT: &str = "ExtensionProgress";
const PROMPT_CONTEXT: &str = "ExtensionPrompt";

fn bind_keys(cx: &mut App) {
    arke_ui::text_input::bind_keys(cx);
    arke_ui::components::dialog::bind_keys(cx);
    cx.bind_keys([
        gpui::KeyBinding::new("escape", CancelProgress, Some(PROGRESS_CONTEXT)),
        gpui::KeyBinding::new("escape", CancelPrompt, Some(PROMPT_CONTEXT)),
        gpui::KeyBinding::new("enter", SubmitPrompt, Some(PROMPT_CONTEXT)),
    ]);
}

/// Internal command-line switch used only between the normal app and its host child.
pub(crate) const HOST_ARG: &str = "--extension-host";

struct LoadedExtension {
    extension: Box<dyn Extension>,
    /// Dropped after `extension`, so extension objects never outlive their code.
    _library: libloading::Library,
}

#[derive(Default)]
struct HostLifecycle {
    closing: bool,
    closed: bool,
    active: usize,
}

struct ActiveCall {
    lifecycle: Arc<Mutex<HostLifecycle>>,
}

impl Drop for ActiveCall {
    fn drop(&mut self) {
        let mut lifecycle = self.lifecycle.lock();
        lifecycle.active = lifecycle.active.saturating_sub(1);
    }
}

#[derive(Clone)]
struct HostSession {
    session: Arc<Mutex<Box<dyn ExtensionSession>>>,
    /// Field order keeps the library loaded through the final session destructor and worker joins.
    _loaded: Option<Arc<LoadedExtension>>,
    failed: Arc<AtomicBool>,
    lifecycle: Arc<Mutex<HostLifecycle>>,
}

impl HostSession {
    fn new(loaded: LoadedExtension, session: Box<dyn ExtensionSession>) -> Self {
        let host = Self {
            session: Arc::new(Mutex::new(session)),
            _loaded: Some(Arc::new(loaded)),
            failed: Arc::new(AtomicBool::new(false)),
            lifecycle: Arc::new(Mutex::new(HostLifecycle::default())),
        };
        active_hosts().lock().push(host.clone());
        host
    }

    #[cfg(test)]
    fn without_library(session: Box<dyn ExtensionSession>) -> Self {
        Self {
            session: Arc::new(Mutex::new(session)),
            _loaded: None,
            failed: Arc::new(AtomicBool::new(false)),
            lifecycle: Arc::new(Mutex::new(HostLifecycle::default())),
        }
    }

    fn call<R>(&self, call: impl FnOnce(&mut dyn ExtensionSession) -> R) -> Result<R, String> {
        if self.failed.load(Ordering::Acquire) {
            return Err(extension_failed());
        }
        {
            let mut lifecycle = self.lifecycle.lock();
            if lifecycle.closing {
                return Err(extension_failed());
            }
            lifecycle.active += 1;
        }
        let _active = ActiveCall {
            lifecycle: Arc::clone(&self.lifecycle),
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut session = self.session.lock();
            call(&mut **session)
        }));
        match result {
            Ok(value) => Ok(value),
            Err(payload) => {
                self.failed.store(true, Ordering::Release);
                drop(payload);
                Err(extension_failed())
            }
        }
    }

    fn begin_closing(&self) {
        self.lifecycle.lock().closing = true;
    }

    fn request_close_if_idle(&self) -> bool {
        let mut lifecycle = self.lifecycle.lock();
        if lifecycle.active != 0 {
            return false;
        }
        lifecycle.closing = true;
        true
    }

    fn close(&self) {
        {
            let mut lifecycle = self.lifecycle.lock();
            // Fence subsequent callbacks before attempting to acquire the session mutex so
            // teardown never admits new calls while an active call is still unwinding.
            lifecycle.closing = true;
            if lifecycle.closed {
                return;
            }
        }
        let Some(mut session) = self.session.try_lock() else {
            // A callback is still running; `closing` is set and teardown stays bounded by
            // GPUI's quit timeout without blocking or deadlocking on the held mutex.
            return;
        };
        {
            let mut lifecycle = self.lifecycle.lock();
            if lifecycle.closed {
                return;
            }
            lifecycle.closed = true;
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            session.close();
        }));
        if let Err(payload) = result {
            self.failed.store(true, Ordering::Release);
            drop(payload);
        }
    }

    fn view(&self) -> Result<WindowView, String> {
        self.call(|session| session.view())
    }

    fn command(&self, command: UiCommand) -> Result<WindowView, String> {
        self.call(|session| session.command(command))
    }

    fn poll(&self) -> Result<Option<WindowView>, String> {
        self.call(|session| session.poll())
    }

    fn cancel(&self) -> Result<bool, String> {
        self.call(|session| session.cancel())
    }

    fn export(&self, item_ids: &[u64], destination: &Path) -> Result<(), String> {
        let result = self.call(|session| {
            session
                .export(item_ids, destination)
                .map_err(|error| error.message)
        });
        result.and_then(|result| result)
    }

    fn import(
        &self,
        paths: &[PathBuf],
        container: Option<u64>,
    ) -> Result<arke_extension_api::MutationReport, String> {
        let result = self.call(|session| {
            session
                .import(paths, container)
                .map_err(|error| error.message)
        });
        result.and_then(|result| result)
    }

    fn refresh(&self) -> Result<WindowView, String> {
        self.call(|session| session.refresh())
    }
}

fn extension_failed() -> String {
    t!("extensions.failed").into_owned()
}

fn active_hosts() -> &'static Mutex<Vec<HostSession>> {
    static ACTIVE_HOSTS: OnceLock<Mutex<Vec<HostSession>>> = OnceLock::new();
    ACTIVE_HOSTS.get_or_init(|| Mutex::new(Vec::new()))
}

fn begin_closing_active_hosts() {
    for host in active_hosts().lock().iter() {
        host.begin_closing();
    }
}

fn take_and_fence_active_hosts() -> Vec<HostSession> {
    let hosts = take_active_hosts();
    for host in &hosts {
        host.begin_closing();
    }
    hosts
}

fn take_active_hosts() -> Vec<HostSession> {
    std::mem::take(&mut *active_hosts().lock())
}

fn command_allowed_while_progress(progress_active: bool, command: &UiCommand) -> bool {
    !progress_active
        || matches!(
            command,
            UiCommand::Cancel | UiCommand::Prompt { .. } | UiCommand::HostResult { .. }
        )
}

enum HostOpen {
    Application(PathBuf),
    System(PathBuf),
}

enum HostWork {
    Open(Vec<HostOpen>),
    Copy(Vec<PathBuf>),
    ReadClipboard,
}

fn route_host_open(paths: Vec<PathBuf>, cx: &mut App) -> Vec<HostOpen> {
    paths
        .into_iter()
        .filter_map(
            |path| match crate::extensions::default_open_route(&path, cx) {
                crate::extensions::DefaultOpenRoute::Extension => {
                    if crate::extensions::open_default(&path, cx) {
                        None
                    } else {
                        Some(
                            crate::explorer::enter::as_folder(&path)
                                .map_or_else(|| HostOpen::System(path), HostOpen::Application),
                        )
                    }
                }
                crate::extensions::DefaultOpenRoute::ArchiveFolder(folder) => {
                    Some(HostOpen::Application(folder))
                }
                crate::extensions::DefaultOpenRoute::System => Some(HostOpen::System(path)),
            },
        )
        .collect()
}

fn run_host_work(
    work: HostWork,
    shell: &dyn Shell,
    cancelled: &AtomicBool,
) -> Result<HostReply, String> {
    let check = || {
        if cancelled.load(Ordering::Acquire) {
            Err(extension_failed())
        } else {
            Ok(())
        }
    };
    check()?;
    match work {
        HostWork::Open(paths) => {
            for path in paths {
                check()?;
                match path {
                    HostOpen::Application(folder) => {
                        let executable =
                            std::env::current_exe().map_err(|error| error.to_string())?;
                        let mut child = std::process::Command::new(executable)
                            .arg(folder)
                            .spawn()
                            .map_err(|error| error.to_string())?;
                        arke_platform::spawn_thread("extension-open", move || {
                            let _ = child.wait();
                        });
                    }
                    HostOpen::System(path) => {
                        shell.open(&path, None).map_err(|error| error.to_string())?;
                    }
                }
            }
            Ok(HostReply::Opened)
        }
        HostWork::Copy(paths) => {
            let sequence = shell
                .set_clipboard_files(&ClipboardFiles { paths, cut: false })
                .map_err(|error| error.to_string())?;
            Ok(HostReply::Copied(sequence))
        }
        HostWork::ReadClipboard => {
            let (files, sequence) = shell
                .clipboard_files()
                .map_err(|error| error.to_string())?
                .unwrap_or_else(|| {
                    (
                        ClipboardFiles {
                            paths: Vec::new(),
                            cut: false,
                        },
                        shell.clipboard_seq(),
                    )
                });
            Ok(HostReply::Clipboard {
                paths: files.paths,
                cut: files.cut,
                sequence,
            })
        }
    }
}

fn host_shortcut(
    key: &gpui::Keystroke,
    overrides: &crate::commands::Overrides,
) -> Option<&'static str> {
    let chord = if key.key == "backspace"
        && !key.modifiers.modified()
        && arke_ui::keynav::is_item_delete_key(&key.key)
    {
        crate::commands::canonical("delete")
    } else {
        crate::commands::chord_of(key)
    }?;
    crate::commands::holder(&chord, "", overrides)
        .map(|command| command.id)
        .filter(|id| {
            matches!(
                *id,
                "copy"
                    | "cut"
                    | "paste"
                    | "rename"
                    | "delete"
                    | "delete_permanently"
                    | "new_folder"
                    | "undo"
                    | "redo"
                    | "select_all"
                    | "invert_selection"
            )
        })
}

fn extension_local_time(time: std::time::SystemTime) -> Option<[u16; 6]> {
    crate::platform::SystemShell.local_parts(time)
}

#[cfg(test)]
fn table_mut<'a>(
    node: &'a mut ViewNode,
    control: &str,
) -> Option<(&'a [TableRow], &'a mut Option<u64>, &'a mut Vec<u64>)> {
    match node {
        ViewNode::Table {
            id,
            rows,
            selected,
            selection,
            ..
        } if id == control => Some((rows, selected, selection)),
        ViewNode::Row { children } | ViewNode::Column { children } => children
            .iter_mut()
            .find_map(|child| table_mut(child, control)),
        ViewNode::Split { first, second, .. } => {
            table_mut(first, control).or_else(|| table_mut(second, control))
        }
        _ => None,
    }
}

#[cfg(test)]
fn table_selection(
    rows: &[TableRow],
    selected: &[u64],
    item: u64,
    anchor: Option<u64>,
    additive: bool,
    range: bool,
) -> Vec<u64> {
    let selected: HashSet<u64> = selected.iter().copied().collect();
    prepared_table_selection(rows, &selected, item, anchor, additive, range)
}

struct OpenResult {
    host: HostSession,
    prepared: PreparedWindow,
}

enum PendingUi {
    Command(UiCommand),
    Import(Vec<PathBuf>),
}

#[derive(Clone)]
struct ItemDrag {
    target: PathBuf,
    session: HostSession,
    row_id: u64,
    rows: Arc<[TableRow]>,
    selected: Option<u64>,
    selection: Arc<HashSet<u64>>,
}

impl ItemDrag {
    fn entries(&self) -> Vec<DragEntry> {
        drag_entries_for_row(&self.rows, self.selected, &self.selection, self.row_id)
    }
}

#[derive(Clone)]
struct DragPreview {
    label: gpui::SharedString,
}

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(theme::s_8())
            .py(theme::s_4())
            .rounded(theme::r_8())
            .bg(theme::overlay())
            .text_color(theme::text())
            .child(self.label.clone())
    }
}

/// Runs host mode when this process was started with [`HOST_ARG`].
pub(crate) fn run_from_args() -> Option<std::process::ExitCode> {
    let mut args = std::env::args_os();
    let _program = args.next();
    let arg = args.next()?;
    if arg != HOST_ARG {
        return None;
    }
    let Some(library) = args.next().map(PathBuf::from) else {
        return Some(std::process::ExitCode::from(2));
    };
    let contribution = args
        .next()
        .and_then(|arg| arg.into_string().ok())
        .unwrap_or_default();
    let Some(target) = args.next().map(PathBuf::from) else {
        return Some(std::process::ExitCode::from(2));
    };
    Some(host_main(library, contribution, target))
}

fn host_main(library: PathBuf, contribution: String, target: PathBuf) -> std::process::ExitCode {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .try_init();
    rust_i18n::set_locale(&crate::platform::sys::ui_locale());
    theme::set_mica_available(false);
    arke_core::fs::mark_ui_thread();
    let title = target
        .file_name()
        .map_or_else(|| "Extension".into(), |n| n.to_string_lossy().into_owned());
    let app = application()
        .with_assets(Assets)
        .with_quit_mode(QuitMode::Explicit);
    app.run(move |cx: &mut App| {
        // The host is an auxiliary window process owned by the main ArkeX instance: keep its
        // windows and native menus, but do not add a second Dock or Cmd+Tab entry.
        cx.set_activation_policy(gpui::ActivationPolicy::Accessory);
        let store = settings::SettingsStore::init(settings::default_path(), cx);
        crate::extensions::init(cx);
        bind_keys(cx);
        let locale = store.read(cx).settings.language.locale();
        rust_i18n::set_locale(&locale);
        crate::platform::sys::sync_ui_settings(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                begin_closing_active_hosts();
                cx.quit();
            }
        })
        .detach();
        cx.on_app_quit(move |cx| {
            // Fence callbacks synchronously on the UI thread before spawning background
            // teardown so direct Cmd+Q cannot admit late callbacks before close() runs.
            let hosts = take_and_fence_active_hosts();
            cx.background_executor().spawn(async move {
                for host in hosts {
                    host.close();
                }
            })
        })
        .detach();
        let bounds = Bounds::centered(
            None,
            size(theme::scaled_px(1000.), theme::scaled_px(680.)),
            cx,
        );
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(title.clone().into()),
                    appears_transparent: true,
                    traffic_light_position: crate::caption::traffic_light_position(
                        theme::scaled_px(44.),
                    ),
                }),
                window_decorations: Some(crate::chrome::DECORATIONS),
                window_background: if theme::mica() {
                    gpui::WindowBackgroundAppearance::MicaBackdrop
                } else {
                    gpui::WindowBackgroundAppearance::Opaque
                },
                focus: true,
                window_min_size: Some(size(theme::scaled_px(560.), theme::scaled_px(400.))),
                app_id: crate::app_windows::window_app_id(),
                ..Default::default()
            },
            move |window, cx| {
                crate::workspace::look::apply_theme(window, cx);
                cx.new(|cx| {
                    let view =
                        ExtensionWindow::new(library, contribution, target, locale, title, cx);
                    window.focus(&view.focus, cx);
                    view
                })
            },
        );
        if let Err(error) = opened {
            log::error!("cannot open extension window: {error:#}");
            cx.quit();
        }
    });
    std::process::ExitCode::SUCCESS
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent transient window state flags"
)]
struct ExtensionWindow {
    shell: Arc<dyn Shell>,
    library: PathBuf,
    contribution: String,
    target: PathBuf,
    locale: String,
    title: String,
    shown_title: String,
    view: Option<WindowView>,
    content: Option<PreparedNode>,
    host: Option<HostSession>,
    error: Option<String>,
    local_notice: Option<String>,
    generation: u64,
    command_generation: u64,
    pending_commands: std::collections::VecDeque<PendingUi>,
    busy: bool,
    size_applied: bool,
    search: Entity<TextInput>,
    _search: Subscription,
    search_visible: bool,
    syncing_search: bool,
    active_menu: Option<String>,
    menu_anchor: Option<(i32, i32)>,
    menu_owner: Option<gpui::AnyWindowHandle>,
    menu_popup_open: bool,
    menu_popup_group: crate::popup::Group,
    context_anchor: Option<(i32, i32)>,
    context_owner: Option<gpui::AnyWindowHandle>,
    context_popup_open: bool,
    context_popup_group: crate::popup::Group,
    context_cursor: Option<usize>,
    context_scroll: gpui::ScrollHandle,
    menu_scroll: gpui::ScrollHandle,
    polling: bool,
    progress_focus: FocusHandle,
    progress_focus_active: bool,
    progress_previous_focus: Option<FocusHandle>,
    focus: FocusHandle,
    prompt: Option<HostPrompt>,
    prompt_focus: FocusHandle,
    focused_prompt: Option<String>,
    previous_focus: Option<FocusHandle>,
    selection_anchors: std::collections::HashMap<String, u64>,
    active_table: Option<String>,
    last_host_request: Option<u64>,
    pending_host_requests: std::collections::VecDeque<HostRequest>,
    host_service_active: bool,
    lifetime: Arc<AtomicBool>,
}

struct HostPrompt {
    model: PromptView,
    input: Option<Entity<TextInput>>,
    subscription: Option<Subscription>,
}

impl Drop for ExtensionWindow {
    fn drop(&mut self) {
        self.lifetime.store(true, Ordering::Release);
        if let Some(host) = &self.host {
            host.begin_closing();
        }
    }
}

impl ExtensionWindow {
    fn new(
        library: PathBuf,
        contribution: String,
        target: PathBuf,
        locale: String,
        title: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::unopened(library, contribution, target, locale, title, cx);
        this.begin_open(cx);
        this.watch_enablement(cx);
        this
    }

    fn unopened(
        library: PathBuf,
        contribution: String,
        target: PathBuf,
        locale: String,
        title: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| TextInput::new("", cx));
        let subscription = cx.subscribe(&search, |this, input, event: &InputEvent, cx| {
            if this.syncing_search {
                return;
            }
            let submitted = match event {
                InputEvent::Changed => false,
                InputEvent::Confirm => true,
                InputEvent::Cancel => return,
            };
            let Some(input_id) = this
                .view
                .as_ref()
                .and_then(|view| view.search.as_ref())
                .map(|search| search.id.clone())
            else {
                return;
            };
            let value = input.read(cx).text().to_owned();
            this.dispatch(
                UiCommand::Input {
                    input: input_id,
                    value,
                    submitted,
                },
                cx,
            );
        });
        Self {
            shell: Arc::new(crate::platform::SystemShell),
            library,
            contribution,
            target,
            locale,
            shown_title: title.clone(),
            title,
            view: None,
            content: None,
            host: None,
            error: None,
            local_notice: None,
            generation: 1,
            command_generation: 0,
            pending_commands: std::collections::VecDeque::new(),
            busy: true,
            size_applied: false,
            search,
            _search: subscription,
            search_visible: false,
            syncing_search: false,
            active_menu: None,
            menu_anchor: None,
            menu_owner: None,
            menu_popup_open: false,
            menu_popup_group: crate::popup::Group::default(),
            context_anchor: None,
            context_owner: None,
            context_popup_open: false,
            context_popup_group: crate::popup::Group::default(),
            context_cursor: None,
            context_scroll: gpui::ScrollHandle::new(),
            menu_scroll: gpui::ScrollHandle::new(),
            polling: false,
            progress_focus: cx.focus_handle(),
            progress_focus_active: false,
            progress_previous_focus: None,
            focus: cx.focus_handle(),
            prompt: None,
            prompt_focus: cx.focus_handle(),
            focused_prompt: None,
            previous_focus: None,
            selection_anchors: std::collections::HashMap::new(),
            active_table: None,
            last_host_request: None,
            pending_host_requests: std::collections::VecDeque::new(),
            host_service_active: false,
            lifetime: Arc::new(AtomicBool::new(false)),
        }
    }

    fn watch_enablement(&mut self, cx: &mut Context<Self>) {
        let Some(path) = settings::default_path() else {
            return;
        };
        let Some(extension_id) = self
            .contribution
            .split(':')
            .next()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
        else {
            return;
        };
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
                let path = path.clone();
                let extension_id = extension_id.clone();
                let disabled = cx
                    .background_spawn(async move {
                        settings::disabled_extensions_from_disk(&path).is_some_and(|disabled| {
                            disabled.iter().any(|candidate| candidate == &extension_id)
                        })
                    })
                    .await;
                if !disabled {
                    continue;
                }
                let ready = this.update(cx, |this, _| {
                    if this.busy || this.progress_active() {
                        return false;
                    }
                    this.host
                        .as_ref()
                        .is_none_or(HostSession::request_close_if_idle)
                });
                match ready {
                    Ok(true) => {
                        cx.update(|cx| {
                            for window in cx.windows() {
                                let _ = window.update(cx, |_, window, _| window.remove_window());
                            }
                        });
                        break;
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        })
        .detach();
    }

    fn begin_open(&mut self, cx: &mut Context<Self>) {
        let generation = self.generation;
        let library = self.library.clone();
        let contribution = self.contribution.clone();
        let target = self.target.clone();
        let locale = self.locale.clone();
        let task =
            cx.background_spawn(async move { open_host(library, contribution, target, locale) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.busy = false;
                match result {
                    Ok(opened) => {
                        log::info!("extension opened {}", opened.prepared.view.title);
                        this.title.clone_from(&opened.prepared.view.title);
                        this.host = Some(opened.host);
                        this.apply_prepared(opened.prepared, cx);
                        this.error = None;
                    }
                    Err(error) => {
                        log::warn!("extension failed to open: {error}");
                        this.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn sync_search(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.view.as_ref().and_then(|view| view.search.clone()) else {
            return;
        };
        let current = self.search.read(cx).text().to_owned();
        this_update_search(self, input, current, cx);
    }

    #[cfg(test)]
    fn apply_view(&mut self, view: WindowView, cx: &mut Context<Self>) {
        self.apply_prepared(PreparedWindow::from_view(view), cx);
    }

    fn apply_prepared(&mut self, prepared: PreparedWindow, cx: &mut Context<Self>) {
        let PreparedWindow { view, content } = prepared;
        self.sync_prompt(view.prompt.clone(), cx);
        let request = view.request.clone();
        self.title.clone_from(&view.title);
        self.view = Some(view);
        if let Some(old) = self.content.replace(content) {
            old.drain_render_images(|image| crate::media::drop_image_later(image, cx));
        }
        self.sync_search(cx);
        if self
            .view
            .as_ref()
            .is_some_and(|view| view.progress.is_some())
        {
            self.start_polling(cx);
        }
        if self
            .view
            .as_ref()
            .is_some_and(|view| view.context_menu.is_some())
            && self.context_anchor.is_some()
        {
            self.open_context_popup(cx);
        }
        if let Some(request) = request {
            self.service_host_request(request, cx);
        }
    }

    fn sync_prompt(&mut self, model: Option<PromptView>, cx: &mut Context<Self>) {
        let Some(model) = model else {
            self.prompt = None;
            return;
        };
        if let Some(prompt) = &mut self.prompt
            && prompt.model.id == model.id
        {
            prompt.model = model;
            return;
        }
        let input = model.input.as_ref().map(|field| {
            cx.new(|cx| {
                let mut input = TextInput::new(field.placeholder.clone(), cx).key_stop();
                input.set_masked(field.secret, cx);
                input.set_text(field.value.clone(), cx);
                input.select_all_text(cx);
                input
            })
        });
        let subscription = input.as_ref().map(|input| {
            cx.subscribe(input, |this, _, event: &InputEvent, cx| match event {
                InputEvent::Confirm => {
                    let answer = this
                        .prompt
                        .as_ref()
                        .and_then(|prompt| prompt.model.choices.first())
                        .map(|choice| choice.value.clone());
                    this.answer_prompt(answer, cx);
                }
                InputEvent::Cancel => this.answer_prompt(None, cx),
                InputEvent::Changed => {}
            })
        });
        self.prompt = Some(HostPrompt {
            model,
            input,
            subscription,
        });
    }

    fn answer_prompt(&mut self, answer: Option<String>, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        let input = answer.as_ref().and_then(|_| {
            prompt
                .input
                .as_ref()
                .map(|input| input.read(cx).text().to_owned())
        });
        let id = prompt.model.id;
        // Dropping the field also discards its edit history, including masked input.
        drop(prompt.input);
        drop(prompt.subscription);
        self.dispatch(UiCommand::Prompt { id, answer, input }, cx);
    }

    fn service_host_request(&mut self, request: HostRequest, cx: &mut Context<Self>) {
        if self.last_host_request.is_some_and(|id| request.id <= id) {
            return;
        }
        self.last_host_request = Some(request.id);
        self.pending_host_requests.push_back(request);
        if !self.host_service_active {
            self.start_next_host_request(cx);
        }
    }

    fn start_next_host_request(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.pending_host_requests.pop_front() else {
            self.host_service_active = false;
            return;
        };
        self.host_service_active = true;
        let generation = self.generation;
        let lifetime = Arc::clone(&self.lifetime);
        let shell = Arc::clone(&self.shell);
        cx.spawn(async move |this, cx| {
            // File-opening policy is authoritative only after current settings have loaded.
            loop {
                let ready = this.update(cx, |this, cx| {
                    if this.generation != generation {
                        this.host_service_active = false;
                        this.pending_host_requests.clear();
                        return None;
                    }
                    Some(settings::SettingsStore::global(cx).read(cx).opening_ready())
                });
                match ready {
                    Ok(Some(true)) => break,
                    Ok(Some(false)) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(20))
                            .await;
                    }
                    _ => return,
                }
            }
            if lifetime.load(Ordering::Acquire) {
                return;
            }
            let action = match request.action {
                HostAction::Open(paths) => {
                    let routed = this.update(cx, |this, cx| {
                        if this.generation != generation {
                            this.host_service_active = false;
                            this.pending_host_requests.clear();
                            return None;
                        }
                        Some(route_host_open(paths, cx))
                    });
                    let Ok(Some(routed)) = routed else {
                        return;
                    };
                    HostWork::Open(routed)
                }
                HostAction::Copy(paths) => HostWork::Copy(paths),
                HostAction::ReadClipboard => HostWork::ReadClipboard,
            };
            let result = cx
                .background_spawn(async move {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run_host_work(action, shell.as_ref(), &lifetime)
                    }))
                    .unwrap_or_else(|_| Err(extension_failed()))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.dispatch(
                        UiCommand::HostResult {
                            id: request.id,
                            result,
                        },
                        cx,
                    );
                    this.start_next_host_request(cx);
                } else {
                    this.host_service_active = false;
                    this.pending_host_requests.clear();
                }
            });
        })
        .detach();
    }

    fn start_polling(&mut self, cx: &mut Context<Self>) {
        if self.polling {
            return;
        }
        let Some(session) = self.host.clone() else {
            return;
        };
        self.polling = true;
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(80))
                    .await;
                let Ok(Some(sequence)) = this.update(cx, |this, _| {
                    (this.generation == generation).then_some(this.command_generation)
                }) else {
                    break;
                };
                let worker = session.clone();
                let result = cx
                    .background_spawn(async move {
                        let view = worker.poll()?;
                        Ok::<_, String>(view.map(prepare_window))
                    })
                    .await;
                let keep = this
                    .update(cx, |this, cx| {
                        if this.generation != generation {
                            return false;
                        }
                        if this.command_generation != sequence {
                            return this.progress_active();
                        }
                        match result {
                            Ok(Some(prepared)) => {
                                let active = prepared.view.progress.is_some();
                                this.apply_prepared(prepared, cx);
                                cx.notify();
                                active
                            }
                            Ok(None) => this.progress_active(),
                            Err(error) => {
                                this.fail(error, cx);
                                false
                            }
                        }
                    })
                    .unwrap_or(false);
                if !keep {
                    let _ = this.update(cx, |this, _| this.polling = false);
                    break;
                }
            }
        })
        .detach();
    }

    fn open_menu_popup(&mut self, cx: &mut Context<Self>) {
        let Some(anchor) = self.menu_anchor else {
            return;
        };
        if self.menu_popup_open {
            self.menu_popup_group.refresh(cx);
            return;
        }
        self.menu_popup_open = true;
        let Some(owner) = self.menu_owner else {
            return;
        };
        let weak = cx.entity().downgrade();
        let content: crate::popup::Content = Rc::new(move |max_h, _window, cx| {
            let this = weak.upgrade()?;
            this.update(cx, |this, cx| this.render_menu_popup(max_h, cx))
        });
        let group = self.menu_popup_group.clone();
        let dismiss_entity = cx.entity();
        let dismiss_group = group.clone();
        let dismiss: crate::popup::Dismiss = Rc::new(move |cx| {
            dismiss_entity.update(cx, |this, cx| {
                this.menu_popup_open = false;
                this.active_menu = None;
                dismiss_group.refresh(cx);
            });
        });
        cx.defer(move |cx| {
            let _ = crate::popup::open(
                owner,
                crate::popup::Anchor::At(anchor.0, anchor.1),
                &group,
                content,
                dismiss,
                true,
                cx,
            );
        });
    }

    fn render_menu_popup(
        &mut self,
        max_h: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.menu_popup_open {
            return None;
        }
        let menu_id = self.active_menu.clone()?;
        let menu = self
            .view
            .as_ref()?
            .menus
            .iter()
            .find(|menu| menu.id == menu_id)?
            .clone();
        let entity = cx.entity();
        let group = self.menu_popup_group.clone();
        let rows = menu.options.into_iter().enumerate().map(|(index, option)| {
            let value = option.value.clone();
            let menu_id = menu_id.clone();
            let entity = entity.clone();
            let group = group.clone();
            MenuRow::new(("extension-menu-option", index), option.label)
                .checked(option.selected)
                .on_click(move |_, _, cx| {
                    let value = value.clone();
                    let menu_id = menu_id.clone();
                    let group = group.clone();
                    entity.update(cx, |this, cx| {
                        this.menu_popup_open = false;
                        this.active_menu = None;
                        group.refresh(cx);
                        this.dispatch(UiCommand::Choice { menu_id, value }, cx);
                    });
                })
                .into_div()
        });
        Some(
            div()
                .id("extension-menu-dropdown")
                .role(gpui::Role::Menu)
                .occlude()
                .min_w(theme::scaled_px(148.))
                .max_w(theme::scaled_px(340.))
                .max_h(max_h)
                .flex()
                .flex_col()
                .py(theme::s_4())
                .rounded(theme::r_12())
                .bg(theme::menu_surface())
                .shadow(theme::native_menu_elevation())
                .ui_font()
                .text_size(theme::fs_14())
                .text_color(theme::text())
                .relative()
                .child(
                    div()
                        .id("extension-menu-rows")
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.menu_scroll)
                        .children(rows),
                )
                .into_any_element(),
        )
    }

    fn open_context_popup(&mut self, cx: &mut Context<Self>) {
        let Some(anchor) = self.context_anchor else {
            return;
        };
        if self.context_popup_open {
            self.context_popup_group.refresh(cx);
            return;
        }
        self.context_popup_open = true;
        self.context_cursor = self
            .view
            .as_ref()
            .and_then(|view| view.context_menu.as_ref())
            .and_then(|menu| menu.items.iter().position(|item| item.enabled));
        self.context_scroll.set_offset(gpui::point(px(0.), px(0.)));
        let entity = cx.entity();
        let weak = entity.downgrade();
        let content: crate::popup::Content = Rc::new(move |max_h, _window, cx| {
            let this = weak.upgrade()?;
            this.update(cx, |this, cx| this.render_context_popup(max_h, cx))
        });
        let group = self.context_popup_group.clone();
        let dismiss_entity = entity;
        let dismiss_group = group.clone();
        let dismiss: crate::popup::Dismiss = Rc::new(move |cx| {
            dismiss_entity.update(cx, |this, cx| {
                this.context_popup_open = false;
                this.context_anchor = None;
                dismiss_group.refresh(cx);
            });
        });
        let Some(owner) = self.context_owner else {
            return;
        };
        cx.defer(move |cx| {
            let _ = crate::popup::open(
                owner,
                crate::popup::Anchor::At(anchor.0, anchor.1),
                &group,
                content,
                dismiss,
                true,
                cx,
            );
        });
    }

    fn render_context_popup(
        &mut self,
        max_h: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.context_popup_open {
            return None;
        }
        let items = self.view.as_ref()?.context_menu.clone()?.items;
        let cursor = self.context_cursor;
        let entity = cx.entity();
        let rows = items.into_iter().enumerate().map(|(index, item)| {
            let action = item.action.clone();
            let entity = entity.clone();
            MenuRow::new(("extension-context-item", index), item.label)
                .marks(false)
                .highlighted(cursor == Some(index))
                .disabled(!item.enabled)
                .on_click(move |_, _, cx| {
                    let action = action.clone();
                    entity.update(cx, |this, cx| {
                        this.invoke_context(action, cx);
                    });
                })
                .into_div()
        });
        Some(
            div()
                .id("extension-context-menu")
                .role(gpui::Role::Menu)
                .occlude()
                .min_w(theme::scaled_px(240.))
                .max_w(theme::scaled_px(420.))
                .max_h(max_h)
                .flex()
                .flex_col()
                .py(theme::s_4())
                .rounded(theme::r_12())
                .bg(theme::menu_surface())
                .shadow(theme::native_menu_elevation())
                .ui_font()
                .text_size(theme::fs_14())
                .text_color(theme::text())
                .relative()
                .child(
                    div()
                        .id("extension-context-rows")
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.context_scroll)
                        .children(rows),
                )
                .into_any_element(),
        )
    }

    fn invoke_context(&mut self, action: ContextMenuAction, cx: &mut Context<Self>) {
        self.context_popup_open = false;
        self.context_anchor = None;
        self.context_popup_group.refresh(cx);
        match action {
            ContextMenuAction::Invoke { id } => self.dispatch(UiCommand::ContextAction { id }, cx),
            ContextMenuAction::PickDirectory { id, prompt } => Self::choose_export(id, prompt, cx),
        }
    }

    fn context_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self
            .view
            .as_ref()
            .and_then(|view| view.context_menu.as_ref())
        else {
            return false;
        };
        let enabled: Vec<_> = menu
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| item.enabled.then_some(index))
            .collect();
        let at = self
            .context_cursor
            .and_then(|cursor| enabled.iter().position(|index| *index == cursor));
        let to = match key {
            "down" => enabled
                .get(at.map_or(0, |at| (at + 1) % enabled.len()))
                .copied(),
            "up" => enabled
                .get(at.map_or_else(
                    || enabled.len().saturating_sub(1),
                    |at| (at + enabled.len() - 1) % enabled.len(),
                ))
                .copied(),
            "home" => enabled.first().copied(),
            "end" => enabled.last().copied(),
            "enter" | "space" => {
                if let Some(action) = self
                    .context_cursor
                    .and_then(|cursor| menu.items.get(cursor))
                    .filter(|item| item.enabled)
                    .map(|item| item.action.clone())
                {
                    self.invoke_context(action, cx);
                }
                return true;
            }
            "escape" => {
                self.context_popup_open = false;
                self.context_anchor = None;
                self.context_popup_group.refresh(cx);
                cx.notify();
                return true;
            }
            _ => return false,
        };
        self.context_cursor = to;
        if let Some(to) = to {
            self.context_scroll.scroll_to_item(to);
        }
        self.context_popup_group.refresh(cx);
        cx.notify();
        true
    }

    fn progress_active(&self) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.progress.is_some())
    }

    fn dispatch(&mut self, command: UiCommand, cx: &mut Context<Self>) {
        let Some(session) = self.host.clone() else {
            return;
        };
        if !command_allowed_while_progress(self.progress_active(), &command) {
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
        if matches!(command, UiCommand::Cancel) {
            self.pending_commands.clear();
            let generation = self.generation;
            let task = cx.background_spawn(async move { session.cancel() });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |this, cx| {
                    if this.generation != generation {
                        return;
                    }
                    match result {
                        Ok(_) => this.start_polling(cx),
                        Err(error) => this.fail(error, cx),
                    }
                    cx.notify();
                });
            })
            .detach();
            self.start_polling(cx);
            return;
        }
        if self.busy {
            self.pending_commands.push_back(PendingUi::Command(command));
            return;
        }
        let generation = self.generation;
        self.command_generation = self.command_generation.wrapping_add(1);
        let sequence = self.command_generation;
        self.busy = true;
        self.local_notice = None;
        let task = cx.background_spawn(async move { session.command(command).map(prepare_window) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation || this.command_generation != sequence {
                    return;
                }
                this.busy = false;
                match result {
                    Ok(prepared) => this.apply_prepared(prepared, cx),
                    Err(error) => this.fail(error, cx),
                }
                this.dispatch_pending(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn fail(&mut self, error: String, cx: &mut Context<Self>) {
        self.busy = false;
        self.pending_commands.clear();
        self.prompt = None;
        self.local_notice = Some(error);
        if let Some(view) = self.view.as_mut() {
            view.progress = None;
        }
        cx.notify();
    }

    fn dispatch_pending(&mut self, cx: &mut Context<Self>) {
        while !self.busy {
            let Some(command) = self.pending_commands.pop_front() else {
                break;
            };
            match command {
                PendingUi::Command(command) => self.dispatch(command, cx),
                PendingUi::Import(paths) => self.import_paths(paths, cx),
            }
        }
    }

    fn select_table(
        &mut self,
        control: &str,
        item: u64,
        additive: bool,
        range: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(content) = self.content.as_mut() else {
            return;
        };
        let Some(table) = prepared_table_mut(content, control) else {
            return;
        };
        let anchor = self
            .selection_anchors
            .get(control)
            .copied()
            .or(table.selected);
        let items =
            prepared_table_selection(&table.rows, &table.selection, item, anchor, additive, range);
        if !range {
            self.selection_anchors.insert(control.to_owned(), item);
        }
        table.selected = items
            .contains(&item)
            .then_some(item)
            .or_else(|| items.last().copied());
        table.selection = Arc::new(items.iter().copied().collect());
        self.active_table = Some(control.to_owned());
        self.dispatch(
            UiCommand::SelectMany {
                control: control.to_owned(),
                items,
            },
            cx,
        );
    }

    fn on_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.context_popup_open && self.context_key(&event.keystroke.key, cx) {
            cx.stop_propagation();
            return;
        }
        if self.prompt.is_some()
            || self.progress_active()
            || self.search.focus_handle(cx).is_focused(window)
        {
            return;
        }
        let overrides = &settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .shortcuts;
        if let Some(id) = host_shortcut(&event.keystroke, overrides) {
            self.dispatch(UiCommand::Shortcut { id: id.to_owned() }, cx);
            cx.stop_propagation();
            return;
        }
        if event.keystroke.key == "enter"
            && !event.keystroke.modifiers.modified()
            && let Some(control) = self.active_table.clone()
            && let Some(content) = self.content.as_ref()
            && let Some(item) = prepared_table(content, &control).and_then(|table| table.selected)
        {
            self.dispatch(UiCommand::Activate { control, item }, cx);
            cx.stop_propagation();
        }
    }

    fn on_toolbar(
        &mut self,
        item: ToolbarItem,
        anchor: Option<(i32, i32)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match item.action {
            ToolbarAction::Invoke { id } => self.dispatch(UiCommand::Toolbar { id }, cx),
            ToolbarAction::ToggleMenu { menu_id } => {
                window.focus(&self.focus, cx);
                self.search_visible = false;
                if self.active_menu.as_deref() == Some(menu_id.as_str()) && self.menu_popup_open {
                    self.menu_popup_open = false;
                    self.active_menu = None;
                    self.menu_popup_group.refresh(cx);
                    cx.notify();
                    return;
                }
                self.context_popup_open = false;
                self.context_anchor = None;
                self.context_popup_group.refresh(cx);
                self.active_menu = Some(menu_id);
                self.menu_anchor = anchor;
                self.menu_owner = Some(window.window_handle());
                self.open_menu_popup(cx);
                cx.notify();
            }
            ToolbarAction::ToggleSearch { input_id } => {
                if self
                    .view
                    .as_ref()
                    .and_then(|view| view.search.as_ref())
                    .is_some_and(|input| input.id == input_id)
                {
                    self.search_visible = true;
                    self.active_menu = None;
                    window.focus(&self.search.focus_handle(cx), cx);
                    cx.notify();
                }
            }
            ToolbarAction::Export {
                id,
                item_ids: _,
                prompt,
            } => Self::choose_export(id, prompt, cx),
        }
    }

    fn choose_export(action_id: String, prompt: Option<String>, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: prompt.map(Into::into),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = prompt.await else {
                return;
            };
            if paths.len() != 1 {
                return;
            }
            let destination = paths.remove(0);
            let _ = this.update(cx, |this, cx| {
                this.dispatch(
                    UiCommand::Export {
                        id: action_id,
                        destination,
                    },
                    cx,
                );
            });
        })
        .detach();
    }

    fn import_paths(&mut self, inputs: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.progress_active() || self.prompt.is_some() {
            return;
        }
        if self.busy {
            self.pending_commands.push_back(PendingUi::Import(inputs));
            return;
        }
        let Some(session) = self.host.clone() else {
            return;
        };
        let container = self
            .view
            .as_ref()
            .and_then(|view| view.drop_target.as_ref())
            .and_then(|target| target.container);
        let generation = self.generation;
        self.command_generation = self.command_generation.wrapping_add(1);
        let sequence = self.command_generation;
        self.busy = true;
        self.local_notice = None;
        let task = cx.background_spawn(async move {
            let result = session.import(&inputs, container);
            let view = session.refresh();
            view.map(|view| (prepare_window(view), result))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation || this.command_generation != sequence {
                    return;
                }
                match result {
                    Ok((prepared, result)) => {
                        this.busy = false;
                        this.apply_prepared(prepared, cx);
                        if let Err(error) = result {
                            this.local_notice = Some(error);
                        }
                    }
                    Err(error) => this.fail(error, cx),
                }
                this.dispatch_pending(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_prompt(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let prompt = self.prompt.as_ref()?;
        let model = &prompt.model;
        let cancel = Button::new("extension-prompt-cancel", model.cancel.clone())
            .size(ButtonSize::Regular)
            .key_stop()
            .on_click(cx.listener(|this, _, _, cx| this.answer_prompt(None, cx)));
        let choices = model.choices.iter().enumerate().map(|(index, choice)| {
            let value = choice.value.clone();
            Button::new(("extension-prompt-choice", index), choice.label.clone())
                .size(ButtonSize::Regular)
                .key_stop()
                .variant(if choice.destructive {
                    ButtonVariant::Danger
                } else if index == 0 {
                    ButtonVariant::Primary
                } else {
                    ButtonVariant::Standard
                })
                .on_click(
                    cx.listener(move |this, _, _, cx| this.answer_prompt(Some(value.clone()), cx)),
                )
        });
        let mut dialog = Dialog::new("extension-prompt", model.title.clone())
            .message(model.message.clone())
            .focus_scope(&self.prompt_focus)
            .key_context(PROMPT_CONTEXT)
            .on_action(cx.listener(|this, _: &CancelPrompt, _, cx| this.answer_prompt(None, cx)))
            .on_action(cx.listener(|this, _: &SubmitPrompt, _, cx| {
                let answer = this
                    .prompt
                    .as_ref()
                    .and_then(|prompt| prompt.model.choices.first())
                    .map(|choice| choice.value.clone());
                this.answer_prompt(answer, cx);
            }));
        if let Some(input) = &prompt.input {
            dialog = dialog.child(arke_ui::components::field(input, window, cx));
        }
        Some(
            dialog
                .buttons(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .gap(theme::s_8())
                        .key_context(arke_ui::components::dialog::BUTTONS_CONTEXT)
                        .child(cancel)
                        .children(choices),
                )
                .into_any_element(),
        )
    }

    fn semantic_icon(icon: SemanticIcon) -> Icon {
        match icon {
            SemanticIcon::Export => Icon::KfDownload,
            SemanticIcon::Search => Icon::Search,
            SemanticIcon::Text => Icon::PageLine,
            SemanticIcon::Action => Icon::Bolt,
            SemanticIcon::Container => Icon::FtArchive,
            SemanticIcon::Folder => Icon::Folder,
            SemanticIcon::File => Icon::FileExt,
            SemanticIcon::Image => Icon::Image,
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one row builder keeps generic cell layout, selection and optional native drag behavior together"
    )]
    fn table_row(
        row: &TableRow,
        selected: bool,
        drag: Option<ItemDrag>,
        control: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = row.id;
        let semantic_icon = row.icon;
        let cells = row.cells.as_slice();
        let cell_dates = row.cell_dates.as_slice();
        let control_click = control.to_owned();
        let is_directory = matches!(semantic_icon, SemanticIcon::Folder);
        let first: gpui::SharedString = cells
            .first()
            .cloned()
            .map_or_else(gpui::SharedString::default, gpui::SharedString::from);
        let row_icon = if is_directory {
            crate::explorer::kind_icon(arke_core::filetype::FileKind::Folder, theme::icon())
        } else {
            crate::explorer::path_icon(Path::new(first.as_ref()), theme::icon())
        };
        let label = first.clone();
        let control_right_click = control_click.clone();
        let element = div()
            .id(("extension-table-row", id as usize))
            .h(theme::h_row_compact())
            .w_full()
            .flex()
            .items_center()
            .text_size(theme::fs_12())
            .text_color(theme::text())
            .when(selected, |d| d.bg(theme::wash_strong()))
            .hover(|s| s.bg(theme::wash()))
            .cursor_pointer()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_6())
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .pl(theme::s_8())
                    .child(row_icon)
                    .child(div().truncate().child(first)),
            )
            .children(cells.iter().skip(1).enumerate().map(|(index, cell)| {
                let column = index + 1;
                let text: gpui::SharedString = cell_dates
                    .iter()
                    .find(|(dated, _)| *dated == column)
                    .map_or_else(
                        || gpui::SharedString::from(std::sync::Arc::clone(cell)),
                        |(_, timestamp)| gpui::SharedString::from(format_host_date(*timestamp)),
                    );
                div()
                    .w(column_width(index))
                    .pl(if index >= 2 { theme::s_8() } else { px(0.) })
                    .pr(if index < 2 { theme::s_8() } else { px(0.) })
                    .when(index < 2, gpui::Styled::text_right)
                    .truncate()
                    .text_color(theme::text_muted())
                    .child(text)
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                window.focus(&this.focus, cx);
                if event.click_count() >= 2 {
                    this.dispatch(
                        UiCommand::Activate {
                            control: control_click.clone(),
                            item: id,
                        },
                        cx,
                    );
                } else {
                    let modifiers = event.modifiers();
                    this.select_table(
                        &control_click,
                        id,
                        modifiers.secondary(cx),
                        modifiers.shift,
                        cx,
                    );
                }
            }))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    this.context_anchor = Some(crate::popup::to_screen(window, event.position));
                    this.context_owner = Some(window.window_handle());
                    this.context_popup_open = false;
                    this.context_popup_group.refresh(cx);
                    this.menu_popup_open = false;
                    this.active_menu = None;
                    this.menu_popup_group.refresh(cx);
                    this.dispatch(
                        UiCommand::Context {
                            control: control_right_click.clone(),
                            item: id,
                        },
                        cx,
                    );
                }),
            );
        let Some(drag) = drag else {
            return element.into_any_element();
        };
        let drag_label = label;
        let element = element.on_drag(drag, move |dragged, _, _, cx| {
            if let Some(first) = dragged.entries().first() {
                log::info!("extension drag started entry {} ({})", first.id, first.name);
            }
            let label = drag_label.clone();
            cx.new(|_| DragPreview { label })
        });
        #[cfg(target_os = "macos")]
        let element = element.external_drag_payload(|dragged: &ItemDrag, _, _| {
            let entries = dragged.entries();
            log::info!(
                "extension drag leaving window, preparing {} promise(s) from {}",
                entries.len(),
                dragged.target.display()
            );
            let mut promises = Vec::new();
            for entry in entries {
                let session = dragged.session.clone();
                let id = entry.id;
                let name = entry.name.clone();
                promises.push(gpui::FilePromise::new(
                    dragged.target.clone(),
                    name.clone(),
                    entry.is_directory,
                    move |destination| {
                        let result = write_promised_file(&session, id, &name, destination);
                        match &result {
                            Ok(()) => log::info!(
                                "extension promise wrote entry {id} ({name}) to {}",
                                destination.display()
                            ),
                            Err(error) => log::warn!(
                                "extension promise failed entry {id} ({name}) at {}: {error}",
                                destination.display()
                            ),
                        }
                        result
                    },
                ));
            }
            Some(ExternalDragPayload::PromisedFiles(promises.into()))
        });
        element.into_any_element()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one exhaustive renderer for every generic UI primitive keeps the host runtime compact"
    )]
    fn render_node(
        node: &PreparedNode,
        target: &Path,
        host: Option<&HostSession>,
        drag_sources: &[String],
        progress_blocking: bool,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            PreparedNode::Row { children } => div()
                .flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .gap(theme::s_8())
                .children(children.iter().map(|child| {
                    Self::render_node(
                        child,
                        target,
                        host,
                        drag_sources,
                        progress_blocking,
                        scale,
                        cx,
                    )
                }))
                .into_any_element(),
            PreparedNode::Column { children } => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .children(children.iter().map(|child| {
                    Self::render_node(
                        child,
                        target,
                        host,
                        drag_sources,
                        progress_blocking,
                        scale,
                        cx,
                    )
                }))
                .into_any_element(),
            PreparedNode::Split {
                axis,
                fraction,
                first,
                second,
            } => match axis {
                SplitAxis::Horizontal => div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .w(relative(fraction.clamp(0.05, 0.95)))
                            .h_full()
                            .min_w_0()
                            .flex()
                            .child(Self::render_node(
                                first,
                                target,
                                host,
                                drag_sources,
                                progress_blocking,
                                scale,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .border_l_1()
                            .border_color(theme::line())
                            .child(Self::render_node(
                                second,
                                target,
                                host,
                                drag_sources,
                                progress_blocking,
                                scale,
                                cx,
                            )),
                    )
                    .into_any_element(),
                SplitAxis::Vertical => div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(
                        div()
                            .h(relative(fraction.clamp(0.05, 0.95)))
                            .min_h_0()
                            .flex()
                            .child(Self::render_node(
                                first,
                                target,
                                host,
                                drag_sources,
                                progress_blocking,
                                scale,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .border_t_1()
                            .border_color(theme::line())
                            .child(Self::render_node(
                                second,
                                target,
                                host,
                                drag_sources,
                                progress_blocking,
                                scale,
                                cx,
                            )),
                    )
                    .into_any_element(),
            },
            PreparedNode::Tree { id, nodes } => {
                let control = id.clone();
                let mut tree = div()
                    .id(format!("extension-tree-{id}"))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(theme::s_4());
                for node in nodes.iter() {
                    let item = node.id;
                    let control_click = control.clone();
                    let control_right_click = control.clone();
                    let icon = if node.is_dir {
                        crate::explorer::kind_icon(
                            arke_core::filetype::FileKind::Folder,
                            theme::icon(),
                        )
                    } else {
                        crate::explorer::path_icon(Path::new(&node.label), theme::icon())
                    };
                    let indent = theme::scaled_px(f32::from(node.depth) * 16.);
                    tree = tree.child(
                        div()
                            .id(("extension-tree-node", item as usize))
                            .h(theme::h_row_side())
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(theme::s_4())
                            .pl(indent + theme::s_8())
                            .pr(theme::s_8())
                            .rounded(theme::r_8())
                            .text_size(theme::fs_13())
                            .when(node.selected, |d| {
                                d.bg(theme::wash_strong())
                                    .text_color(theme::text())
                                    .font_weight(gpui::FontWeight::MEDIUM)
                            })
                            .when(!node.selected, |d| d.hover(|s| s.bg(theme::wash())))
                            .cursor_pointer()
                            .child(icon)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .pl(theme::s_4())
                                    .child(node.label.clone()),
                            )
                            .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                                this.dispatch(
                                    UiCommand::Select {
                                        control: control_click.clone(),
                                        item,
                                    },
                                    cx,
                                );
                            }))
                            .on_mouse_down(
                                gpui::MouseButton::Right,
                                cx.listener(
                                    move |this, event: &gpui::MouseDownEvent, window, cx| {
                                        window.focus(&this.focus, cx);
                                        this.context_anchor =
                                            Some(crate::popup::to_screen(window, event.position));
                                        this.context_owner = Some(window.window_handle());
                                        this.context_popup_open = false;
                                        this.context_popup_group.refresh(cx);
                                        this.dispatch(
                                            UiCommand::Context {
                                                control: control_right_click.clone(),
                                                item,
                                            },
                                            cx,
                                        );
                                    },
                                ),
                            ),
                    );
                }
                tree.into_any_element()
            }
            PreparedNode::Table(table) => {
                let control = table.id.clone();
                let selected = table.selected;
                let selection = Arc::clone(&table.selection);
                let rows = Arc::clone(&table.rows);
                let draggable =
                    !progress_blocking && drag_sources.iter().any(|source| source == &table.id);
                let drag_target = target.to_path_buf();
                let drag_session = host.cloned().filter(|_| draggable);
                let header =
                    div()
                        .h(theme::h_row_compact())
                        .flex_none()
                        .flex()
                        .items_center()
                        .border_b_1()
                        .border_color(theme::line())
                        .bg(theme::paper())
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .pl(theme::s_8())
                                .child(table.columns.first().cloned().unwrap_or_default()),
                        )
                        .children(table.columns.iter().skip(1).enumerate().map(
                            |(index, label)| {
                                div()
                                    .w(column_width(index))
                                    .pl(if index >= 2 { theme::s_8() } else { px(0.) })
                                    .pr(if index < 2 { theme::s_8() } else { px(0.) })
                                    .when(index < 2, gpui::Styled::text_right)
                                    .child(label.clone())
                            },
                        ));
                let row_count = rows.len();
                let range_control = control.clone();
                let list = uniform_list(
                    format!("extension-table-{control}"),
                    row_count,
                    cx.processor(move |_this, range: std::ops::Range<usize>, _window, cx| {
                        range
                            .map(|index| {
                                let row = &rows[index];
                                let selected_row =
                                    selection.contains(&row.id) || Some(row.id) == selected;
                                let drag = drag_session.as_ref().map(|session| ItemDrag {
                                    target: drag_target.clone(),
                                    session: session.clone(),
                                    row_id: row.id,
                                    rows: Arc::clone(&rows),
                                    selected,
                                    selection: Arc::clone(&selection),
                                });
                                Self::table_row(row, selected_row, drag, &range_control, cx)
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .size_full();
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .bg(theme::paper())
                    .child(header)
                    .child(div().flex_1().min_h_0().child(list))
                    .into_any_element()
            }
            PreparedNode::Image(state) => Self::image_node(state, scale).into_any_element(),
            PreparedNode::Text { text, role } => {
                let content = match role {
                    TextRole::Title => theme::type_window_title(div()).child(text.clone()),
                    TextRole::Body => div().child(text.clone()),
                    TextRole::Muted => div().text_color(theme::text_muted()).child(text.clone()),
                    TextRole::Caption => theme::type_caption(div()).child(text.clone()),
                };
                div().flex_none().child(content).into_any_element()
            }
            PreparedNode::Spacer => div().flex_1().into_any_element(),
            PreparedNode::Divider => div()
                .flex_none()
                .w_full()
                .h(theme::scaled_px(1.))
                .bg(theme::line())
                .into_any_element(),
        }
    }

    fn image_node(state: &PreparedImage, scale: f32) -> AnyElement {
        match state {
            PreparedImage::Empty => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::text_subtle())
                .child(t!("extensions.image_empty").into_owned())
                .into_any_element(),
            PreparedImage::Encoded(image) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(theme::s_8())
                .child(
                    img(Arc::clone(image))
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element(),
            PreparedImage::Render {
                image,
                width,
                height,
            } => {
                let logical_scale = scale.max(1.);
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(theme::s_8())
                    .child(
                        img(Arc::clone(image))
                            .max_w_full()
                            .max_h_full()
                            .max_w(px(*width as f32 / logical_scale))
                            .max_h(px(*height as f32 / logical_scale))
                            .object_fit(ObjectFit::Contain),
                    )
                    .into_any_element()
            }
            PreparedImage::Unavailable => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::text_muted())
                .child(t!("extensions.image_unavailable").into_owned())
                .into_any_element(),
            PreparedImage::Error(error) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(theme::s_16())
                .text_center()
                .text_color(theme::text_muted())
                .child(error.clone())
                .into_any_element(),
        }
    }
}

fn this_update_search(
    this: &mut ExtensionWindow,
    input: SearchInput,
    current: String,
    cx: &mut Context<ExtensionWindow>,
) {
    this.syncing_search = true;
    let value = input.value.clone();
    this.search.update(cx, |field, cx| {
        field.set_placeholder(input.placeholder, cx);
        if current != value {
            field.set_text(value, cx);
        }
    });
    this.syncing_search = false;
}

fn column_width(index: usize) -> gpui::Pixels {
    match index {
        0 | 1 => theme::scaled_px(96.),
        2 => theme::scaled_px(110.),
        _ => theme::scaled_px(170.),
    }
}

fn format_host_date(seconds: i64) -> String {
    let Ok(seconds) = u64::try_from(seconds) else {
        return "—".into();
    };
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
    let shell = crate::platform::SystemShell;
    let shell: &dyn crate::shell::Shell = &shell;
    if crate::prefs::full_dates() {
        shell.format_time(time)
    } else {
        shell.format_time_short(time)
    }
}

fn prepare_window(mut view: WindowView) -> PreparedWindow {
    prepare_view(&mut view);
    PreparedWindow::from_view(view)
}

fn prepare_view(view: &mut WindowView) {
    prepare_node(&mut view.content);
}

fn prepare_node(node: &mut ViewNode) {
    match node {
        ViewNode::Row { children } | ViewNode::Column { children } => {
            for child in children {
                prepare_node(child);
            }
        }
        ViewNode::Split { first, second, .. } => {
            prepare_node(first);
            prepare_node(second);
        }
        ViewNode::Image { state } => match state {
            ImagePreview::Native { bytes, hint } => {
                let bytes = std::mem::take(bytes);
                let hint = hint.clone();
                *state = decode_native_image(&bytes, &hint);
            }
            ImagePreview::Ready { bytes, format } => {
                let format = match format {
                    ExtensionImage::Png => image::ImageFormat::Png,
                    ExtensionImage::Jpeg => image::ImageFormat::Jpeg,
                    ExtensionImage::Bmp => image::ImageFormat::Bmp,
                };
                *state = match arke_core::thumbs::load_image(bytes, format) {
                    Ok(decoded) => {
                        let rgba = decoded.into_rgba8();
                        let (width, height) = rgba.dimensions();
                        ImagePreview::Rgba {
                            width,
                            height,
                            pixels: rgba.into_raw(),
                        }
                    }
                    Err(error) => ImagePreview::Error(error.to_string()),
                };
            }
            ImagePreview::Empty | ImagePreview::Rgba { .. } | ImagePreview::Error(_) => {}
        },
        ViewNode::Tree { .. }
        | ViewNode::Table { .. }
        | ViewNode::Text { .. }
        | ViewNode::Spacer
        | ViewNode::Divider => {}
    }
}

#[cfg(target_os = "macos")]
fn decode_native_image(bytes: &[u8], _hint: &str) -> ImagePreview {
    match crate::platform::load_native_image_rgba_bytes(bytes, 4096, &|| false) {
        Ok((width, height, pixels)) => ImagePreview::Rgba {
            width,
            height,
            pixels,
        },
        Err(error) => ImagePreview::Error(error.to_string()),
    }
}

#[cfg(not(target_os = "macos"))]
fn decode_native_image(_bytes: &[u8], _hint: &str) -> ImagePreview {
    ImagePreview::Error(t!("extensions.image_unavailable").into_owned())
}

fn stamp_text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn format_stamp(stamp: &BuildStamp) -> String {
    format!(
        "generation={}, panic_abort={}, rustc={}, target={}, host={}",
        stamp.interface_generation,
        stamp.panic_abort,
        stamp_text(&stamp.rustc),
        stamp_text(&stamp.target),
        stamp_text(&stamp.host_version)
    )
}

fn open_host(
    library: PathBuf,
    contribution: String,
    target: PathBuf,
    locale: String,
) -> Result<OpenResult, String> {
    let loaded = load_extension(&library)?;
    let session = open_extension(
        loaded.extension.as_ref(),
        arke_extension_api::OpenRequest {
            target,
            locale,
            contribution,
            cache_dir: crate::paths::extension_cache_dir(),
            local_time: extension_local_time,
        },
    )?;
    let host = HostSession::new(loaded, session);
    let view = host.view()?;
    let prepared = prepare_window(view);
    Ok(OpenResult { host, prepared })
}

fn open_extension(
    extension: &dyn Extension,
    request: arke_extension_api::OpenRequest,
) -> Result<Box<dyn ExtensionSession>, String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| extension.open(request))) {
        Ok(Ok(session)) => Ok(session),
        Ok(Err(error)) => Err(error.message),
        Err(payload) => {
            drop(payload);
            Err(extension_failed())
        }
    }
}

/// Loads one bundled extension after checking its data-only build stamp. Only host mode calls this.
/// Writes one promised entry into the URL supplied by macOS. Finder may pre-create an empty
/// placeholder at the destination; extensions export only into a fresh path, so replace a
/// verified empty placeholder with the staged result and never overwrite user content.
fn write_promised_file(
    session: &HostSession,
    id: u64,
    name: &str,
    destination: &Path,
) -> std::io::Result<()> {
    log::info!(
        "extension promise export waiting for session: entry {id} ({name}) -> {}",
        destination.display()
    );
    write_promised_export(destination, name, |target| {
        log::info!("extension promise export writing to {}", target.display());
        let result = session.export(&[id], target);
        log::info!("extension promise export returned: ok={}", result.is_ok());
        result
    })
}

fn write_promised_export(
    destination: &Path,
    name: &str,
    export: impl FnOnce(&Path) -> Result<(), String>,
) -> std::io::Result<()> {
    if !destination.exists() {
        return export(destination).map_err(std::io::Error::other);
    }
    let metadata = std::fs::symlink_metadata(destination)?;
    if !empty_promise_placeholder(&metadata, destination)? {
        return Err(already_exists(name));
    }
    let parent = destination
        .parent()
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let staging = parent.join(format!(
        ".arkex-promise-{}-{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let cleanup = || {
        let _ = std::fs::remove_file(&staging);
        let _ = std::fs::remove_dir_all(&staging);
    };
    if let Err(error) = export(&staging) {
        cleanup();
        return Err(std::io::Error::other(error));
    }
    let metadata = match std::fs::symlink_metadata(destination) {
        Ok(metadata) => metadata,
        Err(error) => {
            cleanup();
            return Err(error);
        }
    };
    if !empty_promise_placeholder(&metadata, destination)? {
        cleanup();
        return Err(already_exists(name));
    }
    let removed = if metadata.is_dir() {
        std::fs::remove_dir(destination)
    } else {
        std::fs::remove_file(destination)
    };
    if let Err(error) = removed {
        cleanup();
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&staging, destination) {
        cleanup();
        return Err(error);
    }
    Ok(())
}

fn empty_promise_placeholder(
    metadata: &std::fs::Metadata,
    destination: &Path,
) -> std::io::Result<bool> {
    if metadata.is_file() {
        return Ok(metadata.len() == 0);
    }
    if metadata.is_dir() {
        return Ok(std::fs::read_dir(destination)?.next().is_none());
    }
    Ok(false)
}

fn already_exists(name: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!("{name} already exists at destination"),
    )
}

fn load_extension(path: &Path) -> Result<LoadedExtension, String> {
    // SAFETY: the library path comes from the bundled extension catalog and is loaded into this
    // dedicated helper process, never the normal ArkeX process.
    let library = unsafe { libloading::Library::new(path) }
        .map_err(|error| format!("Could not load {}: {error}", path.display()))?;
    // SAFETY: the build stamp is exported as plain immutable data by our lockstep extension.
    let stamp_symbol = unsafe { library.get::<*const BuildStamp>(b"ARKEX_EXTENSION_STAMP\0") }
        .map_err(|error| format!("Extension build stamp is missing: {error}"))?;
    let loaded_stamp = *stamp_symbol;
    if loaded_stamp.is_null() {
        return Err("Extension build stamp is null".into());
    }
    // SAFETY: the extension exports a valid BuildStamp at the non-null address just read.
    let loaded_stamp = unsafe { std::ptr::read_unaligned(loaded_stamp) };
    if loaded_stamp != BUILD_STAMP {
        return Err(format!(
            "This extension does not match this ArkeX build.\nHost: {}\nExtension: {}",
            format_stamp(&BUILD_STAMP),
            format_stamp(&loaded_stamp)
        ));
    }
    // SAFETY: the entry symbol is part of the validated lockstep extension interface.
    let entry = unsafe {
        library.get::<unsafe extern "Rust" fn() -> Box<dyn Extension>>(b"arke_extension_entry\0")
    }
    .map_err(|error| format!("Extension entry is missing: {error}"))?;
    let extension = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: the library matches this exact build and entry ABI.
        unsafe { entry() }
    }))
    .map_err(|payload| {
        drop(payload);
        "The extension panicked while starting".to_owned()
    })?;
    Ok(LoadedExtension {
        extension,
        _library: library,
    })
}

impl Render for ExtensionWindow {
    #[expect(
        clippy::too_many_lines,
        reason = "one root render composes the generic toolbar, menus, content primitives and status bar"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        a11y::sync(window);
        let prompt_id = self.prompt.as_ref().map(|prompt| prompt.model.id.clone());
        if prompt_id != self.focused_prompt {
            if prompt_id.is_some() {
                if self.focused_prompt.is_none() {
                    self.previous_focus = window.focused(cx).or_else(|| Some(self.focus.clone()));
                }
                let focus = self
                    .prompt
                    .as_ref()
                    .and_then(|prompt| prompt.input.as_ref())
                    .map_or_else(|| self.prompt_focus.clone(), |input| input.focus_handle(cx));
                cx.defer_in(window, move |_, window, cx| window.focus(&focus, cx));
            } else if let Some(focus) = self.previous_focus.take() {
                cx.defer_in(window, move |_, window, cx| window.focus(&focus, cx));
            }
            self.focused_prompt = prompt_id;
        }
        if self.title != self.shown_title {
            window.set_window_title(&self.title);
            self.shown_title = self.title.clone();
        }
        if !self.size_applied
            && let Some(view) = &self.view
        {
            window.resize(size(
                theme::scaled_px(view.preferred_width),
                theme::scaled_px(view.preferred_height),
            ));
            self.size_applied = true;
        }
        let progress = self.view.as_ref().and_then(|view| view.progress.clone());
        if progress.is_some() && self.prompt.is_none() && !self.progress_focus_active {
            self.progress_focus_active = true;
            self.progress_previous_focus = window.focused(cx).or_else(|| Some(self.focus.clone()));
            cx.defer_in(window, |this, window, cx| {
                window.focus(&this.progress_focus, cx);
            });
        } else if progress.is_none() && self.progress_focus_active {
            self.progress_focus_active = false;
            if let Some(focus) = self.progress_previous_focus.take() {
                if self.prompt.is_none() {
                    cx.defer_in(window, move |_, window, cx| window.focus(&focus, cx));
                } else if self.previous_focus.as_ref() == Some(&self.progress_focus) {
                    self.previous_focus = Some(focus);
                }
            }
        }
        let progress_blocking = progress.is_some();
        let toolbar = self
            .view
            .as_ref()
            .map_or_default(|view| view.toolbar.clone());
        let search_name = self
            .view
            .as_ref()
            .and_then(|view| view.search.as_ref())
            .map_or_default(|search| search.placeholder.clone());
        let status_left = self
            .view
            .as_ref()
            .map_or_default(|view| view.status_left.clone());
        let status_right = self
            .view
            .as_ref()
            .map_or_default(|view| view.status_right.clone());
        let notice = self
            .local_notice
            .clone()
            .or_else(|| self.view.as_ref().and_then(|view| view.notice.clone()));
        let drop_target = self.view.as_ref().and_then(|view| view.drop_target.clone());
        let drag_sources = self
            .view
            .as_ref()
            .map_or(&[][..], |view| view.drag_sources.as_slice());
        let scale = window.scale_factor();
        let error = self.error.clone();
        let title = self.title.clone();
        let loading = self.content.is_none() && error.is_none();
        let busy = self.busy;
        let search_visible = self.search_visible;
        let focused = self.search.focus_handle(cx).is_focused(window);
        let search_typed = !self.search.read(cx).text().is_empty();

        let mut root = div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme::frame())
            .text_color(theme::text())
            .ui_font()
            .overflow_hidden();

        let mut bar = div()
            .id("extension-titlebar")
            .caption_area(WindowControlArea::Drag)
            .h(theme::scaled_px(44.))
            .flex_none()
            .flex()
            .items_center()
            .gap(theme::s_4())
            .pr(theme::s_12())
            .pl(theme::s_16().max(crate::caption::leading_inset()))
            .bg(theme::frame())
            .border_b_1()
            .border_color(theme::line())
            .child(
                div()
                    .mr(theme::s_12())
                    .min_w_0()
                    .truncate()
                    .text_size(theme::fs_13())
                    .text_color(theme::text_muted())
                    .child(title.clone()),
            );
        for (index, item) in toolbar.into_iter().enumerate() {
            let enabled = item.enabled && !busy && !progress_blocking;
            let toolbar_item = item.clone();
            bar = bar.child(
                Button::new(("extension-toolbar", index), item.label)
                    .icon(Self::semantic_icon(item.icon))
                    .variant(ButtonVariant::Quiet)
                    .size(ButtonSize::Regular)
                    .disabled(!enabled)
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.on_toolbar(
                            toolbar_item.clone(),
                            Some(crate::popup::to_screen(window, event.position())),
                            window,
                            cx,
                        );
                    })),
            );
        }
        if search_visible && !search_name.is_empty() {
            let (fill, line) = arke_ui::components::search_field(focused, search_typed);
            bar = bar.child(
                div()
                    .h(theme::h_ctl())
                    .w(theme::scaled_px(190.))
                    .ml(theme::s_8())
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .gap(theme::s_6())
                    .rounded(theme::r_8())
                    .border_1()
                    .bg(fill)
                    .border_color(line)
                    .child(
                        gpui::svg()
                            .path(Icon::Search.path())
                            .size(theme::icon_sm())
                            .text_color(theme::text_subtle()),
                    )
                    .child(self.search.clone()),
            );
        }
        bar = bar.child(
            div()
                .id("extension-toolbar-drag")
                .caption_area(WindowControlArea::Drag)
                .flex_1()
                .h_full(),
        );
        root = root.child(bar);

        if let Some(notice) = notice {
            root = root.child(
                div()
                    .flex_none()
                    .px(theme::s_12())
                    .py(theme::s_6())
                    .bg(theme::card())
                    .border_b_1()
                    .border_color(theme::line())
                    .text_color(theme::text_muted())
                    .child(notice),
            );
        }

        let body: AnyElement = if loading {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::text_muted())
                .child(title)
                .into_any_element()
        } else if let Some(error) = error {
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(theme::s_12())
                .p(theme::s_24())
                .text_center()
                .text_color(theme::text_muted())
                .child(error)
                .into_any_element()
        } else {
            let mut content = div().flex().flex_1().min_w_0().min_h_0();
            if drop_target.is_some() {
                content = content.can_drop(|_, _, _| true).on_drop(cx.listener(
                    |this, paths: &ExternalPaths, _window, cx| {
                        this.import_paths(paths.paths().to_vec(), cx);
                    },
                ));
            }
            let rendered = self.content.as_ref().map_or_else(
                || div().flex_1().into_any_element(),
                |node| {
                    Self::render_node(
                        node,
                        &self.target,
                        self.host.as_ref(),
                        drag_sources,
                        progress_blocking,
                        scale,
                        cx,
                    )
                },
            );
            content.child(rendered).into_any_element()
        };
        root = root.child(div().flex().flex_1().min_h_0().child(body));

        root = root.child(
            div()
                .h(theme::scaled_px(28.))
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .gap(theme::s_12())
                .px(theme::s_12())
                .bg(theme::frame())
                .border_t_1()
                .border_color(theme::line())
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .child(div().truncate().child(status_left))
                .child(div().truncate().child(status_right)),
        );
        if let Some(progress) = progress {
            let fraction = if progress.total > 0 {
                (progress.done as f32 / progress.total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mut dialog = Dialog::new("extension-progress-dialog", progress.label)
                .focus_scope(&self.progress_focus)
                .key_context(PROGRESS_CONTEXT)
                .on_action(cx.listener(|this, _: &CancelProgress, _, cx| {
                    this.dispatch(UiCommand::Cancel, cx);
                }));
            if progress.total > 0 {
                dialog = dialog.message(format!("{} / {}", progress.done, progress.total));
            }
            root = root.child(
                dialog
                    .child(
                        div()
                            .id("extension-progress-bar")
                            .a11y_progress((progress.total > 0).then_some(fraction))
                            .w_full()
                            .h(theme::s_4())
                            .rounded(theme::R_FULL)
                            .bg(theme::line())
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(fraction))
                                    .rounded(theme::R_FULL)
                                    .bg(theme::signal()),
                            ),
                    )
                    .buttons(DialogButtons::single(
                        Button::new("extension-progress-cancel", t!("toast.cancel").into_owned())
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.dispatch(UiCommand::Cancel, cx);
                            })),
                    )),
            );
        }
        if let Some(prompt) = self.render_prompt(window, cx) {
            root = root.child(prompt);
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RecordingSession {
        view: WindowView,
        commands: Arc<Mutex<Vec<UiCommand>>>,
    }

    impl ExtensionSession for RecordingSession {
        fn view(&self) -> WindowView {
            self.view.clone()
        }

        fn command(&mut self, command: UiCommand) -> WindowView {
            self.commands.lock().push(command.clone());
            match command {
                UiCommand::Prompt { .. } => self.view.prompt = None,
                UiCommand::HostResult { .. } => self.view.request = None,
                UiCommand::SelectMany { control, items } => {
                    if let Some((_, primary, selection)) =
                        table_mut(&mut self.view.content, &control)
                    {
                        *primary = items.last().copied();
                        *selection = items;
                    }
                }
                _ => {}
            }
            self.view.clone()
        }
    }

    fn entity_fixture(
        cx: &mut gpui::TestAppContext,
        view: WindowView,
        shell: Arc<dyn Shell>,
    ) -> (Entity<ExtensionWindow>, Arc<Mutex<Vec<UiCommand>>>) {
        let commands = Arc::new(Mutex::new(Vec::new()));
        let host = HostSession::without_library(Box::new(RecordingSession {
            view: view.clone(),
            commands: Arc::clone(&commands),
        }));
        let entity = cx.new(|cx| {
            let mut window = ExtensionWindow::unopened(
                PathBuf::new(),
                "fixture:open".into(),
                PathBuf::from("fixture"),
                "en".into(),
                "Fixture".into(),
                cx,
            );
            window.shell = shell;
            window.host = Some(host);
            window.busy = false;
            window.apply_view(view, cx);
            window
        });
        (entity, commands)
    }

    fn table_fixture() -> Vec<TableRow> {
        (1..=5)
            .map(|id| TableRow {
                id,
                icon: SemanticIcon::File,
                cells: vec![format!("file-{id}").into()],
                cell_dates: Vec::new(),
            })
            .collect()
    }

    #[test]
    fn range_and_additive_selection_follow_visible_order_and_anchor() {
        let rows = table_fixture();
        assert_eq!(
            table_selection(&rows, &[2], 4, Some(2), false, true),
            [2, 3, 4]
        );
        assert_eq!(
            table_selection(&rows, &[1, 5], 4, Some(2), true, true),
            [1, 2, 3, 4, 5]
        );
        assert_eq!(
            table_selection(&rows, &[2, 4], 2, Some(2), true, false),
            [4]
        );
        assert_eq!(table_selection(&rows, &[4], 2, Some(4), false, false), [2]);
        assert_eq!(table_selection(&rows, &[4], 2, Some(99), false, true), [2]);
    }

    #[test]
    fn host_shortcuts_follow_registry_overrides_and_native_delete_mapping() {
        let key =
            |chord| gpui::Keystroke::parse_with_os(chord, gpui::OperatingSystem::Windows).unwrap();
        let mut overrides = crate::commands::Overrides::new();
        let copy = crate::commands::find("copy").unwrap();
        let default = crate::commands::keys_of(copy, &overrides)[0].clone();
        assert_eq!(host_shortcut(&key(&default), &overrides), Some("copy"));
        crate::commands::assign(&mut overrides, "copy", Some(0), "alt-k", false);
        assert_eq!(host_shortcut(&key("alt-k"), &overrides), Some("copy"));
        assert_eq!(host_shortcut(&key(&default), &overrides), None);
        if cfg!(target_os = "macos") {
            assert_eq!(host_shortcut(&key("backspace"), &overrides), Some("delete"));
            overrides.insert("delete".into(), Vec::new());
            assert_eq!(host_shortcut(&key("backspace"), &overrides), None);
        }
    }

    #[gpui::test]
    fn prompt_answers_clear_the_field_and_round_trip_through_the_session(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut view = view_fixture();
        view.prompt = Some(PromptView {
            id: "unlock".into(),
            title: "Unlock fixture".into(),
            message: "Enter the fixture password".into(),
            input: Some(arke_extension_api::PromptInput {
                value: String::new(),
                placeholder: "Password".into(),
                secret: true,
            }),
            choices: vec![arke_extension_api::PromptChoice {
                value: "unlock".into(),
                label: "Unlock".into(),
                destructive: false,
            }],
            cancel: "Cancel".into(),
        });
        let (entity, commands) =
            entity_fixture(cx, view, Arc::new(crate::tests::FakeShell::default()));
        entity.update(cx, |window, cx| {
            let input = window.prompt.as_ref().unwrap().input.clone().unwrap();
            input.update(cx, |input, cx| input.set_text("fixture-secret", cx));
            window.answer_prompt(Some("unlock".into()), cx);
            assert!(
                window.prompt.is_none(),
                "the field and its history are dropped after answering"
            );
        });
        cx.run_until_parked();
        assert_eq!(
            commands.lock().as_slice(),
            &[UiCommand::Prompt {
                id: "unlock".into(),
                answer: Some("unlock".into()),
                input: Some("fixture-secret".into()),
            }]
        );
        entity.update(cx, |window, _| {
            assert!(window.view.as_ref().unwrap().prompt.is_none());
        });
    }

    fn prompt_keyboard_fixture(
        cx: &mut gpui::TestAppContext,
    ) -> (
        gpui::WindowHandle<ExtensionWindow>,
        Arc<Mutex<Vec<UiCommand>>>,
    ) {
        let mut model = view_fixture();
        model.prompt = Some(PromptView {
            id: "keyboard-fixture".into(),
            title: "Fixture question".into(),
            message: "Enter a value".into(),
            input: Some(arke_extension_api::PromptInput {
                value: "fixture".into(),
                placeholder: "Value".into(),
                secret: true,
            }),
            choices: ["Accept", "Other"]
                .into_iter()
                .map(|label| arke_extension_api::PromptChoice {
                    value: label.into(),
                    label: label.into(),
                    destructive: false,
                })
                .collect(),
            cancel: "Cancel".into(),
        });
        let commands = Arc::new(Mutex::new(Vec::new()));
        let host = HostSession::without_library(Box::new(RecordingSession {
            view: model.clone(),
            commands: Arc::clone(&commands),
        }));
        let window = cx.add_window(|window, cx| {
            let mut state = ExtensionWindow::unopened(
                PathBuf::new(),
                "fixture:open".into(),
                PathBuf::from("fixture"),
                "en".into(),
                "Fixture".into(),
                cx,
            );
            state.host = Some(host);
            state.busy = false;
            state.apply_view(model, cx);
            window.focus(&state.focus, cx);
            state
        });
        (window, commands)
    }

    #[gpui::test]
    fn prompt_is_keyboard_accessible(cx: &mut gpui::TestAppContext) {
        cx.update(bind_keys);
        for activation in ["enter", "space", "escape"] {
            let (window, commands) = prompt_keyboard_fixture(cx);
            let cx = &mut gpui::VisualTestContext::from_window(window.into(), cx);
            cx.run_until_parked();
            window
                .update(cx, |state, window, cx| {
                    let input = state.prompt.as_ref().unwrap().input.as_ref().unwrap();
                    assert!(
                        input.focus_handle(cx).is_focused(window),
                        "the input initially takes the keyboard"
                    );
                })
                .unwrap();
            for key in ["tab", "shift-tab"] {
                let mut controls = Vec::new();
                for _ in 0..8 {
                    cx.simulate_keystrokes(key);
                    window
                        .update(cx, |state, window, cx| {
                            assert!(
                                state.prompt_focus.contains_focused(window, cx),
                                "focus stays in the prompt"
                            );
                            let focus = window.focused(cx).unwrap();
                            if !controls.contains(&focus) {
                                controls.push(focus);
                            }
                        })
                        .unwrap();
                }
                assert_eq!(
                    controls.len(),
                    4,
                    "{key} reaches the input, cancellation and both choices"
                );
            }
            if activation == "space" {
                cx.simulate_keystrokes("tab tab");
            }
            cx.simulate_keystrokes(activation);
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse(activation).unwrap(),
            });
            cx.run_until_parked();
            let expected = (activation != "escape").then(|| "Accept".to_owned());
            assert_eq!(
                commands.lock().as_slice(),
                &[UiCommand::Prompt {
                    id: "keyboard-fixture".into(),
                    input: expected.as_ref().map(|_| "fixture".into()),
                    answer: expected,
                }],
                "{activation} answers the prompt"
            );
            window
                .update(cx, |state, window, _| {
                    assert!(state.prompt.is_none());
                    assert!(
                        state.focus.is_focused(window),
                        "closing the prompt restores the owner focus"
                    );
                    window.remove_window();
                })
                .unwrap();
        }
    }

    #[gpui::test]
    fn host_requests_wait_for_settings_and_are_not_repeated(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let store = cx.update(|cx| settings::SettingsStore::reading_slowly(path, cx));
        let mut view = view_fixture();
        view.request = Some(HostRequest {
            id: 1,
            action: HostAction::Copy(vec![dir.path().join("owned-file")]),
        });
        let (entity, commands) = entity_fixture(
            cx,
            view.clone(),
            Arc::new(crate::tests::FakeShell::default()),
        );
        entity.update(cx, |window, cx| window.apply_view(view.clone(), cx));
        cx.run_until_parked();
        assert!(commands.lock().is_empty(), "settings still loading");
        store.update(cx, settings::SettingsStore::mark_loaded);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(30));
        cx.run_until_parked();
        entity.update(cx, |window, cx| {
            window.apply_view(view, cx);
            window.service_host_request(
                HostRequest {
                    id: 0,
                    action: HostAction::ReadClipboard,
                },
                cx,
            );
        });
        cx.run_until_parked();
        assert_eq!(
            commands.lock().as_slice(),
            &[UiCommand::HostResult {
                id: 1,
                result: Ok(HostReply::Copied(1))
            }]
        );
    }

    #[gpui::test(iterations = 10)]
    fn host_clipboard_services_commit_in_request_order(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let older = dir.path().join("older");
        let newer = dir.path().join("newer");
        let shell = Arc::new(crate::tests::FakeShell::default());
        let (entered_tx, entered_rx) = flume::unbounded();
        let (release_tx, release_rx) = flume::bounded(1);
        let gated = older.clone();
        *shell.on_clipboard_files.lock() = Some(Arc::new(move |files| {
            let _ = entered_tx.send(files.paths[0].clone());
            if files.paths[0] == gated {
                release_rx
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap();
            }
        }));
        let expected = older.clone();
        let coordinator = std::thread::spawn(move || {
            let mut newer_started = false;
            loop {
                let path = entered_rx
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap();
                if path == expected {
                    break;
                }
                newer_started = true;
            }
            newer_started |= entered_rx
                .recv_timeout(std::time::Duration::from_millis(20))
                .is_ok();
            release_tx.send(()).unwrap();
            newer_started
        });
        let (entity, commands) =
            entity_fixture(cx, view_fixture(), Arc::clone(&shell) as Arc<dyn Shell>);
        entity.update(cx, |window, cx| {
            window.service_host_request(
                HostRequest {
                    id: 1,
                    action: HostAction::Copy(vec![older]),
                },
                cx,
            );
            window.service_host_request(
                HostRequest {
                    id: 2,
                    action: HostAction::Copy(vec![newer.clone()]),
                },
                cx,
            );
        });
        cx.run_until_parked();
        assert!(
            !coordinator.join().unwrap(),
            "the second write must wait for the first service to finish"
        );
        let (files, _) = std::thread::spawn(move || shell.clipboard_files().unwrap().unwrap())
            .join()
            .unwrap();
        assert_eq!(
            files.paths,
            [newer],
            "an older worker cannot replace the latest copy"
        );
        let replies: Vec<_> = commands
            .lock()
            .iter()
            .filter_map(|command| match command {
                UiCommand::HostResult { id, .. } => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(replies, [1, 2]);
    }

    #[gpui::test]
    fn closing_the_owner_discards_a_service_waiting_for_settings(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let store = cx.update(|cx| {
            settings::SettingsStore::reading_slowly(dir.path().join("settings.json"), cx)
        });
        let mut view = view_fixture();
        view.request = Some(HostRequest {
            id: 1,
            action: HostAction::Copy(vec![dir.path().join("owned-file")]),
        });
        let shell = Arc::new(crate::tests::FakeShell::default());
        let (entity, commands) = entity_fixture(cx, view, Arc::clone(&shell) as Arc<dyn Shell>);
        cx.run_until_parked();
        drop(entity);
        store.update(cx, settings::SettingsStore::mark_loaded);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(30));
        cx.run_until_parked();
        assert!(commands.lock().is_empty());
        assert!(
            std::thread::spawn(move || shell.clipboard_files().unwrap())
                .join()
                .unwrap()
                .is_none()
        );
    }

    #[gpui::test]
    fn rapid_table_selections_are_delivered_in_order(cx: &mut gpui::TestAppContext) {
        let mut view = view_fixture();
        view.content = ViewNode::Table {
            id: "files".into(),
            columns: vec!["Name".into()],
            rows: table_fixture(),
            selected: None,
            selection: Vec::new(),
        };
        let (entity, commands) =
            entity_fixture(cx, view, Arc::new(crate::tests::FakeShell::default()));
        entity.update(cx, |window, cx| {
            window.select_table("files", 1, false, false, cx);
            window.select_table("files", 3, true, false, cx);
            window.select_table("files", 5, false, true, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            commands.lock().as_slice(),
            &[
                UiCommand::SelectMany {
                    control: "files".into(),
                    items: vec![1]
                },
                UiCommand::SelectMany {
                    control: "files".into(),
                    items: vec![1, 3]
                },
                UiCommand::SelectMany {
                    control: "files".into(),
                    items: vec![3, 4, 5]
                },
            ]
        );
    }

    struct PopupFixture {
        owner: Entity<ExtensionWindow>,
    }

    impl Render for PopupFixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.owner.update(cx, |owner, cx| {
                owner
                    .render_context_popup(px(150.), cx)
                    .unwrap_or_else(|| div().into_any_element())
            })
        }
    }

    #[gpui::test]
    fn long_context_menus_scroll_to_keyboard_choices_within_the_viewport(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut view = view_fixture();
        view.context_menu = Some(arke_extension_api::ContextMenuView {
            items: (0..13)
                .map(|index| arke_extension_api::ContextMenuItem {
                    id: format!("command-{index}"),
                    label: format!("Command {index}"),
                    enabled: index != 1,
                    action: ContextMenuAction::Invoke {
                        id: format!("command-{index}"),
                    },
                })
                .collect(),
        });
        let (owner, commands) =
            entity_fixture(cx, view, Arc::new(crate::tests::FakeShell::default()));
        owner.update(cx, |owner, _| {
            owner.context_popup_open = true;
            owner.context_cursor = Some(0);
        });
        let popup = cx.add_window(|_, _| PopupFixture {
            owner: owner.clone(),
        });
        cx.run_until_parked();
        owner.update(cx, |owner, cx| {
            assert!(owner.context_scroll.bounds().size.height <= px(150.));
            assert!(owner.context_key("down", cx));
            assert_eq!(owner.context_cursor, Some(2), "disabled rows are skipped");
            assert!(owner.context_key("end", cx));
        });
        popup.update(cx, |_, window, _| window.refresh()).unwrap();
        cx.run_until_parked();
        owner.update(cx, |owner, cx| {
            assert_eq!(owner.context_cursor, Some(12));
            assert!(
                owner.context_scroll.offset().y < px(0.),
                "the final row is revealed by scrolling"
            );
            assert!(owner.context_key("enter", cx));
            assert!(!owner.context_popup_open);
        });
        cx.run_until_parked();
        assert_eq!(
            commands.lock().as_slice(),
            &[UiCommand::ContextAction {
                id: "command-12".into()
            }]
        );
    }

    #[gpui::test]
    fn finishing_progress_restores_the_window_keyboard_focus(cx: &mut gpui::TestAppContext) {
        let window = cx.add_window(|window, cx| {
            let mut state = ExtensionWindow::unopened(
                PathBuf::new(),
                "fixture:open".into(),
                PathBuf::from("fixture"),
                "en".into(),
                "Fixture".into(),
                cx,
            );
            state.busy = false;
            state.apply_view(view_fixture(), cx);
            window.focus(&state.focus, cx);
            state
        });
        cx.run_until_parked();
        window
            .update(cx, |state, window, cx| {
                assert!(state.focus.is_focused(window));
                let mut view = view_fixture();
                view.progress = Some(arke_extension_api::ProgressView {
                    label: "Working".into(),
                    done: 0,
                    total: 1,
                });
                state.apply_view(view, cx);
                cx.notify();
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |state, window, cx| {
                assert!(state.progress_focus.is_focused(window));
                state.apply_view(view_fixture(), cx);
                cx.notify();
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |state, window, _| {
                assert!(
                    state.focus.is_focused(window),
                    "the removed progress scope must not retain keyboard focus"
                );
            })
            .unwrap();
    }

    struct QuietThenComplete(Arc<std::sync::atomic::AtomicUsize>);

    impl ExtensionSession for QuietThenComplete {
        fn view(&self) -> WindowView {
            view_fixture()
        }
        fn command(&mut self, _: UiCommand) -> WindowView {
            self.view()
        }
        fn poll(&mut self) -> Option<WindowView> {
            (self.0.fetch_add(1, Ordering::SeqCst) > 0).then(view_fixture)
        }
    }

    #[gpui::test]
    fn a_quiet_progress_poll_keeps_running_until_terminal_view(cx: &mut gpui::TestAppContext) {
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (entity, _) = entity_fixture(
            cx,
            view_fixture(),
            Arc::new(crate::tests::FakeShell::default()),
        );
        entity.update(cx, |window, cx| {
            window.host = Some(HostSession::without_library(Box::new(QuietThenComplete(
                Arc::clone(&polls),
            ))));
            let mut view = view_fixture();
            view.progress = Some(arke_extension_api::ProgressView {
                label: "Working".into(),
                done: 0,
                total: 1,
            });
            window.apply_view(view, cx);
        });
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(90));
        cx.run_until_parked();
        assert_eq!(polls.load(Ordering::SeqCst), 1);
        entity.update(cx, |window, _| {
            assert!(window.polling && window.progress_active());
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(90));
        cx.run_until_parked();
        assert_eq!(polls.load(Ordering::SeqCst), 2);
        entity.update(cx, |window, _| {
            assert!(!window.polling && !window.progress_active());
        });
    }

    #[test]
    fn format_stamp_reports_mismatch_inputs() {
        let text = format_stamp(&BUILD_STAMP);
        assert!(text.contains("generation=2"));
        assert!(text.contains("host="));
    }

    #[test]
    fn promised_export_replaces_empty_placeholders_and_preserves_user_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("photo.txt");
        std::fs::write(&file, b"").unwrap();
        write_promised_export(&file, "photo.txt", |target| {
            assert!(
                target
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains(".arkex-promise-")
            );
            std::fs::write(target, b"photo bytes").map_err(|error| error.to_string())
        })
        .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"photo bytes");

        let folder = dir.path().join("docs");
        std::fs::create_dir(&folder).unwrap();
        write_promised_export(&folder, "docs", |target| {
            std::fs::create_dir(target).unwrap();
            std::fs::write(target.join("readme.txt"), b"hello").map_err(|error| error.to_string())
        })
        .unwrap();
        assert_eq!(std::fs::read(folder.join("readme.txt")).unwrap(), b"hello");

        let existing = dir.path().join("keep.txt");
        std::fs::write(&existing, b"keep").unwrap();
        let exported = std::cell::Cell::new(false);
        let error = write_promised_export(&existing, "keep.txt", |target| {
            exported.set(true);
            std::fs::write(target, b"replace").map_err(|error| error.to_string())
        })
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(
            !exported.get(),
            "a non-empty user destination must be rejected before materializing the promise"
        );
        assert_eq!(std::fs::read(&existing).unwrap(), b"keep");
        let nonempty = dir.path().join("nonempty-folder");
        std::fs::create_dir(&nonempty).unwrap();
        std::fs::write(nonempty.join("important.txt"), b"keep me").unwrap();
        let exported = std::cell::Cell::new(false);
        let error = write_promised_export(&nonempty, "nonempty-folder", |target| {
            exported.set(true);
            std::fs::write(target, b"replace").map_err(|error| error.to_string())
        })
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(!exported.get());
        assert_eq!(
            std::fs::read(nonempty.join("important.txt")).unwrap(),
            b"keep me"
        );
        assert!(
            dir.path()
                .read_dir()
                .unwrap()
                .filter_map(Result::ok)
                .all(|entry| !entry
                    .file_name()
                    .to_string_lossy()
                    .contains(".arkex-promise-"))
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_image_preparation_decodes_heic_to_rgba_pixels() {
        let mut view = WindowView {
            title: "photo".into(),
            preferred_width: 800.,
            preferred_height: 600.,
            minimum_size: (400., 300.),
            toolbar: Vec::new(),
            menus: Vec::new(),
            search: None,
            content: ViewNode::Image {
                state: ImagePreview::Native {
                    bytes: include_bytes!("../../extensions/archiver/tests/fixtures/sample.heic")
                        .to_vec(),
                    hint: "heic".into(),
                },
            },
            status_left: String::new(),
            status_right: String::new(),
            notice: None,
            drag_sources: Vec::new(),
            drop_target: None,
            context_menu: None,
            progress: None,
            prompt: None,
            request: None,
        };
        prepare_view(&mut view);
        match &view.content {
            ViewNode::Image {
                state:
                    ImagePreview::Rgba {
                        width,
                        height,
                        pixels,
                    },
            } => {
                assert!(*width > 0 && *height > 0);
                assert_eq!(pixels.len(), *width as usize * *height as usize * 4);
            }
            other => panic!("expected decoded RGBA image, got {other:?}"),
        }
    }

    struct PanickingSession;

    struct PanickingExtension;

    fn view_fixture() -> WindowView {
        WindowView {
            title: "fixture".into(),
            preferred_width: 800.,
            preferred_height: 600.,
            minimum_size: (400., 300.),
            toolbar: Vec::new(),
            menus: Vec::new(),
            search: None,
            content: ViewNode::Spacer,
            status_left: String::new(),
            status_right: String::new(),
            notice: None,
            drag_sources: Vec::new(),
            drop_target: None,
            context_menu: None,
            progress: None,
            prompt: None,
            request: None,
        }
    }

    struct BlockingSession {
        entered: flume::Sender<()>,
        release: flume::Receiver<()>,
    }

    impl ExtensionSession for BlockingSession {
        fn view(&self) -> WindowView {
            view_fixture()
        }

        fn command(&mut self, _: UiCommand) -> WindowView {
            self.entered.send(()).unwrap();
            self.release.recv().unwrap();
            view_fixture()
        }
    }

    struct FixtureSession(u32);

    impl FixtureSession {
        fn fixture_view(&self) -> WindowView {
            let mut view = view_fixture();
            view.title = "Fixture inspector".into();
            view.toolbar = vec![ToolbarItem {
                id: "fixture.refresh".into(),
                label: "Refresh fixture".into(),
                icon: SemanticIcon::Action,
                enabled: true,
                action: ToolbarAction::Invoke {
                    id: "fixture.refresh".into(),
                },
            }];
            view.content = ViewNode::Column {
                children: vec![
                    ViewNode::Text {
                        text: "Fixture inspector".into(),
                        role: TextRole::Title,
                    },
                    ViewNode::Text {
                        text: format!("Refreshes: {}", self.0),
                        role: TextRole::Body,
                    },
                ],
            };
            view.status_left = format!("refreshes {}", self.0);
            view
        }
    }

    impl ExtensionSession for FixtureSession {
        fn view(&self) -> WindowView {
            self.fixture_view()
        }

        fn command(&mut self, command: UiCommand) -> WindowView {
            if matches!(command, UiCommand::Toolbar { id } if id == "fixture.refresh") {
                self.0 += 1;
            }
            self.fixture_view()
        }
    }

    struct ClosableSession(Arc<AtomicBool>);

    impl ExtensionSession for ClosableSession {
        fn view(&self) -> WindowView {
            view_fixture()
        }

        fn command(&mut self, _: UiCommand) -> WindowView {
            view_fixture()
        }

        fn close(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    impl Extension for PanickingExtension {
        fn open(
            &self,
            _: arke_extension_api::OpenRequest,
        ) -> Result<Box<dyn ExtensionSession>, arke_extension_api::ExtensionError> {
            panic!("open failed")
        }
    }

    impl ExtensionSession for PanickingSession {
        fn view(&self) -> WindowView {
            panic!("view failed")
        }

        fn command(&mut self, _: UiCommand) -> WindowView {
            panic!("command failed")
        }

        fn export(
            &mut self,
            _: &[u64],
            _: &Path,
        ) -> Result<(), arke_extension_api::ExtensionError> {
            panic!("export failed")
        }

        fn poll(&mut self) -> Option<WindowView> {
            panic!("poll failed")
        }

        fn cancel(&mut self) -> bool {
            panic!("cancel failed")
        }

        fn import(
            &mut self,
            _: &[PathBuf],
            _: Option<u64>,
        ) -> Result<arke_extension_api::MutationReport, arke_extension_api::ExtensionError>
        {
            panic!("import failed")
        }

        fn refresh(&mut self) -> WindowView {
            panic!("refresh failed")
        }

        fn close(&mut self) {
            panic!("close failed")
        }
    }

    fn first_failure(run: impl FnOnce(&HostSession) -> String) -> String {
        let host = HostSession::without_library(Box::new(PanickingSession));
        let first = run(&host);
        assert_eq!(
            host.command(UiCommand::Cancel).unwrap_err(),
            extension_failed(),
            "a failed session must not receive further extension callbacks"
        );
        first
    }

    #[test]
    fn panicking_extension_callbacks_become_terminal_host_errors() {
        assert_eq!(
            first_failure(|host| host.view().unwrap_err()),
            extension_failed()
        );
        assert_eq!(
            first_failure(|host| host.command(UiCommand::Cancel).unwrap_err()),
            extension_failed()
        );
        assert_eq!(
            first_failure(|host| host.poll().unwrap_err()),
            extension_failed()
        );
        assert_eq!(
            first_failure(|host| host.cancel().unwrap_err()),
            extension_failed()
        );
        assert_eq!(
            first_failure(|host| host.export(&[1], Path::new("out")).unwrap_err()),
            extension_failed()
        );
        assert_eq!(
            first_failure(|host| host.import(&[], None).unwrap_err()),
            extension_failed()
        );
        assert_eq!(
            first_failure(|host| host.refresh().unwrap_err()),
            extension_failed()
        );
    }

    #[test]
    fn panicking_open_is_reported_without_unwinding_across_the_library_boundary() {
        let error = open_extension(
            &PanickingExtension,
            arke_extension_api::OpenRequest {
                target: PathBuf::from("sample.zip"),
                locale: "en".into(),
                contribution: "fixture:open".into(),
                cache_dir: PathBuf::from("cache"),
                local_time: extension_local_time,
            },
        )
        .err()
        .unwrap();
        assert_eq!(error, extension_failed());
    }

    #[test]
    fn active_progress_blocks_every_command_except_cancel() {
        let commands = [
            UiCommand::Toolbar {
                id: "extract".into(),
            },
            UiCommand::Select {
                control: "files".into(),
                item: 1,
            },
            UiCommand::Activate {
                control: "files".into(),
                item: 1,
            },
            UiCommand::Input {
                input: "names".into(),
                value: "x".into(),
                submitted: false,
            },
            UiCommand::Choice {
                menu_id: "code_pages".into(),
                value: Some("utf-8".into()),
            },
            UiCommand::Export {
                id: "extract".into(),
                destination: PathBuf::from("out"),
            },
            UiCommand::Context {
                control: "files".into(),
                item: 1,
            },
            UiCommand::ContextAction {
                id: "extract_selected_here".into(),
            },
        ];
        for command in &commands {
            assert!(command_allowed_while_progress(false, command));
            assert!(!command_allowed_while_progress(true, command));
        }
        assert!(command_allowed_while_progress(true, &UiCommand::Cancel));
    }

    #[test]
    fn host_close_waits_for_an_active_extension_call_and_rejects_later_ones() {
        let (entered_tx, entered_rx) = flume::bounded(1);
        let (release_tx, release_rx) = flume::bounded(1);
        let host = HostSession::without_library(Box::new(BlockingSession {
            entered: entered_tx,
            release: release_rx,
        }));
        let worker = host.clone();
        let call = std::thread::spawn(move || {
            worker.command(UiCommand::Cancel).map(|_| ()).unwrap();
        });
        entered_rx.recv().unwrap();
        assert!(
            !host.request_close_if_idle(),
            "an active extension callback must settle before closing"
        );
        release_tx.send(()).unwrap();
        call.join().unwrap();
        assert!(host.request_close_if_idle());
        assert_eq!(
            host.view().unwrap_err(),
            extension_failed(),
            "no callback may start after close has been requested"
        );
    }

    #[test]
    fn host_runs_a_non_archive_fixture_window_and_generic_toolbar_command() {
        let host = HostSession::without_library(Box::new(FixtureSession(0)));
        let view = host.view().unwrap();
        assert_eq!(view.title, "Fixture inspector");
        assert_eq!(view.toolbar[0].label, "Refresh fixture");
        assert_eq!(view.status_left, "refreshes 0");
        let updated = host
            .command(UiCommand::Toolbar {
                id: "fixture.refresh".into(),
            })
            .unwrap();
        assert_eq!(updated.title, "Fixture inspector");
        assert_eq!(updated.status_left, "refreshes 1");
        assert!(matches!(
            &updated.content,
            ViewNode::Column { children } if matches!(
                children.get(1),
                Some(ViewNode::Text { text, role: TextRole::Body })
                    if text == "Refreshes: 1"
            )
        ));
    }

    #[test]
    fn closing_a_host_runs_the_extension_close_once_and_blocks_later_callbacks() {
        let closed = Arc::new(AtomicBool::new(false));
        let host = HostSession::without_library(Box::new(ClosableSession(Arc::clone(&closed))));
        host.close();
        host.close();
        assert!(closed.load(Ordering::SeqCst));
        assert_eq!(host.view().unwrap_err(), extension_failed());

        let host = HostSession::without_library(Box::new(PanickingSession));
        host.close();
        assert_eq!(host.view().unwrap_err(), extension_failed());
    }

    #[cfg(unix)]
    #[test]
    fn the_last_worker_drops_the_session_before_its_loaded_extension_guard() {
        struct DropSession(Arc<Mutex<Vec<&'static str>>>);
        struct DropExtension(Arc<Mutex<Vec<&'static str>>>);

        impl ExtensionSession for DropSession {
            fn view(&self) -> WindowView {
                view_fixture()
            }
            fn command(&mut self, _: UiCommand) -> WindowView {
                self.view()
            }
            fn close(&mut self) {
                self.0.lock().push("close");
            }
        }
        impl Drop for DropSession {
            fn drop(&mut self) {
                self.0.lock().push("session");
            }
        }
        impl Extension for DropExtension {
            fn open(
                &self,
                _: arke_extension_api::OpenRequest,
            ) -> Result<Box<dyn ExtensionSession>, arke_extension_api::ExtensionError> {
                Err(arke_extension_api::ExtensionError::new(
                    "unused fixture entry point",
                ))
            }
        }
        impl Drop for DropExtension {
            fn drop(&mut self) {
                self.0.lock().push("loaded extension");
            }
        }

        let journal = Arc::new(Mutex::new(Vec::new()));
        let host = HostSession {
            session: Arc::new(Mutex::new(Box::new(DropSession(Arc::clone(&journal))))),
            _loaded: Some(Arc::new(LoadedExtension {
                extension: Box::new(DropExtension(Arc::clone(&journal))),
                _library: libloading::os::unix::Library::this().into(),
            })),
            failed: Arc::new(AtomicBool::new(false)),
            lifecycle: Arc::new(Mutex::new(HostLifecycle::default())),
        };
        let worker = host.clone();
        let (entered_tx, entered_rx) = flume::bounded(1);
        let (release_tx, release_rx) = flume::bounded(1);
        let join = std::thread::spawn(move || {
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            worker.close();
            drop(worker);
        });
        entered_rx.recv().unwrap();
        drop(host);
        assert!(
            journal.lock().is_empty(),
            "the worker still owns the session and library guard"
        );
        release_tx.send(()).unwrap();
        join.join().unwrap();
        assert_eq!(
            journal.lock().as_slice(),
            ["close", "session", "loaded extension"]
        );
    }

    #[test]
    fn extension_disablement_snapshot_is_read_without_mutating_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(settings::disabled_extensions_from_disk(&path), None);
        std::fs::write(&path, br#"{"disabled_extensions":["fixture-pack"]}"#).unwrap();
        assert_eq!(
            settings::disabled_extensions_from_disk(&path),
            Some(vec!["fixture-pack".to_owned()])
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"disabled_extensions":["fixture-pack"]}"#,
            "the host reads a snapshot and never rewrites the user's settings"
        );
        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(
            settings::disabled_extensions_from_disk(&path),
            None,
            "an unreadable snapshot leaves host lifecycle unchanged"
        );
    }

    #[test]
    fn lazy_drag_entries_preserve_multi_selection_and_row_display_order() {
        let row = |id: u64, name: &str, icon: SemanticIcon| TableRow {
            id,
            cells: vec![Arc::from(name)],
            cell_dates: Vec::new(),
            icon,
        };
        let rows = vec![
            row(10, "alpha.txt", SemanticIcon::File),
            row(20, "folder", SemanticIcon::Folder),
            row(30, "omega.png", SemanticIcon::Image),
        ];
        // Primary selected item plus out-of-order multi-selection set must export in row order.
        let selection: HashSet<u64> = [30, 10].into_iter().collect();
        let multi = drag_entries_for_row(&rows, Some(20), &selection, 30);
        assert_eq!(
            multi,
            vec![
                DragEntry {
                    id: 10,
                    name: "alpha.txt".into(),
                    is_directory: false,
                },
                DragEntry {
                    id: 20,
                    name: "folder".into(),
                    is_directory: true,
                },
                DragEntry {
                    id: 30,
                    name: "omega.png".into(),
                    is_directory: false,
                },
            ]
        );

        // Dragging an unselected row exports only that row.
        let single_selection: HashSet<u64> = [10].into_iter().collect();
        let single = drag_entries_for_row(&rows, Some(10), &single_selection, 20);
        assert_eq!(
            single,
            vec![DragEntry {
                id: 20,
                name: "folder".into(),
                is_directory: true,
            }]
        );
    }

    #[gpui::test]
    fn prepared_view_reuses_arc_rows_and_render_image_across_repeated_renders(
        cx: &mut gpui::TestAppContext,
    ) {
        let (entity, visual) = cx.add_window_view(|_, cx| {
            ExtensionWindow::unopened(
                PathBuf::from("fixture.dylib"),
                "fixture:view".into(),
                PathBuf::from("/fixture/pack.zip"),
                "en".into(),
                "Fixture".into(),
                cx,
            )
        });
        let mut view = view_fixture();
        view.content = ViewNode::Split {
            axis: SplitAxis::Horizontal,
            fraction: 0.6,
            first: Box::new(ViewNode::Table {
                id: "entries".into(),
                columns: vec!["Name".into()],
                rows: vec![
                    TableRow {
                        id: 1,
                        cells: vec![Arc::from("first.png")],
                        cell_dates: Vec::new(),
                        icon: SemanticIcon::Image,
                    },
                    TableRow {
                        id: 2,
                        cells: vec![Arc::from("second.png")],
                        cell_dates: Vec::new(),
                        icon: SemanticIcon::Image,
                    },
                ],
                selected: Some(1),
                selection: vec![1],
            }),
            second: Box::new(ViewNode::Image {
                state: ImagePreview::Rgba {
                    width: 2,
                    height: 2,
                    pixels: vec![
                        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
                    ],
                },
            }),
        };
        visual.update(|_, cx| {
            entity.update(cx, |window, cx| {
                window.apply_view(view, cx);
                cx.notify();
            });
        });
        let pointers = |cx: &gpui::VisualTestContext| {
            entity.read_with(cx, |window, _| {
                let Some(PreparedNode::Split { first, second, .. }) = window.content.as_ref()
                else {
                    panic!("expected prepared split");
                };
                let PreparedNode::Table(table) = first.as_ref() else {
                    panic!("expected prepared table");
                };
                let PreparedNode::Image(PreparedImage::Render { image, .. }) = second.as_ref()
                else {
                    panic!("expected prepared render image");
                };
                (
                    Arc::as_ptr(&table.rows),
                    Arc::as_ptr(image),
                    table.selected,
                    Arc::clone(&table.selection),
                )
            })
        };
        let (rows_before, image_before, _, _) = pointers(visual);
        // Trigger multiple renders without changing the view.
        for _ in 0..3 {
            visual.update(|_, cx| {
                entity.update(cx, |_, cx| cx.notify());
            });
            visual.run_until_parked();
        }
        let (rows_after_render, image_after_render, _, _) = pointers(visual);
        assert_eq!(rows_before, rows_after_render);
        assert_eq!(image_before, image_after_render);

        // Optimistic multi-selection updates membership without cloning the row table.
        visual.update(|_, cx| {
            entity.update(cx, |window, cx| {
                window.select_table("entries", 2, true, false, cx);
            });
        });
        let (rows_after_select, image_after_select, primary, selection) = pointers(visual);
        assert_eq!(rows_before, rows_after_select);
        assert_eq!(image_before, image_after_select);
        assert_eq!(primary, Some(2));
        assert!(selection.contains(&1) && selection.contains(&2));
    }

    #[test]
    fn closing_a_busy_host_fences_subsequent_calls_without_blocking() {
        let (entered_tx, entered_rx) = flume::bounded(1);
        let (release_tx, release_rx) = flume::bounded(1);
        let host = HostSession::without_library(Box::new(BlockingSession {
            entered: entered_tx,
            release: release_rx,
        }));
        let worker = host.clone();
        let active_call = std::thread::spawn(move || {
            worker.command(UiCommand::Cancel).map(|_| ()).unwrap();
        });
        entered_rx.recv().unwrap();

        // Closing while a callback holds `session` must return immediately without blocking
        // and still fence all subsequent calls.
        let started = std::time::Instant::now();
        host.close();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "close must remain nonblocking under contention"
        );
        assert_eq!(
            host.view().unwrap_err(),
            extension_failed(),
            "calls arriving after close starts must be rejected even while an older call runs"
        );

        release_tx.send(()).unwrap();
        active_call.join().unwrap();
        assert_eq!(host.view().unwrap_err(), extension_failed());
    }

    #[test]
    fn last_window_close_fences_active_host_before_quit_runs() {
        let closed = Arc::new(AtomicBool::new(false));
        let host = HostSession::without_library(Box::new(ClosableSession(Arc::clone(&closed))));
        active_hosts().lock().push(host.clone());
        begin_closing_active_hosts();
        assert_eq!(
            host.view().unwrap_err(),
            extension_failed(),
            "closing the last host window fences callbacks before on_app_quit executes"
        );
        let drained = take_active_hosts();
        for host in drained {
            host.close();
        }
        assert!(closed.load(Ordering::SeqCst));
    }

    #[gpui::test]
    fn replacing_or_clearing_prepared_image_evicts_previous_atlas_entry(
        cx: &mut gpui::TestAppContext,
    ) {
        let (entity, visual) = cx.add_window_view(|_, cx| {
            ExtensionWindow::unopened(
                PathBuf::from("fixture.dylib"),
                "fixture:view".into(),
                PathBuf::from("/fixture/pack.zip"),
                "en".into(),
                "Fixture".into(),
                cx,
            )
        });
        let image_view = |pixel: [u8; 4]| {
            let mut view = view_fixture();
            view.content = ViewNode::Image {
                state: ImagePreview::Rgba {
                    width: 4,
                    height: 4,
                    pixels: pixel.repeat(16),
                },
            };
            view
        };
        let current_image = |visual: &gpui::VisualTestContext| {
            entity.read_with(visual, |window, _| match window.content.as_ref() {
                Some(PreparedNode::Image(PreparedImage::Render { image, .. })) => Arc::clone(image),
                _ => panic!("expected prepared render image"),
            })
        };

        visual.update(|window, cx| {
            entity.update(cx, |state, cx| {
                state.apply_view(image_view([255, 0, 0, 255]), cx);
                cx.notify();
            });
            window.refresh();
        });
        visual.run_until_parked();
        let first = current_image(visual);
        assert!(
            visual.update(|window, _| window.has_image_atlas_entry(&first)),
            "first preview image should be uploaded into the window's sprite atlas"
        );

        visual.update(|window, cx| {
            entity.update(cx, |state, cx| {
                state.apply_view(image_view([0, 0, 255, 255]), cx);
                cx.notify();
            });
            window.refresh();
        });
        visual.run_until_parked();
        let second = current_image(visual);
        assert!(
            !visual.update(|window, _| window.has_image_atlas_entry(&first)),
            "replacing the view must evict the previous RenderImage from the sprite atlas"
        );
        assert!(
            visual.update(|window, _| window.has_image_atlas_entry(&second)),
            "replacement preview image should be present in the sprite atlas"
        );

        let mut empty = view_fixture();
        empty.content = ViewNode::Image {
            state: ImagePreview::Empty,
        };
        visual.update(|window, cx| {
            entity.update(cx, |state, cx| {
                state.apply_view(empty, cx);
                cx.notify();
            });
            window.refresh();
        });
        visual.run_until_parked();
        assert!(
            !visual.update(|window, _| window.has_image_atlas_entry(&second)),
            "clearing the preview to Empty must evict the replaced RenderImage from the atlas"
        );
    }

    #[test]
    fn direct_app_quit_fences_active_hosts_before_background_close_runs() {
        let closed = Arc::new(AtomicBool::new(false));
        let idle = HostSession::without_library(Box::new(ClosableSession(Arc::clone(&closed))));

        let (entered_tx, entered_rx) = flume::bounded(1);
        let (release_tx, release_rx) = flume::bounded(1);
        let busy = HostSession::without_library(Box::new(BlockingSession {
            entered: entered_tx,
            release: release_rx,
        }));
        let worker = busy.clone();
        let active_call = std::thread::spawn(move || {
            worker.command(UiCommand::Cancel).map(|_| ()).unwrap();
        });
        entered_rx.recv().unwrap();

        {
            let mut hosts = active_hosts().lock();
            hosts.push(idle.clone());
            hosts.push(busy.clone());
        }

        // Mirrors the synchronous UI-thread half of `on_app_quit` before the background
        // executor schedules `host.close()`.
        let drained = take_and_fence_active_hosts();
        assert!(
            !closed.load(Ordering::SeqCst),
            "background session.close() has not run yet"
        );
        assert_eq!(
            idle.view().unwrap_err(),
            extension_failed(),
            "idle host must be fenced immediately on direct app quit"
        );
        assert_eq!(
            busy.view().unwrap_err(),
            extension_failed(),
            "busy host must be fenced immediately on direct app quit"
        );

        let started = std::time::Instant::now();
        for host in drained {
            host.close();
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "background close loop stays nonblocking when a callback is still active"
        );
        assert!(closed.load(Ordering::SeqCst));

        release_tx.send(()).unwrap();
        active_call.join().unwrap();
    }
}
