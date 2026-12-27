// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke's optional background service `arkex-indexd`, plus the parts Arke itself uses (protocol,
//! client).
//!
//! The protocol does not require a native service. Windows, Linux and macOS provide service
//! entry points through `cli::run`: release builds run the service as
//! `arkex --indexd <command>`, and development can use the standalone `arkex-indexd`.
//!
//! - Windows: reads the NTFS USN journal and MFT; a demand-started system service, reached over
//!   a named pipe.
//! - Linux: follows whole file systems with fanotify and keeps its own journal of what changed
//!   (`linux`); a systemd service that runs from boot, reached over a Unix socket.
//! - macOS: a current-user process lists the visible home tree and keeps a bounded in-memory
//!   change journal from FSEvents. Its private Unix socket accepts only the same user. A process
//!   restart or lost watch coverage invalidates its cursors; there is no persistent replay.

#![cfg_attr(
    test,
    expect(clippy::unwrap_used, reason = "a failing test should stop right there")
)]
#![cfg_attr(
    all(test, any(windows, target_os = "linux")),
    expect(clippy::panic, reason = "a failing test should stop right there")
)]
#![cfg_attr(
    all(test, windows),
    expect(clippy::expect_used, reason = "a failing test should stop right there")
)]

pub mod proto;

#[cfg(windows)]
mod changes;
#[cfg(windows)]
pub mod cli;
#[cfg(windows)]
pub mod client;
#[cfg(windows)]
mod install;
#[cfg(windows)]
mod logger;
#[cfg(windows)]
mod mft;
#[cfg(windows)]
mod power;
#[cfg(windows)]
mod removal;
#[cfg(windows)]
pub mod sec;
#[cfg(windows)]
mod server;
#[cfg(windows)]
mod service;
#[cfg(windows)]
mod usn;

#[cfg(windows)]
pub use usn::journal_size;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub use linux::{cli, client};

#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "macos")]
pub use macos::{cli, client};
