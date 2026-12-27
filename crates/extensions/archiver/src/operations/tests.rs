// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "owned archive fixtures and observable session outcomes"
)]

use super::*;
use crate::*;
use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use std::time::{Duration, Instant};

fn open(path: &Path) -> ArchiverSession {
    ArchiverSession::open(OpenRequest {
        target: path.to_path_buf(),
        locale: "en".into(),
        contribution: "arkex-plugin-archiver:archive".into(),
        cache_dir: path.parent().unwrap().join("owned-extension-cache"),
        local_time: |_| None,
    })
    .unwrap()
}

fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, body) in entries {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(body).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    std::fs::write(path, zip_bytes(entries)).unwrap();
}

fn zip_contents(path: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut archive = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
    (0..archive.len())
        .filter_map(|index| {
            let mut entry = archive.by_index(index).unwrap();
            if entry.is_dir() {
                return None;
            }
            let name = entry.name().unwrap().into_owned();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            Some((name, bytes))
        })
        .collect()
}

fn write_tar(path: &Path, entries: &[(&str, &[u8])]) {
    let mut file = File::create(path).unwrap();
    for (name, body) in entries {
        assert!(name.len() < 100);
        let mut header = [0_u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        header[124..136].copy_from_slice(format!("{:011o}\0", body.len()).as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].fill(b' ');
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let checksum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
        header[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
        file.write_all(&header).unwrap();
        file.write_all(body).unwrap();
        let padding = (512 - body.len() % 512) % 512;
        file.write_all(&vec![0; padding]).unwrap();
    }
    file.write_all(&[0; 1024]).unwrap();
}

fn id(session: &ArchiverSession, path: &str) -> u64 {
    *session
        .path_to_id
        .get(path)
        .unwrap_or_else(|| panic!("archive entry {path} is listed"))
}

fn select(session: &mut ArchiverSession, paths: &[&str]) {
    let items = paths.iter().map(|path| id(session, path)).collect();
    session.command(UiCommand::SelectMany {
        control: "files".into(),
        items,
    });
}

fn action(session: &mut ArchiverSession, name: &str) {
    session.command(UiCommand::Toolbar { id: name.into() });
}

fn answer(session: &mut ArchiverSession, choice: Option<&str>, input: Option<&str>) {
    let prompt = session.prompt.as_ref().expect("session asks a question");
    session.command(UiCommand::Prompt {
        id: prompt.id.clone(),
        answer: choice.map(str::to_owned),
        input: input.map(str::to_owned),
    });
}

fn finish(session: &mut ArchiverSession) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while session.job.is_some() {
        assert!(
            Instant::now() < deadline,
            "archive job reaches a terminal state"
        );
        assert!(session.poll().is_some());
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(session.poll().is_none());
    assert!(session.view().progress.is_none());
}

fn fixture(name: &str, destination: &Path) -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../core/src/archive/tests/fixtures")
        .join(name);
    let target = destination.join(name);
    std::fs::copy(source, &target).unwrap();
    target
}

#[test]
fn detected_kind_controls_selected_export_with_a_misleading_suffix() {
    let dir = tempfile::tempdir().unwrap();
    for (name, kind, tar) in [
        ("tar-renamed.zip", ArchiveKind::Tar, true),
        ("zip-renamed.tar", ArchiveKind::Zip, false),
    ] {
        let target = dir.path().join(name);
        if tar {
            write_tar(&target, &[("docs/a.txt", b"archive payload")]);
        } else {
            write_zip(&target, &[("docs/a.txt", b"archive payload")]);
        }
        let mut session = open(&target);
        assert_eq!(session.kind, kind);
        let selected = id(&session, "docs/a.txt");
        let destination = dir.path().join(format!("{name}.exported"));
        session.export(&[selected], &destination).unwrap();
        assert_eq!(std::fs::read(destination).unwrap(), b"archive payload");
    }
}

#[test]
fn non_zip_multiple_selection_extracts_and_exports_files_and_folders() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("selected.tar");
    write_tar(
        &target,
        &[
            ("docs/a.txt", b"one"),
            ("docs/deep/b.txt", b"two"),
            ("c.txt", b"three"),
            ("unselected.txt", b"keep"),
        ],
    );
    let mut session = open(&target);
    select(&mut session, &["docs", "c.txt"]);
    let destination = dir.path().join("extracted");
    session.command(UiCommand::Export {
        id: "extract_selected".into(),
        destination: destination.clone(),
    });
    finish(&mut session);
    assert!(session.prompt.is_none());
    assert_eq!(
        std::fs::read(destination.join("docs/a.txt")).unwrap(),
        b"one"
    );
    assert_eq!(
        std::fs::read(destination.join("docs/deep/b.txt")).unwrap(),
        b"two"
    );
    assert_eq!(std::fs::read(destination.join("c.txt")).unwrap(), b"three");
    assert!(!destination.join("unselected.txt").exists());
    let export = dir.path().join("promised-selection");
    session
        .export(&[id(&session, "docs"), id(&session, "c.txt")], &export)
        .unwrap();
    assert_eq!(
        std::fs::read(export.join("docs/deep/b.txt")).unwrap(),
        b"two"
    );
    assert_eq!(std::fs::read(export.join("c.txt")).unwrap(), b"three");
}

