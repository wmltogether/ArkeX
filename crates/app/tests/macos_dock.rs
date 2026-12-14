//! Main-thread integration test for macOS Dock tile progress overlay and indeterminate animation.
//!
//! Uses `harness = false` so `main()` executes on OS thread 0 (`MainThreadMarker::new().is_some()`)
//! without launching an `NSApplication` or modifying any user settings.

fn main() {
    #[cfg(target_os = "macos")]
    arke_app::verify_dock_overlay_for_test();
}
