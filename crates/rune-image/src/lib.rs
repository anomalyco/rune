//! Content-addressed image decoding, embedded RGB ICC-to-sRGB colour management, linear-light mip
//! generation, dynamic pixel buffers (`pixels`), SVG, AVIF and JPEG XL codecs, OS app icon rasterization
//! and surface placement math. Decode, ICC conversion and mip generation run off the UI thread on
//! shared decoder workers, never in a view or a render frame. Apps normally reach this crate
//! through `rune` (`rune::image`, `rune::Pixels`).

use std::sync::{Arc, OnceLock};

pub(crate) mod animated;
mod app_icon;
mod atlas;
mod avif;
mod blocks;
mod cache;
#[doc(hidden)]
pub mod color_info;
mod decode;
#[cfg(test)]
mod decode_tests;
mod freedesktop;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod freedesktop_tests;
mod from_url;
mod gpu_only;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod gpu_only_tests;
#[cfg(feature = "svg")]
mod gzip;
#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"), feature = "svg")), allow(dead_code))]
mod header;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
mod icc;
#[cfg(test)]
mod icc_tests;
mod image;
mod jxl;
pub(crate) mod ktx2;
mod limits;
mod lottie;
#[cfg(test)]
mod mip_tests;
mod mips;
mod pdf;
#[doc(hidden)]
pub mod pixels;
#[doc(hidden)]
pub mod place;
mod probe;
mod readback;
mod scaled;
#[cfg(test)]
mod scaled_tests;
mod shelf;
mod slots;
mod svg;
#[cfg(test)]
mod tests;

pub use animated::AnimationControl;
pub use app_icon::app_icon_rgba;
#[doc(hidden)]
pub use blocks::BlockPageMeta;
pub use blocks::{BlockFormat, Blocks};
pub use cache::{ImageCache, RgbaError};
pub use color_info::{
    ColorInfo, DEFAULT_HDR_PEAK_NITS, Matrix, PQ_PEAK_NITS, SDR_REFERENCE_WHITE_NITS, Transfer,
    pq_eotf, pq_inv_eotf,
};
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[doc(hidden)]
pub use decode::png_rgba_bytes;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
pub use decode::png_rgba8;
pub use freedesktop::themed_icon_rgba;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[doc(hidden)]
pub use from_url::font_file;
pub use image::Image;
pub use limits::ImageLimits;
pub use lottie::{Lottie, LottieCache, LottieCacheConfig, LottieCacheStats, LottieId, LottieStatus, LottieUrlPolicy};
#[doc(hidden)]
pub use mips::downsample_rgba_to as downsample_rgba;
#[doc(hidden)]
pub use mips::scaled_dimensions;
pub use pdf::{PageImage, PdfPreview, PdfPreviewError};
pub use pixels::Pixels;
pub use place::{Align, ImageFilter, PixelsWrap, SurfaceFit, SurfacePlace};
pub use probe::{RasterInfo, probe_raster};
#[doc(hidden)]
pub use readback::CopyPixels;
pub use readback::FrameRgba;
pub use svg::sanitize::{
    SanitizedSvg, SvgDiagnostic, SvgDiagnosticKind, SvgLimits, admit_icon_svg, sanitize_svg,
};
#[doc(hidden)]
pub use svg::svg_rgba;
pub use svg::svg_rgba_cover;

// Sibling modules and the crate's tests still reach these through the crate root.
pub(crate) use decode::icon_pixels;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use decode::read_regular_file;
#[cfg(test)]
pub(crate) use decode::{DECODERS, browser_decodes, decode, decode_scaled, wanted};
pub(crate) use gpu_only::{GpuOnlyImage, ReloadSpec};
pub(crate) use image::Input;
#[cfg(test)]
use mips::byte;
#[cfg(test)]
use mips::mip_chain;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
use mips::mip_chain_eager;

