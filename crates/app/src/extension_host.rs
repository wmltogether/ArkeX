//! Internal host mode for bundled dynamic-library extensions.
//!
//! The host knows nothing about archives, Git, video or preview layouts. It initializes one GPUI
//! window runtime, loads one extension library, and renders the generic window primitives and
//! native services the extension asks for. The normal application never loads an extension.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use arke_extension_api::{
    BUILD_STAMP, BuildStamp, ContextMenuAction, Extension, ExtensionSession,
    ImageFormat as ExtensionImage, ImagePreview, SearchInput, SemanticIcon, SplitAxis, TableRow,
    TextRole, ToolbarAction, ToolbarItem, UiCommand, ViewNode, WindowView,
};
use arke_ui::a11y::{self, A11yExt as _};
use arke_ui::components::{Button, ButtonSize, ButtonVariant, Dialog, DialogButtons, MenuRow};
use arke_ui::text_input::{InputEvent, TextInput};
use arke_ui::theme::{self, UiFont as _};
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Entity, ExternalDragPayload, ExternalPaths,
    FocusHandle, Focusable as _, Image, ImageFormat as GpuiImageFormat, IntoElement, ObjectFit,
    QuitMode, RenderImage, Subscription, TitlebarOptions, Window, WindowBounds, WindowControlArea,
    WindowOptions, actions, div, img, prelude::*, px, relative, size, uniform_list,
};
use gpui_platform::application;
use parking_lot::Mutex;
use rust_i18n::t;

use crate::assets::{Assets, Icon};
use crate::chrome::ChromeExt as _;
use crate::settings;

actions!(extension_host, [CancelProgress]);

const PROGRESS_CONTEXT: &str = "ExtensionProgress";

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
    _loaded: Option<Arc<LoadedExtension>>,
    session: Arc<Mutex<Box<dyn ExtensionSession>>>,
    failed: Arc<AtomicBool>,
    lifecycle: Arc<Mutex<HostLifecycle>>,
}

impl HostSession {
    fn new(loaded: LoadedExtension, session: Box<dyn ExtensionSession>) -> Self {
        let host = Self {
            _loaded: Some(Arc::new(loaded)),
            session: Arc::new(Mutex::new(session)),
            failed: Arc::new(AtomicBool::new(false)),
            lifecycle: Arc::new(Mutex::new(HostLifecycle::default())),
        };
        active_hosts().lock().push(host.clone());
        host
    }

