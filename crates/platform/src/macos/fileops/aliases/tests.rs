// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::collections::HashSet;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::sync::{Arc, Barrier};

use super::*;

#[test]
fn only_resident_regular_finder_aliases_reach_the_bookmark_reader() {
    use arke_core::fake::FakeFs;
    use arke_core::fs::{Fs, RealFs};
    use arke_core::{Entry, EntryKind};

    let temp = tempfile::tempdir().unwrap();
    let plain = temp.path().join("ordinary.alias");
    fs::write(&plain, b"ordinary file").unwrap();
    let alias = create_aliases(std::slice::from_ref(&plain), temp.path(), label)
        .unwrap()
        .remove(0);
    let link = temp.path().join("link");
    symlink(&alias, &link).unwrap();
    let socket = temp.path().join("socket");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let reject = |path: &Path, fs: &dyn Fs| {
        assert!(alias_target_with(path, fs, |_| panic!("unexpected bookmark read")).is_err());
    };
    for path in [&plain, &link, &socket, temp.path()] {
        reject(path, &RealFs);
    }
    let offline = FakeFs::new();
    let name = alias.file_name().unwrap().to_str().unwrap();
    let entry = Entry::new(name, EntryKind::File, 4096, None, 0x1000)
        .with_mode(RealFs.stat(&alias).unwrap().mode);
    assert!(entry.is_cloud_placeholder());
    offline.insert_dir(temp.path(), vec![entry]);
    reject(&alias, &*offline);
    assert_eq!(offline.statted().as_slice(), std::slice::from_ref(&alias));
    assert_eq!(resolved(&alias), plain.canonicalize().unwrap());
}

fn label(name: &str) -> String {
    format!("{name} alias")
}

fn resolved(path: &Path) -> PathBuf {
    alias_target(path).unwrap().canonicalize().unwrap()
}

#[test]
fn native_aliases_resolve_unicode_files_and_folders_without_changing_the_sources() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join(r"報告 #1%\draft.txt");
    let folder = temp.path().join("資料 📁");
    let destination = temp.path().join("aliases");
    fs::write(&file, b"source contents").unwrap();
    fs::create_dir(&folder).unwrap();
    fs::create_dir(&destination).unwrap();
    let made = create_aliases(&[file.clone(), folder.clone()], &destination, label).unwrap();
    assert_eq!(made.len(), 2);
    for (alias, target) in made.iter().zip([&file, &folder]) {
        let metadata = fs::symlink_metadata(alias).unwrap();
        assert!(metadata.is_file());
        assert!(!metadata.file_type().is_symlink());
        assert_eq!(alias.extension().unwrap(), "alias");
        assert_eq!(resolved(alias), target.canonicalize().unwrap());
    }
    fs::remove_file(&made[0]).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"source contents");
    assert!(folder.is_dir());
}

#[test]
fn an_alias_follows_a_same_volume_move_and_reports_a_missing_target() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("original.txt");
    let moved = temp.path().join("renamed.txt");
    fs::write(&source, b"payload").unwrap();
    let made = create_aliases(std::slice::from_ref(&source), temp.path(), label).unwrap();
    fs::rename(&source, &moved).unwrap();
    assert_eq!(resolved(&made[0]), moved.canonicalize().unwrap());
    fs::remove_file(&moved).unwrap();
    assert!(alias_target(&made[0]).is_err());
    let ordinary = temp.path().join("ordinary.alias");
    fs::write(&ordinary, b"not a Finder alias").unwrap();
    assert!(alias_target(&ordinary).is_err());
}