#[test]
fn password_prompt_retries_the_original_open_and_ignores_late_cancelled_answers() {
    let dir = tempfile::tempdir().unwrap();
    let target = fixture("aes.zip", dir.path());
    let mut session = open(&target);
    let selected = id(&session, "a.txt");
    session.command(UiCommand::Activate {
        control: "files".into(),
        item: selected,
    });
    finish(&mut session);
    assert!(session.prompt.as_ref().unwrap().id.starts_with("password:"));
    assert!(
        session
            .prompt
            .as_ref()
            .unwrap()
            .input
            .as_ref()
            .unwrap()
            .secret
    );
    answer(
        &mut session,
        Some("confirm"),
        Some("incorrect-owned-fixture-password"),
    );
    finish(&mut session);
    assert_eq!(
        session.prompt.as_ref().unwrap().message,
        session.text("preview.password_wrong")
    );
    answer(&mut session, Some("confirm"), Some("secret"));
    finish(&mut session);
    assert!(session.prompt.is_none());
    let request = session.request.as_ref().unwrap();
    let HostAction::Open(paths) = &request.action else {
        panic!("opening asks the host to open a materialized file");
    };
    assert_eq!(paths.len(), 1);
    assert_eq!(
        std::fs::read(&paths[0]).unwrap(),
        b"Arke reads this back unchanged. ".repeat(500)
    );

    let mut cancelled = open(&target);
    let selected = id(&cancelled, "a.txt");
    cancelled.command(UiCommand::Activate {
        control: "files".into(),
        item: selected,
    });
    finish(&mut cancelled);
    let cancelled_prompt = cancelled.prompt.as_ref().unwrap().id.clone();
    answer(&mut cancelled, None, None);
    cancelled.command(UiCommand::Prompt {
        id: cancelled_prompt,
        answer: Some("confirm".into()),
        input: Some("secret".into()),
    });
    assert!(cancelled.pending.is_none());
    assert!(cancelled.job.is_none());
    assert!(cancelled.request.is_none());
    assert!(cancelled.password.is_none());
}

#[test]
fn encrypted_header_listing_can_be_unlocked_without_reopening_the_window() {
    let dir = tempfile::tempdir().unwrap();
    let target = fixture("aes.7z", dir.path());
    let mut session = open(&target);
    assert!(session.tree.is_none());
    assert!(session.prompt.as_ref().unwrap().id.starts_with("password:"));
    answer(
        &mut session,
        Some("confirm"),
        Some("incorrect-owned-fixture-password"),
    );
    assert_eq!(
        session.prompt.as_ref().unwrap().message,
        session.text("preview.password_wrong")
    );
    answer(&mut session, Some("confirm"), Some("secret"));
    assert!(session.prompt.is_none());
    assert!(session.tree.is_some());
    assert!(session.path_to_id.contains_key("a.txt"));
}

