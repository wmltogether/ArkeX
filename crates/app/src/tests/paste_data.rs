// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for Paste with no files on the clipboard (#675): a picture becomes a `.png` and
//! text a UTF-8 `.txt` in the folder shown.

use super::*;
use crate::shell::{ClipboardData, NewFill};

/// The local time every test in this file pastes at: 2026-12-06 15:30:12.
const NOW: [u16; 6] = [2026, 12, 6, 15, 30, 12];

/// A folder `C:\p` holding `have`, shown, with the clock set and file operations reaching the
/// fake file system.
fn open_folder(
    cx: &mut TestAppContext,
    have: Vec<Entry>,
) -> (Arc<FakeShell>, Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", have);
    // A file the clipboard lists: there, so pasting it copies it (one not there takes the
    // clipboard's data object, #678).
    fs.insert_dir(
        r"C:\other",
        vec![Entry::new("x.txt", EntryKind::File, 1, None, 0)],
    );
    let shell = Arc::new(FakeShell::default());
    *shell.clock.lock() = Some(NOW);
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    (shell, view, cx)
}

/// What the fake shell was asked to fill new files with.
fn filled(shell: &FakeShell) -> Vec<(PathBuf, NewFill)> {
    shell.filled.lock().clone()
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_picture_is_pasted_as_a_png_and_selected(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_folder(cx, vec![file("a.txt", 1)]);
    let png = b"\x89PNG\r\n\x1a\nrest".to_vec();
    *shell.data_clipboard.lock() = Some(ClipboardData::Png(png.clone()));
    assert!(shell.clipboard_can_paste(), "Paste is offered");

    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "the picture is listed", |v| {
        names(v).contains(&"Pasted 2026-12-06 153012.png".to_string())
    });
    assert_eq!(
        shell.ops(),
        [FileOp::NewFile {
            parent: PathBuf::from(r"C:\p"),
            name: "Pasted 2026-12-06 153012.png".into(),
        }]
    );
    assert_eq!(
        filled(&shell),
        [(
            PathBuf::from(r"C:\p\Pasted 2026-12-06 153012.png"),
            NewFill::Data(png)
        )]
    );
    wait_until(cx, &view, "it is selected", |v| {
        selected_names(v) == ["Pasted 2026-12-06 153012.png"]
    });
}

#[gpui::test]
fn a_bitmap_is_pasted_as_a_png(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_folder(cx, vec![]);
    // A 1 x 1 pixel 24-bit bitmap.
    let mut dib = Vec::new();
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&1i32.to_le_bytes());
    dib.extend_from_slice(&1i32.to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&24u16.to_le_bytes());
    dib.extend_from_slice(&[0; 24]);
    dib.extend_from_slice(&[0, 0, 255, 0]);
    *shell.data_clipboard.lock() = Some(ClipboardData::Dib(dib));

    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "the picture is listed", |v| {
        names(v).contains(&"Pasted 2026-12-06 153012.png".to_string())
    });
    let written = filled(&shell);
    let [(_, NewFill::Data(bytes))] = written.as_slice() else {
        panic!("one file filled with bytes, got {written:?}");
    };
    let pixel = arke_core::thumbs::load_any_image(bytes)
        .expect("what was written is a PNG")
        .to_rgba8();
    assert_eq!(pixel.get_pixel(0, 0).0, [255, 0, 0, 255]);
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn text_is_pasted_as_a_utf8_txt(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_folder(cx, vec![]);
    *shell.data_clipboard.lock() = Some(ClipboardData::Text("héllo 世界".into()));
    assert!(!shell.clipboard_has_files(), "only text is on it");
    assert!(shell.clipboard_can_paste(), "Paste is offered");

    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "the text file is listed", |v| {
        names(v).contains(&"Pasted 2026-12-06 153012.txt".to_string())
    });
    assert_eq!(
        filled(&shell),
        [(
            PathBuf::from(r"C:\p\Pasted 2026-12-06 153012.txt"),
            NewFill::Data("héllo 世界".as_bytes().to_vec())
        )]
    );
    wait_until(cx, &view, "it is selected", |v| {
        selected_names(v) == ["Pasted 2026-12-06 153012.txt"]
    });
}

