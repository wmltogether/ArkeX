use std::path::PathBuf;

use gpui::{AnyElement, Context, PathPromptOptions, div, prelude::*};
use rust_i18n::t;

use super::{Page, SettingsPanel, rows};
use crate::assets::Icon;
use crate::components::Button;
use crate::platform::{self, FinderShelfScopeError};
use crate::theme;

#[derive(Default)]
pub(super) struct Scope {
    roots: Vec<PathBuf>,
    pending: bool,
    failed: bool,
}

impl Scope {
    pub(super) fn load(cx: &mut Context<SettingsPanel>) -> Self {
        if !platform::finder_shelf_available() {
            return Self::default();
        }
        let task = platform::load_finder_shelf_scopes(cx);
        cx.spawn(async move |panel, cx| {
            let result = task.await;
            let _ = panel.update(cx, |panel, cx| {
                panel.finder_shelf.finish(result);
                cx.notify();
            });
        })
        .detach();
        Self {
            pending: true,
            ..Self::default()
        }
    }

    fn finish(&mut self, result: Result<Vec<PathBuf>, FinderShelfScopeError>) {
        self.pending = false;
        self.failed = result.is_err();
        if let Ok(roots) = result {
            self.roots = roots;
        }
    }
}

pub(super) fn draw(page: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let scope = &page.panel.finder_shelf;
    let mut description = t!("finder_shelf.settings_desc").into_owned();
    if scope.failed {
        description.push('\n');
        description.push_str(&t!("finder_shelf.settings_error"));
    }
    for root in &scope.roots {
        description.push('\n');
        description.push_str(&root.to_string_lossy());
    }

    let choose_panel = cx.entity().downgrade();
    let clear_panel = choose_panel.clone();
    let choose = Button::new(
        "finder-shelf-choose",
        t!("finder_shelf.settings_choose").into_owned(),
    )
    .in_row()
    .key_stop()
    .disabled(scope.pending)
    .on_click(move |_, _, cx| {
        let _ = choose_panel.update(cx, |panel, cx| change(panel, true, cx));
    });
    let clear = Button::new(
        "finder-shelf-clear",
        t!("finder_shelf.settings_clear").into_owned(),
    )
    .in_row()
    .key_stop()
    .disabled(scope.pending || scope.roots.is_empty())
    .on_click(move |_, _, cx| {
        let _ = clear_panel.update(cx, |panel, cx| change(panel, false, cx));
    });
    rows::card(
        Icon::Folder,
        t!("finder_shelf.settings_title").into_owned(),
        Some(description.into()),
        div()
            .flex()
            .gap(theme::s_4())
            .child(choose)
            .child(clear)
            .into_any_element(),
    )
}

fn change(panel: &mut SettingsPanel, choose: bool, cx: &mut Context<SettingsPanel>) {
    if panel.finder_shelf.pending {
        return;
    }
    panel.finder_shelf.pending = true;
    cx.notify();

    let picker = choose.then(|| {
        cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some(t!("finder_shelf.settings_choose").into_owned().into()),
        })
    });
    cx.spawn(async move |panel, cx| {
        let result = if let Some(picker) = picker {
            match picker.await {
                Ok(Ok(Some(roots))) if !roots.is_empty() => Some(Ok(roots)),
                Ok(Ok(_)) => None,
                _ => Some(Err(FinderShelfScopeError::Invalid)),
            }
        } else {
            Some(Ok(Vec::new()))
        };
        let saved = match result {
            Some(Ok(roots)) => {
                let Ok(task) =
                    panel.update(cx, |_, cx| platform::save_finder_shelf_scopes(roots, cx))
                else {
                    return;
                };
                Some(task.await)
            }
            Some(Err(error)) => Some(Err(error)),
            None => None,
        };
        let _ = panel.update(cx, |panel, cx| {
            if let Some(result) = saved {
                panel.finder_shelf.finish(result);
            } else {
                panel.finder_shelf.pending = false;
            }
            cx.notify();
        });
    })
    .detach();
}
