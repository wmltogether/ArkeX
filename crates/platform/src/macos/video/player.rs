// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! AVFoundation playback confined to a video helper process. Frames stay in IOSurface-backed
//! CoreVideo storage; callers must keep each original buffer leased until consumer GPU completion.

use std::io;
use std::path::Path;
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_core_foundation::{CFRetained, CGSize};
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString, NSURL};

use super::super::media::{
    AVMediaTypeAudio, AVMediaTypeVideo, AVURLAssetReferenceRestrictionsKey, CMTime, key_loaded,
    load_keys_bounded, resolve_guarded_local_media_path,
};

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: *const std::ffi::c_void;
    fn CFRunLoopRunInMode(
        mode: *const std::ffi::c_void,
        seconds: f64,
        return_after_source: bool,
    ) -> i32;
}
#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    fn CACurrentMediaTime() -> f64;
}

/// Pumps AVFoundation's helper-thread run loop without creating an application or a window.
pub fn poll_run_loop() {
    autoreleasepool(|_| {
        // SAFETY: CoreFoundation exports this immutable default run-loop mode.
        let mode = unsafe { kCFRunLoopDefaultMode };
        // SAFETY: The valid mode is used only on the calling helper thread, with a bounded wait.
        unsafe { CFRunLoopRunInMode(mode, 0.000_1, true) };
    });
}

fn error(message: &'static str) -> io::Error {
    io::Error::other(message)
}

/// Dimensions and timing negotiated from actual decoded output, rather than container claims.
#[derive(Clone, Copy, Debug)]
pub struct Opened {
    /// Oriented and scaled output width (zero for audio).
    pub width: u32,
    /// Oriented and scaled output height (zero for audio).
    pub height: u32,
    /// Finite duration in seconds, when known.
    pub duration: Option<f64>,
    /// Whether the asset contains an audio track.
    pub has_audio: bool,
}

/// One paused-or-playing AVPlayer, used and dropped on its owning helper thread.
pub struct Player {
    engine: Retained<AnyObject>,
    item: Retained<AnyObject>,
    output: Option<Retained<AnyObject>>,
    seeking: Arc<AtomicU8>,
    first_frame: Option<CFRetained<CVPixelBuffer>>,
    info: Opened,
}

impl Player {
    /// Opens a freshly verified local, downloaded, self-contained asset. This may block up to
    /// ten seconds and must run on the helper process main thread. The player primes while muted and returns paused.
    pub fn open(path: &Path, max_width: u32, max_height: u32) -> io::Result<Self> {
        if objc2::MainThreadMarker::new().is_none() {
            return Err(error("AVPlayer must run on the helper main thread"));
        }
        autoreleasepool(|_| Self::open_inner(path, max_width, max_height))
    }

