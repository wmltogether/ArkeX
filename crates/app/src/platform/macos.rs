// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::path::{Component, Path};

pub(super) mod app_menu;
mod clipboard;
pub(crate) mod dock;
pub(super) mod drag;
pub(crate) mod external_search;
pub(super) mod finder_service;
pub(super) mod index_service;
pub(super) mod material;
pub(super) mod picker;
pub(super) mod preferences;
mod shell;
pub(crate) mod sys;
pub(crate) mod system_info;
pub(crate) mod update;
pub(crate) mod video;

mod virtual_drop;
pub(crate) use super::unported::{takeover, tray};
pub(crate) use clipboard::{FileClipboardRevision, observe_clipboard, run_file_handoff_host};
pub(crate) use shell::MacShell as SystemShell;
pub(crate) use video::SharedTexture;
pub(crate) use virtual_drop::VirtualDrop;

fn is_local_path(path: &Path) -> bool {
    path.is_absolute()
        && !path.as_os_str().as_encoded_bytes().contains(&0)
        && !path.components().any(|part| part == Component::ParentDir)
        && !arke_core::site::off_disk(path)
}