#[gpui::test]
fn a_taken_name_is_numbered(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_folder(
        cx,
        vec![
            file("Pasted 2026-12-06 153012.txt", 1),
            file("Pasted 2026-12-06 153012 (2).txt", 1),
        ],
    );
    *shell.data_clipboard.lock() = Some(ClipboardData::Text("again".into()));

    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "the numbered file is listed", |v| {
        names(v).contains(&"Pasted 2026-12-06 153012 (3).txt".to_string())
    });
    assert_eq!(
        shell.ops(),
        [FileOp::NewFile {
            parent: PathBuf::from(r"C:\p"),
            name: "Pasted 2026-12-06 153012 (3).txt".into(),
        }]
    );
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn files_on_the_clipboard_still_paste_files(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_folder(cx, vec![]);
    // Files and text together, as some programs copy them: the files win.
    *shell.data_clipboard.lock() = Some(ClipboardData::Text("a path".into()));
    *shell.clipboard.lock() = Some((
        ClipboardFiles {
            paths: vec![PathBuf::from(r"C:\other\x.txt")],
            cut: false,
        },
        1,
    ));

    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "the copy runs", |_| !shell.ops().is_empty());
    assert_eq!(
        shell.ops(),
        [FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\other\x.txt")],
            dest: PathBuf::from(r"C:\p"),
        }]
    );
    assert!(filled(&shell).is_empty(), "no pasted file was made");
}

/// Pasted from a folder's own menu, the file is made in that folder, under a name free there, and
/// its content goes into that same file.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folders_menu_pastes_data_into_that_folder(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![dir("sub")]);
    fs.insert_dir(r"C:\p\sub", vec![file("Pasted 2026-12-06 153012.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    *shell.clock.lock() = Some(NOW);
    *shell.data_clipboard.lock() = Some(ClipboardData::Text("x".into()));
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));

    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::PasteInto);
    wait_until(cx, &view, "pasted", |v| {
        v.running.count() == 0 && !shell.ops().is_empty()
    });
    let name = "Pasted 2026-12-06 153012 (2).txt";
    assert_eq!(
        shell.ops(),
        [FileOp::NewFile {
            parent: PathBuf::from(r"C:\p\sub"),
            name: name.into(),
        }]
    );
    assert_eq!(
        filled(&shell),
        [(
            Path::new(r"C:\p\sub").join(name),
            NewFill::Data(b"x".to_vec())
        )]
    );
}

#[gpui::test]
fn an_empty_clipboard_offers_no_paste_and_makes_nothing(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_folder(cx, vec![]);
    assert!(!shell.clipboard_can_paste());
    cx.simulate_keystrokes("ctrl-v");
    cx.run_until_parked();
    // The paste runs as before (and says there is nothing to paste); no file is made for it.
    assert!(filled(&shell).is_empty(), "no pasted file");
    assert!(
        !shell
            .ops()
            .iter()
            .any(|op| matches!(op, FileOp::NewFile { .. })),
        "{:?}",
        shell.ops()
    );
    let _ = view;
}

#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn undo_removes_the_pasted_file(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_folder(cx, vec![]);
    *shell.data_clipboard.lock() = Some(ClipboardData::Text("x".into()));
    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "the text file is listed", |v| {
        names(v).contains(&"Pasted 2026-12-06 153012.txt".to_string())
    });
    wait_until(cx, &view, "it can be undone", |v| v.running.count() == 0);
    cx.simulate_keystrokes("ctrl-z");
    wait_shell("the undo ran", || !shell.undone.lock().is_empty());
    assert_eq!(
        shell.undone.lock().as_slice(),
        [crate::shell::Undo::Remove(vec![PathBuf::from(
            r"C:\p\Pasted 2026-12-06 153012.txt"
        )])]
    );
}

