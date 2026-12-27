// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! One-shot cloud downloads finish when the provider accepts or rejects each request.

use std::sync::atomic::Ordering;

use arke_core::failure::FailReason;

use super::{
    Arc, Context, Explorer, ItemFailure, OpOutcome, OpProgress, Path, PathBuf, ShellError,
    job_crashed, spawn_thread, t,
};
use crate::explorer::cloud::{CloudDownloads, ScanRevision};
use crate::op_center::OpCenter;
use crate::shell::CloudAction;

const VERB: &str = "op.cloud_download";

enum RequestEvent {
    Failed(ItemFailure),
    Finished(Result<OpOutcome, ShellError>),
}

fn batch_result(
    terminal: Result<OpOutcome, ShellError>,
    failed: Vec<ItemFailure>,
) -> Result<OpOutcome, ShellError> {
    if failed.is_empty() {
        terminal
    } else if matches!(terminal, Ok(OpOutcome::Done)) {
        Err(ShellError::Items { failed })
    } else {
        Err(ShellError::Stopped {
            partial: None,
            failed,
        })
    }
}

fn request_batch(
    paths: Vec<(PathBuf, CloudAction)>,
    progress: &OpProgress,
    request: impl Fn(&Path, &CloudAction) -> Result<(), ShellError>,
    mut failed: impl FnMut(ItemFailure),
) -> OpOutcome {
    progress.set_work_total(paths.len() as u64, false);
    for (path, action) in paths {
        progress.wait_if_paused();
        if progress.cancel.load(Ordering::Relaxed) {
            return OpOutcome::Cancelled;
        }
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| request(&path, &action)));
        match result {
            Ok(Ok(())) => {
                progress.done.fetch_add(1, Ordering::Relaxed);
            }
            Ok(Err(error)) => {
                let detail = match error {
                    ShellError::Unsupported => t!("cloud.unavailable").into_owned(),
                    other => other.to_string(),
                };
                failed(ItemFailure::new(path, FailReason::Other, detail));
            }
            Err(_) => {
                failed(ItemFailure::new(
                    path,
                    FailReason::Other,
                    job_crashed().to_string(),
                ));
                return OpOutcome::Cancelled;
            }
        }
        progress.add_work_done(1);
    }
    OpOutcome::Done
}

impl Explorer {
    pub(in crate::explorer) fn request_cloud_downloads(
        &mut self,
        downloads: CloudDownloads,
        cx: &mut Context<Self>,
    ) {
        let CloudDownloads { revision, items } = downloads;
        let Some((first, _)) = items.first() else {
            return;
        };
        let subject = first
            .file_name()
            .map(|name| (name.to_string_lossy().into_owned(), items.len()));
        let (job, progress) = OpCenter::begin(cx, VERB, subject);
        let (send, receive) = flume::bounded(16);
        if self.current_cloud_scan(revision) && !self.search.mode {
            let shell = Arc::clone(&self.services.shell);
            let progress = Arc::clone(&progress);
            spawn_thread("cloud-download", move || {
                let result = request_batch(
                    items,
                    &progress,
                    |path, action| shell.download_cloud_file(path, action),
                    |failed| {
                        let _ = send.send(RequestEvent::Failed(failed));
                    },
                );
                let _ = send.send(RequestEvent::Finished(Ok(result)));
            });
        } else {
            let _ = send.send(RequestEvent::Finished(Err(std::io::Error::other(
                t!("cloud.unavailable").into_owned(),
            )
            .into())));
        }
        self.follow_cloud_requests(revision, job, progress, receive, cx);
    }

