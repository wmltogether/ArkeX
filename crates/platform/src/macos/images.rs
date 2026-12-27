// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Native file images without an encoded-image intermediate.

use block2::RcBlock;
use objc2::{
    AnyThread,
    rc::{Retained, autoreleasepool},
};
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType, CFURL,
};
use objc2_core_foundation::{CGAffineTransform, CGSize};
use objc2_core_graphics::{CGColorSpace, CGImage, kCGColorSpaceSRGB};
use objc2_core_image::{CIContext, CIImage, CIRenderDestination, CIRenderDestinationAlphaMode};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelFormatType_32BGRA, kCVReturnSuccess,
};
use objc2_foundation::{NSError, NSString, NSURL, NSURLBookmarkResolutionOptions};
use objc2_image_io::{
    CGImageSource, kCGImagePropertyOrientation, kCGImagePropertyPixelHeight,
    kCGImagePropertyPixelWidth, kCGImageSourceCreateThumbnailFromImageAlways,
    kCGImageSourceCreateThumbnailWithTransform, kCGImageSourceThumbnailMaxPixelSize,
};
use objc2_quick_look_thumbnailing::{
    QLThumbnailGenerationRequest,
    QLThumbnailGenerationRequestRepresentationTypes as Representations, QLThumbnailGenerator,
    QLThumbnailRepresentation,
};
use std::{
    io,
    path::Path,
    ptr,
    sync::LazyLock,
    time::{Duration, Instant},
};

/// An immutable image retained independently of its Quick Look callback.
struct FileImage {
    /// Native pixels, which may be lazily decoded by Core Image.
    image: Retained<CGImage>,
}

// SAFETY: These CGImages come from immutable system image representations. Retention preserves
// their providers across threads; no writable pixel storage is exposed by this module.
unsafe impl Send for FileImage {}