#[cfg(not(windows))]
fn open_posix_folder(
    cx: &mut TestAppContext,
    have: Vec<Entry>,
    sub_have: Vec<Entry>,
) -> (Arc<FakeShell>, Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir("/p", have);
    fs.insert_dir("/p/sub", sub_have);
    fs.insert_dir(
        "/other",
        vec![Entry::new("x.txt", EntryKind::File, 1, None, 0)],
    );
    let shell = Arc::new(FakeShell::default());
    *shell.clock.lock() = Some(NOW);
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), "/p");
    wait_until(cx, &view, "load", loaded("/p"));
    (shell, view, cx)
}

#[cfg(not(windows))]
const fn paste_shortcut() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-v"
    } else {
        "ctrl-v"
    }
}

#[cfg(not(windows))]
const fn undo_shortcut() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-z"
    } else {
        "ctrl-z"
    }
}

#[cfg(not(windows))]
#[gpui::test]
fn posix_paste_creates_text_and_png_selects_undoes_and_prefers_files(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_posix_folder(cx, vec![file("a.txt", 1)], vec![]);
    let png = b"\x89PNG\r\n\x1a\nrest".to_vec();
    *shell.data_clipboard.lock() = Some(ClipboardData::Png(png.clone()));
    assert!(shell.clipboard_can_paste());

    cx.simulate_keystrokes(paste_shortcut());
    wait_until(cx, &view, "png listed", |v| {
        names(v).contains(&"Pasted 2026-12-06 153012.png".to_string()) && v.running.count() == 0
    });
    assert_eq!(
        filled(&shell),
        [(
            PathBuf::from("/p/Pasted 2026-12-06 153012.png"),
            NewFill::Data(png)
        )]
    );
    wait_until(cx, &view, "png selected", |v| {
        selected_names(v) == ["Pasted 2026-12-06 153012.png"]
    });
    cx.simulate_keystrokes(undo_shortcut());
    wait_shell("png undo ran", || !shell.undone.lock().is_empty());
    assert_eq!(
        shell.undone.lock().as_slice(),
        [crate::shell::Undo::Remove(vec![PathBuf::from(
            "/p/Pasted 2026-12-06 153012.png"
        )])]
    );

    let text = "héllo 世界\r\nline2\0end";
    *shell.data_clipboard.lock() = Some(ClipboardData::Text(text.into()));
    cx.simulate_keystrokes(paste_shortcut());
    wait_until(cx, &view, "text listed", |v| {
        names(v).contains(&"Pasted 2026-12-06 153012.txt".to_string()) && v.running.count() == 0
    });
    assert_eq!(
        filled(&shell).last().unwrap(),
        &(
            PathBuf::from("/p/Pasted 2026-12-06 153012.txt"),
            NewFill::Data(text.as_bytes().to_vec())
        )
    );

    // Files take precedence over clipboard data.
    let fills_before = filled(&shell).len();
    *shell.clipboard.lock() = Some((
        ClipboardFiles {
            paths: vec![PathBuf::from("/other/x.txt")],
            cut: false,
        },
        1,
    ));
    cx.simulate_keystrokes(paste_shortcut());
    wait_until(cx, &view, "file copy ran", |v| {
        v.running.count() == 0
            && shell
                .ops()
                .iter()
                .any(|op| matches!(op, FileOp::Copy { .. }))
    });
    assert_eq!(filled(&shell).len(), fills_before);
}

