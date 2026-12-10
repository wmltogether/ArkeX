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
            parent: folder.clone(),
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
