// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::os::unix::fs::{PermissionsExt as _, symlink};

use super::*;

fn run(op: FileOp) -> (Outcome, Option<Undo>) {
    perform(&SettledOp::unchecked(op), &OpProgress::default())
}

#[test]
fn creates_renames_copies_moves_and_restores_native_paths() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().to_path_buf();
    let folder = parent.join("资料");
    let file = folder.join(r"draft\name.txt");
    let renamed = folder.join("Draft?.txt");
    let copied = parent.join("Draft?.txt");
    let dest = parent.join("dest");
    for name in ["资料", "dest"] {
        assert_eq!(
            run(FileOp::NewFolder {
                parent: parent.clone(),
                name: name.into()
            })
            .0
            .unwrap(),
            OpOutcome::Done
        );
    }
    assert!(
        run(FileOp::NewFile {
            parent: folder,
            name: r"draft\name.txt".into()
        })
        .0
        .is_ok()
    );
    assert_eq!(fs::metadata(&file).unwrap().len(), 0);
    fs::write(&file, b"fixture").unwrap();
    let (result, undo) = run(FileOp::Rename {
        path: file.clone(),
        new_name: "Draft?.txt".into(),
    });
    assert!(result.is_ok());
    assert_eq!(fs::read(&renamed).unwrap(), b"fixture");
    assert!(!file.exists());
    let (result, _) = run(FileOp::Copy {
        sources: vec![renamed.clone()],
        dest: parent,
    });
    assert!(result.is_ok());
    assert_eq!(fs::read(&copied).unwrap(), b"fixture");
    let (result, moved) = run(FileOp::Move {
        sources: vec![renamed],
        dest: dest.clone(),
    });
    assert!(result.is_ok());
    assert_eq!(fs::read(dest.join("Draft?.txt")).unwrap(), b"fixture");
    assert!(restore(&moved.unwrap(), &OpProgress::default()).is_ok());
    assert!(restore(&undo.unwrap(), &OpProgress::default()).is_ok());
    assert_eq!(fs::read(&file).unwrap(), b"fixture");
    assert!(!dest.join("Draft?.txt").exists());
}

#[test]
fn recursive_copy_keeps_dangling_links_and_refuses_a_destination_inside_the_source() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let dest = temp.path().join("dest");
    fs::create_dir_all(source.join("child")).unwrap();
    fs::create_dir(&dest).unwrap();
    fs::write(source.join("child/file"), "content").unwrap();
    symlink("missing", source.join("dangling")).unwrap();
    assert!(
        run(FileOp::Copy {
            sources: vec![source.clone()],
            dest: dest.clone()
        })
        .0
        .is_ok()
    );
    assert_eq!(
        fs::read(dest.join("source/child/file")).unwrap(),
        b"content"
    );
    assert_eq!(
        fs::read_link(dest.join("source/dangling")).unwrap(),
        Path::new("missing")
    );
    assert!(
        run(FileOp::Copy {
            sources: vec![source.clone()],
            dest: source.join("child")
        })
        .0
        .is_err()
    );
    assert!(!source.join("child/source").exists());
}

#[test]
fn permissions_become_item_failures_and_other_items_finish() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let dest = temp.path().join("dest");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&dest).unwrap();
    fs::write(source.join("denied"), b"unreadable").unwrap();
    fs::write(source.join("allowed"), b"readable").unwrap();
    fs::set_permissions(source.join("denied"), fs::Permissions::from_mode(0o000)).unwrap();
    let (outcome, undo) = run(FileOp::Copy {
        sources: vec![source.join("denied"), source.join("allowed")],
        dest: dest.clone(),
    });
    fs::set_permissions(source.join("denied"), fs::Permissions::from_mode(0o600)).unwrap();
    let Err(PlatformError::Items { failed }) = outcome else {
        panic!("expected a partial copy: {outcome:?}")
    };
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].reason, FailReason::AccessDenied);
    assert_eq!(undo, Some(Undo::Remove(vec![dest.join("allowed")])));
    assert_eq!(fs::read(dest.join("allowed")).unwrap(), b"readable");
    assert_eq!(fs::read_dir(dest).unwrap().count(), 1);
}

#[test]
fn cancellation_keeps_completed_items_and_prior_failures() {
    let temp = tempfile::tempdir().unwrap();
    let progress = OpProgress::default();
    let mut batch = Batch::new(&progress);
    let finished = temp.path().join("finished");
    let failed = temp.path().join("failed");
    let pending = temp.path().join("pending");
    assert!(batch.item(&failed, || Err(io::Error::from_raw_os_error(libc::EPERM))));
    assert!(batch.item(&finished, || {
        fs::write(&finished, b"complete")?;
        progress.cancel.store(true, Relaxed);
        Ok(Change::Created(finished.clone()))
    }));
    assert!(!batch.item(&pending, || {
        fs::write(&pending, b"pending")?;
        Ok(Change::Created(pending.clone()))
    }));
    let (outcome, undo) = batch.finish();
    assert!(
        matches!(outcome, Err(PlatformError::Stopped { failed, .. }) if failed.len() == 1 && failed[0].reason == FailReason::AccessDenied)
    );
    assert_eq!(undo, Some(Undo::Remove(vec![finished])));
    assert_eq!(progress.done.load(Relaxed), 1);
    assert!(!pending.exists());
}

