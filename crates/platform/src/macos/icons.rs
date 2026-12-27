// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Finder file icons and Uniform Type Identifier document icons.

use std::path::Path;

use arke_core::thumbs::Thumbnail;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSGraphicsContext, NSImage, NSWorkspace};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, CGInterpolationQuality, kCGColorSpaceSRGB,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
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

fn content_type(extension: &str) -> Option<Retained<UTType>> {
    if extension.is_empty() || extension.starts_with('.') || extension.contains(['/', '\\', '\0']) {
        return None;
    }
    UTType::typeWithFilenameExtension(&NSString::from_str(extension))
}

/// Localized name of a declared document type, queried by the background type-name worker.
pub fn registered_type_name(extension: &str) -> Option<String> {
    autoreleasepool(|_| {
        let content = content_type(extension)?;
        if content.isDynamic() || !content.isDeclared() {
            return None;
        }
        let description = content.localizedDescription()?.to_string();
        let name = description.trim();
        (!name.is_empty()).then(|| name.to_owned())
    })
}

/// Looks up the system's generic folder icon without reading any directory. Call on a background
/// thread.
pub fn folder_icon(px: u32) -> Option<Thumbnail> {
    autoreleasepool(|_| {
        let content = UTType::typeWithIdentifier(&NSString::from_str("public.folder"))?;
        rasterize(
            &NSWorkspace::sharedWorkspace().iconForContentType(&content),
            px,
        )
    })
}

/// Looks up the system's generic file icon for files without an extension. Call on a background
/// thread.
pub fn generic_file_icon(px: u32) -> Option<Thumbnail> {
    autoreleasepool(|_| {
        let content = UTType::typeWithIdentifier(&NSString::from_str("public.data"))?;
        rasterize(
            &NSWorkspace::sharedWorkspace().iconForContentType(&content),
            px,
        )
    })
}

/// Looks up a document type icon without opening a file. Call on a background thread.
pub fn type_icon(extension: &str, px: u32) -> Option<Thumbnail> {
    autoreleasepool(|_| {
        let content = content_type(extension)?;
        rasterize(
            &NSWorkspace::sharedWorkspace().iconForContentType(&content),
            px,
        )
    })
}

