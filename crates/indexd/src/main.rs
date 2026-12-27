// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! `arkex-indexd`: standalone binary for the background service, for development. Release
//! builds run the service as `arkex --indexd` on Windows, Linux and macOS (see `cli::run`).

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
use std::process::ExitCode;

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn main() -> ExitCode {
    // `args_os`: `std::env::args` panics on an argument that isn't valid Unicode.
    arke_indexd::cli::run(
        std::env::args_os()
            .skip(1)
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect(),
        None,
    )
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn main() -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "The ArkeX index service is only available on Windows, Linux and macOS",
    ))
}
