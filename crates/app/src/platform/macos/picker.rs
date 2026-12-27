// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::io;
use std::path::{Path, PathBuf};

use objc2::{Message as _, rc::Retained};
use objc2_app_kit::{NSModalResponse, NSModalResponseCancel, NSModalResponseOK};
use objc2_foundation::NSString;
use objc2_uniform_type_identifiers::{UTType, UTTypeApplicationBundle, UTTypeJSON};

use crate::shell::{PickRequest, ShellError};
use gpui::{AnyWindowHandle, AsyncApp};
#[cfg(test)]
use {crate::shell::Shell, std::sync::Arc};

#[cfg(not(test))]
use {
    block2::RcBlock,
    gpui::Window,
    objc2::{MainThreadMarker, class, msg_send},
    objc2_app_kit::{NSOpenPanel, NSSavePanel, NSView, NSWindow},
    objc2_foundation::{NSArray, NSURL},
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SaveRequest {
    pub(crate) title: String,
    pub(crate) prompt: Option<String>,
    pub(crate) suggested_name: String,
    pub(crate) extension: String,
    pub(crate) folder: Option<PathBuf>,
}

impl SaveRequest {
    pub(crate) fn settings_export(
        title: String,
        prompt: String,
        stem: &str,
        folder: Option<PathBuf>,
    ) -> Self {
        Self {
            title,
            prompt: Some(prompt),
            suggested_name: ensure_extension(stem, "json"),
            extension: "json".to_owned(),
            folder,
        }
    }
}

pub(crate) fn application_request(title: String) -> PickRequest {
    PickRequest {
        title,
        filter_name: String::new(),
        patterns: "*.app".to_owned(),
        folder: Some(PathBuf::from("/Applications")),
        folders: false,
    }
}

#[cfg(not(test))]
pub(crate) async fn pick_file(
    request: &PickRequest,
    owner: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> io::Result<Option<PathBuf>> {
    run_sheet(owner, cx, |window| begin_open_sheet(window, request)).await
}

#[cfg(not(test))]
pub(crate) async fn save_file(
    request: &SaveRequest,
    owner: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> io::Result<Option<PathBuf>> {
    run_sheet(owner, cx, |window| begin_save_sheet(window, request)).await
}

#[cfg(not(test))]
async fn run_sheet(
    owner: AnyWindowHandle,
    cx: &mut AsyncApp,
    begin: impl FnOnce(&NSWindow) -> io::Result<flume::Receiver<io::Result<Option<PathBuf>>>>,
) -> io::Result<Option<PathBuf>> {
    let Ok(window) = owner.update(cx, |_, window, _| native_window(window)) else {
        return Ok(None);
    };
    let window = window.ok_or_else(|| io::Error::other("The file picker has no AppKit owner"))?;
    if window.attachedSheet().is_some() {
        return Ok(None);
    }
    let reply = begin(&window)?;
    drop(window);
    match reply.recv_async().await {
        Ok(result) => result,
        Err(_) if owner.update(cx, |_, _, _| ()).is_err() => Ok(None),
        Err(err) => Err(io::Error::other(err)),
    }
}

#[cfg(not(test))]
fn native_window(window: &Window) -> Option<Retained<NSWindow>> {
    MainThreadMarker::new()?;
    let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
    else {
        return None;
    };
    // SAFETY: The GPUI window handle owns this NSView for the lifetime of `window`.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    view.window()
}

#[cfg(not(test))]
fn begin_open_sheet(
    owner: &NSWindow,
    request: &PickRequest,
) -> io::Result<flume::Receiver<io::Result<Option<PathBuf>>>> {
    let unrestricted = request.folders || patterns_unrestricted(&request.patterns);
    let types = if unrestricted {
        None
    } else {
        let types: Vec<_> = extensions(&request.patterns)
            .map(content_type)
            .collect::<Option<_>>()
            .filter(|types: &Vec<_>| !types.is_empty())
            .ok_or_else(|| io::Error::other("The file picker has no supported content types"))?;
        Some(types)
    };
    // SAFETY: This runs on AppKit's main thread. The factory can return nil on failure.
    let panel: Option<Retained<NSOpenPanel>> = unsafe { msg_send![class!(NSOpenPanel), openPanel] };
    let panel = panel.ok_or_else(|| io::Error::other("macOS could not create the open panel"))?;
    panel.setMessage(Some(&NSString::from_str(&request.title)));
    panel.setCanChooseFiles(!request.folders);
    panel.setCanChooseDirectories(request.folders);
    panel.setTreatsFilePackagesAsDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setCanCreateDirectories(false);
    if unrestricted || request.folder.as_deref().is_some_and(has_hidden_component) {
        panel.setShowsHiddenFiles(true);
    }
    if let Some(types) = types {
        panel.setAllowedContentTypes(&NSArray::from_retained_slice(&types));
    }
    if let Some(folder) = request.folder.as_ref().and_then(NSURL::from_directory_path) {
        panel.setDirectoryURL(Some(&folder));
    }

    let (tx, rx) = flume::bounded(1);
    let selected_panel = panel.clone();
    let completion = RcBlock::new(move |response| {
        let result =
            completed_panel_path("open", response, || selected_panel.URL()?.to_file_path());
        let _ = tx.try_send(result);
    });
    panel.beginSheetModalForWindow_completionHandler(owner, &completion);
    Ok(rx)
}

#[cfg(not(test))]
fn begin_save_sheet(
    owner: &NSWindow,
    request: &SaveRequest,
) -> io::Result<flume::Receiver<io::Result<Option<PathBuf>>>> {
    let content_type = save_content_type(&request.extension)
        .ok_or_else(|| io::Error::other("The save panel has no supported content type"))?;
    // SAFETY: This runs on AppKit's main thread. The factory can return nil on failure.
    let panel: Option<Retained<NSSavePanel>> = unsafe { msg_send![class!(NSSavePanel), savePanel] };
    let panel = panel.ok_or_else(|| io::Error::other("macOS could not create the save panel"))?;
    panel.setMessage(Some(&NSString::from_str(&request.title)));
    if let Some(prompt) = request.prompt.as_deref().filter(|p| !p.is_empty()) {
        panel.setPrompt(Some(&NSString::from_str(prompt)));
    }
    panel.setCanCreateDirectories(true);
    panel.setTreatsFilePackagesAsDirectories(false);
    panel.setAllowsOtherFileTypes(false);
    // Keep the extension visible before setting the default filename so `.json` is shown.
    panel.setExtensionHidden(false);
    // NSSavePanel shows a Tags field by default; hide it since export does not write Finder tags.
    panel.setShowsTagField(false);
    panel.setAllowedContentTypes(&NSArray::from_retained_slice(&[content_type]));
    let suggested_name = ensure_extension(&request.suggested_name, &request.extension);
    panel.setNameFieldStringValue(&NSString::from_str(&suggested_name));
    if let Some(folder) = request.folder.as_ref().and_then(NSURL::from_directory_path) {
        panel.setDirectoryURL(Some(&folder));
    }

    let (tx, rx) = flume::bounded(1);
    let selected_panel = panel.clone();
    let completion = RcBlock::new(move |response| {
        let result =
            completed_panel_path("save", response, || selected_panel.URL()?.to_file_path());
        let _ = tx.try_send(result);
    });
    panel.beginSheetModalForWindow_completionHandler(owner, &completion);
    Ok(rx)
}

fn patterns_unrestricted(patterns: &str) -> bool {
    let trimmed = patterns.trim();
    trimmed.is_empty()
        || trimmed
            .split(';')
            .map(str::trim)
            .any(|pattern| matches!(pattern, "*" | "*.*"))
}

fn has_hidden_component(path: &Path) -> bool {
    path.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|name| name.starts_with('.') && name != "." && name != "..")
    })
}

