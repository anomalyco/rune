//! Lightweight `ImageCache`, `Image`, `RgbaError`, and `LottieCache` stubs compiled when
//! `runtime` is off.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use super::gpu::residency::{GpuBudget, GpuStats};
use crate::{Blocks, ImageError, ImageId, ImageLimits, Pixels, SurfaceFit};
use image::Image;

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RgbaError {
    DimensionsTooLarge {
        width: u32,
        height: u32,
        max_side: u32,
    },
    ByteLengthMismatch {
        expected: usize,
        actual: usize,
    },
    WorkerStopped,
}

impl fmt::Display for RgbaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DimensionsTooLarge {
                width,
                height,
                max_side,
            } => write!(
                f,
                "RGBA dimensions {width}x{height} exceed maximum side of {max_side} px"
            ),
            Self::ByteLengthMismatch { expected, actual } => write!(
                f,
                "RGBA byte length {actual} does not match expected {expected} bytes"
            ),
            Self::WorkerStopped => f.write_str("image worker stopped"),
        }
    }
}

impl std::error::Error for RgbaError {}

impl From<RgbaError> for ImageError {
    fn from(err: RgbaError) -> Self {
        ImageError(err.to_string())
    }
}

#[derive(Debug)]
#[must_use = "dropping an unfulfilled ImageSlot immediately fails the reserved Image"]
pub struct ImageSlot {
    _private: (),
}

impl ImageSlot {
    #[inline]
    pub fn is_wanted(&self) -> bool {
        false
    }

    #[inline]
    pub fn load(self, _bytes: impl Into<Arc<[u8]>>) {}

    #[inline]
    pub fn fail(self, _err: ImageError) {}
}

pub struct ImageCache {
    default_limits: ImageLimits,
}

impl ImageCache {
    #[inline]
    pub fn new(_waker: rune_core::Waker) -> Self {
        Self {
            default_limits: ImageLimits::new(),
        }
    }

    #[inline]
    pub fn with_default_limits(mut self, limits: ImageLimits) -> Self {
        self.default_limits = limits;
        self
    }

    #[inline]
    pub fn default_limits(&self) -> ImageLimits {
        self.default_limits
    }

    #[inline]
    pub fn with_persistent_cache(self, _cache: crate::PersistentCache) -> Self {
        self
    }

    #[inline]
    pub fn persistent_cache(&self) -> Option<&crate::PersistentCache> {
        None
    }

    #[inline]
    pub fn evict(&self, _id: ImageId) -> bool {
        false
    }

    #[inline]
    pub fn set_gpu_budget(_budget: Option<GpuBudget>) {}

    #[inline]
    pub fn gpu_budget() -> Option<GpuBudget> {
        None
    }

    #[inline]
    pub fn gpu_stats() -> GpuStats {
        GpuStats::default()
    }

    #[inline]
    pub fn set_default_svg_fonts(_options: &crate::SvgRasterOptions) -> Result<(), ImageError> {
        Err(ImageError("SVG images need rune's `svg` feature".into()))
    }

    #[inline]
    pub fn rgba(&self, _width: u32, _height: u32, _bytes: impl Into<Arc<[u8]>>) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn rgba_keyed(
        &self,
        _key: ImageId,
        _width: u32,
        _height: u32,
        _bytes: impl Into<Arc<[u8]>>,
    ) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn rgba_animated_keyed(
        &self,
        _key: ImageId,
        _animation: crate::AnimatedRgba,
        _limits: ImageLimits,
    ) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn rgba_into(
        &self,
        _target: &Pixels,
        _width: u32,
        _height: u32,
        _bytes: impl Into<Arc<[u8]>>,
    ) {
    }

    #[inline]
    pub fn try_rgba_into(
        &self,
        _target: &Pixels,
        _width: u32,
        _height: u32,
        _bytes: impl Into<Arc<[u8]>>,
    ) -> Result<(), RgbaError> {
        Err(RgbaError::WorkerStopped)
    }

    #[inline]
    pub fn reserve_keyed(&self, _key: ImageId) -> (Image, Option<ImageSlot>) {
        (Image::disabled(), None)
    }