#[test]
fn nested_archive_activation_requests_generic_host_open_of_complete_local_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("outer.zip");
    let nested = zip_bytes(&[("inside.txt", b"nested contents")]);
    write_zip(&target, &[("inner.zip", &nested)]);
    let mut session = open(&target);
    let inner = id(&session, "inner.zip");
    session.command(UiCommand::Activate {
        control: "files".into(),
        item: inner,
    });
    finish(&mut session);
    let request = session.request.clone().unwrap();
    let HostAction::Open(paths) = &request.action else {
        panic!("nested archive uses the generic host opening route");
    };
    assert_eq!(paths.len(), 1);
    assert_eq!(std::fs::read(&paths[0]).unwrap(), nested);
    assert_eq!(zip_contents(&paths[0])["inside.txt"], b"nested contents");
    session.command(UiCommand::HostResult {
        id: request.id + 1,
        result: Ok(HostReply::Opened),
    });
    assert_eq!(session.request.as_ref().unwrap().id, request.id);
    session.command(UiCommand::HostResult {
        id: request.id,
        result: Ok(HostReply::Opened),
    });
    assert!(session.request.is_none());
    assert!(
        paths[0].is_file(),
        "published resources outlive request acknowledgement"
    );
}

#[test]
fn zip_conflict_choice_is_atomic_and_undo_follows_the_shared_engine_contract() {
    for choice in ["replace", "skip"] {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("conflicts.zip");
        write_zip(
            &target,
            &[
                ("existing.txt", b"original"),
                ("untouched.txt", b"untouched"),
            ],
        );
        let original_bytes = std::fs::read(&target).unwrap();
        let existing = dir.path().join("existing.txt");
        let added = dir.path().join("added.txt");
        std::fs::write(&existing, b"replacement").unwrap();
        std::fs::write(&added, b"new content").unwrap();
        let mut session = open(&target);
        assert!(
            session
                .import(&[existing.clone(), added], None)
                .unwrap()
                .pending
        );
        finish(&mut session);
        assert!(session.prompt.as_ref().unwrap().id.starts_with("conflict:"));
        assert_eq!(
            std::fs::read(&target).unwrap(),
            original_bytes,
            "the failed batch never publishes half its changes"
        );
        answer(&mut session, Some(choice), None);
        finish(&mut session);
        let contents = zip_contents(&target);
        assert_eq!(
            contents["existing.txt"],
            if choice == "replace" {
                &b"replacement"[..]
            } else {
                &b"original"[..]
            }
        );
        assert_eq!(contents["added.txt"], b"new content");
        assert_eq!(contents["untouched.txt"], b"untouched");
        assert_eq!(std::fs::read(&existing).unwrap(), b"replacement");
        session.command(UiCommand::Context {
            control: "folders".into(),
            item: ROOT_ID,
        });
        let menu = session.view().context_menu.unwrap();
        let undo = menu.items.iter().find(|item| item.id == "undo").unwrap();
        assert_eq!(
            undo.enabled,
            choice == "skip",
            "replacement has no inverse in the shared engine"
        );
        action(&mut session, "undo");
        finish(&mut session);
        if choice == "skip" {
            assert_eq!(
                zip_contents(&target),
                BTreeMap::from([
                    ("existing.txt".into(), b"original".to_vec()),
                    ("untouched.txt".into(), b"untouched".to_vec())
                ])
            );
        } else {
            assert_eq!(
                zip_contents(&target),
                contents,
                "an unavailable undo cannot pretend to restore replaced bytes"
            );
        }
    }
}

#[test]
fn a_change_rejects_a_stale_archive_stamp_without_overwriting_external_content() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("concurrent.zip");
    write_zip(&target, &[("a.txt", b"old")]);
    let mut session = open(&target);
    select(&mut session, &["a.txt"]);
    action(&mut session, "rename");
    write_zip(
        &target,
        &[("external.txt", b"external replacement is longer")],
    );
    let replacement = std::fs::read(&target).unwrap();
    answer(&mut session, Some("confirm"), Some("renamed.txt"));
    finish(&mut session);
    assert!(session.notice.is_some());
    assert_eq!(std::fs::read(target).unwrap(), replacement);
}

