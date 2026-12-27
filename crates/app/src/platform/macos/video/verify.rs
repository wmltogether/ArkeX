// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Host-only regression harness: the same helper, IPC, source registry, and Metal renderer as Quick Look.

#![expect(
    clippy::panic,
    reason = "This opt-in native regression harness fails immediately with context when an observed operation fails."
)]

use super::*;
use gpui::{
    Bounds, ContentMask, Corners, DevicePixels, NativeSurfaceSource as _, PaintSurface,
    PlatformHeadlessRenderer as _, Point, ScaledPixels, Scene, size,
};

fn wait_until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !predicate() {
        assert!(
            Instant::now() < deadline,
            "native video condition timed out"
        );
        std::thread::sleep(Duration::from_millis(4));
    }
}

fn report(session: &VideoSession, mut matches: impl FnMut(&Report) -> bool) -> Report {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let result = session
            .reports
            .recv_deadline(deadline)
            .unwrap_or_else(|error| panic!("native video report timed out: {error}"));
        assert!(
            !matches!(result, Report::Error { .. } | Report::Unavailable { .. }),
            "native video failed: {result:?}"
        );
        if matches(&result) {
            return result;
        }
    }
}

fn scene(surface: gpui::SharedSurface, first: &gpui::NativeSurfaceFrame) -> Scene {
    let bounds = Bounds {
        origin: Point::default(),
        size: size(ScaledPixels(480.), ScaledPixels(270.)),
    };
    let mut scene = Scene::default();
    scene.insert_primitive(PaintSurface {
        order: 0,
        bounds,
        content_mask: ContentMask { bounds },
        image_buffer: first.retained_buffer(),
        shared_surface: Some(surface),
        corner_bounds: bounds,
        corner_radii: Corners::default(),
        opacity: 1.,
        grayscale: false,
    });
    scene.finish();
    scene
}