    #[inline]
    pub fn reserve_keyed_with_limits(
        &self,
        _key: ImageId,
        _limits: ImageLimits,
    ) -> (Image, Option<ImageSlot>) {
        (Image::disabled(), None)
    }

    #[inline]
    pub fn reserve_keyed_resized(
        &self,
        _key: ImageId,
        _size_pt: [f32; 2],
        _scale: f32,
        _fit: SurfaceFit,
    ) -> (Image, Option<ImageSlot>) {
        (Image::disabled(), None)
    }

    #[inline]
    pub fn reserve_keyed_resized_with_limits(
        &self,
        _key: ImageId,
        _size_pt: [f32; 2],
        _scale: f32,
        _fit: SurfaceFit,
        _limits: ImageLimits,
    ) -> (Image, Option<ImageSlot>) {
        (Image::disabled(), None)
    }

    #[inline]
    pub fn fetch_keyed<F>(&self, _key: ImageId, _fetcher: F) -> Image
    where
        F: FnOnce(usize) -> Result<Arc<[u8]>, ImageError> + Send + 'static,
    {
        Image::disabled()
    }

    #[inline]
    pub fn fetch_keyed_with_limits<F>(
        &self,
        _key: ImageId,
        _limits: ImageLimits,
        _fetcher: F,
    ) -> Image
    where
        F: FnOnce(usize) -> Result<Arc<[u8]>, ImageError> + Send + 'static,
    {
        Image::disabled()
    }

    #[inline]
    pub fn fetch_keyed_scaled<F>(
        &self,
        _key: ImageId,
        _size_pt: f32,
        _scale: f32,
        _fetcher: F,
    ) -> Image
    where
        F: FnOnce(usize) -> Result<Arc<[u8]>, ImageError> + Send + 'static,
    {
        Image::disabled()
    }

    #[inline]
    pub fn fetch_keyed_scaled_with_limits<F>(
        &self,
        _key: ImageId,
        _size_pt: f32,
        _scale: f32,
        _limits: ImageLimits,
        _fetcher: F,
    ) -> Image
    where
        F: FnOnce(usize) -> Result<Arc<[u8]>, ImageError> + Send + 'static,
    {
        Image::disabled()
    }

    #[inline]
    pub fn fetch_persistent<F>(&self, _key: ImageId, _fetcher: F) -> Image
    where
        F: FnOnce(crate::ConditionalRequest) -> Result<crate::FetchResponse, ImageError>
            + Send
            + 'static,
    {
        Image::disabled()
    }

    #[inline]
    pub fn fetch_persistent_with_limits<F>(
        &self,
        _key: ImageId,
        _limits: ImageLimits,
        _fetcher: F,
    ) -> Image
    where
        F: FnOnce(crate::ConditionalRequest) -> Result<crate::FetchResponse, ImageError>
            + Send
            + 'static,
    {
        Image::disabled()
    }

    #[inline]
    pub fn fetch_persistent_scaled<F>(
        &self,
        _key: ImageId,
        _size_pt: f32,
        _scale: f32,
        _fetcher: F,
    ) -> Image
    where
        F: FnOnce(crate::ConditionalRequest) -> Result<crate::FetchResponse, ImageError>
            + Send
            + 'static,
    {
        Image::disabled()
    }

    #[inline]
    pub fn fetch_persistent_scaled_with_limits<F>(
        &self,
        _key: ImageId,
        _size_pt: f32,
        _scale: f32,
        _limits: ImageLimits,
        _fetcher: F,
    ) -> Image
    where
        F: FnOnce(crate::ConditionalRequest) -> Result<crate::FetchResponse, ImageError>
            + Send
            + 'static,
    {
        Image::disabled()
    }

