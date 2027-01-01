//! Content-addressed image decoding, embedded RGB ICC-to-sRGB colour management, linear-light mip
//! generation, dynamic pixel buffers (`pixels`), SVG, AVIF, JPEG XL and OpenEXR codecs, OS app icon rasterization
//! and surface placement math. Decode, ICC conversion and mip generation run off the UI thread on
//! shared decoder workers, never in a view or a render frame. Apps normally reach this crate
//! through `rune` (`rune::image`, `rune::Pixels`).

#[cfg(feature = "runtime")]
use std::sync::{Arc, OnceLock};

#[cfg(all(feature = "runtime", any(feature = "animated", test)))]
pub(crate) mod animated;
#[cfg(all(feature = "runtime", not(any(feature = "animated", test))))]
#[path = "animated/stub.rs"]
pub(crate) mod animated;
#[cfg(feature = "runtime")]
mod app_icon;
#[cfg(feature = "runtime")]
mod atlas;
#[cfg(all(feature = "runtime", any(test, all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))))]
mod avif;
#[cfg(all(feature = "runtime", not(any(test, all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown"))))))))]
pub(crate) use codec_stubs::avif;
#[cfg(feature = "runtime")]
mod blocks;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "bmp", feature = "ico")))]
mod bmp;
#[cfg(feature = "runtime")]
mod cache;
#[cfg(any(
    not(feature = "runtime"),
    not(feature = "icc"),
    not(any(test, all(target_os = "macos", feature = "pdf-preview"))),
    not(any(test, all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))),
    not(any(test, all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown")))))
))]
mod codec_stubs;
#[doc(hidden)]
pub mod color_info;
#[cfg(feature = "runtime")]
mod contain;
#[cfg(feature = "runtime")]
mod cover;
#[cfg(feature = "runtime")]
mod decode;
#[cfg(feature = "runtime")]
mod decoded;
#[cfg(all(test, feature = "png", feature = "gif"))]
mod decode_tests;
#[cfg(all(test, feature = "runtime"))]
mod downsample_tests;
#[cfg(all(feature = "runtime", any(test, all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown"))))))]
mod exr;
#[cfg(feature = "runtime")]
mod freedesktop;
#[cfg(all(test, not(target_arch = "wasm32"), feature = "png"))]
mod freedesktop_tests;
#[cfg(feature = "runtime")]
mod from_url;
#[cfg(feature = "runtime")]
mod gpu_only;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png", feature = "gif"))]
mod gpu_only_tests;
#[cfg(feature = "runtime")]
mod gpu_upload;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
mod gpu_upload_tests;
#[cfg(all(feature = "runtime", any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))))]
mod gzip;
#[cfg(feature = "runtime")]
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), feature = "svg")), allow(dead_code))]
mod header;
#[cfg(all(feature = "runtime", any(test, all(feature = "heif", any(unix, windows)))))]
mod heif;
#[cfg(not(all(feature = "runtime", any(test, all(feature = "heif", any(unix, windows))))))]
#[path = "heif/stub.rs"]
mod heif;
#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown")), any(test, all(feature = "webm", any(unix, windows)))))]
mod webm;
#[cfg(not(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown")), any(test, all(feature = "webm", any(unix, windows))))))]
#[path = "webm/stub.rs"]
mod webm;
#[cfg(all(feature = "runtime", feature = "icc"))]
mod icc;
#[cfg(all(feature = "runtime", not(feature = "icc")))]
#[allow(unused_imports)]
pub(crate) use codec_stubs::icc;
#[cfg(all(test, feature = "runtime"))]
#[path = "fixtures_tests.rs"]
pub(crate) mod test_fixtures;
#[cfg(all(test, feature = "icc", feature = "png"))]
mod icc_tests;
#[cfg(all(test, feature = "runtime", feature = "icc"))]
mod icc_engine_tests;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "ico"))]
mod ico;
#[cfg(test)]
mod codec_feature_tests;
#[cfg(feature = "runtime")]
mod image;
#[cfg(any(feature = "jpeg-encode", all(test, feature = "runtime")))]
mod jpeg_encode;
#[cfg(not(any(feature = "jpeg-encode", all(test, feature = "runtime"))))]
mod jpeg_encode {
    use crate::ImageError;