/// Rust-heap breakdown gauge tracking `ImageAtlas` CPU slot/page tables, `ImageCache` index
/// storage, and `Decoded` pixel/mip heap bytes (strictly disjoint from `rune.image.lottie`).
pub(crate) static IMAGE_CACHES_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.image.caches");

/// Largest image side Rune decodes or accepts on native and web: 8192 pixels, so 8-bit RGBA
/// stays within [`MAX_ALLOC`] before mips.
pub(crate) const MAX_SIDE: u32 = 8192;
/// Largest total pixel count Rune decodes by default (`8192 × 8192`, 256 MiB as RGBA8).
pub(crate) const MAX_PIXELS: u64 = (MAX_SIDE as u64) * (MAX_SIDE as u64);
/// Largest decoded raster buffer Rune allocates: 256 MiB.
pub(crate) const MAX_ALLOC: u64 = 256 * 1024 * 1024;

pub type ImageId = [u8; 32];

/// Colour gamut of a decoded image's stored 8-bit pixels.
///
/// All variants share the sRGB transfer curve so hardware `Rgba8UnormSrgb` sampling and
/// linear-light mip generation work without changing atlas texture format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ColorGamut {
    /// Standard sRGB gamut (untagged images, sRGB profiles, and non-P3 ICC profiles converted to
    /// sRGB).
    #[default]
    Srgb,
    /// Apple Display P3 primaries with the sRGB transfer curve (D65 white point).
    DisplayP3,
    /// ITU-R BT.2020 (Rec. 2020) primaries (D65 white point).
    Bt2020,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageError(pub String);

impl std::fmt::Display for ImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}
impl std::error::Error for ImageError {}

/// Pixels are sRGB-encoded *linear-premultiplied* RGB plus linear alpha. Sampling with
/// Rgba8UnormSrgb yields linear-premultiplied RGBA, including between mip levels.
pub(crate) struct Mip {
    pub width: u32,
    pub height: u32,
    pub pixels: Box<[u8]>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Mip>() == 24);

/// Full-resolution linear-premultiplied mip 0 paired with optional eager straight-alpha mip 1
/// (for translucent images `<= 1024×1024`) and lazily materialized tail sub-mips in `sub`.
///
/// Opaque UI images `<= 1024×1024` drawn at 1:1 / Retina (`level == 0`) never allocate CPU
/// sub-mips (~33% pixel RAM saved); translucent images `<= 1024×1024` precompute bit-exact
/// straight-alpha mip 1 on the decode worker and defer mip 2+; huge images (`> 1024×1024`) build
/// the full pyramid eagerly off-thread so painting never stalls.
pub(crate) struct MipChain {
    mip0: Mip,
    mip1: Option<Mip>,
    _base_lease: procwatch::Lease,
    sub: OnceLock<(Box<[Mip]>, procwatch::Lease)>,
    single_level: bool,
}

impl MipChain {
    pub(crate) fn empty() -> Self {
        Self {
            mip0: Mip { width: 0, height: 0, pixels: Box::new([]) },
            mip1: None,
            _base_lease: procwatch::Lease::empty(&IMAGE_CACHES_GAUGE),
            sub: OnceLock::new(),
            single_level: true,
        }
    }

    pub(crate) fn from_mip0(mip0: Mip) -> Self {
        let lease = IMAGE_CACHES_GAUGE.track(mip0.pixels.len());
        Self { mip0, mip1: None, _base_lease: lease, sub: OnceLock::new(), single_level: false }
    }

    /// Mip level 0 only (`ImageLimits::with_mips(false)`): `len() == 1`, never generates sub-mips.
    pub(crate) fn from_mip0_only(mip0: Mip) -> Self {
        let lease = IMAGE_CACHES_GAUGE.track(mip0.pixels.len());
        Self { mip0, mip1: None, _base_lease: lease, sub: OnceLock::new(), single_level: true }
    }