fn extensions(patterns: &str) -> impl Iterator<Item = &str> {
    patterns
        .split(';')
        .filter_map(|pattern| pattern.trim().strip_prefix("*."))
        .filter(|ext| !ext.is_empty() && *ext != "*")
}

fn ensure_extension(name: &str, extension: &str) -> String {
    let ext = extension.trim_start_matches('.');
    if ext.is_empty() {
        return name.to_owned();
    }
    let has_extension = Path::new(name)
        .extension()
        .and_then(|current| current.to_str())
        .is_some_and(|current| current.eq_ignore_ascii_case(ext));
    if has_extension {
        name.to_owned()
    } else {
        format!("{name}.{ext}")
    }
}

fn save_content_type(extension: &str) -> Option<Retained<UTType>> {
    let ext = extension.trim_start_matches('.');
    if ext.is_empty() {
        return None;
    }
    content_type(ext)
}

fn content_type(extension: &str) -> Option<Retained<UTType>> {
    if extension.eq_ignore_ascii_case("app") {
        // SAFETY: Uniform Type Identifiers exports this immutable process-lifetime type.
        let bundle = unsafe { UTTypeApplicationBundle };
        Some(bundle.retain())
    } else if extension.eq_ignore_ascii_case("json") {
        // SAFETY: Uniform Type Identifiers exports this immutable process-lifetime type.
        let json = unsafe { UTTypeJSON };
        Some(json.retain())
    } else {
        UTType::typeWithFilenameExtension(&NSString::from_str(extension))
    }
}

