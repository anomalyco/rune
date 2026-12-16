#![forbid(unsafe_code)]
//! Lightweight API-identical stubs compiled when `rune-image`'s `runtime` feature (and every codec
//! feature that implies it) is disabled.
//!
//! Preserves every public type, trait, constant, field, and method signature exported by
//! `rune-image` while omitting the async decode queue, cache, shelf pixel atlas, linear-light mip
//! generator and sRGB LUTs, GPU residency coordinator, pixel readback, KTX2 decoders, Lottie
//! cache, and OS icon rasterizers.

use std::sync::OnceLock;

use crate::ImageError;

mod atlas;
pub(crate) mod cache;
mod gpu;
pub(crate) mod lottie;
pub mod pixels;

pub(crate) use cache::image;
pub(crate) use gpu::{gpu_upload, residency, shelf};

const RUNTIME_DISABLED_MSG: &str = "image runtime requires rune-image's `runtime` feature";

pub(crate) fn runtime_disabled_error_ref() -> &'static ImageError {
    static ERR: OnceLock<ImageError> = OnceLock::new();
    ERR.get_or_init(|| ImageError(RUNTIME_DISABLED_MSG.into()))
}

#[cold]
#[inline(never)]
pub(crate) fn runtime_disabled_error() -> ImageError {
    ImageError(RUNTIME_DISABLED_MSG.into())
}

pub(crate) mod animated {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    const MIN_RATE: f32 = 0.01;
    const MAX_RATE: f32 = 64.0;

    struct StubControlState {
        playing: AtomicBool,
        looping: AtomicBool,
        rate_bits: AtomicU32,
    }

    #[derive(Clone)]
    pub struct AnimationControl {
        inner: Arc<StubControlState>,
    }

    impl Default for AnimationControl {
        #[inline]
        fn default() -> Self {
            Self::new()
        }
    }

    impl std::fmt::Debug for AnimationControl {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("AnimationControl")
                .field("playing", &self.is_playing())
                .field("rate", &self.rate())
                .field("looping", &self.looping())
                .field("time", &0.0_f64)
                .field("frame", &0_usize)
                .finish()
        }
    }

    impl AnimationControl {
        #[inline]
        pub fn new() -> Self {
            Self {
                inner: Arc::new(StubControlState {
                    playing: AtomicBool::new(true),
                    looping: AtomicBool::new(true),
                    rate_bits: AtomicU32::new(1.0_f32.to_bits()),
                }),
            }
        }

        #[inline]
        pub fn play(&self) {
            self.inner.playing.store(true, Ordering::Release);
        }

        #[inline]
        pub fn pause(&self) {
            self.inner.playing.store(false, Ordering::Release);
        }

        #[inline]
        pub fn is_playing(&self) -> bool {
            self.inner.playing.load(Ordering::Acquire)
        }

        #[inline]
        pub fn set_rate(&self, rate: f32) {
            if !rate.is_finite() || rate <= 0.0 {
                return;
            }
            let clamped = rate.clamp(MIN_RATE, MAX_RATE);
            self.inner
                .rate_bits
                .store(clamped.to_bits(), Ordering::Release);
        }

        #[inline]
        pub fn rate(&self) -> f32 {
            f32::from_bits(self.inner.rate_bits.load(Ordering::Acquire))
        }

        #[inline]
        pub fn set_looping(&self, looping: bool) {
            self.inner.looping.store(looping, Ordering::Release);
        }

        #[inline]
        pub fn looping(&self) -> bool {
            self.inner.looping.load(Ordering::Acquire)
        }

        #[inline]
        pub fn seek(&self, _secs: f64) {}

        #[inline]
        pub fn seek_frame(&self, _index: usize) {}

        #[inline]
        pub fn step(&self, _delta: isize) {
            self.inner.playing.store(false, Ordering::Release);
        }

        #[inline]
        pub fn time(&self) -> f64 {
            0.0
        }

        #[inline]
        pub fn current_frame(&self) -> usize {
            0
        }
    }
}

pub(crate) mod app_icon {
    use std::path::Path;

    use super::runtime_disabled_error;
    use crate::ImageError;

    pub fn app_icon_rgba(_path: &Path, _px: u32) -> Result<(u32, u32, Vec<u8>), ImageError> {
        Err(runtime_disabled_error())
    }
}

