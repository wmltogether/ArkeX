use std::io;
use std::path::PathBuf;

use objc2::{Message as _, rc::Retained};
use objc2_app_kit::{NSModalResponse, NSModalResponseCancel, NSModalResponseOK};
use objc2_foundation::NSString;
use objc2_uniform_type_identifiers::{UTType, UTTypeApplicationBundle};

use crate::shell::PickRequest;

#[cfg(not(test))]
use {
    block2::RcBlock,
    gpui::{AnyWindowHandle, AsyncApp, Window},
    objc2::{MainThreadMarker, class, msg_send},
    objc2_app_kit::{NSOpenPanel, NSView, NSWindow},
    objc2_foundation::{NSArray, NSURL},
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
};

pub(crate) fn application_request(title: String) -> PickRequest {
    PickRequest {
        title,
        filter_name: String::new(),
        patterns: "*.app".to_owned(),
        folder: Some(PathBuf::from("/Applications")),
    }
}

#[cfg(not(test))]
pub(crate) async fn pick_file(
    request: &PickRequest,
    owner: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> io::Result<Option<PathBuf>> {
    let Ok(window) = owner.update(cx, |_, window, _| native_window(window)) else {
        return Ok(None);
    };
    let window = window.ok_or_else(|| io::Error::other("The file picker has no AppKit owner"))?;
    if window.attachedSheet().is_some() {
        return Ok(None);
    }
    let reply = begin_sheet(&window, request)?;
    drop(window);
    reply.recv_async().await.map_err(io::Error::other)?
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
fn begin_sheet(
    owner: &NSWindow,
    request: &PickRequest,
) -> io::Result<flume::Receiver<io::Result<Option<PathBuf>>>> {
    let types: Vec<_> = extensions(&request.patterns)
        .map(content_type)
        .collect::<Option<_>>()
        .filter(|types: &Vec<_>| !types.is_empty())
        .ok_or_else(|| io::Error::other("The file picker has no supported content types"))?;
    // SAFETY: This runs on AppKit's main thread. The factory can return nil on failure.
    let panel: Option<Retained<NSOpenPanel>> = unsafe { msg_send![class!(NSOpenPanel), openPanel] };
    let panel = panel.ok_or_else(|| io::Error::other("macOS could not create the open panel"))?;
    panel.setMessage(Some(&NSString::from_str(&request.title)));
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setTreatsFilePackagesAsDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setCanCreateDirectories(false);
    panel.setAllowedContentTypes(&NSArray::from_retained_slice(&types));
    if let Some(folder) = request.folder.as_ref().and_then(NSURL::from_directory_path) {
        panel.setDirectoryURL(Some(&folder));
    }

    let (tx, rx) = flume::bounded(1);
    let selected_panel = panel.clone();
    let completion = RcBlock::new(move |response| {
        let result = completed_path(response, || selected_panel.URL()?.to_file_path());
        let _ = tx.try_send(result);
    });
    panel.beginSheetModalForWindow_completionHandler(owner, &completion);
    Ok(rx)
}

fn extensions(patterns: &str) -> impl Iterator<Item = &str> {
    patterns
        .split(';')
        .filter_map(|pattern| pattern.strip_prefix("*."))
}

fn content_type(extension: &str) -> Option<Retained<UTType>> {
    if extension == "app" {
        // SAFETY: Uniform Type Identifiers exports this immutable process-lifetime type.
        let bundle = unsafe { UTTypeApplicationBundle };
        Some(bundle.retain())
    } else {
        UTType::typeWithFilenameExtension(&NSString::from_str(extension))
    }
}

fn completed_path(
    response: NSModalResponse,
    selected: impl FnOnce() -> Option<PathBuf>,
) -> io::Result<Option<PathBuf>> {
    if response == NSModalResponseCancel {
        Ok(None)
    } else if response == NSModalResponseOK {
        selected().map(Some).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "The open panel returned no file path",
            )
        })
    } else {
        Err(io::Error::other(
            "The macOS open panel closed without a selection response",
        ))
    }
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
    fn application_picker_starts_in_applications_and_limits_selection_to_bundles() {
        let pick = application_request("Choose a program".to_owned());
        assert_eq!(pick.title, "Choose a program");
        assert_eq!(
            pick.folder.as_deref(),
            Some(std::path::Path::new("/Applications"))
        );
        assert_eq!(extensions(&pick.patterns).collect::<Vec<_>>(), ["app"]);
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
        assert_eq!(
            completed_path(NSModalResponseCancel, || unreachable!()).unwrap(),
            None
        );
        assert!(completed_path(NSModalResponseAbort, || unreachable!()).is_err());
        assert!(completed_path(NSModalResponseOK, || None).is_err());
        let path = PathBuf::from("/tmp/Settings #1.json");
        assert_eq!(
            completed_path(NSModalResponseOK, || Some(path.clone())).unwrap(),
            Some(path)
        );
    }
}