    fn open_inner(path: &Path, max_width: u32, max_height: u32) -> io::Result<Self> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let path = resolve_guarded_local_media_path(path)
            .map_err(io::Error::other)?
            .ok_or_else(|| error("media is not a downloaded local file"))?;
        let url = NSURL::from_file_path(&path).ok_or_else(|| error("invalid media URL"))?;
        let asset_class =
            AnyClass::get(c"AVURLAsset").ok_or_else(|| error("AVFoundation unavailable"))?;
        // SAFETY: AVFoundation exports this immutable asset option key.
        let restriction_key = unsafe { AVURLAssetReferenceRestrictionsKey };
        let forbid = NSNumber::new_usize(0xffff);
        let options =
            NSDictionary::<NSString, AnyObject>::from_slices(&[restriction_key], &[&*forbid]);
        // SAFETY: AVURLAsset accepts a file URL and a reference-restriction dictionary.
        let asset: Retained<AnyObject> =
            unsafe { msg_send![asset_class, URLAssetWithURL: &*url, options: &*options] };
        let tracks_key = NSString::from_str("tracks");
        let duration_key = NSString::from_str("duration");
        let playable_key = NSString::from_str("playable");
        let keys = NSArray::from_slice(&[&*tracks_key, &*duration_key, &*playable_key]);
        load_keys_bounded(&asset, &asset, &keys, deadline).map_err(io::Error::other)?;
        if !key_loaded(&asset, &tracks_key) || !key_loaded(&asset, &playable_key) {
            return Err(error("media tracks unavailable"));
        }
        // SAFETY: Asset playable was loaded before reading it.
        let playable: bool = unsafe { msg_send![&*asset, isPlayable] };
        if !playable {
            return Err(error("media is not playable"));
        }
        // SAFETY: AVFoundation exports the immutable video media type.
        let video_type = unsafe { AVMediaTypeVideo };
        // SAFETY: Loaded AVAsset tracks are queried by their declared media type.
        let video: Retained<NSArray<AnyObject>> =
            unsafe { msg_send![&*asset, tracksWithMediaType: video_type] };
        // SAFETY: AVFoundation exports the immutable audio media type.
        let audio_type = unsafe { AVMediaTypeAudio };
        // SAFETY: Loaded AVAsset tracks are queried by their declared media type.
        let audio: Retained<NSArray<AnyObject>> =
            unsafe { msg_send![&*asset, tracksWithMediaType: audio_type] };
        let duration = if key_loaded(&asset, &duration_key) {
            // SAFETY: The asset duration key was loaded.
            let time: CMTime = unsafe { msg_send![&*asset, duration] };
            time.seconds().filter(|v| v.is_finite() && *v > 0.)
        } else {
            None
        };
        let item_class =
            AnyClass::get(c"AVPlayerItem").ok_or_else(|| error("AVPlayerItem unavailable"))?;
        // SAFETY: Creates a player item retaining the validated local asset.
        let item: Retained<AnyObject> =
            unsafe { msg_send![item_class, playerItemWithAsset: &*asset] };
        let output = if video.is_empty() {
            None
        } else {
            Some(video_output(
                &asset, &item, max_width, max_height, deadline,
            )?)
        };
        let class = AnyClass::get(c"AVPlayer").ok_or_else(|| error("AVPlayer unavailable"))?;
        // SAFETY: Creates an AVPlayer retaining the configured item.
        let player: Retained<AnyObject> = unsafe { msg_send![class, playerWithPlayerItem: &*item] };
        // SAFETY: Start muted until the parent sends the persisted playback sound settings.
        unsafe {
            let _: () = msg_send![&*player, setMuted: true];
        }
        let mut result = Self {
            engine: player,
            item,
            output,
            seeking: Arc::default(),
            first_frame: None,
            info: Opened {
                width: 0,
                height: 0,
                duration,
                has_audio: !audio.is_empty(),
            },
        };
        result.prepare_first_frame(deadline)?;
        Ok(result)
    }

    fn prepare_first_frame(&mut self, deadline: Instant) -> io::Result<()> {
        // Prime video output while muted; AVPlayer does not advance the output host clock until its first play.
        if self.output.is_some() {
            // SAFETY: The muted helper player is primed only until its first decoded frame.
            unsafe {
                let _: () = msg_send![&*self.engine, play];
            }
        }
        loop {
            poll_run_loop();
            self.check_error()?;
            // SAFETY: AVPlayerItem status is thread-safe to read on its owning helper thread.
            let status: isize = unsafe { msg_send![&*self.item, status] };
            if status == 1 {
                if self.output.is_none() {
                    break;
                }
                if let Some(frame) = self.copy_frame() {
                    self.info.width =
                        u32::try_from(CVPixelBufferGetWidth(&frame)).unwrap_or(u32::MAX);
                    self.info.height =
                        u32::try_from(CVPixelBufferGetHeight(&frame)).unwrap_or(u32::MAX);
                    if self.info.width > 4096 || self.info.height > 4096 {
                        return Err(error("decoded frame exceeds output limit"));
                    }
                    self.first_frame = Some(frame);
                    break;
                }
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other(format!(
                    "video opening timed out (status {status}, playing {})",
                    self.playing()
                )));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        self.pause();
        self.set_muted(false);
        Ok(())
    }

    /// Negotiated output properties.
    #[must_use]
    pub const fn info(&self) -> Opened {
        self.info
    }

    /// Returns a new immutable system-owned frame; performs no CPU pixel access or upload.
    pub fn frame(&mut self) -> Option<CFRetained<CVPixelBuffer>> {
        autoreleasepool(|_| self.first_frame.take().or_else(|| self.copy_frame()))
    }

    fn copy_frame(&self) -> Option<CFRetained<CVPixelBuffer>> {
        if self.seeking.load(Ordering::Acquire) != 0 {
            return None;
        }
        let output = self.output.as_ref()?;
        // SAFETY: QuartzCore returns monotonic host time in seconds.
        let now = unsafe { CACurrentMediaTime() };
        // SAFETY: Maps host time to this output's item timeline.
        let time: CMTime = unsafe { msg_send![&**output, itemTimeForHostTime: now] };
        // SAFETY: Queries frame availability for that same item timeline.
        let available: bool = unsafe { msg_send![&**output, hasNewPixelBufferForItemTime: time] };
        if !available {
            return None;
        }
        // SAFETY: The copy selector transfers one retained CoreVideo buffer; display time is optional.
        let buffer: *mut CVPixelBuffer = unsafe {
            msg_send![&**output, copyPixelBufferForItemTime: time, itemTimeForDisplay: ptr::null_mut::<CMTime>()]
        };
        // SAFETY: A non-null result follows the selector's documented retained ownership contract.
        NonNull::new(buffer).map(|p| unsafe { CFRetained::from_raw(p) })
    }

    /// Starts or resumes native audio/video playback.
    pub fn play(&mut self) {
        if self
            .info
            .duration
            .is_some_and(|end| self.position() >= end - 0.02)
        {
            self.seek(0.);
        }
        // SAFETY: The retained AVPlayer accepts play on its owning helper thread.
        unsafe {
            let _: () = msg_send![&*self.engine, play];
        }
    }
    /// Pauses without discarding the current consumer frame.
    pub fn pause(&self) {
        // SAFETY: The retained AVPlayer accepts pause on its owning helper thread.
        unsafe {
            let _: () = msg_send![&*self.engine, pause];
        }
    }
    /// Seeks with generation-isolated completion state, suppressing output until the latest seek finishes.
    pub fn seek(&mut self, seconds: f64) {
        if !seconds.is_finite() {
            return;
        }
        self.first_frame = None;
        self.seeking = Arc::new(AtomicU8::new(1));
        let seeking = Arc::clone(&self.seeking);
        let completion = RcBlock::new(move |finished: Bool| {
            seeking.store(if finished.as_bool() { 0 } else { 2 }, Ordering::Release);
        });
        let time = CMTime {
            value: (seconds.max(0.).min(self.info.duration.unwrap_or(f64::MAX)) * 600.) as i64,
            timescale: 600,
            flags: 1,
            epoch: 0,
        };
        // SAFETY: AVPlayer copies this completion; a new Arc for each seek prevents stale completions clearing the latest gate.
        unsafe {
            let _: () = msg_send![&*self.engine, seekToTime: time, toleranceBefore: CMTime::zero(), toleranceAfter: CMTime::zero(), completionHandler: &*completion];
        }
    }
    /// Sets a finite normalized volume without changing system sound settings.
    pub fn set_volume(&self, level: f64) {
        if !level.is_finite() {
            return;
        }
        // SAFETY: AVPlayer volume is a float in the normalized range.
        unsafe {
            let _: () = msg_send![&*self.engine, setVolume: level.clamp(0., 1.) as f32];
        }
    }
    /// Sets the player's own mute state.
    pub fn set_muted(&self, muted: bool) {
        // SAFETY: This changes only the retained player's mute state.
        unsafe {
            let _: () = msg_send![&*self.engine, setMuted: muted];
        }
    }
    /// Returns timeline position in seconds.
    #[must_use]
    pub fn position(&self) -> f64 {
        // SAFETY: AVPlayer returns a value-type CMTime for its current item.
        let time: CMTime = unsafe { msg_send![&*self.engine, currentTime] };
        time.seconds().unwrap_or(0.)
    }
    /// Whether the player currently advances its timeline.
    #[must_use]
    pub fn playing(&self) -> bool {
        // SAFETY: AVPlayer rate is a float, read on its owning helper thread.
        let rate: f32 = unsafe { msg_send![&*self.engine, rate] };
        rate > 0.
    }
    /// Reports decoder failures without exposing file names or NSError userInfo.
    pub fn check_error(&self) -> io::Result<()> {
        if self.seeking.load(Ordering::Acquire) == 2 {
            return Err(error("native media seek failed"));
        }
        // SAFETY: AVPlayerItem status is an integer enum property.
        let status: isize = unsafe { msg_send![&*self.item, status] };
        if status == 2 {
            Err(error("native media decoder failed"))
        } else {
            Ok(())
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.pause();
    }
}

struct SendComposition(Option<Retained<AnyObject>>);
// SAFETY: The native completion transfers sole ownership of a prepared composition, used on the receiving thread only.
unsafe impl Send for SendComposition {}

fn video_output(
    asset: &AnyObject,
    item: &AnyObject,
    max_width: u32,
    max_height: u32,
    deadline: Instant,
) -> io::Result<Retained<AnyObject>> {
    // The system compositor applies track transforms and bounds its GPU output. BGRA
    // avoids interpreting limited-range YCbCr or HDR with GPUI's legacy 601 shader.
    let class = AnyClass::get(c"AVMutableVideoComposition")
        .ok_or_else(|| error("video compositor unavailable"))?;
    let (tx, rx) = flume::bounded(1);
    let completion = RcBlock::new(move |composition: *mut AnyObject, _error: *mut NSError| {
        // SAFETY: The completion's nullable composition is live during this callback.
        let retained = unsafe { Retained::retain(composition) };
        let _ = tx.try_send(SendComposition(retained));
    });
    // SAFETY: This macOS 13 factory copies the completion and asynchronously prepares asset transforms.
    unsafe {
        let _: () = msg_send![class, videoCompositionWithPropertiesOfAsset: asset, completionHandler: &*completion];
    }
    let composition = rx
        .recv_deadline(deadline)
        .map_err(io::Error::other)?
        .0
        .ok_or_else(|| error("video composition failed"))?;
    // SAFETY: The factory returns a configured mutable video composition.
    let size: CGSize = unsafe { msg_send![&*composition, renderSize] };
    if !size.width.is_finite() || !size.height.is_finite() || size.width < 1. || size.height < 1. {
        return Err(error("invalid video dimensions"));
    }
    let scale = (f64::from(max_width.clamp(1, 4096)) / size.width)
        .min(f64::from(max_height.clamp(1, 4096)) / size.height)
        .min(1.);
    // SAFETY: A finite positive render scale limits compositor output without changing track transforms.
    unsafe {
        let _: () = msg_send![&*composition, setRenderScale: scale as f32];
    }
    // SAFETY: The mutable composition accepts these documented CoreVideo/sRGB color strings.
    unsafe {
        let _: () =
            msg_send![&*composition, setColorPrimaries: &*NSString::from_str("ITU_R_709_2")];
    }
    // SAFETY: Request SDR transfer from the native compositor, including HDR source conversion.
    unsafe {
        let _: () =
            msg_send![&*composition, setColorTransferFunction: &*NSString::from_str("sRGB")];
    }
    // SAFETY: AVPlayerItem retains the configured composition.
    unsafe {
        let _: () = msg_send![item, setVideoComposition: &*composition];
    }
    let format = NSNumber::new_u32(u32::from_be_bytes(*b"BGRA"));
    let yes = NSNumber::new_bool(true);
    let empty = NSDictionary::<NSString, AnyObject>::new();
    let keys = [
        NSString::from_str("PixelFormatType"),
        NSString::from_str("IOSurfaceProperties"),
        NSString::from_str("MetalCompatibility"),
    ];
    let attributes = NSDictionary::<NSString, AnyObject>::from_slices(
        &[&*keys[0], &*keys[1], &*keys[2]],
        &[&*format, &*empty, &*yes],
    );
    let class = AnyClass::get(c"AVPlayerItemVideoOutput")
        .ok_or_else(|| error("video output unavailable"))?;
    // SAFETY: AVPlayerItemVideoOutput allocation returns an owned uninitialized instance.
    let allocated: Allocated<AnyObject> = unsafe { msg_send![class, alloc] };
    // SAFETY: Initializes the allocated output with valid CoreVideo attributes.
    let output: Retained<AnyObject> =
        unsafe { msg_send![allocated, initWithPixelBufferAttributes: &*attributes] };
    // SAFETY: Suppress a second video presentation path; audio is still played by AVPlayer.
    unsafe {
        let _: () = msg_send![&*output, setSuppressesPlayerRendering: true];
    }
    // SAFETY: The item retains its compatible video output.
    unsafe {
        let _: () = msg_send![item, addOutput: &*output];
    }
    Ok(output)
}
