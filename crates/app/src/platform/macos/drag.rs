use std::path::{Component, PathBuf};

use gpui::{App, ExternalDragPayload, FileDragPaths};

use crate::platform::DropEffect;

pub(crate) fn file_drag_payload(
    entries: Vec<(PathBuf, bool)>,
    cx: &App,
) -> Option<ExternalDragPayload> {
    if cx.has_global::<crate::explorer::RightDrag>()
        || cx.has_global::<crate::touch_hold::TouchPress>()
        || entries.is_empty()
        || entries.iter().any(|(path, _)| {
            !path.is_absolute()
                || arke_core::remote::is_remote(path)
                || path.as_os_str().as_encoded_bytes().contains(&0)
                || path.components().any(|part| part == Component::ParentDir)
        })
    {
        return None;
    }
    Some(ExternalDragPayload::Files(FileDragPaths::new(entries)))
}

pub(crate) const fn drop_allows(effect: DropEffect) -> bool {
    matches!(effect, DropEffect::Copy)
}

pub(crate) fn show_drop_effect(effect: Option<DropEffect>) {
    gpui_macos::set_file_drop_acceptance(matches!(effect, Some(DropEffect::Copy)));
}
