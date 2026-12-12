use std::sync::Arc;

use gpui::{AnyWindowHandle, AsyncApp};

use crate::platform::application::ApplicationSelection;
use crate::shell::{Shell, ShellError};

pub(crate) async fn select(
    shell: Arc<dyn Shell>,
    title: String,
    owner: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<ApplicationSelection, ShellError> {
    let request = super::picker::application_request(title);
    let selected = pick_application(shell, request, owner, cx).await?;
    Ok(selected.map_or(
        ApplicationSelection::Cancelled,
        ApplicationSelection::Picked,
    ))
}

#[cfg(not(test))]
async fn pick_application(
    _shell: Arc<dyn Shell>,
    request: crate::shell::PickRequest,
    owner: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<Option<std::path::PathBuf>, ShellError> {
    super::picker::pick_file(&request, owner, cx)
        .await
        .map_err(ShellError::from)
}

#[cfg(test)]
async fn pick_application(
    shell: Arc<dyn Shell>,
    request: crate::shell::PickRequest,
    owner: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<Option<std::path::PathBuf>, ShellError> {
    let native_owner = owner
        .update(cx, |_, window, _| crate::shell::window_ref(window))
        .map_err(|error| {
            ShellError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, error))
        })?;
    let (sender, receiver) = flume::bounded(1);
    crate::platform::spawn_thread("application-picker", move || {
        let _ = sender.send(shell.pick_file(&request, native_owner));
    });
    receiver.recv_async().await.map_err(|error| {
        ShellError::Io(std::io::Error::new(std::io::ErrorKind::BrokenPipe, error))
    })?
}