    pub(crate) fn from_mip0_and_mip1(mip0: Mip, mip1: Mip) -> Self {
        let base_bytes = mip0.pixels.len().saturating_add(mip1.pixels.len());
        let lease = IMAGE_CACHES_GAUGE.track(base_bytes);
        Self { mip0, mip1: Some(mip1), _base_lease: lease, sub: OnceLock::new(), single_level: false }
    }

    pub(crate) fn from_eager(mut mips: Vec<Mip>) -> Self {
        let mip0 = mips.remove(0);
        let lease = IMAGE_CACHES_GAUGE.track(mip0.pixels.len());
        let sub = OnceLock::new();
        if !mips.is_empty() {
            let sub_bytes: usize = mips.iter().map(|m| m.pixels.len()).sum();
            let sub_lease = IMAGE_CACHES_GAUGE.track(sub_bytes);
            sub.set((mips.into_boxed_slice(), sub_lease)).ok();
        }
        Self { mip0, mip1: None, _base_lease: lease, sub, single_level: false }
    }

    #[inline]
    pub(crate) fn is_single_level(&self) -> bool {
        self.single_level
    }

    #[inline]
    pub(crate) fn first(&self) -> Option<&Mip> {
        (!self.is_empty()).then_some(&self.mip0)
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        if self.is_empty() {
            return 0;
        }
        if self.single_level {
            return 1;
        }
        mips::mip_count_for(self.mip0.width, self.mip0.height)
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.mip0.width == 0 || self.mip0.height == 0
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    #[inline]
    pub(crate) fn has_sub_mips(&self) -> bool {
        self.sub.get().is_some()
    }

    /// CPU pixel bytes currently allocated by this mip chain (eager levels plus materialized tail).
    #[inline]
    pub(crate) fn materialized_bytes(&self) -> usize {
        let m1_bytes = self.mip1.as_ref().map_or(0, |m| m.pixels.len());
        let sub_bytes: usize = self
            .sub
            .get()
            .map_or(0, |(subs, _)| subs.iter().map(|m| m.pixels.len()).sum());
        self.mip0
            .pixels
            .len()
            .saturating_add(m1_bytes)
            .saturating_add(sub_bytes)
    }

    /// Borrows mip `level` zero-copy, lazily generating deferred sub-mips on first access.
    pub(crate) fn get(&self, level: usize) -> Option<&Mip> {
        if level == 0 {
            return Some(&self.mip0);
        }
        if level >= self.len() {
            return None;
        }
        if level == 1 && let Some(m1) = &self.mip1 {
            return Some(m1);
        }
        let (base, tail_start) = match &self.mip1 {
            Some(m1) => (m1, 2usize),
            None => (&self.mip0, 1usize),
        };
        let (subs, _) = self.sub.get_or_init(|| {
            let subs = mips::build_sub_mips(base);
            let sub_bytes: usize = subs.iter().map(|m| m.pixels.len()).sum();
            let lease = IMAGE_CACHES_GAUGE.track(sub_bytes);
            (subs, lease)
        });
        subs.get(level - tail_start)
    }

    #[cfg(test)]
    pub(crate) fn last(&self) -> Option<&Mip> {
        self.get(self.len().checked_sub(1)?)
    }

    #[inline]
    pub(crate) fn select_level(&self, drawn: [f32; 2]) -> Option<usize> {
        if self.is_empty() {
            return None;
        }
        if self.single_level {
            return Some(0);
        }
        mips::select_mip_level_for_size(self.mip0.width, self.mip0.height, drawn)
    }

    #[inline]
    pub(crate) fn pick_level(
        &self,
        drawn: [f32; 2],
        filter: place::ImageFilter,
        limit: u32,
    ) -> (usize, u32, u32) {
        if self.single_level {
            return (0, self.mip0.width, self.mip0.height);
        }
        mips::pick_mip_level_for_size(self.mip0.width, self.mip0.height, drawn, filter, limit)
    }
}

impl std::ops::Index<usize> for MipChain {
    type Output = Mip;

