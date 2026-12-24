//! Settings › About and updates: the version, the settings file, updates, What's New, the setup
//! guide, reporting a problem, and removing Arke. The page's own state is the update route's box,
//! the report's scrolling and the removal's confirmation.

use std::borrow::Cow;

use gpui::{AnyElement, ClickEvent, Context, Entity, Focusable as _, Window, div, prelude::*};
use rust_i18n::t;

use super::rows::{card, icon_col, readable, set, sub_row_with, switch, text_button};
use super::{Page, SettingsEvent, SettingsPanel};
use crate::assets::Icon;
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

const TAGLINE: &str = if cfg!(target_os = "linux") {
    "settings.about_tagline_linux"
} else {
    "settings.about_tagline"
};

pub(super) fn header(_: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    about_header()
}

pub(super) fn settings_file(_: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::FileExt,
        t!("settings.settings_file"),
        crate::settings::default_path().map(|p| Cow::Owned(p.display().to_string())),
        text_button(
            "reveal-settings",
            t!("settings.open_folder"),
            cx.listener(|_, _: &ClickEvent, _, cx| {
                if let Some(path) = crate::settings::default_path() {
                    cx.emit(SettingsEvent::Reveal(path));
                }
            }),
        ),
    )
}

pub(super) fn update(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    super::super::update_page::update_card(
        p.s,
        p.panel.expanded.contains("update"),
        p.panel.shell.as_ref(),
        p.ui,
        cx,
    )
}

#[cfg(target_os = "macos")]
#[derive(Default)]
pub(super) enum MacUpdate {
    #[default]
    Idle,
    Checking,
    Available(crate::platform::macos_update::DmgRelease),
    NoNewDmg,
    Failed(String),
}

#[cfg(target_os = "macos")]
pub(super) fn macos_update(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    use super::super::update_page::{button, open_url};
    use crate::platform::macos_update;

    let state = &p.panel.macos_update;
    let status = match state {
        MacUpdate::Idle => t!("update.never_checked"),
        MacUpdate::Checking => t!("update.checking"),
        MacUpdate::Available(release) => t!("update.available", version = release.version),
        MacUpdate::NoNewDmg => t!("update.no_new_dmg"),
        MacUpdate::Failed(error) => t!("update.failed", error = error),
    };
    let releases = macos_update::releases_page();
    let action = match state {
        MacUpdate::Available(release) => {
            let page = release.page.clone();
            Some(button(
                "macos-update-release-page",
                t!("update.open_release_page"),
                true,
                move |_, _, cx| {
                    open_url(&page, cx);
                },
            ))
        }
        MacUpdate::Checking => None,
        _ => Some(button(
            "macos-update-check",
            t!("update.check"),
            true,
            cx.listener(|panel, _, _, cx| {
                panel.check_macos_update(cx);
            }),
        )),
    };
    let controls = div()
        .flex()
        .gap(theme::s_8())
        .child(button(
            "macos-update-releases",
            t!("update.github_releases"),
            false,
            move |_, _, cx| {
                open_url(&releases, cx);
            },
        ))
        .children(action)
        .into_any_element();
    let body = div()
        .flex()
        .flex_col()
        .gap(theme::s_8())
        .child(super::super::update_page::status_line(
            Icon::Update,
            theme::text_muted(),
            status.into_owned(),
            None,
        ))
        .child(controls)
        .into_any_element();
    card(Icon::Update, t!("update.title"), None, body)
}

#[cfg(target_os = "macos")]
impl SettingsPanel {
    fn check_macos_update(&mut self, cx: &mut Context<Self>) {
        if matches!(self.macos_update, MacUpdate::Checking) {
            return;
        }
        self.macos_update = MacUpdate::Checking;
        cx.notify();
        let (send, receive) = flume::bounded(1);
        crate::explorer::spawn_thread("macos-update-check", move || {
            let _ = send.send(crate::platform::macos_update::check());
        });
        cx.spawn(async move |panel, cx| {
            let state = match receive.recv_async().await {
                Ok(Ok(Some(release))) => MacUpdate::Available(release),
                Ok(Ok(None)) => MacUpdate::NoNewDmg,
                Ok(Err(error)) => MacUpdate::Failed(error.to_string()),
                Err(_) => MacUpdate::Failed(t!("update.failed_short").into_owned()),
            };
            let _ = panel.update(cx, |panel, cx| {
                panel.macos_update = state;
                cx.notify();
            });
        })
        .detach();
    }
}

/// The download route, a row of the "Network and file locations" group (it was inside the update
/// card). Hidden while a package manager owns the exe, as the rest of the update card is.
pub(super) fn update_route(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let page = p.panel;
    let focused = page.route_input.focus_handle(cx).is_focused(p.window);
    // With an icon like the other rows of the group (the update card's own copy has none).
    div()
        .min_h(super::rows::card_min_h())
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_16())
        .child(super::rows::row_icon(Icon::Globe, theme::text_muted()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(super::super::update_page::route_row(
                    &p.s.update_route,
                    (&page.route_input, focused),
                )),
        )
        .into_any_element()
}

/// "What's new in this version": a link under the update card, in its box.
pub(super) fn whats_new(_: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let title = t!("whats_new.link");
    let lit = super::search::note(&title, None);
    let line = div()
        .pl(theme::s_16() + icon_col() + theme::s_16())
        .pr(theme::s_16())
        .pb(theme::s_12())
        .when(cfg!(target_os = "macos"), |line| {
            line.pt(theme::s_12()).pl(theme::s_16())
        })
        .flex()
        .child(
            crate::components::Link::new("whats-new-show", title.into_owned())
                .key_stop()
                .text_size(theme::fs_13())
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.emit(SettingsEvent::WhatsNew(
                        super::super::whats_new_page::Mode::Browse,
                    ));
                })),
        );
    super::search::light(line, lit)
}

