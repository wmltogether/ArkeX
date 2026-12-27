// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{AnyWindowHandle, AsyncApp};

use crate::shell::{Shell, ShellError};

#[derive(Clone, Copy)]
pub(crate) enum ApplicationAction {
    Open,
    SetDefault,
}

pub(crate) enum ApplicationSelection {
    Cancelled,
    #[cfg(target_os = "macos")]
    Picked(PathBuf),
    #[cfg(not(target_os = "macos"))]
    Completed(Option<String>),
}

pub(crate) async fn select_application(
    shell: Arc<dyn Shell>,
    path: PathBuf,
    action: ApplicationAction,
    title: String,
    owner: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<ApplicationSelection, ShellError> {
    if arke_core::site::off_disk(&path) {
        return Err(ShellError::NotOnRemote);
    }
    #[cfg(target_os = "macos")]
    {
        let _ = action;
        #[cfg(not(test))]
        let _ = shell;
        let selected = super::macos::picker::pick_application(
            #[cfg(test)]
            shell,
            title,
            owner,
            cx,
        )
        .await?;
        Ok(selected.map_or(
            ApplicationSelection::Cancelled,
            ApplicationSelection::Picked,
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = title;
        let Ok(native_owner) = owner.update(cx, |_, window, _| crate::shell::window_ref(window))
        else {
            return Ok(ApplicationSelection::Cancelled);
        };
        let (sender, receiver) = flume::bounded(1);
        super::spawn_thread("application-dialog", move || {
            let result = match action {
                ApplicationAction::Open => shell.choose_app(&path, native_owner),
                ApplicationAction::SetDefault => shell.set_default_app(&path, native_owner),
            }
            .map(|()| ApplicationSelection::Completed(shell.default_app(&path)));
            let _ = sender.send(result);
        });
        receiver.recv_async().await.map_err(|error| {
            ShellError::Io(std::io::Error::new(std::io::ErrorKind::BrokenPipe, error))
        })?
    }
}