#[test]
fn same_window_cut_moves_only_after_matching_clipboard_acknowledgement() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("cut.zip");
    write_zip(
        &target,
        &[("a.txt", b"move me"), ("destination/keep.txt", b"keep")],
    );
    let mut session = open(&target);
    select(&mut session, &["a.txt"]);
    action(&mut session, "cut");
    finish(&mut session);
    let copied = session.request.clone().unwrap();
    let HostAction::Copy(paths) = copied.action else {
        panic!("cut first publishes local copies");
    };
    assert!(zip_contents(&target).contains_key("a.txt"));
    session.command(UiCommand::HostResult {
        id: copied.id,
        result: Ok(HostReply::Copied(42)),
    });
    let destination = id(&session, "destination");
    session.command(UiCommand::Select {
        control: "folders".into(),
        item: destination,
    });
    action(&mut session, "paste");
    let paste = session.request.as_ref().unwrap().id;
    assert!(matches!(
        session.request.as_ref().unwrap().action,
        HostAction::ReadClipboard
    ));
    assert!(zip_contents(&target).contains_key("a.txt"));
    session.command(UiCommand::HostResult {
        id: paste,
        result: Ok(HostReply::Clipboard {
            paths,
            cut: false,
            sequence: 42,
        }),
    });
    finish(&mut session);
    let contents = zip_contents(&target);
    assert!(!contents.contains_key("a.txt"));
    assert_eq!(contents["destination/a.txt"], b"move me");
    assert_eq!(contents["destination/keep.txt"], b"keep");
    action(&mut session, "undo");
    finish(&mut session);
    assert_eq!(zip_contents(&target)["a.txt"], b"move me");
}

#[test]
fn overlapping_copy_selection_never_publishes_a_nonexistent_host_path() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("overlap.zip");
    write_zip(&target, &[("docs/a.txt", b"one"), ("docs/b.txt", b"two")]);
    let mut session = open(&target);
    select(&mut session, &["docs", "docs/a.txt"]);
    action(&mut session, "copy");
    finish(&mut session);
    let HostAction::Copy(paths) = &session.request.as_ref().unwrap().action else {
        panic!("copy publishes materialized resources");
    };
    assert!(
        paths.iter().all(|path| path.exists()),
        "every published path must have been extracted: {paths:?}"
    );
}

#[test]
fn cancelled_and_panicking_workers_both_reach_terminal_poll_states() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("jobs.zip");
    write_zip(&target, &[("a.txt", b"a")]);
    let mut session = open(&target);
    session
        .spawn_job(Pending::Reload, |cancel, _, _| {
            while !cancel.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(JobOutcome::Cancelled)
        })
        .unwrap();
    assert!(session.cancel());
    finish(&mut session);
    assert_eq!(
        session.notice.as_deref(),
        Some(session.text("preview.cancelled").as_str())
    );
    session
        .spawn_job(Pending::Reload, |_, _, _| panic!("owned worker failure"))
        .unwrap();
    finish(&mut session);
    assert_eq!(
        session.notice.as_deref(),
        Some(session.text("preview.extract_failed").as_str())
    );
}

#[test]
fn materialization_keeps_equal_leaf_names_as_distinct_complete_resources() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("same-names.tar");
    write_tar(
        &target,
        &[("left/same.txt", b"left"), ("right/same.txt", b"right")],
    );
    let mut session = open(&target);
    select(&mut session, &["left/same.txt", "right/same.txt"]);
    action(&mut session, "copy");
    finish(&mut session);
    let HostAction::Copy(paths) = &session.request.as_ref().unwrap().action else {
        panic!("copy publishes complete resources");
    };
    assert_eq!(paths.len(), 2);
    assert_ne!(paths[0], paths[1]);
    let mut bodies: Vec<_> = paths
        .iter()
        .map(|path| std::fs::read(path).unwrap())
        .collect();
    bodies.sort();
    assert_eq!(bodies, [b"left".to_vec(), b"right".to_vec()]);
}

#[test]
fn undo_walks_multiple_committed_changes_and_external_reload_invalidates_history() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("undo.zip");
    write_zip(&target, &[("original.txt", b"original")]);
    let mut session = open(&target);
    for name in ["first.txt", "second.txt"] {
        action(&mut session, "new_file");
        answer(&mut session, Some("confirm"), Some(name));
        finish(&mut session);
    }
    assert_eq!(zip_contents(&target).len(), 3);
    action(&mut session, "undo");
    finish(&mut session);
    assert!(zip_contents(&target).contains_key("first.txt"));
    assert!(!zip_contents(&target).contains_key("second.txt"));
    action(&mut session, "undo");
    finish(&mut session);
    assert_eq!(
        zip_contents(&target),
        BTreeMap::from([("original.txt".into(), b"original".to_vec())])
    );
    action(&mut session, "new_folder");
    answer(&mut session, Some("confirm"), Some("temporary"));
    finish(&mut session);
    write_zip(
        &target,
        &[("external.txt", b"an external change invalidates local undo")],
    );
    session.refresh();
    let externally_changed = std::fs::read(&target).unwrap();
    action(&mut session, "undo");
    finish(&mut session);
    assert_eq!(std::fs::read(&target).unwrap(), externally_changed);
}

