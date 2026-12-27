// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Native volume work owned by the Properties tools pane.
use super::{Msg, Properties};
use arke_platform::disk_tools::{Action, Volume};
use gpui::{Context, PromptButton, PromptLevel, Subscription, Window};
use rust_i18n::t;
use std::sync::Arc;

pub(super) enum Event {
    Volume {
        generation: u64,
        result: Box<Result<Volume, String>>,
        refreshed: Option<Box<Volume>>,
    },
    Manager {
        generation: u64,
        result: Result<(), String>,
    },
}

#[derive(Clone, Copy)]
enum Work {
    Reading,
    Action(Action),
    Manager,
}

#[derive(Default)]
pub(super) struct State {
    pub(super) volume: Option<Result<Volume, String>>,
    work: Option<Work>,
    pub(super) stale: bool,
    generation: u64,
    pub(super) message: Option<String>,
    pub(super) failed: bool,
}

impl State {
    pub(super) fn busy(&self) -> bool {
        self.work.is_some()
    }

    pub(super) fn progress(&self) -> Option<String> {
        self.work.map(|work| match work {
            Work::Reading => t!("props.calculating").into_owned(),
            Work::Action(action) => format!("{}…", label(action)),
            Work::Manager => t!("disk.working").into_owned(),
        })
    }

    pub(super) fn blocks_close(&self) -> bool {
        matches!(self.work, Some(Work::Action(_)))
    }

    fn begin(&mut self, work: Work) -> u64 {
        self.work = Some(work);
        self.generation += 1;
        if !matches!(work, Work::Reading) || self.failed {
            self.message = None;
        }
        self.failed = false;
        self.generation
    }

    pub(super) fn handle(&mut self, event: Event) {
        match event {
            Event::Volume {
                generation,
                result,
                refreshed,
            } => {
                if generation != self.generation {
                    return;
                }
                let action = matches!(self.work.take(), Some(Work::Action(_)));
                match *result {
                    Ok(volume) => {
                        self.volume = Some(Ok(volume));
                        self.stale = false;
                        self.failed = false;
                        if action {
                            self.message = Some(t!("disk.done").into_owned());
                        }
                    }
                    Err(error) => {
                        self.stale = refreshed.is_none();
                        self.failed = true;
                        if let Some(volume) = refreshed {
                            self.volume = Some(Ok(*volume));
                        } else if self.volume.is_none() {
                            self.volume = Some(Err(error.clone()));
                        }
                        self.message = Some(error);
                    }
                }
            }
            Event::Manager { generation, result } => {
                if generation == self.generation {
                    self.work = None;
                    self.failed = result.is_err();
                    self.message = result.err();
                }
            }
        }
    }
}

pub(super) fn label(action: Action) -> String {
    match action {
        Action::Mount => t!("disk.mount"),
        Action::Unmount => t!("disk.unmount"),
        Action::Check => t!("disk.check"),
        Action::Repair => t!("disk.repair"),
    }
    .into_owned()
}

pub(super) fn focus_index(action: Action) -> usize {
    match action {
        Action::Mount | Action::Unmount => 0,
        Action::Check => 1,
        Action::Repair => 2,
    }
}

pub(super) fn id(action: Action) -> &'static str {
    match action {
        Action::Mount => "disk-mount",
        Action::Unmount => "disk-unmount",
        Action::Check => "disk-check",
        Action::Repair => "disk-repair",
    }
}

impl Properties {
    pub(super) fn disk_tools_lifecycle(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            weak.update(cx, |this, _| !this.disk.blocks_close())
                .unwrap_or(true)
        });
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() && this.pane == super::tabs::Pane::DiskTools {
                this.refresh_native_disk(cx);
            }
        })
    }

    fn dispatch_disk(
        &mut self,
        work: impl FnOnce() -> Event + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let tx = self.tx.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("native-disk-tool".into())
            .spawn(move || {
                let _ = tx.send(Msg::DiskTools(work()));
            })
        {
            self.disk.work = None;
            self.disk.failed = true;
            self.disk.message = Some(error.to_string());
        }
        cx.notify();
    }

    pub(super) fn refresh_native_disk(&mut self, cx: &mut Context<Self>) {
        if self.disk.busy() || !self.has_tools_tab() {
            return;
        }
        let Some((origin, _)) = self.targets.first().cloned() else {
            return;
        };
        let previous = self
            .disk
            .volume
            .as_ref()
            .and_then(|v| v.as_ref().ok())
            .cloned();
        let generation = self.disk.begin(Work::Reading);
        let shell = Arc::clone(&self.services.shell);
        self.dispatch_disk(
            move || Event::Volume {
                generation,
                result: Box::new(previous.map_or_else(
                    || match shell.native_disk_volume(&origin) {
                        Ok(Some(volume)) => Ok(volume),
                        Ok(None) => Err(t!("disk.unsupported").into_owned()),
                        Err(error) => Err(error.to_string()),
                    },
                    |volume| {
                        shell
                            .refresh_native_disk(&volume)
                            .map_err(|e| e.to_string())
                    },
                )),
                refreshed: None,
            },
            cx,
        );
    }

    pub(super) fn launch_system_disk_manager(&mut self, cx: &mut Context<Self>) {
        if self.disk.busy() {
            return;
        }
        let generation = self.disk.begin(Work::Manager);
        let shell = Arc::clone(&self.services.shell);
        self.dispatch_disk(
            move || Event::Manager {
                generation,
                result: shell.open_native_disk_manager().map_err(|e| e.to_string()),
            },
            cx,
        );
    }

    pub(super) fn native_disk_action(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disk.busy() {
            return;
        }
        let Some(Ok(volume)) = self.disk.volume.clone() else {
            return;
        };
        if self.disk.stale || !volume.actions.contains(&action) {
            return;
        }
        let generation = self.disk.begin(Work::Action(action));
        cx.notify();
        let confirmation = matches!(action, Action::Repair | Action::Unmount).then(|| {
            let detail = if action == Action::Unmount {
                t!("disk.confirm_unmount")
            } else {
                t!("disk.confirm")
            };
            window.prompt(
                PromptLevel::Warning,
                &label(action),
                Some(&detail),
                &[
                    PromptButton::cancel(t!("confirm.cancel").into_owned()),
                    PromptButton::new(label(action)),
                ],
                cx,
            )
        });
        let shell = Arc::clone(&self.services.shell);
        cx.spawn(async move |this, cx| {
            if let Some(answer) = confirmation
                && !matches!(answer.await, Ok(1))
            {
                let _ = this.update(cx, |this, cx| {
                    if this.disk.generation == generation {
                        this.disk.work = None;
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
                            .and_then(|_| shell.refresh_native_disk(&volume).ok())
                            .map(Box::new);
                        Event::Volume {
                            generation,
                            result: Box::new(result),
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
        let mut state = State::default();
        state.begin(Work::Action(Action::Check));
        let current = state.begin(Work::Reading);
        state.handle(Event::Volume {
            generation: current - 1,
            result: Box::new(Err("stale".into())),
            refreshed: None,
        });
        assert!(state.busy());
        assert!(state.message.is_none());
        state.handle(Event::Volume {
            generation: current,
            result: Box::new(Err("current".into())),
            refreshed: None,
        });
        assert!(!state.busy());
        assert_eq!(state.message.as_deref(), Some("current"));
    }
}
