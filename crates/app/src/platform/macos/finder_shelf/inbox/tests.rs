use super::*;
use serde_json::json;
use std::fs::Permissions;
use std::os::unix::fs::{PermissionsExt as _, symlink};
pub(crate) struct RestoreMode<'a>(pub(crate) &'a Path, pub(crate) u32);

impl Drop for RestoreMode<'_> {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(self.0, Permissions::from_mode(self.1));
    }
}

pub(crate) fn write_scopes(container: &Path, roots: &[&Path]) {
    let payload = json!({
        "version": 1,
        "roots": roots.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>(),
    });
    std::fs::write(
        container.join(SCOPES_FILE_NAME),
        serde_json::to_vec(&payload).unwrap(),
    )
    .unwrap();
}

pub(crate) fn write_batch(container: &Path, name: &str, paths: &[String]) {
    let inbox = container.join(INBOX_DIR_NAME);
    std::fs::create_dir_all(&inbox).unwrap();
    let payload = json!({
        "version": 1,
        "paths": paths,
    });
    std::fs::write(inbox.join(name), serde_json::to_vec(&payload).unwrap()).unwrap();
}

#[test]
fn scope_accessor_reads_empty_default_and_writes_atomically_in_existing_group_only() {
    let tmp = tempfile::tempdir().unwrap();
    let missing_group = tmp.path().join("does-not-exist");
    assert_eq!(
        read_scopes_in(&missing_group),
        Err(FinderShelfScopeError::Unavailable)
    );
    assert_eq!(
        write_scopes_in(&missing_group, &[]),
        Err(FinderShelfScopeError::Unavailable)
    );
    assert!(!missing_group.exists());

    let container = tmp.path().join("group");
    let dir_a = tmp.path().join("alpha");
    let dir_b = tmp.path().join("beta");
    let regular = tmp.path().join("file.txt");
    std::fs::create_dir_all(&container).unwrap();
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    std::fs::write(&regular, b"not a dir").unwrap();

    assert_eq!(read_scopes_in(&container), Ok(Vec::new()));

    let saved = write_scopes_in(
        &container,
        &[
            dir_a.clone(),
            regular,
            dir_b.clone(),
            dir_a.clone(),
            PathBuf::from("relative/dir"),
        ],
    )
    .unwrap();
    let canon_a = std::fs::canonicalize(&dir_a).unwrap();
    let canon_b = std::fs::canonicalize(&dir_b).unwrap();
    assert_eq!(saved, vec![canon_a.clone(), canon_b.clone()]);
    assert_eq!(read_scopes_in(&container), Ok(vec![canon_a, canon_b]));
    assert_eq!(std::fs::read_dir(&container).unwrap().count(), 1);
    assert_eq!(
        write_scopes_in(&container, &[PathBuf::from("/")]),
        Err(FinderShelfScopeError::Invalid)
    );
    assert_eq!(
        write_scopes_in(&container, &[PathBuf::from("/Users")]),
        Err(FinderShelfScopeError::Invalid)
    );
    assert_eq!(read_scopes_in(&container).unwrap().len(), 2);
}
#[test]
fn empty_or_missing_scopes_rejects_all_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let container = tmp.path().join("group");
    let file = tmp.path().join("allowed-nowhere.txt");
    std::fs::create_dir_all(&container).unwrap();
    std::fs::write(&file, b"hello").unwrap();

    write_batch(
        &container,
        "001-unscoped.json",
        &[file.to_string_lossy().into_owned()],
    );
    let result = Scan::default().drain(&container);
    assert!(result.items.is_empty());
    assert!(result.ack_batches.is_empty());
    assert_eq!(result.skipped, 1);
    assert!(
        !container
            .join(INBOX_DIR_NAME)
            .join("001-unscoped.json")
            .exists()
    );
}
#[test]
fn transiently_unreadable_scopes_retains_valid_batches() {
    let tmp = tempfile::tempdir().unwrap();
    let container = tmp.path().join("group");
    let scoped = tmp.path().join("scoped");
    let file = scoped.join("keep.txt");
    std::fs::create_dir_all(&container).unwrap();
    std::fs::create_dir_all(&scoped).unwrap();
    std::fs::write(&file, b"keep").unwrap();

    write_scopes(&container, &[&scoped]);
    let scopes_path = container.join(SCOPES_FILE_NAME);
    std::fs::set_permissions(&scopes_path, Permissions::from_mode(0o000)).unwrap();
    let _restore = RestoreMode(&scopes_path, 0o600);
    if std::fs::read(&scopes_path).is_ok() {
        return;
    }

    write_batch(
        &container,
        "001-retained.json",
        &[file.to_string_lossy().into_owned()],
    );
    let result = Scan::default().drain(&container);
    assert!(result.items.is_empty());
    assert!(result.ack_batches.is_empty());
    assert!(
        container
            .join(INBOX_DIR_NAME)
            .join("001-retained.json")
            .exists()
    );
}
#[test]
fn inbox_filename_skips_hidden_and_partial_temp_files() {
    assert!(is_valid_inbox_filename("001-batch.json"));
    for skipped in [
        "",
        ".001-batch.json",
        ".DS_Store",
        "001-batch.json.tmp",
        "001-batch.part",
        "batch.txt",
        "nested/batch.json",
    ] {
        assert!(
            !is_valid_inbox_filename(skipped),
            "expected skip for {skipped}"
        );
    }
}
#[test]
fn drain_accepts_scoped_mixed_selection_and_retains_valid_batch_until_ack() {
    let tmp = tempfile::tempdir().unwrap();
    let container = tmp.path().join("group");
    let scoped = tmp.path().join("scoped");
    let scoped_sibling = tmp.path().join("scoped-other");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&container).unwrap();
    std::fs::create_dir_all(&scoped).unwrap();
    std::fs::create_dir_all(&scoped_sibling).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    let file_a = scoped.join("alpha.txt");
    let sub_dir = scoped.join("folder");
    let nested_file = sub_dir.join("beta.md");
    let sibling_file = scoped_sibling.join("sneaky.txt");
    let outside_file = outside.join("secret.txt");
    let link_escape = scoped.join("escape-link");
    let link_dir_escape = scoped.join("escape-dir-link");
    let link_from_outside = outside.join("link-into-scoped");
    let broken_link = scoped.join("broken-link");
    let link_internal = scoped.join("internal-link");

    std::fs::write(&file_a, b"alpha").unwrap();
    std::fs::create_dir_all(&sub_dir).unwrap();
    std::fs::write(&nested_file, b"beta").unwrap();
    std::fs::write(&sibling_file, b"sibling").unwrap();
    std::fs::write(&outside_file, b"secret").unwrap();
    symlink(&outside_file, &link_escape).unwrap();
    symlink(&outside, &link_dir_escape).unwrap();
    symlink(&file_a, &link_from_outside).unwrap();
    symlink(scoped.join("missing-target"), &broken_link).unwrap();
    symlink(&nested_file, &link_internal).unwrap();

    write_scopes(&container, &[&scoped]);

    let inbox = container.join(INBOX_DIR_NAME);
    std::fs::create_dir_all(&inbox).unwrap();
    // Partial temp and hidden staging files must remain untouched.
    std::fs::write(inbox.join(".staging.json"), b"partial").unwrap();
    std::fs::write(inbox.join("in-progress.json.tmp"), b"partial").unwrap();
    // Symlink inside inbox must never be read or followed.
    symlink(&outside_file, inbox.join("symlinked.json")).unwrap();
    // Malformed batch must be dropped without blocking valid batches.
    std::fs::write(inbox.join("000-malformed.json"), b"{not json").unwrap();
    // Unsupported version batch must be dropped.
    std::fs::write(
        inbox.join("001-bad-version.json"),
        br#"{"version":99,"paths":["/tmp"]}"#,
    )
    .unwrap();

    let traversal_path = format!("{}/../outside/secret.txt", scoped.display());
    write_batch(
        &container,
        "002-valid.json",
        &[
            file_a.to_string_lossy().into_owned(),
            outside_file.to_string_lossy().into_owned(),
            sibling_file.to_string_lossy().into_owned(),
            sub_dir.to_string_lossy().into_owned(),
            link_escape.to_string_lossy().into_owned(),
            link_dir_escape
                .join("secret.txt")
                .to_string_lossy()
                .into_owned(),
            link_from_outside.to_string_lossy().into_owned(),
            broken_link.to_string_lossy().into_owned(),
            traversal_path,
            "relative/path.txt".to_owned(),
            format!("{}/bad\0name", scoped.display()),
            file_a.to_string_lossy().into_owned(),
            link_internal.to_string_lossy().into_owned(),
            nested_file.to_string_lossy().into_owned(),
            scoped.join("vanished.txt").to_string_lossy().into_owned(),
        ],
    );

    let result = Scan::default().drain(&container);
    let canon_a = std::fs::canonicalize(&file_a).unwrap();
    let canon_sub = std::fs::canonicalize(&sub_dir).unwrap();
    let canon_nested = std::fs::canonicalize(&nested_file).unwrap();
    assert_eq!(
        result.items,
        vec![(canon_a, false), (canon_sub, true), (canon_nested, false)]
    );
    // Valid batch is retained in ack_batches until durable Shelf persistence succeeds.
    assert_eq!(result.ack_batches, vec![inbox.join("002-valid.json")]);
    assert!(inbox.join("002-valid.json").exists());
    // 2 bad batch files + 10 invalid paths in 002-valid.json.
    assert_eq!(result.skipped, 12);
    assert_eq!(result.unlinked_during_scan, 2);
    assert!(!result.has_more);

    // Permanently malformed batches were dropped; temp/hidden/symlink entries stay untouched.
    assert!(!inbox.join("000-malformed.json").exists());
    assert!(!inbox.join("001-bad-version.json").exists());
    assert!(inbox.join(".staging.json").exists());
    assert!(inbox.join("in-progress.json.tmp").exists());
    assert!(std::fs::symlink_metadata(inbox.join("symlinked.json")).is_ok());
}

