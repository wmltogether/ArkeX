// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What is extracted keeps the dates the archive has for it, files and folders (#1544).

use super::*;
use std::time::{Duration, SystemTime};

/// A clock eight hours ahead of UTC.
#[expect(
    clippy::unnecessary_wraps,
    reason = "matches the zip writer's time callback"
)]
pub(super) fn east_of_utc(at: SystemTime) -> Option<[u16; 6]> {
    let secs = at.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
    let local = i64::try_from(secs).unwrap() + 8 * 3600;
    let (y, m, d) = crate::time::civil_from_days(local.div_euclid(86_400));
    let of_day = local.rem_euclid(86_400);
    Some([y, m, d, of_day / 3600, of_day / 60 % 60, of_day % 60].map(|n| n as u16))
}

/// The items of [`dated_tree`] and how many days before 2024 each is dated.
const ITEMS: [(&str, u64); 4] = [
    ("d", 10),
    ("d/a.txt", 400),
    ("d/sub", 20),
    ("d/sub/b.txt", 3),
];

fn date(days_before: u64) -> SystemTime {
    // An even second: a zip keeps two of them apart at best.
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_704_067_200 + 4 - days_before * 86_400)
}

/// A folder `d` with a file and a subfolder with another, every one dated.
fn dated_tree(root: &Path) {
    fs::create_dir_all(root.join("d/sub")).unwrap();
    let (files, folders): (Vec<_>, Vec<_>) =
        ITEMS.into_iter().partition(|(name, _)| name.contains('.'));
    for (name, days) in files {
        let mut file = File::create(root.join(name)).unwrap();
        file.write_all(name.as_bytes()).unwrap();
        file.set_modified(date(days)).unwrap();
    }
    let folders: Vec<_> = folders
        .into_iter()
        .map(|(name, days)| (PathBuf::from(name), date(days)))
        .collect();
    super::super::dates::set_folders(root, &folders);
    assert_dates(root, "the tree itself");
}

fn modified(path: &Path) -> SystemTime {
    fs::metadata(path).unwrap().modified().unwrap()
}

fn assert_dates(out: &Path, what: &str) {
    for (name, days) in ITEMS {
        assert_eq!(modified(&out.join(name)), date(days), "{what}: {name}");
    }
}

fn extracted(sb: &Sandbox, archive: &Path, workers: usize) -> PathBuf {
    let name = archive.file_name().unwrap().to_string_lossy();
    let out = sb.0.join(format!("out-{name}-{workers}"));
    let cancel = AtomicBool::new(false);
    let options = ExtractOptions {
        workers,
        ..opts(&cancel, &|_| {})
    };
    extract(archive, &out, archive_kind(&name).unwrap(), &options).unwrap();
    out
}

/// A zip Arke made has local times only.
#[test]
fn a_zip_gives_back_the_dates_it_was_made_with() {
    let sb = Sandbox::new("dates-zip");
    dated_tree(&sb.0);
    // Enough files for several threads.
    for i in 0..40 {
        let file = File::create(sb.0.join(format!("d/sub/{i}"))).unwrap();
        file.set_modified(date(i)).unwrap();
    }
    let folders = [
        (PathBuf::from("d"), date(10)),
        (PathBuf::from("d/sub"), date(20)),
    ];
    super::super::dates::set_folders(&sb.0, &folders);
    let zip = sb.0.join("made.zip");
    let cancel = AtomicBool::new(false);
    let options = CompressOptions {
        cancel: &cancel,
        progress: &|_| {},
        local_time: &east_of_utc,
    };
    compress(&[sb.0.join("d")], &zip, &options).unwrap();
    for workers in [1, 4] {
        let out = extracted(&sb, &zip, workers);
        assert_dates(&out, "zip");
        for i in 0..40 {
            assert_eq!(modified(&out.join(format!("d/sub/{i}"))), date(i));
        }
        // Moved up one level, as the app does with the one folder of an archive (#450).
        flatten_single_folder(&out).unwrap();
        assert_eq!(modified(&out.join("sub")), date(20));
    }
}

#[test]
fn a_tar_gives_back_its_dates() {
    let sb = Sandbox::new("dates-tar");
    dated_tree(&sb.0);
    let path = sb.0.join("made.tar");
    let mut tar = tar::Builder::new(File::create(&path).unwrap());
    tar.append_dir_all("d", sb.0.join("d")).unwrap();
    tar.finish().unwrap();
    drop(tar);
    assert_dates(&extracted(&sb, &path, 1), "tar");
}

