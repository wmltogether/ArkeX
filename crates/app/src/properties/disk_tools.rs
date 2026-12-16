//! Volume maintenance state and controls. Native identities/capabilities are read off the UI thread.
use super::cards::{card, problem_text, text_value, wide};
use super::{Msg, Properties};
use crate::assets::Icon;
use crate::components::Button;
use arke_platform::disk_tools::{Action, Volume};
use gpui::{AnyElement, Context, PromptButton, PromptLevel, Window, prelude::*};
use rust_i18n::t;

#[derive(Default)]
pub(super) struct State {
    pub(super) volume: Option<Result<Volume, String>>,
    pub(super) busy: bool,
    pub(super) stale: bool,
    pub(super) generation: u64,
    pub(super) message: Option<String>,
}
impl State {
    pub(super) fn finish(
        &mut self,
        generation: u64,
        result: Result<Volume, String>,
        refreshed: Option<Volume>,
    ) {
        if generation != self.generation {
            return;
        }
        self.busy = false;
        match result {
            Ok(volume) => {
                self.volume = Some(Ok(volume));
                self.stale = false;
                self.message = Some(t!("disk.done").into_owned());
            }
            Err(error) => {
                self.stale = refreshed.is_none();
                if let Some(volume) = refreshed {
                    self.volume = Some(Ok(volume));
                }
                self.message = Some(error);
            }
        }
    }
}

fn label(action: Action) -> String {
    match action {
        Action::Mount => t!("disk.mount"),
        Action::Unmount => t!("disk.unmount"),
        Action::Check => t!("disk.check"),
        Action::Repair => t!("disk.repair"),
    }
    .into_owned()
}
fn focus_index(action: Action) -> usize {
    match action {
        Action::Mount | Action::Unmount => 0,
        Action::Check => 1,
        Action::Repair => 2,
    }
}

fn id(action: Action) -> &'static str {
    match action {
        Action::Mount => "disk-mount",
        Action::Unmount => "disk-unmount",
        Action::Check => "disk-check",
        Action::Repair => "disk-repair",
    }
}

pub(super) fn read_volume(
    services: &crate::explorer::Services,
    root: Option<&std::path::Path>,
    volume_only: bool,
) -> Option<Result<Volume, String>> {
    if !volume_only || !services.shell.supports_native_disk_tools() {
        return None;
    }
    root.and_then(|root| match services.shell.native_disk_volume(root) {
        Ok(Some(volume)) => Some(Ok(volume)),
        Ok(None) => None,
        Err(error) => Some(Err(error.to_string())),
    })
}

