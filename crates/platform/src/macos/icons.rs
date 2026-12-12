//! Finder file icons and Uniform Type Identifier document icons.

use std::path::Path;

use arke_core::thumbs::{Thumbnail, decode_thumbnail};
use objc2::AnyThread;
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImage, NSWorkspace};
use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize, NSString};
use objc2_uniform_type_identifiers::UTType;

/// Loads the Finder icon on a background thread, including application and custom icons.
pub fn file_icon(path: &Path, px: u32) -> Option<Thumbnail> {
    if !path.is_absolute() || !path.try_exists().ok()? {
        return None;
    }
    autoreleasepool(|_| {
        let path = NSString::from_str(path.to_str()?);
        rasterize(&NSWorkspace::sharedWorkspace().iconForFile(&path), px)
    })
}

/// Looks up a document type icon without opening a file. Call on a background thread.
pub fn type_icon(extension: &str, px: u32) -> Option<Thumbnail> {
    if extension.is_empty() || extension.contains(['/', '\\', '\0']) {
        return None;
    }
    autoreleasepool(|_| {
        let content = UTType::typeWithFilenameExtension(&NSString::from_str(extension))?;
        rasterize(
            &NSWorkspace::sharedWorkspace().iconForContentType(&content),
            px,
        )
    })
}

fn rasterize(image: &NSImage, px: u32) -> Option<Thumbnail> {
    let side = px.clamp(1, 512);
    let mut rect = NSRect::new(
        NSPoint::new(0., 0.),
        NSSize::new(f64::from(side), f64::from(side)),
    );
    // SAFETY: rect is valid for this call and no context or typed hints are supplied.
    let cg_image =
        unsafe { image.CGImageForProposedRect_context_hints(&raw mut rect, None, None) }?;
    let bitmap = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &cg_image);
    // SAFETY: The empty dictionary contains no incorrectly typed image properties.
    let bytes = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }?;
    decode_thumbnail(&bytes.to_vec(), side).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_file_and_type_icons_preserve_pixels_at_requested_sizes() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("文稿 with spaces.txt");
        std::fs::write(&file, "fixture").unwrap();
        for px in [16, 32, 64, 256, 512] {
            for icon in [
                file_icon(&file, px),
                file_icon(temp.path(), px),
                type_icon("command", px),
            ] {
                let icon = icon.expect("native icon");
                assert!(icon.width > 0 && icon.height > 0);
                assert!(icon.width <= px && icon.height <= px);
                assert_eq!(icon.rgba.len(), (icon.width * icon.height * 4) as usize);
                assert!(
                    icon.rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|pixel| pixel[3] > 0)
                );
            }
        }
        assert!(file_icon(&file, 256).unwrap().width > 32);
        assert!(file_icon(&temp.path().join("missing.app"), 32).is_none());
        assert!(file_icon(Path::new("relative.app"), 32).is_none());
        assert!(type_icon("", 32).is_none());
        assert!(type_icon("sftp://host/file", 32).is_none());
    }
}
