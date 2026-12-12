//! A video's or audio file's details (frame size, length, bitrate) for the preview's details,
//! from FFmpeg's `ffprobe` when it is installed, else from GStreamer's discoverer in ArkeX's own
//! `arkex-video-host` (which prints them as `ffprobe` does): in a process of its own, ended past a
//! time limit, as media parsers stall and crash on damaged files. Without either nothing is
//! known, and the details show none.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use arke_core::media_info::MediaDetails;
use serde_json::Value;

use super::thumbnailer::{self, Ran, TIMEOUT};

/// The details of the video or audio file at `path` (absolute); `None` when `ffprobe` isn't
/// installed, can't read the file, or finds nothing. Waits for it, up to `TIMEOUT` (8 s): background
/// threads only.
pub fn media_details(path: &Path) -> Option<MediaDetails> {
    if !path.is_absolute() {
        return None;
    }
    let mut command = Command::new("ffprobe");
    command.args([
        "-v",
        "quiet",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
    ]);
    // As a file, whatever its name: `ffprobe` would take `a:b.mp4`'s `a:` for a protocol.
    let mut input = OsString::from("file:");
    input.push(path);
    command.arg(input);
    match thumbnailer::run(command, TIMEOUT, true) {
        Ran::Exited {
            success: true,
            stdout,
        } => parse(&stdout),
        Ran::NotStarted(_) => {
            let mut command = Command::new(video_host()?);
            command.arg("--details").arg(path);
            match thumbnailer::run(command, TIMEOUT, true) {
                Ran::Exited {
                    success: true,
                    stdout,
                } => parse(&stdout),
                _ => None,
            }
        }
        _ => None,
    }
}

/// ArkeX's video host, `arkex-video-host` next to the running program, when it is installed
/// there. It runs only where GStreamer is installed (it links it). Looked for once.
pub fn video_host() -> Option<&'static Path> {
    static HOST: OnceLock<Option<PathBuf>> = OnceLock::new();
    HOST.get_or_init(|| {
        let host = std::env::current_exe()
            .ok()?
            .with_file_name("arkex-video-host");
        host.is_file().then_some(host)
    })
    .as_deref()
}

/// The details in `ffprobe`'s JSON (`-show_format -show_streams`): the first video stream's
/// frame size (not a song's cover art, which is a video stream too), the length, and the bitrate
/// as Windows gives it: a video's total, an audio file's audio stream's.
fn parse(json: &[u8]) -> Option<MediaDetails> {
    let probe: Value = serde_json::from_slice(json).ok()?;
    let streams = probe["streams"].as_array().map_or(&[][..], Vec::as_slice);
    let is = |stream: &Value, kind: &str| stream["codec_type"].as_str() == Some(kind);
    let video = streams
        .iter()
        .find(|&s| is(s, "video") && s["disposition"]["attached_pic"].as_u64() != Some(1));
    let audio = streams.iter().find(|&s| is(s, "audio"));
    // Numbers come as text (`"bit_rate": "121936"`), sizes as numbers.
    let number = |v: &Value| {
        v.as_u64()
            .or_else(|| v.as_str()?.parse().ok())
            .map_or(0, |n: u64| u32::try_from(n).unwrap_or(u32::MAX))
    };
    let seconds = |v: &Value| {
        v.as_str()?
            .parse::<f64>()
            .ok()
            .filter(|s| s.is_finite() && *s > 0.)
    };
    let format = &probe["format"];
    let (width, height) = video.map_or((0, 0), |v| (number(&v["width"]), number(&v["height"])));
    let duration = seconds(&format["duration"])
        .or_else(|| video.or(audio).and_then(|s| seconds(&s["duration"])))
        .unwrap_or(0.);
    let bitrate = match (video, audio) {
        (None, Some(audio)) => match number(&audio["bit_rate"]) {
            0 => number(&format["bit_rate"]),
            known => known,
        },
        _ => number(&format["bit_rate"]),
    };
    let details = MediaDetails::from_raw(
        width,
        height,
        (duration * 10_000_000.).round() as u64,
        bitrate,
    );
    (!details.is_empty()).then_some(details)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn videos_give_their_frame_length_and_total_bitrate() {
        let json = br#"{"streams": [
            {"index": 0, "codec_type": "video", "width": 1920, "height": 1080,
             "duration": "12.5", "bit_rate": "4000000", "disposition": {"attached_pic": 0}},
            {"index": 1, "codec_type": "audio", "bit_rate": "128000",
             "disposition": {"attached_pic": 0}}],
            "format": {"duration": "12.512000", "bit_rate": "4135000"}}"#;
        let details = parse(json).unwrap();
        assert_eq!(details.resolution(), Some((1920, 1080)));
        assert_eq!(details.duration_ms, Some(12_512));
        assert_eq!(details.bitrate, Some(4_135_000));
    }

    #[test]
    fn songs_give_their_audio_bitrate_and_no_cover_size() {
        let json = br#"{"streams": [
            {"codec_type": "audio", "bit_rate": "320000", "duration": "187.0"},
            {"codec_type": "video", "width": 600, "height": 600,
             "disposition": {"attached_pic": 1}}],
            "format": {"bit_rate": "325000"}}"#;
        let details = parse(json).unwrap();
        assert_eq!(details.resolution(), None);
        assert_eq!(details.duration_ms, Some(187_000));
        assert_eq!(details.bitrate, Some(320_000));
    }

    #[test]
    fn nothing_known_is_none() {
        assert_eq!(parse(b"{}"), None);
        assert_eq!(parse(br#"{"format": {"duration": "N/A"}}"#), None);
        assert_eq!(parse(b"not json"), None);
    }
}