pub(crate) mod blocks {
    use std::sync::Arc;

    use crate::ColorGamut;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum BlockFormat {
        Astc { w: u8, h: u8 },
        Bc7,
    }

    impl BlockFormat {
        #[inline]
        pub const fn block_dimensions(self) -> (u32, u32) {
            match self {
                Self::Astc { w, h } => (w as u32, h as u32),
                Self::Bc7 => (4, 4),
            }
        }

        #[inline]
        pub const fn block_bytes(self) -> usize {
            16
        }

        #[inline]
        pub const fn is_valid(self) -> bool {
            match self {
                Self::Bc7 => true,
                Self::Astc { w, h } => matches!(
                    (w, h),
                    (4, 4)
                        | (5, 4)
                        | (5, 5)
                        | (6, 5)
                        | (6, 6)
                        | (8, 5)
                        | (8, 6)
                        | (8, 8)
                        | (10, 5)
                        | (10, 6)
                        | (10, 8)
                        | (10, 10)
                        | (12, 10)
                        | (12, 12)
                ),
            }
        }

        #[inline]
        pub const fn is_astc(self) -> bool {
            matches!(self, Self::Astc { .. })
        }

        #[inline]
        pub const fn is_bc7(self) -> bool {
            matches!(self, Self::Bc7)
        }

        #[inline]
        pub fn level_byte_len(self, width: u32, height: u32) -> Option<usize> {
            if !self.is_valid() || width == 0 || height == 0 {
                return None;
            }
            let (bw, bh) = self.block_dimensions();
            let bx = usize::try_from(width.div_ceil(bw)).ok()?;
            let by = usize::try_from(height.div_ceil(bh)).ok()?;
            bx.checked_mul(by)?.checked_mul(self.block_bytes())
        }
    }

    #[derive(Clone, Debug)]
    pub struct Blocks {
        pub format: BlockFormat,
        pub size: [u32; 2],
        pub levels: Vec<Arc<[u8]>>,
        pub gamut: ColorGamut,
        pub srgb: bool,
        pub premultiplied: bool,
    }

    #[doc(hidden)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct BlockPageMeta {
        pub source_id: u64,
        pub base_size: [u32; 2],
        pub mip_level: u32,
        pub mip_count: u32,
        pub format: BlockFormat,
        pub srgb: bool,
        pub premultiplied: bool,
        pub gamut: ColorGamut,
        pub level_bytes: usize,
        pub total_block_bytes: usize,
        pub generation: u64,
        pub gpu_alloc_id: u64,
        _private: (),
    }
}

pub(crate) mod contain {
    use super::runtime_disabled_error;
    use crate::{ImageError, ImageLimits};

    pub fn raster_rgba_contain(
        _bytes: &[u8],
        _max_width: u32,
        _max_height: u32,
        _limits: ImageLimits,
    ) -> Result<(u32, u32, Vec<u8>), ImageError> {
        Err(runtime_disabled_error())
    }
}

pub(crate) mod cover {
    use super::runtime_disabled_error;
    use crate::{ImageError, ImageLimits};

    pub fn raster_rgba_cover(
        _bytes: &[u8],
        _px: u32,
        _limits: ImageLimits,
    ) -> Result<Vec<u8>, ImageError> {
        Err(runtime_disabled_error())
    }
}

pub(crate) mod decode {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct RgbaImage {
        width: u32,
        height: u32,
        data: Vec<u8>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RgbaPixel(pub [u8; 4]);

    impl std::ops::Index<usize> for RgbaPixel {
        type Output = u8;

        #[inline]
        fn index(&self, index: usize) -> &u8 {
            &self.0[index]
        }
    }

    impl RgbaImage {
        #[inline]
        pub fn width(&self) -> u32 {
            self.width
        }

        #[inline]
        pub fn height(&self) -> u32 {
            self.height
        }