#[cfg(not(windows))]
#[gpui::test]
fn posix_folder_menu_paste_writes_into_target_subfolder_with_subfolder_collisions(
    cx: &mut TestAppContext,
) {
    let (shell, view, cx) = open_posix_folder(
        cx,
        vec![
            dir("sub"),
            file("Pasted 2026-12-06 153012 (2).txt", 1),
            file("keep.txt", 1),
        ],
        vec![file("Pasted 2026-12-06 153012.txt", 1)],
    );
    *shell.data_clipboard.lock() = Some(ClipboardData::Text("into sub".into()));
    view.update(cx, |v, cx| {
        v.paste_into(PathBuf::from("/p/sub"), cx);
    });
    wait_until(cx, &view, "subfolder paste finished", |v| {
        v.running.count() == 0 && !filled(&shell).is_empty()
    });
    assert_eq!(
        shell.ops(),
        [FileOp::NewFile {
            parent: PathBuf::from("/p/sub"),
            name: "Pasted 2026-12-06 153012 (2).txt".into(),
        }]
    );
    assert_eq!(
        filled(&shell),
        [(
            PathBuf::from("/p/sub/Pasted 2026-12-06 153012 (2).txt"),
            NewFill::Data(b"into sub".to_vec())
        )]
    );
    assert!(!view.read_with(cx, |v, _| {
        selected_names(v).contains(&"Pasted 2026-12-06 153012 (2).txt".to_string())
    }));
    cx.simulate_keystrokes(undo_shortcut());
    wait_shell("subfolder undo ran", || !shell.undone.lock().is_empty());
    assert_eq!(
        shell.undone.lock().as_slice(),
        [crate::shell::Undo::Remove(vec![PathBuf::from(
            "/p/sub/Pasted 2026-12-06 153012 (2).txt"
        )])]
    );
}

#[cfg(not(windows))]
#[gpui::test]
fn posix_stale_clipboard_error_cancel_and_remote_restriction(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_posix_folder(cx, vec![], vec![]);
    *shell.data_clipboard.lock() = Some(ClipboardData::Text("stale".into()));

    // Clipboard sequence changes during background read -> rejected as ClipboardBusy.
    let bump_shell = Arc::clone(&shell);
    *shell.on_clipboard_data.lock() = Some(Arc::new(move || {
        bump_shell
            .seq
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }));
    cx.simulate_keystrokes(paste_shortcut());
    wait_until(cx, &view, "stale paste rejected", |v| {
        v.running.count() == 0 && v.error.is_some()
    });
    assert!(shell.ops().is_empty());
    assert!(filled(&shell).is_empty());

    // Malformed/provider error during background read -> error banner, no file created.
    view.update(cx, |v, _| v.error = None);
    *shell.on_clipboard_data.lock() = Some(Arc::new(|| {
        Err(ShellError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "malformed clipboard image",
        )))
    }));
    cx.simulate_keystrokes(paste_shortcut());
    wait_until(cx, &view, "error paste finished", |v| {
        v.running.count() == 0 && v.error.is_some()
    });
    assert!(shell.ops().is_empty());

    // Cancellation while background clipboard read is in flight -> cancelled, no file created.
    view.update(cx, |v, _| {
        v.error = None;
        v.notice.text = None;
    });
    let (entered_tx, entered_rx) = flume::bounded(1);
    let (release_tx, release_rx) = flume::bounded(1);
    *shell.on_clipboard_data.lock() = Some(Arc::new(move || {
        let _ = entered_tx.send(());
        let _ = release_rx.recv_timeout(std::time::Duration::from_secs(5));
        Ok(())
    }));
    cx.simulate_keystrokes(paste_shortcut());
    entered_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("worker entered clipboard read");
    view.update(cx, |v, _| {
        if let Some((progress, _)) = &v.running.progress {
            progress.request_cancel();
        }
    });
    let _ = release_tx.send(());
    wait_until(cx, &view, "cancelled paste finished", |v| {
        v.running.count() == 0 && v.notice.text.is_some()
    });
    assert!(shell.ops().is_empty());
    assert!(filled(&shell).is_empty());

    // Remote destination rejects data paste even when clipboard_has_data() is true.
    *shell.on_clipboard_data.lock() = None;
    view.update(cx, |v, cx| {
        v.paste_into(PathBuf::from("sftp://host/share"), cx);
    });
    wait_until(cx, &view, "remote paste finished", |v| {
        v.running.count() == 0
    });
    assert!(filled(&shell).is_empty());
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn macos_input_focus_paste_stays_in_path_bar_instead_of_creating_file(cx: &mut TestAppContext) {
    let (shell, view, cx) = open_posix_folder(cx, vec![], vec![]);
    *shell.data_clipboard.lock() = Some(ClipboardData::Text("should-not-create-file".into()));
    cx.dispatch_action(crate::explorer::FocusPathBar);
    cx.simulate_keystrokes("cmd-v");
    cx.run_until_parked();
    assert!(shell.ops().is_empty());
    assert!(filled(&shell).is_empty());
    let _ = view;
}

