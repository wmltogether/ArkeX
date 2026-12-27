// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use super::*;

fn private_board(test: impl FnOnce(&NSPasteboard, &FileClipboard)) {
    autoreleasepool(|_| {
        let board = NSPasteboard::pasteboardWithUniqueName();
        test(&board, &FileClipboard::new());
        board.clearContents();
    });
}

#[test]
#[ignore = "requires the graphical session's pasteboard server; uses a private pasteboard"]
fn text_replaces_a_file_cut_and_late_completion_keeps_the_text() {
    private_board(|board, clipboard| {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("cut.txt");
        std::fs::write(&path, b"fixture").unwrap();
        let cut = clipboard
            .write_on(
                board,
                &ClipboardFiles {
                    paths: vec![path.clone()],
                    cut: true,
                },
            )
            .unwrap();
        let text = "資料/with spaces/\"quotes\"\nliteral\\backslash\r\n😀\0end";
        clipboard.write_text_on(board, text).unwrap();
        let generation = board.changeCount();
        assert_eq!(board.stringForType(text_type()).unwrap().to_string(), text);
        assert!(!board.types().unwrap().containsObject(file_type()));
        assert!(clipboard.read_on(board).unwrap().is_none());
        assert!(!clipboard.matches_on(board, cut));
        assert!(!clipboard.has_files());
        clipboard.consume_on(board, cut);
        clipboard.refresh_on(board);
        assert_eq!(board.changeCount(), generation);
        assert_eq!(board.stringForType(text_type()).unwrap().to_string(), text);
        assert!(!clipboard.has_files());

        let copied = clipboard
            .write_on(
                board,
                &ClipboardFiles {
                    paths: vec![path],
                    cut: false,
                },
            )
            .unwrap();
        clipboard.consume_on(board, cut);
        let (files, observed) = clipboard.read_on(board).unwrap().unwrap();
        assert!(!files.cut);
        assert_eq!(observed, copied);
        assert!(!board.types().unwrap().containsObject(text_type()));
    });
}

#[test]
#[ignore = "requires the graphical session's pasteboard server; uses a private pasteboard"]
fn empty_text_and_external_replacement_release_file_ownership() {
    private_board(|board, clipboard| {
        clipboard.write_text_on(board, "previous").unwrap();
        clipboard.write_text_on(board, "").unwrap();
        assert_eq!(board.stringForType(text_type()).unwrap().to_string(), "");
        assert!(!clipboard.has_files());
        assert!(clipboard.read_on(board).unwrap().is_none());

        board.clearContents();
        assert!(board.setString_forType(&NSString::from_str("external"), text_type()));
        let generation = board.changeCount();
        clipboard.refresh_on(board);
        clipboard.consume_on(board, generation as u32);
        assert_eq!(
            board.stringForType(text_type()).unwrap().to_string(),
            "external"
        );
        assert_eq!(board.changeCount(), generation);
        assert!(!clipboard.has_files());
    });
}

#[test]
#[ignore = "requires the graphical session's pasteboard server; uses a private pasteboard"]
fn writes_multiple_file_urls_readable_by_other_appkit_clients() {
    private_board(|board, clipboard| {
        let temp = tempfile::tempdir().unwrap();
        let paths = ["資料 #1%.txt", "literal\\backslash"]
            .map(|name| temp.path().join(name))
            .to_vec();
        for path in &paths {
            std::fs::write(path, b"fixture").unwrap();
        }
        let generation = clipboard
            .write_on(
                board,
                &ClipboardFiles {
                    paths: paths.clone(),
                    cut: false,
                },
            )
            .unwrap();
        assert!(clipboard.has_files());
        assert_eq!(clipboard.sequence(), generation);
        let classes = NSArray::from_slice(&[NSURL::class()]);
        // SAFETY: NSURL implements NSPasteboardReading and no reading options are passed.
        let objects = unsafe { board.readObjectsForClasses_options(&classes, None) }.unwrap();
        let decoded: Vec<_> = objects
            .iter()
            .map(|item| {
                let url = item.downcast::<NSURL>().unwrap();
                file_path(&url.absoluteString().unwrap()).unwrap()
            })
            .collect();
        assert_eq!(decoded, paths);
        let (files, read_generation) = clipboard.read_on(board).unwrap().unwrap();
        assert_eq!(files.paths, paths);
        assert!(!files.cut);
        assert_eq!(read_generation, generation);
    });
}