    #[cold]
    #[inline(never)]
    pub fn encode_jpeg_rgb8(
        _width: u32,
        _height: u32,
        _rgb: &[u8],
        _quality: u8,
    ) -> Result<Vec<u8>, ImageError> {
        Err(ImageError("JPEG encoding needs rune's `jpeg-encode` feature".into()))
    }
}
#[cfg(all(feature = "runtime", any(test, all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))))]
mod jxl;
#[cfg(all(feature = "runtime", not(any(test, all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown")))))))]
pub(crate) use codec_stubs::jxl;
#[cfg(feature = "runtime")]
pub(crate) mod ktx2;
#[cfg_attr(not(feature = "runtime"), allow(dead_code))]
mod limits;
#[cfg(all(feature = "runtime", feature = "lottie"))]
mod lottie;
#[cfg(all(feature = "runtime", not(feature = "lottie")))]
#[path = "runtime_stub/lottie.rs"]
mod lottie;
#[cfg(all(test, feature = "png", feature = "jpeg", feature = "gif"))]
mod mip_tests;
#[cfg(feature = "runtime")]
mod mips;
#[cfg(all(feature = "runtime", any(test, all(target_os = "macos", feature = "pdf-preview"))))]
mod pdf;
#[cfg(not(all(feature = "runtime", any(test, all(target_os = "macos", feature = "pdf-preview")))))]
pub(crate) use codec_stubs::pdf;
#[cfg(feature = "runtime")]
#[doc(hidden)]
pub mod pixels;
#[cfg_attr(not(feature = "runtime"), allow(dead_code))]
#[doc(hidden)]
pub mod place;
#[cfg(feature = "png")]
mod png_encode;
#[cfg(not(feature = "png"))]
mod png_encode {
    use crate::ImageError;

    #[cold]
    #[inline(never)]
    pub fn encode_png_rgba8(
        _width: u32,
        _height: u32,
        _rgba: &[u8],
    ) -> Result<Vec<u8>, ImageError> {
        Err(ImageError("PNG encoding needs rune's `png` feature".into()))
    }
}
mod persistent;
#[cfg(feature = "runtime")]
mod probe;
#[cfg(feature = "runtime")]
mod readback;
#[cfg(feature = "runtime")]
mod residency;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
mod residency_ready_tests;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
mod residency_tests;
#[cfg(not(feature = "runtime"))]
mod runtime_stub;
#[cfg(not(feature = "runtime"))]
use runtime_stub::{
    animated, app_icon, blocks, cache, contain, cover, decode, freedesktop, gpu_upload, image,
    lottie, mips, probe, readback, residency, shelf,
};
#[cfg(all(not(feature = "runtime"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
use runtime_stub::from_url;
#[cfg(all(not(feature = "runtime"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[path = "from_url/path.rs"]
mod url_path;
#[cfg(not(feature = "runtime"))]
#[doc(hidden)]
pub use runtime_stub::pixels;
#[cfg(feature = "runtime")]
mod scaled;
#[cfg(all(test, feature = "png", feature = "jpeg", feature = "bmp"))]
mod scaled_tests;
#[cfg(feature = "runtime")]
mod shelf;
#[cfg(feature = "runtime")]
mod slots;
#[cfg(feature = "svg")]
mod svg;
#[cfg(not(feature = "svg"))]
mod svg {
    use std::sync::Arc;

    use crate::{ImageError, ImageLimits};

