// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Confirmation with a syntax-highlighted preview before running a local macOS shell script.

use std::io::Read as _;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    App, ClickEvent, Context, EventEmitter, FocusHandle, Focusable, KeyBinding, ScrollHandle,
    SharedString, StyledText, Task, Window, actions, div, prelude::*,
};
use rust_i18n::t;

use crate::assets::Icon;
use crate::theme;

actions!(run_script, [RunScriptCancel]);

const CONTEXT: &str = "RunScript";
const MAX_PREVIEW_BYTES: usize = 64 * 1024;
const MAX_PREVIEW_LINES: usize = 500;
const MAX_PREVIEW_COLUMNS: usize = 300;

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", RunScriptCancel, Some(CONTEXT))]);
}

pub(crate) fn is_shell_script(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("sh"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RunScriptEvent {
    /// Run the script after the user confirmed its preview.
    Run(PathBuf),
    /// Cancelled, dismissed or closed.
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScriptLine {
    text: String,
    marks: Vec<(Range<usize>, arke_core::highlight::Token)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScriptPreview {
    lines: Vec<ScriptLine>,
    truncated: bool,
}

enum PreviewState {
    Loading,
    Ready(ScriptPreview),
    Failed(String),
}

pub(crate) struct RunScriptDialog {
    path: PathBuf,
    name: String,
    state: PreviewState,
    expanded: bool,
    leaving: bool,
    focus: FocusHandle,
    cancel_focus: FocusHandle,
    confirm_focus: FocusHandle,
    scroll: ScrollHandle,
    scrollbar_drag: Rc<crate::scrollbar::ScrollbarState>,
    _load: Task<()>,
}

impl EventEmitter<RunScriptEvent> for RunScriptDialog {}

impl Focusable for RunScriptDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl RunScriptDialog {
    pub(crate) fn new(path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let focus = cx.focus_handle();
        let cancel_focus = cx.focus_handle();
        let confirm_focus = cx.focus_handle();
        // Start on Cancel: Enter or Space cannot run a script until the user deliberately moves
        // to Run or clicks it.
        window.focus(&cancel_focus, cx);
        let load_path = path.clone();
        let load = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { load_preview(&load_path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.state = match result {
                    Ok(preview) => PreviewState::Ready(preview),
                    Err(error) => PreviewState::Failed(error),
                };
                cx.notify();
            });
        });
        Self {
            path,
            name,
            state: PreviewState::Loading,
            expanded: false,
            leaving: false,
            focus,
            cancel_focus,
            confirm_focus,
            scroll: ScrollHandle::new(),
            scrollbar_drag: Rc::new(crate::scrollbar::ScrollbarState::default()),
            _load: load,
        }
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if self.leaving || !matches!(self.state, PreviewState::Ready(_)) {
            return;
        }
        cx.emit(RunScriptEvent::Run(self.path.clone()));
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.leaving {
            return;
        }
        self.leaving = true;
        cx.emit(RunScriptEvent::Closed);
    }

    fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        self.expanded = !self.expanded;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn is_ready_for_test(&self) -> bool {
        matches!(self.state, PreviewState::Ready(_))
    }

    #[cfg(test)]
    pub(crate) fn preview_text_for_test(&self) -> Option<String> {
        let PreviewState::Ready(preview) = &self.state else {
            return None;
        };
        Some(
            preview
                .lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    #[cfg(test)]
    pub(crate) fn is_failed_for_test(&self) -> bool {
        matches!(self.state, PreviewState::Failed(_))
    }
}

impl Render for RunScriptDialog {
    #[expect(
        clippy::too_many_lines,
        reason = "The loading, error and highlighted preview states share one dialog layout"
    )]
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::components::{
            Button, Dialog, DialogButtons, DialogWidth, IconButton, IconButtonSize,
        };
        let warning = t!("run_script.warning", name = self.name).into_owned();
        let ready = matches!(self.state, PreviewState::Ready(_));
        let preview = match &self.state {
            PreviewState::Loading => div()
                .text_color(theme::text_muted())
                .child(t!("run_script.loading").into_owned())
                .into_any_element(),
            PreviewState::Failed(error) => div()
                .text_color(theme::danger())
                .child(t!("run_script.read_failed", error = error.as_str()).into_owned())
                .into_any_element(),
            PreviewState::Ready(preview) => {
                let rows = preview.lines.iter().enumerate().map(|(index, line)| {
                    let marks: Vec<(Range<usize>, gpui::HighlightStyle)> = line
                        .marks
                        .iter()
                        .map(|(range, token)| {
                            (
                                range.clone(),
                                gpui::HighlightStyle {
                                    color: Some(theme::code_color(*token).into()),
                                    ..gpui::HighlightStyle::default()
                                },
                            )
                        })
                        .collect();
                    div()
                        .flex()
                        .items_start()
                        .gap(theme::s_12())
                        .child(
                            div()
                                .flex_none()
                                .w(theme::scaled_px(32.))
                                .text_color(theme::text_subtle())
                                .child((index + 1).to_string()),
                        )
                        .child(
                            div().flex_1().min_w_0().whitespace_normal().child(
                                StyledText::new(SharedString::from(line.text.clone()))
                                    .with_highlights(marks),
                            ),
                        )
                });
                div()
                    .relative()
                    .h(theme::scaled_px(240.))
                    .w_full()
                    .child(
                        div()
                            .id("run-script-preview")
                            .debug_selector(|| "run-script-preview".into())
                            .size_full()
                            .pr(theme::s_12())
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .font_family(theme::mono_font())
                            .text_size(theme::fs_12())
                            .line_height(theme::scaled_px(19.))
                            .child(div().flex().flex_col().children(rows)),
                    )
                    .child(crate::scrollbar::scrollbar(
                        self.scroll.clone(),
                        Rc::clone(&self.scrollbar_drag),
                    ))
                    .into_any_element()
            }
        };
        let truncated = matches!(
            &self.state,
            PreviewState::Ready(ScriptPreview {
                truncated: true,
                ..
            })
        );
        let toggle_label = if self.expanded {
            t!("run_script.hide_preview").into_owned()
        } else {
            t!("run_script.show_preview").into_owned()
        };
        Dialog::new("run-script", t!("run_script.title").into_owned())
            .alert(true)
            .width(DialogWidth::Form)
            .message(warning)
            .leaving(self.leaving.then(|| "run-script-leave".into()))
            .key_context(CONTEXT)
            .focus_scope(&self.focus)
            .on_action(cx.listener(|this, _: &RunScriptCancel, _, cx| this.cancel(cx)))
            .on_dismiss(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| this.cancel(cx)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(theme::s_8())
                    .child(
                        div()
                            .id("run-script-preview-toggle-row")
                            .debug_selector(|| "run-script-preview-toggle-row".into())
                            .flex()
                            .items_center()
                            .justify_between()
                            .w_full()
                            .h(theme::h_ctl())
                            .px(theme::s_12())
                            .rounded(theme::r_8())
                            .border_1()
                            .border_color(theme::line())
                            .bg(theme::wash())
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::wash_strong()))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.toggle_preview(cx);
                            }))
                            .child(
                                div()
                                    .text_color(theme::text_muted())
                                    .child(t!("run_script.preview").into_owned()),
                            )
                            .child(
                                IconButton::new(
                                    "run-script-toggle-preview",
                                    Icon::ChevronRight,
                                    toggle_label,
                                )
                                .size(IconButtonSize::Medium)
                                .expanded(self.expanded)
                                .turn(if self.expanded {
                                    std::f32::consts::FRAC_PI_2
                                } else {
                                    0.
                                })
                                .key_stop()
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, _, cx| {
                                        // The row around it is clickable too; don't toggle twice.
                                        cx.stop_propagation();
                                        this.toggle_preview(cx);
                                    },
                                )),
                            ),
                    )
                    .when(self.expanded, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(theme::s_8())
                                .w_full()
                                .child(
                                    div()
                                        .p(theme::s_8())
                                        .w_full()
                                        .rounded(theme::r_8())
                                        .border_1()
                                        .border_color(theme::line())
                                        .bg(theme::surface())
                                        .child(preview),
                                )
                                .when(truncated, |d| {
                                    d.child(
                                        div()
                                            .text_size(theme::fs_12())
                                            .text_color(theme::text_muted())
                                            .child(t!("run_script.truncated").into_owned()),
                                    )
                                }),
                        )
                    }),
            )
            .when(crate::a11y::active(), |d| {
                d.child(crate::a11y::end_label_scope())
            })
            .buttons(DialogButtons::new(
                Button::new("run-script-cancel", t!("confirm.cancel").into_owned())
                    .track_focus(&self.cancel_focus)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
                Button::new("run-script-ok", t!("run_script.run").into_owned())
                    .disabled(!ready)
                    .icon(Icon::RunScript)
                    .track_focus(&self.confirm_focus)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.confirm(cx))),
            ))
    }
}

