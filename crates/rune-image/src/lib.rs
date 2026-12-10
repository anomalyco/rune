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
mod cache;
mod decode;
#[cfg(test)]
mod decode_tests;
mod freedesktop;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod freedesktop_tests;
mod from_url;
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
mod limits;
mod lottie;
#[cfg(test)]
mod mip_tests;
mod mips;
#[doc(hidden)]
pub mod pixels;
#[doc(hidden)]
pub mod place;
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
pub use cache::ImageCache;
pub use cache::RgbaError;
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
pub use pixels::Pixels;
pub use place::Align;
pub use place::ImageFilter;
pub use place::PixelsWrap;
pub use place::SurfaceFit;
pub use place::SurfacePlace;
#[doc(hidden)]
pub use readback::CopyPixels;
pub use readback::FrameRgba;
pub use svg::sanitize::SanitizedSvg;
pub use svg::sanitize::SvgDiagnostic;
pub use svg::sanitize::SvgDiagnosticKind;
pub use svg::sanitize::SvgLimits;
pub use svg::sanitize::admit_icon_svg;
pub use svg::sanitize::sanitize_svg;
#[doc(hidden)]
pub use svg::svg_rgba;
pub use svg::svg_rgba_cover;

// Sibling modules and the crate's tests still reach these through the crate root.
pub(crate) use decode::icon_pixels;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use decode::read_regular_file;
#[cfg(test)]
pub(crate) use decode::{DECODERS, browser_decodes, decode, decode_scaled, wanted};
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

/// Full-resolution linear-premultiplied mip 0 paired with lazily materialized sub-mips (`1..`).
///
/// Images drawn only at 1:1 / Retina / upscaled resolution (`level == 0`) never allocate or
/// compute CPU sub-mips, saving ~25–33% CPU pixel RAM. First downscaled sample/upload or
/// `with_mip(level >= 1)` builds the sub-mip pyramid once in a `OnceLock`, tracks its bytes in
/// `rune.image.caches`, and borrows zero-copy thereafter.
pub(crate) struct MipChain {
    mip0: Mip,
    _mip0_lease: procwatch::Lease,
    sub: OnceLock<(Box<[Mip]>, procwatch::Lease)>,
}

impl MipChain {
    pub(crate) fn from_mip0(mip0: Mip) -> Self {
        let lease = IMAGE_CACHES_GAUGE.track(mip0.pixels.len());
        Self { mip0, _mip0_lease: lease, sub: OnceLock::new() }
    }

    #[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn from_eager(mut mips: Vec<Mip>) -> Self {
        let mip0 = mips.remove(0);
        let lease = IMAGE_CACHES_GAUGE.track(mip0.pixels.len());
        let sub = OnceLock::new();
        if !mips.is_empty() {
            let sub_bytes: usize = mips.iter().map(|m| m.pixels.len()).sum();
            let sub_lease = IMAGE_CACHES_GAUGE.track(sub_bytes);
            sub.set((mips.into_boxed_slice(), sub_lease)).ok();
        }
        Self { mip0, _mip0_lease: lease, sub }
    }

    #[inline]
    pub(crate) fn first(&self) -> Option<&Mip> {
        Some(&self.mip0)
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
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

    /// CPU pixel bytes currently allocated by this mip chain (mip 0 plus materialized sub-mips).
    #[inline]
    pub(crate) fn materialized_bytes(&self) -> usize {
        let sub_bytes: usize = self
            .sub
            .get()
            .map_or(0, |(subs, _)| subs.iter().map(|m| m.pixels.len()).sum());
        self.mip0.pixels.len().saturating_add(sub_bytes)
    }

    /// Borrows mip `level` zero-copy, lazily generating sub-mips on the first `level >= 1` access.
    pub(crate) fn get(&self, level: usize) -> Option<&Mip> {
        if level == 0 {
            return Some(&self.mip0);
        }
        if level >= self.len() {
            return None;
        }
        let (subs, _) = self.sub.get_or_init(|| {
            let subs = mips::build_sub_mips(&self.mip0);
            let sub_bytes: usize = subs.iter().map(|m| m.pixels.len()).sum();
            let lease = IMAGE_CACHES_GAUGE.track(sub_bytes);
            (subs, lease)
        });
        subs.get(level - 1)
    }

    #[cfg(test)]
    pub(crate) fn last(&self) -> Option<&Mip> {
        self.get(self.len().checked_sub(1)?)
    }

    #[inline]
    pub(crate) fn select_level(&self, drawn: [f32; 2]) -> Option<usize> {
        mips::select_mip_level_for_size(self.mip0.width, self.mip0.height, drawn)
    }

    #[inline]
    pub(crate) fn pick_level(
        &self,
        drawn: [f32; 2],
        filter: place::ImageFilter,
        limit: u32,
    ) -> (usize, u32, u32) {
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
    /// An animation's other frames and timing.
    pub motion: Option<Box<animated::Motion>>,
    /// Intrinsic logical dimensions in CSS pixels when distinct from mip 0 (SVG documents).
    pub intrinsic: Option<[f32; 2]>,
    /// Colour gamut of the stored 8-bit pixels (`Srgb` or `DisplayP3`).
    pub gamut: ColorGamut,
}
impl Decoded {
    pub(crate) fn decoded_bytes(&self) -> usize {
        self.mips
            .materialized_bytes()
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

struct State {
    id: ImageId,
    pixels: Pixels,
    decoded: OnceLock<Result<Arc<Decoded>, DecodeFailure>>,
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fetch_cancel: std::sync::atomic::AtomicU32,
}

impl State {
    pub(crate) fn new(id: ImageId, pixels: Pixels) -> Self {
        Self {
            id,
            pixels,
            decoded: OnceLock::new(),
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