#[cfg(target_os = "macos")]
struct NativeTempPasteShell {
    root: PathBuf,
    inner: crate::platform::SystemShell,
    data: Mutex<Option<ClipboardData>>,
    seq: std::sync::atomic::AtomicU32,
}

#[cfg(target_os = "macos")]
impl Shell for NativeTempPasteShell {
    fn load_places(&self) -> Vec<crate::shell::Place> {
        Vec::new()
    }
    fn open(&self, _: &Path, _: Option<arke_core::SortSpec>) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }
    fn expand_env(&self, input: &str) -> String {
        input.to_owned()
    }
    fn format_time(&self, time: std::time::SystemTime) -> String {
        self.inner.format_time(time)
    }
    fn local_parts(&self, _: std::time::SystemTime) -> Option<[u16; 6]> {
        Some(NOW)
    }
    fn file_op(&self, op: &FileOp, owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        self.inner.file_op(op, owner)
    }
    fn file_op_settled(
        &self,
        op: &crate::shell::SettledOp,
        owner: Option<WindowRef>,
        progress: &Arc<crate::shell::OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<crate::shell::Undo>) {
        self.inner.file_op_settled(op, owner, progress)
    }
    fn fill_new_file(&self, path: &Path, fill: &NewFill) -> Result<(), ShellError> {
        self.inner.fill_new_file(path, fill)
    }
    fn create_filled_file(
        &self,
        parent: &Path,
        name: &str,
        fill: &NewFill,
        owner: Option<WindowRef>,
        progress: &Arc<crate::shell::OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<crate::shell::Undo>) {
        self.inner
            .create_filled_file(parent, name, fill, owner, progress)
    }
    fn undo(
        &self,
        undo: &crate::shell::Undo,
        _: Option<WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        let crate::shell::Undo::Remove(paths) = undo else {
            return Err(ShellError::Unsupported);
        };
        for path in paths {
            assert!(
                path.starts_with(&self.root),
                "refusing undo outside tempdir"
            );
            std::fs::remove_file(path)?;
        }
        Ok(OpOutcome::Done)
    }
    fn set_clipboard_files(&self, _: &ClipboardFiles) -> Result<u32, ShellError> {
        Err(ShellError::Unsupported)
    }
    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        Ok(None)
    }
    fn clear_clipboard_if(&self, _: u32) {}
    fn clipboard_seq(&self) -> u32 {
        self.seq.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn clipboard_has_files(&self) -> bool {
        false
    }
    fn clipboard_has_data(&self) -> bool {
        self.data.lock().is_some()
    }
    fn clipboard_data(&self) -> Result<Option<ClipboardData>, ShellError> {
        assert!(!arke_core::fs::is_ui_thread());
        Ok(self.data.lock().clone())
    }
    fn is_local_disk(&self, _: &Path) -> bool {
        true
    }
    fn is_fixed_disk(&self, _: &Path) -> bool {
        true
    }
    fn file_icon(&self, _: &Path, _: u32) -> Option<arke_core::thumbs::Thumbnail> {
        None
    }
    fn shell_menu(
        &self,
        _: &[PathBuf],
        _: bool,
        _: bool,
    ) -> Result<crate::shell::ShellMenu, ShellError> {
        Err(ShellError::Unsupported)
    }
    fn invoke_shell_menu(
        &self,
        _: u64,
        _: u32,
        _: (i32, i32),
        _: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }
    fn release_shell_menu(&self, _: u64) {}
    fn set_clipboard_text(&self, _: &str) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }
    fn reveal_in_explorer(&self, _: &Path, _: bool) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }
    fn decode_ansi(&self, bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn macos_native_tempdir_paste_creates_files_respects_symlink_collision_and_undoes(
    cx: &mut TestAppContext,
) {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let sub = root.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let victim = root.join("victim.txt");
    std::fs::write(&victim, b"keep-victim").unwrap();
    std::fs::write(root.join("Pasted 2026-12-06 153012.txt"), b"keep-existing").unwrap();
    symlink(&victim, root.join("Pasted 2026-12-06 153012 (2).txt")).unwrap();
    std::fs::write(sub.join("Pasted 2026-12-06 153012.png"), b"keep-sub").unwrap();

    let shell = Arc::new(NativeTempPasteShell {
        root: root.clone(),
        inner: crate::platform::SystemShell,
        data: Mutex::new(None),
        seq: std::sync::atomic::AtomicU32::new(1),
    });
    let services = Services {
        fs: Arc::new(arke_core::RealFs),
        shell: Arc::clone(&shell) as Arc<dyn Shell>,
        remotes: crate::remote_shell::test_remotes(),
    };
    let (ws, cx) = setup_workspace_services(cx, services, root.clone());
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(
        cx,
        &view,
        "native dir loaded",
        loaded(root.to_str().unwrap()),
    );

    let text = "héllo 世界\r\nline2\0end";
    *shell.data.lock() = Some(ClipboardData::Text(text.into()));
    cx.simulate_keystrokes("cmd-v");
    let expected_txt = root.join("Pasted 2026-12-06 153012 (3).txt");
    wait_until(cx, &view, "native text paste finished", |v| {
        v.running.count() == 0 && expected_txt.is_file()
    });
    assert_eq!(std::fs::read(&expected_txt).unwrap(), text.as_bytes());
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep-victim");
    assert_eq!(
        std::fs::read(root.join("Pasted 2026-12-06 153012.txt")).unwrap(),
        b"keep-existing"
    );
    cx.simulate_keystrokes("cmd-z");
    wait_until(cx, &view, "native text undo finished", |v| {
        v.running.count() == 0 && !expected_txt.exists()
    });

    // Real PNG paste into subfolder through paste_into.
    let mut png = Vec::new();
    let img = image::RgbaImage::from_pixel(2, 1, image::Rgba([200, 100, 50, 128]));
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    *shell.data.lock() = Some(ClipboardData::Png(png));
    shell.seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    view.update(cx, |v, cx| v.paste_into(sub.clone(), cx));
    let expected_png = sub.join("Pasted 2026-12-06 153012 (2).png");
    wait_until(cx, &view, "native sub png paste finished", |v| {
        v.running.count() == 0 && expected_png.is_file()
    });
    assert_eq!(
        std::fs::read(sub.join("Pasted 2026-12-06 153012.png")).unwrap(),
        b"keep-sub"
    );
    let decoded = arke_core::thumbs::load_any_image(&std::fs::read(&expected_png).unwrap())
        .unwrap()
        .to_rgba8();
    assert_eq!(decoded.get_pixel(0, 0).0, [200, 100, 50, 128]);
    cx.simulate_keystrokes("cmd-z");
    wait_until(cx, &view, "native sub png undo finished", |v| {
        v.running.count() == 0 && !expected_png.exists()
    });
}