#[test]
fn occupied_files_directories_and_dangling_links_are_never_replaced() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source.txt");
    fs::write(&source, b"payload").unwrap();
    let first = temp.path().join("source.txt alias.alias");
    let second = temp.path().join("source.txt alias (2).alias");
    let third = temp.path().join("source.txt alias (3).alias");
    fs::write(&first, b"keep this file").unwrap();
    fs::create_dir(&second).unwrap();
    symlink("unavailable", &third).unwrap();
    let made = create_aliases(std::slice::from_ref(&source), temp.path(), label).unwrap();
    assert_eq!(made, [temp.path().join("source.txt alias (4).alias")]);
    assert_eq!(resolved(&made[0]), source.canonicalize().unwrap());
    assert_eq!(fs::read(&first).unwrap(), b"keep this file");
    assert!(second.is_dir());
    assert_eq!(fs::read_link(&third).unwrap(), Path::new("unavailable"));
}

#[test]
fn concurrent_alias_creators_publish_distinct_complete_files() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source.txt");
    fs::write(&source, b"payload").unwrap();
    let barrier = Arc::new(Barrier::new(8));
    let aliases = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let source = &source;
                let barrier = Arc::clone(&barrier);
                let folder = temp.path();
                scope.spawn(move || {
                    barrier.wait();
                    create_aliases(std::slice::from_ref(source), folder, label).unwrap()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect::<HashSet<_>>()
    });
    assert_eq!(aliases.len(), 8);
    for alias in aliases {
        assert_eq!(resolved(&alias), source.canonicalize().unwrap());
    }
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 9);
}

#[test]
fn a_failed_item_preserves_and_reports_partial_batch_completion() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("file.txt");
    let missing = temp.path().join("missing.txt");
    let folder = temp.path().join("folder");
    let destination = temp.path().join("aliases");
    fs::write(&file, b"payload").unwrap();
    fs::create_dir(&folder).unwrap();
    fs::create_dir(&destination).unwrap();
    let error = create_aliases(
        &[file.clone(), missing.clone(), folder.clone()],
        &destination,
        label,
    )
    .unwrap_err();
    let PlatformError::Items { failed } = error else {
        panic!("expected per-item failures");
    };
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].path, missing);
    assert_eq!(failed[0].reason, arke_core::failure::FailReason::Gone);
    assert_eq!(
        resolved(&destination.join("file.txt alias.alias")),
        file.canonicalize().unwrap()
    );
    assert_eq!(
        resolved(&destination.join("folder alias.alias")),
        folder.canonicalize().unwrap()
    );
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 2);
}

#[test]
fn invalid_paths_and_labels_cannot_write_outside_the_destination() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("source.txt");
    let destination = temp.path().join("aliases");
    fs::write(&file, b"payload").unwrap();
    fs::create_dir(&destination).unwrap();
    for label in ["../escape", "/absolute", "bad\0name"] {
        let error = create_aliases(std::slice::from_ref(&file), &destination, |_| {
            label.to_owned()
        })
        .unwrap_err();
        assert!(matches!(error, PlatformError::Items { .. }));
    }
    for path in [Path::new("relative"), Path::new("/invalid\0path")] {
        assert!(create_aliases(&[], path, label).is_err());
        assert!(alias_target(path).is_err());
    }
    assert!(create_aliases(&[PathBuf::from("relative")], &destination, label).is_err());
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 2);
}

#[test]
fn a_denied_destination_preserves_the_source_and_leaves_no_partial_alias() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source.txt");
    let destination = temp.path().join("aliases");
    fs::write(&source, b"payload").unwrap();
    fs::create_dir(&destination).unwrap();
    fs::set_permissions(&destination, fs::Permissions::from_mode(0o555)).unwrap();
    let result = create_aliases(std::slice::from_ref(&source), &destination, label);
    fs::set_permissions(&destination, fs::Permissions::from_mode(0o755)).unwrap();
    let PlatformError::Items { failed } = result.unwrap_err() else {
        panic!("expected per-item failure");
    };
    assert_eq!(
        failed[0].reason,
        arke_core::failure::FailReason::AccessDenied
    );
    assert_eq!(fs::read(&source).unwrap(), b"payload");
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
}