    fn follow_cloud_requests(
        &mut self,
        revision: ScanRevision,
        job: u64,
        progress: Arc<OpProgress>,
        receive: flume::Receiver<RequestEvent>,
        cx: &mut Context<Self>,
    ) {
        self.running.start();
        self.running.progress = Some((Arc::clone(&progress), VERB));
        // Timeout can release the pane while the provider still holds its sender. The
        // subscription belongs to this job alone. Taking it claims the single finish.
        let pending = std::rc::Rc::new(std::cell::Cell::new(None));
        let weak = std::rc::Rc::downgrade(&pending);
        let observed_progress = Arc::clone(&progress);
        pending.set(Some(cx.observe_global::<OpCenter>(move |pane, cx| {
            if !OpCenter::jobs(cx)
                .iter()
                .any(|j| j.id == job && j.running())
                && let Some(pending) = weak.upgrade()
                && pending.take().is_some()
            {
                pane.running.finish(Some(&observed_progress));
                cx.notify();
            }
        })));
        cx.spawn(async move |this, cx| {
            let mut failed = Vec::new();
            let terminal = loop {
                match receive.recv_async().await {
                    Ok(RequestEvent::Failed(item)) => {
                        cx.update(|cx| OpCenter::record_cloud_failure(cx, job, &item));
                        failed.push(item);
                    }
                    Ok(RequestEvent::Finished(outcome)) => break outcome,
                    Err(_) => break Err(job_crashed()),
                }
            };
            let result = batch_result(terminal, failed);
            // Hold progress until finish so the operation center cannot treat a closed
            // pane and a disconnected worker as an orphaned successful job.
            let finish_pane = pending.take().is_some();
            cx.update(|cx| OpCenter::finish(cx, job, VERB, &result));
            if !finish_pane {
                return;
            }
            let count = progress.done.load(Ordering::Relaxed);
            let _ = this.update(cx, |this, cx| {
                this.running.finish(Some(&progress));
                match result {
                    Ok(OpOutcome::Done) if !progress.cancel.load(Ordering::Relaxed) => {
                        this.report_notice(
                            t!("cloud.request_accepted", count = count).into_owned(),
                        );
                    }
                    Ok(_) => {}
                    Err(error) => this.show_op_failure(VERB, &error, None, None, Some(job), cx),
                }
                if this.current_cloud_scan(revision) {
                    this.invalidate_cloud_actions();
                    this.reload(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn cloud_download_timeout_releases_the_open_pane_once(cx: &mut gpui::TestAppContext) {
        let (view, cx, _, dir) = crate::tests::cloud_fixture(cx);
        let start = |pane: &mut Explorer, cx: &mut Context<Explorer>| {
            let revision = pane
                .cloud_downloads(&[(dir.join("a"), false)])
                .unwrap()
                .revision;
            let (job, progress) = OpCenter::begin(cx, VERB, None);
            progress.done.store(1, Ordering::Relaxed);
            let (send, receive) = flume::bounded(16);
            pane.follow_cloud_requests(revision, job, progress, receive, cx);
            (job, send)
        };
        let (first, stalled) = view.update(cx, start);
        let fail = |name: &str| {
            let item = ItemFailure::new(name.into(), FailReason::Other, "offline".into());
            stalled.send(RequestEvent::Failed(item)).unwrap();
        };
        fail("early");
        cx.run_until_parked();
        cx.update(|_, cx| OpCenter::assert_cancel_timeout(cx, first));
        cx.run_until_parked();
        view.update(cx, |pane, _| {
            assert_eq!(pane.running.count(), 0);
            assert!(pane.running.progress.is_none());
        });
        let (second, current) = view.update(cx, start);
        fail("late");
        stalled
            .send(RequestEvent::Finished(Ok(OpOutcome::Done)))
            .unwrap();
        cx.run_until_parked();
        view.update(cx, |pane, cx| {
            let jobs = OpCenter::jobs(cx);
            let old = jobs.iter().find(|job| job.id == first).unwrap();
            assert_eq!(old.state, crate::op_center::JobState::Cancelled);
            assert_eq!(old.done_items(), 1);
            assert_eq!(old.visible_failures().unwrap().lines.len(), 2);
            assert_eq!(pane.running.count(), 1);
            let active = jobs.iter().find(|job| job.id == second).unwrap();
            assert!(active.running());
            assert!(Arc::ptr_eq(
                &pane.running.progress.as_ref().unwrap().0,
                &active.progress
            ));
        });
        current
            .send(RequestEvent::Finished(Ok(OpOutcome::Done)))
            .unwrap();
        cx.run_until_parked();
        view.update(cx, |pane, cx| {
            assert_eq!(pane.running.count(), 0);
            assert!(pane.running.progress.is_none());
            assert!(matches!(
                OpCenter::jobs(cx).last().unwrap().state,
                crate::op_center::JobState::Done { .. }
            ));
        });
    }

    #[gpui::test]
    fn cloud_download_closed_pane_keeps_worker_failure_and_disconnect(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{AppContext as _, Focusable as _};
        let (view, cx, _, dir) = crate::tests::cloud_fixture(cx);
        for end in ["timeout", "late failure", "disconnect", "finish"] {
            let (services, revision) = view.update(cx, |view, _| {
                (
                    view.services.clone(),
                    view.cloud_downloads(&[(dir.join("a"), false)])
                        .unwrap()
                        .revision,
                )
            });
            let pane = cx.update(|window, cx| {
                let pane = cx.new(|cx| {
                    Explorer::new(
                        services,
                        dir.clone(),
                        None,
                        std::time::Instant::now(),
                        window,
                        cx,
                    )
                });
                let focus = view.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
                pane
            });
            let (send, receive) = flume::bounded(16);
            pane.update(cx, |pane, cx| {
                let (job, progress) = OpCenter::begin(cx, VERB, None);
                progress.done.store(1, Ordering::Relaxed);
                pane.follow_cloud_requests(revision, job, progress, receive, cx);
            });
            let weak = pane.downgrade();
            drop(pane);
            cx.run_until_parked();
            assert!(weak.upgrade().is_none());
            let report = |name: &str| {
                let failure = ItemFailure::new(name.into(), FailReason::Other, "offline".into());
                send.send(RequestEvent::Failed(failure)).unwrap();
            };
            report("first");
            let timeout = matches!(end, "timeout" | "late failure");
            if timeout {
                cx.run_until_parked();
                cx.update(|_, cx| {
                    let job = OpCenter::jobs(cx).last().unwrap();
                    let id = job.id;
                    assert!(job.running());
                    assert_eq!(job.done_items(), 1);
                    assert!(
                        job.visible_failures()
                            .expect("first failure during hang")
                            .lines[0]
                            .contains("first")
                    );
                    OpCenter::toggle_failures(cx, id);
                    OpCenter::assert_cancel_timeout(cx, id);
                    let job = OpCenter::jobs(cx).last().unwrap();
                    assert_eq!(job.done_items(), 1);
                    let list = job
                        .visible_failures()
                        .expect("cancelled job still shows failures");
                    assert!(list.open && list.lines.len() == 1 && list.lines[0].contains("first"));
                });
            }
            if end != "timeout" {
                report("second");
            }
            if end != "disconnect" {
                send.send(RequestEvent::Finished(Ok(OpOutcome::Done)))
                    .unwrap();
            }
            drop(send);
            cx.run_until_parked();
            cx.update(|_, cx| {
                let job = OpCenter::jobs(cx).last().unwrap();
                let list = job.visible_failures().unwrap();
                assert_eq!(list.lines.len(), if end == "timeout" { 1 } else { 2 });
                assert!(list.lines[0].contains("first"));
                if end != "timeout" {
                    assert!(list.lines[1].contains("second"));
                }
                if timeout {
                    assert_eq!(job.state, crate::op_center::JobState::Cancelled);
                    assert!(list.open);
                } else {
                    assert!(matches!(job.state, crate::op_center::JobState::Failed(_)));
                }
                assert!(
                    job.detail()
                        .contains(&*t!("cloud.request_accepted", count = 1))
                );
            });
        }
    }

    #[test]
    fn cloud_download_partial_failures_survive_cancellation_and_panic() {
        for stop in ["cancel", "panic", "finish"] {
            let progress = OpProgress::default();
            let paths = ["a", "b", "c", "d"].map(|name| {
                (
                    PathBuf::from(name),
                    crate::shell::CloudAction::DownloadOnce(name.into()),
                )
            });
            let mut failed = Vec::new();
            let outcome = request_batch(
                paths.into(),
                &progress,
                |path, _| match path.to_str().unwrap() {
                    "b" => {
                        if stop == "cancel" {
                            progress.request_cancel();
                        }
                        Err(ShellError::Unsupported)
                    }
                    "c" if stop == "panic" => panic!("provider stopped"),
                    "c" => Err(ShellError::Unsupported),
                    _ => Ok(()),
                },
                |error| failed.push(error),
            );
            let result = batch_result(Ok(outcome), failed);
            let failed = match (stop, result) {
                ("finish", Err(ShellError::Items { failed }))
                | ("panic" | "cancel", Err(ShellError::Stopped { failed, .. })) => failed,
                (_, other) => panic!("unexpected result {other:?}"),
            };
            assert_eq!(
                failed.iter().map(ItemFailure::name).collect::<Vec<_>>(),
                if stop == "cancel" {
                    vec!["b"]
                } else {
                    vec!["b", "c"]
                }
            );
            assert_eq!(
                progress.done.load(std::sync::atomic::Ordering::Relaxed),
                if stop == "finish" { 2 } else { 1 }
            );
        }
    }
}