        #[inline]
        pub fn dimensions(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        #[inline]
        pub fn as_raw(&self) -> &[u8] {
            &self.data
        }

        #[inline]
        pub fn into_raw(self) -> Vec<u8> {
            self.data
        }

        #[inline]
        #[track_caller]
        pub fn get_pixel(&self, x: u32, y: u32) -> RgbaPixel {
            panic!(
                "pixel coordinates ({x}, {y}) out of bounds for {}x{} image",
                self.width, self.height
            );
        }

        #[inline]
        pub fn pixels(&self) -> impl Iterator<Item = &[u8; 4]> {
            self.data.as_chunks::<4>().0.iter()
        }

        #[inline]
        pub fn pixels_mut(&mut self) -> impl Iterator<Item = &mut [u8; 4]> {
            self.data.as_chunks_mut::<4>().0.iter_mut()
        }
    }
}

pub(crate) mod freedesktop {
    use super::runtime_disabled_error;
    use crate::ImageError;

    pub fn themed_icon_rgba(
        _names: &[&str],
        _theme: Option<&str>,
        _px: u32,
        _scale: u32,
    ) -> Result<Option<(u32, u32, Vec<u8>)>, ImageError> {
        Err(runtime_disabled_error())
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod from_url {
    use std::io::Read;

    use crate::{ImageError, MAX_ALLOC};

    #[doc(hidden)]
    pub fn font_file(url: &str) -> Result<Vec<u8>, ImageError> {
        let path = crate::url_path::file_path(url)?;
        let err = |e: std::io::Error| ImageError(format!("{}: {e}", path.display()));
        let meta = std::fs::metadata(&path).map_err(err)?;
        if !meta.is_file() {
            return Err(ImageError(format!(
                "{}: not a regular file",
                path.display()
            )));
        }
        if meta.len() > MAX_ALLOC {
            return Err(ImageError(format!("{}: file is too large", path.display())));
        }
        let file = std::fs::File::open(&path).map_err(err)?;
        let handle_meta = file.metadata().map_err(err)?;
        if !handle_meta.is_file() {
            return Err(ImageError(format!(
                "{}: not a regular file",
                path.display()
            )));
        }
        let cap = handle_meta.len().min(MAX_ALLOC) as usize;
        let mut out = Vec::with_capacity(cap.min(64 * 1024));
        file.take(MAX_ALLOC.saturating_add(1))
            .read_to_end(&mut out)
            .map_err(err)?;
        if out.len() as u64 > MAX_ALLOC {
            return Err(ImageError(format!("{}: file is too large", path.display())));
        }
        Ok(out)
    }
}

pub(crate) mod heif {
    use std::fmt;

    use crate::ImageError;

    #[derive(Clone, Debug, PartialEq, Eq)]
    #[non_exhaustive]
    pub enum HeifError {
        FeatureDisabled,
        CodecUnavailable(String),
        OverBudget { width: u32, height: u32 },
        InvalidInput(String),
        DecodeFailed(String),
    }

    impl fmt::Display for HeifError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::FeatureDisabled => f.write_str("HEIF/HEIC images need rune's `heif` feature"),
                Self::CodecUnavailable(msg) => write!(f, "HEIF/HEIC codec unavailable: {msg}"),
                Self::OverBudget {
                    width: 0,
                    height: 0,
                } => f.write_str("HEIF/HEIC image exceeds pixel budget"),
                Self::OverBudget { width, height } => {
                    write!(f, "HEIF/HEIC image {width}x{height} exceeds pixel budget")
                }
                Self::InvalidInput(msg) => write!(f, "HEIF/HEIC: {msg}"),
                Self::DecodeFailed(msg) => write!(f, "HEIF/HEIC decode failed: {msg}"),
            }
        }
    }

    impl std::error::Error for HeifError {}

    impl From<HeifError> for ImageError {
        fn from(err: HeifError) -> Self {
            ImageError(err.to_string())
        }
    }

    #[inline]
    pub fn heif_available() -> bool {
        false
    }

    #[inline]
    pub fn heif_release() -> bool {
        false
    }
}

pub(crate) mod mips {
    use super::runtime_disabled_error;
    use crate::ImageError;

    pub(super) fn mip_dimensions(mut w: u32, mut h: u32, level: usize) -> (u32, u32) {
        for _ in 0..level {
            if w == 1 && h == 1 {
                break;
            }
            w = (w / 2).max(1);
            h = (h / 2).max(1);
        }
        (w, h)
    }

