// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A pasteboard owner isolated from the app's main thread. Path-only consumers request real files.

use std::io::{self, Read as _, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread as _, DeclaredClass as _, define_class, msg_send};
use objc2_app_kit::{
    NSPasteboard, NSPasteboardItem, NSPasteboardItemDataProvider, NSPasteboardType,
    NSPasteboardTypeFileURL, NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSDate, NSObject, NSObjectProtocol, NSRunLoop, NSString, NSURL};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

/// Private entry point used by the isolated native pasteboard owner.
pub const HOST_ARG: &str = "--macos-file-handoff-host";
const MAX_MANIFEST: usize = 16 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
/// One existing local path or an owned destination to materialize when requested.
pub struct OfferedFile {
    /// Existing source, or exclusively owned staging destination.
    pub path: PathBuf,
    /// True only when the file is already available without a remote transfer.
    pub ready: bool,
}

struct HandoffHost(std::process::Child);

impl Drop for HandoffHost {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    files: Vec<OfferedFile>,
    board: Option<String>,
}

/// Publishes descriptors immediately. The background server invokes `materialize` only on demand.
/// The helper owns synchronous pasteboard IPC, so a slow remote read cannot block the app UI.
pub fn publish(
    executable: &Path,
    files: Vec<OfferedFile>,
    board: Option<String>,
    materialize: impl Fn(usize) -> io::Result<()> + Send + 'static,
) -> io::Result<u32> {
    validate_files(&files)?;
    let manifest = serde_json::to_vec(&Manifest { files, board })?;
    if manifest.len() > MAX_MANIFEST {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let directory = tempfile::Builder::new().prefix("arkex-clip-").tempdir()?;
    let socket = directory.path().join("rpc");
    let listener = UnixListener::bind(&socket)?;
    listener.set_nonblocking(true)?;
    let child = HandoffHost(
        Command::new(executable)
            .arg(HOST_ARG)
            .arg(&socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let pid = child.0.id();
    let (send, receive) = flume::bounded(1);
    let task = std::thread::Builder::new()
        .name("remote clipboard files".into())
        .spawn(move || {
            let _directory = directory;
            let connected = accept_child(&listener, pid);
            let Ok(mut stream) = connected else {
                let _ = send.send(Err(io::Error::other("File handoff host did not connect")));
                return;
            };
            let started = (|| {
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(Duration::from_secs(10)))?;
                stream.write_all(&(manifest.len() as u32).to_le_bytes())?;
                stream.write_all(&manifest)?;
                let mut sequence = [0; 4];
                stream.read_exact(&mut sequence)?;
                stream.set_read_timeout(None)?;
                Ok(u32::from_le_bytes(sequence))
            })();
            let ready = started.is_ok();
            let _ = send.send(started);
            if ready {
                let mut request = [0; 8];
                while stream.read_exact(&mut request).is_ok() {
                    let index = usize::try_from(u64::from_le_bytes(request)).ok();
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        index
                            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
                            .and_then(&materialize)
                    }))
                    .unwrap_or_else(|_| Err(io::Error::other("File handoff worker failed")));
                    if stream.write_all(&[u8::from(result.is_ok())]).is_err() {
                        break;
                    }
                }
            }
            drop(child);
        });
    task?;
    receive
        .recv_timeout(Duration::from_secs(12))
        .map_err(|error| io::Error::new(io::ErrorKind::TimedOut, error))?
}

fn accept_child(listener: &UnixListener, pid: u32) -> io::Result<UnixStream> {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match listener.accept() {
            Ok((stream, _)) if peer_pid(&stream)? == pid => return Ok(stream),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error),
        }
    }
}

fn peer_pid(stream: &UnixStream) -> io::Result<u32> {
    let mut pid: libc::pid_t = 0;
    let mut size = u32::try_from(std::mem::size_of_val(&pid)).map_err(io::Error::other)?;
    // SAFETY: Darwin LOCAL_PEERPID returns one pid_t into the sized live buffer.
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&raw mut pid).cast(),
            &raw mut size,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    u32::try_from(pid).map_err(|error| io::Error::new(io::ErrorKind::PermissionDenied, error))
}