/// The formats Windows' own tar.exe writes: a zip with the exact UTC times beside the local ones,
/// a 7z, and an xz tar through the bundled readers.
#[cfg(windows)]
#[test]
fn archives_of_windows_tar_give_back_their_dates() {
    let Some(tar) = windows_tar() else {
        return;
    };
    let sb = Sandbox::new("dates-system");
    dated_tree(&sb.0);
    for (name, format) in [
        ("made.zip", "zip"),
        ("made.7z", "7zip"),
        ("made.tar.xz", "pax"),
    ] {
        let path = sb.0.join(name);
        let xz = format == "pax";
        let made = std::process::Command::new(&tar)
            .args([
                "--format".as_ref(),
                format.as_ref(),
                if xz { "-cJf" } else { "-cf" }.as_ref(),
                path.as_os_str(),
                "-C".as_ref(),
                sb.0.as_os_str(),
                "d".as_ref(),
            ])
            .status()
            .is_ok_and(|status| status.success());
        // An older tar.exe doesn't write them all.
        if !made {
            continue;
        }
        let out = extracted(&sb, &path, 1);
        for (item, days) in ITEMS {
            // tar.exe keeps fractions, the file system's own steps of 100 ns.
            assert_eq!(modified(&out.join(item)), date(days), "{name}: {item}");
        }
    }
}

/// What the dates cost: many small files in many folders, with and without them (a zip of local
/// times only, whose dates can't be told without a clock).
#[test]
#[ignore = "benchmark; run manually"]
#[expect(clippy::print_stderr, reason = "the result")]
fn dates_cost_next_to_nothing() {
    let sb = Sandbox::new("dates-speed");
    let zip = sb.0.join("many.zip");
    let mut writer = zip::ZipWriter::new(File::create(&zip).unwrap());
    let time = zip::DateTime::from_date_and_time(2020, 2, 2, 2, 2, 2).unwrap();
    let options = SimpleFileOptions::default().last_modified_time(time);
    for i in 0..200 {
        if i % 10 == 0 {
            let folder = format!("d{}", i / 10);
            writer.add_directory(folder, options).unwrap();
        }
        let name = format!("d{}/{i}.txt", i / 10);
        writer.start_file(name, options).unwrap();
        writer.write_all(&[b'x'; 2000]).unwrap();
    }
    writer.finish().unwrap();
    let cancel = AtomicBool::new(false);
    let run = |local_time: &(dyn Fn(SystemTime) -> Option<[u16; 6]> + Sync), workers| {
        let out = sb.0.join("out");
        let options = ExtractOptions {
            local_time,
            workers,
            ..opts(&cancel, &|_| {})
        };
        let start = std::time::Instant::now();
        extract(&zip, &out, ArchiveKind::Zip, &options).unwrap();
        let took = start.elapsed();
        fs::remove_dir_all(&out).unwrap();
        took
    };
    for workers in [1, 4] {
        let (mut without, mut with) = (Vec::new(), Vec::new());
        for _ in 0..7 {
            without.push(run(&|_| None, workers));
            with.push(run(&east_of_utc, workers));
        }
        without.sort();
        with.sort();
        eprintln!(
            "{workers} threads, 200 files, median: {:?} without dates, {:?} with",
            without[3], with[3]
        );
    }
}

/// A folder that was there is the user's: it isn't dated by the archive, only what is new is.
#[test]
fn a_folder_already_there_keeps_its_own_date() {
    let sb = Sandbox::new("dates-there");
    dated_tree(&sb.0);
    let path = sb.0.join("made.tar");
    let mut tar = tar::Builder::new(File::create(&path).unwrap());
    tar.append_dir_all("d", sb.0.join("d")).unwrap();
    tar.append_dir_all("new", sb.0.join("d/sub")).unwrap();
    tar.finish().unwrap();
    drop(tar);
    let out = sb.0.join("out");
    fs::create_dir_all(out.join("D")).unwrap();
    let cancel = AtomicBool::new(false);
    extract(&path, &out, ArchiveKind::Tar, &opts(&cancel, &|_| {})).unwrap();
    assert_ne!(modified(&out.join("D")), date(10));
    assert_eq!(modified(&out.join("new")), date(20));
    assert_eq!(modified(&out.join("new/b.txt")), date(3));
}