#[test]
fn stale_replace_and_existing_name_never_overwrite_the_destination() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("test.txt");
    let dest = temp.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let target = dest.join("test.txt");
    fs::write(&source, b"new").unwrap();
    fs::write(&target, b"existing").unwrap();
    let mut op = SettledOp::unchecked(FileOp::Copy {
        sources: vec![source],
        dest,
    });
    assert!(perform(&op, &OpProgress::default()).0.is_err());
    let metadata = fs::metadata(&target).unwrap();
    op.items[0].landing = Landing::Replaces;
    op.replaced.push(Seen {
        path: target.clone(),
        size: 1,
        modified: metadata.modified().ok(),
    });
    assert!(perform(&op, &OpProgress::default()).0.is_err());
    assert_eq!(fs::read(&target).unwrap(), b"existing");
    op.replaced[0].size = metadata.len();
    assert!(perform(&op, &OpProgress::default()).0.is_ok());
    assert_eq!(fs::read(&target).unwrap(), b"new");
}

#[test]
fn case_only_rename_and_existing_hard_link_are_distinct_entries() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("report");
    fs::write(&source, b"text").unwrap();
    assert!(
        run(FileOp::Rename {
            path: source,
            new_name: "Report".into()
        })
        .0
        .is_ok()
    );
    let source = temp.path().join("Report");
    let hard_link = temp.path().join("existing");
    fs::hard_link(&source, &hard_link).unwrap();
    assert!(
        run(FileOp::Rename {
            path: source.clone(),
            new_name: "existing".into()
        })
        .0
        .is_err()
    );
    assert_eq!(fs::read(&source).unwrap(), b"text");
    assert_eq!(fs::read(&hard_link).unwrap(), b"text");
}

#[test]
#[ignore = "requires access to the current user's Trash; restores the disposable item immediately"]
fn trash_returns_the_location_and_undo_restores_the_item() {
    let temp = tempfile::Builder::new()
        .prefix("arkex-trash-test-")
        .tempdir()
        .unwrap();
    let file = temp.path().join(temp.path().file_name().unwrap());
    fs::write(&file, b"disposable fixture").unwrap();
    let (result, undo) = run(FileOp::Delete {
        paths: vec![file.clone()],
        recycle: true,
    });
    assert_eq!(result.unwrap(), OpOutcome::Done);
    assert!(!file.exists());
    restore(
        &undo.expect("Trash returned a location"),
        &OpProgress::default(),
    )
    .unwrap();
    assert_eq!(fs::read(file).unwrap(), b"disposable fixture");
}

fn large_fixture(path: &Path, length: usize) {
    use std::io::Write as _;

    let mut file = fs::File::create(path).unwrap();
    let chunk = vec![0x5A; 1024 * 1024];
    let mut written = 0;
    while written < length {
        let take = (length - written).min(chunk.len());
        file.write_all(&chunk[..take]).unwrap();
        written += take;
    }
    file.sync_all().unwrap();
}

fn different_devices(first: &Path, second: &Path) -> bool {
    fs::metadata(first).unwrap().dev() != fs::metadata(second).unwrap().dev()
}

fn staging_entries(folder: &Path) -> Vec<String> {
    fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".arkex-fileop-"))
        .collect()
}

/// A large source on this disk and a private destination folder on the disposable volume.
/// The caller owns `source_folder` so the source survives the assertions.
struct StagedMove {
    destination_folder: tempfile::TempDir,
    source: PathBuf,
    progress: OpProgress,
}

impl StagedMove {
    fn new(source_folder: &Path, length: usize) -> Self {
        let volume = std::env::var_os("ARKEX_FILEOPS_TEST_VOLUME").expect("disposable volume path");
        let destination_folder = tempfile::tempdir_in(volume).unwrap();
        assert!(different_devices(source_folder, destination_folder.path()));
        let source = source_folder.join("payload.bin");
        large_fixture(&source, length);
        Self {
            destination_folder,
            source,
            progress: OpProgress::default(),
        }
    }

    fn destination(&self) -> PathBuf {
        self.destination_folder.path().join("payload.bin")
    }

    fn op(&self) -> SettledOp {
        SettledOp::unchecked(FileOp::Move {
            sources: vec![self.source.clone()],
            dest: self.destination_folder.path().to_path_buf(),
        })
    }

    /// Runs the move and calls `mutate` once the native copy is writing.
    fn run(&self, op: &SettledOp, mutate: impl FnOnce(&Path)) -> (Outcome, Option<Undo>) {
        use std::time::{Duration, Instant};

        std::thread::scope(|scope| {
            let moving = scope.spawn(|| perform(op, &self.progress));
            let deadline = Instant::now() + Duration::from_secs(10);
            while self.progress.bytes.load(Relaxed) == 0
                && !moving.is_finished()
                && Instant::now() < deadline
            {
                std::thread::yield_now();
            }
            assert!(
                self.progress.bytes.load(Relaxed) > 0 && !moving.is_finished(),
                "native copy must still be writing"
            );
            mutate(&self.source);
            moving.join().unwrap()
        })
    }
}