/// Looks up the default application's icon for files with `extension` (lowercase, no dot),
/// without reading any file. Call on a background thread.
pub fn default_app_icon(extension: &str, px: u32) -> Option<Thumbnail> {
    autoreleasepool(|_| {
        let content = content_type(extension)?;
        let workspace = NSWorkspace::sharedWorkspace();
        let app_url = workspace.URLForApplicationToOpenContentType(&content)?;
        let app_path = app_url.path()?;
        rasterize(&workspace.iconForFile(&app_path), px)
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
    let width = u32::try_from(CGImage::width(Some(&cg_image))).ok()?;
    let height = u32::try_from(CGImage::height(Some(&cg_image))).ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let longest = width.max(height);
    let side = u64::from(side.min(longest));
    let width = (u64::from(width) * side / u64::from(longest)).max(1) as u32;
    let height = (u64::from(height) * side / u64::from(longest)).max(1) as u32;
    let row_bytes = width as usize * 4;
    let mut rgba = vec![0; row_bytes * height as usize];
    // SAFETY: This immutable Core Graphics color-space constant is available on macOS 13.
    let color_space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    {
        // SAFETY: rgba holds height complete RGBA8 rows and remains allocated and exclusively
        // owned until the bitmap context is dropped at the end of this scope.
        let context = unsafe {
            CGBitmapContextCreate(
                rgba.as_mut_ptr().cast(),
                width as usize,
                height as usize,
                8,
                row_bytes,
                Some(&color_space),
                CGImageByteOrderInfo::Order32Big.0 | CGImageAlphaInfo::PremultipliedLast.0,
            )
        }?;
        let reference = NSGraphicsContext::graphicsContextWithCGContext_flipped(&context, false);
        let mut rect = NSRect::new(
            NSPoint::new(0., 0.),
            NSSize::new(f64::from(width), f64::from(height)),
        );
        // A nil context selects Retina-sized representations even though width/height are pixels.
        // SAFETY: rect is valid for this call, reference is retained and no typed hints are supplied.
        let cg_image = unsafe {
            image.CGImageForProposedRect_context_hints(&raw mut rect, Some(&reference), None)
        }?;
        CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::High);
        CGContext::draw_image(
            Some(&context),
            NSRect::new(
                NSPoint::new(0., 0.),
                NSSize::new(f64::from(width), f64::from(height)),
            ),
            Some(&cg_image),
        );
    }
    // Core Graphics requires premultiplied alpha; Thumbnail and GPUI use straight alpha.
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha != 0 && alpha != 255 {
            for channel in &mut pixel[..3] {
                *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    Some(Thumbnail {
        width,
        height,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::AnyThread;
    use objc2_foundation::NSData;

    #[test]
    fn native_file_and_type_icons_preserve_pixels_at_requested_sizes() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("文稿 with spaces.txt");
        std::fs::write(&file, "fixture").unwrap();
        for px in [0, 16, 32, 64, 256, 512, 1024] {
            for icon in [
                file_icon(&file, px),
                file_icon(temp.path(), px),
                type_icon("command", px),
            ] {
                let icon = icon.expect("native icon");
                assert!(icon.width > 0 && icon.height > 0);
                assert!(icon.width <= px.clamp(1, 512) && icon.height <= px.clamp(1, 512));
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

    #[test]
    fn raw_pixels_preserve_orientation_channels_alpha_and_aspect_ratio() {
        let colors = [
            [240, 40, 10, 255],
            [20, 210, 50, 255],
            [30, 70, 220, 128],
            [0, 0, 0, 0],
        ];
        let source = image::RgbaImage::from_fn(32, 16, |x, y| {
            image::Rgba(colors[usize::from(y >= 8) * 2 + usize::from(x >= 16)])
        });
        let mut png = std::io::Cursor::new(Vec::new());
        source.write_to(&mut png, image::ImageFormat::Png).unwrap();
        autoreleasepool(|_| {
            let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(png.get_ref()))
                .expect("fixture image");
            for (side, width, height) in [(16, 16, 8), (32, 32, 16), (64, 32, 16)] {
                let icon = rasterize(&image, side).expect("raw pixels");
                assert_eq!((icon.width, icon.height), (width, height));
                for (index, expected) in colors.iter().enumerate() {
                    let x = width as usize * (1 + index % 2 * 2) / 4;
                    let y = height as usize * (1 + index / 2 * 2) / 4;
                    let offset = (y * width as usize + x) * 4;
                    let actual = &icon.rgba[offset..offset + 4];
                    for (&actual, &expected) in actual.iter().zip(expected) {
                        assert!(actual.abs_diff(expected) <= 2, "quadrant {index}: {actual}");
                    }
                }
            }
        });
    }

    #[test]
    fn representation_selection_uses_physical_pixels_instead_of_screen_scale() {
        autoreleasepool(|_| {
            let logical_size = NSSize::new(64., 64.);
            let image = NSImage::initWithSize(NSImage::alloc(), logical_size);
            for (side, color) in [(64, [240, 40, 10, 255]), (128, [20, 210, 50, 255])] {
                let source = image::RgbaImage::from_pixel(side, side, image::Rgba(color));
                let mut png = std::io::Cursor::new(Vec::new());
                source.write_to(&mut png, image::ImageFormat::Png).unwrap();
                let source =
                    NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(png.get_ref()))
                        .expect("fixture representation");
                let representation = source.representations().objectAtIndex(0);
                representation.setSize(logical_size);
                image.addRepresentation(&representation);
            }
            for (side, expected) in [(64, [240, 40, 10, 255]), (128, [20, 210, 50, 255])] {
                let icon = rasterize(&image, side).expect("physical representation");
                assert_eq!((icon.width, icon.height), (side, side));
                assert_eq!(&icon.rgba[..4], &expected);
            }
        });
    }
}
