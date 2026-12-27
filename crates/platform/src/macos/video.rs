// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! macOS out-of-process video transport primitives: isolated Mach IOSurface IPC and bounded
//! producer-side `CVPixelBuffer` lease management.

pub mod lease;
pub mod mach_ipc;

pub mod player;