    pub fn mip_chain_bytes(mut w: u32, mut h: u32) -> usize {
        if w == 0 || h == 0 {
            return 0;
        }
        let mut total = 0usize;
        loop {
            let level = (w as usize).saturating_mul(h as usize).saturating_mul(4);
            total = total.saturating_add(level);
            if w == 1 && h == 1 {
                break;
            }
            w = (w / 2).max(1);
            h = (h / 2).max(1);
        }
        total
    }

    pub fn scaled_dimensions(w: u32, h: u32, max_px: u32) -> (u32, u32) {
        let longest = w.max(h);
        if max_px == 0 || longest <= max_px {
            return (w, h);
        }
        if w >= h {
            let nh = ((f64::from(h) * f64::from(max_px)) / f64::from(w))
                .round()
                .clamp(1.0, f64::from(max_px)) as u32;
            (max_px, nh)
        } else {
            let nw = ((f64::from(w) * f64::from(max_px)) / f64::from(h))
                .round()
                .clamp(1.0, f64::from(max_px)) as u32;
            (nw, max_px)
        }
    }

    pub fn downsample_rgba(
        _width: u32,
        _height: u32,
        _rgba: &[u8],
        _dst_width: u32,
        _dst_height: u32,
    ) -> Result<Vec<u8>, ImageError> {
        Err(runtime_disabled_error())
    }
}

pub(crate) mod probe {
    use super::runtime_disabled_error;
    use crate::{ImageError, ImageLimits};

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    #[non_exhaustive]
    pub enum RasterFormat {
        Png,
        Jpeg,
        Gif,
        Webp,
        Bmp,
        Ico,
        Avif,
        Jxl,
        Exr,
        Ktx2,
        Heif,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct RasterInfo {
        pub encoded_size: [u32; 2],
        pub upright_size: Option<[u32; 2]>,
    }

    pub fn probe_raster(_bytes: &[u8], _limits: ImageLimits) -> Result<RasterInfo, ImageError> {
        Err(runtime_disabled_error())
    }

    pub fn probe_raster_with_format(
        _bytes: &[u8],
        _limits: ImageLimits,
    ) -> Result<(RasterInfo, RasterFormat), ImageError> {
        Err(runtime_disabled_error())
    }
}

pub(crate) mod readback {
    use std::borrow::Cow;

    use crate::ColorGamut;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct FrameRgba {
        pub width: u32,
        pub height: u32,
        pub rgba: Vec<u8>,
        pub gamut: ColorGamut,
    }

    #[doc(hidden)]
    pub enum CopyPixels<'a> {
        Straight {
            width: u32,
            height: u32,
            bytes: Cow<'a, [u8]>,
        },
        PremulMip0 {
            width: u32,
            height: u32,
            bytes: &'a [u8],
        },
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<animated::AnimationControl>();
    assert_send_sync::<atlas::BlockUpload>();
    assert_send_sync::<atlas::DirtyAtlasRect>();
    assert_send_sync::<atlas::DirtyImages>();
    assert_send_sync::<atlas::Held>();
    assert_send_sync::<atlas::ImageAtlas>();
    assert_send_sync::<atlas::ImagePage>();
    assert_send_sync::<atlas::Placed>();
    assert_send_sync::<atlas::RelocatedSlot>();
    assert_send_sync::<atlas::StandaloneUpload>();
    assert_send_sync::<blocks::BlockPageMeta>();
    assert_send_sync::<blocks::Blocks>();
    assert_send_sync::<cache::ImageCache>();
    assert_send_sync::<cache::RgbaError>();
    assert_send_sync::<decode::RgbaImage>();
    assert_send_sync::<decode::RgbaPixel>();
    assert_send_sync::<gpu_upload::GpuResidentSlot>();
    assert_send_sync::<gpu_upload::GpuUploadPayload>();
    assert_send_sync::<gpu_upload::PublishedTail>();
    assert_send_sync::<heif::HeifError>();
    assert_send_sync::<image::Image>();
    assert_send_sync::<lottie::Lottie>();
    assert_send_sync::<lottie::LottieCache>();
    assert_send_sync::<pixels::Pixels>();
    assert_send_sync::<probe::RasterFormat>();
    assert_send_sync::<probe::RasterInfo>();
    assert_send_sync::<readback::FrameRgba>();
    assert_send_sync::<residency::HeadRegistration>();
    assert_send_sync::<shelf::SharedTailPageRef>();
    assert_send_sync::<shelf::TailShelfAllocator>();
};
