// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Current-user process commands; persistent launchd registration belongs to the app.

use std::io::{self, Write as _};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{Config, client, server::Server};

/// Runs a current-user service command, from the app or the standalone binary.
pub fn run(args: Vec<String>, _prefix: Option<&'static str>) -> ExitCode {
    let result = match args.first().map(String::as_str) {
        Some("run" | "console") if args.len() == 1 => serve(),
        Some("status") if args.len() == 1 => {
            if client::running() {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "the current-user index process is not running",
                ))
            }
        }
        Some("install" | "uninstall") => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Use ArkeX Settings to manage the current-user launchd service",
        )),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: arkex-indexd run | status",
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr(), "arkex-indexd: {error}");
            ExitCode::FAILURE
        }
    }
}

fn serve() -> io::Result<()> {
    let mut set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: sigemptyset initializes the writable signal set.
    if unsafe { libc::sigemptyset(set.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: sigemptyset succeeded and initialized the set.
    let mut set = unsafe { set.assume_init() };
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: set is initialized and each signal is valid.
        if unsafe { libc::sigaddset(&raw mut set, signal) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    // SAFETY: set is initialized; no previous signal mask is requested.
    let blocked =
        unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut()) };
    if blocked != 0 {
        return Err(io::Error::from_raw_os_error(blocked));
    }
    let server = Server::bind(Config::current()?)?;
    let stopped = std::sync::Arc::new(AtomicBool::new(false));
    let signal = std::sync::Arc::clone(&stopped);
    std::thread::Builder::new()
        .name("indexd-signal".into())
        .spawn(move || {
            let mut received = 0;
            // SAFETY: set is initialized and received is writable storage for the selected signal.
            let waited = unsafe { libc::sigwait(&raw const set, &raw mut received) };
            if waited == 0 {
                signal.store(true, Ordering::Release);
            }
        })?;
    server.serve_until(&stopped)
}