    #[cfg(all(
        feature = "runtime",
        any(
            test,
            all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")
        )
    ))]
    pub(crate) mod header;
    pub use rune_core::svg_sanitize as sanitize;

    /// Options for rasterizing an SVG or SVGZ document with [`crate::svg_rgba_with_options`].
    #[derive(Clone, Debug)]
    #[allow(dead_code)]
    pub struct SvgRasterOptions {
        max_side: u32,
        limits: ImageLimits,
        fonts: Vec<Arc<[u8]>>,
        fallback_family: Option<Box<str>>, reject_dropped_text: bool,
    }

    impl SvgRasterOptions {
        pub fn new(max_side: u32) -> Self {
            Self {
                max_side,
                limits: ImageLimits::new(),
                fonts: Vec::new(),
                fallback_family: None, reject_dropped_text: false,
            }
        }

        pub fn font_bytes(mut self, bytes: impl Into<Arc<[u8]>>) -> Self {
            self.fonts.push(bytes.into());
            self
        }

        pub fn fallback_family(mut self, family: impl AsRef<str>) -> Self {
            let trimmed = family.as_ref().trim();
            if !trimmed.is_empty() {
                self.fallback_family = Some(trimmed.into());
            }
            self
        }

        pub fn limits(mut self, limits: ImageLimits) -> Self { self.limits = limits; self }
        pub fn reject_dropped_text(mut self, reject: bool) -> Self { self.reject_dropped_text = reject; self }
    }

    #[cold]
    #[inline(never)]
    fn svg_disabled_error() -> ImageError {
        ImageError("SVG images need rune's `svg` feature".into())
    }

    pub fn svg_rgba(_: &[u8], _: u32) -> Result<(u32, u32, Vec<u8>), ImageError> {
        Err(svg_disabled_error())
    }

    #[allow(dead_code)]
    pub(crate) fn svg_rgba_with_size(
        _: &[u8],
        _: u32,
    ) -> Result<(u32, u32, [f32; 2], Vec<u8>), ImageError> {
        Err(svg_disabled_error())
    }

    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    #[allow(dead_code)]
    pub(crate) fn svg_preflight_dimensions(
        bytes: &[u8],
        limits: ImageLimits,
    ) -> Result<(u32, u32), ImageError> {
        header::probe_dimensions(bytes, limits)
    }

    #[cfg(not(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
    #[allow(dead_code)]
    pub(crate) fn svg_preflight_dimensions(
        _: &[u8],
        _: ImageLimits,
    ) -> Result<(u32, u32), ImageError> {
        Err(svg_disabled_error())
    }

    #[allow(dead_code)]
    pub(crate) fn svg_rgba_with_size_and_limits(
        _: &[u8],
        _: u32,
        _: ImageLimits,
    ) -> Result<(u32, u32, [f32; 2], Vec<u8>), ImageError> {
        Err(svg_disabled_error())
    }

    pub fn svg_rgba_cover(_: &[u8], _: u32) -> Result<Vec<u8>, ImageError> {
        Err(svg_disabled_error())
    }

    pub fn svg_rgba_with_options(
        _: &[u8],
        _: &SvgRasterOptions,
    ) -> Result<(u32, u32, Vec<u8>), ImageError> {
        Err(svg_disabled_error())
    }

    #[cfg(feature = "runtime")]
    pub(crate) fn clear_compiled_svg_cache() {}

    #[cfg(feature = "runtime")]
    pub(crate) fn svg_mip_chain_alive(
        _: &[u8],
        _: u32,
        _: ImageLimits,
        _: &dyn Fn() -> bool,
    ) -> Option<Result<crate::Decoded, ImageError>> {
        Some(Err(svg_disabled_error()))
    }
}
#[cfg(all(test, feature = "png", feature = "jpeg", feature = "gif", feature = "webp"))]
mod tests;
mod transform;
#[cfg(feature = "webp")]
mod webp;
#[cfg(not(feature = "webp"))]
mod webp {
    use crate::ImageError;

    #[cold]
    #[inline(never)]
    pub fn encode_webp_lossless(
        _width: u32,
        _height: u32,
        _rgba: &[u8],
    ) -> Result<Vec<u8>, ImageError> {
        Err(ImageError("WebP encoding needs rune's `webp` feature".into()))
    }
}