#[test]
#[ignore = "requires a disposable 32 MB APFS image in ARKEX_FILEOPS_TEST_VOLUME"]
fn cross_volume_move_to_a_full_destination_keeps_the_source_and_existing_target() {
    use std::io::Read as _;

    let source_folder = tempfile::tempdir().unwrap();
    let volume = std::env::var_os("ARKEX_FILEOPS_TEST_VOLUME").expect("disposable volume path");
    let destination_folder = tempfile::tempdir_in(volume).unwrap();
    assert!(different_devices(
        source_folder.path(),
        destination_folder.path()
    ));
    let target = destination_folder.path().join("payload.bin");
    fs::write(&target, b"existing").unwrap();

    // Physically written, and larger than the disposable image, so the copy cannot fit.
    let source = source_folder.path().join("payload.bin");
    let length = 56 * 1024 * 1024;
    large_fixture(&source, length);

    let seen = fs::metadata(&target).unwrap();
    let mut op = SettledOp::unchecked(FileOp::Move {
        sources: vec![source.clone()],
        dest: destination_folder.path().to_path_buf(),
    });
    op.items[0].landing = Landing::Replaces;
    op.replaced.push(Seen {
        path: target.clone(),
        size: seen.len(),
        modified: seen.modified().ok(),
    });

    let (result, undo) = perform(&op, &OpProgress::default());
    assert!(
        matches!(&result, Err(PlatformError::Items { failed }) if failed.len() == 1 && failed[0].reason == FailReason::DiskFull),
        "unexpected outcome: {result:?}"
    );
    assert!(undo.is_none());
    assert_eq!(fs::metadata(&source).unwrap().len(), length as u64);
    let mut sample = [0u8; 1024];
    fs::File::open(&source)
        .unwrap()
        .read_exact(&mut sample)
        .unwrap();
    assert!(sample.iter().all(|byte| *byte == 0x5A));
    assert_eq!(fs::read(&target).unwrap(), b"existing");
    let staging = staging_entries(destination_folder.path());
    assert!(staging.is_empty(), "staging left behind: {staging:?}");
}

#[test]
#[ignore = "writes a large disposable fixture to exercise native in-flight revalidation"]
fn changing_a_source_during_a_cross_volume_move_keeps_it_and_publishes_nothing() {
    use std::io::Write as _;

    let source_folder = tempfile::tempdir().unwrap();
    let fixture = StagedMove::new(source_folder.path(), 256 * 1024 * 1024);
    let op = fixture.op();
    let (result, undo) = fixture.run(&op, |source| {
        fs::OpenOptions::new()
            .append(true)
            .open(source)
            .unwrap()
            .write_all(b"changed")
            .unwrap();
    });
    assert!(
        matches!(&result, Err(PlatformError::Items { failed }) if failed.len() == 1 && failed[0].reason == FailReason::Other),
        "unexpected outcome: {result:?}"
    );
    assert!(undo.is_none());
    assert_eq!(
        fs::metadata(&fixture.source).unwrap().len(),
        256 * 1024 * 1024 + 7
    );
    assert!(!fixture.destination().exists());
    assert!(staging_entries(fixture.destination_folder.path()).is_empty());
}

#[test]
#[ignore = "writes a large disposable fixture to exercise native in-flight revalidation"]
fn moving_the_source_away_during_a_cross_volume_move_publishes_nothing() {
    use std::io::Read as _;

    let source_folder = tempfile::tempdir().unwrap();
    let fixture = StagedMove::new(source_folder.path(), 256 * 1024 * 1024);
    let target = fixture.destination();
    fs::write(&target, b"existing").unwrap();
    let seen = fs::metadata(&target).unwrap();
    let mut op = fixture.op();
    op.items[0].landing = Landing::Replaces;
    op.replaced.push(Seen {
        path: target.clone(),
        size: seen.len(),
        modified: seen.modified().ok(),
    });

    let moved_folder = tempfile::tempdir().unwrap();
    let moved_to = moved_folder.path().join("payload.bin");
    let (result, undo) = fixture.run(&op, |source| {
        fs::rename(source, &moved_to).unwrap();
    });
    assert!(
        matches!(&result, Err(PlatformError::Items { failed }) if failed.len() == 1 && failed[0].reason == FailReason::Gone),
        "unexpected outcome: {result:?}"
    );
    assert!(undo.is_none());
    // The authorized replacement waits for a validated copy, so it is untouched.
    assert_eq!(fs::read(&target).unwrap(), b"existing");
    // The source that moved away keeps its bytes.
    assert_eq!(fs::metadata(&moved_to).unwrap().len(), 256 * 1024 * 1024);
    let mut sample = [0u8; 1024];
    fs::File::open(&moved_to)
        .unwrap()
        .read_exact(&mut sample)
        .unwrap();
    assert!(sample.iter().all(|byte| *byte == 0x5A));
    assert!(staging_entries(fixture.destination_folder.path()).is_empty());
}

#[test]
#[ignore = "requires a disposable mounted volume in ARKEX_FILEOPS_TEST_VOLUME"]
fn a_complete_destination_is_kept_when_the_source_cannot_be_retired() {
    use std::os::unix::fs::PermissionsExt as _;

    let source_folder = tempfile::tempdir().unwrap();
    let volume = std::env::var_os("ARKEX_FILEOPS_TEST_VOLUME").expect("disposable volume path");
    let destination_folder = tempfile::tempdir_in(volume).unwrap();
    assert!(different_devices(
        source_folder.path(),
        destination_folder.path()
    ));
    let frozen = source_folder.path().join("frozen");
    fs::create_dir(&frozen).unwrap();
    let source = frozen.join("payload.bin");
    fs::write(&source, b"payload").unwrap();
    fs::set_permissions(&frozen, fs::Permissions::from_mode(0o500)).unwrap();

    let (result, undo) = run(FileOp::Move {
        sources: vec![source.clone()],
        dest: destination_folder.path().to_path_buf(),
    });
    fs::set_permissions(&frozen, fs::Permissions::from_mode(0o700)).unwrap();

    assert!(
        matches!(&result, Err(PlatformError::Items { failed }) if failed.len() == 1 && failed[0].reason == FailReason::Other && failed[0].detail.contains("destination copy was kept")),
        "unexpected outcome: {result:?}"
    );
    assert!(undo.is_none());
    assert_eq!(fs::read(&source).unwrap(), b"payload");
    assert_eq!(
        fs::read(destination_folder.path().join("payload.bin")).unwrap(),
        b"payload"
    );
    let entries: Vec<_> = fs::read_dir(destination_folder.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries, ["payload.bin"]);
}