/// Runs on OS thread zero and creates no application windows or user settings.
#[expect(
    clippy::too_many_lines,
    reason = "This integration scenario verifies one decoder lifetime across playback, backpressure, seek and GPU retirement."
)]
pub(crate) fn run() {
    if std::env::args().nth(1).as_deref() == Some(crate::video_host::HOST_ARG) {
        super::run();
        return;
    }
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../platform/tests/fixtures/video/bars-h264-960x540-60fps.mov")
        .canonicalize()
        .unwrap_or_else(|error| panic!("fixture unavailable: {error}"));
    let start = Instant::now();
    let session =
        open(&fixture, (480, 270)).unwrap_or_else(|| panic!("native session unavailable"));
    let source = SOURCES
        .lock()
        .get(&session.id)
        .map_or_else(|| panic!("source unavailable"), Arc::clone);
    let opened = report(&session, |r| matches!(r, Report::Opened { .. }));
    let Report::Opened {
        width,
        height,
        handles,
        ..
    } = opened
    else {
        unreachable!()
    };
    assert_eq!((width, height), (480, 270));
    session.keep_handles(&handles);
    report(&session, |r| matches!(r, Report::Frame { .. }));
    let first_frame_latency = start.elapsed();
    let first = source
        .frame()
        .unwrap_or_else(|| panic!("native first frame unavailable"));
    let texture = SharedTexture::new(1, Arc::from(handles), Arc::default(), width, height);
    let surface = texture
        .frames()
        .unwrap_or_else(|| panic!("native surface unavailable"));
    let scene = scene(surface, &first);
    drop(first);
    let mut renderer = gpui_macos::metal_renderer::MetalHeadlessRenderer::new()
        .unwrap_or_else(|e| panic!("Metal unavailable: {e}"));
    // Readback exists only in this verification harness, to assert the rendered pixels.
    let before = renderer
        .render_scene_to_image(&scene, size(DevicePixels(480), DevicePixels(270)))
        .unwrap_or_else(|e| panic!("Metal import failed: {e}"));
    assert!(
        before.pixels().any(|p| p.0[0] > 160 && p.0[1] < 80),
        "red band missing"
    );
    assert!(
        before.pixels().any(|p| p.0[1] > 160 && p.0[0] < 80),
        "green band missing"
    );
    session.send(Command::Play);
    report(&session, |r| {
        matches!(
            r,
            Report::State {
                state: PlayState::Playing,
                ..
            }
        )
    });
    let baseline = source.received.load(Ordering::Relaxed);
    let playing = Instant::now();
    while playing.elapsed() < Duration::from_millis(650) {
        renderer
            .render_scene(&scene, size(DevicePixels(480), DevicePixels(270)))
            .unwrap_or_else(|e| panic!("Metal present failed: {e}"));
        std::thread::sleep(Duration::from_millis(8));
    }
    let frames = source.received.load(Ordering::Relaxed) - baseline;
    assert!(frames >= 20, "received only {frames} frames in 650 ms");
    let after = renderer
        .render_scene_to_image(&scene, size(DevicePixels(480), DevicePixels(270)))
        .unwrap_or_else(|e| panic!("Metal re-present failed: {e}"));
    assert_ne!(
        before.as_raw(),
        after.as_raw(),
        "cached scene failed to resolve the latest frame"
    );
    // Pin all three consumer leases. The helper must stop pulling new decoder buffers.
    let mut held = Vec::new();
    wait_until(|| {
        if let Some(frame) = source.frame()
            && held.iter().all(|old| !Arc::ptr_eq(old, &frame))
        {
            held.push(frame);
        }
        held.len() == 3
    });
    std::thread::sleep(Duration::from_millis(80));
    let stalled = source.received.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(160));
    assert_eq!(
        source.received.load(Ordering::Relaxed),
        stalled,
        "lease arena exceeded three frames"
    );
    held.clear();
    wait_until(|| source.received.load(Ordering::Relaxed) > stalled);
    session.send(Command::Pause);
    report(&session, |r| {
        matches!(
            r,
            Report::State {
                state: PlayState::Paused,
                ..
            }
        )
    });
    // Allow the final pre-pause frame to arrive; repeated paused presents keep its lease current.
    std::thread::sleep(Duration::from_millis(80));
    let paused = renderer
        .render_scene_to_image(&scene, size(DevicePixels(480), DevicePixels(270)))
        .unwrap_or_else(|e| panic!("paused present failed: {e}"));
    let repeated = renderer
        .render_scene_to_image(&scene, size(DevicePixels(480), DevicePixels(270)))
        .unwrap_or_else(|e| panic!("repeated present failed: {e}"));
    assert_eq!(paused.as_raw(), repeated.as_raw());
    session.send(Command::Seek { seconds: 1.4 });
    session.send(Command::Seek { seconds: 0.3 });
    report(
        &session,
        |r| matches!(r, Report::Frame { position, .. } if (*position - 0.3).abs() < 0.05),
    );
    let pinned = source
        .frame()
        .unwrap_or_else(|| panic!("seek frame missing"));
    drop(session);
    wait_until(|| source.closed.load(Ordering::Acquire));
    std::thread::sleep(Duration::from_millis(160));
    assert!(
        !source.retired.load(Ordering::Acquire),
        "helper retired while a consumer/GPU lease remained"
    );
    drop(pinned);
    wait_until(|| source.retired.load(Ordering::Acquire));
    let closed = renderer
        .render_scene_to_image(&scene, size(DevicePixels(480), DevicePixels(270)))
        .unwrap_or_else(|e| panic!("closed present failed: {e}"));
    assert!(
        closed.pixels().all(|p| p.0[0..3] == [0, 0, 0]),
        "closed source drew stale pixels"
    );
    let portrait = open(&fixture.with_file_name("bars-h264-rotated.mov"), (480, 270))
        .unwrap_or_else(|| panic!("portrait session unavailable"));
    let portrait_opened = report(&portrait, |r| matches!(r, Report::Opened { .. }));
    let Report::Opened {
        width,
        height,
        handles,
        ..
    } = portrait_opened
    else {
        unreachable!()
    };
    assert_eq!((width, height), (90, 160));
    portrait.keep_handles(&handles);
    report(&portrait, |r| matches!(r, Report::Frame { .. }));
    let portrait_source = SOURCES
        .lock()
        .get(&portrait.id)
        .map_or_else(|| panic!("portrait source unavailable"), Arc::clone);
    let crashing =
        open(&fixture, (480, 270)).unwrap_or_else(|| panic!("fault-isolation session unavailable"));
    report(&crashing, |r| matches!(r, Report::Opened { .. }));
    report(&crashing, |r| matches!(r, Report::Frame { .. }));
    let crashing_source = SOURCES
        .lock()
        .get(&crashing.id)
        .map_or_else(|| panic!("fault-isolation source unavailable"), Arc::clone);
    crashing_source.crash.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let result = crashing
            .reports
            .recv_deadline(deadline)
            .unwrap_or_else(|e| panic!("helper crash was not reported: {e}"));
        if matches!(result, Report::Error { .. }) {
            break;
        }
    }
    assert!(crashing_source.closed.load(Ordering::Acquire));
    assert!(
        portrait_source.frame().is_some(),
        "another helper's crash cleared this session"
    );
    portrait.send(Command::Seek { seconds: 0.2 });
    report(
        &portrait,
        |r| matches!(r, Report::Frame { position, .. } if (*position - 0.2).abs() < 0.05),
    );
    drop(crashing);
    drop(portrait);
    wait_until(|| portrait_source.retired.load(Ordering::Acquire));
    verify_disconnect(&fixture, &mut renderer);
    let _ = writeln!(
        io::stdout().lock(),
        "native video passed: first frame {first_frame_latency:?}; {frames} frames / 650 ms; retained cached-scene Metal presentation, three-frame backpressure, pause, seek, close, portrait and simultaneous-session crash isolation and leased-buffer disconnect exit verified"
    );
}

fn verify_disconnect(
    fixture: &Path,
    renderer: &mut gpui_macos::metal_renderer::MetalHeadlessRenderer,
) {
    let session =
        open(fixture, (480, 270)).unwrap_or_else(|| panic!("disconnect session unavailable"));
    report(&session, |r| matches!(r, Report::Opened { .. }));
    report(&session, |r| matches!(r, Report::Frame { .. }));
    let source = SOURCES
        .lock()
        .get(&session.id)
        .map_or_else(|| panic!("disconnect source unavailable"), Arc::clone);
    let pinned = source
        .frame()
        .unwrap_or_else(|| panic!("disconnect frame unavailable"));
    source.disconnect.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let result = session
            .reports
            .recv_deadline(deadline)
            .unwrap_or_else(|e| panic!("disconnect not reported: {e}"));
        if matches!(result, Report::Error { .. }) {
            break;
        }
    }
    assert!(
        source.guarded_disconnect.load(Ordering::Acquire),
        "outstanding producer leases were dropped without the guarded helper exit"
    );
    let mut retained = scene(gpui::SharedSurface { source }, &pinned);
    retained.surfaces[0].shared_surface = None;
    let image = renderer
        .render_scene_to_image(&retained, size(DevicePixels(480), DevicePixels(270)))
        .unwrap_or_else(|e| panic!("imported frame did not survive producer exit: {e}"));
    assert!(image.pixels().any(|p| p.0[0] > 160 && p.0[1] < 80));
    drop(pinned);
    drop(session);
}