pub use animated::{AnimatedRgba, AnimationControl};
pub use app_icon::app_icon_rgba;
#[cfg(feature = "runtime")]
pub use avif::avif_sequences_available;
#[cfg(not(feature = "runtime"))]
/// Returns `false` when `rune-image`'s `runtime` feature is disabled.
#[inline]
pub fn avif_sequences_available() -> bool {
    false
}
#[doc(hidden)]
pub use blocks::BlockPageMeta;
pub use blocks::{BlockFormat, Blocks};
pub use cache::{ImageCache, ImageSlot, RgbaError};
pub use color_info::{
    ColorInfo, DEFAULT_HDR_PEAK_NITS, Matrix, PQ_PEAK_NITS, SDR_REFERENCE_WHITE_NITS, Transfer,
    pq_eotf, pq_inv_eotf,
};
pub use contain::raster_rgba_contain;
pub use cover::raster_rgba_cover;
#[cfg(feature = "png")]
pub use decode::ColorSpaceConversion;
#[cfg(feature = "png")]
pub use decode::PngDecodeOptions;
pub use decode::{RgbaImage, RgbaPixel};
#[cfg(feature = "png")]
#[doc(hidden)]
pub use decode::png_rgba_bytes;
#[cfg(feature = "png")]
#[doc(hidden)]
pub use decode::png_rgba_bytes_srgb;
#[cfg(feature = "png")]
pub use decode::png_rgba8;
#[cfg(feature = "png")]
pub use decode::png_rgba8_with_limits;
#[cfg(feature = "png")]
pub use decode::png_rgba8_with_options;