#[test]
#[ignore = "writes a large disposable fixture to exercise native in-flight cancellation"]
fn cancelling_a_cross_volume_move_keeps_the_source_and_publishes_nothing() {
    let source_folder = tempfile::tempdir().unwrap();
    let fixture = StagedMove::new(source_folder.path(), 256 * 1024 * 1024);
    let op = fixture.op();
    let (result, undo) = fixture.run(&op, |_| fixture.progress.cancel.store(true, Relaxed));
    assert_eq!(result.unwrap(), OpOutcome::Cancelled);
    assert!(undo.is_none());
    assert!(!fixture.destination().exists());
    assert_eq!(
        fs::metadata(&fixture.source).unwrap().len(),
        256 * 1024 * 1024
    );
    assert!(staging_entries(fixture.destination_folder.path()).is_empty());
}

#[test]
#[ignore = "requires a disposable mounted volume in ARKEX_FILEOPS_TEST_VOLUME"]
fn cross_volume_move_reports_failed_source_cleanup_without_claiming_completion() {
    let temp = tempfile::tempdir().unwrap();
    let volume = std::env::var_os("ARKEX_FILEOPS_TEST_VOLUME").expect("disposable volume path");
    let destination = tempfile::tempdir_in(volume).unwrap();
    assert!(different_devices(temp.path(), destination.path()));
    let source = temp.path().join("source");
    let locked = source.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::write(locked.join("data.txt"), b"payload").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    let progress = OpProgress::default();
    let op = SettledOp::unchecked(FileOp::Move {
        sources: vec![source.clone()],
        dest: destination.path().to_path_buf(),
    });

    let (result, undo) = perform(&op, &progress);
    let staging = staging_entries(temp.path());
    assert_eq!(staging.len(), 1);
    let held = temp.path().join(&staging[0]).join("item");
    let target = destination.path().join("source");
    fs::set_permissions(held.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(target.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();

    let Err(PlatformError::Items { failed }) = result else {
        panic!("expected a partial move failure, got {result:?}");
    };
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].path, source);
    assert!(failed[0].detail.contains("destination copy was kept"));
    assert!(failed[0].detail.contains(&target.display().to_string()));
    assert!(failed[0].detail.contains(&held.display().to_string()));
    assert_eq!(progress.done.load(Relaxed), 0);
    assert!(undo.is_none());
    assert!(!source.exists());
    assert_eq!(fs::read(held.join("locked/data.txt")).unwrap(), b"payload");
    assert_eq!(
        fs::read(target.join("locked/data.txt")).unwrap(),
        b"payload"
    );
}

#[test]
#[ignore = "requires a disposable mounted volume in ARKEX_FILEOPS_TEST_VOLUME"]
fn cross_volume_move_keeps_the_source_on_failed_copy_and_can_be_undone() {
    let temp = tempfile::tempdir().unwrap();
    let volume = std::env::var_os("ARKEX_FILEOPS_TEST_VOLUME").expect("disposable volume path");
    let other = tempfile::tempdir_in(volume).unwrap();
    assert_ne!(
        fs::metadata(temp.path()).unwrap().dev(),
        fs::metadata(other.path()).unwrap().dev()
    );

    let source = temp.path().join("tree");
    let nested = source.join("nested");
    let denied = nested.join("data");
    fs::create_dir_all(&nested).unwrap();
    fs::write(&denied, b"fixture").unwrap();
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o000)).unwrap();
    let op = FileOp::Move {
        sources: vec![source.clone()],
        dest: other.path().to_path_buf(),
    };
    let (failed, undo) = run(op.clone());
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        matches!(failed, Err(PlatformError::Items { failed }) if failed[0].reason == FailReason::AccessDenied)
    );
    assert!(undo.is_none());
    assert_eq!(fs::read(&denied).unwrap(), b"fixture");
    assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);

    let (result, undo) = run(op);
    assert_eq!(result.unwrap(), OpOutcome::Done);
    assert!(!source.exists());
    assert_eq!(
        fs::read(other.path().join("tree/nested/data")).unwrap(),
        b"fixture"
    );
    assert_eq!(
        restore(&undo.unwrap(), &OpProgress::default()).unwrap(),
        OpOutcome::Done
    );
    assert_eq!(fs::read(denied).unwrap(), b"fixture");
    assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
}

