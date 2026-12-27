// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use super::*;

#[test]
fn compressed_tar_reads_across_stream_boundaries() {
    let sb = Sandbox::new("compressed-tar");
    let data = b"ArkeX reads compressed tar archives.\n";
    // Each fixture splits the first tar header between compression streams.
    for (name, bytes) in [
        (
            "tar-streams.tar.bz2",
            &include_bytes!("fixtures/tar-streams.tar.bz2")[..],
        ),
        (
            "tar-streams.tar.xz",
            &include_bytes!("fixtures/tar-streams.tar.xz")[..],
        ),
        (
            "tar-streams.tar.zst",
            &include_bytes!("fixtures/tar-streams.tar.zst")[..],
        ),
    ] {
        let path = sb.0.join(name);
        fs::write(&path, bytes).unwrap();
        let kind = archive_kind(name).unwrap();
        let listing = list_path(kind, &path, 10, &fake_big5).unwrap();
        assert_eq!(listing.items.len(), 1, "{name}");
        assert_eq!(listing.items[0].path, "sample.txt", "{name}");

        let dest = sb.0.join(format!("{name}-out"));
        let cancel = AtomicBool::new(false);
        let summary = extract(&path, &dest, kind, &opts(&cancel, &|_| {})).unwrap();
        assert_eq!(summary.files, 1, "{name}");
        assert_eq!(fs::read(dest.join("sample.txt")).unwrap(), data, "{name}");
        let tree = super::tree::tree_of(&path);
        let item = tree.find("sample.txt").unwrap();
        assert_eq!(tree.node(item).size, data.len() as u64, "{name}");
        let content = read_item(&path, &tree, item, 1024, &opts(&cancel, &|_| {}))
            .unwrap()
            .unwrap();
        assert!(content.whole, "{name}");
        assert_eq!(content.bytes, data, "{name}");
        let cancelled = AtomicBool::new(true);
        let tree = read_tree(&path, kind, &super::tree::tree_opts(&cancelled)).unwrap();
        assert!(!tree.is_complete(), "{name}");
        assert!(tree.is_empty(), "{name}");
    }
}

#[test]
fn gzip_lists_and_extracts_members_as_one_file() {
    let sb = Sandbox::new("gzip");
    let path = sb.0.join("sample.txt.GZ");
    let mut file = File::create(&path).unwrap();
    for text in [b"one", b"two"] {
        let mut gzip = flate2::write::GzEncoder::new(&mut file, flate2::Compression::fast());
        gzip.write_all(text).unwrap();
        gzip.finish().unwrap();
    }
    drop(file);

    assert_eq!(archive_kind("sample.txt.GZ"), Some(ArchiveKind::Gzip));
    assert_eq!(archive_kind("sample.tar.gz"), Some(ArchiveKind::TarGz));
    let listing = list_path(ArchiveKind::Gzip, &path, 10, &fake_big5).unwrap();
    assert_eq!(listing.items.len(), 1);
    assert_eq!(listing.items[0].path, "sample.txt");

    let dest = sb.0.join("out");
    let cancel = AtomicBool::new(false);
    let options = opts(&cancel, &|_| {});
    let summary = extract(&path, &dest, ArchiveKind::Gzip, &options).unwrap();
    assert_eq!(summary.files, 1);
    let result = dest.join("sample.txt");
    assert_eq!(fs::read(&result).unwrap(), b"onetwo");
    let tree = super::tree::tree_of(&path);
    let item = tree.find("sample.txt").unwrap();
    assert_eq!(tree.kind(), ArchiveKind::Gzip);
    assert_eq!(tree.node(item).size, 6);
    let content = read_item(&path, &tree, item, 100, &options)
        .unwrap()
        .unwrap();
    assert_eq!(content.bytes, b"onetwo");
    assert!(content.whole);
    let selected = sb.0.join("selected");
    let summary = extract_items(&path, &tree, &[item], &selected, &options).unwrap();
    assert_eq!(summary.files, 1);
    assert_eq!(fs::read(selected.join("sample.txt")).unwrap(), b"onetwo");

    fs::write(&result, b"keep this file").unwrap();
    let summary = extract(&path, &dest, ArchiveKind::Gzip, &options).unwrap();
    assert_eq!(summary.skipped_existing, 1);
    assert_eq!(fs::read(&result).unwrap(), b"keep this file");
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[test]
fn invalid_rar_reports_the_expected_format() {
    let sb = Sandbox::new("invalid-rar");
    let path = sb.0.join("bad.rar");
    fs::write(&path, b"Rar! but not really").unwrap();
    let error = list_path(ArchiveKind::Rar, &path, 10, &fake_big5).unwrap_err();
    assert!(matches!(
        error,
        ArchiveError::NotSystemFormat { format: "RAR", .. }
    ));
    assert!(error.to_string().contains("RAR"));
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[test]
fn bundled_libarchive_lists_and_extracts_rar() {
    assert_eq!(libarchive::version(), (3_008_011, 3_008_011));
    let sb = Sandbox::new("rar");
    let path = sb.0.join("資料.rar");
    let name = "資料.txt";
    let data = b"stored RAR data";
    let mut archive = b"Rar!\x1a\x07\x01\x00".to_vec();

    // This test's small RAR5 headers and lengths fit in one-byte vints.
    let append_header = |archive: &mut Vec<u8>, header: &[u8]| {
        let mut block = vec![u8::try_from(header.len()).unwrap()];
        block.extend_from_slice(header);
        archive.extend_from_slice(&crc32fast::hash(&block).to_le_bytes());
        archive.extend_from_slice(&block);
    };
    append_header(&mut archive, &[1, 0, 0]);
    let size = u8::try_from(data.len()).unwrap();
    let mut file_header = vec![2, 2, size, 4, size, 0];
    file_header.extend_from_slice(&crc32fast::hash(data).to_le_bytes());
    file_header.extend([0, 0, u8::try_from(name.len()).unwrap()]);
    file_header.extend_from_slice(name.as_bytes());
    append_header(&mut archive, &file_header);
    archive.extend_from_slice(data);
    append_header(&mut archive, &[5, 0, 0]);
    fs::write(&path, archive).unwrap();

    let listing = list_path(ArchiveKind::Rar, &path, 10, &fake_big5).unwrap();
    assert_eq!(listing.items.len(), 1);
    assert_eq!(listing.items[0].path, name);
    assert_eq!(listing.items[0].size, u64::from(size));

    let dest = sb.0.join("out");
    let cancel = AtomicBool::new(false);
    let options = opts(&cancel, &|_| {});
    let summary = extract(&path, &dest, ArchiveKind::Rar, &options).unwrap();
    assert_eq!(summary.files, 1);
    assert_eq!(fs::read(dest.join(name)).unwrap(), data);
}