/// Synchronously decodes an embedded still raster image (PNG, JPEG, WebP, GIF, BMP, ICO, EXR
/// according to enabled codec features and target platform) into straight-alpha RGBA8 pixels under
/// bounded `max_side` / `max_pixels` limits. Returns `None` when unsupported, invalid, or when
/// raster codecs are disabled.
#[doc(hidden)]
#[cold]
#[inline(never)]
pub fn decode_embedded_raster_rgba(bytes: &[u8], max_side: u32, max_pixels: u64) -> Option<(u32, u32, Vec<u8>)> {
    #[cfg(all(
        feature = "runtime",
        any(
            feature = "png",
            all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
            )
        )
    ))]
    {
        let limits = ImageLimits::new()
            .with_max_side(max_side)
            .with_max_pixels(max_pixels)
            .with_first_frame_only(true);
        let (w, h, rgba, _gamut) = decode::decode_still_raster(bytes, limits, Some(max_side)).ok()?;
        if w == 0 || h == 0 || rgba.len() != (w as usize).checked_mul(h as usize)?.checked_mul(4)? {
            return None;
        }
        Some((w, h, rgba))
    }
    #[cfg(not(all(
        feature = "runtime",
        any(
            feature = "png",
            all(
                not(all(target_arch = "wasm32", target_os = "unknown")),
                any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
            )
        )
    )))]
    {
        let _ = (bytes, max_side, max_pixels);
        None
    }
}
pub use freedesktop::themed_icon_rgba;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[doc(hidden)]
pub use from_url::font_file;
#[doc(hidden)]
pub use gpu_upload::{
    BlockUploadInfo, GpuImageHandle, GpuImageUploader, GpuResidentSlot, GpuUploadPayload,
    PublishedTail, STANDALONE_IMAGE_THRESHOLD, StandalonePageMeta, flush_pending_pre_device_tails,
    register_gpu_uploader, register_gpu_uploader_no_flush, unregister_gpu_uploader,
};
#[cfg(all(feature = "runtime", any(test, feature = "test-hooks")))]
#[doc(hidden)]
pub use gpu_upload::set_allowed_gpu_uploaders_for_test;
#[cfg(all(feature = "runtime", any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[doc(hidden)]
pub use gpu_upload::test_scope::{
    ScopeGuard as GpuBudgetTestScopeGuard, enter as enter_gpu_budget_test_scope,
};
pub use heif::{HeifError, heif_available, heif_release, heif_sequences_available};
pub use webm::{WebmError, webm_available, webm_release};
pub use image::Image;
pub use jpeg_encode::encode_jpeg_rgb8;
pub use limits::ImageLimits;
pub use lottie::{Lottie, LottieCache, LottieCacheConfig, LottieCacheStats, LottieId, LottieStatus, LottieUrlPolicy};
pub use mips::downsample_rgba;
pub use mips::mip_chain_bytes;
#[doc(hidden)]
pub use mips::scaled_dimensions;
#[cfg(all(feature = "runtime", any(test, feature = "test-hooks")))]
#[doc(hidden)]
pub use ktx2::{ktx2_body_decodes, take_fs_ops_on_current_thread};
#[cfg(all(feature = "runtime", any(test, feature = "test-hooks")))]
#[doc(hidden)]
pub use mips::take_sub_mip_builds_on_current_thread;
pub use pdf::{PageImage, PdfPreview, PdfPreviewError};
pub use persistent::*;
pub use pixels::Pixels;
pub use place::{Align, ImageFilter, PixelsWrap, SurfaceFit, SurfacePlace};
pub use png_encode::encode_png_rgba8;
pub use probe::{RasterFormat, RasterInfo, probe_raster, probe_raster_with_format};
#[doc(hidden)]
pub use readback::CopyPixels;
pub use readback::{FrameRgba, FrameRgbaIter};
pub use residency::{BUDGET_HEAD_THRESHOLD, GpuBudget, GpuStats};
#[doc(hidden)]
pub use residency::{
    GpuHeadControl, HeadLookup, HeadRegistration, HeadState, block_head_bytes, device_scope,
    evict_device as evict_budget_device, evict_device_tails, first_tail_level, gpu_budget_active,
    head_mip_count, is_budget_head_level, is_budget_tail_level, pin_atlas_for_submit,
    register_device_tail_page, rgba_head_bytes, unpin_atlas_after_submit,
    unregister_device_tail_page,
};
#[cfg(all(feature = "runtime", any(test, feature = "test-hooks")))]
#[doc(hidden)]
pub use residency::{
    head_state_for_test, purge_all_volatile_for_test, reset_residency_for_test,
    set_mock_purgeable_for_test,
};
#[doc(hidden)]
pub use shelf::{
    SharedTailPageRef, TailPageMeta, TailShelfAllocator, tail_page_dimensions,
    tail_page_logical_bytes,
};
pub use svg::sanitize::{
    SanitizedSvg, SvgDiagnostic, SvgDiagnosticKind, SvgLimits, admit_icon_svg, sanitize_svg,
};
pub use svg::{SvgRasterOptions, svg_rgba_with_options};
#[cfg(feature = "svg-text")]
#[doc(hidden)]
pub use svg::{SvgFontFallbackFn, SvgSharedFontBytes};
#[cfg(feature = "svg")]
#[doc(hidden)]
pub mod native_svg {
    pub use crate::svg::{
        svg_preflight_dimensions, svg_rgba, svg_rgba_cover, svg_rgba_with_options,
        svg_rgba_with_size, svg_rgba_with_size_and_limits,
    };
}
#[cfg(feature = "svg")]
#[doc(hidden)]
pub use svg::svg_icon_compile_options;
#[doc(hidden)]
pub use svg::svg_rgba;
pub use svg::svg_rgba_cover;
pub use transform::{CropRect, EncodeFormat, crop_and_encode, decode_rgba_scaled, to_png};
pub use webp::encode_webp_lossless;

