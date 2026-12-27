// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::sync::Arc;

use super::*;
use crate::{Fs as _, RealFs};

#[test]
fn production_listings_match_scalar_metadata_across_batches() {
    let root = std::env::var_os("ARKEX_VOLUME_TEST_MOUNT")
        .map_or_else(tempfile::tempdir, tempfile::tempdir_in)
        .unwrap();
    for i in 0..1400 {
        std::fs::write(root.path().join(format!("entry-{i}")), b"fixture").unwrap();
    }
    for name in [".dotfile", "日本語\\name", "Case", "case", "readonly"] {
        std::fs::write(root.path().join(name), b"metadata").unwrap();
    }
    std::fs::set_permissions(
        root.path().join("readonly"),
        std::fs::Permissions::from_mode(0o400),
    )
    .unwrap();
    std::fs::create_dir(root.path().join("directory")).unwrap();
    symlink("directory", root.path().join("directory-link")).unwrap();
    symlink("readonly", root.path().join("file-link")).unwrap();
    symlink("missing", root.path().join("dangling")).unwrap();
    std::fs::hard_link(root.path().join("readonly"), root.path().join("hardlink")).unwrap();
    let fifo = CString::new(root.path().join("fifo").as_os_str().as_bytes()).unwrap();
    // SAFETY: fifo is a NUL-terminated path in an owned temporary fixture.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let sparse = File::create(root.path().join("sparse")).unwrap();
    sparse.set_len(5 * 1024 * 1024 * 1024).unwrap();
    sparse
        .set_modified(UNIX_EPOCH - Duration::from_secs(7))
        .unwrap();

    let expected: BTreeMap<_, _> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|item| {
            let item = item.unwrap();
            let mut entry = Entry::from_dir_entry(&item).unwrap();
            if entry.is_link() {
                entry.kind = crate::fs::posix_link_kind(&item.path());
            }
            (Arc::clone(&entry.name), entry)
        })
        .collect();
    let native = read_dir(root.path()).expect("The APFS fixture must use the bulk reader");
    let actual: Vec<_> = native.unwrap().collect::<io::Result<_>>().unwrap();
    assert_eq!(actual.len(), expected.len());
    let actual: Vec<_> = RealFs
        .read_dir(root.path())
        .unwrap()
        .collect::<io::Result<_>>()
        .unwrap();
    assert_eq!(actual.len(), expected.len());
    for entry in actual {
        let scalar = &expected[&entry.name];
        assert_eq!(entry.kind, scalar.kind, "{}", entry.name);
        assert_eq!(entry.size, scalar.size, "{}", entry.name);
        assert_eq!(entry.modified, scalar.modified, "{}", entry.name);
        assert_eq!(entry.created, scalar.created, "{}", entry.name);
        assert_eq!(entry.changed, scalar.changed, "{}", entry.name);
        assert_eq!(entry.mode, scalar.mode, "{}", entry.name);
        assert_eq!(entry.attributes, scalar.attributes, "{}", entry.name);
        assert_eq!(
            entry.allocated_size, scalar.allocated_size,
            "{}",
            entry.name
        );
        assert_eq!(entry.is_hidden(), scalar.is_hidden(), "{}", entry.name);
    }
}

#[test]
fn invalid_and_denied_records_do_not_become_missing_entries() {
    for size in 0..size_of::<libc::attribute_set_t>() {
        assert_eq!(
            decode_entry(&vec![0; size]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
    let mut denied = Vec::new();
    for field in [ATTR_CMN_ERROR | libc::ATTR_CMN_RETURNED_ATTRS, 0, 0, 0, 0] {
        denied.extend(field.to_ne_bytes());
    }
    denied.extend(libc::EACCES.to_ne_bytes());
    assert_eq!(
        decode_entry(&denied).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    denied.truncate(size_of::<libc::attribute_set_t>());
    assert_eq!(
        decode_entry(&denied).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    let mut record = [0_u8; 140];
    record[..4].copy_from_slice(&(REQUIRED | libc::ATTR_CMN_RETURNED_ATTRS).to_ne_bytes());
    record[12..16].copy_from_slice(&FILE.to_ne_bytes());
    record[20..24].copy_from_slice(&116_i32.to_ne_bytes());
    record[24..28].copy_from_slice(&2_u32.to_ne_bytes());
    record[28..32].copy_from_slice(&1_u32.to_ne_bytes());
    record[136] = b'a';
    assert_eq!(&*decode_entry(&record).unwrap().name, "a");
    for offset in [i32::MIN, -1, 0, i32::MAX] {
        record[20..24].copy_from_slice(&offset.to_ne_bytes());
        assert_eq!(
            decode_entry(&record).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