#[test]
fn delayed_edit_prompt_cannot_retarget_entries_after_an_external_reload() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("pending-edit.zip");
    write_zip(&target, &[("a.txt", b"the original selection")]);
    let mut session = open(&target);
    select(&mut session, &["a.txt"]);
    action(&mut session, "rename");
    let pending_prompt = session.prompt.as_ref().unwrap().id.clone();
    write_zip(&target, &[("b.txt", b"an unrelated replacement entry")]);
    let replacement = std::fs::read(&target).unwrap();
    session.refresh();
    session.command(UiCommand::Prompt {
        id: pending_prompt,
        answer: Some("confirm".into()),
        input: Some("renamed.txt".into()),
    });
    finish(&mut session);
    assert_eq!(std::fs::read(&target).unwrap(), replacement);
    assert_eq!(
        zip_contents(&target)["b.txt"],
        b"an unrelated replacement entry"
    );
}

#[test]
fn multiple_promised_exports_keep_equal_leaf_names_without_losing_either_file() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("promised-collisions.tar");
    write_tar(
        &target,
        &[("left/same.txt", b"left"), ("right/same.txt", b"right")],
    );
    let mut session = open(&target);
    let selected = [
        id(&session, "left/same.txt"),
        id(&session, "right/same.txt"),
    ];
    let destination = dir.path().join("promised-batch");
    session.export(&selected, &destination).unwrap();
    let mut pending = vec![destination];
    let mut bodies = Vec::new();
    while let Some(folder) = pending.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                bodies.push(std::fs::read(path).unwrap());
            }
        }
    }
    bodies.sort();
    assert_eq!(bodies, [b"left".to_vec(), b"right".to_vec()]);
}

#[test]
fn a_different_clipboard_sequence_imports_external_cut_as_a_copy() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("external-cut.zip");
    write_zip(
        &target,
        &[
            ("a.txt", b"archive original"),
            ("destination/keep.txt", b"keep"),
        ],
    );
    let external = dir.path().join("external.txt");
    std::fs::write(&external, b"external original").unwrap();
    let mut session = open(&target);
    select(&mut session, &["a.txt"]);
    action(&mut session, "cut");
    finish(&mut session);
    let cut_request = session.request.as_ref().unwrap().id;
    session.command(UiCommand::HostResult {
        id: cut_request,
        result: Ok(HostReply::Copied(42)),
    });
    let destination = id(&session, "destination");
    session.command(UiCommand::Select {
        control: "folders".into(),
        item: destination,
    });
    action(&mut session, "paste");
    let paste_request = session.request.as_ref().unwrap().id;
    session.command(UiCommand::HostResult {
        id: paste_request,
        result: Ok(HostReply::Clipboard {
            paths: vec![external.clone()],
            cut: true,
            sequence: 43,
        }),
    });
    assert!(
        session
            .prompt
            .as_ref()
            .unwrap()
            .id
            .starts_with("external_cut:")
    );
    assert!(!zip_contents(&target).contains_key("destination/external.txt"));
    answer(&mut session, Some("confirm"), None);
    finish(&mut session);
    let contents = zip_contents(&target);
    assert_eq!(contents["a.txt"], b"archive original");
    assert_eq!(contents["destination/external.txt"], b"external original");
    assert_eq!(std::fs::read(external).unwrap(), b"external original");
}