// Sibling modules and the crate's tests still reach these through the crate root.
#[cfg(feature = "runtime")]
pub(crate) use decode::icon_pixels;
#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(crate) use decode::read_regular_file;
#[cfg(all(test, feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[allow(unused_imports)]
pub(crate) use decode::DECODERS;
#[cfg(all(test, feature = "runtime"))]
#[allow(unused_imports)]
pub(crate) use decode::{browser_decodes, decode, decode_scaled, wanted};
#[cfg(feature = "runtime")]
pub(crate) use gpu_only::{GpuOnlyImage, ReloadSpec};
#[cfg(feature = "runtime")]
pub(crate) use image::Input;
#[cfg(all(test, feature = "runtime"))]
#[allow(unused_imports)]
use mips::byte;
#[cfg(all(test, feature = "runtime"))]
#[allow(unused_imports)]
use mips::mip_chain;
#[cfg(all(
    test,
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))
))]
#[allow(unused_imports)]
use mips::mip_chain_eager;

/// Rust-heap breakdown gauge tracking `ImageAtlas` CPU slot/page tables, `ImageCache` index
/// storage, and `Decoded` pixel/mip heap bytes (strictly disjoint from `rune.image.lottie`).
#[cfg(feature = "runtime")]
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

#[cfg(feature = "runtime")]
pub(crate) use decoded::{Decoded, Mip, MipChain};
#[cfg(feature = "runtime")]
pub(crate) struct DecodeFailure {
    pub error: ImageError,
    pub not_found: bool,
}
#[cfg(feature = "runtime")]
impl DecodeFailure {
    pub(crate) fn not_found(msg: impl Into<String>) -> Self {
        Self { error: ImageError(msg.into()), not_found: true }
    }
}
#[cfg(feature = "runtime")]
impl From<ImageError> for DecodeFailure {
    fn from(error: ImageError) -> Self { Self { error, not_found: false } }
}

#[cfg(feature = "runtime")]
pub(crate) enum DecodedSlot {
    Retained(Arc<Decoded>),
    Swappable(Arc<image::SwappableSlot>),
    GpuOnly(Arc<GpuOnlyImage>),
}

#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(crate) enum Followers {
    /// Canonical has not finished CPU decode yet.
    Decoding(Vec<(std::sync::Weak<State>, rune_core::Waker)>),
    /// Canonical finished CPU decode (`pixels` & `decoded` set) and populated followers'
    /// `pixels`/`decoded` so pure-CPU `wait()` never deadlocks, while awaiting GPU tail publish.
    AwaitingTail(Vec<(std::sync::Weak<State>, rune_core::Waker)>),
    /// Canonical is ready and all followers have been finalized.
    Done,
}

#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown"))))]
const WAIT_PENDING: u8 = 0;
#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown"))))]
const WAIT_DEFERRED: u8 = 1;
#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown"))))]
const WAIT_READY: u8 = 2;

/// Monotonic `WAIT_PENDING -> WAIT_DEFERRED -> WAIT_READY` state; writes hold `lock` (`Release`)
/// so `WAIT_READY` returns lock-free (`Acquire`) and `cv` waits never miss a transition.
#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown"))))]
struct ReadyWait { state: std::sync::atomic::AtomicU8, lock: std::sync::Mutex<()>, cv: std::sync::Condvar }

#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn advance_ready_wait(ready_wait: &ReadyWait, target: u8) {
    let _guard = ready_wait.lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if target > ready_wait.state.load(std::sync::atomic::Ordering::Relaxed) {
        ready_wait.state.store(target, std::sync::atomic::Ordering::Release);
        ready_wait.cv.notify_all();
    }
}

