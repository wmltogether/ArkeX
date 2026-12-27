// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Native macOS video and audio metadata via AVFoundation (`AVURLAsset`) with a bounded,
//! process-isolated AudioToolbox (`/usr/bin/afinfo`) fallback for audio files.
//!
//! Runs on background threads only, revalidates fresh semantic filesystem metadata through
//! [`arke_core::RealFs`] (which maps Darwin `SF_DATALESS` to `Entry::is_cloud_placeholder`) before
//! any content access, asynchronously loads both asset and track keys under one overall deadline,
//! and distinguishes transient timeout/I/O errors from definitive `Ok(None)`.

use std::io;
use std::os::fd::AsRawFd as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use arke_core::EntryKind;
use arke_core::fs::{Fs, RealFs};
use arke_core::media_info::MediaDetails;
use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{Encode, Encoding, RefEncode, msg_send};
use objc2_core_foundation::{CGAffineTransform, CGSize};
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSNumber, NSString, NSURL, NSURLBookmarkResolutionOptions,
    NSURLUbiquitousItemDownloadingStatusKey, NSURLUbiquitousItemDownloadingStatusNotDownloaded,
};

use crate::error::PlatformError;

mod thumbnail;

pub use thumbnail::{video_thumbnail, video_thumbnail_cancellable};

/// Overall wall-clock budget covering AVFoundation asset/track key loading and any audio fallback.
const MEDIA_LOAD_TIMEOUT: Duration = Duration::from_secs(5);

/// Cap on bytes read from the fallback audio probe subprocess.
const AFINFO_MAX_BYTES: usize = 64 * 1024;

/// `AVKeyValueStatusLoaded` / `Failed` / `Cancelled` from `AVAsynchronousKeyValueLoading.h`.
const AV_KEY_VALUE_STATUS_LOADED: isize = 2;
const AV_KEY_VALUE_STATUS_FAILED: isize = 3;
const AV_KEY_VALUE_STATUS_CANCELLED: isize = 4;

/// Poll interval for cancellable AVFoundation async waits.
const KEY_CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(10);

const K_CM_TIME_FLAGS_VALID: u32 = 1 << 0;
const K_CM_TIME_FLAGS_POSITIVE_INFINITY: u32 = 1 << 2;
const K_CM_TIME_FLAGS_NEGATIVE_INFINITY: u32 = 1 << 3;
const K_CM_TIME_FLAGS_INDEFINITE: u32 = 1 << 4;
const K_CM_TIME_IMPLIED_MASK: u32 = K_CM_TIME_FLAGS_POSITIVE_INFINITY
    | K_CM_TIME_FLAGS_NEGATIVE_INFINITY
    | K_CM_TIME_FLAGS_INDEFINITE;

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    pub(super) static AVMediaTypeVideo: &'static NSString;
    pub(super) static AVMediaTypeAudio: &'static NSString;
    pub(super) static AVURLAssetPreferPreciseDurationAndTimingKey: &'static NSString;
    pub(super) static AVURLAssetReferenceRestrictionsKey: &'static NSString;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {}

/// `CMTime` from `<CoreMedia/CMTime.h>`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CMTime {
    pub(super) value: i64,
    pub(super) timescale: i32,
    pub(super) flags: u32,
    pub(super) epoch: i64,
}

// SAFETY: `CMTime` matches CoreMedia's C struct layout `{ CMTimeValue; CMTimeScale; CMTimeFlags; CMTimeEpoch; }`.
unsafe impl Encode for CMTime {
    const ENCODING: Encoding = Encoding::Struct(
        "?",
        &[i64::ENCODING, i32::ENCODING, u32::ENCODING, i64::ENCODING],
    );
}

// SAFETY: Pointer encoding for `CMTime` matches `Encode`.
unsafe impl RefEncode for CMTime {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Self::ENCODING);
}

impl CMTime {
    pub(super) const fn zero() -> Self {
        Self {
            value: 0,
            timescale: 600,
            flags: K_CM_TIME_FLAGS_VALID,
            epoch: 0,
        }
    }

    const fn is_numeric(self) -> bool {
        (self.flags & (K_CM_TIME_FLAGS_VALID | K_CM_TIME_IMPLIED_MASK)) == K_CM_TIME_FLAGS_VALID
            && self.timescale > 0
    }

    fn duration_100ns(self) -> u64 {
        if !self.is_numeric() || self.value <= 0 {
            return 0;
        }
        let ticks = (self.value as u128).saturating_mul(10_000_000) / (self.timescale as u128);
        u64::try_from(ticks).unwrap_or(u64::MAX)
    }

    pub(super) fn seconds(self) -> Option<f64> {
        if !self.is_numeric() || self.value < 0 {
            return None;
        }
        Some(self.value as f64 / f64::from(self.timescale))
    }
}

/// Outcome of the secondary URL-level ubiquitous-status check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloudUrlState {
    /// Local file or downloaded ubiquitous item; safe to inspect.
    LocalOrDownloaded,
    /// Evicted/unhydrated cloud placeholder; must never be opened.
    Placeholder,
    /// Status check failed; fail closed without opening file content.
    Unknown,
}

/// Reads native video/audio metadata (display dimensions, duration, bitrate and frame rate) for a
/// local, non-placeholder file. Returns `Ok(None)` when the item is definitively non-media,
/// missing, remote, or an unhydrated cloud placeholder, and `Err` on transient timeouts or I/O
/// failures so callers do not cache transient errors as permanent absence.
/// Call on a background thread.
pub fn media_details(path: &Path) -> Result<Option<MediaDetails>, PlatformError> {
    let deadline = Instant::now() + MEDIA_LOAD_TIMEOUT;
    media_details_with(
        path,
        &RealFs,
        |resolved| super::volumes::volume_info(resolved).map(|info| info.local),
        check_cloud_url_state,
        |resolved| probe_with_fallback(resolved, deadline),
    )
}

fn is_safe_local_path(path: &Path) -> bool {
    path.is_absolute()
        && !arke_core::site::off_disk(path)
        && !path.as_os_str().as_encoded_bytes().contains(&0)
        && !path.components().any(|part| part == Component::ParentDir)
}