    #[inline]
    pub fn load(&self, _bytes: impl Into<Arc<[u8]>>) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn load_with_limits(&self, _bytes: impl Into<Arc<[u8]>>, _limits: ImageLimits) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn blocks(&self, _key: ImageId, _blocks: Blocks) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn load_keyed(&self, _key: ImageId, _bytes: impl Into<Arc<[u8]>>) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn load_keyed_with_limits(
        &self,
        _key: ImageId,
        _bytes: impl Into<Arc<[u8]>>,
        _limits: ImageLimits,
    ) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn load_scaled(&self, _bytes: impl Into<Arc<[u8]>>, _size_pt: f32, _scale: f32) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn load_scaled_with_limits(
        &self,
        _bytes: impl Into<Arc<[u8]>>,
        _size_pt: f32,
        _scale: f32,
        _limits: ImageLimits,
    ) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn load_resized(
        &self,
        _bytes: impl Into<Arc<[u8]>>,
        _size_pt: [f32; 2],
        _scale: f32,
        _fit: SurfaceFit,
    ) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn load_resized_with_limits(
        &self,
        _bytes: impl Into<Arc<[u8]>>,
        _size_pt: [f32; 2],
        _scale: f32,
        _fit: SurfaceFit,
        _limits: ImageLimits,
    ) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn svg(&self, _bytes: impl Into<Arc<[u8]>>, _size_pt: f32, _scale: f32) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn load_mime(
        &self,
        _bytes: impl Into<Arc<[u8]>>,
        _mime: &str,
        _size_pt: f32,
        _scale: f32,
    ) -> Image {
        Image::disabled()
    }

    fn disabled_file(path: &Path) -> Image {
        let url = Some(Arc::<str>::from(path.to_string_lossy()));
        Image::disabled_with_url(url, None)
    }

    #[inline]
    pub fn file(&self, path: impl AsRef<Path>, _size_pt: f32, _scale: f32) -> Image {
        Self::disabled_file(path.as_ref())
    }

    #[inline]
    pub fn file_with_limits(
        &self,
        path: impl AsRef<Path>,
        _size_pt: f32,
        _scale: f32,
        _limits: ImageLimits,
    ) -> Image {
        Self::disabled_file(path.as_ref())
    }

    #[inline]
    pub fn file_scaled(&self, path: impl AsRef<Path>, _size_pt: f32, _scale: f32) -> Image {
        Self::disabled_file(path.as_ref())
    }

    #[inline]
    pub fn file_scaled_with_limits(
        &self,
        path: impl AsRef<Path>,
        _size_pt: f32,
        _scale: f32,
        _limits: ImageLimits,
    ) -> Image {
        Self::disabled_file(path.as_ref())
    }

    #[inline]
    pub fn file_resized(
        &self,
        path: impl AsRef<Path>,
        _size_pt: [f32; 2],
        _scale: f32,
        _fit: SurfaceFit,
    ) -> Image {
        Self::disabled_file(path.as_ref())
    }

    #[inline]
    pub fn file_resized_with_limits(
        &self,
        path: impl AsRef<Path>,
        _size_pt: [f32; 2],
        _scale: f32,
        _fit: SurfaceFit,
        _limits: ImageLimits,
    ) -> Image {
        Self::disabled_file(path.as_ref())
    }

    #[inline]
    pub fn app_icon(&self, _path: impl AsRef<Path>, _size_pt: f32) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn app_icon_scaled(&self, _path: impl AsRef<Path>, _size_pt: f32, _scale: f32) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn themed_icon(
        &self,
        _names: &[&str],
        _theme: Option<&str>,
        _size_pt: f32,
        _scale: f32,
    ) -> Image {
        Image::disabled()
    }

    #[inline]
    pub fn url(&self, url: &str, _size_pt: f32, _scale: f32) -> Image {
        Image::disabled_with_url(Some(Arc::from(url)), None)
    }

    pub fn url_set(&self, sources: &[(&str, u32)], size_pt: f32, scale: f32) -> Image {
        let need = (size_pt * scale).ceil();
        let mut sorted = sources.to_vec();
        rune_core::sort::sort_by_u64_key_stable(&mut sorted, |s| u64::from(s.1));
        let Some(&(url, _)) = sorted.iter().find(|s| s.1 as f32 >= need).or(sorted.last()) else {
            return Image::disabled_with_url(Some(Arc::from("")), None);
        };
        let mut srcset = String::with_capacity(sorted.iter().map(|(u, _)| u.len() + 10).sum());
        for (i, (u, w)) in sorted.iter().enumerate() {
            if i > 0 {
                srcset.push_str(", ");
            }
            fmt::Write::write_fmt(&mut srcset, format_args!("{u} {w}w")).ok();
        }
        Image::disabled_with_url(Some(Arc::from(url)), Some(Arc::from(srcset)))
    }
}