#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown"))))]
rune_core::tls::thread_local! {
    /// Stack of `ReadyWait` allocation addresses whose post-ready notifications
    /// (`pixels.notify_all`, follower drains, cache `waker`) are currently running on this thread
    /// so a re-entrant `Image::wait()` on the same image returns immediately instead of
    /// deadlocking. Keeping `ReadyWait` in its own `Arc` lets workers drop their last strong
    /// `Arc<State>` before invoking `waker` while preventing ABA address reuse until drop.
    static ACTIVE_READY_NOTIFY: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Owned RAII guard for decode-completion notification windows. Tracks re-entrant `Image::wait()`
/// calls on the current thread without holding a strong `Arc<State>`, and unconditionally
/// broadcasts `target_wait` (`WAIT_READY` or `WAIT_DEFERRED`) on drop, even if a subscriber or
/// waker panics.
#[cfg(feature = "runtime")]
pub(crate) struct ReadyNotifyGuard {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    ready_wait: Arc<ReadyWait>,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    target_wait: u8,
}

#[cfg(feature = "runtime")]
impl Drop for ReadyNotifyGuard {
    fn drop(&mut self) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let ptr = Arc::as_ptr(&self.ready_wait).addr();
            ACTIVE_READY_NOTIFY
                .try_with(|stack| {
                    let mut stack = stack.borrow_mut();
                    if let Some(pos) = stack.iter().rposition(|&p| p == ptr) {
                        stack.remove(pos);
                    }
                })
                .ok();
            advance_ready_wait(&self.ready_wait, self.target_wait);
        }
    }
}