#[test]
#[ignore = "requires the graphical session's pasteboard server; uses a private pasteboard"]
fn external_file_urls_are_copy_only_and_a_late_cut_completion_keeps_them() {
    private_board(|board, clipboard| {
        let temp = tempfile::tempdir().unwrap();
        let old_path = temp.path().join("cut.txt");
        let foreign_path = temp.path().join("foreign.txt");
        std::fs::write(&old_path, b"cut").unwrap();
        std::fs::write(&foreign_path, b"external").unwrap();
        let cut = clipboard
            .write_on(
                board,
                &ClipboardFiles {
                    paths: vec![old_path],
                    cut: true,
                },
            )
            .unwrap();
        assert!(clipboard.read_on(board).unwrap().unwrap().0.cut);
        let url = NSURL::fileURLWithPath(&NSString::from_str(foreign_path.to_str().unwrap()));
        board.clearContents();
        assert_eq!(clipboard.sequence(), cut);
        assert!(!clipboard.matches_on(board, cut));
        clipboard.refresh_on(board);
        assert!(!clipboard.has_files());
        assert!(board.writeObjects(&NSArray::from_retained_slice(&[
            ProtocolObject::from_retained(url)
        ])));
        let external = board.changeCount();
        clipboard.consume_on(board, cut);
        clipboard.refresh_on(board);
        assert_eq!(board.changeCount(), external);
        assert_eq!(clipboard.sequence(), external as u32);
        let (files, _) = clipboard.read_on(board).unwrap().unwrap();
        assert_eq!(files.paths, [foreign_path]);
        assert!(!files.cut);
    });
}

#[test]
#[ignore = "requires the graphical session's pasteboard server; uses a private pasteboard"]
fn a_finished_cut_is_consumed_only_for_its_own_generation() {
    private_board(|board, clipboard| {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("cut.txt");
        std::fs::write(&path, b"fixture").unwrap();
        let cut = clipboard
            .write_on(
                board,
                &ClipboardFiles {
                    paths: vec![path],
                    cut: true,
                },
            )
            .unwrap();
        clipboard.consume_on(board, cut.wrapping_add(1));
        assert!(clipboard.has_files());
        clipboard.consume_on(board, cut);
        assert!(clipboard.read_on(board).unwrap().is_none());
        assert!(!clipboard.has_files());
        assert_ne!(clipboard.sequence(), cut);
        assert_eq!(board.changeCount() as u32, cut);
    });
}

#[test]
#[ignore = "requires the graphical session's pasteboard server; uses a private pasteboard"]
fn invalid_or_remote_urls_are_refused_and_invalid_writes_keep_the_existing_board() {
    private_board(|board, clipboard| {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("existing.txt");
        std::fs::write(&path, b"fixture").unwrap();
        let generation = clipboard
            .write_on(
                board,
                &ClipboardFiles {
                    paths: vec![path],
                    cut: false,
                },
            )
            .unwrap();
        assert!(
            clipboard
                .write_on(
                    board,
                    &ClipboardFiles {
                        paths: vec!["relative.txt".into()],
                        cut: false
                    }
                )
                .is_err()
        );
        assert_eq!(board.changeCount() as u32, generation);
        for url in [
            "https://example.test/report",
            "file://server/path",
            "file:///tmp/a%00b",
        ] {
            let item = NSPasteboardItem::new();
            assert!(item.setString_forType(&NSString::from_str(url), file_type()));
            board.clearContents();
            assert!(board.writeObjects(&NSArray::from_retained_slice(&[
                ProtocolObject::from_retained(item)
            ])));
            assert!(clipboard.read_on(board).is_err(), "{url}");
        }
    });
}

#[test]
fn decodes_file_paths_and_rejects_unsafe_urls_without_accessing_the_pasteboard() {
    autoreleasepool(|_| {
        let local = NSString::from_str("file:///tmp/%E8%B3%87%E6%96%99%20%23%5C.txt");
        assert_eq!(file_path(&local).unwrap(), Path::new(r"/tmp/資料 #\.txt"));
        for url in [
            "https://example.test/report",
            "file://server/path",
            "file:///tmp/a%00b",
        ] {
            assert!(file_path(&NSString::from_str(url)).is_err(), "{url}");
        }
    });
}

fn sample_rgba_image() -> image::RgbaImage {
    image::RgbaImage::from_fn(2, 2, |x, y| match (x, y) {
        (0, 0) => image::Rgba([200, 100, 50, 128]),
        (1, 0) => image::Rgba([10, 20, 30, 0]),
        (0, 1) => image::Rgba([0, 255, 128, 255]),
        _ => image::Rgba([64, 128, 192, 64]),
    })
}

fn encode_sample(format: ImageFormat) -> Vec<u8> {
    let mut bytes = Vec::new();
    DynamicImage::ImageRgba8(sample_rgba_image())
        .write_to(&mut Cursor::new(&mut bytes), format)
        .unwrap();
    bytes
}

