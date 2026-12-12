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
