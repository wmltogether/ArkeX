//! Same-user client for the macOS process-local journal and filtered home listing.

use std::io;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arke_core::journal::{Cursor, Journal, JournalCallback, JournalEvent, ListSink};

use super::{Config, uid, verify_peer};
use crate::proto::{self, Reply, Request, VERSION};

const TIMEOUT: Duration = Duration::from_secs(15);

/// Whether the same-user process answers the protocol handshake.
pub fn running() -> bool {
    ServiceJournal::new().available()
}

/// The macOS service's ephemeral change journal. A daemon restart invalidates every cursor.
#[derive(Clone, Debug)]
pub struct ServiceJournal {
    socket: Option<PathBuf>,
    background: bool,
}

impl Default for ServiceJournal {
    fn default() -> Self {
        Self::new()
    }
}

impl ServiceJournal {
    /// Connects to the current user's private endpoint without starting a process.
    pub fn new() -> Self {
        Self {
            socket: Config::current().ok().map(|config| config.socket),
            background: false,
        }
    }

    /// Selects a private endpoint explicitly (embedding and disposable fixtures).
    pub fn at(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: Some(socket.into()),
            background: false,
        }
    }

    /// Records the listing priority request using the existing protocol field.
    #[must_use]
    pub const fn background(mut self, on: bool) -> Self {
        self.background = on;
        self
    }

    /// Checks IPC ownership, peer credentials and the protocol handshake.
    pub fn available(&self) -> bool {
        self.session().is_ok()
    }

    fn session(&self) -> io::Result<UnixStream> {
        self.session_with(|_| Ok(()))
    }

    fn session_with(
        &self,
        connected: impl FnOnce(&UnixStream) -> io::Result<()>,
    ) -> io::Result<UnixStream> {
        let socket = self.socket.as_ref().ok_or(io::ErrorKind::NotFound)?;
        let directory =
            std::fs::symlink_metadata(socket.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let metadata = std::fs::symlink_metadata(socket)?;
        if !directory.is_dir()
            || directory.uid() != uid()
            || directory.mode() & 0o077 != 0
            || !metadata.file_type().is_socket()
            || metadata.uid() != uid()
            || metadata.mode() & 0o077 != 0
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut stream = UnixStream::connect(socket)?;
        connected(&stream)?;
        verify_peer(&stream)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        send(&mut stream, &Request::Hello { version: VERSION })?;
        match receive(&mut stream)? {
            Reply::Hello { version: VERSION } => Ok(stream),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

fn send(stream: &mut UnixStream, request: &Request) -> io::Result<()> {
    proto::write_frame(stream, &request.encode())
}

fn receive(stream: &mut UnixStream) -> io::Result<Reply> {
    Reply::decode(&proto::read_frame(stream)?).ok_or_else(|| io::ErrorKind::InvalidData.into())
}

impl Journal for ServiceJournal {
    fn cursor(&self, root: &Path) -> Option<Cursor> {
        let mut stream = self.session().ok()?;
        send(
            &mut stream,
            &Request::Cursor {
                root: root.to_path_buf(),
            },
        )
        .ok()?;
        match receive(&mut stream).ok()? {
            Reply::Cursor(cursor) => cursor,
            _ => None,
        }
    }

    fn list(&self, root: &Path, sink: ListSink) -> io::Result<()> {
        if !sink(Vec::new()) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let shutdown = Arc::new(parking_lot::Mutex::new(None::<UnixStream>));
        let cancelled = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&shutdown);
        let signal = Arc::clone(&cancelled);
        let client = self.clone();
        let request = Request::List {
            root: root.to_path_buf(),
            background: self.background,
        };
        let (send, receive) = std::sync::mpsc::sync_channel(4);
        let worker = std::thread::Builder::new()
            .name("indexd-list".into())
            .spawn(move || {
                let session = client.session_with(|stream| {
                    let mut socket = observed.lock();
                    if signal.load(Ordering::Acquire) {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    *socket = Some(stream.try_clone()?);
                    drop(socket);
                    Ok(())
                });
                let mut stream = match session {
                    Ok(stream) => stream,
                    Err(error) => {
                        let _ = send.send(Err(error));
                        return;
                    }
                };
                if let Err(error) = self::send(&mut stream, &request) {
                    let _ = send.send(Err(error));
                    return;
                }
                loop {
                    let result = self::receive(&mut stream);
                    let done = !matches!(result, Ok(Reply::Listing(_)));
                    if send.send(result).is_err() || done {
                        return;
                    }
                }
            })?;
        let result = loop {
            match receive.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(Reply::Listing(batch))) => {
                    if !sink(batch) {
                        break Err(io::ErrorKind::Interrupted.into());
                    }
                }
                Ok(Ok(Reply::ListDone)) => break Ok(()),
                Ok(Ok(Reply::ListFailed(message))) => break Err(io::Error::other(message)),
                Ok(Err(error)) => break Err(error),
                Ok(Ok(_)) => break Err(io::ErrorKind::InvalidData.into()),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if !sink(Vec::new()) {
                        break Err(io::ErrorKind::Interrupted.into());
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    break Err(io::ErrorKind::UnexpectedEof.into());
                }
            }
        };
        drop(receive);
        cancelled.store(true, Ordering::Release);
        let connected = shutdown.lock().take();
        if let Some(stream) = connected {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        let _ = worker.join();
        result
    }

    fn follow(
        &self,
        root: &Path,
        from: Cursor,
        on_event: JournalCallback,
    ) -> io::Result<Box<dyn Send>> {
        let mut stream = self.session()?;
        send(
            &mut stream,
            &Request::Follow {
                root: root.to_path_buf(),
                from,
            },
        )?;
        let stopped = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&stopped);
        let shutdown = stream.try_clone()?;
        let worker = std::thread::Builder::new()
            .name("indexd-follow".into())
            .spawn(move || {
                loop {
                    let reply = receive(&mut stream);
                    if signal.load(Ordering::Acquire) {
                        return;
                    }
                    let (event, done) = match reply {
                        Ok(Reply::Changes { changes, cursor }) => {
                            (JournalEvent::Changed { changes, cursor }, false)
                        }
                        Ok(Reply::CaughtUp) => (JournalEvent::CaughtUp, false),
                        Ok(Reply::Ping) => continue,
                        Ok(_) => (JournalEvent::Lost, true),
                        Err(_) => (JournalEvent::Disconnected, true),
                    };
                    on_event(event);
                    if done {
                        return;
                    }
                }
            })?;
        Ok(Box::new(FollowGuard {
            stream: shutdown,
            stopped,
            worker: Some(worker),
        }))
    }
}

struct FollowGuard {
    stream: UnixStream,
    stopped: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for FollowGuard {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        if let Some(worker) = self.worker.take()
            && worker.thread().id() != std::thread::current().id()
        {
            let _ = worker.join();
        }
    }
}
