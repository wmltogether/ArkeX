// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Native macOS video thumbnail generation via AVFoundation (`AVAssetImageGenerator`).
//!
//! Runs on background threads only, revalidates the final canonical target (including Finder
//! aliases without UI or mounting) through the owning filesystem adapter before opening media,
//! and rasterizes the returned `CGImage` into straight RGBA8 bytes for `arke_core::thumbs` cache
//! storage. This CPU rasterization path is intentionally separate from zero-readback playback.

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use arke_core::thumbs::Thumbnail;
use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize, Type as _};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, CGInterpolationQuality, kCGColorSpaceSRGB,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString, NSURL};

use super::{
    AVMediaTypeVideo, AVURLAssetPreferPreciseDurationAndTimingKey,
    AVURLAssetReferenceRestrictionsKey, CMTime, K_CM_TIME_FLAGS_VALID, KeyLoadStatus, key_loaded,
    key_status, load_keys_cancellable, remaining_budget, resolve_guarded_local_media_path,
};
use crate::error::PlatformError;

/// Overall wall-clock budget covering asset key loading and asynchronous frame decoding.
const THUMBNAIL_TIMEOUT: Duration = Duration::from_secs(8);

/// Maximum allowed thumbnail edge length in pixels.
const MAX_THUMBNAIL_SIDE: u32 = 4096;

/// Upper bound on allocated straight-RGBA8 thumbnail storage (4096 x 4096 x 4 bytes).
const MAX_THUMBNAIL_BYTES: usize =
    (MAX_THUMBNAIL_SIDE as usize) * (MAX_THUMBNAIL_SIDE as usize) * 4;

/// Poll interval while waiting for `AVAssetImageGenerator` so cancellation stays responsive.
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(10);

struct SendableCgImage(CFRetained<CGImage>);

// SAFETY: `CGImage` instances are immutable and Core Foundation retain/release is thread-safe.
unsafe impl Send for SendableCgImage {}

/// Generates a bounded, orientation-correct straight-RGBA8 thumbnail frame for a local,
/// non-placeholder video file. Returns `Ok(None)` for non-video, missing, remote, cloud
/// placeholder, or undecodable files, and `Err` on transient timeout, cancellation, or I/O errors.
/// Call on a background thread.
pub fn video_thumbnail(path: &Path, max_side: u32) -> Result<Option<Thumbnail>, PlatformError> {
    video_thumbnail_cancellable(path, max_side, &|| false)
}