    #[cfg(test)]
    fn without_library(session: Box<dyn ExtensionSession>) -> Self {
        Self {
            _loaded: None,
            session: Arc::new(Mutex::new(session)),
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

    fn request_close_if_idle(&self) -> bool {
        let mut lifecycle = self.lifecycle.lock();
        if lifecycle.active != 0 {
            return false;
        }
        lifecycle.closing = true;
        true
    }

    fn close(&self) {
        let Some(mut session) = self.session.try_lock() else {
            // A callback is still running; process teardown is bounded by GPUI's quit timeout.
            return;
        };
        {
            let mut lifecycle = self.lifecycle.lock();
            if lifecycle.closed {
                return;
            }
            lifecycle.closing = true;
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

fn take_active_hosts() -> Vec<HostSession> {
    std::mem::take(&mut *active_hosts().lock())
}

fn command_allowed_while_progress(progress_active: bool, command: &UiCommand) -> bool {
    !progress_active || matches!(command, UiCommand::Cancel)
}

struct OpenResult {
    host: HostSession,
    view: WindowView,
}

#[derive(Clone)]
struct DragEntry {
    id: u64,
    name: gpui::SharedString,
    is_directory: bool,
}

#[derive(Clone)]
struct ItemDrag {
    target: PathBuf,
    session: HostSession,
    entries: Vec<DragEntry>,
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
        let locale = store.read(cx).settings.language.locale();
        rust_i18n::set_locale(&locale);
        crate::platform::sys::sync_ui_settings(cx);
        cx.bind_keys([gpui::KeyBinding::new(
            "escape",
            CancelProgress,
            Some(PROGRESS_CONTEXT),
        )]);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.on_app_quit(move |cx| {
            let hosts = take_active_hosts();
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
                cx.new(|cx| ExtensionWindow::new(library, contribution, target, locale, title, cx))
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
    library: PathBuf,
    contribution: String,
    target: PathBuf,
    locale: String,
    title: String,
    shown_title: String,
    view: Option<WindowView>,
    host: Option<HostSession>,
    error: Option<String>,
    local_notice: Option<String>,
    generation: u64,
    command_generation: u64,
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
    polling: bool,
    progress_focus: FocusHandle,
    progress_focus_active: bool,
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
        let mut this = Self {
            library,
            contribution,
            target,
            locale,
            shown_title: title.clone(),
            title,
            view: None,
            host: None,
            error: None,
            local_notice: None,
            generation: 1,
            command_generation: 0,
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
            polling: false,
            progress_focus: cx.focus_handle(),
            progress_focus_active: false,
        };
        this.begin_open(cx);
        this.watch_enablement(cx);
        this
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
                        log::info!("extension opened {}", opened.view.title);
                        this.title.clone_from(&opened.view.title);
                        this.host = Some(opened.host);
                        this.apply_view(opened.view, cx);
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

    fn apply_view(&mut self, view: WindowView, cx: &mut Context<Self>) {
        self.title.clone_from(&view.title);
        self.view = Some(view);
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
                let worker = session.clone();
                let result = cx
                    .background_spawn(async move {
                        let view = worker.poll()?;
                        Ok::<_, String>(view.map(|mut view| {
                            prepare_view(&mut view);
                            view
                        }))
                    })
                    .await;
                let keep = this
                    .update(cx, |this, cx| {
                        if this.generation != generation {
                            return false;
                        }
                        match result {
                            Ok(Some(view)) => {
                                let active = view.progress.is_some();
                                this.apply_view(view, cx);
                                cx.notify();
                                active
                            }
                            Ok(None) => false,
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
                .children(rows)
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
        let entity = cx.entity();
        let group = self.context_popup_group.clone();
        let rows = items.into_iter().enumerate().map(|(index, item)| {
            let action = item.action.clone();
            let entity = entity.clone();
            let group = group.clone();
            MenuRow::new(("extension-context-item", index), item.label)
                .marks(false)
                .disabled(!item.enabled)
                .on_click(move |_, _, cx| {
                    let action = action.clone();
                    let group = group.clone();
                    entity.update(cx, |this, cx| {
                        this.context_popup_open = false;
                        this.context_anchor = None;
                        group.refresh(cx);
                        match action {
                            ContextMenuAction::Invoke { id } => {
                                this.dispatch(UiCommand::ContextAction { id }, cx);
                            }
                            ContextMenuAction::PickDirectory { id, .. } => {
                                Self::choose_export(id, cx);
                            }
                        }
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
                .children(rows)
                .into_any_element(),
        )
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
        if matches!(command, UiCommand::Cancel) {
            let task = cx.background_spawn(async move { session.cancel() });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |this, cx| {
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
        let generation = self.generation;
        self.command_generation = self.command_generation.wrapping_add(1);
        let sequence = self.command_generation;
        self.busy = true;
        self.local_notice = None;
        let task = cx.background_spawn(async move {
            session.command(command).map(|mut view| {
                prepare_view(&mut view);
                view
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation || this.command_generation != sequence {
                    return;
                }
                this.busy = false;
                match result {
                    Ok(view) => this.apply_view(view, cx),
                    Err(error) => this.fail(error, cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn fail(&mut self, error: String, cx: &mut Context<Self>) {
        self.busy = false;
        self.local_notice = Some(error);
        if let Some(view) = self.view.as_mut() {
            view.progress = None;
        }
        cx.notify();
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
                prompt: _,
            } => Self::choose_export(id, cx),
        }
    }

    fn choose_export(action_id: String, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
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
        if self.progress_active() {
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
            view.map(|mut view| {
                prepare_view(&mut view);
                (view, result)
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation || this.command_generation != sequence {
                    return;
                }
                match result {
                    Ok((view, result)) => {
                        this.busy = false;
                        this.apply_view(view, cx);
                        if let Err(error) = result {
                            this.local_notice = Some(error);
                        }
                    }
                    Err(error) => this.fail(error, cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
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
        control: &str,
        draggable: bool,
        target: &Path,
        session: Option<&HostSession>,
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
            .on_click(cx.listener(move |this, event: &ClickEvent, _window, cx| {
                let command = if event.click_count() >= 2 {
                    UiCommand::Activate {
                        control: control_click.clone(),
                        item: id,
                    }
                } else {
                    UiCommand::Select {
                        control: control_click.clone(),
                        item: id,
                    }
                };
                this.dispatch(command, cx);
            }))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    this.context_anchor = Some(crate::popup::to_screen(window, event.position));
                    this.context_owner = Some(window.window_handle());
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
        let Some(session) = session.filter(|_| draggable) else {
            return element.into_any_element();
        };
        let drag = ItemDrag {
            target: target.to_path_buf(),
            session: session.clone(),
            entries: vec![DragEntry {
                id,
                name: label.clone(),
                is_directory,
            }],
        };
        let drag_label = label;
        let element = element.on_drag(drag, move |dragged, _, _, cx| {
            log::info!(
                "extension drag started entry {} ({})",
                dragged.entries[0].id,
                dragged.entries[0].name
            );
            let label = drag_label.clone();
            cx.new(|_| DragPreview { label })
        });
        #[cfg(target_os = "macos")]
        let element = element.external_drag_payload(|dragged: &ItemDrag, _, _| {
            log::info!(
                "extension drag leaving window, preparing {} promise(s) from {}",
                dragged.entries.len(),
                dragged.target.display()
            );
            let mut promises = Vec::new();
            for entry in &dragged.entries {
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
    fn render_node(&mut self, node: &ViewNode, scale: f32, cx: &mut Context<Self>) -> AnyElement {
        match node {
            ViewNode::Row { children } => div()
                .flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .gap(theme::s_8())
                .children(
                    children
                        .iter()
                        .map(|child| self.render_node(child, scale, cx)),
                )
                .into_any_element(),
            ViewNode::Column { children } => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .children(
                    children
                        .iter()
                        .map(|child| self.render_node(child, scale, cx)),
                )
                .into_any_element(),
            ViewNode::Split {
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
                            .child(self.render_node(first, scale, cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .border_l_1()
                            .border_color(theme::line())
                            .child(self.render_node(second, scale, cx)),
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
                            .child(self.render_node(first, scale, cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .border_t_1()
                            .border_color(theme::line())
                            .child(self.render_node(second, scale, cx)),
                    )
                    .into_any_element(),
            },
            ViewNode::Tree { id, nodes } => {
                let control = id.clone();
                let mut tree = div()
                    .id(format!("extension-tree-{id}"))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(theme::s_4());
                for node in nodes {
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
            ViewNode::Table {
                id,
                columns,
                rows,
                selected,
            } => {
                let control = id.clone();
                let selected = *selected;
                let rows = Arc::new(rows.clone());
                let draggable = self.view.as_ref().is_some_and(|view| {
                    view.progress.is_none() && view.drag_sources.iter().any(|source| source == id)
                });
                let target = self.target.clone();
                let session = self.host.clone();
                let header = div()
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
                            .child(columns.first().cloned().unwrap_or_default()),
                    )
                    .children(columns.iter().skip(1).enumerate().map(|(index, label)| {
                        div()
                            .w(column_width(index))
                            .pl(if index >= 2 { theme::s_8() } else { px(0.) })
                            .pr(if index < 2 { theme::s_8() } else { px(0.) })
                            .when(index < 2, gpui::Styled::text_right)
                            .child(label.clone())
                    }));
                let range_rows = Arc::clone(&rows);
                let range_control = control.clone();
                let range_target = target;
                let range_session = session;
                let list = uniform_list(
                    format!("extension-table-{control}"),
                    rows.len(),
                    cx.processor(move |_this, range: std::ops::Range<usize>, _window, cx| {
                        range
                            .map(|index| {
                                let row = &range_rows[index];
                                let selected_row = Some(row.id) == selected;
                                Self::table_row(
                                    row,
                                    selected_row,
                                    &range_control,
                                    draggable,
                                    &range_target,
                                    range_session.as_ref(),
                                    cx,
                                )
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
            ViewNode::Image { state } => Self::image_node(state.clone(), scale).into_any_element(),
            ViewNode::Text { text, role } => {
                let content = match role {
                    TextRole::Title => theme::type_window_title(div()).child(text.clone()),
                    TextRole::Body => div().child(text.clone()),
                    TextRole::Muted => div().text_color(theme::text_muted()).child(text.clone()),
                    TextRole::Caption => theme::type_caption(div()).child(text.clone()),
                };
                div().flex_none().child(content).into_any_element()
            }
            ViewNode::Spacer => div().flex_1().into_any_element(),
            ViewNode::Divider => div()
                .flex_none()
                .w_full()
                .h(theme::scaled_px(1.))
                .bg(theme::line())
                .into_any_element(),
        }
    }

    fn image_node(state: ImagePreview, scale: f32) -> AnyElement {
        match state {
            ImagePreview::Empty => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::text_subtle())
                .child(t!("extensions.image_empty").into_owned())
                .into_any_element(),
            ImagePreview::Ready { bytes, format } => {
                let format = match format {
                    ExtensionImage::Png => GpuiImageFormat::Png,
                    ExtensionImage::Jpeg => GpuiImageFormat::Jpeg,
                    ExtensionImage::Bmp => GpuiImageFormat::Bmp,
                };
                let image = Arc::new(Image::from_bytes(format, bytes));
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(theme::s_8())
                    .child(img(image).size_full().object_fit(ObjectFit::Contain))
                    .into_any_element()
            }
            ImagePreview::Rgba {
                width,
                height,
                pixels,
            } => {
                let Some(mut buffer) = image::RgbaImage::from_raw(width, height, pixels) else {
                    return div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(theme::text_muted())
                        .child(t!("extensions.image_unavailable").into_owned())
                        .into_any_element();
                };
                let raw: &mut [u8] = buffer.as_mut();
                for pixel in raw.as_chunks_mut::<4>().0 {
                    pixel.swap(0, 2);
                }
                let render = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
                let logical_scale = scale.max(1.);
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(theme::s_8())
                    .child(
                        img(render)
                            .max_w_full()
                            .max_h_full()
                            .max_w(px(width as f32 / logical_scale))
                            .max_h(px(height as f32 / logical_scale))
                            .object_fit(ObjectFit::Contain),
                    )
                    .into_any_element()
            }
            ImagePreview::Native { .. } => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::text_muted())
                .child(t!("extensions.image_unavailable").into_owned())
                .into_any_element(),
            ImagePreview::Error(error) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(theme::s_16())
                .text_center()
                .text_color(theme::text_muted())
                .child(error)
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
                *state = match image::load_from_memory_with_format(bytes, format) {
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
fn decode_native_image(bytes: &[u8], hint: &str) -> ImagePreview {
    let hint: String = hint
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect();
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "arkex-native-image-{}-{}.{}",
        std::process::id(),
        unique,
        if hint.is_empty() { "img" } else { &hint }
    ));
    if let Err(error) = std::fs::write(&path, bytes) {
        return ImagePreview::Error(error.to_string());
    }
    let decoded = crate::platform::load_native_image_rgba(&path, 4096, &|| false);
    let _ = std::fs::remove_file(&path);
    match decoded {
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
        },
    )?;
    let host = HostSession::new(loaded, session);
    let mut view = host.view()?;
    prepare_view(&mut view);
    Ok(OpenResult { host, view })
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
        if progress.is_some() && !self.progress_focus_active {
            self.progress_focus_active = true;
            cx.defer_in(window, |this, window, cx| {
                window.focus(&this.progress_focus, cx);
            });
        } else if progress.is_none() {
            self.progress_focus_active = false;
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
        let content = self.view.as_ref().map(|view| view.content.clone());
        let scale = window.scale_factor();
        let error = self.error.clone();
        let title = self.title.clone();
        let loading = content.is_none() && error.is_none();
        let busy = self.busy;
        let search_visible = self.search_visible;
        let focused = self.search.focus_handle(cx).is_focused(window);
        let search_typed = !self.search.read(cx).text().is_empty();

        let mut root = div()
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
            let node = content.unwrap_or(ViewNode::Spacer);
            let mut content = div().flex().flex_1().min_w_0().min_h_0();
            if drop_target.is_some() {
                content = content.can_drop(|_, _, _| true).on_drop(cx.listener(
                    |this, paths: &ExternalPaths, _window, cx| {
                        this.import_paths(paths.paths().to_vec(), cx);
                    },
                ));
            }
            content
                .child(self.render_node(&node, scale, cx))
                .into_any_element()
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
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_stamp_reports_mismatch_inputs() {
        let text = format_stamp(&BUILD_STAMP);
        assert!(text.contains("generation=1"));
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
}
