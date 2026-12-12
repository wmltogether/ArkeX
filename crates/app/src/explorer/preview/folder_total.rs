//! The total size of the folder the preview shows: everything inside it, worked out in the
//! background for that one folder only, whatever the "Calculate folder sizes" setting says (the
//! list's sizes are for its own rows; this is one folder the user asked about by selecting it).
//!
//! The walk starts when the folder's contents arrive and stops as soon as the preview moves to
//! another item or goes. Meanwhile the details say "Calculating…". It is the list's own walk
//! (`explorer/sizes.rs`): a size computed there in the last few minutes is used at once, and what
//! this finds on the way is kept for the list.

use std::sync::Arc;

use super::super::AppEvent;
use super::super::sizes::{Total, TotalWalk};
use super::{PreviewBody, PreviewPane};

/// The size being worked out for the folder on screen, and the walk doing it.
#[derive(Default)]
pub(super) struct FolderTotal {
    /// The read of the folder this belongs to (`Previewer::generation` when it started).
    generation: u64,
    total: Option<Total>,
    /// Stops the walk when dropped.
    walk: Option<TotalWalk>,
}

impl PreviewPane {
    /// The folder's contents arrived: starts working out its size.
    pub(super) fn start_folder_total(&mut self, cx: &mut gpui::Context<Self>) {
        let Some(preview) = self
            .preview
            .as_ref()
            .filter(|p| matches!(p.body, PreviewBody::Folder { .. }))
        else {
            return;
        };
        let generation = self.previewer.generation;
        let tx = self.events_tx.clone();
        let walk = TotalWalk::start(
            preview.path.clone(),
            self.services
                .shell
                .folder_size_fs(Arc::clone(&self.services.fs)),
            cx,
            move |bytes| {
                let _ = tx.send(AppEvent::PreviewFolderTotal { generation, bytes });
            },
        );
        // Replacing the old state stops its walk.
        self.previewer.folder_total = FolderTotal {
            generation,
            total: Some(Total::Calculating),
            walk: Some(walk),
        };
    }

    /// The walk finished (`None`: the folder couldn't be read).
    pub(in crate::explorer) fn handle_folder_total(
        &mut self,
        generation: u64,
        bytes: Option<u64>,
        cx: &mut gpui::Context<Self>,
    ) {
        let state = &mut self.previewer.folder_total;
        if generation != self.previewer.generation
            || state.generation != generation
            || state.walk.is_none()
        {
            return;
        }
        let bytes = bytes.filter(|_| !state.walk.as_ref().is_some_and(TotalWalk::is_cancelled));
        state.total = Some(Total::found(bytes));
        state.walk = None;
        cx.notify();
    }

    pub(in crate::explorer) fn invalidate_folder_total(&mut self, cx: &mut gpui::Context<Self>) {
        self.previewer.folder_total = FolderTotal {
            generation: self.previewer.generation,
            total: Some(Total::Unknown),
            walk: None,
        };
        cx.notify();
    }

    /// The folder on screen's total size, once its contents are in; `None` for anything else.
    pub(super) fn folder_total(&self) -> Option<Total> {
        let state = &self.previewer.folder_total;
        if state.generation == self.previewer.generation
            && self
                .preview
                .as_ref()
                .is_some_and(|p| matches!(p.body, PreviewBody::Folder { .. }))
        {
            state.total
        } else {
            None
        }
    }
}

impl super::pane::Previewer {
    /// Stops working out a folder's size, and forgets it.
    pub(super) fn stop_folder_total(&mut self) {
        self.folder_total = FolderTotal::default();
    }
}
