// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI tests for the preview and thumbnail additions of 0.8: PDF first pages as thumbnails, SVG
//! and plain `.gz` previews, and the draggable boundary between the preview and its details.

use gpui::{Modifiers, MouseButton, Pixels, point, px};

use super::*;
use crate::explorer::PreviewBody;
use crate::settings::SettingsStore;

fn previewed(v: &Explorer, cx: &App) -> bool {
    v.preview
        .read(cx)
        .shown()
        .is_some_and(|p| !matches!(p.body, PreviewBody::Loading(_)))
}

/// Shows the side preview pane at a fixed width in a window of the given size.
fn open_pane(view: &Entity<Explorer>, cx: &mut VisualTestContext, window: (f32, f32)) {
    cx.simulate_resize(gpui::size(px(window.0), px(window.1)));
    cx.update(|_, cx| crate::prefs::set_preview_width(Some(px(360.)), cx));
    // In the settings too: saving anything there (the boundary, say) syncs the pane from them.
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.preview_pane = true, cx));
    });
    view.update(cx, |v, cx| {
        v.display.preview_pane = true;
        cx.notify();
    });
}

/// Redraws until `done` holds, for results that arrive from background threads.
fn settle(
    cx: &mut VisualTestContext,
    what: &str,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(cx) {
        assert!(Instant::now() < deadline, "{what}");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Grid view: a PDF's first page is its thumbnail, rendered off the UI thread by the same
/// renderer as the preview. Online-only, empty and non-PDF files are never rendered (a render
/// would download the cloud file).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn grid_view_shows_the_first_page_of_pdfs(cx: &mut TestAppContext) {
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\docs",
        vec![
            file("a.pdf", 100),
            Entry::new(
                "cloud.pdf",
                EntryKind::File,
                100,
                None,
                RECALL_ON_DATA_ACCESS,
            ),
            file("empty.pdf", 0),
            file("notes.txt", 5),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\docs");
    wait_until(cx, &view, "load", loaded(r"C:\docs"));
    cx.simulate_keystrokes("ctrl-shift-2");
    // The online-only one is never rendered (that would download it): its picture is the cloud
    // thumbnail, which reads nothing (#1317).
    let expected = vec![
        (PathBuf::from(r"C:\docs\a.pdf"), MediaKind::Pdf),
        (PathBuf::from(r"C:\docs\cloud.pdf"), MediaKind::Cloud),
    ];
    settle(cx, "the PDF's first page never loaded", |cx| {
        let mut loaded = loaded_media(&view, cx);
        loaded.sort_by(|a, b| a.0.cmp(&b.0));
        loaded == expected
    });
    // Let anything wrongly queued behind it run too.
    for _ in 0..20 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    let renders = shell.pdf_renders.lock().clone();
    assert!(!renders.is_empty());
    assert!(
        renders.iter().all(|(path, page, (w, h))| {
            path == Path::new(r"C:\docs\a.pdf") && *page == 0 && w == h && *w > 0
        }),
        "only the first page of the local PDF: {renders:?}"
    );
}

fn image_size(v: &Explorer, cx: &App) -> Option<(u32, u32)> {
    match v.preview.read(cx).shown().map(|p| &p.body) {
        Some(PreviewBody::Image { width, height, .. }) => Some((*width, *height)),
        _ => None,
    }
}

#[gpui::test]
fn cached_thumbnail_shows_while_the_full_image_read_is_blocked(cx: &mut TestAppContext) {
    let root = if cfg!(windows) {
        r"C:\progressive-preview"
    } else {
        "/progressive-preview"
    };
    let path = Path::new(root).join("large.png");
    let bytes = png_bytes(2000, 1000);
    let entry = file("large.png", bytes.len() as u64);
    let fs = FakeFs::new();
    fs.insert_dir(root, vec![entry.clone()]);
    fs.set_content(&path, bytes);
    let shell = Arc::new(FakeShell {
        local_roots: vec![PathBuf::from("/")],
        ..FakeShell::default()
    });
    let (view, cx) = setup(cx, Arc::clone(&fs), shell, root);
    wait_until(cx, &view, "image listed", loaded(root));
    cx.dispatch_action(crate::explorer::ViewIcons);
    settle(cx, "thumbnail cached", |cx| {
        loaded_media(&view, cx).contains(&(path.clone(), MediaKind::Thumbnail))
    });
    let source = Arc::clone(&fs);
    let image_path = path.clone();
    std::thread::spawn(move || {
        let meta = arke_core::photo_meta::load(
            crate::media::thumb_cache(),
            source.as_ref(),
            &image_path,
            entry.modified,
            entry.size,
        );
        assert_eq!((meta.width, meta.height), (2000, 1000));
    })
    .join()
    .unwrap();
    fs.hang(&path);
    open_pane(&view, cx, (1100., 800.));
    cx.simulate_keystrokes("home");
    settle(cx, "cached image appears before the full read", |cx| {
        view.update(cx, |v, cx| image_size(v, cx) == Some((2000, 1000)))
    });
    let raster_width = |cx: &mut VisualTestContext| {
        view.update(cx, |v, cx| {
            match v.preview.read(cx).shown().map(|p| &p.body) {
                Some(PreviewBody::Image { image, .. }) => Some(image.size(0).width.0),
                _ => None,
            }
        })
    };
    assert!(raster_width(cx).unwrap() < 1600);
    fs.release(&path);
    settle(cx, "full resolution replaces the thumbnail", |cx| {
        raster_width(cx) == Some(1600)
    });
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn macos_native_images_and_application_icons_load_in_the_list_and_preview(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bundle = root.join("工具 App.app/Contents");
    std::fs::create_dir_all(bundle.join("Resources")).unwrap();
    std::fs::write(bundle.join("Info.plist"), br#"<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>com.arkex.fixture.icons</string><key>CFBundlePackageType</key><string>APPL</string><key>CFBundleIconFile</key><string>fixture.icns</string></dict></plist>"#).unwrap();
    std::fs::write(
        bundle.join("Resources/fixture.icns"),
        include_bytes!("../../assets/brand/ArkeX.icns"),
    )
    .unwrap();
    std::fs::write(root.join("photo.png"), png_bytes(600, 300)).unwrap();
    let mut jpeg = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(600, 300)
        .write_to(&mut jpeg, image::ImageFormat::Jpeg)
        .unwrap();
    std::fs::write(root.join("photo.jpg"), jpeg.into_inner()).unwrap();
    std::fs::write(root.join("broken.png"), b"invalid image").unwrap();
    std::fs::write(root.join("notes.txt"), b"Document icon fixture").unwrap();
    std::fs::create_dir(root.join("ordinary")).unwrap();
    let opened_with = std::thread::spawn({
        let document = root.join("notes.txt");
        move || crate::platform::SystemShell.type_apps(&document, 32)
    })
    .join()
    .unwrap();
    assert!(opened_with.iter().any(|app| {
        app.icon
            .as_ref()
            .is_some_and(|icon| icon.width > 0 && icon.width <= 32)
    }));
    let services = Services {
        fs: Arc::new(arke_core::RealFs),
        shell: Arc::new(crate::platform::SystemShell),
        remotes: crate::remote_shell::test_remotes(),
    };
    let (ws, cx) = setup_workspace_services(cx, services, root.to_owned());
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(
        cx,
        &view,
        "native pictures listed",
        loaded(root.to_str().unwrap()),
    );
    cx.dispatch_action(crate::explorer::ViewIcons);
    open_pane(&view, cx, (1100., 800.));
    settle(cx, "native thumbnails and application icon", |cx| {
        let media = loaded_media(&view, cx);
        ["photo.png", "photo.jpg"]
            .iter()
            .all(|name| media.contains(&(root.join(name), MediaKind::Thumbnail)))
            && media.contains(&(root.join("工具 App.app"), MediaKind::PackageIcon))
    });
    let media = loaded_media(&view, cx);
    assert!(
        !media
            .iter()
            .any(|(path, _)| path == &root.join("ordinary") || path == &root.join("notes.txt")),
        "ordinary folders and themed document types keep their ArkeX icons"
    );
    for (name, expected) in [
        ("photo.png", Some((600, 300))),
        ("photo.jpg", Some((600, 300))),
        ("工具 App.app", None),
    ] {
        view.update(cx, |v, cx| {
            let ix = names(v)
                .iter()
                .position(|candidate| candidate == name)
                .unwrap();
            v.cursor = Some(ix);
            v.selection.select_names([name.into()]);
            cx.notify();
        });
        settle(cx, "native selected item preview", |cx| {
            view.update(cx, |v, cx| {
                v.preview.read(cx).shown().is_some_and(|preview| {
                    preview.path == root.join(name)
                        && matches!(preview.body, PreviewBody::Image { .. })
                })
            })
        });
        if let Some(size) = expected {
            assert_eq!(view.update(cx, |v, cx| image_size(v, cx)), Some(size));
        } else {
            assert!(
                super::preview_info::info_rows(cx)
                    .iter()
                    .all(|(label, _)| *label != t!("preview.dimensions"))
            );
        }
    }
}

/// An SVG is drawn like an image, 1600 px on its long side whatever its own size, in its
/// proportions, and lists no pixel size (a drawing has none).
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn svg_files_are_rendered_in_the_preview(cx: &mut TestAppContext) {
    let wide = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="red"/></svg>"#;
    let tall = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="20"><rect width="10" height="20" fill="blue"/></svg>"#;
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\art",
        vec![
            file("broken.svg", 30),
            file("logo.svg", 120),
            file("tall.svg", 120),
        ],
    );
    fs.set_content(Path::new(r"C:\art\logo.svg"), wide.to_vec());
    fs.set_content(Path::new(r"C:\art\tall.svg"), tall.to_vec());
    fs.set_content(Path::new(r"C:\art\broken.svg"), b"<svg".to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\art");
    wait_until(cx, &view, "load", loaded(r"C:\art"));
    open_pane(&view, cx, (1200., 900.));

    // broken.svg: nothing to draw, but the details still list.
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "broken", |v, cx| {
        previewed(v, cx)
            && matches!(
                v.preview.read(cx).shown().map(|p| &p.body),
                Some(PreviewBody::Nothing)
            )
    });

    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "wide svg", |v, cx| {
        image_size(v, cx) == Some((1600, 800))
    });
    let rows = super::preview_info::info_rows(cx);
    assert!(
        rows.iter()
            .all(|(label, _)| *label != t!("preview.dimensions")),
        "no pixel size for a drawing: {rows:?}"
    );

    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "tall svg", |v, cx| {
        image_size(v, cx) == Some((800, 1600))
    });
}

/// A picture wider than the frame is shown in a frame as tall as the picture at the pane's width,
/// not in a taller one with the picture centered; the boundary handle sits at its bottom. A
/// tall picture keeps the full frame.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_preview_frame_hugs_a_wide_picture(cx: &mut TestAppContext) {
    let wide = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="red"/></svg>"#;
    let tall = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="20"><rect width="10" height="20" fill="blue"/></svg>"#;
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\art",
        vec![file("logo.svg", 120), file("tall.svg", 120)],
    );
    fs.set_content(Path::new(r"C:\art\logo.svg"), wide.to_vec());
    fs.set_content(Path::new(r"C:\art\tall.svg"), tall.to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\art");
    wait_until(cx, &view, "load", loaded(r"C:\art"));
    open_pane(&view, cx, (1200., 900.));
    let frame_and_handle = |cx: &mut VisualTestContext| {
        settle(cx, "the frame and handle are drawn", |cx| {
            cx.debug_bounds("preview-frame").is_some() && cx.debug_bounds("preview-split").is_some()
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        (
            cx.debug_bounds("preview-frame").expect("frame"),
            cx.debug_bounds("preview-split").expect("handle"),
        )
    };

    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "wide svg", |v, cx| {
        image_size(v, cx) == Some((1600, 800))
    });
    let (frame, handle) = frame_and_handle(cx);
    assert!(
        (frame.size.height - frame.size.width / 2.).abs() < px(2.),
        "as tall as the picture at this width: {frame:?}"
    );
    assert!(
        (handle.top() - frame.bottom()).abs() < px(2.),
        "the handle is under the picture: {frame:?} {handle:?}"
    );

    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "tall svg", |v, cx| {
        image_size(v, cx) == Some((800, 1600))
    });
    let (tall_frame, _) = frame_and_handle(cx);
    assert!(
        tall_frame.size.height > frame.size.height,
        "a tall picture keeps the full frame: {tall_frame:?}"
    );

    // Dragging the boundary far down stops at the picture's height; the share is still saved.
    cx.simulate_keystrokes("up");
    wait_until_app(cx, &view, "wide svg again", |v, cx| {
        image_size(v, cx) == Some((1600, 800))
    });
    let (_, handle) = frame_and_handle(cx);
    let at = handle.center();
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        at + point(px(0.), px(100.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(
        at + point(px(0.), px(200.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_up(
        at + point(px(0.), px(200.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    let (dragged, _) = frame_and_handle(cx);
    assert!(
        (dragged.size.height - frame.size.height).abs() < px(2.),
        "no taller than the picture: {dragged:?}"
    );
    assert!(saved_split(cx).is_some(), "the dragged share is saved");
}

/// #2559: a picture smaller than the pane is drawn at its own size, a pixel of it on each of the
/// screen's, in the middle of the frame; a larger one is still fitted to the pane.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_small_picture_is_not_blown_up_in_the_pane(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\art", vec![file("big.png", 120), file("icon.png", 120)]);
    fs.set_content(Path::new(r"C:\art\big.png"), png_bytes(900, 900));
    fs.set_content(Path::new(r"C:\art\icon.png"), png_bytes(64, 48));
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\art");
    wait_until(cx, &view, "load", loaded(r"C:\art"));
    open_pane(&view, cx, (1200., 900.));
    let drawn = |cx: &mut VisualTestContext| {
        settle(cx, "the picture is drawn", |cx| {
            cx.debug_bounds("preview-picture").is_some()
        });
        // The frame's height is known once it was laid out.
        for _ in 0..2 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
        (
            cx.debug_bounds("preview-picture").expect("picture"),
            cx.debug_bounds("preview-frame").expect("frame"),
        )
    };
    let near = |a: Pixels, b: Pixels| (a - b).abs() < px(1.);

    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "big", |v, cx| {
        image_size(v, cx) == Some((900, 900))
    });
    let (picture, frame) = drawn(cx);
    assert!(near(picture.size.height, frame.size.height), "{picture:?}");

    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "icon", |v, cx| {
        image_size(v, cx) == Some((64, 48))
    });
    let (picture, frame) = drawn(cx);
    let scale = cx.update(|window, _| window.scale_factor());
    assert!(near(picture.size.width, px(64. / scale)), "{picture:?}");
    assert!(near(picture.size.height, px(48. / scale)), "{picture:?}");
    assert!(
        near(picture.center().x, frame.center().x) && near(picture.center().y, frame.center().y),
        "{picture:?} in {frame:?}"
    );
}

/// A gzip file with one stored (uncompressed) deflate block: valid, and built by hand so the
/// test needs no compressor.
fn gzip(name: Option<&str>, content: &[u8]) -> Vec<u8> {
    let crc = {
        let mut crc = !0u32;
        for &byte in content {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    };
    let mut out = vec![
        0x1f,
        0x8b,
        8,
        if name.is_some() { 8 } else { 0 },
        0,
        0,
        0,
        0,
        0,
        0xff,
    ];
    if let Some(name) = name {
        out.extend_from_slice(name.as_bytes());
        out.push(0);
    }
    let len = u16::try_from(content.len()).unwrap();
    out.push(1);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(content);
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&u32::try_from(content.len()).unwrap().to_le_bytes());
    out
}

/// A `.gz` lists the name inside it and its uncompressed size; small text shows as text, anything
/// else keeps the icon; a name-less one is named after the file.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn gz_files_show_what_they_hold(cx: &mut TestAppContext) {
    let text = b"id,name\n1,Ann";
    let binary = [0u8, 1, 2, 3, 0, 255];
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\logs",
        vec![
            file("a.csv.gz", 100),
            file("b.bin.gz", 100),
            file("c.gz", 10),
        ],
    );
    fs.set_content(
        Path::new(r"C:\logs\a.csv.gz"),
        gzip(Some("inner.csv"), text),
    );
    fs.set_content(Path::new(r"C:\logs\b.bin.gz"), gzip(None, &binary));
    fs.set_content(Path::new(r"C:\logs\c.gz"), b"not gzip, just bytes".to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\logs");
    wait_until(cx, &view, "load", loaded(r"C:\logs"));
    open_pane(&view, cx, (1200., 900.));
    let row =
        |cx: &mut VisualTestContext, label: String| super::preview_info::info_value(cx, &label);

    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "gz text", |v, cx| {
        v.preview
            .read(cx)
            .shown()
            .is_some_and(|p| p.body.text().is_some())
    });
    assert_eq!(
        view.update(cx, |v, cx| v
            .preview
            .read(cx)
            .shown()
            .and_then(|p| p.body.text())),
        Some("id,name\n1,Ann".to_string())
    );
    assert_eq!(
        row(cx, t!("preview.gzip_name").to_string()).as_deref(),
        Some("inner.csv")
    );
    assert_eq!(
        row(cx, t!("preview.gzip_size").to_string()),
        Some(arke_core::format::format_size(text.len() as u64))
    );

    // Not text: the icon, with the name taken from the file, as the header has none.
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "gz binary", |v, cx| {
        matches!(
            v.preview.read(cx).shown().map(|p| &p.body),
            Some(PreviewBody::Gzip(_))
        )
    });
    assert_eq!(
        row(cx, t!("preview.gzip_name").to_string()).as_deref(),
        Some("b.bin")
    );
    assert_eq!(
        row(cx, t!("preview.gzip_size").to_string()),
        Some(arke_core::format::format_size(binary.len() as u64))
    );

    // Not gzip at all: nothing to show beyond the usual details.
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "damaged gz", |v, cx| {
        previewed(v, cx)
            && matches!(
                v.preview.read(cx).shown().map(|p| &p.body),
                Some(PreviewBody::Nothing)
            )
    });
    assert_eq!(row(cx, t!("preview.gzip_name").to_string()), None);
}

fn saved_split(cx: &mut VisualTestContext) -> Option<u16> {
    cx.update(|_, cx| SettingsStore::global(cx).read(cx).settings.preview_split)
}

/// The boundary between the preview content and the details below it follows a drag, within
/// limits, is saved as a share of the pane's height, and goes back to automatic on a double
/// click.
#[gpui::test]
fn the_preview_boundary_can_be_dragged(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.bin", 5)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    // Wide enough that the list's columns leave the preview its own width (#1006).
    open_pane(&view, cx, (1800., 900.));
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "previewed", previewed);
    // The preview arrived after the last frame: draw until the boundary is on screen.
    settle(cx, "the boundary handle is drawn", |cx| {
        cx.debug_bounds("preview-split").is_some()
    });
    assert_eq!(crate::prefs::preview_split(), None);

    // Drawn again first: the last frame may predate the drag that just ended.
    let handle = |cx: &mut VisualTestContext| {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        cx.debug_bounds("preview-split")
            .expect("the boundary handle is drawn")
    };
    let drag = |cx: &mut VisualTestContext, dy: f32| {
        let grab = handle(cx);
        let at = point(grab.center().x, grab.center().y);
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(
            at + point(px(0.), px(dy / 2.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.simulate_mouse_move(
            at + point(px(0.), px(dy)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.simulate_mouse_up(
            at + point(px(0.), px(dy)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.run_until_parked();
    };

    // Up by 40 px: the content gets that much shorter.
    let before = handle(cx).bottom();
    drag(cx, -40.);
    let after = handle(cx).bottom();
    assert!(
        (before - after - px(40.)).abs() < px(2.),
        "the boundary followed the cursor: {before:?} -> {after:?}"
    );
    let share = saved_split(cx).expect("saved on release");
    assert!((150..=800).contains(&share), "{share}");

    // Dragged to the very top: held at the smallest share, not collapsed.
    drag(cx, -2000.);
    let smallest = saved_split(cx).expect("saved");
    assert_eq!(smallest, 150);
    assert!(handle(cx).bottom() > px(100.), "content keeps some height");

    // Double click: automatic again, and saved so.
    let at = handle(cx).center();
    cx.simulate_click(at, Modifiers::none());
    cx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    cx.run_until_parked();
    assert_eq!(crate::prefs::preview_split(), None);
    assert_eq!(saved_split(cx), None);
    assert!(
        (handle(cx).bottom() - before).abs() < px(2.),
        "back to the first height"
    );
}

/// Moving on from a previewed picture frees its copy in the window's GPU atlas. Dropped while the
/// window was being updated, it stayed there: the pane kept every picture shown, about 7 MB each.
#[gpui::test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_previous_picture_leaves_the_gpu_atlas(cx: &mut TestAppContext) {
    let wide = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="red"/></svg>"#;
    let tall = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="20"><rect width="10" height="20" fill="blue"/></svg>"#;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\art", vec![file("a.svg", 120), file("b.svg", 120)]);
    fs.set_content(Path::new(r"C:\art\a.svg"), wide.to_vec());
    fs.set_content(Path::new(r"C:\art\b.svg"), tall.to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\art");
    wait_until(cx, &view, "load", loaded(r"C:\art"));
    open_pane(&view, cx, (1200., 900.));
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "a.svg", |v, cx| {
        image_size(v, cx) == Some((1600, 800))
    });
    let first = view.update(cx, |v, cx| {
        match v.preview.read(cx).shown().map(|p| &p.body) {
            Some(PreviewBody::Image { image, .. }) => Arc::clone(image),
            _ => panic!("a picture"),
        }
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.update(|window, _| window.has_image_atlas_entry(&first)),
        "drawn, so in the atlas"
    );
    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "b.svg", |v, cx| {
        image_size(v, cx) == Some((800, 1600))
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        !cx.update(|window, _| window.has_image_atlas_entry(&first)),
        "the picture before is gone from the atlas"
    );
}

/// A video lists its frame size, length, bitrate (#574) and frame rate under its frame, read off
/// the UI thread and once per file. A song's cover art is its picture, but the cover's size is not the
/// song's: no dimensions for it, and none of the details a song the system knows nothing about
/// lacks.
#[gpui::test]
fn videos_and_songs_list_their_media_details(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\media574",
        vec![file("silent.mp3", 100), file("trip.mp4", 100)],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\media574");
    wait_until(cx, &view, "load", loaded(r"C:\media574"));
    open_pane(&view, cx, (1200., 900.));
    let label = |key: &str| t!(key).to_string();

    cx.simulate_keystrokes("down");
    wait_until_app(cx, &view, "the song's cover", |v, cx| {
        image_size(v, cx).is_some()
    });
    let rows = super::preview_info::info_rows(cx);
    assert!(
        rows.iter().all(|(l, _)| *l != label("preview.dimensions")
            && *l != label("preview.duration")
            && *l != label("preview.bitrate")
            && *l != label("preview.frame_rate")),
        "{rows:?}"
    );

    cx.simulate_keystrokes("down");
    let duration = label("preview.duration");
    let has_duration = |cx: &mut VisualTestContext| {
        super::preview_info::info_rows(cx)
            .iter()
            .any(|(l, _)| *l == duration)
    };
    wait_screen(cx, "the video's details", has_duration);
    let rows = super::preview_info::info_rows(cx);
    let value = |key: &str| {
        rows.iter()
            .find(|(l, _)| *l == label(key))
            .map(|(_, v)| v.clone())
    };
    assert_eq!(value("preview.dimensions").as_deref(), Some("1920 × 1080"));
    assert_eq!(value("preview.duration").as_deref(), Some("3:07"));
    assert_eq!(value("preview.bitrate").as_deref(), Some("4,500 kbps"));
    assert_eq!(value("preview.frame_rate").as_deref(), Some("29.97 fps"));
    // The frame rate comes right after the bitrate, with the video's other details.
    let at = |key: &str| rows.iter().position(|(l, _)| *l == label(key));
    assert_eq!(
        at("preview.frame_rate"),
        at("preview.bitrate").map(|ix| ix + 1),
        "{rows:?}"
    );

    // Back to the song and to the video again: its details come from the cache.
    cx.simulate_keystrokes("up");
    wait_screen(cx, "the song again", |cx| !has_duration(cx));
    cx.simulate_keystrokes("down");
    wait_screen(cx, "the video's details again", has_duration);
    let reads = shell.detail_reads.lock().clone();
    assert_eq!(
        reads.iter().filter(|p| p.ends_with("trip.mp4")).count(),
        1,
        "{reads:?}"
    );
}
