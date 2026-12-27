// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Main-thread native decoder, private Mach transport, and headless Metal regression verification.
fn main() {
    #[cfg(target_os = "macos")]
    arke_app::verify_video_for_test();
}
