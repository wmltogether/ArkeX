use std::path::{Component, Path};

pub(super) mod app_menu;
pub(super) mod application;
mod clipboard;
pub(super) mod drag;
pub(super) mod finder_service;
pub(super) mod finder_shelf;
pub(super) mod index_service;
pub(super) mod material;
pub(super) mod picker;
mod shell;
pub(crate) mod sys;
pub(crate) mod update;

pub(crate) use super::unported::{SharedTexture, VirtualDrop};
pub(crate) use super::unported::{http, takeover, tray};
pub(crate) use clipboard::{FileClipboardRevision, observe_clipboard};
pub(crate) use shell::MacShell as SystemShell;

fn is_local_path(path: &Path) -> bool {
    path.is_absolute()
        && !path.as_os_str().as_encoded_bytes().contains(&0)
        && !path.components().any(|part| part == Component::ParentDir)
        && !arke_core::remote::is_remote(path)
}