#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown"))))]
static REQUEST_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Allocates a strictly increasing draw/request epoch sequence number for LIFO decode priority.
#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[inline]
pub(crate) fn next_request_seq() -> u64 {
    REQUEST_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[cfg(feature = "runtime")]
pub(crate) struct State {
    id: ImageId,
    pixels: Pixels,
    decoded: OnceLock<Result<DecodedSlot, DecodeFailure>>,
    ready: std::sync::atomic::AtomicBool,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    last_requested_seq: std::sync::atomic::AtomicU64,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    ready_wait: Arc<ReadyWait>,
    reload: std::sync::Mutex<Option<ReloadSpec>>,
    gpu: Arc<gpu_upload::GpuResidentSlot>,
    waker: Option<rune_core::Waker>,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    followers: std::sync::Mutex<Followers>,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    following: std::sync::Mutex<Option<Arc<State>>>,
    #[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(crate) test_gpu_epoch: u64,
    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    pub(crate) fetch_cancel: std::sync::atomic::AtomicU32,
}

#[cfg(feature = "runtime")]
impl State {
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn new(id: ImageId, pixels: Pixels) -> Self {
        Self::new_with_reload_and_waker(id, pixels, None, None)
    }

    pub(crate) fn new_with_reload_and_waker(
        id: ImageId,
        pixels: Pixels,
        reload: Option<ReloadSpec>,
        waker: Option<rune_core::Waker>,
    ) -> Self {
        Self {
            id,
            pixels,
            decoded: OnceLock::new(),
            ready: std::sync::atomic::AtomicBool::new(false),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            last_requested_seq: std::sync::atomic::AtomicU64::new(next_request_seq()),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            ready_wait: Arc::new(ReadyWait { state: std::sync::atomic::AtomicU8::new(WAIT_PENDING), lock: std::sync::Mutex::new(()), cv: std::sync::Condvar::new() }),
            reload: std::sync::Mutex::new(reload),
            gpu: Arc::new(gpu_upload::GpuResidentSlot::new()),
            waker,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            followers: std::sync::Mutex::new(Followers::Decoding(Vec::new())),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            following: std::sync::Mutex::new(None),
            #[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
            test_gpu_epoch: 0,
            #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
            fetch_cancel: std::sync::atomic::AtomicU32::new(0),
        }
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
    #[allow(dead_code)]
    pub(crate) fn with_test_gpu_epoch(mut self, epoch: u64) -> Self {
        self.test_gpu_epoch = epoch;
        self
    }

    #[inline]
    pub(crate) fn gpu_budget_active(&self) -> bool {
        #[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
        {
            let ae = gpu_upload::test_scope::active_epoch();
            crate::residency::gpu_budget_active() && (ae == 0 || self.test_gpu_epoch == ae)
        }
        #[cfg(not(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown")))))]
        {
            crate::residency::gpu_budget_active()
        }
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[inline]
    pub(crate) fn has_any_live_uploader(&self) -> bool {
        #[cfg(test)]
        {
            gpu_upload::test_scope::is_epoch_active(self.test_gpu_epoch)
                && gpu_upload::has_any_live_uploader_for_epoch(self.test_gpu_epoch)
        }
        #[cfg(all(not(test), feature = "test-hooks"))]
        {
            let ae = gpu_upload::test_scope::active_epoch();
            (ae == 0 || self.test_gpu_epoch == ae)
                && gpu_upload::has_any_live_uploader_for_epoch(self.test_gpu_epoch)
        }
        #[cfg(not(any(test, feature = "test-hooks")))]
        {
            gpu_upload::has_any_live_uploader()
        }
    }

    #[inline]
    pub(crate) fn is_ready(&self) -> bool {
        self.ready.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Bumps this image's recency epoch so pending decodes currently visible in the viewport
    /// jump ahead of stale off-screen jobs in the LIFO decode queue.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[inline]
    pub(crate) fn touch_request_seq(&self) -> u64 {
        let seq = next_request_seq();
        self.last_requested_seq
            .fetch_max(seq, std::sync::atomic::Ordering::Relaxed)
            .max(seq)
    }

    /// Returns this image's most recent draw/request epoch sequence number.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[inline]
    pub(crate) fn request_seq(&self) -> u64 {
        self.last_requested_seq.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Atomically flips `ready` from `false` to `true` and enters the unwind-safe notification
    /// window: re-entrant `Image::wait()` calls on this thread return immediately, while external
    /// waiters unblock once the returned guard drops (including on subscriber/waker panic).
    /// The guard holds only `Arc<ReadyWait>`, allowing callers to drop their last `Arc<State>`
    /// before invoking a waker.
    pub(crate) fn begin_ready_notify(&self) -> Option<ReadyNotifyGuard> {
        if self.ready.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return None;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let ready_wait = Arc::clone(&self.ready_wait);
            let ptr = Arc::as_ptr(&ready_wait).addr();
            ACTIVE_READY_NOTIFY.try_with(|stack| stack.borrow_mut().push(ptr)).ok();
            Some(ReadyNotifyGuard { ready_wait, target_wait: WAIT_READY })
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            Some(ReadyNotifyGuard {})
        }
    }

    /// Enters an unwind-safe notification window for a GPU-budget-deferred decode: re-entrant
    /// `Image::wait()` on this thread returns immediately and `WAIT_DEFERRED` is broadcast on drop.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn begin_deferred_notify(&self) -> ReadyNotifyGuard {
        let ready_wait = Arc::clone(&self.ready_wait);
        let ptr = Arc::as_ptr(&ready_wait).addr();
        ACTIVE_READY_NOTIFY.try_with(|stack| stack.borrow_mut().push(ptr)).ok();
        ReadyNotifyGuard { ready_wait, target_wait: WAIT_DEFERRED }
    }

    /// Records that CPU decode completed while GPU tail publication is deferred, so pure-CPU
    /// `Image::wait` callers can return without deadlocking when no live uploader is registered.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn notify_wait_deferred(&self) { advance_ready_wait(&self.ready_wait, WAIT_DEFERRED); }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn wait_ready(&self) {
        use std::sync::PoisonError;
        use std::sync::atomic::Ordering;
        if self.ready_wait.state.load(Ordering::Acquire) == WAIT_READY { return; }
        let ptr = Arc::as_ptr(&self.ready_wait).addr();
        if ACTIVE_READY_NOTIFY.try_with(|s| s.borrow().contains(&ptr)).unwrap_or(false) { return; }
        let mut guard = self.ready_wait.lock.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            guard = match self.ready_wait.state.load(Ordering::Relaxed) {
                WAIT_PENDING => self.ready_wait.cv.wait(guard).unwrap_or_else(PoisonError::into_inner),
                // `GpuImageUploader` is weak and `is_live()` can flip false outside `rune-image`.
                WAIT_DEFERRED if self.has_any_live_uploader() => self.ready_wait.cv
                    .wait_timeout(guard, std::time::Duration::from_millis(5))
                    .unwrap_or_else(PoisonError::into_inner).0,
                _ => return,
            };
        }
    }
}