#[test]
#[ignore = "writes a large disposable fixture to exercise native in-flight cancellation"]
fn cancelling_an_active_native_copy_leaves_no_incomplete_destination() {
    use std::io::Write as _;
    use std::time::{Duration, Instant};

    let temp = tempfile::tempdir().unwrap();
    let dest = temp.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let source = temp.path().join("data");
    let mut file = fs::File::create(&source).unwrap();
    let bytes = vec![1; 1024 * 1024];
    for _ in 0..128 {
        file.write_all(&bytes).unwrap();
    }
    drop(file);
    let progress = OpProgress::default();
    let op = SettledOp::unchecked(FileOp::Copy {
        sources: vec![source.clone()],
        dest: dest.clone(),
    });
    let (result, undo) = std::thread::scope(|scope| {
        let copy = scope.spawn(|| perform(&op, &progress));
        let deadline = Instant::now() + Duration::from_secs(10);
        while progress.bytes.load(Relaxed) == 0 && !copy.is_finished() && Instant::now() < deadline
        {
            std::thread::yield_now();
        }
        assert!(
            progress.bytes.load(Relaxed) > 0 && !copy.is_finished(),
            "native copy must still be writing"
        );
        progress.cancel.store(true, Relaxed);
        copy.join().unwrap()
    });
    assert_eq!(result.unwrap(), OpOutcome::Cancelled);
    assert!(undo.is_none());
    assert!(source.is_file());
    assert_eq!(fs::read_dir(dest).unwrap().count(), 0);
}

#[test]
fn a_replaced_destination_folder_is_refused_after_its_identity_is_captured() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("destination");
    fs::create_dir(&folder).unwrap();
    let destination = Destination::capture(&folder).unwrap();

    fs::rename(&folder, temp.path().join("moved-away")).unwrap();
    fs::create_dir(&folder).unwrap();

    let error = destination.verify().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Other);
    assert!(error.to_string().contains("replaced"));
}

#[test]
fn a_replacement_volume_with_the_same_device_and_inode_is_refused() {
    let original = FolderIdentity {
        device: 16_777_253,
        inode: 18,
        volume: Some([1; VOLUME_UUID_LENGTH]),
    };
    let replacement = FolderIdentity {
        volume: Some([2; VOLUME_UUID_LENGTH]),
        ..original
    };
    let error = original.verify(replacement).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::ENODEV));
}

#[test]
fn without_a_volume_uuid_the_device_and_inode_still_guard_the_destination() {
    let original = FolderIdentity {
        device: 16_777_253,
        inode: 18,
        volume: None,
    };
    assert!(original.verify(original).is_ok());
    let other_device = FolderIdentity {
        device: 16_777_254,
        ..original
    };
    assert_eq!(
        original.verify(other_device).unwrap_err().raw_os_error(),
        Some(libc::ENODEV)
    );
    let other_folder = FolderIdentity {
        inode: 19,
        ..original
    };
    assert_eq!(
        original.verify(other_folder).unwrap_err().kind(),
        ErrorKind::Other
    );
}

#[test]
fn a_remount_of_the_same_volume_keeps_the_destination_identity() {
    let original = FolderIdentity {
        device: 16_777_253,
        inode: 18,
        volume: Some([1; VOLUME_UUID_LENGTH]),
    };
    let remounted = FolderIdentity {
        device: 16_777_254,
        ..original
    };
    assert!(original.verify(remounted).is_ok());
}

#[test]
fn a_non_utf8_path_reaches_the_native_volume_interface_unchanged() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt as _;

    let path = PathBuf::from(OsString::from_vec(b"/tmp/fixture-\xff".to_vec()));
    let native = native_path(&path).unwrap();
    assert_eq!(native.as_bytes(), b"/tmp/fixture-\xff");
    // The volume lookup receives the same bytes; a UTF-8 conversion would panic or fail here.
    assert!(volume_uuid(&path).is_err());
}

#[test]
fn a_changed_source_after_publication_keeps_the_complete_destination() {
    use std::io::Write as _;

    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source.txt");
    fs::write(&source, b"payload").unwrap();
    let destination_folder = temp.path().join("destination");
    fs::create_dir(&destination_folder).unwrap();
    let target = destination_folder.join("source.txt");
    fs::write(&target, b"payload").unwrap();
    let snapshot = source_snapshot(
        &source,
        &fs::metadata(&source).unwrap(),
        &OpProgress::default(),
    )
    .unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&source)
        .unwrap()
        .write_all(b"changed")
        .unwrap();
    let destination = Destination::capture(&destination_folder).unwrap();
    let complete = identity(&fs::symlink_metadata(&target).unwrap());

    let error = retire(&source, &snapshot, &destination, &target, complete).unwrap_err();
    assert!(error.to_string().contains("destination copy was kept"));
    assert_eq!(fs::read(&source).unwrap(), b"payloadchanged");
    assert_eq!(fs::read(&target).unwrap(), b"payload");
}

