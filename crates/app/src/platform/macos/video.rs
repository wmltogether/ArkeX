// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Quick Look's isolated AVPlayer helper and leased IOSurface presentation.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[cfg(not(test))]
use arke_platform::macos::video::lease::FrameLeaseArena;
use arke_platform::macos::video::lease::{LeasedFrame, RetainedFrameSlot};
#[cfg(not(test))]
use arke_platform::macos::video::mach_ipc::{ChildChannel, FrameMeta, PeerIdentity, RecvAckEvent};
use arke_platform::macos::video::mach_ipc::{
    ParentChannel, RecvFrameEvent, RendezvousServer, current_identity,
};
#[cfg(not(test))]
use arke_platform::macos::video::player::{Player, poll_run_loop};
#[cfg(not(test))]
use arke_video::protocol::PlayState;
use arke_video::protocol::{Command, Report, decode, encode};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};

use crate::video_host::VideoSession;

#[cfg(all(feature = "macos-video-test-support", not(test)))]
pub(crate) mod verify;

const POLL: Duration = Duration::from_millis(4);
const IPC_WAIT: Duration = Duration::from_millis(100);
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
static SOURCES: std::sync::LazyLock<Mutex<HashMap<u64, Arc<Source>>>> =
    std::sync::LazyLock::new(Mutex::default);

#[derive(Default)]
struct Source {
    frame: RwLock<RetainedFrameSlot<gpui::NativeSurfaceFrame>>,
    closed: AtomicBool,
    #[cfg(feature = "macos-video-test-support")]
    received: AtomicUsize,
    #[cfg(feature = "macos-video-test-support")]
    crash: AtomicBool,
    #[cfg(feature = "macos-video-test-support")]
    disconnect: AtomicBool,
    #[cfg(feature = "macos-video-test-support")]
    guarded_disconnect: AtomicBool,
    #[cfg(feature = "macos-video-test-support")]
    retired: AtomicBool,
}
impl gpui::NativeSurfaceSource for Source {
    fn frame(&self) -> Option<Arc<gpui::NativeSurfaceFrame>> {
        self.frame.read().clone_for_present()
    }
}
impl Source {
    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let old = self.frame.write().clear_current();
        drop(old);
    }
    fn publish(&self, frame: Arc<gpui::NativeSurfaceFrame>) {
        let mut slot = self.frame.write();
        let old = if self.closed.load(Ordering::Acquire) {
            Some(frame)
        } else {
            slot.set_current(frame)
        };
        drop(slot);
        drop(old);
    }
}

/// Native counterpart of the existing video ring, exposing semantic presentation handles.
#[derive(Clone, Debug)]
pub(crate) struct SharedTexture {
    pub(crate) id: u64,
    pub(crate) handles: Arc<[u64]>,
    pub(crate) current: Arc<AtomicUsize>,
    surface: Option<gpui::SharedSurface>,
}
impl SharedTexture {
    pub(crate) fn new(
        id: u64,
        handles: Arc<[u64]>,
        current: Arc<AtomicUsize>,
        _width: u32,
        _height: u32,
    ) -> Self {
        let surface = handles
            .first()
            .and_then(|key| SOURCES.lock().get(key).map(Arc::clone))
            .map(|source| gpui::SharedSurface { source });
        Self {
            id,
            handles,
            current,
            surface,
        }
    }
    #[cfg(test)]
    pub(crate) fn current_index(&self) -> usize {
        self.current.load(Ordering::Acquire)
    }
    pub(crate) fn frames(&self) -> Option<gpui::SharedSurface> {
        self.surface.clone()
    }
}

impl PartialEq for SharedTexture {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.handles == other.handles
            && Arc::ptr_eq(&self.current, &other.current)
            && self.surface == other.surface
    }
}
impl Eq for SharedTexture {}

pub(crate) fn close_shared_handle(handle: u64) {
    let source = SOURCES.lock().remove(&handle);
    if let Some(source) = source {
        source.close();
    }
}

