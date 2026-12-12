use crate::{DevicePixels, Pixels, Result, SharedString, Size, size};
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2_core_foundation::CFRetained;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetDataSize, CVPixelBufferGetHeight,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth, kCVPixelFormatType_32BGRA,
};
use smallvec::SmallVec;

use image::{Delay, Frame};
use std::{
    borrow::Cow,
    fmt,
    hash::Hash,
    sync::atomic::{AtomicUsize, Ordering::SeqCst},
};

/// A source of assets for this app to use.
pub trait AssetSource: 'static + Send + Sync {
    /// Load the given asset from the source path.
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>>;

    /// List the assets at the given path.
    fn list(&self, path: &str) -> Result<Vec<SharedString>>;
}

impl AssetSource for () {
    fn load(&self, _path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(None)
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(vec![])
    }
}

/// A unique identifier for the image cache
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct ImageId(pub usize);

#[derive(PartialEq, Eq, Hash, Clone)]
#[expect(missing_docs)]
pub struct RenderImageParams {
    pub image_id: ImageId,
    pub frame_index: usize,
}

/// A cached and processed image, in BGRA format
pub struct RenderImage {
    /// The ID associated with this image
    pub id: ImageId,
    /// The scale factor of this image on render.
    pub(crate) scale_factor: f32,
    data: SmallVec<[Frame; 1]>,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    native: Option<NativeImage>,
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
struct NativeImage(CFRetained<CVPixelBuffer>);

// SAFETY: Construction requires completed producer work and immutable pixels until the last
// retained buffer is released. CoreVideo retains the backing storage across threads.
#[cfg(any(target_os = "macos", target_os = "ios"))]
unsafe impl Send for NativeImage {}
// SAFETY: The same immutable-buffer contract permits concurrent rendering reads.
#[cfg(any(target_os = "macos", target_os = "ios"))]
unsafe impl Sync for NativeImage {}

static NEXT_IMAGE_ID: AtomicUsize = AtomicUsize::new(0);

impl PartialEq for RenderImage {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for RenderImage {}

impl RenderImage {
    /// Create a new image from the given data.
    pub fn new(data: impl Into<SmallVec<[Frame; 1]>>) -> Self {
        Self {
            id: ImageId(NEXT_IMAGE_ID.fetch_add(1, SeqCst)),
            scale_factor: 1.0,
            data: data.into(),
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            native: None,
        }
    }

    /// Create a static image backed by an immutable premultiplied BGRA CoreVideo buffer.
    /// No CPU pixel copy or atlas upload is performed.
    ///
    /// # Safety
    /// Producer GPU work must have completed. The buffer's pixels must remain immutable while
    /// any retained reference exists, including references held by scenes and GPU commands.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub unsafe fn from_pixel_buffer(buffer: CFRetained<CVPixelBuffer>) -> Result<Self> {
        anyhow::ensure!(
            CVPixelBufferGetPixelFormatType(&buffer) == kCVPixelFormatType_32BGRA,
            "native image requires premultiplied BGRA8"
        );
        anyhow::ensure!(
            CVPixelBufferGetWidth(&buffer) > 0 && CVPixelBufferGetHeight(&buffer) > 0,
            "native image has empty dimensions"
        );
        let mut image = Self::new(SmallVec::new());
        image.native = Some(NativeImage(buffer));
        Ok(image)
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub(crate) fn pixel_buffer(&self, frame: usize) -> Option<&CFRetained<CVPixelBuffer>> {
        self.native
            .as_ref()
            .filter(|_| frame == 0)
            .map(|native| &native.0)
    }

    /// Storage occupied by one frame, including native row padding.
    pub fn byte_len(&self, frame: usize) -> usize {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if let Some(buffer) = self.pixel_buffer(frame) {
            return CVPixelBufferGetDataSize(buffer);
        }
        self.as_bytes(frame).map_or(0, <[u8]>::len)
    }

    /// Convert this image into a byte slice.
    pub fn as_bytes(&self, frame_index: usize) -> Option<&[u8]> {
        self.data
            .get(frame_index)
            .map(|frame| frame.buffer().as_raw().as_slice())
    }

    /// Get the size of this image, in pixels.
    pub fn size(&self, frame_index: usize) -> Size<DevicePixels> {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if let Some(buffer) = self.pixel_buffer(frame_index) {
            return size(
                (CVPixelBufferGetWidth(buffer) as u32).into(),
                (CVPixelBufferGetHeight(buffer) as u32).into(),
            );
        }
        self.data
            .get(frame_index)
            .map(|frame| {
                let (width, height) = frame.buffer().dimensions();
                size(width.into(), height.into())
            })
            .unwrap_or_default()
    }

    /// Get the size of this image, in pixels for display, adjusted for the scale factor.
    pub(crate) fn render_size(&self, frame_index: usize) -> Size<Pixels> {
        self.size(frame_index)
            .map(|v| (v.0 as f32 / self.scale_factor).into())
    }

    /// Get the delay of this frame from the previous
    pub fn delay(&self, frame_index: usize) -> Delay {
        self.data
            .get(frame_index)
            .map(|frame| frame.delay())
            .unwrap_or(Delay::from_numer_denom_ms(100, 1))
    }

    /// Get the number of frames for this image.
    pub fn frame_count(&self) -> usize {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if self.native.is_some() {
            return 1;
        }
        self.data.len()
    }
}

impl fmt::Debug for RenderImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImageData")
            .field("id", &self.id)
            .field("size", &self.data.first().map(|f| f.buffer().dimensions()))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smallvec::SmallVec;

    #[test]
    fn empty_render_image_does_not_panic() {
        let image = RenderImage::new(SmallVec::new());
        assert_eq!(image.frame_count(), 0);
        assert_eq!(image.size(0), Size::default());
        assert_eq!(image.as_bytes(0), None);
        assert_eq!(image.render_size(0), Size::default());
        assert_eq!(image.delay(0), Delay::from_numer_denom_ms(100, 1));
        let _ = format!("{image:?}");
    }
}
