use std::time::Duration;

use arke_platform::macos::clipboard;
use gpui::{App, Global};

pub(crate) struct FileClipboardRevision;

impl Global for FileClipboardRevision {}

pub(crate) fn observe_clipboard(cx: &mut App) {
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
