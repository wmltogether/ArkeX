//! macOS out-of-process video transport primitives: isolated Mach IOSurface IPC and bounded
//! producer-side `CVPixelBuffer` lease management.

pub mod lease;
pub mod mach_ipc;

pub mod player;
