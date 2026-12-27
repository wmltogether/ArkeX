// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Isolated deferred clipboard acceptance; never replaces the user's general pasteboard.

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use arke_platform::macos::file_handoff::{self, OfferedFile};
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL};
    use std::io::Write as _;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let args: Vec<_> = std::env::args_os().collect();
    if args.get(1).is_some_and(|arg| arg == file_handoff::HOST_ARG) {
        file_handoff::run_host(std::path::Path::new(args.get(2).ok_or("missing socket")?))?;
        return Ok(());
    }
    let folder = tempfile::tempdir()?;
    let remote = folder.path().join("deferred 資料.txt");
    let local = folder.path().join("local.txt");
    let failed = folder.path().join("failed.txt");
    std::fs::write(&local, b"local fixture")?;
    let board = NSPasteboard::pasteboardWithUniqueName();
    let calls = Arc::new(AtomicUsize::new(0));
    let downloaded = Arc::clone(&calls);
    let target = remote.clone();
    let sequence = file_handoff::publish(
        &std::env::current_exe()?,
        vec![
            OfferedFile {
                path: remote.clone(),
                ready: false,
            },
            OfferedFile {
                path: local,
                ready: true,
            },
            OfferedFile {
                path: failed.clone(),
                ready: false,
            },
        ],
        Some(board.name().to_string()),
        move |index| {
            downloaded.fetch_add(1, Ordering::Relaxed);
            match index {
                0 => std::fs::write(&target, b"ArkeX deferred clipboard fixture"),
                _ => Err(std::io::ErrorKind::PermissionDenied.into()),
            }
        },
    )?;
    assert_eq!(sequence, board.changeCount() as u32);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert!(!remote.exists());
    let items = board.pasteboardItems().ok_or("no offered files")?;
    assert_eq!(items.len(), 3);
    // SAFETY: AppKit exports this immutable process-lifetime identifier.
    let file_type = unsafe { NSPasteboardTypeFileURL };
    assert!(items.objectAtIndex(0).stringForType(file_type).is_some());
    assert_eq!(std::fs::read(&remote)?, b"ArkeX deferred clipboard fixture");
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(items.objectAtIndex(0).stringForType(file_type).is_some());
    assert!(items.objectAtIndex(1).stringForType(file_type).is_some());
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(items.objectAtIndex(2).stringForType(file_type).is_none());
    assert!(!failed.exists());
    board.clearContents();
    let _ = writeln!(
        std::io::stdout().lock(),
        "deferred clipboard: no eager download, on-demand materialization, URI caching, mixed local files and clean failure passed"
    );
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() {}