    #[inline]
    fn index(&self, index: usize) -> &Self::Output {
        self.get(index).expect("mip level out of bounds")
    }
}

pub(crate) struct Decoded {
    /// The image, or an animation's first frame (mip 0 eager, sub-mips lazy).
    pub mips: MipChain,
    /// Block-compressed mip chain (ASTC LDR or BC7) when loaded from KTX2 or `ImageCache::blocks`.
    pub blocks: Option<Box<blocks::BlockMipChain>>,
    /// An animation's other frames and timing.
    pub motion: Option<Box<animated::Motion>>,
    /// Intrinsic logical dimensions in CSS pixels when distinct from mip 0 (SVG documents).
    pub intrinsic: Option<[f32; 2]>,
    /// Colour gamut of the stored pixels (`Srgb`, `DisplayP3`, or `Bt2020`).
    pub gamut: ColorGamut,
}
impl Decoded {
    pub(crate) fn from_blocks(chain: blocks::BlockMipChain, gamut: ColorGamut) -> Self {
        Self {
            mips: MipChain::empty(),
            blocks: Some(Box::new(chain)),
            motion: None,
            intrinsic: None,
            gamut,
        }
    }

    #[inline]
    pub(crate) fn size(&self) -> Option<[u32; 2]> {
        if let Some(b) = self.blocks.as_deref() {
            Some(b.size)
        } else {
            self.mips.first().map(|m| [m.width, m.height])
        }
    }

    #[inline]
    pub(crate) fn is_non_empty(&self) -> bool {
        self.blocks.is_some() || !self.mips.is_empty()
    }

    #[inline]
    pub(crate) fn mip_count(&self) -> usize {
        self.blocks.as_deref().map_or_else(|| self.mips.len(), blocks::BlockMipChain::mip_count)
    }

    #[inline]
    pub(crate) fn select_level(&self, drawn: [f32; 2]) -> Option<usize> {
        self.blocks
            .as_deref()
            .map_or_else(|| self.mips.select_level(drawn), |b| b.select_level(drawn))
    }

    pub(crate) fn decoded_bytes(&self) -> usize {
        self.blocks
            .as_deref()
            .map_or(0, |b| b.total_bytes)
            .saturating_add(self.mips.materialized_bytes())
            .saturating_add(self.motion.as_deref().map_or(0, animated::Motion::decoded_bytes))
    }
}
pub(crate) struct DecodeFailure {
    pub error: ImageError,
    pub not_found: bool,
}
impl DecodeFailure {
    pub(crate) fn not_found(msg: impl Into<String>) -> Self {
        Self { error: ImageError(msg.into()), not_found: true }
    }
}
impl From<ImageError> for DecodeFailure {
    fn from(error: ImageError) -> Self { Self { error, not_found: false } }
}

pub(crate) enum DecodedSlot {
    Retained(Arc<Decoded>),
    GpuOnly(Arc<GpuOnlyImage>),
}

struct State {
    id: ImageId,
    pixels: Pixels,
    decoded: OnceLock<Result<DecodedSlot, DecodeFailure>>,
    reload: std::sync::Mutex<Option<ReloadSpec>>,
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fetch_cancel: std::sync::atomic::AtomicU32,
}

impl State {
    pub(crate) fn new(id: ImageId, pixels: Pixels) -> Self {
        Self::new_with_reload(id, pixels, None)
    }

    pub(crate) fn new_with_reload(
        id: ImageId,
        pixels: Pixels,
        reload: Option<ReloadSpec>,
    ) -> Self {
        Self {
            id,
            pixels,
            decoded: OnceLock::new(),
            reload: std::sync::Mutex::new(reload),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            fetch_cancel: std::sync::atomic::AtomicU32::new(0),
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
impl Drop for State {
    fn drop(&mut self) {
        let cancel_id = self.fetch_cancel.swap(0, std::sync::atomic::Ordering::AcqRel);
        if cancel_id != 0 {
            from_url::cancel_fetch(cancel_id);
        }
    }
}
