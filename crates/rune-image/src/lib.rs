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
mod pdf;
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
pub use pdf::{PageImage, PdfPreview, PdfPreviewError};
pub use pixels::Pixels;
pub use place::{Align, ImageFilter, PixelsWrap, SurfaceFit, SurfacePlace};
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
pub(crate) struct Decoded {
    /// The image, or an animation's first frame.
    pub mips: Vec<Mip>,
    /// An animation's other frames and timing.
    pub motion: Option<Box<animated::Motion>>,
    /// Intrinsic logical dimensions in CSS pixels when distinct from mip 0 (SVG documents).
    pub intrinsic: Option<[f32; 2]>,
    /// Colour gamut of the stored 8-bit pixels (`Srgb` or `DisplayP3`).
    pub gamut: ColorGamut,
}
impl Decoded {
    pub(crate) fn decoded_bytes(&self) -> usize {
        let first: usize = self.mips.iter().map(|m| m.pixels.len()).sum();
        first.saturating_add(self.motion.as_deref().map_or(0, animated::Motion::decoded_bytes))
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
