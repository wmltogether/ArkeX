// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Current-user macOS index process with a private socket and an in-memory change journal.

use std::io;
use std::os::fd::AsRawFd as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use arke_core::fs::macos::home_index_contains_lexically;

pub mod cli;
pub mod client;
mod journal;
pub mod server;

/// The authorized home directory and the private IPC endpoint of one service process.
#[derive(Clone, Debug)]
pub struct Config {
    home: PathBuf,
    canonical_home: PathBuf,
    socket: PathBuf,
    identity: (u64, u64),
}

impl Config {
    /// Uses the current process's home and ArkeX's per-user cache directory.
    pub fn current() -> io::Result<Self> {
        let home = std::env::home_dir()
            .filter(|home| home.is_absolute())
            .ok_or(io::ErrorKind::NotFound)?;
        let socket = home.join("Library/Caches/ArkeX/indexd/socket");
        Self::at(home, socket)
    }

    /// Selects an explicit current-user home and socket (embedding and disposable fixtures).
    pub fn at(home: PathBuf, socket: PathBuf) -> io::Result<Self> {
        if !home.is_absolute() || !socket.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // Darwin's sockaddr_un has 104 bytes for a NUL-terminated socket path.
        if socket.as_os_str().as_bytes().len() >= 104 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the private index socket path exceeds macOS's 103-byte limit",
            ));
        }
        let canonical_home = home.canonicalize()?;
        let metadata = std::fs::metadata(&home)?;
        if !metadata.is_dir() || metadata.uid() != uid() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Self {
            home,
            canonical_home,
            socket,
            identity: (metadata.dev(), metadata.ino()),
        })
    }

    /// Root authorized when the process was started.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Private socket used by the service and its clients.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    fn validate_root(&self, root: &Path) -> io::Result<()> {
        let metadata = std::fs::metadata(&self.home)?;
        if (metadata.dev(), metadata.ino()) != self.identity
            || self.home.canonicalize()? != self.canonical_home
            || !home_index_contains_lexically(&self.home, root)
            || !root.canonicalize()?.starts_with(&self.canonical_home)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        for ancestor in root.ancestors().take_while(|path| *path != self.home) {
            if std::fs::symlink_metadata(ancestor)?
                .file_type()
                .is_symlink()
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        Ok(())
    }
}

fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

fn verify_peer(stream: &UnixStream) -> io::Result<()> {
    let (mut user, mut group) = (0, 0);
    // SAFETY: stream owns an open socket and both output pointers are valid.
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &raw mut user, &raw mut group) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if user != uid() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}
