//! Main-thread native decoder, private Mach transport, and headless Metal regression verification.
fn main() {
    #[cfg(target_os = "macos")]
    arke_app::verify_video_for_test();
}