#[test]
fn a_failed_source_cleanup_reports_the_retained_item_and_complete_destination() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let locked = source.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::write(locked.join("data.txt"), b"payload").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    let target_folder = temp.path().join("destination");
    fs::create_dir(&target_folder).unwrap();
    let target = target_folder.join("source");
    let progress = OpProgress::default();
    let snapshot = source_snapshot(&source, &fs::metadata(&source).unwrap(), &progress).unwrap();
    copy_item(&source, &target, true, false, &progress).unwrap();
    let destination = Destination::capture(&target_folder).unwrap();
    let complete = identity(&fs::symlink_metadata(&target).unwrap());

    let result = retire(&source, &snapshot, &destination, &target, complete);
    let staging = staging_entries(temp.path());
    assert_eq!(staging.len(), 1);
    let held = temp.path().join(&staging[0]).join("item");
    fs::set_permissions(held.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(target.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();

    let error = result.unwrap_err();
    assert!(error.to_string().contains("destination copy was kept"));
    assert!(error.to_string().contains(&held.display().to_string()));
    assert!(!source.exists());
    assert_eq!(fs::read(held.join("locked/data.txt")).unwrap(), b"payload");
    assert_eq!(
        fs::read(target.join("locked/data.txt")).unwrap(),
        b"payload"
    );
}

#[test]
fn a_destination_replaced_before_retirement_keeps_the_source() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source.txt");
    fs::write(&source, b"payload").unwrap();
    let destination_folder = temp.path().join("destination");
    fs::create_dir(&destination_folder).unwrap();
    let target = destination_folder.join("source.txt");
    fs::write(&target, b"payload").unwrap();
    let snapshot = source_snapshot(
        &source,
        &fs::metadata(&source).unwrap(),
        &OpProgress::default(),
    )
    .unwrap();
    let destination = Destination::capture(&destination_folder).unwrap();
    let complete = identity(&fs::symlink_metadata(&target).unwrap());
    let moved_destination = temp.path().join("moved-away");
    fs::rename(&destination_folder, &moved_destination).unwrap();
    fs::create_dir(&destination_folder).unwrap();

    let error = retire(&source, &snapshot, &destination, &target, complete).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Other);
    assert!(error.to_string().contains("replaced"));
    assert!(!error.to_string().contains("destination copy was kept"));
    assert_eq!(fs::read(&source).unwrap(), b"payload");
    assert_eq!(
        fs::read(moved_destination.join("source.txt")).unwrap(),
        b"payload"
    );
    assert!(fs::read_dir(&destination_folder).unwrap().next().is_none());
}

#[test]
fn a_known_volume_uuid_does_not_fall_back_to_the_device() {
    let original = FolderIdentity {
        device: 16_777_253,
        inode: 18,
        volume: Some([1; VOLUME_UUID_LENGTH]),
    };
    let unavailable = FolderIdentity {
        volume: None,
        ..original
    };
    assert_eq!(
        original.verify(unavailable).unwrap_err().raw_os_error(),
        Some(libc::ENODEV)
    );
}

#[test]
fn an_unexpected_volume_uuid_does_not_fall_back_to_the_device() {
    let original = FolderIdentity {
        device: 16_777_253,
        inode: 18,
        volume: None,
    };
    let available = FolderIdentity {
        volume: Some([1; VOLUME_UUID_LENGTH]),
        ..original
    };
    assert_eq!(
        original.verify(available).unwrap_err().raw_os_error(),
        Some(libc::ENODEV)
    );
}

#[test]
fn a_failed_rollback_retains_the_held_item_and_names_its_path() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source.txt");
    fs::write(&source, b"payload").unwrap();

    let outcome = with_held_item::<()>(&source, |held| {
        assert_eq!(fs::read(held).unwrap(), b"payload");
        // Occupy the original path so the held item cannot be put back.
        fs::create_dir(&source).unwrap();
        fs::write(source.join("occupied"), b"x").unwrap();
        Err(io::Error::other("work failed"))
    });

    let Err(HeldError::Retained(error)) = outcome else {
        panic!("expected the held source to be retained");
    };
    let text = error.to_string();
    assert!(text.contains("could not restore the original"));
    let staging = staging_entries(temp.path());
    assert_eq!(staging.len(), 1);
    let held = temp.path().join(&staging[0]).join("item");
    assert!(text.contains(&held.display().to_string()));
    assert_eq!(fs::read(&held).unwrap(), b"payload");
}

#[test]
fn a_retained_source_keeps_its_recovery_path_for_an_unavailable_destination() {
    let retained = HeldError::Retained(io::Error::other(
        "work failed; could not restore the original (denied). It is at /recovery/item",
    ));
    let error = retirement_error(Err(retained), Path::new("/destination/target"), || {
        Err(io::Error::from_raw_os_error(libc::ENODEV))
    })
    .unwrap_err();
    assert!(error.to_string().contains("/recovery/item"));
    assert!(!error.to_string().contains("destination copy was kept"));
}

#[test]
fn a_restored_source_reports_an_unavailable_destination() {
    let restored = HeldError::Restored(io::Error::other("work failed"));
    let error = retirement_error(Err(restored), Path::new("/destination/target"), || {
        Err(io::Error::from_raw_os_error(libc::ENODEV))
    })
    .unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::ENODEV));
}

#[test]
fn a_retained_source_is_reported_with_a_complete_destination() {
    let retained = HeldError::Retained(io::Error::other(
        "work failed; could not restore the original (denied). It is at /recovery/item",
    ));
    let error =
        retirement_error(Err(retained), Path::new("/destination/target"), || Ok(())).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("destination copy was kept at /destination/target")
    );
    assert!(error.to_string().contains("/recovery/item"));
}

#[test]
fn paused_native_file_operations_resume_or_cancel_without_writing() {
    use std::sync::{Arc, mpsc};
    use std::time::Duration;
    for cancel in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("paused.txt");
        let op = SettledOp::unchecked(FileOp::NewFile {
            parent: temp.path().to_path_buf(),
            name: "paused.txt".into(),
        });
        let progress = Arc::new(OpProgress::default());
        progress.pause.set(true);
        let (tx, rx) = mpsc::channel();
        let worker_progress = Arc::clone(&progress);
        let worker = std::thread::spawn(move || {
            tx.send(perform(&op, &worker_progress).0).unwrap();
        });
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        assert!(!path.exists());
        if cancel {
            progress.request_cancel();
        } else {
            progress.pause.set(false);
        }
        let outcome = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        worker.join().unwrap();
        assert_eq!(
            outcome,
            if cancel {
                OpOutcome::Cancelled
            } else {
                OpOutcome::Done
            }
        );
        assert_eq!(path.exists(), !cancel);
    }
}