fn load_preview(path: &Path) -> Result<ScriptPreview, String> {
    let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    file.take((MAX_PREVIEW_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    let truncated = bytes.len() > MAX_PREVIEW_BYTES;
    if truncated {
        bytes.truncate(MAX_PREVIEW_BYTES);
    }
    Ok(build_preview(&String::from_utf8_lossy(&bytes), truncated))
}

fn build_preview(text: &str, truncated: bool) -> ScriptPreview {
    let marks = arke_core::highlight::lang_for("sh")
        .map_or_default(|language| arke_core::highlight::highlight(text, language));
    let mut preview_truncated = truncated;
    let mut lines = Vec::new();
    let mut offset = 0;
    for raw in text.split('\n') {
        if lines.len() >= MAX_PREVIEW_LINES {
            preview_truncated = true;
            break;
        }
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let (line, clipped) = match line.char_indices().nth(MAX_PREVIEW_COLUMNS) {
            Some((byte, _)) => (&line[..byte], true),
            None => (line, false),
        };
        if clipped {
            preview_truncated = true;
        }
        let end = offset + line.len();
        let line_marks = marks
            .iter()
            .filter_map(|(range, token)| {
                let start = range.start.max(offset);
                let finish = range.end.min(end);
                (start < finish).then(|| (start - offset..finish - offset, *token))
            })
            .collect();
        lines.push(ScriptLine {
            text: line.to_owned(),
            marks: line_marks,
        });
        if clipped {
            break;
        }
        offset += raw.len() + 1;
    }
    ScriptPreview {
        lines,
        truncated: preview_truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_highlights_shell_syntax_per_line_and_keeps_crlf_out() {
        let source = "# note\r\nif [ -f 'x' ]; then\r\n  echo 42\r\nfi\r\n";
        let preview = build_preview(source, false);
        assert_eq!(
            preview
                .lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["# note", "if [ -f 'x' ]; then", "  echo 42", "fi", ""]
        );
        assert!(
            preview.lines[0]
                .marks
                .iter()
                .any(|(_, token)| *token == arke_core::highlight::Token::Comment)
        );
        assert!(
            preview.lines[1]
                .marks
                .iter()
                .any(|(_, token)| *token == arke_core::highlight::Token::Keyword)
        );
        assert!(
            preview.lines[1]
                .marks
                .iter()
                .any(|(_, token)| *token == arke_core::highlight::Token::String)
        );
        assert!(
            preview.lines[2]
                .marks
                .iter()
                .any(|(_, token)| *token == arke_core::highlight::Token::Number)
        );
    }

    #[test]
    fn preview_read_marks_truncation_and_reports_read_errors() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("large.sh");
        let text = format!("# {}\necho ok\n", "x".repeat(MAX_PREVIEW_BYTES));
        std::fs::write(&path, text).unwrap();
        let preview = load_preview(&path).unwrap();
        assert!(preview.truncated);
        assert_eq!(preview.lines.len(), 1);
        assert_eq!(preview.lines[0].text.chars().count(), MAX_PREVIEW_COLUMNS);
        let many = vec!["echo ok"; MAX_PREVIEW_LINES + 5].join("\n");
        let preview = build_preview(&many, false);
        assert!(preview.truncated);
        assert_eq!(preview.lines.len(), MAX_PREVIEW_LINES);
        let wide = format!("echo {}", "é".repeat(MAX_PREVIEW_COLUMNS + 5));
        let preview = build_preview(&wide, false);
        assert!(preview.truncated);
        assert_eq!(preview.lines[0].text.chars().count(), MAX_PREVIEW_COLUMNS);
        assert!(load_preview(&temp.path().join("missing.sh")).is_err());
    }
}