fn png_with_ihdr_dimensions(width: u32, height: u32) -> Vec<u8> {
    let mut png = encode_sample(ImageFormat::Png);
    png[16..20].copy_from_slice(&width.to_be_bytes());
    png[20..24].copy_from_slice(&height.to_be_bytes());
    // Recompute IEEE CRC-32 over "IHDR" + 13-byte header body.
    let mut crc: u32 = 0xffff_ffff;
    for &byte in &png[12..29] {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    png[29..33].copy_from_slice(&(!crc).to_be_bytes());
    png
}

#[test]
fn validates_png_converts_tiff_with_alpha_and_rejects_malformed_or_oversized_data() {
    let png = encode_sample(ImageFormat::Png);
    let validated = validate_png(png.clone()).unwrap();
    assert_eq!(validated, png);

    let tiff = encode_sample(ImageFormat::Tiff);
    let converted = tiff_to_png(&tiff).unwrap();
    assert_eq!(&converted[..8], b"\x89PNG\r\n\x1a\n");
    let decoded = arke_core::thumbs::load_any_image(&converted)
        .unwrap()
        .to_rgba8();
    assert_eq!(decoded, sample_rgba_image());

    assert!(validate_png(Vec::new()).is_err());
    assert!(validate_png(b"not a png".to_vec()).is_err());
    assert!(validate_png(png[..20].to_vec()).is_err());
    assert!(validate_png(png_with_ihdr_dimensions(MAX_IMAGE_DIMENSION + 1, 1)).is_err());
    assert!(validate_png(png_with_ihdr_dimensions(10_000, 10_000)).is_err());
    assert!(tiff_to_png(&[]).is_err());
    assert!(tiff_to_png(b"not a tiff").is_err());

    assert_eq!(
        decode_payload(RawPayload::Utf8Text(Vec::new())).unwrap(),
        None
    );
    assert!(decode_payload(RawPayload::Utf8Text(vec![0xff, 0xfe])).is_err());
    let text = "資料\r\nline2\n😀\0end";
    assert_eq!(
        decode_payload(RawPayload::Utf8Text(text.as_bytes().to_vec())).unwrap(),
        Some(ClipboardData::Text(text.to_owned()))
    );
}

#[test]
fn converts_appkit_tiff_representation_to_png_preserving_alpha() {
    use objc2::AnyThread as _;
    use objc2_app_kit::NSImage;

    autoreleasepool(|_| {
        let png = encode_sample(ImageFormat::Png);
        let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(&png))
            .expect("AppKit decodes sample PNG");
        let tiff = image
            .TIFFRepresentation()
            .expect("AppKit encodes TIFF representation");
        let converted = tiff_to_png(&tiff.to_vec()).unwrap();
        let decoded = arke_core::thumbs::load_any_image(&converted)
            .unwrap()
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        // Fully transparent and fully opaque pixels remain exact; semi-transparent keeps alpha.
        assert_eq!(decoded.get_pixel(1, 0).0[3], 0);
        assert_eq!(decoded.get_pixel(0, 1).0, [0, 255, 128, 255]);
        assert_eq!(decoded.get_pixel(0, 0).0, [200, 100, 50, 128]);
        assert_eq!(decoded.get_pixel(1, 1).0, [64, 128, 192, 64]);
    });
}