fn validate_local_file(
    resolved: &Path,
    fs: &dyn Fs,
    is_local_volume: impl FnOnce(&Path) -> io::Result<bool>,
    check_cloud_url: impl FnOnce(&Path) -> CloudUrlState,
) -> Result<bool, PlatformError> {
    // Revalidate fresh semantic metadata through the owning filesystem adapter (`SF_DATALESS` ->
    // `Entry::is_cloud_placeholder`) so items evicted since directory listing are never hydrated.
    let entry = match fs.stat(resolved) {
        Ok(entry) => entry,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    if entry.kind != EntryKind::File || entry.size == 0 || entry.is_cloud_placeholder() {
        return Ok(false);
    }
    // Fail closed if volume locality cannot be verified or the mount is non-local.
    if !is_local_volume(resolved)? {
        return Ok(false);
    }
    match check_cloud_url(resolved) {
        CloudUrlState::LocalOrDownloaded => Ok(true),
        CloudUrlState::Placeholder => Ok(false),
        CloudUrlState::Unknown => {
            Err(io::Error::other("cloud placeholder status could not be verified").into())
        }
    }
}

fn classify_alias_error(domain: &str, code: isize) -> Result<Option<PathBuf>, PlatformError> {
    // Missing, corrupt, invalid, unsupported-scheme, or unmounted-volume alias targets are
    // definitive non-openable results; permission or transient I/O errors must propagate.
    const COCOA_DEFINITIVE: &[isize] = &[4, 258, 259, 260, 262];
    const OSSTATUS_DEFINITIVE: &[isize] = &[-43, -35];
    match domain {
        "NSCocoaErrorDomain" if COCOA_DEFINITIVE.contains(&code) => Ok(None),
        "NSCocoaErrorDomain" if code == 257 => {
            Err(io::Error::from(io::ErrorKind::PermissionDenied).into())
        }
        "NSOSStatusErrorDomain" if OSSTATUS_DEFINITIVE.contains(&code) => Ok(None),
        _ => Err(io::Error::other(format!("alias resolution failed ({domain}:{code})")).into()),
    }
}

fn resolve_alias_target(path: &Path) -> Result<Option<PathBuf>, PlatformError> {
    autoreleasepool(|_| {
        let Some(url) = NSURL::from_file_path(path) else {
            return Ok(None);
        };
        let resolved = match NSURL::URLByResolvingAliasFileAtURL_options_error(
            &url,
            NSURLBookmarkResolutionOptions::WithoutUI
                | NSURLBookmarkResolutionOptions::WithoutMounting,
        ) {
            Ok(url) => url,
            Err(err) => return classify_alias_error(&err.domain().to_string(), err.code()),
        };
        Ok(super::local_file_url_path(
            &resolved,
            4 * libc::PATH_MAX as usize,
        ))
    })
}

/// Validates `path`, resolves any Finder alias without UI or mounting, and revalidates the final
/// canonical target's regular-file, volume-locality and non-placeholder status.
fn resolve_guarded_path_with(
    path: &Path,
    fs: &dyn Fs,
    mut is_local_volume: impl FnMut(&Path) -> io::Result<bool>,
    mut check_cloud_url: impl FnMut(&Path) -> CloudUrlState,
    resolve_alias: impl FnOnce(&Path) -> Result<Option<PathBuf>, PlatformError>,
) -> Result<Option<PathBuf>, PlatformError> {
    if !is_safe_local_path(path) {
        return Ok(None);
    }
    let resolved = match std::fs::canonicalize(path) {
        Ok(resolved) => resolved,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if !validate_local_file(&resolved, fs, &mut is_local_volume, &mut check_cloud_url)? {
        return Ok(None);
    }
    let Some(alias_target) = resolve_alias(&resolved)? else {
        return Ok(None);
    };
    if alias_target == resolved {
        return Ok(Some(resolved));
    }
    if !is_safe_local_path(&alias_target) {
        return Ok(None);
    }
    let final_target = match std::fs::canonicalize(&alias_target) {
        Ok(target) => target,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if !validate_local_file(
        &final_target,
        fs,
        &mut is_local_volume,
        &mut check_cloud_url,
    )? {
        return Ok(None);
    }
    Ok(Some(final_target))
}

pub(super) fn resolve_guarded_local_media_path(
    path: &Path,
) -> Result<Option<PathBuf>, PlatformError> {
    resolve_guarded_path_with(
        path,
        &RealFs,
        |resolved| super::volumes::volume_info(resolved).map(|info| info.local),
        check_cloud_url_state,
        resolve_alias_target,
    )
}

/// Core guarded media pipeline, injectable for deterministic non-hydration and timeout tests.
fn media_details_with(
    path: &Path,
    fs: &dyn Fs,
    is_local_volume: impl FnOnce(&Path) -> io::Result<bool>,
    check_cloud_url: impl FnOnce(&Path) -> CloudUrlState,
    parse: impl FnOnce(&Path) -> Result<Option<MediaDetails>, PlatformError>,
) -> Result<Option<MediaDetails>, PlatformError> {
    if !is_safe_local_path(path) {
        return Ok(None);
    }
    let resolved = match std::fs::canonicalize(path) {
        Ok(resolved) => resolved,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if !validate_local_file(&resolved, fs, is_local_volume, check_cloud_url)? {
        return Ok(None);
    }
    parse(&resolved)
}

fn check_cloud_url_state(path: &Path) -> CloudUrlState {
    autoreleasepool(|_| {
        let Some(url) = NSURL::from_file_path(path) else {
            return CloudUrlState::Unknown;
        };
        // SAFETY: Foundation defines this immutable resource key constant.
        let key = unsafe { NSURLUbiquitousItemDownloadingStatusKey };
        let keys = NSArray::from_slice(&[key]);
        let Ok(values) = url.resourceValuesForKeys_error(&keys) else {
            return CloudUrlState::Unknown;
        };
        let Some(status) = values.objectForKey(key) else {
            // Non-ubiquitous local files omit this key while succeeding with an empty dictionary.
            return CloudUrlState::LocalOrDownloaded;
        };
        let Ok(status) = status.downcast::<NSString>() else {
            return CloudUrlState::Unknown;
        };
        // SAFETY: Foundation defines this immutable downloading-status constant.
        let not_downloaded = unsafe { NSURLUbiquitousItemDownloadingStatusNotDownloaded };
        if *status == *not_downloaded {
            CloudUrlState::Placeholder
        } else {
            CloudUrlState::LocalOrDownloaded
        }
    })
}

fn probe_with_fallback(
    resolved: &Path,
    deadline: Instant,
) -> Result<Option<MediaDetails>, PlatformError> {
    run_with_fallback(
        || probe_asset(resolved, deadline),
        || probe_audio_subprocess(resolved, deadline),
    )
}

/// Runs `primary` first; falls back to `fallback` only on definitive `Ok(None)`, never after a
/// transient error such as timeout.
fn run_with_fallback(
    primary: impl FnOnce() -> Result<Option<MediaDetails>, PlatformError>,
    fallback: impl FnOnce() -> Result<Option<MediaDetails>, PlatformError>,
) -> Result<Option<MediaDetails>, PlatformError> {
    match primary()? {
        Some(details) => Ok(Some(details)),
        None => fallback(),
    }
}

fn remaining_budget(deadline: Instant) -> Result<Duration, PlatformError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut).into())
}

pub(super) fn load_keys_bounded(
    target: &AnyObject,
    asset_for_cancel: &AnyObject,
    keys: &NSArray<NSString>,
    deadline: Instant,
) -> Result<(), PlatformError> {
    load_keys_cancellable(target, asset_for_cancel, keys, deadline, &|| false)
}

fn load_keys_cancellable(
    target: &AnyObject,
    asset_for_cancel: &AnyObject,
    keys: &NSArray<NSString>,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), PlatformError> {
    if cancelled() {
        return Err(io::Error::from(io::ErrorKind::Interrupted).into());
    }
    let _ = remaining_budget(deadline)?;
    let (tx, rx) = flume::bounded::<()>(1);
    let completion = RcBlock::new(move || {
        let _ = tx.try_send(());
    });
    // SAFETY: `target` conforms to `AVAsynchronousKeyValueLoading` (`AVAsset` / `AVAssetTrack`),
    // `keys` is an `NSArray<NSString>`, and AVFoundation copies `completion`.
    unsafe {
        let _: () = msg_send![
            target,
            loadValuesAsynchronouslyForKeys: keys,
            completionHandler: &*completion
        ];
    }
    drop(completion);

    loop {
        if cancelled() {
            cancel_asset_loading(asset_for_cancel);
            return Err(io::Error::from(io::ErrorKind::Interrupted).into());
        }
        let Ok(budget) = remaining_budget(deadline) else {
            cancel_asset_loading(asset_for_cancel);
            return Err(io::Error::from(io::ErrorKind::TimedOut).into());
        };
        match rx.recv_timeout(budget.min(KEY_CANCEL_POLL_INTERVAL)) {
            Ok(()) => return Ok(()),
            Err(flume::RecvTimeoutError::Timeout) => {}
            Err(flume::RecvTimeoutError::Disconnected) => {
                return Err(io::Error::from(io::ErrorKind::BrokenPipe).into());
            }
        }
    }
}

fn cancel_asset_loading(asset_for_cancel: &AnyObject) {
    // SAFETY: `cancelLoading` on the parent `AVAsset` cancels pending asset and track loads.
    unsafe {
        let _: () = msg_send![asset_for_cancel, cancelLoading];
    }
}

fn probe_asset(path: &Path, deadline: Instant) -> Result<Option<MediaDetails>, PlatformError> {
    autoreleasepool(|_| {
        let Some(url) = NSURL::from_file_path(path) else {
            return Ok(None);
        };
        let Some(cls) = AnyClass::get(c"AVURLAsset") else {
            return Ok(None);
        };
        // SAFETY: AVFoundation defines this immutable options key constant.
        let precise_key = unsafe { AVURLAssetPreferPreciseDurationAndTimingKey };
        let precise_false = NSNumber::new_bool(false);
        let options =
            NSDictionary::<NSString, AnyObject>::from_slices(&[precise_key], &[&*precise_false]);
        // SAFETY: `URLAssetWithURL:options:` accepts a valid file NSURL and options dictionary.
        let asset: Option<Retained<AnyObject>> =
            unsafe { msg_send![cls, URLAssetWithURL: &*url, options: &*options] };
        let Some(asset) = asset else {
            return Ok(None);
        };

        let k_duration = NSString::from_str("duration");
        let k_tracks = NSString::from_str("tracks");
        let asset_keys = NSArray::from_slice(&[&*k_duration, &*k_tracks]);
        load_keys_bounded(&asset, &asset, &asset_keys, deadline)?;

        let duration_100ns = if key_loaded(&asset, &k_duration) {
            // SAFETY: `"duration"` loaded with status `AVKeyValueStatusLoaded`.
            let duration: CMTime = unsafe { msg_send![&*asset, duration] };
            duration.duration_100ns()
        } else {
            0
        };

        if !key_loaded(&asset, &k_tracks) {
            let details = MediaDetails::from_raw(0, 0, duration_100ns, 0, 0);
            return Ok((!details.is_empty()).then_some(details));
        }

        // SAFETY: AVFoundation defines these immutable media type constants.
        let video_type = unsafe { AVMediaTypeVideo };
        // SAFETY: AVFoundation defines these immutable media type constants.
        let audio_type = unsafe { AVMediaTypeAudio };

        // SAFETY: `"tracks"` is loaded; `tracksWithMediaType:` returns an `NSArray<AVAssetTrack>`.
        let video_tracks: Retained<NSArray<AnyObject>> =
            unsafe { msg_send![&*asset, tracksWithMediaType: video_type] };
        // SAFETY: `"tracks"` is loaded; `tracksWithMediaType:` returns an `NSArray<AVAssetTrack>`.
        let audio_tracks: Retained<NSArray<AnyObject>> =
            unsafe { msg_send![&*asset, tracksWithMediaType: audio_type] };

        let mut width = 0u32;
        let mut height = 0u32;
        let mut frame_rate = 0u32;
        let mut video_bitrate = 0.0_f64;

        let k_data_rate = NSString::from_str("estimatedDataRate");
        if let Some(track) = video_tracks.firstObject() {
            (width, height, frame_rate, video_bitrate) =
                read_video_track_details(&track, &asset, &k_data_rate, deadline)?;
        }

        let mut audio_bitrate = 0.0_f64;
        let audio_keys = NSArray::from_slice(&[&*k_data_rate]);
        for track in &audio_tracks {
            load_keys_bounded(&track, &asset, &audio_keys, deadline)?;
            if key_loaded(&track, &k_data_rate) {
                // SAFETY: `"estimatedDataRate"` is loaded on this `AVAssetTrack`.
                let rate: f32 = unsafe { msg_send![&*track, estimatedDataRate] };
                if rate.is_finite() && rate > 0.0 {
                    audio_bitrate += f64::from(rate);
                }
            }
        }

        let total_bitrate = if video_tracks.is_empty() {
            audio_bitrate
        } else {
            video_bitrate + audio_bitrate
        };
        let bitrate = positive_u32(total_bitrate);

        let details = MediaDetails::from_raw(width, height, duration_100ns, bitrate, frame_rate);
        Ok((!details.is_empty()).then_some(details))
    })
}

fn read_video_track_details(
    track: &AnyObject,
    asset: &AnyObject,
    k_data_rate: &NSString,
    deadline: Instant,
) -> Result<(u32, u32, u32, f64), PlatformError> {
    let k_natural_size = NSString::from_str("naturalSize");
    let k_transform = NSString::from_str("preferredTransform");
    let k_fps = NSString::from_str("nominalFrameRate");
    let k_min_dur = NSString::from_str("minFrameDuration");
    let track_keys = NSArray::from_slice(&[
        &*k_natural_size,
        &*k_transform,
        &*k_fps,
        &*k_min_dur,
        k_data_rate,
    ]);
    load_keys_bounded(track, asset, &track_keys, deadline)?;

    let (width, height) = if key_loaded(track, &k_natural_size) {
        // SAFETY: `"naturalSize"` is loaded on this `AVAssetTrack`.
        let natural: CGSize = unsafe { msg_send![track, naturalSize] };
        let transform = if key_loaded(track, &k_transform) {
            // SAFETY: `"preferredTransform"` is loaded on this `AVAssetTrack`.
            unsafe { msg_send![track, preferredTransform] }
        } else {
            CGAffineTransform {
                a: 1.0,
                b: 0.0,
                c: 0.0,
                d: 1.0,
                tx: 0.0,
                ty: 0.0,
            }
        };
        transformed_dimensions(natural, transform)
    } else {
        (0, 0)
    };

    let nominal_fps = if key_loaded(track, &k_fps) {
        // SAFETY: `"nominalFrameRate"` is loaded on this `AVAssetTrack`.
        unsafe { msg_send![track, nominalFrameRate] }
    } else {
        0.0_f32
    };
    let min_frame_duration = if key_loaded(track, &k_min_dur) {
        // SAFETY: `"minFrameDuration"` is loaded on this `AVAssetTrack`.
        unsafe { msg_send![track, minFrameDuration] }
    } else {
        CMTime::default()
    };
    let frame_rate = frame_rate_per_1000_s(nominal_fps, min_frame_duration);

    let mut video_bitrate = 0.0_f64;
    if key_loaded(track, k_data_rate) {
        // SAFETY: `"estimatedDataRate"` is loaded on this `AVAssetTrack`.
        let rate: f32 = unsafe { msg_send![track, estimatedDataRate] };
        if rate.is_finite() && rate > 0.0 {
            video_bitrate = f64::from(rate);
        }
    }
    Ok((width, height, frame_rate, video_bitrate))
}

#[derive(Debug, PartialEq, Eq)]
enum KeyLoadStatus {
    Loaded,
    Failed { domain: Option<String>, code: isize },
    Cancelled,
    Other,
}

fn key_status(target: &AnyObject, key: &NSString) -> KeyLoadStatus {
    let mut error: *mut NSError = std::ptr::null_mut();
    // SAFETY: `target` conforms to `AVAsynchronousKeyValueLoading` and `error` is a valid out slot.
    let status: isize =
        unsafe { msg_send![target, statusOfValueForKey: key, error: &raw mut error] };
    match status {
        AV_KEY_VALUE_STATUS_LOADED => KeyLoadStatus::Loaded,
        AV_KEY_VALUE_STATUS_CANCELLED => KeyLoadStatus::Cancelled,
        AV_KEY_VALUE_STATUS_FAILED => {
            // SAFETY: If populated, `error` is a valid autoreleased `NSError`.
            let err_ref = unsafe { error.as_ref() };
            let (domain, code) =
                err_ref.map_or((None, 0), |e| (Some(e.domain().to_string()), e.code()));
            log::debug!("AVFoundation key load failed ({domain:?}:{code})");
            KeyLoadStatus::Failed { domain, code }
        }
        _ => KeyLoadStatus::Other,
    }
}

pub(super) fn key_loaded(target: &AnyObject, key: &NSString) -> bool {
    matches!(key_status(target, key), KeyLoadStatus::Loaded)
}

/// Process-isolated AudioToolbox fallback via `/usr/bin/afinfo`, sharing the same wall-clock
/// deadline so a malformed or stalled audio parser is killed and reaped without leaking threads.
fn probe_audio_subprocess(
    path: &Path,
    deadline: Instant,
) -> Result<Option<MediaDetails>, PlatformError> {
    let _ = remaining_budget(deadline)?;
    let mut command = Command::new("/usr/bin/afinfo");
    command.arg(path);
    match run_bounded_command(command, deadline, AFINFO_MAX_BYTES)? {
        Some(stdout) => Ok(parse_afinfo_output(&stdout)),
        None => Ok(None),
    }
}

/// Per-turn read ceiling inside [`drain_nonblocking`] so an always-readable pipe yields back to
/// the outer exit/deadline loop instead of starving the shared timeout.
const DRAIN_TURN_MAX_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrainOutcome {
    /// Pipe returned `WouldBlock`; no additional bytes are immediately ready.
    WouldBlock,
    /// Per-turn byte quota was reached while the pipe stayed readable; recheck deadline/exit.
    TurnLimit,
    /// Pipe reached EOF.
    Eof,
    /// Subprocess output exceeded `max_bytes`.
    ExceededMaxBytes,
    /// Shared wall-clock deadline expired while draining.
    TimedOut,
}

/// Kills and reaps a spawned child process on every early return unless `try_wait` already
/// observed exit and disarmed the guard.
struct ChildReaper(Option<std::process::Child>);

impl ChildReaper {
    fn new(child: std::process::Child) -> Self {
        Self(Some(child))
    }

    fn take_stdout(&mut self) -> Option<std::process::ChildStdout> {
        self.0.as_mut().and_then(|child| child.stdout.take())
    }

    fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        let Some(child) = self.0.as_mut() else {
            return Ok(None);
        };
        let status = child.try_wait()?;
        if status.is_some() {
            self.0 = None;
        }
        Ok(status)
    }
}

