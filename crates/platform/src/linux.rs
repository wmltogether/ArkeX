// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Linux's own part of the platform layer: what is ported so far. The app takes the stand-ins of
//! systems ArkeX isn't ported to for the rest (`crates/app/src/platform/unported`).

pub mod admin;
pub mod apps;
pub mod bookmarks;
pub mod clipboard;
pub mod desktop;
pub mod desktop_entry;
pub mod disks;
pub use udisks::disk_tools;
pub mod env;
pub mod ffprobe;
pub mod file_actions;
pub mod file_chooser;
pub mod file_details;
pub mod file_manager;
pub mod file_manager_service;
pub mod file_ops;
pub mod folder_handler;
pub mod gettext;
pub mod gvfs_devices;
pub mod http;
pub mod icons;
pub mod instance;
pub mod links;
pub mod locale;
pub mod mime;
pub mod mount_watch;
pub mod mounts;
pub mod open_files;
pub mod open_with_chooser;
pub mod os_release;
pub mod pdf;
pub mod permissions;
pub mod recent;
pub mod secrets;
pub mod smb;
pub mod system;
pub mod tag_mark;
pub mod templates;
pub mod terminal;
pub mod thumbnailer;
pub mod trash;
pub mod tray;
pub mod udisks;
pub mod uri;
pub mod user_dirs;
pub mod x11_windows;
pub mod xdg;

pub use crate::http::dav;

/// ArkeX's application id (reverse DNS, as freedesktop.org names apps): its windows' app id on
/// Wayland and the name of its desktop entry, [`DESKTOP_ID`].
pub const APP_ID: &str = "com.arkex.app";

/// ArkeX's desktop file id: its entry in `~/.local/share/applications`, which `mimeapps.list`
/// names when ArkeX opens folders (`folder_handler.rs`).
pub const DESKTOP_ID: &str = "com.arkex.app.desktop";