fn completed_panel_path(
    kind: &str,
    response: NSModalResponse,
    selected: impl FnOnce() -> Option<PathBuf>,
) -> io::Result<Option<PathBuf>> {
    if response == NSModalResponseCancel {
        Ok(None)
    } else if response == NSModalResponseOK {
        selected().map(Some).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("The {kind} panel returned no file path"),
            )
        })
    } else {
        Err(io::Error::other(format!(
            "The macOS {kind} panel closed without a selection response"
        )))
    }
}

#[cfg(not(test))]
pub(crate) async fn pick_application(
    title: String,
    owner: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<Option<std::path::PathBuf>, ShellError> {
    let request = application_request(title);
    pick_file(&request, owner, cx)
        .await
        .map_err(ShellError::from)
}

#[cfg(test)]
pub(crate) async fn pick_application(
    shell: Arc<dyn Shell>,
    title: String,
    owner: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<Option<std::path::PathBuf>, ShellError> {
    let request = application_request(title);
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

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_app_kit::NSModalResponseAbort;

    #[test]
    fn the_app_filter_matches_application_bundles() {
        let content_type = content_type("app").unwrap();
        assert_eq!(
            content_type.identifier().to_string(),
            "com.apple.application-bundle"
        );
    }

    #[test]
    fn the_json_save_type_matches_public_json_with_json_suffix() {
        let content_type = save_content_type("json").unwrap();
        assert_eq!(content_type.identifier().to_string(), "public.json");
        assert_eq!(
            content_type
                .preferredFilenameExtension()
                .map(|ext| ext.to_string()),
            Some("json".to_owned())
        );
        assert!(save_content_type("").is_none());
        assert!(save_content_type(".").is_none());
    }

    #[test]
    fn application_picker_starts_in_applications_and_limits_selection_to_bundles() {
        let pick = application_request("Choose a program".to_owned());
        assert_eq!(pick.title, "Choose a program");
        assert_eq!(pick.folder.as_deref(), Some(Path::new("/Applications")));
        assert_eq!(extensions(&pick.patterns).collect::<Vec<_>>(), ["app"]);
    }

    #[test]
    fn settings_export_request_normalizes_json_suffix_and_initial_folder() {
        let folder = PathBuf::from("/Users/test/Downloads");
        let request = SaveRequest::settings_export(
            "Back up settings".to_owned(),
            "Export".to_owned(),
            "Arke settings 2026-12-10",
            Some(folder.clone()),
        );
        assert_eq!(request.title, "Back up settings");
        assert_eq!(request.prompt.as_deref(), Some("Export"));
        assert_eq!(request.suggested_name, "Arke settings 2026-12-10.json");
        assert_eq!(request.extension, "json");
        assert_eq!(request.folder, Some(folder));

        assert_eq!(
            ensure_extension("Arke settings.json", "json"),
            "Arke settings.json"
        );
        assert_eq!(
            ensure_extension("Arke settings.JSON", "json"),
            "Arke settings.JSON"
        );
        assert_eq!(ensure_extension("Arke.backup", "json"), "Arke.backup.json");
        assert_eq!(ensure_extension("backup", ".json"), "backup.json");
    }

    #[test]
    fn settings_picker_keeps_the_requested_image_and_json_types() {
        assert_eq!(
            extensions("*.png;*.jpeg;*.webp").collect::<Vec<_>>(),
            ["png", "jpeg", "webp"]
        );
        assert_eq!(extensions("*.json").collect::<Vec<_>>(), ["json"]);
    }

    #[test]
    fn settings_picker_distinguishes_cancellation_failure_and_selection() {
        for kind in ["open", "save"] {
            assert_eq!(
                completed_panel_path(kind, NSModalResponseCancel, || unreachable!()).unwrap(),
                None
            );
            assert!(completed_panel_path(kind, NSModalResponseAbort, || unreachable!()).is_err());
            assert!(completed_panel_path(kind, NSModalResponseOK, || None).is_err());
            let path = PathBuf::from("/tmp/Settings #1 備份.json");
            assert_eq!(
                completed_panel_path(kind, NSModalResponseOK, || Some(path.clone())).unwrap(),
                Some(path)
            );
        }
    }
}

#[cfg(test)]
mod filter_tests {
    use super::*;

    #[test]
    fn wildcard_key_filters_and_hidden_start_folders_are_supported() {
        for pattern in ["*", "*.*", "*.pem;*.*"] {
            assert!(patterns_unrestricted(pattern), "{pattern}");
        }
        assert!(!patterns_unrestricted("*.pem;*.key"));
        assert!(has_hidden_component(Path::new("/Users/test/.ssh")));
        assert!(!has_hidden_component(Path::new("/Users/test/keys")));
    }
}