impl Drop for ChildReaper {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Spawns `command`, drains up to `max_bytes` of non-blocking stdout until exit or `deadline`,
/// and kills + reaps the child on timeout, output overflow, or I/O failure without extra threads.
fn run_bounded_command(
    command: Command,
    deadline: Instant,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, PlatformError> {
    run_bounded_command_with(command, deadline, max_bytes, set_nonblocking)
}

fn run_bounded_command_with(
    mut command: Command,
    deadline: Instant,
    max_bytes: usize,
    configure_nonblocking: impl FnOnce(libc::c_int) -> io::Result<()>,
) -> Result<Option<Vec<u8>>, PlatformError> {
    // Declare `child` before `stdout` so on any early return `stdout` closes before `ChildReaper`
    // kills and reaps the child.
    let mut child = ChildReaper::new(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let mut stdout = child.take_stdout();
    if let Some(ref pipe) = stdout {
        configure_nonblocking(pipe.as_raw_fd())?;
    }
    let mut out = Vec::new();
    let mut eof = stdout.is_none();

    loop {
        let mut turn_limited = false;
        if !eof && let Some(ref mut pipe) = stdout {
            match drain_nonblocking(pipe, &mut out, max_bytes, deadline)? {
                DrainOutcome::WouldBlock => {}
                DrainOutcome::TurnLimit => turn_limited = true,
                DrainOutcome::Eof => eof = true,
                DrainOutcome::ExceededMaxBytes => return Err(output_overflow_error()),
                DrainOutcome::TimedOut => return Err(timeout_error()),
            }
        }
        if let Some(status) = child.try_wait()? {
            if !eof && let Some(ref mut pipe) = stdout {
                drain_after_exit(pipe, &mut out, max_bytes, deadline)?;
            }
            return Ok(status.success().then_some(out));
        }
        let left = remaining_budget(deadline)?;
        if turn_limited {
            continue;
        }
        wait_for_pipe_or_sleep(stdout.as_ref().filter(|_| !eof), left)?;
    }
}

fn drain_after_exit(
    pipe: &mut impl io::Read,
    out: &mut Vec<u8>,
    max_bytes: usize,
    deadline: Instant,
) -> Result<(), PlatformError> {
    loop {
        match drain_nonblocking(pipe, out, max_bytes, deadline)? {
            DrainOutcome::WouldBlock | DrainOutcome::Eof => return Ok(()),
            DrainOutcome::TurnLimit => {}
            DrainOutcome::ExceededMaxBytes => return Err(output_overflow_error()),
            DrainOutcome::TimedOut => return Err(timeout_error()),
        }
    }
}

fn wait_for_pipe_or_sleep(
    pipe: Option<&std::process::ChildStdout>,
    left: Duration,
) -> Result<(), PlatformError> {
    let wait_ms = libc::c_int::try_from(left.as_millis().min(20)).unwrap_or(20);
    if let Some(pipe) = pipe {
        let mut pfd = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: Single valid `pollfd` on an open pipe descriptor.
        let rc = unsafe { libc::poll(&raw mut pfd, 1, wait_ms) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err.into());
            }
        }
    } else {
        std::thread::sleep(Duration::from_millis(u64::try_from(wait_ms).unwrap_or(10)));
    }
    Ok(())
}

fn timeout_error() -> PlatformError {
    io::Error::from(io::ErrorKind::TimedOut).into()
}

fn output_overflow_error() -> PlatformError {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "media metadata subprocess output exceeded size limit",
    )
    .into()
}