pub(super) fn setup_guide(_: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Explorer,
        t!("onboarding.settings_title"),
        Some(t!("onboarding.settings_desc")),
        text_button(
            "setup-guide-open",
            t!("onboarding.settings_open"),
            cx.listener(|_, _: &ClickEvent, window, cx| {
                // Closing it puts the focus back on this button (#322).
                super::super::welcome::open_guide(window.focused(cx), window, cx);
            }),
        ),
    )
}

pub(super) fn whats_new_auto(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    sub_row_with(
        t!("whats_new.auto"),
        Some(t!("whats_new.auto_desc")),
        switch("whats-new-auto", p.s.whats_new_auto, |st| {
            st.whats_new_auto = !st.whats_new_auto;
        }),
    )
}

pub(super) fn report(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let page = p.panel;
    super::super::report_page::report_card(
        page.expanded.contains("report"),
        &page.report_scroll,
        &page.report_scrollbar,
        cx,
    )
}

/// "Remove Arke from this PC", only drawn on Windows and in a copy that isn't portable
/// (`registry.rs`).
pub(super) fn uninstall(_: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    #[cfg(windows)]
    {
        super::super::uninstall_page::uninstall_card(cx)
    }
    #[cfg(not(windows))]
    {
        let _ = cx;
        div().into_any_element()
    }
}

/// About header: the app mark, the name and the version. The only place the version is shown.
fn about_header() -> AnyElement {
    div()
        .pt(theme::s_8())
        .pb(theme::s_16())
        .px(theme::s_4())
        .flex()
        .items_center()
        .gap(theme::s_16())
        .child(crate::brand::about_mark())
        .child(
            // As wide as the window leaves: the license line goes onto more lines past that.
            div()
                .debug_selector(|| "about-text".to_owned())
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .child(
                    div()
                        .text_size(theme::fs_20())
                        .font_weight(theme::FW_STRONG)
                        .child(readable("ArkeX")),
                )
                .child(
                    div()
                        .text_size(theme::fs_13())
                        .child(readable(t!(TAGLINE).into_owned())),
                )
                .child(
                    div()
                        .text_size(theme::fs_13())
                        .text_color(theme::text_muted())
                        .child(readable(
                            t!(
                                "settings.version_line",
                                version = crate::build_info::describe()
                            )
                            .into_owned(),
                        )),
                )
                .child(about_legal())
                .child(about_star()),
        )
        .into_any_element()
}

/// "Star Arke on GitHub": only opens the repository in the browser. Nothing is recorded and
/// nothing depends on it.
fn about_star() -> AnyElement {
    // A row of its own so the button keeps its width instead of filling the column.
    div()
        .pt(theme::s_8())
        .flex()
        .child(text_button(
            "about-star",
            t!("settings.star_on_github"),
            |_, _, cx| super::super::update_page::open_url(crate::build_info::SOURCE_URL, cx),
        ))
        .into_any_element()
}

/// The license line under the version, with links to the source code and the license texts.
fn about_legal() -> AnyElement {
    div()
        .pt(theme::s_4())
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(theme::s_12())
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(
            div()
                .debug_selector(|| "about-legal".to_owned())
                .max_w_full()
                .child(readable(t!("settings.about_legal").into_owned())),
        )
        .child(
            crate::components::Link::new("about-source", t!("settings.source_code").into_owned())
                .key_stop()
                .on_click(|_, _, cx| {
                    super::super::update_page::open_url(crate::build_info::SOURCE_URL, cx);
                }),
        )
        .child(
            crate::components::Link::new("about-licenses", t!("settings.licenses").into_owned())
                .key_stop()
                .on_click(|_, _, _| open_licenses()),
        )
        .into_any_element()
}

/// Writes the bundled licenses to the local data directory and opens them on a worker.
fn open_licenses() {
    crate::explorer::spawn_thread("open-licenses", || {
        let Some(dir) = crate::paths::local_dir() else {
            return;
        };
        let path = dir.join("THIRD_PARTY_LICENSES.txt");
        let written = std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&path, crate::build_info::licenses_text()));
        match written {
            Ok(()) => {
                #[cfg(target_os = "macos")]
                if let Err(err) = crate::platform::open_local_file(&path) {
                    log::warn!("opening bundled licenses: {err}");
                }
                #[cfg(not(target_os = "macos"))]
                let _ = std::process::Command::new("rundll32.exe")
                    .arg("url.dll,FileProtocolHandler")
                    .arg(&path)
                    .spawn();
            }
            Err(err) => log::warn!("writing {}: {err}", path.display()),
        }
    });
}

impl SettingsPanel {
    /// Background image path input: Enter applies (empty means no image), Esc cancels.
    /// The download route is saved as typed; Settings says under it when it can't be used.
    pub(super) fn on_route_input(
        &mut self,
        input: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = input.read(cx).committed_text().trim().to_owned();
        set(cx, |s| {
            if s.update_route != text {
                s.update_route = text;
            }
        });
        if matches!(event, InputEvent::Confirm | InputEvent::Cancel) {
            window.focus(&self.focus, cx);
        }
    }
}
