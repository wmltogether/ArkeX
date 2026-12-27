// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::time::Duration;

use arke_platform::macos::clipboard;
use gpui::{App, Global};

pub(crate) struct FileClipboardRevision;

impl Global for FileClipboardRevision {}

pub(crate) fn observe_clipboard(cx: &mut App) {
    observe_transfers(cx);
    let task = cx.spawn(async move |cx| {
        let mut previous = None;
        loop {
            let active = cx.update(|cx| cx.active_window().is_some());
            if active {
                let status = cx
                    .background_executor()
                    .spawn(async { clipboard::general().refresh() })
                    .await;
                if previous != Some(status) {
                    previous = Some(status);
                    cx.update(|cx| cx.set_global(FileClipboardRevision));
                }
            }
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
        }
    });
    let mut task = Some(task);
    cx.on_app_quit(move |_| {
        drop(task.take());
        async {}
    })
    .detach();
}

pub(crate) fn run_file_handoff_host(args: &[String]) -> Option<std::process::ExitCode> {
    use arke_platform::macos::file_handoff;
    if args.get(1).map(String::as_str) != Some(file_handoff::HOST_ARG) {
        return None;
    }
    Some(args.get(2).map_or(
        std::process::ExitCode::FAILURE,
        |socket| match file_handoff::run_host(std::path::Path::new(socket)) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(_) => std::process::ExitCode::FAILURE,
        },
    ))
}

fn transfers() -> &'static (
    flume::Sender<super::drag::PromiseTransfer>,
    flume::Receiver<super::drag::PromiseTransfer>,
) {
    static TRANSFERS: std::sync::OnceLock<(
        flume::Sender<super::drag::PromiseTransfer>,
        flume::Receiver<super::drag::PromiseTransfer>,
    )> = std::sync::OnceLock::new();
    TRANSFERS.get_or_init(flume::unbounded)
}

fn observe_transfers(cx: &mut App) {
    let receive = transfers().1.clone();
    cx.spawn(async move |cx| {
        while let Ok(transfer) = receive.recv_async().await {
            cx.spawn(async move |cx| {
                use crate::remote_shell::DropCopy;
                let Ok(DropCopy::Started(progress)) = transfer.events.recv_async().await else {
                    return;
                };
                let job = cx.update(|cx| {
                    crate::op_center::OpCenter::begin_with(
                        cx,
                        "op.copy",
                        Some((transfer.name, 1)),
                        progress,
                    )
                });
                let result = match transfer.events.recv_async().await {
                    Ok(DropCopy::Ended(result)) => result,
                    _ => Err(std::io::Error::other("File handoff worker stopped").into()),
                };
                cx.update(|cx| crate::op_center::OpCenter::finish(cx, job, "op.copy", &result));
            })
            .detach();
        }
    })
    .detach();
}

pub(super) fn write_remote(
    items: &std::sync::Arc<crate::remote_shell::RemoteItems>,
) -> Result<u32, crate::shell::ShellError> {
    use arke_platform::macos::file_handoff;
    use std::sync::Arc;
    debug_assert!(
        !arke_core::fs::is_ui_thread(),
        "remote clipboard writes must run off the UI thread"
    );
    let cache = items.remotes.cache_dir().join("staged");
    std::fs::create_dir_all(&cache)?;
    let directory = tempfile::Builder::new()
        .prefix("clipboard-")
        .tempdir_in(cache)?;
    let root = directory.path().to_owned();
    let offered = offered_files(&items.sources, &root)?;
    let files = offered.clone();
    let sources = Arc::clone(items);
    let directory = parking_lot::Mutex::new(Some(directory));
    let completed = parking_lot::Mutex::new(vec![false; files.len()]);
    let executable = std::env::current_exe()?;
    let sequence = file_handoff::publish(&executable, offered, None, move |index| {
        let file = files.get(index).ok_or(std::io::ErrorKind::InvalidInput)?;
        if file.ready || completed.lock()[index] {
            return Ok(());
        }
        let progress = Arc::new(crate::platform::types::OpProgress::default());
        let (send, receive) = flume::unbounded();
        let name = file
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let _ = transfers().0.send(super::drag::PromiseTransfer {
            name,
            events: receive,
        });
        let _ = send.send(crate::remote_shell::DropCopy::Started(Arc::clone(
            &progress,
        )));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::drag::fulfill_promise(&sources, &sources.sources[index], &file.path, &progress)
        }))
        .unwrap_or_else(|_| Err(std::io::Error::other("Clipboard transfer failed").into()));
        let reported = result
            .as_ref()
            .map(|_| ())
            .map_err(|error| std::io::Error::other(error.to_string()));
        if reported.is_ok() {
            completed.lock()[index] = true;
            // A path-only consumer gives no read-completion callback. Keep published files in
            // the same staged cache used by ordinary remote clipboard/open operations.
            let finished_directory = directory.lock().take();
            if let Some(directory) = finished_directory {
                let _ = directory.keep();
            }
        }
        let result =
            if result.is_err() && progress.cancel.load(std::sync::atomic::Ordering::Acquire) {
                Ok(crate::platform::types::OpOutcome::Cancelled)
            } else {
                result
            };
        let _ = send.send(crate::remote_shell::DropCopy::Ended(result));
        reported
    })?;
    clipboard::general().adopt_file_write(sequence, items.cut)?;
    Ok(sequence)
}

fn offered_files(
    sources: &[std::path::PathBuf],
    root: &std::path::Path,
) -> Result<Vec<arke_platform::macos::file_handoff::OfferedFile>, std::io::Error> {
    use arke_platform::macos::file_handoff::OfferedFile;
    let mut offered = Vec::new();
    for (index, source) in sources.iter().enumerate() {
        if arke_core::site::off_disk(source) {
            let name = super::drag::handoff_name(source)
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
            arke_core::path::validate_posix_file_name(&name)
                .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
            let parent = root.join(index.to_string());
            std::fs::create_dir(&parent)?;
            offered.push(OfferedFile {
                path: parent.join(name),
                ready: false,
            });
        } else {
            offered.push(OfferedFile {
                path: source.clone(),
                ready: true,
            });
        }
    }
    Ok(offered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn archive_and_remote_offers_defer_real_paths_while_local_paths_stay_ready() {
        let fixture = tempfile::tempdir().unwrap();
        let packed = arke_core::archive_path::ArchivePath::new(
            &fixture.path().join("cold.zip"),
            "folder/item.txt",
        )
        .unwrap()
        .to_path();
        let local = fixture.path().join("local.txt");
        let remote = PathBuf::from("ptp://camera/DCIM/photo.jpg");
        let offered = offered_files(&[local.clone(), packed, remote], fixture.path()).unwrap();
        assert_eq!(offered.len(), 3);
        assert_eq!(offered[0].path, local);
        assert!(offered[0].ready);
        assert_eq!(offered[1].path, fixture.path().join("1/item.txt"));
        assert_eq!(offered[2].path, fixture.path().join("2/photo.jpg"));
        assert!(offered[1..].iter().all(|file| !file.ready
            && !arke_core::site::off_disk(&file.path)
            && !file.path.exists()));
        assert!(offered_files(&[PathBuf::from("archive://invalid")], fixture.path()).is_err());
    }
}