#[test]
fn password_unlock_preserves_the_complete_multiple_selection() {
    let dir = tempfile::tempdir().unwrap();
    let encrypted_fixture = fixture("aes.zip", dir.path());
    let target = dir.path().join("mixed-password.zip");
    let mut source = zip::ZipArchive::new(File::open(encrypted_fixture).unwrap()).unwrap();
    let mut writer = zip::ZipWriter::new(File::create(&target).unwrap());
    // Preserve the existing protected fixture bytes without performing encryption in the test.
    writer
        .raw_copy_file(source.by_index_raw(0).unwrap())
        .unwrap();
    writer
        .start_file("plain.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"plain contents").unwrap();
    writer.finish().unwrap();
    let mut session = open(&target);
    select(&mut session, &["plain.txt", "a.txt"]);
    assert!(session.prompt.as_ref().unwrap().id.starts_with("password:"));
    answer(&mut session, Some("confirm"), Some("secret"));
    assert!(session.prompt.is_none());
    let selected: Vec<_> = session
        .selection
        .iter()
        .map(|item| session.node(*item).unwrap().path.as_str())
        .collect();
    assert_eq!(selected, ["plain.txt", "a.txt"]);
    action(&mut session, "copy");
    finish(&mut session);
    let HostAction::Copy(paths) = &session.request.as_ref().unwrap().action else {
        panic!("unlocked selection can be copied");
    };
    assert_eq!(paths.len(), 2);
    assert!(paths.iter().all(|path| path.is_file()));
}

#[test]
fn closing_a_session_cancels_its_worker_before_releasing_the_document() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("close-job.zip");
    write_zip(&target, &[("a.txt", b"a")]);
    let mut session = open(&target);
    session
        .spawn_job(Pending::Reload, |cancel, _, _| {
            while !cancel.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(JobOutcome::Cancelled)
        })
        .unwrap();
    let cancelled = Arc::clone(&session.job.as_ref().unwrap().cancel);
    session.close();
    assert!(cancelled.load(Ordering::Acquire));
    finish(&mut session);
    assert!(session.request.is_none());
}

#[test]
fn a_cancelled_prompt_reply_cannot_answer_a_later_destructive_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("prompt-owner.zip");
    write_zip(&target, &[("original.txt", b"owned original")]);
    let original = std::fs::read(&target).unwrap();
    let mut session = open(&target);
    select(&mut session, &["original.txt"]);
    action(&mut session, "rename");
    let previous = session.prompt.as_ref().unwrap().id.clone();
    answer(&mut session, None, None);
    action(&mut session, "delete");
    let current = session.prompt.as_ref().unwrap().id.clone();
    assert_ne!(previous, current);
    session.command(UiCommand::Prompt {
        id: previous,
        answer: Some("confirm".into()),
        input: Some("renamed.txt".into()),
    });
    assert_eq!(session.prompt.as_ref().unwrap().id, current);
    assert!(session.job.is_none());
    assert_eq!(std::fs::read(&target).unwrap(), original);
}

#[test]
fn pending_clipboard_reply_keeps_its_navigation_owner_until_acknowledged() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("clipboard-owner.zip");
    write_zip(&target, &[("a.txt", b"one"), ("folder/b.txt", b"two")]);
    let mut session = open(&target);
    select(&mut session, &["a.txt"]);
    action(&mut session, "copy");
    finish(&mut session);
    let request = session.request.as_ref().unwrap().id;
    let folder = id(&session, "folder");
    session.command(UiCommand::Select {
        control: "folders".into(),
        item: folder,
    });
    assert_eq!(session.current_folder, ROOT_ID);
    session.command(UiCommand::HostResult {
        id: request,
        result: Ok(HostReply::Copied(123)),
    });
    session.command(UiCommand::Select {
        control: "folders".into(),
        item: folder,
    });
    assert_eq!(session.current_folder, folder);
}

#[test]
fn overlapping_parent_and_child_edits_change_the_subtree_once() {
    for command in ["move", "delete"] {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("overlapping-edit.zip");
        write_zip(
            &target,
            &[("docs/a.txt", b"owned child"), ("dest/keep.txt", b"keep")],
        );
        let mut session = open(&target);
        select(&mut session, &["docs", "docs/a.txt"]);
        action(&mut session, command);
        answer(
            &mut session,
            Some("confirm"),
            (command == "move").then_some("dest"),
        );
        finish(&mut session);
        assert!(session.prompt.is_none());
        assert_eq!(
            session.notice.as_deref(),
            Some(session.text("preview.changed").as_str())
        );
        let contents = zip_contents(&target);
        assert!(!contents.contains_key("docs/a.txt"));
        assert_eq!(contents["dest/keep.txt"], b"keep");
        if command == "move" {
            assert_eq!(contents["dest/docs/a.txt"], b"owned child");
        } else {
            assert_eq!(contents.len(), 1);
        }
    }
}
