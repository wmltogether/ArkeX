// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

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

pub(crate) fn promised_drag_payload(
    entries: Vec<(PathBuf, bool)>,
    items: Arc<crate::remote_shell::RemoteItems>,
    cx: &App,
) -> Option<PromisedDrag> {
    if cx.has_global::<crate::explorer::RightDrag>()
        || cx.has_global::<crate::touch_hold::TouchPress>()
        || entries.is_empty()
    {
        return None;
    }
    if !entries.iter().all(|(path, _)| {
        !matches!(
            arke_core::site::site_of(path),
            arke_core::site::Site::Unknown
        )
    }) {
        return None;
    }
    let mut promises = Vec::new();
    let mut transfers = Vec::new();
    for (source, is_directory) in entries {
        let name = handoff_name(&source)?;
        arke_core::path::validate_posix_file_name(&name).ok()?;
        let (events, received) = flume::unbounded();
        let items = Arc::clone(&items);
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
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    fulfill_promise(&items, &path, destination, &progress)
                }))
                .unwrap_or_else(|_| {
                    Err(std::io::Error::other("File promise worker failed").into())
                });
                let reported = result
                    .as_ref()
                    .map(|_| ())
                    .map_err(|error| std::io::Error::other(error.to_string()));
                let result = if result.is_err()
                    && progress.cancel.load(std::sync::atomic::Ordering::Acquire)
                {
                    Ok(crate::platform::types::OpOutcome::Cancelled)
                } else {
                    result
                };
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

pub(super) fn fulfill_promise(
    items: &crate::remote_shell::RemoteItems,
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
    match arke_core::site::site_of(source) {
        arke_core::site::Site::Disk => {
            arke_platform::macos::fileops::copy_to_staging(source, &item, progress)?;
        }
        arke_core::site::Site::Server(_) | arke_core::site::Site::Archive(_) => {
            items.materialize(source, &item, progress)?;
        }
        arke_core::site::Site::Unknown => {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound).into());
        }
    }
    if progress.cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(arke_remote::RemoteError::Cancelled.into());
    }
    arke_platform::macos::fileops::publish_staged_item(&item, destination)?;
    Ok(crate::platform::types::OpOutcome::Done)
}