/// Cancellable variant of [`video_thumbnail`]. Checks `cancelled` before filesystem/alias guards,
/// while loading asset keys, during asynchronous frame generation, and before rasterization.
/// Cancellation returns `Err(io::ErrorKind::Interrupted)` so callers do not negative-cache it.
/// Call on a background thread.
pub fn video_thumbnail_cancellable(
    path: &Path,
    max_side: u32,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<Thumbnail>, PlatformError> {
    let deadline = Instant::now() + THUMBNAIL_TIMEOUT;
    video_thumbnail_bounded(path, max_side, deadline, cancelled)
}

/// `AVAssetReferenceRestrictionForbidAll` from `AVAsset.h`: keep decoding self-contained so
/// reference movies cannot reach external or cloud paths outside the validated target.
const AV_ASSET_REFERENCE_RESTRICTION_FORBID_ALL: usize = 0xFFFF;

fn video_thumbnail_bounded(
    path: &Path,
    max_side: u32,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<Thumbnail>, PlatformError> {
    if max_side == 0 {
        return Ok(None);
    }
    if cancelled() {
        return Err(io::Error::from(io::ErrorKind::Interrupted).into());
    }
    let Some(resolved) = resolve_guarded_local_media_path(path)? else {
        return Ok(None);
    };
    let side = max_side.min(MAX_THUMBNAIL_SIDE);
    let Some(image) = decode_frame(&resolved, side, deadline, cancelled)? else {
        return Ok(None);
    };
    if cancelled() {
        return Err(io::Error::from(io::ErrorKind::Interrupted).into());
    }
    Ok(cg_image_to_thumbnail(&image.0, side))
}

/// Classifies an AVFoundation/Foundation failure into definitive `Ok(())` (unrecognized/unparseable
/// container, missing frame, or missing file) vs transient/policy `Err(ErrorKind)` so callers never
/// permanently negative-cache transient codec-service failures (such as `AVErrorDecodeFailed`
/// `-11821` wrapping `kVTVideoDecoderMalfunctionErr` `-12911`).
fn classify_av_error(domain: Option<&str>, code: isize) -> Result<(), io::ErrorKind> {
    // Definitive structural/format AVError codes from `<AVFoundation/AVError.h>`:
    // FileFormatNotRecognized (-11828), FileFailedToParse (-11829), NoImageAtTime (-11832),
    // DecoderNotFound (-11833), OperationNotSupportedForAsset (-11838), FormatUnsupported (-11864),
    // OperationNotSupportedForPreset (-11871). Generic DecodeFailed (-11821) is kept retryable
    // because VideoToolbox service malfunctions surface under it.
    const AV_DEFINITIVE: &[isize] = &[-11828, -11829, -11832, -11833, -11838, -11864, -11871];
    match domain {
        Some("AVFoundationErrorDomain") if AV_DEFINITIVE.contains(&code) => Ok(()),
        Some("AVFoundationErrorDomain") if code == -11878 => Err(io::ErrorKind::Interrupted),
        Some("AVFoundationErrorDomain") if code == -11801 => Err(io::ErrorKind::OutOfMemory),
        Some("NSCocoaErrorDomain") if matches!(code, 4 | 260) => Ok(()),
        Some("NSCocoaErrorDomain") if code == 257 => Err(io::ErrorKind::PermissionDenied),
        Some("NSCocoaErrorDomain") if code == 3072 => Err(io::ErrorKind::Interrupted),
        _ => Err(io::ErrorKind::Other),
    }
}

fn target_sample_time(duration_secs: Option<f64>) -> CMTime {
    match duration_secs {
        Some(secs) if secs.is_finite() && secs > 0.5 => CMTime {
            value: ((secs * 0.1).min(2.0) * 600.0).round() as i64,
            timescale: 600,
            flags: K_CM_TIME_FLAGS_VALID,
            epoch: 0,
        },
        _ => CMTime::zero(),
    }
}

fn decode_frame(
    path: &Path,
    max_side: u32,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<SendableCgImage>, PlatformError> {
    autoreleasepool(|_| {
        let Some(url) = NSURL::from_file_path(path) else {
            return Ok(None);
        };
        let Some(asset_cls) = AnyClass::get(c"AVURLAsset") else {
            return Ok(None);
        };
        // SAFETY: AVFoundation defines this immutable options key constant.
        let precise_key = unsafe { AVURLAssetPreferPreciseDurationAndTimingKey };
        // SAFETY: AVFoundation defines this immutable options key constant.
        let ref_key = unsafe { AVURLAssetReferenceRestrictionsKey };
        let precise_false = NSNumber::new_bool(false);
        let forbid_refs = NSNumber::new_usize(AV_ASSET_REFERENCE_RESTRICTION_FORBID_ALL);
        let options = NSDictionary::<NSString, AnyObject>::from_slices(
            &[precise_key, ref_key],
            &[&*precise_false, &*forbid_refs],
        );
        // SAFETY: `URLAssetWithURL:options:` accepts a valid file NSURL and options dictionary.
        let asset: Option<Retained<AnyObject>> =
            unsafe { msg_send![asset_cls, URLAssetWithURL: &*url, options: &*options] };
        let Some(asset) = asset else {
            return Ok(None);
        };
        let k_duration = NSString::from_str("duration");
        let k_tracks = NSString::from_str("tracks");
        let keys = NSArray::from_slice(&[&*k_duration, &*k_tracks]);
        load_keys_cancellable(&asset, &asset, &keys, deadline, cancelled)?;
        if cancelled() {
            return Err(io::Error::from(io::ErrorKind::Interrupted).into());
        }
        match key_status(&asset, &k_tracks) {
            KeyLoadStatus::Loaded => {}
            KeyLoadStatus::Cancelled => {
                return Err(io::Error::from(io::ErrorKind::Interrupted).into());
            }
            KeyLoadStatus::Failed { domain, code } => {
                return match classify_av_error(domain.as_deref(), code) {
                    Ok(()) => Ok(None),
                    Err(kind) => Err(io::Error::from(kind).into()),
                };
            }
            KeyLoadStatus::Other => {
                return Err(io::Error::other("AVFoundation tracks key did not complete").into());
            }
        }
        // SAFETY: AVFoundation defines this immutable media type constant.
        let video_type = unsafe { AVMediaTypeVideo };
        // SAFETY: `"tracks"` is loaded on this `AVURLAsset`.
        let video_tracks: Retained<NSArray<AnyObject>> =
            unsafe { msg_send![&*asset, tracksWithMediaType: video_type] };
        if video_tracks.is_empty() {
            return Ok(None);
        }
        let duration_secs = if key_loaded(&asset, &k_duration) {
            // SAFETY: `"duration"` is loaded on this `AVURLAsset`.
            let duration: CMTime = unsafe { msg_send![&*asset, duration] };
            duration.seconds()
        } else {
            None
        };
        let target = target_sample_time(duration_secs);
        match generate_at_time(&asset, max_side, target, deadline, cancelled)? {
            Some(img) => Ok(Some(img)),
            None if target.value > 0 && remaining_budget(deadline).is_ok() => {
                generate_at_time(&asset, max_side, CMTime::zero(), deadline, cancelled)
            }
            None => Ok(None),
        }
    })
}

fn make_image_completion_block(
    tx: flume::Sender<Result<Option<SendableCgImage>, io::ErrorKind>>,
) -> RcBlock<dyn Fn(*mut CGImage, CMTime, *mut NSError)> {
    RcBlock::new(
        move |image: *mut CGImage, _actual: CMTime, error: *mut NSError| {
            // SAFETY: AVFoundation keeps `image` alive for this callback; retaining copies ownership.
            let image_ref = unsafe { image.as_ref() };
            let outcome = if let Some(image_ref) = image_ref {
                Ok(Some(SendableCgImage(image_ref.retain())))
            } else {
                // SAFETY: AVFoundation keeps `error` alive for this callback when non-null.
                let err_ref = unsafe { error.as_ref() };
                let (domain, code) =
                    err_ref.map_or((None, 0), |e| (Some(e.domain().to_string()), e.code()));
                log::debug!("AVAssetImageGenerator failed ({domain:?}:{code})");
                match classify_av_error(domain.as_deref(), code) {
                    Ok(()) => Ok(None),
                    Err(kind) => Err(kind),
                }
            };
            let _ = tx.try_send(outcome);
        },
    )
}

fn generate_at_time(
    asset: &AnyObject,
    max_side: u32,
    time: CMTime,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<SendableCgImage>, PlatformError> {
    let Some(gen_cls) = AnyClass::get(c"AVAssetImageGenerator") else {
        return Ok(None);
    };
    // SAFETY: `asset` is a valid `AVURLAsset`.
    let generator: Option<Retained<AnyObject>> =
        unsafe { msg_send![gen_cls, assetImageGeneratorWithAsset: asset] };
    let Some(generator) = generator else {
        return Ok(None);
    };
    // SAFETY: `appliesPreferredTrackTransform` is a standard BOOL property on `AVAssetImageGenerator`.
    unsafe {
        let _: () = msg_send![&*generator, setAppliesPreferredTrackTransform: true];
    }
    let bounding_box = CGSize::new(f64::from(max_side), f64::from(max_side));
    // SAFETY: `maximumSize` is a standard CGSize property on `AVAssetImageGenerator`.
    unsafe {
        let _: () = msg_send![&*generator, setMaximumSize: bounding_box];
    }
    let (tx, rx) = flume::bounded::<Result<Option<SendableCgImage>, io::ErrorKind>>(1);
    let completion = make_image_completion_block(tx);
    // SAFETY: macOS 13+ `generateCGImageAsynchronouslyForTime:completionHandler:` copies `completion`.
    unsafe {
        let _: () = msg_send![
            &*generator,
            generateCGImageAsynchronouslyForTime: time,
            completionHandler: &*completion
        ];
    }
    drop(completion);
    loop {
        if cancelled() {
            cancel_generation(&generator, asset);
            return Err(io::Error::from(io::ErrorKind::Interrupted).into());
        }
        let Ok(budget) = remaining_budget(deadline) else {
            cancel_generation(&generator, asset);
            return Err(io::Error::from(io::ErrorKind::TimedOut).into());
        };
        match rx.recv_timeout(budget.min(CANCEL_POLL_INTERVAL)) {
            Ok(Ok(image)) => return Ok(image),
            Ok(Err(kind)) => return Err(io::Error::from(kind).into()),
            Err(flume::RecvTimeoutError::Timeout) => {}
            Err(flume::RecvTimeoutError::Disconnected) => {
                return Err(io::Error::from(io::ErrorKind::BrokenPipe).into());
            }
        }
    }
}

fn cancel_generation(generator: &AnyObject, asset: &AnyObject) {
    // SAFETY: `generator` is retained locally; late callbacks retain or drop safely.
    unsafe {
        let _: () = msg_send![generator, cancelAllCGImageGeneration];
    }
    // SAFETY: `asset` is retained locally; cancelling aborts in-flight loading work.
    unsafe {
        let _: () = msg_send![asset, cancelLoading];
    }
}

fn fitted_dimensions(src_w: u32, src_h: u32, max_side: u32) -> Option<(u32, u32)> {
    if src_w == 0 || src_h == 0 || max_side == 0 {
        return None;
    }
    let cap = max_side.min(MAX_THUMBNAIL_SIDE);
    let longest = src_w.max(src_h);
    if longest <= cap {
        return Some((src_w, src_h));
    }
    let width = (u64::from(src_w) * u64::from(cap) / u64::from(longest)).max(1) as u32;
    let height = (u64::from(src_h) * u64::from(cap) / u64::from(longest)).max(1) as u32;
    Some((width, height))
}

fn checked_rgba_layout(width: u32, height: u32) -> Option<(usize, usize)> {
    let row_bytes = usize::try_from(width).ok()?.checked_mul(4)?;
    let byte_len = row_bytes.checked_mul(usize::try_from(height).ok()?)?;
    (byte_len > 0 && byte_len <= MAX_THUMBNAIL_BYTES).then_some((row_bytes, byte_len))
}

fn cg_image_to_thumbnail(image: &CGImage, max_side: u32) -> Option<Thumbnail> {
    let src_w = u32::try_from(CGImage::width(Some(image))).ok()?;
    let src_h = u32::try_from(CGImage::height(Some(image))).ok()?;
    let (width, height) = fitted_dimensions(src_w, src_h, max_side)?;
    let (row_bytes, byte_len) = checked_rgba_layout(width, height)?;
    let mut rgba = vec![0u8; byte_len];
    // SAFETY: This immutable Core Graphics color-space constant is available on macOS 13.
    let color_space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    {
        // SAFETY: `rgba` holds `height` rows of `row_bytes` and outlives this bitmap context.
        let context = unsafe {
            CGBitmapContextCreate(
                rgba.as_mut_ptr().cast(),
                width as usize,
                height as usize,
                8,
                row_bytes,
                Some(&color_space),
                CGImageByteOrderInfo::Order32Big.0 | CGImageAlphaInfo::PremultipliedLast.0,
            )
        }?;
        CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::High);
        let rect = CGRect::new(
            CGPoint::new(0.0, 0.0),
            CGSize::new(f64::from(width), f64::from(height)),
        );
        CGContext::draw_image(Some(&context), rect, Some(image));
    }
    // Core Graphics renders premultiplied RGBA; `Thumbnail` stores straight alpha.
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha != 0 && alpha != 255 {
            for channel in &mut pixel[..3] {
                *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    Some(Thumbnail {
        width,
        height,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use arke_core::fake::FakeFs;
    use arke_core::{Entry, EntryKind};
    use objc2::sel;
    use objc2_core_graphics::CGBitmapContextCreateImage;
    use objc2_foundation::NSURLBookmarkCreationOptions;

    use super::*;
    use crate::macos::media::{
        CloudUrlState, classify_alias_error, resolve_alias_target, resolve_guarded_path_with,
    };

    #[test]
    fn error_classifiers_separate_definitive_absence_from_transient_and_cancel() {
        for code in [-11828, -11829, -11832, -11833, -11838, -11864, -11871] {
            assert_eq!(
                classify_av_error(Some("AVFoundationErrorDomain"), code),
                Ok(())
            );
        }
        assert_eq!(classify_av_error(Some("NSCocoaErrorDomain"), 260), Ok(()));
        // Generic AVErrorDecodeFailed (-11821, e.g. wrapping kVTVideoDecoderMalfunctionErr -12911)
        // must remain retryable so transient VideoToolbox failures are never negative-cached.
        assert_eq!(
            classify_av_error(Some("AVFoundationErrorDomain"), -11821),
            Err(io::ErrorKind::Other)
        );
        assert_eq!(
            classify_av_error(Some("AVFoundationErrorDomain"), -11819),
            Err(io::ErrorKind::Other)
        );
        assert_eq!(
            classify_av_error(Some("AVFoundationErrorDomain"), -11839),
            Err(io::ErrorKind::Other)
        );
        assert_eq!(
            classify_av_error(Some("AVFoundationErrorDomain"), -11800),
            Err(io::ErrorKind::Other)
        );
        assert_eq!(
            classify_av_error(Some("AVFoundationErrorDomain"), -11878),
            Err(io::ErrorKind::Interrupted)
        );
        assert_eq!(
            classify_av_error(Some("AVFoundationErrorDomain"), -11801),
            Err(io::ErrorKind::OutOfMemory)
        );
        assert_eq!(
            classify_av_error(Some("NSCocoaErrorDomain"), 257),
            Err(io::ErrorKind::PermissionDenied)
        );
        assert_eq!(classify_av_error(None, 0), Err(io::ErrorKind::Other));

        assert_eq!(
            classify_alias_error("NSCocoaErrorDomain", 260).unwrap(),
            None
        );
        assert_eq!(
            classify_alias_error("NSOSStatusErrorDomain", -43).unwrap(),
            None
        );
        assert_eq!(
            classify_alias_error("NSOSStatusErrorDomain", -35).unwrap(),
            None
        );
        assert!(classify_alias_error("NSCocoaErrorDomain", 257).is_err());
        assert!(classify_alias_error("NSPOSIXErrorDomain", 5).is_err());
    }

    #[test]
    fn bounds_dimensions_and_overflow_guards() {
        assert_eq!(fitted_dimensions(0, 100, 128), None);
        assert_eq!(fitted_dimensions(100, 0, 128), None);
        assert_eq!(fitted_dimensions(100, 100, 0), None);
        assert_eq!(fitted_dimensions(123, 77, 256), Some((123, 77)));
        assert_eq!(fitted_dimensions(1920, 1080, 240), Some((240, 135)));
        assert_eq!(fitted_dimensions(90, 160, 80), Some((45, 80)));
        assert_eq!(fitted_dimensions(10_000, 5_000, 9_999), Some((4096, 2048)));
        assert_eq!(checked_rgba_layout(u32::MAX, 2), None);
        assert_eq!(checked_rgba_layout(4097, 4097), None);
        assert_eq!(checked_rgba_layout(123, 77), Some((492, 37_884)));
    }

    #[test]
    fn static_quadrant_cg_image_preserves_rgba_channels_orientation_and_straight_alpha() {
        // 2x2 premultiplied RGBA8 bitmap: row 0 = [Red, Green], row 1 = [Blue, semi-transparent orange].
        let mut src = [
            255u8, 0, 0, 255, 0, 255, 0, 255, // top row: red, green
            0, 0, 255, 255, 128, 64, 0,
            128, // bottom row: blue, premultiplied orange (alpha=128)
        ];
        // SAFETY: Immutable sRGB color-space constant is available on macOS 13.
        let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })).unwrap();
        // SAFETY: `src` holds 2 rows of 8 bytes and outlives the context.
        let ctx = unsafe {
            CGBitmapContextCreate(
                src.as_mut_ptr().cast(),
                2,
                2,
                8,
                8,
                Some(&space),
                CGImageByteOrderInfo::Order32Big.0 | CGImageAlphaInfo::PremultipliedLast.0,
            )
        }
        .unwrap();
        let image = CGBitmapContextCreateImage(Some(&ctx)).unwrap();
        drop(ctx);

        let thumb = cg_image_to_thumbnail(&image, 64).expect("thumbnail from CGImage");
        assert_eq!((thumb.width, thumb.height), (2, 2));
        assert_eq!(&thumb.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&thumb.rgba[4..8], &[0, 255, 0, 255]);
        assert_eq!(&thumb.rgba[8..12], &[0, 0, 255, 255]);
        assert_eq!(thumb.rgba[15], 128);
        assert!(thumb.rgba[12] >= 253 && (126..=129).contains(&thumb.rgba[13]));
    }

    #[test]
    fn guarded_alias_resolution_blocks_placeholder_nonlocal_and_propagates_errors() {
        const OFFLINE_DATALESS_ATTR: u32 = 0x1000;
        let temp = tempfile::tempdir().unwrap();
        let alias_file = temp.path().join("link.mov");
        let target_file = temp.path().join("target.mov");
        std::fs::write(&alias_file, b"alias").unwrap();
        std::fs::write(&target_file, b"video").unwrap();
        let alias_canon = std::fs::canonicalize(&alias_file).unwrap();
        let target_canon = std::fs::canonicalize(&target_file).unwrap();
        let parent = alias_canon.parent().unwrap();

        let make_fs = |target_attr: u32| {
            let fs = FakeFs::new();
            fs.insert_dir(
                parent,
                vec![
                    Entry::new("link.mov", EntryKind::File, 5, None, 0),
                    Entry::new("target.mov", EntryKind::File, 5, None, target_attr),
                ],
            );
            fs
        };

        // Final alias target is an unhydrated SF_DATALESS placeholder -> blocked (Ok(None)).
        let fs_placeholder = make_fs(OFFLINE_DATALESS_ATTR);
        assert_eq!(
            resolve_guarded_path_with(
                &alias_file,
                fs_placeholder.as_ref(),
                |_| Ok(true),
                |_| CloudUrlState::LocalOrDownloaded,
                |_| Ok(Some(target_canon.clone())),
            )
            .unwrap(),
            None
        );

        // Final alias target resides on a non-local volume -> blocked (Ok(None)).
        let fs_ok = make_fs(0);
        assert_eq!(
            resolve_guarded_path_with(
                &alias_file,
                fs_ok.as_ref(),
                |p| Ok(p != target_canon.as_path()),
                |_| CloudUrlState::LocalOrDownloaded,
                |_| Ok(Some(target_canon.clone())),
            )
            .unwrap(),
            None
        );

        // Alias resolution permission/transient error propagates as Err (never cached as None).
        assert!(
            resolve_guarded_path_with(
                &alias_file,
                fs_ok.as_ref(),
                |_| Ok(true),
                |_| CloudUrlState::LocalOrDownloaded,
                |_| Err(io::Error::from(io::ErrorKind::PermissionDenied).into()),
            )
            .is_err()
        );

        // Real Finder bookmark alias resolves to the canonical local target.
        let bookmark_alias = temp.path().join("real.alias");
        let target_url = NSURL::from_file_path(&target_file).unwrap();
        let alias_url = NSURL::from_file_path(&bookmark_alias).unwrap();
        let data = target_url
            .bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
                NSURLBookmarkCreationOptions::SuitableForBookmarkFile,
                None,
                None,
            )
            .unwrap();
        NSURL::writeBookmarkData_toURL_options_error(&data, &alias_url, 0).unwrap();
        let resolved = resolve_alias_target(&bookmark_alias).unwrap().unwrap();
        assert_eq!(std::fs::canonicalize(resolved).unwrap(), target_canon);
    }

    fn fixture_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/video")
            .join(name)
    }

    #[test]
    fn macos13_selector_and_policy_guards() {
        let gen_cls = AnyClass::get(c"AVAssetImageGenerator").expect("AVAssetImageGenerator class");
        // SAFETY: `instancesRespondToSelector:` is a standard NSObject class query.
        let has_macos13_sel: bool = unsafe {
            msg_send![
                gen_cls,
                instancesRespondToSelector: sel!(generateCGImageAsynchronouslyForTime:completionHandler:)
            ]
        };
        assert!(
            has_macos13_sel,
            "macOS 13 async image generator selector missing"
        );

        let landscape = fixture_path("bars-h264-960x540-60fps.mov");
        assert_eq!(video_thumbnail(&landscape, 0).unwrap(), None);

        let temp = tempfile::tempdir().unwrap();
        let empty = temp.path().join("empty.mov");
        std::fs::write(&empty, b"").unwrap();
        let text = temp.path().join("note.txt");
        std::fs::write(&text, b"not a video").unwrap();
        assert_eq!(video_thumbnail(&empty, 128).unwrap(), None);
        assert_eq!(video_thumbnail(&text, 128).unwrap(), None);
        assert_eq!(
            video_thumbnail(&temp.path().join("missing.mov"), 128).unwrap(),
            None
        );
        assert_eq!(
            video_thumbnail(Path::new("sftp://host/clip.mov"), 128).unwrap(),
            None
        );
    }

    #[test]
    fn native_h264_landscape_and_rotated_portrait_thumbnails() {
        let landscape = fixture_path("bars-h264-960x540-60fps.mov");
        let thumb = video_thumbnail(&landscape, 240)
            .expect("landscape decode ok")
            .expect("landscape frame");
        assert!(thumb.width > thumb.height && thumb.width <= 240 && thumb.height <= 240);
        assert_eq!(
            thumb.rgba.len(),
            (thumb.width as usize) * (thumb.height as usize) * 4
        );
        assert!(
            thumb
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[0] > 20 || px[1] > 20 || px[2] > 20)
        );

        let rotated = fixture_path("bars-h264-rotated.mov");
        let portrait = video_thumbnail(&rotated, 160)
            .expect("rotated decode ok")
            .expect("rotated frame");
        assert!(
            portrait.height > portrait.width && portrait.height <= 160,
            "expected preferredTransform portrait orientation, got {}x{}",
            portrait.width,
            portrait.height
        );
    }

    #[test]
    fn early_cancel_and_timeout_return_expected_errors() {
        let landscape = fixture_path("bars-h264-960x540-60fps.mov");
        let err = video_thumbnail_cancellable(&landscape, 160, &|| true).unwrap_err();
        assert!(matches!(err, PlatformError::Io(ref e) if e.kind() == io::ErrorKind::Interrupted));

        let expired = Instant::now()
            .checked_sub(Duration::from_millis(1))
            .unwrap_or_else(Instant::now);
        let err = video_thumbnail_bounded(&landscape, 160, expired, &|| false).unwrap_err();
        assert!(matches!(err, PlatformError::Io(ref e) if e.kind() == io::ErrorKind::TimedOut));

        // Flip cancellation on the second poll (prior to image generation).
        let calls = Arc::new(AtomicUsize::new(0));
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let calls_c = Arc::clone(&calls);
        let flag_c = Arc::clone(&cancel_flag);
        let res = video_thumbnail_bounded(
            &landscape,
            240,
            Instant::now() + Duration::from_secs(5),
            &move || {
                if calls_c.fetch_add(1, Ordering::SeqCst) >= 1 {
                    flag_c.store(true, Ordering::SeqCst);
                }
                flag_c.load(Ordering::SeqCst)
            },
        );
        assert!(
            matches!(res, Err(PlatformError::Io(ref e)) if e.kind() == io::ErrorKind::Interrupted)
        );
    }

    fn tracked_cg_image(releases: Arc<AtomicUsize>) -> CFRetained<CGImage> {
        use objc2_core_graphics::{CGBitmapInfo, CGColorRenderingIntent, CGDataProvider};
        use std::ffi::c_void;
        use std::ptr::NonNull;

        struct ProviderState {
            pixels: Box<[u8; 16]>,
            releases: Arc<AtomicUsize>,
        }

        unsafe extern "C-unwind" fn release_provider(
            info: *mut c_void,
            _data: NonNull<c_void>,
            _size: usize,
        ) {
            // SAFETY: `info` was created via `Box::into_raw` in `tracked_cg_image` and freed once.
            let state = unsafe { Box::from_raw(info.cast::<ProviderState>()) };
            state.releases.fetch_add(1, Ordering::SeqCst);
        }

        let state = Box::new(ProviderState {
            pixels: Box::new([255u8; 16]),
            releases,
        });
        let data_ptr = state.pixels.as_ptr().cast::<c_void>();
        let info_ptr = Box::into_raw(state).cast::<c_void>();
        // SAFETY: `data_ptr` lives in `ProviderState` until `release_provider` frees `info_ptr`.
        let provider =
            unsafe { CGDataProvider::with_data(info_ptr, data_ptr, 16, Some(release_provider)) }
                .expect("CGDataProvider");
        // SAFETY: Immutable sRGB color-space constant is available on macOS 13.
        let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })).unwrap();
        let bitmap_info = CGBitmapInfo(
            CGImageByteOrderInfo::Order32Big.0 | CGImageAlphaInfo::PremultipliedLast.0,
        );
        // SAFETY: 2x2 RGBA8 provider has 16 bytes matching width/height/bytes_per_row.
        unsafe {
            CGImage::new(
                2,
                2,
                8,
                32,
                8,
                Some(&space),
                bitmap_info,
                Some(&provider),
                std::ptr::null(),
                false,
                CGColorRenderingIntent::RenderingIntentDefault,
            )
        }
        .expect("CGImage")
    }

    #[test]
    fn late_image_completion_callback_releases_retained_cg_image_on_disconnect() {
        // 1. Disconnected receiver (late callback after cancel/timeout): retained image drops cleanly.
        let releases = Arc::new(AtomicUsize::new(0));
        let image = tracked_cg_image(Arc::clone(&releases));
        let (tx, rx) = flume::bounded(1);
        let completion = make_image_completion_block(tx);
        drop(rx);
        let raw_ptr = std::ptr::from_ref(&*image).cast_mut();
        completion.call((raw_ptr, CMTime::zero(), std::ptr::null_mut()));
        drop(completion);
        assert_eq!(releases.load(Ordering::SeqCst), 0);
        drop(image);
        assert_eq!(
            releases.load(Ordering::SeqCst),
            1,
            "late callback must not leak retained CGImage"
        );

        // 2. Live receiver: callback transfers independent retain outliving original image + block.
        let releases = Arc::new(AtomicUsize::new(0));
        let image = tracked_cg_image(Arc::clone(&releases));
        let (tx, rx) = flume::bounded(1);
        let completion = make_image_completion_block(tx);
        let raw_ptr = std::ptr::from_ref(&*image).cast_mut();
        completion.call((raw_ptr, CMTime::zero(), std::ptr::null_mut()));
        drop(completion);
        drop(image);
        assert_eq!(
            releases.load(Ordering::SeqCst),
            0,
            "receiver must keep CGImage alive after caller drops original"
        );
        let received = rx
            .recv()
            .unwrap()
            .unwrap()
            .expect("received SendableCgImage");
        drop(received);
        assert_eq!(releases.load(Ordering::SeqCst), 1);
    }
}