#[test]
#[ignore = "requires the graphical session's pasteboard server; uses a private pasteboard"]
fn reads_png_tiff_and_text_with_file_url_precedence_and_cached_availability() {
    private_board(|board, clipboard| {
        let text = "資料/line1\r\nline2\n😀\0end";
        clipboard.write_text_on(board, text).unwrap();
        assert!(!clipboard.has_files());
        assert!(clipboard.has_data());
        let text_seq = clipboard.sequence();
        assert_eq!(
            clipboard.read_data_on(board, Some(text_seq)).unwrap(),
            Some(ClipboardData::Text(text.to_owned()))
        );

        let png = encode_sample(ImageFormat::Png);
        let tiff = encode_sample(ImageFormat::Tiff);
        board.clearContents();
        assert!(board.setData_forType(Some(&NSData::with_bytes(&tiff)), tiff_type()));
        assert!(board.setString_forType(&NSString::from_str("fallback"), text_type()));
        clipboard.refresh_on(board);
        assert!(!clipboard.has_files());
        assert!(clipboard.has_data());
        let Some(ClipboardData::Png(from_tiff)) = clipboard.read_data_on(board, None).unwrap()
        else {
            panic!("expected TIFF to decode into PNG");
        };
        assert_eq!(
            arke_core::thumbs::load_any_image(&from_tiff)
                .unwrap()
                .to_rgba8(),
            sample_rgba_image()
        );

        board.clearContents();
        assert!(board.setData_forType(Some(&NSData::with_bytes(&png)), png_type()));
        assert!(board.setData_forType(Some(&NSData::with_bytes(b"bad-tiff")), tiff_type()));
        clipboard.refresh_on(board);
        assert_eq!(
            clipboard.read_data_on(board, None).unwrap(),
            Some(ClipboardData::Png(png))
        );

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("priority.txt");
        std::fs::write(&path, b"fixture").unwrap();
        let item = NSPasteboardItem::new();
        let url = NSURL::fileURLWithPath(&NSString::from_str(path.to_str().unwrap()));
        assert!(item.setString_forType(&url.absoluteString().unwrap(), file_type()));
        assert!(item.setString_forType(&NSString::from_str("ignored"), text_type()));
        board.clearContents();
        assert!(board.writeObjects(&NSArray::from_retained_slice(&[
            ProtocolObject::from_retained(item)
        ])));
        clipboard.refresh_on(board);
        assert!(clipboard.has_files());
        assert!(!clipboard.has_data());
        assert_eq!(clipboard.read_data_on(board, None).unwrap(), None);
    });
}

#[test]
#[ignore = "requires the graphical session's pasteboard server; uses a private pasteboard"]
fn rejects_generation_changes_malformed_data_and_unsupported_types() {
    private_board(|board, clipboard| {
        clipboard.write_text_on(board, "first").unwrap();
        let seq = clipboard.sequence();
        assert!(matches!(
            clipboard.read_data_on(board, Some(seq.wrapping_add(1))),
            Err(PlatformError::ClipboardBusy)
        ));

        let mid_decode = clipboard.read_data_with(board, Some(seq), |payload| {
            board.clearContents();
            assert!(board.setString_forType(&NSString::from_str("second"), text_type()));
            decode_payload(payload)
        });
        assert!(matches!(mid_decode, Err(PlatformError::ClipboardBusy)));

        clipboard.write_text_on(board, "").unwrap();
        assert!(clipboard.has_data());
        assert_eq!(clipboard.read_data_on(board, None).unwrap(), None);

        board.clearContents();
        assert!(board.setData_forType(Some(&NSData::with_bytes(b"corrupt")), png_type()));
        clipboard.refresh_on(board);
        assert!(clipboard.has_data());
        assert!(clipboard.read_data_on(board, None).is_err());

        board.clearContents();
        let custom = NSString::from_str("com.arkex.test.unsupported");
        assert!(board.setData_forType(Some(&NSData::with_bytes(b"opaque")), &custom));
        clipboard.refresh_on(board);
        assert!(!clipboard.has_files());
        assert!(!clipboard.has_data());
        assert_eq!(clipboard.read_data_on(board, None).unwrap(), None);

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("cut.txt");
        std::fs::write(&path, b"fixture").unwrap();
        let cut = clipboard
            .write_on(
                board,
                &ClipboardFiles {
                    paths: vec![path],
                    cut: true,
                },
            )
            .unwrap();
        clipboard.consume_on(board, cut);
        assert!(!clipboard.has_files());
        assert!(!clipboard.has_data());
        assert_eq!(clipboard.read_data_on(board, None).unwrap(), None);
    });
}

#[test]
#[ignore = "requires the graphical session's pasteboard server; uses a private pasteboard"]
fn cooperating_file_writer_is_consumed_without_reading_deferred_data() {
    private_board(|board, clipboard| {
        let folder = tempfile::tempdir().unwrap();
        let files = ClipboardFiles {
            paths: vec![folder.path().join("fixture.txt")],
            cut: true,
        };
        let sequence = clipboard.write_on(board, &files).unwrap();
        assert!(clipboard.has_paths());
        let other = FileClipboard::new();
        other.adopt_on(board, sequence, true).unwrap();
        assert!(other.has_files());
        assert!(!other.has_paths(), "deferred files cannot be alias targets");
        other.refresh_on(board);
        assert!(!other.has_paths(), "refresh must retain deferred ownership");
        other.consume_on(board, sequence);
        assert!(!other.has_files());
        assert!(other.read_on(board).unwrap().is_none());
        board.clearContents();
        assert!(other.adopt_on(board, sequence, true).is_err());
        clipboard.write_on(board, &files).unwrap();
        other.refresh_on(board);
        assert!(
            other.has_paths(),
            "a new stable local write releases deferred ownership"
        );
    });
}