#[test]
fn create_filled_file_publishes_atomically_and_refuses_overwrites_and_symlinks() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let bytes = b"hello \x00 world\r\n".to_vec();
    let (result, undo) = create_filled_file(
        dir,
        "pasted.txt",
        &NewFill::Data(bytes.clone()),
        &OpProgress::default(),
    );
    assert_eq!(result.unwrap(), OpOutcome::Done);
    let created = dir.join("pasted.txt");
    assert_eq!(fs::read(&created).unwrap(), bytes);
    assert_eq!(undo, Some(Undo::Remove(vec![created.clone()])));

    // Existing file must not be overwritten.
    let (dup, dup_undo) = create_filled_file(
        dir,
        "pasted.txt",
        &NewFill::Data(b"overwrite".to_vec()),
        &OpProgress::default(),
    );
    assert!(matches!(
        dup,
        Err(PlatformError::Items { ref failed })
            if failed.len() == 1 && failed[0].reason == FailReason::NameTaken
    ));
    assert!(dup_undo.is_none());
    assert_eq!(fs::read(&created).unwrap(), bytes);

    // Existing symlink (valid or dangling) must not be followed or replaced.
    let victim = dir.join("victim.txt");
    fs::write(&victim, b"original").unwrap();
    let link = dir.join("link.txt");
    symlink(&victim, &link).unwrap();
    let (link_res, link_undo) = create_filled_file(
        dir,
        "link.txt",
        &NewFill::Data(b"hijack".to_vec()),
        &OpProgress::default(),
    );
    assert!(matches!(
        link_res,
        Err(PlatformError::Items { ref failed })
            if failed.len() == 1 && failed[0].reason == FailReason::NameTaken
    ));
    assert!(link_undo.is_none());
    assert_eq!(fs::read(&victim).unwrap(), b"original");

    let dangling = dir.join("dangling.txt");
    symlink(dir.join("nowhere.txt"), &dangling).unwrap();
    let (dangling_res, dangling_undo) = create_filled_file(
        dir,
        "dangling.txt",
        &NewFill::Data(b"hijack".to_vec()),
        &OpProgress::default(),
    );
    assert!(matches!(
        dangling_res,
        Err(PlatformError::Items { ref failed })
            if failed.len() == 1 && failed[0].reason == FailReason::NameTaken
    ));
    assert!(dangling_undo.is_none());
    assert!(!dir.join("nowhere.txt").exists());

    // Pre-cancelled operation creates nothing and leaves no staging directory behind.
    let progress = OpProgress::default();
    progress.request_cancel();
    let (cancel_res, cancel_undo) = create_filled_file(
        dir,
        "cancelled.txt",
        &NewFill::Data(b"never".to_vec()),
        &progress,
    );
    assert_eq!(cancel_res.unwrap(), OpOutcome::Cancelled);
    assert!(cancel_undo.is_none());
    assert!(!dir.join("cancelled.txt").exists());
    let stray_staging = fs::read_dir(dir).unwrap().flatten().any(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .starts_with(".arkex-fileop-")
    });
    assert!(!stray_staging);

    // fill_new_file fills an empty regular file and refuses symlinks or non-empty files.
    let empty = dir.join("empty.txt");
    fs::write(&empty, b"").unwrap();
    fill_new_file(&empty, &NewFill::Data(b"filled".to_vec())).unwrap();
    assert_eq!(fs::read(&empty).unwrap(), b"filled");
    assert!(fill_new_file(&empty, &NewFill::Data(b"again".to_vec())).is_err());
    assert!(fill_new_file(&link, &NewFill::Data(b"via-link".to_vec())).is_err());
    assert_eq!(fs::read(&victim).unwrap(), b"original");
}

#[test]
fn create_filled_file_unsupported_publication_cleans_staging_and_preserves_target() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();

    let (result, undo) = create_filled_file_with(
        dir,
        "unsupported.txt",
        &NewFill::Data(b"payload".to_vec()),
        &OpProgress::default(),
        |staged, _target| {
            assert_eq!(fs::read(staged).unwrap(), b"payload");
            Err(io::Error::from_raw_os_error(libc::ENOTSUP))
        },
    );
    assert!(matches!(result, Err(PlatformError::Items { .. })));
    assert!(undo.is_none());
    assert!(!dir.join("unsupported.txt").exists());
    let has_staging = || {
        fs::read_dir(dir).unwrap().flatten().any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".arkex-fileop-")
        })
    };
    assert!(!has_staging());

    let foreign = dir.join("foreign.txt");
    let (result, undo) = create_filled_file_with(
        dir,
        "foreign.txt",
        &NewFill::Data(b"payload".to_vec()),
        &OpProgress::default(),
        |_staged, target| {
            fs::write(target, b"another-actor").unwrap();
            Err(io::Error::from_raw_os_error(libc::ENOTSUP))
        },
    );
    assert!(matches!(result, Err(PlatformError::Items { .. })));
    assert!(undo.is_none());
    assert_eq!(fs::read(&foreign).unwrap(), b"another-actor");
    assert!(!has_staging());
}