impl Properties {
    pub(super) fn install_disk_close_guard(window: &mut Window, cx: &Context<Self>) {
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            weak.update(cx, |this, cx| {
                if this.disk.busy {
                    cx.notify();
                    false
                } else {
                    true
                }
            })
            .unwrap_or(true)
        });
    }

    pub(super) fn native_disk_card(&self, cx: &mut Context<Self>) -> Option<(AnyElement, f32)> {
        let snapshot = self.disk.volume.as_ref()?;
        let mut rows = Vec::new();
        match snapshot {
            Ok(volume) => {
                let state = volume.mount_point.as_ref().map_or_else(
                    || t!("disk.unmounted").into_owned(),
                    |path| path.display().to_string(),
                );
                rows.push(wide(
                    text_value("disk-state", format!("{} · {state}", volume.file_system)),
                    42.,
                ));
                for &action in &volume.actions {
                    rows.push(wide(
                        Button::new(id(action), label(action))
                            .in_row()
                            .key_stop()
                            .track_focus(&self.disk_focus[focus_index(action)])
                            .disabled(self.disk.busy || self.disk.stale)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.native_disk_action(action, window, cx);
                            }))
                            .into_any_element(),
                        42.,
                    ));
                }
                rows.push(wide(
                    Button::new("disk-refresh", t!("disk.refresh").into_owned())
                        .in_row()
                        .key_stop()
                        .track_focus(&self.disk_focus[3])
                        .disabled(self.disk.busy)
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_native_disk(cx)))
                        .into_any_element(),
                    42.,
                ));
            }
            Err(error) => rows.push(problem_text("disk-read-error", error)),
        }
        rows.push(wide(
            Button::new("disk-manager", t!("disk.manager").into_owned())
                .in_row()
                .key_stop()
                .track_focus(&self.disk_focus[4])
                .disabled(self.disk.busy)
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.disk.busy {
                        return;
                    }
                    this.disk.busy = true;
                    cx.notify();
                    let shell = std::sync::Arc::clone(&this.services.shell);
                    this.dispatch_disk(
                        move || {
                            Msg::DiskManager(
                                shell.open_native_disk_manager().map_err(|e| e.to_string()),
                            )
                        },
                        cx,
                    );
                }))
                .into_any_element(),
            42.,
        ));
        rows.push(wide(
            text_value("disk-policy", t!("disk.policy").into_owned()),
            64.,
        ));
        if self.disk.busy {
            rows.push(wide(
                text_value("disk-working", t!("disk.working").into_owned()),
                42.,
            ));
        }
        if let Some(message) = &self.disk.message {
            rows.push(wide(text_value("disk-result", message.clone()), 64.));
        }
        Some(card(Icon::Drive, t!("disk.tools").into_owned(), rows))
    }

    fn dispatch_disk(
        &mut self,
        work: impl FnOnce() -> Msg + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let tx = self.tx.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("native-disk-tool".into())
            .spawn(move || {
                let _ = tx.send(work());
            })
        {
            self.disk.busy = false;
            self.disk.message = Some(error.to_string());
            cx.notify();
        }
    }

    fn refresh_native_disk(&mut self, cx: &mut Context<Self>) {
        if self.disk.busy {
            return;
        }
        let Some(Ok(volume)) = self.disk.volume.clone() else {
            return;
        };
        self.disk.busy = true;
        self.disk.generation += 1;
        self.disk.message = None;
        let generation = self.disk.generation;
        let shell = std::sync::Arc::clone(&self.services.shell);
        self.dispatch_disk(
            move || Msg::Disk {
                generation,
                result: shell
                    .refresh_native_disk(&volume)
                    .map_err(|e| e.to_string()),
                refreshed: None,
            },
            cx,
        );
        cx.notify();
    }

    fn native_disk_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.disk.busy {
            return;
        }
        let Some(Ok(volume)) = self.disk.volume.clone() else {
            return;
        };
        if self.disk.stale || !volume.actions.contains(&action) {
            return;
        }
        self.disk.busy = true;
        self.disk.generation += 1;
        self.disk.message = None;
        cx.notify();
        let generation = self.disk.generation;
        let confirmation = matches!(action, Action::Repair | Action::Unmount).then(|| {
            window.prompt(
                PromptLevel::Warning,
                &label(action),
                Some(&t!("disk.confirm")),
                &[
                    PromptButton::cancel(t!("confirm.cancel").into_owned()),
                    PromptButton::new(label(action)),
                ],
                cx,
            )
        });
        let shell = std::sync::Arc::clone(&self.services.shell);
        cx.spawn(async move |this, cx| {
            if let Some(answer) = confirmation
                && !matches!(answer.await, Ok(1))
            {
                let _ = this.update(cx, |this, cx| {
                    if this.disk.generation == generation {
                        this.disk.busy = false;
                        cx.notify();
                    }
                });
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.dispatch_disk(
                    move || {
                        let result = shell
                            .native_disk_action(&volume, action)
                            .map_err(|e| e.to_string());
                        let refreshed = result
                            .as_ref()
                            .err()
                            .and_then(|_| shell.refresh_native_disk(&volume).ok());
                        Msg::Disk {
                            generation,
                            result,
                            refreshed,
                        }
                    },
                    cx,
                );
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_late_completion_cannot_replace_a_newer_snapshot() {
        let mut state = State {
            generation: 2,
            busy: true,
            ..State::default()
        };
        state.finish(1, Err("stale".into()), None);
        assert!(state.busy);
        assert!(state.message.is_none());
        state.finish(2, Err("current".into()), None);
        assert!(!state.busy);
        assert_eq!(state.message.as_deref(), Some("current"));
    }
}
