use std::path::PathBuf;
use std::sync::Arc;

use gpui::{App, ExternalDragPayload, FileDragPaths};

use crate::platform::DropEffect;

pub(crate) struct PromiseTransfer {
    pub(crate) name: String,
    pub(crate) events: flume::Receiver<crate::remote_shell::DropCopy>,
}

pub(crate) struct PromisedDrag {
    pub(crate) payload: ExternalDragPayload,
    pub(crate) transfers: Vec<PromiseTransfer>,
}

pub(crate) fn mtp_drag_payload(
    entries: Vec<(PathBuf, bool)>,
    remotes: Arc<arke_remote::Remotes>,
    cx: &App,
) -> Option<PromisedDrag> {
    if cx.has_global::<crate::explorer::RightDrag>()
        || cx.has_global::<crate::touch_hold::TouchPress>()
        || entries.is_empty()
    {
        return None;
    }
    if !entries.iter().all(|(path, _)| {
        arke_core::remote::RemoteUrl::from_path(path).is_some_and(|url| url.scheme.is_mtp())
    }) {
        return None;
    }
    let mut promises = Vec::new();
    let mut transfers = Vec::new();
    for (source, is_directory) in entries {
        let name = source.file_name()?.to_str()?.to_owned();
        let (events, received) = flume::unbounded();
        let remotes = Arc::clone(&remotes);
        let path = source.clone();
        promises.push(gpui::FilePromise::new(
            source,
            name.clone().into(),
            is_directory,
            move |destination| {
                let progress = Arc::new(crate::platform::types::OpProgress::default());
                let _ = events.send(crate::remote_shell::DropCopy::Started(Arc::clone(
                    &progress,
                )));
                let result = fulfill_promise(&remotes, &path, destination, &progress);
                let reported = result
                    .as_ref()
                    .map(|_| ())
                    .map_err(|error| std::io::Error::other(error.to_string()));
                let _ = events.send(crate::remote_shell::DropCopy::Ended(result));
                reported
            },
        ));
        transfers.push(PromiseTransfer {
            name,
            events: received,
        });
    }
    Some(PromisedDrag {
        payload: ExternalDragPayload::PromisedFiles(promises.into()),
        transfers,
    })
}

fn fulfill_promise(
    remotes: &arke_remote::Remotes,
    source: &std::path::Path,
    destination: &std::path::Path,
    progress: &crate::platform::types::OpProgress,
) -> Result<crate::platform::types::OpOutcome, crate::shell::ShellError> {
    let parent = destination
        .parent()
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let staged = tempfile::Builder::new()
        .prefix(".arkex-promise-")
        .tempdir_in(parent)?;
    let item = staged.path().join("item");
    crate::remote_shell::download_promised_item(remotes, source, &item, progress)?;
    if progress.cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(arke_remote::RemoteError::Cancelled.into());
    }
    arke_platform::macos::fileops::publish_staged_item(&item, destination)?;
    Ok(crate::platform::types::OpOutcome::Done)
}

pub(crate) fn file_drag_payload(
    entries: Vec<(PathBuf, bool)>,
    cx: &App,
) -> Option<ExternalDragPayload> {
    if cx.has_global::<crate::explorer::RightDrag>()
        || cx.has_global::<crate::touch_hold::TouchPress>()
        || entries.is_empty()
        || entries.iter().any(|(path, _)| !super::is_local_path(path))
    {
        return None;
    }
    Some(ExternalDragPayload::Files(FileDragPaths::new(entries)))
}

pub(crate) const fn drop_allows(effect: DropEffect) -> bool {
    matches!(effect, DropEffect::Copy)
}

pub(crate) fn show_drop_effect(effect: Option<DropEffect>) {
    gpui_macos::set_file_drop_acceptance(matches!(effect, Some(DropEffect::Copy)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::types::OpProgress;
    use arke_remote::testing_mtp::{FakeDevices, Node};

    #[test]
    fn promised_files_and_folders_publish_without_replacing_or_removing_sources() {
        let fixture = tempfile::tempdir().unwrap();
        let devices = Arc::new(FakeDevices::default());
        devices.plug(
            "promise",
            "Phone",
            Node::folder([(
                "Internal",
                Node::folder([
                    ("photo.png", Node::file(b"image bytes")),
                    (
                        "folder",
                        Node::folder([
                            ("nested.txt", Node::file(b"nested")),
                            ("empty", Node::file(b"")),
                        ]),
                    ),
                ]),
            )]),
        );
        let remotes = crate::remote_shell::test_remotes_with(devices, fixture.path().join("cache"));
        let output = fixture.path().join("output");
        std::fs::create_dir(&output).unwrap();
        let source = std::path::Path::new("mtp://promise/Internal/photo.png");
        fulfill_promise(
            &remotes,
            source,
            &output.join("photo.png"),
            &OpProgress::default(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(output.join("photo.png")).unwrap(),
            b"image bytes"
        );
        std::fs::write(output.join("photo.png"), b"existing").unwrap();
        assert!(
            fulfill_promise(
                &remotes,
                source,
                &output.join("photo.png"),
                &OpProgress::default()
            )
            .is_err()
        );
        assert_eq!(
            std::fs::read(output.join("photo.png")).unwrap(),
            b"existing"
        );
        fulfill_promise(
            &remotes,
            std::path::Path::new("mtp://promise/Internal/folder"),
            &output.join("folder"),
            &OpProgress::default(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(output.join("folder/nested.txt")).unwrap(),
            b"nested"
        );
        assert_eq!(
            std::fs::metadata(output.join("folder/empty"))
                .unwrap()
                .len(),
            0
        );
        let progress = OpProgress::default();
        progress
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(
            fulfill_promise(&remotes, source, &output.join("cancelled.png"), &progress).is_err()
        );
        assert!(!output.join("cancelled.png").exists());
        assert!(std::fs::read_dir(&output).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".arkex-promise-")
        }));
        assert_eq!(
            remotes
                .stat(&arke_core::remote::RemoteUrl::from_path(source).unwrap())
                .unwrap()
                .size,
            11
        );
    }
}