/// The offered name from the locator alone; never reads archive or filesystem metadata.
pub(super) fn handoff_name(path: &std::path::Path) -> Option<String> {
    use arke_core::site::{Site, site_of};
    match site_of(path) {
        Site::Disk => path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        Site::Server(url) => url.name().map(str::to_owned),
        Site::Archive(place) => Some(place.name()),
        Site::Unknown => None,
    }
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

    #[gpui::test]
    fn all_remote_protocols_and_mixed_local_items_offer_native_promises(
        cx: &mut gpui::TestAppContext,
    ) {
        let remotes = crate::remote_shell::test_remotes();
        cx.update(|cx| {
            let entries = [
                ("sftp://u@host/notes.txt", "notes.txt"),
                ("https://u@host/dav/report.pdf", "report.pdf"),
                ("smb://u@host/Share/100%25%20done.txt", "100% done.txt"),
                ("mtp://phone/Internal/photo.png", "photo.png"),
                ("ptp://camera/DCIM/ptp.jpg", "ptp.jpg"),
                ("afc://iphone/DCIM/afc.heic", "afc.heic"),
                ("ftp://host/export/file.txt", "file.txt"),
                ("archive:///missing.zip!/cold.txt", "cold.txt"),
                ("/tmp/local.txt", "local.txt"),
            ];
            let offered = promised_drag_payload(
                entries
                    .iter()
                    .map(|(path, _)| (PathBuf::from(path), false))
                    .collect(),
                crate::remote_shell::RemoteItems::new(
                    remotes,
                    entries
                        .iter()
                        .map(|(path, _)| PathBuf::from(path))
                        .collect(),
                    false,
                ),
                cx,
            )
            .unwrap();
            let ExternalDragPayload::PromisedFiles(promises) = offered.payload else {
                panic!("native promises");
            };
            assert_eq!(
                promises
                    .iter()
                    .map(|promise| promise.name.as_ref())
                    .collect::<Vec<_>>(),
                entries.iter().map(|(_, name)| *name).collect::<Vec<_>>()
            );
            assert_eq!(offered.transfers.len(), entries.len());
        });
    }

    #[test]
    fn archive_promises_extract_into_private_staging_and_never_replace() {
        let fixture = tempfile::tempdir().unwrap();
        let (items, source) = crate::remote_shell::tests::archive_items(fixture.path());
        let output = fixture.path().join("exported");
        let progress = OpProgress::default();
        fulfill_promise(&items, &source, &output, &progress).unwrap();
        assert_eq!(
            std::fs::read(output.join("budget_2026_.txt")).unwrap(),
            b"archive fixture"
        );
        assert!(output.join("empty").is_dir());
        assert!(progress.bytes.load(std::sync::atomic::Ordering::Relaxed) > 0);
        assert!(fulfill_promise(&items, &source, &output, &OpProgress::default()).is_err());
        let single = arke_core::archive_path::ArchivePath::new(
            &fixture.path().join("fixture.zip"),
            "single.txt",
        )
        .unwrap()
        .to_path();
        fulfill_promise(
            &items,
            &single,
            &fixture.path().join("single-copy.txt"),
            &OpProgress::default(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(fixture.path().join("single-copy.txt")).unwrap(),
            b"single fixture"
        );
        let cancelled = OpProgress::default();
        cancelled
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(
            fulfill_promise(
                &items,
                &single,
                &fixture.path().join("cancelled"),
                &cancelled
            )
            .is_err()
        );
        assert!(!fixture.path().join("cancelled").exists());
        let missing = arke_core::archive_path::ArchivePath::new(
            &fixture.path().join("missing.zip"),
            "missing.txt",
        )
        .unwrap()
        .to_path();
        assert!(
            fulfill_promise(
                &items,
                &missing,
                &fixture.path().join("missing"),
                &OpProgress::default()
            )
            .is_err()
        );
        assert!(!fixture.path().join("missing").exists());
        assert!(std::fs::read_dir(fixture.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".arkex-promise-")
        }));
        assert!(fixture.path().join("fixture.zip").is_file());
    }

    #[test]
    fn mixed_batch_local_items_copy_through_native_staging_without_replacing_sources() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("source");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("資料.txt"), b"local fixture").unwrap();
        let target = folder.path().join("copy");
        fulfill_promise(
            &crate::remote_shell::RemoteItems::new(
                crate::remote_shell::test_remotes(),
                Vec::new(),
                false,
            ),
            &source,
            &target,
            &OpProgress::default(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(target.join("資料.txt")).unwrap(),
            b"local fixture"
        );
        assert_eq!(
            std::fs::read(source.join("資料.txt")).unwrap(),
            b"local fixture"
        );
        assert!(
            fulfill_promise(
                &crate::remote_shell::RemoteItems::new(
                    crate::remote_shell::test_remotes(),
                    Vec::new(),
                    false
                ),
                &source,
                &target,
                &OpProgress::default()
            )
            .is_err()
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one owned device fixture checks file and folder publication, collision and cancellation together"
    )]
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
                    ("budget:2026?.txt", Node::file(b"POSIX filename")),
                    (
                        "folder",
                        Node::folder([
                            ("nested.txt", Node::file(b"nested")),
                            ("budget:2026?.txt", Node::file(b"POSIX filename")),
                            ("trailing.", Node::file(b"trailing dot")),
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
            &crate::remote_shell::RemoteItems::new(
                Arc::clone(&remotes),
                vec![source.to_owned()],
                false,
            ),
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
                &crate::remote_shell::RemoteItems::new(
                    Arc::clone(&remotes),
                    vec![source.to_owned()],
                    false
                ),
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
            &crate::remote_shell::RemoteItems::new(Arc::clone(&remotes), Vec::new(), false),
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
            std::fs::read(output.join("folder/budget:2026?.txt")).unwrap(),
            b"POSIX filename"
        );
        assert_eq!(
            std::fs::read(output.join("folder/trailing.")).unwrap(),
            b"trailing dot"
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
            fulfill_promise(
                &crate::remote_shell::RemoteItems::new(Arc::clone(&remotes), Vec::new(), false),
                source,
                &output.join("cancelled.png"),
                &progress
            )
            .is_err()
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