#[test]
fn fill_new_file_rejects_fifo_without_blocking() {
    let temp = tempfile::tempdir().unwrap();
    let fifo = temp.path().join("pipe");
    let raw = native_path(&fifo).unwrap();
    // SAFETY: `raw` is a live NUL-terminated path inside an owned temporary directory.
    assert_eq!(unsafe { libc::mkfifo(raw.as_ptr(), 0o600) }, 0);
    let result = fill_new_file(&fifo, &NewFill::Data(b"should-not-block".to_vec()));
    assert!(result.is_err());
    assert!(fs::symlink_metadata(&fifo).is_ok());
}

#[test]
fn native_clone_and_sparse_fallback_preserve_data_allocation_and_logical_progress() {
    use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
    use std::os::unix::fs::MetadataExt as _;
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("sparse-source");
    let mut file = fs::File::create(&source).unwrap();
    file.set_len(64 * 1024 * 1024).unwrap();
    file.seek(SeekFrom::Start(16 * 1024 * 1024)).unwrap();
    file.write_all(b"owned sparse fixture").unwrap();
    drop(file);
    for drop_properties in [false, true] {
        let target = temp.path().join(if drop_properties {
            "sparse-fallback"
        } else {
            "clone-preferred"
        });
        let progress = OpProgress::default();
        copy_item(&source, &target, false, drop_properties, &progress).unwrap();
        let metadata = fs::metadata(&target).unwrap();
        assert_eq!(metadata.len(), 64 * 1024 * 1024);
        assert!(
            metadata.blocks() * 512 < metadata.len() / 4,
            "sparse allocation must survive both paths"
        );
        assert_eq!(progress.bytes.load(Relaxed), metadata.len());
        let mut copy = fs::File::open(&target).unwrap();
        copy.seek(SeekFrom::Start(16 * 1024 * 1024)).unwrap();
        let mut bytes = [0; 20];
        copy.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"owned sparse fixture");
        fs::OpenOptions::new()
            .write(true)
            .open(&target)
            .unwrap()
            .write_all(b"changed copy")
            .unwrap();
        let mut original = fs::File::open(&source).unwrap();
        let mut first = [1; 12];
        original.read_exact(&mut first).unwrap();
        assert_eq!(first, [0; 12]);
    }
}

#[test]
fn recursive_native_clones_account_each_file_once_and_keep_links_as_links() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    fs::create_dir_all(source.join("nested")).unwrap();
    fs::write(source.join("one"), b"one").unwrap();
    fs::write(source.join("nested/two"), b"second").unwrap();
    symlink("one", source.join("alias")).unwrap();
    let target = temp.path().join("target");
    let progress = OpProgress::default();
    copy_item(&source, &target, true, false, &progress).unwrap();
    assert_eq!(progress.bytes.load(Relaxed), 9);
    assert_eq!(fs::read(target.join("nested/two")).unwrap(), b"second");
    assert!(
        fs::symlink_metadata(target.join("alias"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_link(target.join("alias")).unwrap(),
        Path::new("one")
    );
}

#[test]
fn native_clone_checks_cancellation_before_a_callback_free_copy() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let target = temp.path().join("target");
    fs::write(&source, b"fixture").unwrap();
    let progress = OpProgress::default();
    progress.cancel.store(true, Relaxed);
    assert_eq!(
        copy_item(&source, &target, false, false, &progress)
            .unwrap_err()
            .raw_os_error(),
        Some(libc::ECANCELED)
    );
    assert!(!target.exists());
}

#[test]
fn native_clone_preserves_xattrs_and_drop_properties_uses_the_metadata_limited_fallback() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    fs::write(&source, b"fixture").unwrap();
    let source_c = super::copy::native_path(&source).unwrap();
    let name = c"com.arkex.copy-fixture";
    let value = b"owned-metadata";
    assert_eq!(
        // SAFETY: Both strings are NUL-terminated; the value is readable for its supplied length.
        unsafe {
            libc::setxattr(
                source_c.as_ptr(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                0,
            )
        },
        0
    );
    for drop_properties in [false, true] {
        let target = temp.path().join(if drop_properties {
            "limited"
        } else {
            "preserved"
        });
        copy_item(
            &source,
            &target,
            false,
            drop_properties,
            &OpProgress::default(),
        )
        .unwrap();
        let target_c = super::copy::native_path(&target).unwrap();
        // SAFETY: Both strings are live; a null buffer with length zero queries the xattr size.
        let length = unsafe {
            libc::getxattr(
                target_c.as_ptr(),
                name.as_ptr(),
                std::ptr::null_mut(),
                0,
                0,
                0,
            )
        };
        if drop_properties {
            assert_eq!(length, -1);
            assert_eq!(
                io::Error::last_os_error().raw_os_error(),
                Some(libc::ENOATTR)
            );
        } else {
            assert_eq!(usize::try_from(length).unwrap(), value.len());
        }
    }
}

#[test]
fn enametoolong_distinguishes_component_name_from_total_path() {
    let err = io::Error::from_raw_os_error(libc::ENAMETOOLONG);
    let long_leaf = PathBuf::from("/tmp").join("a".repeat(256));
    assert_eq!(failure(&long_leaf, &err).reason, FailReason::NameTooLong);

    let mut deep = PathBuf::from("/tmp");
    for _ in 0..12 {
        deep.push("segment_of_safe_length_100_bytes".repeat(3));
    }
    assert_eq!(failure(&deep, &err).reason, FailReason::PathTooLong);
}
