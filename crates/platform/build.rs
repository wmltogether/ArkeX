// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Builds the macOS SDK descriptor shim and delay-loads optional Windows DLLs in test binaries.
//!
//! `windows/dll.rs` turns a feature off when its DLL is missing, and its tests check that the gated
//! code never loads the DLL. That only means something when the DLL is delay-loaded, as it is in
//! `arke.exe` (`crates/app/build.rs`, whose list this is part of). Link arguments apply to the
//! package that sets them, so the app's don't reach this crate's tests; nothing else of this crate
//! is linked here.

/// The DLLs `windows/dll.rs::system_dll` checks for; keep them in the app's list too.
const DELAY_LOADED: &[&str] = &[
    "cldapi.dll",
    "winhttp.dll",
    "rstrtmgr.dll",
    "netapi32.dll",
    "mpr.dll",
];

fn main() {
    // Native source inputs are declared below, so unrelated crate edits do not rebuild the shim.
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/macos/open_files.c");
        cc::Build::new()
            .file("src/macos/open_files.c")
            .flag("-std=c11")
            .warnings_into_errors(true)
            .compile("arkex_open_files");
        println!("cargo:rustc-link-lib=proc");
        println!("cargo:rerun-if-changed=src/macos/portable/recovery.c");
        cc::Build::new()
            .file("src/macos/portable/recovery.c")
            .flag("-std=c11")
            .warnings_into_errors(true)
            .compile("arkex_mtp_recovery");
        println!("cargo:rerun-if-changed=src/macos/portable/image_capture.m");
        println!("cargo:rerun-if-changed=src/macos/portable/image_capture.h");
        cc::Build::new()
            .file("src/macos/portable/image_capture.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .warnings_into_errors(true)
            .compile("arkex_mtp_image_capture");
        println!("cargo:rustc-link-lib=framework=Foundation");
        println!("cargo:rustc-link-lib=framework=ImageCaptureCore");
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    for dll in DELAY_LOADED {
        println!("cargo:rustc-link-arg=/DELAYLOAD:{dll}");
    }
    println!("cargo:rustc-link-arg=delayimp.lib");
}
