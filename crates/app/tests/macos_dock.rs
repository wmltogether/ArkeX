// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Main-thread integration test for macOS Dock tile progress overlay and indeterminate animation.
//!
//! Uses `harness = false` so `main()` executes on OS thread 0 (`MainThreadMarker::new().is_some()`)
//! without launching an `NSApplication` or modifying any user settings.

fn main() {
    #[cfg(target_os = "macos")]
    arke_app::verify_dock_overlay_for_test();
}