#[test]
fn blocked_batches_and_scan_budget_do_not_starve_readable_work() {
    for noise_count in [0, MAX_INBOX_ENTRIES_SCANNED + 1] {
        let temp = tempfile::tempdir().unwrap();
        let container = temp.path().join("group");
        let scope = temp.path().join("scope");
        std::fs::create_dir_all(&container).unwrap();
        std::fs::create_dir_all(&scope).unwrap();
        let target = scope.join("note.txt");
        std::fs::write(&target, b"fixture").unwrap();
        write_scopes(&container, &[&scope]);
        let mut blocked = Vec::new();
        for i in 0..MAX_BATCHES_PER_DRAIN {
            let name = format!("{i:03}.json");
            write_batch(&container, &name, &[target.to_string_lossy().into_owned()]);
            let path = container.join(INBOX_DIR_NAME).join(name);
            std::fs::set_permissions(&path, Permissions::from_mode(0o000)).unwrap();
            blocked.push(path);
        }
        let restore = blocked
            .iter()
            .map(|p| RestoreMode(p, 0o600))
            .collect::<Vec<_>>();
        if std::fs::read(&blocked[0]).is_ok() {
            return;
        }
        for i in 0..noise_count {
            std::fs::write(
                container
                    .join(INBOX_DIR_NAME)
                    .join(format!("noise-{i}.txt")),
                b"",
            )
            .unwrap();
        }
        write_batch(
            &container,
            "zzz-readable.json",
            &[target.to_string_lossy().into_owned()],
        );
        let readable = container.join(INBOX_DIR_NAME).join("zzz-readable.json");
        let mut scan = Scan::default();
        let mut accepted = Vec::new();
        let mut passes = 0;
        loop {
            let result = scan.drain(&container);
            accepted.extend(result.items);
            passes += 1;
            assert!(passes < 20, "one scan must finish despite retained batches");
            if !result.has_more {
                break;
            }
        }
        assert_eq!(accepted, [(target.canonicalize().unwrap(), false)]);
        assert!(readable.exists(), "acknowledgement waits for durable save");
        assert!(blocked.iter().all(|path| path.exists()));
        assert!(passes > 1);
        assert!(!scan.drain(&container).has_more);
        drop(restore);
    }
}