#[derive(Serialize, Deserialize)]
struct Handshake {
    service: String,
    nonce: [u8; 16],
    parent_pid: u32,
}

struct Host(Child);
impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts all blocking native work on the session thread, never the UI thread.
pub(crate) fn open(path: &Path, max: (u32, u32)) -> Option<VideoSession> {
    if !super::is_local_path(path) {
        return None;
    }
    let id = NEXT_SESSION
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .ok()?;
    let (commands, incoming) = flume::unbounded();
    let (outgoing, reports) = flume::bounded(64);
    let source = Arc::new(Source::default());
    SOURCES.lock().insert(id, Arc::clone(&source));
    let path = path.to_owned();
    if std::thread::Builder::new()
        .name("macOS video session".into())
        .spawn(move || {
            let result = session(id, path, max, incoming, &outgoing, &source);
            source.close();
            #[cfg(feature = "macos-video-test-support")]
            source.retired.store(true, Ordering::Release);
            SOURCES.lock().remove(&id);
            if let Err(error) = result {
                log::info!("video helper failed ({:?})", error.kind());
                let _ = outgoing.send(Report::Error {
                    session: id,
                    text: "native video helper failed".into(),
                });
            }
        })
        .is_err()
    {
        close_shared_handle(id);
        return None;
    }
    Some(VideoSession::new(
        id,
        commands,
        reports,
        close_shared_handle,
    ))
}

struct Transport {
    child: Host,
    input: std::process::ChildStdin,
    channel: ParentChannel,
    control_rx: flume::Receiver<Report>,
}

fn start_helper() -> io::Result<Transport> {
    let identity = current_identity();
    let nonce = arke_platform::macos::video::mach_ipc::random_nonce()?;
    let mut suffix = String::with_capacity(32);
    for byte in nonce {
        let _ = write!(suffix, "{byte:02x}");
    }
    let service = format!("dev.arkex.video.{}.{}", identity.pid, suffix);
    let server = RendezvousServer::bind(&service)?;
    let mut child = Host(
        Process::new(std::env::current_exe()?)
            .arg(crate::video_host::HOST_ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let mut input = child
        .0
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("video input unavailable"))?;
    let stdout = child
        .0
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("video output unavailable"))?;
    let handshake = Handshake {
        service,
        nonce: server.nonce(),
        parent_pid: identity.pid,
    };
    writeln!(input, "{}", serde_json::to_string(&handshake)?)?;
    input.flush()?;
    let channel = server.accept(child.0.id(), identity.euid, OPEN_TIMEOUT)?;
    let (control_tx, control_rx) = flume::bounded(32);
    std::thread::Builder::new()
        .name("macOS video reports".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if line.len() > 64 * 1024 {
                    break;
                }
                if let Some(report) = decode::<Report>(&line)
                    && control_tx.send(report).is_err()
                {
                    break;
                }
            }
        })?;
    Ok(Transport {
        child,
        input,
        channel,
        control_rx,
    })
}

fn write_command(input: &mut std::process::ChildStdin, command: &Command) -> io::Result<()> {
    let line = encode(command).ok_or_else(|| io::Error::other("invalid video command"))?;
    writeln!(input, "{line}")?;
    input.flush()
}

#[derive(Default)]
struct Opening {
    in_flight: usize,
    opened: bool,
    pending_position: Option<f64>,
}