fn set_nonblocking(fd: libc::c_int) -> io::Result<()> {
    // SAFETY: `fd` is passed to `fcntl(F_GETFL)` which validates the descriptor and sets `errno`.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Adding `O_NONBLOCK` preserves existing descriptor flags on `fd`.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn drain_nonblocking(
    pipe: &mut impl io::Read,
    out: &mut Vec<u8>,
    max_bytes: usize,
    deadline: Instant,
) -> io::Result<DrainOutcome> {
    let mut buf = [0u8; 4096];
    let mut drained = 0usize;
    loop {
        if Instant::now() >= deadline {
            return Ok(DrainOutcome::TimedOut);
        }
        let turn_remaining = DRAIN_TURN_MAX_BYTES.saturating_sub(drained);
        if turn_remaining == 0 {
            return Ok(DrainOutcome::TurnLimit);
        }
        let cap = buf.len().min(turn_remaining);
        match pipe.read(&mut buf[..cap]) {
            Ok(0) => return Ok(DrainOutcome::Eof),
            Ok(n) => {
                drained = drained.saturating_add(n);
                let Some(room) = max_bytes.checked_sub(out.len()) else {
                    return Ok(DrainOutcome::ExceededMaxBytes);
                };
                if n > room {
                    return Ok(DrainOutcome::ExceededMaxBytes);
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                return Ok(DrainOutcome::WouldBlock);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

/// Parses `estimated duration: <secs> sec` and `bit rate: <bps> bits per second` from `/usr/bin/afinfo`.
fn parse_afinfo_output(bytes: &[u8]) -> Option<MediaDetails> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut duration_100ns = 0u64;
    let mut bitrate = 0u32;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("estimated duration:")
            && let Some(secs_text) = rest.trim().strip_suffix("sec")
            && let Ok(secs) = secs_text.trim().parse::<f64>()
            && secs.is_finite()
            && secs > 0.0
        {
            duration_100ns = (secs * 10_000_000.0).round() as u64;
        } else if let Some(rest) = trimmed.strip_prefix("bit rate:")
            && let Some(bps_text) = rest.trim().strip_suffix("bits per second")
            && let Ok(bps) = bps_text.trim().parse::<u32>()
        {
            bitrate = bps;
        }
    }
    let details = MediaDetails::from_raw(0, 0, duration_100ns, bitrate, 0);
    (!details.is_empty()).then_some(details)
}

/// Computes the axis-aligned display bounding rectangle of `size` under `transform` (equivalent to
/// transforming all four rectangle corners and taking `max - min` along each axis).
fn transformed_dimensions(size: CGSize, transform: CGAffineTransform) -> (u32, u32) {
    if !size.width.is_finite()
        || !size.height.is_finite()
        || size.width <= 0.0
        || size.height <= 0.0
        || !transform.a.is_finite()
        || !transform.b.is_finite()
        || !transform.c.is_finite()
        || !transform.d.is_finite()
    {
        return (0, 0);
    }
    let width = (size.width * transform.a).abs() + (size.height * transform.c).abs();
    let height = (size.width * transform.b).abs() + (size.height * transform.d).abs();
    let (w, h) = (positive_u32(width), positive_u32(height));
    if w == 0 || h == 0 { (0, 0) } else { (w, h) }
}

/// Converts AVFoundation's `nominalFrameRate` (falling back to `minFrameDuration`) into frames
/// per 1000 seconds (`29.97 fps` -> `29_970`).
fn frame_rate_per_1000_s(nominal_fps: f32, min_frame_duration: CMTime) -> u32 {
    if nominal_fps.is_finite() && nominal_fps > 0.0 {
        return positive_u32(f64::from(nominal_fps) * 1000.0);
    }
    if min_frame_duration.is_numeric() && min_frame_duration.value > 0 {
        let fps_per_1000 =
            f64::from(min_frame_duration.timescale) * 1000.0 / (min_frame_duration.value as f64);
        return positive_u32(fps_per_1000);
    }
    0
}

fn positive_u32(value: f64) -> u32 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    let rounded = value.round();
    if rounded >= f64::from(u32::MAX) {
        u32::MAX
    } else {
        rounded as u32
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use arke_core::Entry;
    use arke_core::fake::FakeFs;

    use super::*;

    #[test]
    fn cmtime_duration_and_frame_rate_conversions_handle_ntsc_and_invalid_values() {
        let valid = CMTime {
            value: 3003,
            timescale: 1000,
            flags: K_CM_TIME_FLAGS_VALID,
            epoch: 0,
        };
        assert_eq!(valid.duration_100ns(), 30_030_000);

        let indefinite = CMTime {
            value: 100,
            timescale: 10,
            flags: K_CM_TIME_FLAGS_VALID | K_CM_TIME_FLAGS_INDEFINITE,
            epoch: 0,
        };
        assert_eq!(indefinite.duration_100ns(), 0);
        assert_eq!(CMTime::default().duration_100ns(), 0);

        assert_eq!(frame_rate_per_1000_s(29.97, CMTime::default()), 29_970);
        assert_eq!(frame_rate_per_1000_s(60.0, CMTime::default()), 60_000);
        assert_eq!(frame_rate_per_1000_s(f32::NAN, CMTime::default()), 0);
        let ntsc_film = CMTime {
            value: 1001,
            timescale: 24_000,
            flags: K_CM_TIME_FLAGS_VALID,
            epoch: 0,
        };
        assert_eq!(frame_rate_per_1000_s(0.0, ntsc_film), 23_976);
    }

    #[test]
    fn transformed_dimensions_compute_true_bounding_box_for_rotations_and_shear() {
        let rect = CGSize::new(1920.0, 1080.0);
        let identity = CGAffineTransform {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        };
        assert_eq!(transformed_dimensions(rect, identity), (1920, 1080));

        let rotate_90 = CGAffineTransform {
            a: 0.0,
            b: 1.0,
            c: -1.0,
            d: 0.0,
            tx: 1080.0,
            ty: 0.0,
        };
        assert_eq!(transformed_dimensions(rect, rotate_90), (1080, 1920));

        // 45-degree rotation of 100x100 yields bounding box ~141x141 (must not cancel to 0).
        let diag = std::f64::consts::FRAC_1_SQRT_2;
        let rotate_45 = CGAffineTransform {
            a: diag,
            b: diag,
            c: -diag,
            d: diag,
            tx: 0.0,
            ty: 0.0,
        };
        assert_eq!(
            transformed_dimensions(CGSize::new(100.0, 100.0), rotate_45),
            (141, 141)
        );

        // Horizontal shear widens the bounding box without losing height.
        let shear = CGAffineTransform {
            a: 1.0,
            b: 0.0,
            c: 0.5,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        };
        assert_eq!(
            transformed_dimensions(CGSize::new(100.0, 100.0), shear),
            (150, 100)
        );

        // Degenerate or non-finite inputs return (0, 0).
        assert_eq!(
            transformed_dimensions(CGSize::new(0.0, 1080.0), identity),
            (0, 0)
        );
        let degenerate = CGAffineTransform {
            a: 0.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        };
        assert_eq!(transformed_dimensions(rect, degenerate), (0, 0));
        let nan_matrix = CGAffineTransform {
            a: f64::NAN,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        };
        assert_eq!(transformed_dimensions(rect, nan_matrix), (0, 0));
    }

    struct FailingStatFs(io::ErrorKind);

    impl Fs for FailingStatFs {
        fn read_dir(&self, _path: &Path) -> io::Result<arke_core::fs::DirIter> {
            Err(self.0.into())
        }
        fn stat(&self, _path: &Path) -> io::Result<Entry> {
            Err(self.0.into())
        }
        fn watch(
            &self,
            _path: &Path,
            _on_event: arke_core::fs::WatchCallback,
        ) -> io::Result<Box<dyn Send>> {
            Err(self.0.into())
        }
        fn read(&self, _path: &Path, _max: u64) -> io::Result<Vec<u8>> {
            Err(self.0.into())
        }
        fn read_head(&self, _path: &Path, _max: u64) -> io::Result<Vec<u8>> {
            Err(self.0.into())
        }
    }

    #[test]
    fn cloud_placeholder_and_unknown_classification_never_invoke_parser() {
        // FILE_ATTRIBUTE_OFFLINE (0x1000) is what `arke_core::entry::macos` sets for SF_DATALESS.
        const OFFLINE_DATALESS_ATTR: u32 = 0x1000;

        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("evicted.mp4");
        std::fs::write(&file, b"stub").unwrap();
        let canonical = std::fs::canonicalize(&file).unwrap();
        let parent = canonical.parent().unwrap();
        let name = canonical.file_name().unwrap().to_str().unwrap();

        let calls = AtomicUsize::new(0);
        let run_guard = |fs: &FakeFs, local: io::Result<bool>, cloud: CloudUrlState| {
            media_details_with(
                &file,
                fs,
                |_| local,
                |_| cloud,
                |_| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(Some(MediaDetails::from_raw(
                        320, 180, 10_000_000, 0, 30_000,
                    )))
                },
            )
        };

        // 1. Semantic SF_DATALESS / FileProvider placeholder reported by Fs::stat -> skipped.
        let dataless_fs = FakeFs::new();
        dataless_fs.insert_dir(
            parent,
            vec![Entry::new(
                name,
                EntryKind::File,
                4096,
                None,
                OFFLINE_DATALESS_ATTR,
            )],
        );
        assert!(dataless_fs.stat(&canonical).unwrap().is_cloud_placeholder());
        assert_eq!(
            run_guard(&dataless_fs, Ok(true), CloudUrlState::LocalOrDownloaded).unwrap(),
            None
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // 2. Fs::stat error (permission/transient I/O) -> fails closed with Err, never parses.
        assert!(
            media_details_with(
                &file,
                &FailingStatFs(io::ErrorKind::PermissionDenied),
                |_| Ok(true),
                |_| CloudUrlState::LocalOrDownloaded,
                |_| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(None)
                },
            )
            .is_err()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // 3. Normal file in Fs, but URL cloud status is Placeholder or Unknown -> never parses.
        let local_fs = FakeFs::new();
        local_fs.insert_dir(
            parent,
            vec![Entry::new(name, EntryKind::File, 4096, None, 0)],
        );
        assert_eq!(
            run_guard(&local_fs, Ok(true), CloudUrlState::Placeholder).unwrap(),
            None
        );
        assert!(run_guard(&local_fs, Ok(true), CloudUrlState::Unknown).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // 4. Non-local mount or volume-check error -> never parses.
        assert_eq!(
            run_guard(&local_fs, Ok(false), CloudUrlState::LocalOrDownloaded).unwrap(),
            None
        );
        assert!(
            run_guard(
                &local_fs,
                Err(io::Error::from(io::ErrorKind::PermissionDenied)),
                CloudUrlState::LocalOrDownloaded,
            )
            .is_err()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // 5. Verified local non-placeholder file authorizes parsing.
        assert!(
            run_guard(&local_fs, Ok(true), CloudUrlState::LocalOrDownloaded)
                .unwrap()
                .is_some()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn timeout_short_circuits_fallback_and_kills_stalled_subprocess() {
        // AVFoundation timeout must return Err(TimedOut) and must not invoke the audio fallback.
        let fallback_calls = AtomicUsize::new(0);
        let timed_out = run_with_fallback(
            || Err(io::Error::from(io::ErrorKind::TimedOut).into()),
            || {
                fallback_calls.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            },
        );
        assert!(
            matches!(timed_out, Err(PlatformError::Io(ref e)) if e.kind() == io::ErrorKind::TimedOut)
        );
        assert_eq!(fallback_calls.load(Ordering::SeqCst), 0);

        // Definitive Ok(None) from primary allows fallback to supply audio metadata.
        let expected = MediaDetails::from_raw(0, 0, 10_000_000, 128_000, 0);
        let from_fallback = run_with_fallback(|| Ok(None), || Ok(Some(expected))).unwrap();
        assert_eq!(from_fallback, Some(expected));

        // A stalled subprocess exceeding the deadline is killed and returns TimedOut quickly.
        let started = Instant::now();
        let mut sleep_cmd = Command::new("/bin/sleep");
        sleep_cmd.arg("30");
        let err = run_bounded_command(sleep_cmd, Instant::now() + Duration::from_millis(80), 1024)
            .unwrap_err();
        assert!(
            matches!(err, PlatformError::Io(ref e) if e.kind() == io::ErrorKind::TimedOut),
            "{err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "stalled subprocess was not killed promptly: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn drain_nonblocking_bounds_always_ready_readers_overflow_deadline_and_read_errors() {
        struct AlwaysReadyReader {
            reads: usize,
        }
        impl io::Read for AlwaysReadyReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.reads += 1;
                buf.fill(b'x');
                Ok(buf.len())
            }
        }

        struct FailingReader;
        impl io::Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::from(io::ErrorKind::BrokenPipe))
            }
        }

        // Always-readable producer hits the per-turn byte ceiling so the outer deadline loop runs.
        let mut reader = AlwaysReadyReader { reads: 0 };
        let mut out = Vec::new();
        let outcome = drain_nonblocking(
            &mut reader,
            &mut out,
            DRAIN_TURN_MAX_BYTES * 4,
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(outcome, DrainOutcome::TurnLimit);
        assert_eq!(out.len(), DRAIN_TURN_MAX_BYTES);
        assert!(reader.reads >= 1);

        // Expired deadline exits immediately before issuing another read.
        let reads_before = reader.reads;
        let outcome = drain_nonblocking(
            &mut reader,
            &mut out,
            DRAIN_TURN_MAX_BYTES * 4,
            Instant::now(),
        )
        .unwrap();
        assert_eq!(outcome, DrainOutcome::TimedOut);
        assert_eq!(reader.reads, reads_before);

        // Exceeding max_bytes stops immediately without growing past the cap.
        let mut capped = Vec::new();
        let outcome = drain_nonblocking(
            &mut AlwaysReadyReader { reads: 0 },
            &mut capped,
            1024,
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(outcome, DrainOutcome::ExceededMaxBytes);
        assert!(capped.len() <= 1024);

        // Unexpected read errors propagate instead of turning into silent EOF.
        let err = drain_nonblocking(
            &mut FailingReader,
            &mut Vec::new(),
            1024,
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn run_bounded_command_stops_flooding_and_reaps_child_on_nonblocking_error() {
        // Real always-readable flooding subprocess is capped, rejected, and killed promptly.
        let started = Instant::now();
        let err = run_bounded_command(
            Command::new("/usr/bin/yes"),
            Instant::now() + Duration::from_secs(5),
            8192,
        )
        .unwrap_err();
        assert!(
            matches!(err, PlatformError::Io(ref e) if e.kind() == io::ErrorKind::InvalidData),
            "{err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "flooding subprocess was not stopped promptly: {:?}",
            started.elapsed()
        );

        // Real fcntl failure propagates, and injected nonblocking failure kills/reaps child
        // without ever entering a blocking read.
        assert!(set_nonblocking(-1).is_err());
        let started = Instant::now();
        let mut sleep_cmd = Command::new("/bin/sleep");
        sleep_cmd.arg("30");
        let err = run_bounded_command_with(
            sleep_cmd,
            Instant::now() + Duration::from_secs(5),
            1024,
            |_| Err(io::Error::from(io::ErrorKind::PermissionDenied)),
        )
        .unwrap_err();
        assert!(
            matches!(err, PlatformError::Io(ref e) if e.kind() == io::ErrorKind::PermissionDenied),
            "{err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "child was not killed promptly after nonblocking setup failure: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn non_media_missing_and_remote_paths_return_ok_none() {
        let temp = tempfile::tempdir().unwrap();
        let text = temp.path().join("notes.txt");
        std::fs::write(&text, b"not a video").unwrap();
        assert_eq!(media_details(&text).unwrap(), None);
        assert_eq!(
            media_details(&temp.path().join("missing.mp4")).unwrap(),
            None
        );
        assert_eq!(media_details(Path::new("relative.mp4")).unwrap(), None);
        assert_eq!(
            media_details(Path::new("smb://nas/share/clip.mp4")).unwrap(),
            None
        );
    }

    /// Writes a minimal 1-second 8 kHz 16-bit mono PCM WAV file.
    fn write_wav(path: &Path) {
        let sample_rate: u32 = 8000;
        let samples: u32 = 8000;
        let data_bytes: u32 = samples * 2;
        let riff_size: u32 = 36 + data_bytes;
        let mut buf = Vec::with_capacity((44 + data_bytes) as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&(sample_rate * 2).to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        buf.resize(44 + data_bytes as usize, 0);
        std::fs::write(path, buf).unwrap();
    }

    /// Builds an ISO BMFF / QuickTime box `[u32 size][4cc kind][body]`.
    fn box_bytes(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let len = u32::try_from(8 + body.len()).unwrap();
        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn mov_sample_table(
        width: u16,
        height: u16,
        frame_count: u32,
        frame_dur: u32,
        sample_size: u32,
        data_offset: u32,
    ) -> Vec<u8> {
        let mut entry_body = vec![0u8; 78];
        entry_body[6..8].copy_from_slice(&1u16.to_be_bytes());
        entry_body[24..26].copy_from_slice(&width.to_be_bytes());
        entry_body[26..28].copy_from_slice(&height.to_be_bytes());
        entry_body[28..32].copy_from_slice(&0x0048_0000u32.to_be_bytes());
        entry_body[32..36].copy_from_slice(&0x0048_0000u32.to_be_bytes());
        entry_body[40..42].copy_from_slice(&1u16.to_be_bytes());
        entry_body[74..76].copy_from_slice(&24u16.to_be_bytes());
        entry_body[76..78].copy_from_slice(&0xFFFFu16.to_be_bytes());
        let raw_entry = box_bytes(b"raw ", &entry_body);
        let mut desc_body = vec![0u8; 8];
        desc_body[4..8].copy_from_slice(&1u32.to_be_bytes());
        desc_body.extend_from_slice(&raw_entry);
        let sample_desc = box_bytes(b"stsd", &desc_body);

        let mut timing_body = vec![0u8; 16];
        timing_body[4..8].copy_from_slice(&1u32.to_be_bytes());
        timing_body[8..12].copy_from_slice(&frame_count.to_be_bytes());
        timing_body[12..16].copy_from_slice(&frame_dur.to_be_bytes());
        let sample_times = box_bytes(b"stts", &timing_body);

        let mut chunk_map_body = vec![0u8; 20];
        chunk_map_body[4..8].copy_from_slice(&1u32.to_be_bytes());
        chunk_map_body[8..12].copy_from_slice(&1u32.to_be_bytes());
        chunk_map_body[12..16].copy_from_slice(&frame_count.to_be_bytes());
        chunk_map_body[16..20].copy_from_slice(&1u32.to_be_bytes());
        let chunk_map = box_bytes(b"stsc", &chunk_map_body);

        let mut sizes_body = vec![0u8; 12];
        sizes_body[4..8].copy_from_slice(&sample_size.to_be_bytes());
        sizes_body[8..12].copy_from_slice(&frame_count.to_be_bytes());
        let sample_sizes = box_bytes(b"stsz", &sizes_body);

        let mut offsets_body = vec![0u8; 12];
        offsets_body[4..8].copy_from_slice(&1u32.to_be_bytes());
        offsets_body[8..12].copy_from_slice(&data_offset.to_be_bytes());
        let chunk_offsets = box_bytes(b"stco", &offsets_body);

        box_bytes(
            b"stbl",
            &[
                sample_desc,
                sample_times,
                chunk_map,
                sample_sizes,
                chunk_offsets,
            ]
            .concat(),
        )
    }

    /// Writes a minimal valid QuickTime `.mov` with a 320x180 uncompressed video track running at
    /// 24000/1001 (~23.976 fps) for 2 frames so AVFoundation parses dimensions, duration and fps.
    fn write_mov(path: &Path) {
        let width: u16 = 320;
        let height: u16 = 180;
        let timescale: u32 = 24_000;
        let frame_dur: u32 = 1001;
        let frame_count: u32 = 2;
        let total_dur: u32 = frame_dur * frame_count;
        let sample_size: u32 = 64;

        let mut ftyp_body = Vec::new();
        ftyp_body.extend_from_slice(b"qt  ");
        ftyp_body.extend_from_slice(&0x2005_0300u32.to_be_bytes());
        ftyp_body.extend_from_slice(b"qt  ");
        let ftyp = box_bytes(b"ftyp", &ftyp_body);

        let mdat_payload = vec![0u8; (sample_size * frame_count) as usize];
        let mdat = box_bytes(b"mdat", &mdat_payload);
        let data_offset = u32::try_from(ftyp.len() + 8).unwrap();

        let identity_matrix: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

        let mut movie_hdr_body = vec![0u8; 100];
        movie_hdr_body[12..16].copy_from_slice(&timescale.to_be_bytes());
        movie_hdr_body[16..20].copy_from_slice(&total_dur.to_be_bytes());
        movie_hdr_body[20..24].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        movie_hdr_body[24..26].copy_from_slice(&0x0100u16.to_be_bytes());
        for (i, word) in identity_matrix.iter().enumerate() {
            movie_hdr_body[36 + i * 4..40 + i * 4].copy_from_slice(&word.to_be_bytes());
        }
        movie_hdr_body[96..100].copy_from_slice(&2u32.to_be_bytes());
        let movie_header = box_bytes(b"mvhd", &movie_hdr_body);

        let mut track_hdr_body = vec![0u8; 84];
        track_hdr_body[3] = 3;
        track_hdr_body[12..16].copy_from_slice(&1u32.to_be_bytes());
        track_hdr_body[20..24].copy_from_slice(&total_dur.to_be_bytes());
        for (i, word) in identity_matrix.iter().enumerate() {
            track_hdr_body[40 + i * 4..44 + i * 4].copy_from_slice(&word.to_be_bytes());
        }
        track_hdr_body[76..80].copy_from_slice(&(u32::from(width) << 16).to_be_bytes());
        track_hdr_body[80..84].copy_from_slice(&(u32::from(height) << 16).to_be_bytes());
        let track_header = box_bytes(b"tkhd", &track_hdr_body);

        let mut media_hdr_body = vec![0u8; 24];
        media_hdr_body[12..16].copy_from_slice(&timescale.to_be_bytes());
        media_hdr_body[16..20].copy_from_slice(&total_dur.to_be_bytes());
        let media_header = box_bytes(b"mdhd", &media_hdr_body);

        let mut hdlr_body = vec![0u8; 25];
        hdlr_body[4..8].copy_from_slice(b"mhlr");
        hdlr_body[8..12].copy_from_slice(b"vide");
        let hdlr = box_bytes(b"hdlr", &hdlr_body);

        let mut vmhd_body = vec![0u8; 12];
        vmhd_body[3] = 1;
        let vmhd = box_bytes(b"vmhd", &vmhd_body);

        let url_box = box_bytes(b"url ", &[0, 0, 0, 1]);
        let mut dref_body = vec![0u8; 8];
        dref_body[4..8].copy_from_slice(&1u32.to_be_bytes());
        dref_body.extend_from_slice(&url_box);
        let dinf = box_bytes(b"dinf", &box_bytes(b"dref", &dref_body));

        let stbl = mov_sample_table(
            width,
            height,
            frame_count,
            frame_dur,
            sample_size,
            data_offset,
        );
        let minf = box_bytes(b"minf", &[vmhd, dinf, stbl].concat());
        let mdia = box_bytes(b"mdia", &[media_header, hdlr, minf].concat());
        let trak = box_bytes(b"trak", &[track_header, mdia].concat());
        let moov = box_bytes(b"moov", &[movie_header, trak].concat());
        std::fs::write(path, [ftyp, mdat, moov].concat()).unwrap();
    }

    #[test]
    fn avfoundation_and_bounded_afinfo_read_audio_and_video_details_including_frame_rate() {
        let temp = tempfile::tempdir().unwrap();
        let wav = temp.path().join("tone.wav");
        write_wav(&wav);
        let audio = media_details(&wav).unwrap().expect("WAV audio details");
        assert_eq!(audio.resolution(), None);
        assert_eq!(audio.frame_rate, None);
        assert_eq!(audio.duration_ms, Some(1000), "{audio:?}");
        assert_eq!(audio.bitrate, Some(128_000), "{audio:?}");

        let mov = temp.path().join("clip.mov");
        write_mov(&mov);
        let video = media_details(&mov).unwrap().expect("MOV video details");
        assert_eq!(video.resolution(), Some((320, 180)), "{video:?}");
        assert!(
            video.duration_ms.is_some_and(|ms| (80..=90).contains(&ms)),
            "expected ~83ms duration: {video:?}"
        );
        assert!(video.bitrate.is_some_and(|bps| bps > 0), "{video:?}");
        assert!(
            video
                .frame_rate
                .is_some_and(|fps| (23_970..=23_980).contains(&fps)),
            "expected ~23.976 fps (23976): {video:?}"
        );
    }
}