#[test]
fn standalone_gzip_preserves_its_header_modification_time() {
    use std::io::Write as _;
    let source = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let path = source.path().join("dated.txt.gz");
    let stamp = 1_700_000_000;
    let file = std::fs::File::create(&path).unwrap();
    let mut writer = flate2::GzBuilder::new()
        .mtime(stamp)
        .write(file, flate2::Compression::fast());
    writer.write_all(b"dated gzip fixture").unwrap();
    writer.finish().unwrap();
    super::super::extract(
        &path,
        dest.path(),
        ArchiveKind::Gzip,
        &super::opts(&std::sync::atomic::AtomicBool::new(false), &|_| {}),
    )
    .unwrap();
    assert_eq!(
        std::fs::read(dest.path().join("dated.txt")).unwrap(),
        b"dated gzip fixture"
    );
    assert_eq!(
        std::fs::metadata(dest.path().join("dated.txt"))
            .unwrap()
            .modified()
            .unwrap(),
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(u64::from(stamp))
    );
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[test]
fn bundled_rar_reader_preserves_file_and_folder_dates() {
    use crate::archive::rar_sums::build;
    let fixture = tempfile::tempdir().unwrap();
    let archive = fixture.path().join("dated.rar");
    let dest = fixture.path().join("out");
    let stamp = 1_700_000_000u32;
    let body = b"dated RAR fixture";
    let record = |name: &str, data: &[u8], folder: bool| {
        let mut fields = vec![
            if folder { 3 } else { 6 },
            u8::try_from(data.len()).unwrap(),
            if folder { 0x10 } else { 0x20 },
        ];
        fields.extend(stamp.to_le_bytes());
        if !folder {
            fields.extend(crc32fast::hash(data).to_le_bytes());
        }
        // RAR5: stored compression, Windows host and a one-byte name length.
        fields.extend([0, 0, u8::try_from(name.len()).unwrap()]);
        fields.extend(name.as_bytes());
        build::block(2, 0, &fields, &[], data)
    };
    fs::write(
        &archive,
        build::archive(
            false,
            &[
                record("dated", b"", true),
                record("dated/file.txt", body, false),
            ],
        ),
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    extract(&archive, &dest, ArchiveKind::Rar, &opts(&cancel, &|_| {})).unwrap();
    assert_eq!(fs::read(dest.join("dated/file.txt")).unwrap(), body);
    let expected = SystemTime::UNIX_EPOCH + Duration::from_secs(u64::from(stamp));
    assert_eq!(modified(&dest.join("dated")), expected);
    assert_eq!(modified(&dest.join("dated/file.txt")), expected);
}

/// Cross-platform coverage for compressed tar (`.tar.gz`), 7z, and ZIP UTC ExtendedTimestamp
/// modification dates so macOS and Linux test these paths without Windows `tar.exe`.
#[test]
fn compressed_tar_sevenz_and_utc_zip_preserve_dates() {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, NtTime};

    let sb = Sandbox::new("dates-portable-formats");
    dated_tree(&sb.0);

    // 1. Compressed tar (.tar.gz)
    let tgz = sb.0.join("made.tar.gz");
    {
        let gz =
            flate2::write::GzEncoder::new(File::create(&tgz).unwrap(), flate2::Compression::fast());
        let mut tar = tar::Builder::new(gz);
        tar.append_dir_all("d", sb.0.join("d")).unwrap();
        tar.into_inner().unwrap().finish().unwrap();
    }
    assert_dates(&extracted(&sb, &tgz, 1), "tar.gz");

    // 2. 7z with explicit FILETIME modification dates for files and folders
    let seven = sb.0.join("made.7z");
    {
        let mut writer = ArchiveWriter::create(&seven).unwrap();
        for (name, days) in ITEMS {
            let mut entry = if name.contains('.') {
                ArchiveEntry::new_file(name)
            } else {
                ArchiveEntry::new_directory(name)
            };
            entry.has_last_modified_date = true;
            entry.last_modified_date = NtTime::try_from(date(days)).unwrap();
            if entry.is_directory {
                writer.push_archive_entry::<&[u8]>(entry, None).unwrap();
            } else {
                writer
                    .push_archive_entry(entry, Some(name.as_bytes()))
                    .unwrap();
            }
        }
        writer.finish().unwrap();
    }
    assert_dates(&extracted(&sb, &seven, 1), "7z");

    // 3. ZIP with UTC ExtendedTimestamp extra field (0x5455), independent of local_time
    let utc_zip = sb.0.join("utc.zip");
    {
        let mut writer = zip::ZipWriter::new(File::create(&utc_zip).unwrap());
        let extra = |days: u64| {
            let secs = u32::try_from(
                date(days)
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_secs(),
            )
            .unwrap();
            let mut field = Vec::with_capacity(5);
            field.push(1u8); // mtime present
            field.extend_from_slice(&secs.to_le_bytes());
            let mut options = zip::write::FullFileOptions::default();
            options.add_extra_field(0x5455, field, false).unwrap();
            options
        };
        for (name, days) in ITEMS {
            let options = extra(days);
            if name.contains('.') {
                writer.start_file(name, options).unwrap();
                writer.write_all(name.as_bytes()).unwrap();
            } else {
                writer.add_directory(name, options).unwrap();
            }
        }
        writer.finish().unwrap();
    }
    let out = sb.0.join("out-utc-zip");
    let cancel = AtomicBool::new(false);
    let options = ExtractOptions {
        local_time: &|_| None,
        ..opts(&cancel, &|_| {})
    };
    extract(&utc_zip, &out, ArchiveKind::Zip, &options).unwrap();
    assert_dates(&out, "zip UTC ExtendedTimestamp");
}