/// Read an application/file icon or content thumbnail on a background thread.
fn request(
    path: &Path,
    side: u32,
    icon: bool,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<FileImage> {
    if !path.is_absolute() || arke_core::site::off_disk(path) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    autoreleasepool(|_| {
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let url = resolve_image_url(path)?;
        let side = side.clamp(1, 4096);
        // SAFETY: The file URL, dimensions and representation flags are valid; scale 1 means pixels.
        let request = unsafe {
            QLThumbnailGenerationRequest::initWithFileAtURL_size_scale_representationTypes(
                QLThumbnailGenerationRequest::alloc(),
                &url,
                CGSize::new(f64::from(side), f64::from(side)),
                1.0,
                if icon {
                    Representations::Icon
                } else {
                    Representations::Thumbnail
                },
            )
        };
        // SAFETY: This request is owned locally until completion or cancellation.
        unsafe {
            request.setIconMode(icon);
        }
        // SAFETY: Quick Look provides a process-wide generator that accepts background requests.
        let generator = unsafe { QLThumbnailGenerator::sharedGenerator() };
        let (tx, rx) = flume::bounded(1);
        let reply = RcBlock::new(
            move |representation: *mut QLThumbnailRepresentation, error: *mut NSError| {
                // SAFETY: Quick Look keeps callback arguments alive for the duration of this invocation.
                let representation = unsafe { representation.as_ref() };
                let result = if let Some(representation) = representation {
                    // SAFETY: The successful representation owns a non-null immutable CGImage.
                    let image = unsafe { representation.CGImage() };
                    Ok(FileImage { image })
                } else {
                    // SAFETY: A non-null NSError is retained by Quick Look during this callback.
                    let error = unsafe { error.as_ref() };
                    let kind = if error.is_some_and(|e| {
                        e.domain().to_string() == "NSCocoaErrorDomain" && e.code() == 257
                    }) {
                        io::ErrorKind::PermissionDenied
                    } else {
                        io::ErrorKind::Unsupported
                    };
                    Err(io::Error::from(kind))
                };
                let _ = tx.send(result);
            },
        );
        // SAFETY: The retained request and copied block outlive the asynchronous operation.
        unsafe {
            generator.generateBestRepresentationForRequest_completionHandler(&request, &reply);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if cancelled() || Instant::now() >= deadline {
                // SAFETY: The generator and request remain retained; late callbacks own their image.
                unsafe {
                    generator.cancelRequest(&request);
                }
                return Err(if cancelled() {
                    io::ErrorKind::Interrupted
                } else {
                    io::ErrorKind::TimedOut
                }
                .into());
            }
            match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(result) => {
                    return result;
                }
                Err(flume::RecvTimeoutError::Timeout) => {}
                Err(flume::RecvTimeoutError::Disconnected) => {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
            }
        }
    })
}

fn resolve_image_url(path: &Path) -> io::Result<Retained<NSURL>> {
    let resolved = std::fs::canonicalize(path)?;
    if !super::volumes::volume_info(&resolved)?.local {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let text = resolved.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(text));
    let url = NSURL::URLByResolvingAliasFileAtURL_options_error(
        &url,
        NSURLBookmarkResolutionOptions::WithoutUI | NSURLBookmarkResolutionOptions::WithoutMounting,
    )
    .map_err(|error| io::Error::other(format!("Alias resolution failed ({})", error.code())))?;
    let target = super::local_file_url_path(&url, 4 * libc::PATH_MAX as usize)
        .ok_or(io::ErrorKind::Unsupported)?;
    if !super::volumes::volume_info(&target)?.local {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(url)
}

/// Reads primary-image dimensions without decoding pixels.
pub fn original_size(path: &Path) -> Option<(u32, u32)> {
    let bytes = path.as_os_str().as_encoded_bytes();
    // SAFETY: The borrowed filesystem bytes remain live and their exact length is supplied.
    let url = unsafe {
        CFURL::from_file_system_representation(
            None,
            bytes.as_ptr(),
            isize::try_from(bytes.len()).ok()?,
            false,
        )
    }?;
    // SAFETY: No untyped options are supplied; ImageIO reads metadata without image_at_index.
    let source = unsafe { CGImageSource::with_url(&url, None) }?;
    // SAFETY: Index zero requests the primary image's properties, without decoding pixels.
    let properties = unsafe { source.properties_at_index(0, None) }?;
    // SAFETY: ImageIO properties use CFString keys and retained CoreFoundation values.
    let properties: CFRetained<CFDictionary<CFString, CFType>> =
        unsafe { CFRetained::cast_unchecked(properties) };
    let number = |key: &CFString| properties.get(key)?.downcast::<CFNumber>().ok()?.as_i64();
    // SAFETY: These immutable ImageIO property keys are available on macOS 13.
    let width = u32::try_from(number(unsafe { kCGImagePropertyPixelWidth })?).ok()?;
    // SAFETY: This immutable ImageIO property key is available on macOS 13.
    let height = u32::try_from(number(unsafe { kCGImagePropertyPixelHeight })?).ok()?;
    // SAFETY: This immutable ImageIO property key is available on macOS 13.
    let orientation = number(unsafe { kCGImagePropertyOrientation }).unwrap_or(1);
    (width > 0 && height > 0).then_some(if matches!(orientation, 5..=8) {
        (height, width)
    } else {
        (width, height)
    })
}

static CONTEXT: LazyLock<Option<Retained<CIContext>>> = LazyLock::new(|| {
    let device = objc2_metal::MTLCreateSystemDefaultDevice()?;
    // SAFETY: Core Image retains the device and supports concurrent renders to distinct targets.
    Some(unsafe { CIContext::contextWithMTLDevice(&device) })
});

/// Prepare a static image for display. All Quick Look and GPU waits run on the caller's worker.
pub fn load(
    path: &Path,
    side: u32,
    icon: bool,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<CFRetained<CVPixelBuffer>> {
    let source = request(path, side, icon, cancelled)?;
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    autoreleasepool(|_| render(&source.image, side))
}

/// Decodes any image ImageIO understands (including HEIC) into straight RGBA pixels.
///
/// The returned buffer is tightly packed, `width * height * 4` bytes, row-major RGBA. The work
/// runs on the calling worker thread; `side` bounds the largest edge.
pub fn load_rgba(
    path: &Path,
    side: u32,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<(u32, u32, Vec<u8>)> {
    let buffer = load(path, side, false, cancelled)?;
    pixel_buffer_to_rgba(&buffer)
}

/// Decodes an in-memory encoded image (including HEIC) through ImageIO and Core Image into
/// straight RGBA pixels without staging temporary files on disk.
///
/// Applies EXIF orientation, renders in sRGB with premultiplied alpha through the same pipeline
/// as [`load_rgba`], and bounds the longest edge to `side.clamp(1, 4096)`.
pub fn load_rgba_bytes(
    bytes: &[u8],
    side: u32,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<(u32, u32, Vec<u8>)> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    if bytes.is_empty() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let side = side.clamp(1, 4096);
    let buffer = autoreleasepool(|_| -> io::Result<CFRetained<CVPixelBuffer>> {
        let data = CFData::from_bytes(bytes);
        // SAFETY: `data` is a valid retained CFData and no untyped options are passed.
        let source =
            unsafe { CGImageSource::with_data(&data, None) }.ok_or(io::ErrorKind::InvalidData)?;
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let max_size = CFNumber::new_i32(side.cast_signed());
        let yes = CFBoolean::new(true);
        // SAFETY: These immutable ImageIO option keys are available on macOS 13.
        let (k_always, k_transform, k_max) = unsafe {
            (
                kCGImageSourceCreateThumbnailFromImageAlways,
                kCGImageSourceCreateThumbnailWithTransform,
                kCGImageSourceThumbnailMaxPixelSize,
            )
        };
        let options = CFDictionary::<CFString, CFType>::from_slices(
            &[k_always, k_transform, k_max],
            &[yes.as_ref(), yes.as_ref(), max_size.as_ref()],
        );
        // SAFETY: `source` is live and `options` uses the documented ImageIO keys/value types.
        let image = unsafe { source.thumbnail_at_index(0, Some(options.as_opaque())) }
            .ok_or(io::ErrorKind::InvalidData)?;
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        render(&image, side)
    })?;
    pixel_buffer_to_rgba(&buffer)
}

fn pixel_buffer_to_rgba(buffer: &CVPixelBuffer) -> io::Result<(u32, u32, Vec<u8>)> {
    // SAFETY: the returned CVPixelBuffer is live and only read while the read lock is held.
    unsafe {
        let status = CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly);
        if status != kCVReturnSuccess {
            return Err(io::Error::other(format!(
                "CoreVideo read lock failed ({status})"
            )));
        }
    }
    let width = u32::try_from(CVPixelBufferGetWidth(buffer)).unwrap_or(0);
    let height = u32::try_from(CVPixelBufferGetHeight(buffer)).unwrap_or(0);
    let stride = CVPixelBufferGetBytesPerRow(buffer);
    let base = CVPixelBufferGetBaseAddress(buffer);
    let mut rgba = Vec::new();
    let result = if width == 0 || height == 0 || base.is_null() {
        Err(io::ErrorKind::InvalidData.into())
    } else {
        let row_bytes = width as usize * 4;
        rgba.reserve(row_bytes * height as usize);
        for y in 0..height as usize {
            // SAFETY: row y lies within the locked buffer according to its reported stride.
            let row_pointer = unsafe { base.cast::<u8>().add(y * stride) };
            // SAFETY: the pointer is within the locked buffer and covers one full row.
            let row = unsafe { std::slice::from_raw_parts(row_pointer, row_bytes) };
            for pixel in row.as_chunks::<4>().0 {
                let (b, g, r, a) = (pixel[0], pixel[1], pixel[2], pixel[3]);
                if a == 0 {
                    rgba.extend_from_slice(&[0, 0, 0, 0]);
                } else if a == 255 {
                    rgba.extend_from_slice(&[r, g, b, 255]);
                } else {
                    let unpremultiply = |value: u8| {
                        ((u32::from(value) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8
                    };
                    rgba.extend_from_slice(&[
                        unpremultiply(r),
                        unpremultiply(g),
                        unpremultiply(b),
                        a,
                    ]);
                }
            }
        }
        Ok(())
    };
    // SAFETY: the buffer is still live and was locked for reading above.
    unsafe {
        CVPixelBufferUnlockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly);
    }
    result.map(|()| (width, height, rgba))
}

fn render(source: &CGImage, side: u32) -> io::Result<CFRetained<CVPixelBuffer>> {
    let context = CONTEXT.as_ref().ok_or(io::ErrorKind::Unsupported)?;
    let w = u32::try_from(CGImage::width(Some(source)))
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    let h = u32::try_from(CGImage::height(Some(source)))
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    if w == 0 || h == 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let scale = (f64::from(side.clamp(1, 4096)) / f64::from(w.max(h))).min(1.);
    let width = (f64::from(w) * scale).round().max(1.) as usize;
    let height = (f64::from(h) * scale).round().max(1.) as usize;
    // SAFETY: This immutable CoreVideo key is available on all supported systems.
    let key = unsafe { kCVPixelBufferIOSurfacePropertiesKey };
    let attributes =
        CFDictionary::from_slices(&[key], &[&*CFDictionary::<CFType, CFType>::empty()]);
    let mut raw = ptr::null_mut();
    // SAFETY: The output slot is writable and CoreVideo allocates the requested BGRA storage.
    let status = unsafe {
        CVPixelBufferCreate(
            None,
            width,
            height,
            kCVPixelFormatType_32BGRA,
            Some(attributes.as_opaque()),
            ptr::NonNull::from(&mut raw),
        )
    };
    if status != kCVReturnSuccess {
        return Err(io::Error::other(format!(
            "CoreVideo allocation failed ({status})"
        )));
    }
    let raw = ptr::NonNull::new(raw).ok_or(io::ErrorKind::OutOfMemory)?;
    // SAFETY: The successful Create call transferred ownership of this non-null buffer.
    let buffer = unsafe { CFRetained::from_raw(raw) };
    // SAFETY: The buffer is exclusively held until the render task completes.
    let target =
        unsafe { CIRenderDestination::initWithPixelBuffer(CIRenderDestination::alloc(), &buffer) };
    // SAFETY: BGRA8 supports premultiplied alpha.
    unsafe {
        target.setAlphaMode(CIRenderDestinationAlphaMode::Premultiplied);
    }
    // SAFETY: The immutable sRGB constant is available on macOS 13.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))
        .ok_or(io::ErrorKind::Unsupported)?;
    // SAFETY: The target and color space outlive the task.
    unsafe {
        target.setColorSpace(Some(&space));
    }
    // SAFETY: The immutable source is retained through completion.
    let mut input = unsafe { CIImage::imageWithCGImage(source) };
    if scale < 1. {
        let transform = CGAffineTransform {
            a: width as f64 / f64::from(w),
            b: 0.,
            c: 0.,
            d: height as f64 / f64::from(h),
            tx: 0.,
            ty: 0.,
        };
        // SAFETY: Both scale factors are finite and positive.
        input = unsafe { input.imageByApplyingTransform(transform) };
    }
    // SAFETY: The source and destination are distinct and live through the wait.
    let task = unsafe { context.startTaskToRender_toDestination_error(&input, &target) }.map_err(
        |err| io::Error::other(format!("Core Image submission failed ({})", err.code())),
    )?;
    // SAFETY: This worker owns the task and publishes its pixels only after completion.
    unsafe { task.waitUntilCompletedAndReturnError() }
        .map_err(|err| io::Error::other(format!("Core Image rendering failed ({})", err.code())))?;
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_video::{
        CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight,
        CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
        CVPixelBufferUnlockBaseAddress,
    };

    #[test]
    fn cancelled_and_missing_requests_never_publish_images() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gone.png");
        assert_eq!(
            load(&path, 64, false, &|| true).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(
            load(&path, 64, false, &|| false).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            load(Path::new("sftp://host/photo.jpg"), 64, false, &|| false)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );
    }

    #[test]
    fn aliases_resolve_to_a_validated_local_file_url() {
        use objc2_foundation::NSURLBookmarkCreationOptions;
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("source.png");
        image::RgbaImage::new(8, 4).save(&target).unwrap();
        let alias = temp.path().join("picture.alias");
        let url = NSURL::fileURLWithPath(&NSString::from_str(target.to_str().unwrap()));
        let bookmark = url
            .bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
                NSURLBookmarkCreationOptions::SuitableForBookmarkFile,
                None,
                None,
            )
            .unwrap();
        let alias_url = NSURL::fileURLWithPath(&NSString::from_str(alias.to_str().unwrap()));
        NSURL::writeBookmarkData_toURL_options_error(&bookmark, &alias_url, 0).unwrap();
        let resolved = resolve_image_url(&alias).unwrap();
        assert_eq!(
            resolved.to_file_path().unwrap().canonicalize().unwrap(),
            target.canonicalize().unwrap()
        );
        assert!(
            super::super::volumes::volume_info(&resolved.to_file_path().unwrap())
                .unwrap()
                .local
        );
    }

    #[test]
    fn quick_look_preserves_geometry_channels_and_premultiplied_alpha() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("色 sample.png");
        image::RgbaImage::from_fn(320, 160, |_, y| {
            image::Rgba(if y < 80 {
                [200, 60, 20, 128]
            } else {
                [20, 70, 240, 255]
            })
        })
        .save(&path)
        .unwrap();
        assert_eq!(original_size(&path), Some((320, 160)));
        let buffer = load(&path, 128, false, &|| false).unwrap();
        let w = CVPixelBufferGetWidth(&buffer);
        let h = CVPixelBufferGetHeight(&buffer);
        assert!(w > 0 && w <= 128 && w == 2 * h, "{w}x{h}");
        let flags = CVPixelBufferLockFlags::ReadOnly;
        assert_eq!(
            // SAFETY: Only this test reads completed pixels under the Core Video read lock.
            unsafe { CVPixelBufferLockBaseAddress(&buffer, flags) },
            kCVReturnSuccess
        );
        let base = CVPixelBufferGetBaseAddress(&buffer).cast::<u8>();
        let stride = CVPixelBufferGetBytesPerRow(&buffer);
        let samples = [h / 4, h * 3 / 4].map(|y| {
            let offset = y * stride + (w / 2) * 4;
            // SAFETY: Each complete four-byte sample lies within its locked row.
            unsafe { base.wrapping_add(offset).cast::<[u8; 4]>().read() }
        });
        assert_eq!(
            // SAFETY: Matches the successful read lock above.
            unsafe { CVPixelBufferUnlockBaseAddress(&buffer, flags) },
            kCVReturnSuccess
        );
        for (actual, expected) in samples
            .into_iter()
            .zip([[10, 30, 100, 128], [240, 70, 20, 255]])
        {
            assert!(
                actual
                    .into_iter()
                    .zip(expected)
                    .all(|(a, b)| a.abs_diff(b) <= 3),
                "{actual:?} expected {expected:?}"
            );
        }
    }

    #[test]
    fn in_memory_decode_bounds_size_preserves_alpha_and_applies_exif_orientation() {
        assert_eq!(
            load_rgba_bytes(b"", 64, &|| false).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            load_rgba_bytes(b"not-an-image", 64, &|| true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(
            load_rgba_bytes(b"not-an-image", 64, &|| false)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );

        let mut png = Vec::new();
        image::RgbaImage::from_fn(320, 160, |_, y| {
            image::Rgba(if y < 80 {
                [200, 60, 20, 128]
            } else {
                [20, 70, 240, 255]
            })
        })
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();

        let (w, h, rgba) = load_rgba_bytes(&png, 128, &|| false).unwrap();
        assert_eq!((w, h), (128, 64));
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        let top = ((h / 4) * w + w / 2) as usize * 4;
        let bottom = ((h * 3 / 4) * w + w / 2) as usize * 4;
        for (actual, expected) in [
            (&rgba[top..top + 4], [200u8, 60, 20, 128]),
            (&rgba[bottom..bottom + 4], [20u8, 70, 240, 255]),
        ] {
            assert!(
                actual
                    .iter()
                    .copied()
                    .zip(expected)
                    .all(|(a, b)| a.abs_diff(b) <= 4),
                "{actual:?} expected {expected:?}"
            );
        }

        // Smaller images stay at their natural size when `side` is larger.
        let mut small = Vec::new();
        image::RgbaImage::from_pixel(16, 8, image::Rgba([10, 200, 30, 255]))
            .write_to(
                &mut std::io::Cursor::new(&mut small),
                image::ImageFormat::Png,
            )
            .unwrap();
        let (sw, sh, _) = load_rgba_bytes(&small, 4096, &|| false).unwrap();
        assert_eq!((sw, sh), (16, 8));

        // EXIF Orientation = 6 (90° CW): a 12x6 JPEG decodes as 6x12.
        let mut jpeg = Vec::new();
        image::RgbImage::from_fn(12, 6, |_, y| {
            if y < 3 {
                image::Rgb([240, 20, 20])
            } else {
                image::Rgb([20, 40, 240])
            }
        })
        .write_to(
            &mut std::io::Cursor::new(&mut jpeg),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
        // Inject a minimal APP1 Exif segment with Orientation = 6 right after SOI (FF D8).
        let exif_app1: [u8; 32] = [
            0xFF, 0xE1, 0x00, 0x1E, // APP1, length 30
            b'E', b'x', b'i', b'f', 0x00, 0x00, // Exif header
            b'M', b'M', 0x00, 0x2A, // Big-endian TIFF
            0x00, 0x00, 0x00, 0x08, // IFD0 offset = 8
            0x00, 0x01, // 1 entry
            0x01, 0x12, // Tag: Orientation (0x0112)
            0x00, 0x03, // Type: SHORT
            0x00, 0x00, 0x00, 0x01, // Count: 1
            0x00, 0x06, 0x00, 0x00, // Value: 6 (90° CW)
        ];
        let mut oriented = Vec::with_capacity(jpeg.len() + exif_app1.len());
        oriented.extend_from_slice(&jpeg[..2]);
        oriented.extend_from_slice(&exif_app1);
        oriented.extend_from_slice(&jpeg[2..]);
        let (ow, oh, _) = load_rgba_bytes(&oriented, 4096, &|| false).unwrap();
        assert_eq!((ow, oh), (6, 12));
    }
}