pub(crate) mod image {
    use std::fmt;
    use std::sync::Arc;

    use super::super::animated::AnimationControl;
    use super::super::runtime_disabled_error_ref;
    use crate::{ColorGamut, CopyPixels, FrameRgba, ImageError, ImageId, Pixels};

    #[derive(Clone)]
    pub struct Image(Pixels);

    impl fmt::Debug for Image {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("Image")
                .field("id", &self.id())
                .field("size", &self.size())
                .finish()
        }
    }

    impl Image {
        #[inline]
        pub(super) fn disabled() -> Self {
            Self(Pixels::new())
        }

        #[inline]
        pub(super) fn disabled_with_url(url: Option<Arc<str>>, srcset: Option<Arc<str>>) -> Self {
            Self(Pixels::from_url(url, srcset))
        }

        #[inline]
        pub fn pixels(&self) -> &Pixels {
            &self.0
        }

        #[inline]
        pub fn controlled(&self, _control: &AnimationControl) -> Pixels {
            self.0.clone()
        }

        #[inline]
        pub fn id(&self) -> ImageId {
            [0; 32]
        }

        #[inline]
        pub fn size(&self) -> Option<[u32; 2]> {
            None
        }

        #[inline]
        pub fn intrinsic_size(&self) -> Option<[f32; 2]> {
            None
        }

        #[inline]
        pub fn decoded_bytes(&self) -> usize {
            0
        }

        #[inline]
        pub fn is_animated(&self) -> bool {
            false
        }

        #[inline]
        pub fn frame_count(&self) -> usize {
            0
        }

        #[inline]
        pub fn duration(&self) -> Option<f64> {
            None
        }

        #[inline]
        pub fn frame_ends(&self) -> Option<&[f64]> {
            None
        }

        #[inline]
        pub fn gamut(&self) -> ColorGamut {
            ColorGamut::Srgb
        }

        #[inline]
        pub fn is_ready(&self) -> bool {
            true
        }

        #[inline]
        pub fn warm(&self) {}

        #[inline]
        pub fn is_resident(&self) -> bool {
            false
        }

        #[doc(hidden)]
        #[inline]
        pub fn is_resident_on(&self, _device_key: u64) -> bool {
            false
        }

        #[inline]
        pub fn error(&self) -> Option<&ImageError> {
            Some(runtime_disabled_error_ref())
        }

        #[inline]
        pub fn is_not_found(&self) -> bool {
            false
        }

        #[inline]
        pub fn wait(&self) -> Result<[u32; 2], &ImageError> {
            Err(runtime_disabled_error_ref())
        }

        #[inline]
        pub fn to_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
            None
        }

        #[inline]
        pub fn mip_count(&self) -> usize {
            0
        }

        #[inline]
        pub fn mip_level_for(&self, _drawn: [f32; 2]) -> Option<usize> {
            None
        }

        #[inline]
        pub fn with_mip<R>(
            &self,
            _level: usize,
            _f: impl FnOnce(u32, u32, &[u8]) -> R,
        ) -> Option<R> {
            None
        }

        #[inline]
        pub fn mip_to_rgba(&self, _level: usize) -> Option<(u32, u32, Vec<u8>)> {
            None
        }

        #[inline]
        pub fn frame_rgba(&self, _index: usize) -> Option<FrameRgba> {
            None
        }

        #[inline]
        pub fn frames_rgba(&self) -> Option<crate::FrameRgbaIter> {
            None
        }

        #[doc(hidden)]
        #[inline]
        pub fn with_copy_pixels<R>(&self, _f: impl FnOnce(CopyPixels<'_>) -> R) -> Option<R> {
            None
        }
    }
}
