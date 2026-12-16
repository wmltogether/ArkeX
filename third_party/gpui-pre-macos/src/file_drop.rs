use std::cell::Cell;
use std::cell::RefCell;
use std::ffi::{CStr, OsStr};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};
use std::ptr::NonNull;

use gpui::ExternalPaths;
use objc2::rc::Retained;
#[expect(
    deprecated,
    reason = "Some drag sources still offer only a filename property list"
)]
use objc2_app_kit::NSFilenamesPboardType;
use objc2_app_kit::{
    NSDragOperation, NSFilePromiseReceiver, NSPasteboard, NSPasteboardTypeFileURL,
};
use objc2_foundation::{NSArray, NSString, NSURL};

thread_local! {
    static HOVER_ACCEPTANCE: Cell<Option<bool>> = const { Cell::new(None) };
    static PROMISED_SOURCE: RefCell<Option<(usize, ExternalPaths)>> = const { RefCell::new(None) };
}

pub(crate) fn set_promised_source(source: *mut objc2::runtime::AnyObject, paths: Vec<PathBuf>) {
    PROMISED_SOURCE.with(|slot| {
        *slot.borrow_mut() = Some((source as usize, ExternalPaths(paths.into_iter().collect())))
    });
}
pub(crate) fn clear_promised_source() {
    PROMISED_SOURCE.with(|slot| *slot.borrow_mut() = None);
}
pub(crate) fn promised_source_paths(
    source: *mut objc2::runtime::AnyObject,
) -> Option<ExternalPaths> {
    PROMISED_SOURCE.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|(known, _)| *known == source as usize)
            .map(|(_, paths)| paths.clone())
    })
}

/// Reports whether the current external file drag could be dropped at the pointer.
/// Calls outside the synchronous drag hover callback have no effect.
pub fn set_file_drop_acceptance(accepts: bool) {
    HOVER_ACCEPTANCE.with(|answer| {
        if answer.get().is_some() {
            answer.set(Some(accepts));
        }
    });
}

pub(crate) fn hover_operation(
    operation: NSDragOperation,
    source_window: bool,
    dispatch: impl FnOnce() -> bool,
) -> NSDragOperation {
    let accepted = if source_window {
        dispatch()
    } else {
        HOVER_ACCEPTANCE.with(|answer| {
            let previous = answer.replace(Some(false));
            let dispatched = dispatch();
            answer.replace(previous) == Some(true) && dispatched
        })
    };
    if accepted {
        operation
    } else {
        NSDragOperation::None
    }
}

#[expect(deprecated, reason = "Keep accepting legacy-only local file drags")]
pub(crate) fn types() -> Retained<NSArray<NSString>> {
    let promised = NSFilePromiseReceiver::readableDraggedTypes();
    // SAFETY: AppKit exports both immutable process-lifetime type strings.
    let mut types = unsafe { vec![NSPasteboardTypeFileURL, NSFilenamesPboardType] };
    let promised = promised.to_vec();
    types.extend(promised.iter().map(|kind| &**kind));
    NSArray::from_slice(&types)
}

pub(crate) fn operation(source_window: bool, allowed: NSDragOperation) -> NSDragOperation {
    if source_window && allowed.contains(NSDragOperation::Move) {
        NSDragOperation::Move
    } else if allowed.contains(NSDragOperation::Copy) {
        NSDragOperation::Copy
    } else {
        NSDragOperation::None
    }
}

pub(crate) fn paths(pasteboard: &NSPasteboard) -> Option<ExternalPaths> {
    // SAFETY: AppKit exports this immutable process-lifetime type string.
    let file_url = unsafe { NSPasteboardTypeFileURL };
    let paths = if pasteboard.types()?.containsObject(file_url) {
        pasteboard
            .pasteboardItems()?
            .iter()
            .filter(|item| item.types().containsObject(file_url))
            .map(|item| {
                item.stringForType(file_url)
                    .as_deref()
                    .and_then(local_file_url)
            })
            .collect::<Option<_>>()?
    } else {
        legacy_paths(pasteboard)?
    };
    let paths = ExternalPaths(paths);
    (!paths.paths().is_empty()).then_some(paths)
}

#[expect(
    deprecated,
    reason = "Older sources can still provide NSFilenamesPboardType"
)]
fn legacy_paths(pasteboard: &NSPasteboard) -> Option<smallvec::SmallVec<[PathBuf; 2]>> {
    // SAFETY: AppKit exports this immutable process-lifetime type string.
    let filenames = unsafe { NSFilenamesPboardType };
    let items = pasteboard
        .propertyListForType(filenames)?
        .downcast::<NSArray>()
        .ok()?;
    items
        .iter()
        .map(|item| {
            let name = item.downcast::<NSString>().ok()?.to_string();
            let path = Path::new(&name);
            (!name.contains('\0') && local_path(path)).then(|| path.components().collect())
        })
        .collect()
}

pub(crate) fn local_file_url(serialized: &NSString) -> Option<PathBuf> {
    const PATH_MAX: usize = 1024;
    if serialized.len() > 4 * PATH_MAX {
        return None;
    }
    let text = serialized.to_string();
    if text.contains('\0') || text.contains("%00") {
        return None;
    }
    let url = NSURL::URLWithString(serialized)?;
    if !url.isFileURL()
        || url.host().is_some_and(|host| {
            let host = host.to_string();
            !host.is_empty() && !host.eq_ignore_ascii_case("localhost")
        })
    {
        return None;
    }
    let url = url.filePathURL()?;
    let mut buffer = [0_u8; PATH_MAX];
    // SAFETY: The byte buffer is writable for the length supplied to Foundation.
    let decoded = unsafe {
        url.getFileSystemRepresentation_maxLength(
            NonNull::from(buffer.as_mut_slice()).cast(),
            buffer.len(),
        )
    };
    if !decoded {
        return None;
    }
    let bytes = CStr::from_bytes_until_nul(&buffer).ok()?.to_bytes();
    let path = Path::new(OsStr::from_bytes(bytes));
    local_path(path).then(|| path.components().collect())
}