fn forward_reports(
    id: u64,
    max: (u32, u32),
    control_rx: &flume::Receiver<Report>,
    reports: &flume::Sender<Report>,
    opening: &mut Opening,
    closing: bool,
) -> io::Result<bool> {
    while let Ok(report) = control_rx.try_recv() {
        if report.session() != id {
            return Err(io::Error::other("unexpected video report session"));
        }
        match report {
            Report::Opened {
                session,
                width,
                height,
                ..
            } if session == id => {
                if width > max.0.min(4096) || height > max.1.min(4096) {
                    return Err(io::Error::other(
                        "video output exceeds negotiated dimensions",
                    ));
                }
                opening.opened = true;
                if !closing {
                    reports
                        .send_timeout(report, IPC_WAIT)
                        .map_err(io::Error::other)?;
                    if let Some(position) = opening.pending_position.take() {
                        let _ = reports.try_send(Report::Frame {
                            session: id,
                            index: 0,
                            position,
                        });
                    }
                }
            }
            Report::Closed { .. } if closing => return Ok(true),
            Report::Closed { .. } => return Err(io::Error::from(io::ErrorKind::BrokenPipe)),
            Report::Frame { .. } => {}
            Report::Error { .. } | Report::Unavailable { .. } => {
                let _ = reports.send_timeout(report, IPC_WAIT);
                return Err(io::Error::other("video host rejected media"));
            }
            Report::Position { .. } if !closing => {
                let _ = reports.try_send(report);
            }
            _ if !closing => {
                reports.send(report).map_err(io::Error::other)?;
            }
            _ => {}
        }
    }
    Ok(false)
}