fn validate_files(files: &[OfferedFile]) -> io::Result<()> {
    if files.is_empty() || files.len() > 4096 || files.iter().any(|file| !file.path.is_absolute()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

struct ProviderState {
    channel: Arc<Mutex<UnixStream>>,
    index: usize,
    path: PathBuf,
    ready: std::sync::atomic::AtomicBool,
}

define_class!(
    // SAFETY: NSObject has no subclass invariants; AppKit invokes this host's provider on main.
    #[unsafe(super(NSObject))]
    #[ivars = ProviderState]
    struct FileProvider;
    unsafe impl NSObjectProtocol for FileProvider {}
    unsafe impl NSPasteboardItemDataProvider for FileProvider {
        #[unsafe(method(pasteboard:item:provideDataForType:))]
        fn provide(
            &self,
            _board: Option<&NSPasteboard>,
            item: &NSPasteboardItem,
            kind: &NSPasteboardType,
        ) {
            let state = self.ivars();
            if !state.ready.load(std::sync::atomic::Ordering::Acquire) {
                let mut channel = state.channel.lock();
                let mut answer = [0];
                if channel
                    .write_all(&(state.index as u64).to_le_bytes())
                    .is_err()
                    || channel.read_exact(&mut answer).is_err()
                    || answer[0] != 1
                {
                    return;
                }
                drop(channel);
                state
                    .ready
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            if let Some(url) = NSURL::from_file_path(&state.path)
                && let Some(text) = url.absoluteString()
            {
                item.setString_forType(&text, kind);
            }
        }
    }
);

/// Runs before application/GPUI initialization in the dedicated child process.
pub fn run_host(socket: &Path) -> io::Result<()> {
    let mut stream = UnixStream::connect(socket)?;
    let peer = peer_pid(&stream)?;
    // SAFETY: getppid only observes this process's parent identity.
    if peer != unsafe { libc::getppid() }.cast_unsigned() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > MAX_MANIFEST {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes)?;
    let manifest: Manifest = serde_json::from_slice(&bytes)?;
    validate_files(&manifest.files)?;
    stream.set_read_timeout(Some(Duration::from_mins(30)))?;
    let channel = Arc::new(Mutex::new(stream));
    autoreleasepool(|_| {
        let board = manifest
            .board
            .as_ref()
            .map_or_else(NSPasteboard::generalPasteboard, |name| {
                NSPasteboard::pasteboardWithName(&NSString::from_str(name))
            });
        // SAFETY: AppKit exports this immutable, process-lifetime type identifier.
        let file_type = unsafe { NSPasteboardTypeFileURL };
        let mut providers = Vec::new();
        let mut items = Vec::new();
        for (index, file) in manifest.files.into_iter().enumerate() {
            let allocated = FileProvider::alloc().set_ivars(ProviderState {
                channel: Arc::clone(&channel),
                index,
                path: file.path,
                ready: std::sync::atomic::AtomicBool::new(file.ready),
            });
            // SAFETY: superclass initialization preserves the declared Rust ivars.
            let provider: Retained<FileProvider> = unsafe { msg_send![super(allocated), init] };
            let item = NSPasteboardItem::new();
            if !item.setDataProvider_forTypes(
                ProtocolObject::from_ref(&*provider),
                &NSArray::from_slice(&[file_type]),
            ) {
                return Err(io::Error::other(
                    "Could not register the file pasteboard provider",
                ));
            }
            providers.push(provider);
            items.push(item);
        }
        let writing: Vec<_> = items
            .iter()
            .map(|item| ProtocolObject::<dyn NSPasteboardWriting>::from_ref(&**item))
            .collect();
        let generation = board.clearContents();
        if !board.writeObjects(&NSArray::from_slice(&writing)) || board.changeCount() != generation
        {
            return Err(io::Error::other("Clipboard changed while publishing files"));
        }
        channel
            .lock()
            .write_all(&(generation as u32).to_le_bytes())?;
        while board.changeCount() == generation
            && super::process_running(peer)
            && channel_alive(&channel.lock())
        {
            autoreleasepool(|_| {
                NSRunLoop::currentRunLoop()
                    .runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.25));
            });
        }
        drop(providers);
        Ok(())
    })
}

fn channel_alive(channel: &UnixStream) -> bool {
    let mut byte = 0u8;
    // SAFETY: the one-byte buffer is writable; nonblocking peek observes EOF without consuming RPC data.
    let read = unsafe {
        libc::recv(
            channel.as_raw_fd(),
            (&raw mut byte).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    read > 0 || (read < 0 && std::io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_bounded_absolute_file_manifests_are_accepted() {
        assert!(validate_files(&[]).is_err());
        assert!(
            validate_files(&[OfferedFile {
                path: "relative".into(),
                ready: false
            }])
            .is_err()
        );
        assert!(
            validate_files(&[OfferedFile {
                path: "/tmp/owned/file".into(),
                ready: false
            }])
            .is_ok()
        );
    }
}