fn local_path(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|part| part == Component::ParentDir)
}

#[cfg(test)]
mod tests {
    #[test]
    fn promised_locators_are_available_only_to_the_current_in_process_source() {
        use super::*;
        let source = std::ptr::without_provenance_mut(1);
        let other = std::ptr::without_provenance_mut(2);
        let path = PathBuf::from("mtp://phone/Internal/photo.png");
        set_promised_source(source, vec![path.clone()]);
        assert_eq!(promised_source_paths(source).unwrap().paths(), [path]);
        assert!(promised_source_paths(other).is_none());
        assert!(promised_source_paths(std::ptr::null_mut()).is_none());
        clear_promised_source();
        assert!(promised_source_paths(source).is_none());
    }
    use super::*;

    #[test]
    fn hover_requires_a_fresh_answer_from_the_destination() {
        let copy = NSDragOperation::Copy;
        assert_eq!(hover_operation(copy, false, || true), NSDragOperation::None);
        assert_eq!(
            hover_operation(copy, false, || {
                set_file_drop_acceptance(true);
                assert_eq!(hover_operation(copy, false, || true), NSDragOperation::None);
                true
            }),
            copy
        );
        set_file_drop_acceptance(true);
        assert_eq!(hover_operation(copy, false, || true), NSDragOperation::None);
        assert_eq!(
            hover_operation(copy, false, || {
                set_file_drop_acceptance(true);
                set_file_drop_acceptance(false);
                true
            }),
            NSDragOperation::None
        );
        assert_eq!(
            hover_operation(NSDragOperation::Move, true, || true),
            NSDragOperation::Move
        );
    }

    #[test]
    fn rejects_nonlocal_urls_and_keeps_native_filename_characters() {
        objc2::rc::autoreleasepool(|_| {
            let url = NSString::from_str("file:///tmp/%E8%B3%87%E6%96%99%20%23%5C.txt");
            assert_eq!(
                local_file_url(&url).unwrap(),
                Path::new(r"/tmp/資料 #\.txt")
            );
            for url in [
                "https://example.test/file",
                "file://other-host/file",
                "file:///tmp/a%00b",
            ] {
                assert!(local_file_url(&NSString::from_str(url)).is_none());
            }
        });
    }

    #[test]
    fn external_drops_require_copy_and_the_source_window_can_restore_a_move() {
        let both = NSDragOperation::Copy | NSDragOperation::Move;
        assert_eq!(operation(false, both), NSDragOperation::Copy);
        assert_eq!(
            operation(false, NSDragOperation::Move),
            NSDragOperation::None
        );
        assert_eq!(operation(true, both), NSDragOperation::Move);
        assert_eq!(
            operation(true, NSDragOperation::Copy),
            NSDragOperation::Copy
        );
    }

    #[test]
    #[ignore = "requires the graphical session's pasteboard server; uses a private pasteboard"]
    #[expect(
        deprecated,
        reason = "Exercise the legacy drag format alongside file URLs"
    )]
    fn reads_modern_and_legacy_file_pasteboards() {
        use objc2::runtime::ProtocolObject;
        use objc2_app_kit::NSPasteboardItem;

        objc2::rc::autoreleasepool(|_| {
            let board = NSPasteboard::pasteboardWithUniqueName();
            // SAFETY: AppKit exports this immutable process-lifetime type string.
            let file_url = unsafe { NSPasteboardTypeFileURL };
            // SAFETY: AppKit exports this immutable process-lifetime type string.
            let legacy = unsafe { NSFilenamesPboardType };
            let make_item = |url| {
                let item = NSPasteboardItem::new();
                assert!(item.setString_forType(&NSString::from_str(url), file_url));
                ProtocolObject::from_retained(item)
            };

            assert!(board.writeObjects(&NSArray::from_retained_slice(&[
                make_item("file:///tmp/First%20File.txt"),
                make_item("file:///tmp/Second%23File.txt"),
            ])));
            assert_eq!(
                paths(&board).unwrap().paths(),
                [
                    PathBuf::from("/tmp/First File.txt"),
                    PathBuf::from("/tmp/Second#File.txt"),
                ]
            );

            board.clearContents();
            assert!(board.writeObjects(&NSArray::from_retained_slice(&[
                make_item("file:///tmp/Valid.txt"),
                make_item("file://remote-host/tmp/Invalid.txt"),
            ])));
            assert!(paths(&board).is_none());

            board.clearContents();
            let legacy_name = NSString::from_str("/tmp/Legacy.txt");
            let legacy_files = NSArray::from_slice(&[&*legacy_name]);
            // SAFETY: An array of strings is a valid filename property list.
            assert!(unsafe { board.setPropertyList_forType(&legacy_files, legacy) });
            assert_eq!(
                paths(&board).unwrap().paths(),
                [PathBuf::from("/tmp/Legacy.txt")]
            );
            board.clearContents();
        });
    }
}