fn session(
    id: u64,
    path: PathBuf,
    max: (u32, u32),
    commands: flume::Receiver<Command>,
    reports: &flume::Sender<Report>,
    source: &Source,
) -> io::Result<()> {
    let Transport {
        mut child,
        mut input,
        channel,
        control_rx,
    } = start_helper()?;
    write_command(
        &mut input,
        &Command::Open {
            session: id,
            path,
            adapter: 0,
            pid: current_identity().pid,
            max_width: max.0,
            max_height: max.1,
        },
    )?;
    let (ack_tx, ack_rx) = flume::bounded(3);
    let mut opening = Opening::default();
    let mut closing = None;
    let started = Instant::now();
    loop {
        while let Ok((session, lease)) = ack_rx.try_recv() {
            channel.send_lease_ack(session, lease, IPC_WAIT)?;
            opening.in_flight = opening.in_flight.saturating_sub(1);
        }
        while let Ok(command) = commands.try_recv() {
            if closing.is_some() {
                continue;
            }
            if matches!(command, Command::Open { .. }) {
                continue;
            }
            if matches!(command, Command::Close) {
                source.close();
                closing = Some(Instant::now());
            }
            write_command(&mut input, &command)?;
        }
        if commands.is_disconnected() && closing.is_none() {
            source.close();
            closing = Some(Instant::now());
            write_command(&mut input, &Command::Close)?;
        }
        if forward_reports(
            id,
            max,
            &control_rx,
            reports,
            &mut opening,
            closing.is_some(),
        )? {
            return Ok(());
        }
        if !opening.opened && started.elapsed() > OPEN_TIMEOUT {
            return Err(io::Error::from(io::ErrorKind::TimedOut));
        }
        if closing.is_some_and(|at| at.elapsed() > Duration::from_secs(5)) && opening.in_flight == 0
        {
            return Ok(());
        }
        #[cfg(feature = "macos-video-test-support")]
        if source.disconnect.swap(false, Ordering::AcqRel) {
            drop(channel);
            let status = child.0.wait()?;
            source
                .guarded_disconnect
                .store(status.code() == Some(1), Ordering::Release);
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        #[cfg(feature = "macos-video-test-support")]
        if source.crash.swap(false, Ordering::AcqRel) {
            child.0.kill()?;
        }
        if child.0.try_wait()?.is_some() {
            return if closing.is_some() {
                Ok(())
            } else {
                Err(io::Error::from(io::ErrorKind::BrokenPipe))
            };
        }
        if !receive_frame(id, max, &channel, source, &ack_tx, reports, &mut opening)? {
            return if closing.is_some() {
                Ok(())
            } else {
                Err(io::Error::from(io::ErrorKind::BrokenPipe))
            };
        }
    }
}

fn receive_frame(
    id: u64,
    max: (u32, u32),
    channel: &ParentChannel,
    source: &Source,
    ack_tx: &flume::Sender<(u64, u64)>,
    reports: &flume::Sender<Report>,
    opening: &mut Opening,
) -> io::Result<bool> {
    match channel.recv_frame(POLL)? {
        RecvFrameEvent::Timeout => {}
        RecvFrameEvent::PeerDisconnected => return Ok(false),
        RecvFrameEvent::Frame { meta, pixel_buffer } => {
            opening.in_flight += 1;
            if meta.session_id != id
                || meta.width > max.0.min(4096)
                || meta.height > max.1.min(4096)
            {
                return Err(io::Error::other(
                    "unexpected video frame session or dimensions",
                ));
            }
            let acks = ack_tx.clone();
            let lease = Arc::new(LeasedFrame::new(
                id,
                meta.lease_id,
                (),
                move |session, lease| {
                    // At most three producer leases exist; callbacks never block UI/GPU completion.
                    if acks.try_send((session, lease)).is_err() {
                        log::error!("video lease acknowledgement queue unavailable");
                    }
                },
            ));
            // SAFETY: The authenticated helper retains this immutable original buffer in its
            // three-frame arena until this token's final drop, including GPU completion clones.
            let frame = Arc::new(unsafe { gpui::NativeSurfaceFrame::new(pixel_buffer, lease) });
            source.publish(frame);
            #[cfg(feature = "macos-video-test-support")]
            source.received.fetch_add(1, Ordering::Relaxed);
            opening.pending_position = Some(meta.position);
            if !source.closed.load(Ordering::Acquire) && opening.opened {
                let _ = reports.try_send(Report::Frame {
                    session: id,
                    index: 0,
                    position: meta.position,
                });
            }
        }
    }
    Ok(true)
}

#[cfg(not(test))]
fn send_report(output: &mut impl Write, report: &Report) -> io::Result<()> {
    writeln!(
        output,
        "{}",
        encode(report).ok_or_else(|| io::Error::other("invalid report"))?
    )?;
    output.flush()
}

/// Runs before GPUI startup in `--video-host`; no settings, windows, or personal files are loaded.
#[cfg(not(test))]
pub(crate) fn run() {
    if let Err(error) = run_helper() {
        log::error!("native video helper failed ({:?})", error.kind());
    }
}

#[cfg(not(test))]
fn run_helper() -> io::Result<()> {
    let channel = connect_parent()?;
    let commands = helper_commands();
    let mut output = io::stdout().lock();
    let mut helper = Helper::default();

    let mut last_state = PlayState::Paused;
    let mut heartbeat = Instant::now();
    loop {
        poll_run_loop();
        while let Ok(command) = commands.try_recv() {
            helper.apply(command, &mut output)?;
        }
        loop {
            match channel.recv_lease_ack(Duration::ZERO)? {
                RecvAckEvent::Timeout => break,
                RecvAckEvent::PeerDisconnected => return Ok(()),
                RecvAckEvent::Ack {
                    session_id,
                    lease_id,
                } => {
                    helper.leases.release(session_id, lease_id);
                }
            }
        }
        if helper.closing && helper.leases.in_flight() == 0 {
            send_report(
                &mut output,
                &Report::Closed {
                    session: helper.session,
                },
            )?;
            return Ok(());
        }
        if let Some(player) = &mut helper.player {
            player.check_error()?;
            let position = player.position();
            let state = if player.playing() {
                PlayState::Playing
            } else if player
                .info()
                .duration
                .is_some_and(|end| position >= end - 0.02)
            {
                PlayState::Ended
            } else {
                PlayState::Paused
            };
            if state != last_state {
                send_report(
                    &mut output,
                    &Report::State {
                        session: helper.session,
                        state,
                    },
                )?;
                last_state = state;
            }
            if helper.leases.has_capacity()
                && let Some(frame) = player.frame()
            {
                let info = player.info();
                let lease_id = helper
                    .leases
                    .try_acquire(helper.session, frame.clone())
                    .map_err(|_full| io::Error::other("video lease budget exhausted"))?;
                channel.send_surface_frame(
                    FrameMeta {
                        session_id: helper.session,
                        lease_id,
                        width: info.width,
                        height: info.height,
                        pixel_format: u32::from_be_bytes(*b"BGRA"),
                        position,
                        reserved: 0,
                    },
                    &frame,
                    IPC_WAIT,
                )?;
            }
            if heartbeat.elapsed() >= Duration::from_millis(250) {
                send_report(
                    &mut output,
                    &Report::Position {
                        session: helper.session,
                        position,
                    },
                )?;
                heartbeat = Instant::now();
            }
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(not(test))]
#[derive(Default)]
struct Helper {
    player: Option<Player>,
    leases: FrameLeaseArena,
    session: u64,
    closing: bool,
}
#[cfg(not(test))]
impl Helper {
    fn apply(&mut self, command: Command, output: &mut impl Write) -> io::Result<()> {
        if self.closing {
            return Ok(());
        }
        match command {
            Command::Open {
                session: id,
                path,
                max_width,
                max_height,
                ..
            } if self.player.is_none() && self.session == 0 && id != 0 => {
                self.session = id;
                if let Ok(opened) = Player::open(&path, max_width, max_height) {
                    let info = opened.info();
                    send_report(
                        output,
                        &Report::Opened {
                            session: self.session,
                            width: info.width,
                            height: info.height,
                            duration: info.duration,
                            has_audio: info.has_audio,
                            handles: if info.width == 0 {
                                vec![]
                            } else {
                                vec![self.session]
                            },
                            adapter: 0,
                        },
                    )?;
                    self.player = Some(opened);
                } else {
                    send_report(
                        output,
                        &Report::Error {
                            session: self.session,
                            text: "native media could not be opened".into(),
                        },
                    )?;
                    self.closing = true;
                    return Ok(());
                }
            }
            Command::Close => {
                self.player = None;
                self.closing = true;
            }
            command => {
                if let Some(player) = &mut self.player {
                    match command {
                        Command::Play => player.play(),
                        Command::Pause => player.pause(),
                        Command::Seek { seconds } => player.seek(seconds),
                        Command::Volume { level } => player.set_volume(level),
                        Command::Mute { muted } => player.set_muted(muted),
                        Command::Open { .. } | Command::Close => {}
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(not(test))]
fn connect_parent() -> io::Result<ChildChannel> {
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    if line.len() > 4096 {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    let handshake: Handshake = serde_json::from_str(&line)?;
    let parent = arke_platform::macos::video::mach_ipc::parent_identity().pid;
    if parent != handshake.parent_pid {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    let channel = ChildChannel::connect(
        &handshake.service,
        handshake.nonce,
        PeerIdentity {
            pid: parent,
            euid: current_identity().euid,
        },
        OPEN_TIMEOUT,
    )?;
    Ok(channel)
}

#[cfg(not(test))]
fn helper_commands() -> flume::Receiver<Command> {
    let (tx, commands) = flume::bounded(64);
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if line.len() > 64 * 1024 {
                break;
            }
            if let Some(command) = decode::<Command>(&line)
                && tx.send(command).is_err()
            {
                break;
            }
        }
        // A stuck decoder cannot orphan a helper after the owning process exits.
        std::thread::sleep(Duration::from_secs(2));
        std::process::exit(0);
    });
    commands
}

#[cfg(not(test))]
impl Drop for Helper {
    fn drop(&mut self) {
        if self.leases.in_flight() != 0 {
            // Port loss does not prove consumer GPU completion. End all producer threads before
            // native destructors can return leased buffers to a live decoder pool.
            std::process::exit(1);
        }
    }
}
