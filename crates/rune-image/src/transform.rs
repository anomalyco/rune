//! Off-thread raster image resize, EXIF-upright crop, and encoding.
//!
//! Natively, work runs on `rune_core::task::spawn` using Rune's existing decoders (which apply
//! EXIF, PNG `eXIf`, WebP `EXIF`, AVIF `irot`/`imir`, and JXL/HEIF orientation metadata), linear-
//! light resampler, and encoders (`encode_png_rgba8`, `encode_jpeg_rgb8`, `encode_webp_lossless`).
//! On browser `wasm32-unknown-unknown` with `web-browser`, operations delegate to the browser's
//! `createImageBitmap` and `OffscreenCanvas`/`HTMLCanvasElement` APIs even when Rust codec
//! features are disabled. On `wasm32-unknown-unknown` without `web-browser`, operations run
//! synchronously using the enabled Rust codecs. When `runtime` is disabled, every async entry
//! point returns an [`ImageError`] naming `runtime`.

#![forbid(unsafe_code)]

use std::sync::Arc;

use crate::{ImageError, ImageLimits};

#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
mod pool;
#[cfg(all(
    feature = "runtime",
    target_arch = "wasm32",
    target_os = "unknown",
    feature = "web-browser"
))]
mod web;

/// Axis-aligned pixel crop rectangle in post-EXIF upright image coordinates, with `(x, y)` at the
/// top-left corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CropRect {
    /// Horizontal offset from the left edge of the upright image, in pixels.
    pub x: u32,
    /// Vertical offset from the top edge of the upright image, in pixels.
    pub y: u32,
    /// Width of the cropped region, in pixels (must be non-zero).
    pub width: u32,
    /// Height of the cropped region, in pixels (must be non-zero).
    pub height: u32,
}

impl CropRect {
    /// Creates a crop rectangle at `(x, y)` spanning `width × height` upright pixels.
    #[inline]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// Output image format for [`crop_and_encode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EncodeFormat {
    /// Lossless straight-alpha sRGB PNG on native targets. On browser `wasm32` (`web-browser`),
    /// encoding runs asynchronously through a 2D canvas whose backing store premultiplies alpha,
    /// which can zero RGB channels of fully transparent pixels and quantize low-alpha RGB
    /// precision.
    Png,
    /// Lossy sRGB JPEG with `quality` in `1..=100`; transparent pixels are flattened over opaque
    /// RGB `matte` before encoding (default white `[255, 255, 255]` via [`Self::jpeg`]).
    Jpeg { quality: u8, matte: [u8; 3] },
    /// WebP output (lossless VP8L via `rune-webp` on native; browser canvas encoder on `wasm32`,
    /// returning an explicit [`ImageError`] if the browser silently falls back to another MIME type
    /// such as `image/png`).
    Webp,
}

impl EncodeFormat {
    /// Creates a JPEG format with `quality` (`1..=100`) and an opaque white `[255, 255, 255]`
    /// matte for flattening alpha.
    #[inline]
    pub const fn jpeg(quality: u8) -> Self {
        Self::Jpeg {
            quality,
            matte: [255, 255, 255],
        }
    }
}

#[cfg(feature = "runtime")]
pub(crate) fn validate_common_inputs(
    bytes: &[u8],
    max_side: u32,
    limits: ImageLimits,
) -> Result<(), ImageError> {
    if max_side == 0 {
        return Err(ImageError("max_side must be non-zero".into()));
    }
    if !limits.fits(1, 1, 4) {
        return Err(ImageError("image exceeds pixel budget".into()));
    }
    if bytes.is_empty() {
        return Err(ImageError("empty image input".into()));
    }
    if (bytes.len() as u64) > limits.max_encoded_bytes() {
        return Err(ImageError("encoded image exceeds byte limit".into()));
    }
    if crate::decode::is_svg(bytes) {
        return Err(ImageError(
            "SVG images are not raster images; use `svg_rgba_with_options`".into(),
        ));
    }
    if crate::ktx2::is_ktx2(bytes) {
        return Err(ImageError(
            "KTX2 block-compressed textures are not supported".into(),
        ));
    }
    Ok(())
}

#[cfg(feature = "runtime")]
pub(crate) fn validate_format_args(format: EncodeFormat) -> Result<(), ImageError> {
    match format {
        EncodeFormat::Png | EncodeFormat::Webp => Ok(()),
        EncodeFormat::Jpeg { quality, .. } => {
            if !(1..=100).contains(&quality) {
                return Err(ImageError("JPEG quality must be in 1..=100".into()));
            }
            Ok(())
        }
    }
}

#[cfg(feature = "runtime")]
pub(crate) fn validate_crop_syntax(rect: CropRect) -> Result<(u32, u32), ImageError> {
    if rect.width == 0 || rect.height == 0 {
        return Err(ImageError(
            "crop rectangle must have non-zero width and height".into(),
        ));
    }
    let Some(x_end) = rect.x.checked_add(rect.width) else {
        return Err(ImageError("crop rectangle overflows image bounds".into()));
    };
    let Some(y_end) = rect.y.checked_add(rect.height) else {
        return Err(ImageError("crop rectangle overflows image bounds".into()));
    };
    Ok((x_end, y_end))
}

#[cfg(feature = "runtime")]
pub(crate) fn validate_crop_bounds(
    rect: CropRect,
    img_w: u32,
    img_h: u32,
) -> Result<(), ImageError> {
    let (x_end, y_end) = validate_crop_syntax(rect)?;
    if x_end > img_w || y_end > img_h {
        return Err(ImageError(
            "crop rectangle exceeds upright image bounds".into(),
        ));
    }
    Ok(())
}

#[cfg(feature = "runtime")]
pub(crate) fn validate_rgba_buffer(
    width: u32,
    height: u32,
    byte_len: usize,
) -> Result<(), ImageError> {
    if width == 0 || height == 0 {
        return Err(ImageError("image dimensions must be non-zero".into()));
    }
    if width > i32::MAX as u32 || height > i32::MAX as u32 {
        return Err(ImageError(
            "PNG dimensions exceed 2147483647 pixels a side".into(),
        ));
    }
    let expected = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|px| px.checked_mul(4));
    let Some(expected_bytes) = expected.filter(|&n| usize::try_from(n).ok() == Some(byte_len))
    else {
        return Err(ImageError(
            "RGBA buffer length does not match width * height * 4".into(),
        ));
    };
    if expected_bytes > crate::MAX_ALLOC {
        return Err(ImageError(
            "PNG image exceeds maximum 256 MiB input allocation budget".into(),
        ));
    }
    Ok(())
}

#[cfg(all(
    feature = "runtime",
    any(
        test,
        all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")
    )
))]
#[cfg_attr(all(test, not(feature = "png")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WebPreflight {
    pub(crate) mime: &'static str,
    pub(crate) resize: (u32, u32),
}

#[cfg(all(
    feature = "runtime",
    any(
        test,
        all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")
    )
))]
fn web_format_mime(format: crate::probe::RasterFormat) -> &'static str {
    use crate::probe::RasterFormat;
    match format {
        RasterFormat::Png => "image/png",
        RasterFormat::Jpeg => "image/jpeg",
        RasterFormat::Gif => "image/gif",
        RasterFormat::Webp => "image/webp",
        RasterFormat::Bmp => "image/bmp",
        RasterFormat::Ico => "image/x-icon",
        RasterFormat::Avif => "image/avif",
        RasterFormat::Jxl => "image/jxl",
        RasterFormat::Heif => "image/heif",
        _ => "",
    }
}

/// Validates encoded headers strictly against `limits.for_source_decode()` (including
/// `w * h * 4 <= max_source_alloc()`) and output budgets before invoking browser
/// `createImageBitmap`. Fails closed on unsupported, truncated, or unparseable headers.
#[cfg(all(
    feature = "runtime",
    any(
        test,
        all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")
    )
))]
#[cfg_attr(all(test, not(feature = "png")), allow(dead_code))]
pub(crate) fn preflight_web_source(
    bytes: &[u8],
    crop_rect: Option<CropRect>,
    max_side: u32,
    limits: ImageLimits,
) -> Result<WebPreflight, ImageError> {
    let source_limits = limits.for_source_decode();
    crate::header::check_with_limits(bytes, source_limits)?;
    let (info, fmt) = crate::probe::probe_raster_with_format(bytes, source_limits)?;
    let [ew, eh] = info.encoded_size;
    if !source_limits.fits(ew, eh, 4) {
        return Err(ImageError("image exceeds source pixel budget".into()));
    }
    let resize = if let Some(rect) = crop_rect {
        let (out_w, out_h) = crate::mips::scaled_dimensions(rect.width, rect.height, max_side);
        if !limits.fits(out_w, out_h, 4) {
            return Err(ImageError("image exceeds pixel budget".into()));
        }
        if let Some([up_w, up_h]) = info.upright_size {
            validate_crop_bounds(rect, up_w, up_h)?;
        }
        (0, 0)
    } else {
        let target = crate::scaled::web_resize_target(bytes, max_side, limits)?.unwrap_or((0, 0));
        let (out_w, out_h) = crate::mips::scaled_dimensions(ew, eh, max_side);
        if !limits.fits(out_w, out_h, 4) {
            return Err(ImageError("image exceeds pixel budget".into()));
        }
        target
    };
    Ok(WebPreflight {
        mime: web_format_mime(fmt),
        resize,
    })
}

#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))
))]
mod native {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[inline]
    fn check_cancelled(cancel: &AtomicBool) -> Result<(), ImageError> {
        if cancel.load(Ordering::Acquire) {
            Err(ImageError("image transform cancelled".into()))
        } else {
            Ok(())
        }
    }

    use crate::{ImageError, ImageLimits};

    use super::{
        CropRect, EncodeFormat, validate_common_inputs, validate_crop_bounds, validate_crop_syntax,
        validate_format_args, validate_rgba_buffer,
    };

    #[inline]
    pub(super) fn check_encoder_feature(format: EncodeFormat) -> Result<(), ImageError> {
        match format {
            EncodeFormat::Png => {
                #[cfg(not(feature = "png"))]
                return Err(ImageError("PNG encoding needs rune's `png` feature".into()));
                #[cfg(feature = "png")]
                Ok(())
            }
            EncodeFormat::Jpeg { .. } => {
                #[cfg(not(feature = "jpeg-encode"))]
                return Err(ImageError(
                    "JPEG encoding needs rune's `jpeg-encode` feature".into(),
                ));
                #[cfg(feature = "jpeg-encode")]
                Ok(())
            }
            EncodeFormat::Webp => {
                #[cfg(not(feature = "webp"))]
                return Err(ImageError(
                    "WebP encoding needs rune's `webp` feature".into(),
                ));
                #[cfg(feature = "webp")]
                Ok(())
            }
        }
    }

    pub(super) fn crop_rgba(
        src_w: u32,
        src_h: u32,
        rgba: Vec<u8>,
        rect: CropRect,
    ) -> Result<Vec<u8>, ImageError> {
        validate_crop_bounds(rect, src_w, src_h)?;
        let src_row = usize::try_from(src_w)
            .ok()
            .and_then(|w| w.checked_mul(4))
            .ok_or_else(|| ImageError("source image dimensions overflow".into()))?;
        let src_bytes = usize::try_from(src_h)
            .ok()
            .and_then(|h| src_row.checked_mul(h))
            .ok_or_else(|| ImageError("source image dimensions overflow".into()))?;
        if src_bytes != rgba.len() {
            return Err(ImageError(
                "RGBA buffer length does not match width * height * 4".into(),
            ));
        }
        if rect.x == 0 && rect.y == 0 && rect.width == src_w && rect.height == src_h {
            return Ok(rgba);
        }
        let x_off = usize::try_from(rect.x)
            .ok()
            .and_then(|x| x.checked_mul(4))
            .ok_or_else(|| ImageError("crop rectangle overflows".into()))?;
        let dst_row = usize::try_from(rect.width)
            .ok()
            .and_then(|w| w.checked_mul(4))
            .ok_or_else(|| ImageError("crop rectangle overflows".into()))?;
        let dst_h = usize::try_from(rect.height)
            .map_err(|_| ImageError("crop rectangle overflows".into()))?;
        let dst_bytes = dst_row
            .checked_mul(dst_h)
            .ok_or_else(|| ImageError("crop rectangle overflows".into()))?;
        let mut out = Vec::new();
        out.try_reserve_exact(dst_bytes)
            .map_err(|_| ImageError("out of memory allocating cropped image".into()))?;
        let y0 =
            usize::try_from(rect.y).map_err(|_| ImageError("crop rectangle overflows".into()))?;
        for row in 0..dst_h {
            let start = (y0 + row)
                .checked_mul(src_row)
                .and_then(|r| r.checked_add(x_off))
                .ok_or_else(|| ImageError("crop rectangle overflows".into()))?;
            let end = start
                .checked_add(dst_row)
                .ok_or_else(|| ImageError("crop rectangle overflows".into()))?;
            out.extend_from_slice(&rgba[start..end]);
        }
        Ok(out)
    }

    pub(super) fn flatten_rgba_to_rgb(
        width: u32,
        height: u32,
        rgba: &[u8],
        matte: [u8; 3],
    ) -> Result<Vec<u8>, ImageError> {
        validate_rgba_buffer(width, height, rgba.len())?;
        let rgb_u64 = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|px| px.checked_mul(3))
            .ok_or_else(|| ImageError("JPEG dimensions overflow".into()))?;
        if rgb_u64 > crate::MAX_ALLOC / 4 {
            return Err(ImageError(
                "JPEG image exceeds maximum 64 MiB input allocation budget".into(),
            ));
        }
        let rgb_len =
            usize::try_from(rgb_u64).map_err(|_| ImageError("JPEG dimensions overflow".into()))?;
        let mut rgb = Vec::new();
        rgb.try_reserve_exact(rgb_len)
            .map_err(|_| ImageError("out of memory allocating JPEG buffer".into()))?;
        for px in rgba.chunks_exact(4) {
            let a = px[3];
            if a == 255 {
                rgb.extend_from_slice(&px[..3]);
            } else if a == 0 {
                rgb.extend_from_slice(&matte);
            } else {
                let alpha = u16::from(a);
                let inv = 255 - alpha;
                rgb.push(
                    ((u16::from(px[0]) * alpha + u16::from(matte[0]) * inv + 127) / 255) as u8,
                );
                rgb.push(
                    ((u16::from(px[1]) * alpha + u16::from(matte[1]) * inv + 127) / 255) as u8,
                );
                rgb.push(
                    ((u16::from(px[2]) * alpha + u16::from(matte[2]) * inv + 127) / 255) as u8,
                );
            }
        }
        Ok(rgb)
    }

    pub(super) fn encode_rgba(
        width: u32,
        height: u32,
        rgba: &[u8],
        format: EncodeFormat,
    ) -> Result<Vec<u8>, ImageError> {
        check_encoder_feature(format)?;
        match format {
            EncodeFormat::Png => crate::encode_png_rgba8(width, height, rgba),
            EncodeFormat::Jpeg { quality, matte } => {
                if !(1..=100).contains(&quality) {
                    return Err(ImageError("JPEG quality must be in 1..=100".into()));
                }
                let rgb = flatten_rgba_to_rgb(width, height, rgba, matte)?;
                crate::encode_jpeg_rgb8(width, height, &rgb, quality)
            }
            EncodeFormat::Webp => crate::encode_webp_lossless(width, height, rgba),
        }
    }

    fn crop_and_encode_sync(
        bytes: &[u8],
        crop_rect: Option<CropRect>,
        max_side: u32,
        format: EncodeFormat,
        limits: ImageLimits,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, ImageError> {
        check_cancelled(cancel)?;
        let Some(rect) = crop_rect else {
            let (w, h, rgba) =
                crate::contain::raster_rgba_contain(bytes, max_side, max_side, limits)?;
            check_cancelled(cancel)?;
            return encode_rgba(w, h, &rgba, format);
        };
        let (out_w, out_h) = crate::mips::scaled_dimensions(rect.width, rect.height, max_side);
        if !limits.fits(out_w, out_h, 4) {
            return Err(ImageError("image exceeds pixel budget".into()));
        }
        if let Ok(info) = crate::probe::probe_raster(bytes, limits)
            && let Some([up_w, up_h]) = info.upright_size
        {
            validate_crop_bounds(rect, up_w, up_h)?;
        }
        check_cancelled(cancel)?;
        let (w, h, rgba) = crate::contain::raster_rgba_contain(
            bytes,
            u32::MAX,
            u32::MAX,
            limits.for_source_decode(),
        )?;
        check_cancelled(cancel)?;
        let cropped = crop_rgba(w, h, rgba, rect)?;
        check_cancelled(cancel)?;
        let final_rgba = if (out_w, out_h) != (rect.width, rect.height) {
            crate::mips::downsample_rgba(rect.width, rect.height, &cropped, out_w, out_h)?
        } else {
            cropped
        };
        check_cancelled(cancel)?;
        encode_rgba(out_w, out_h, &final_rgba, format)
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    async fn run_off_thread<T: Send + Unpin + 'static>(
        work: impl FnOnce(&AtomicBool) -> Result<T, ImageError> + Send + 'static,
    ) -> Result<T, ImageError> {
        super::pool::run(work).await
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    async fn run_off_thread<T: Send + Unpin + 'static>(
        work: impl FnOnce(&AtomicBool) -> Result<T, ImageError> + Send + 'static,
    ) -> Result<T, ImageError> {
        work(&AtomicBool::new(false))
    }

    pub(super) async fn decode_rgba_scaled(
        bytes: Arc<[u8]>,
        max_side: u32,
        limits: ImageLimits,
    ) -> Result<(u32, u32, Vec<u8>), ImageError> {
        validate_common_inputs(&bytes, max_side, limits)?;
        run_off_thread(move |cancel| {
            check_cancelled(cancel)?;
            crate::contain::raster_rgba_contain(&bytes, max_side, max_side, limits)
        })
        .await
    }

    pub(super) async fn crop_and_encode(
        bytes: Arc<[u8]>,
        crop_rect: Option<CropRect>,
        max_side: u32,
        format: EncodeFormat,
        limits: ImageLimits,
    ) -> Result<Vec<u8>, ImageError> {
        validate_common_inputs(&bytes, max_side, limits)?;
        validate_format_args(format)?;
        check_encoder_feature(format)?;
        if let Some(rect) = crop_rect {
            validate_crop_syntax(rect)?;
        }
        run_off_thread(move |cancel| {
            crop_and_encode_sync(&bytes, crop_rect, max_side, format, limits, cancel)
        })
        .await
    }

    pub(super) async fn to_png(
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    ) -> Result<Vec<u8>, ImageError> {
        validate_rgba_buffer(width, height, rgba.len())?;
        check_encoder_feature(EncodeFormat::Png)?;
        run_off_thread(move |cancel| {
            check_cancelled(cancel)?;
            crate::encode_png_rgba8(width, height, &rgba)
        })
        .await
    }
}

/// Decodes a raster image off the UI thread to an upright, aspect-preserving straight-alpha sRGB
/// RGBA8 buffer `(width, height, rgba)` whose longer side is at most `max_side` pixels (without
/// upscaling), bounded by `limits`.
///
/// Applies container orientation metadata (EXIF 1..=8, PNG `eXIf`, WebP `EXIF`, AVIF `irot`/`imir`,
/// and JXL/HEIF transforms) and takes frame 0 of animated inputs. Rejects zero `max_side`, empty
/// input, payloads exceeding `limits.max_encoded_bytes()`, SVG/SVGZ documents, KTX2 textures, and
/// images exceeding `limits`.
///
/// On browser `wasm32` (`web-browser`), source headers are checked strictly against
/// `limits.max_source_side()`, `limits.max_source_pixels()`, and `limits.max_source_alloc()`
/// before calling `createImageBitmap`, and reading back via Canvas 2D premultiplies alpha.
/// Natively, work runs on a bounded worker queue (at most `available_parallelism().clamp(1, 8)`)
/// and dropping the future cancels queued or staged execution.
pub async fn decode_rgba_scaled(
    bytes: impl Into<Arc<[u8]>>,
    max_side: u32,
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    #[cfg(not(feature = "runtime"))]
    {
        let _ = (bytes.into(), max_side, limits);
        Err(crate::runtime_stub::runtime_disabled_error())
    }
    #[cfg(all(
        feature = "runtime",
        target_arch = "wasm32",
        target_os = "unknown",
        feature = "web-browser"
    ))]
    {
        web::decode_rgba_scaled(bytes.into(), max_side, limits).await
    }
    #[cfg(all(
        feature = "runtime",
        not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))
    ))]
    {
        native::decode_rgba_scaled(bytes.into(), max_side, limits).await
    }
}

/// Decodes a raster image off the UI thread, applies orientation metadata to upright it,
/// optionally crops `crop_rect` (in post-EXIF upright pixel coordinates), scales the longer side
/// down to at most `max_side` pixels without upscaling, and encodes into `format`.
///
/// Returns an [`ImageError`] on zero-area, overflowing, or out-of-bounds `crop_rect`, zero
/// `max_side`, `Jpeg` quality outside `1..=100`, payloads or dimensions exceeding `limits`, missing
/// codec features (on native), or a browser that falls back to a different MIME type when encoding
/// (for example Safari returning `image/png` for [`EncodeFormat::Webp`]).
///
/// On browser `wasm32` (`web-browser`), source headers are checked strictly against
/// `limits.max_source_side()`, `limits.max_source_pixels()`, and `limits.max_source_alloc()`
/// before calling `createImageBitmap`. Drawing through a 2D canvas premultiplies alpha, so
/// [`EncodeFormat::Png`] on web can zero RGB under `alpha == 0` and quantize low-alpha values.
/// Natively, dropping the returned future cancels queued work immediately and signals cancellation
/// between pipeline stages.
pub async fn crop_and_encode(
    bytes: impl Into<Arc<[u8]>>,
    crop_rect: Option<CropRect>,
    max_side: u32,
    format: EncodeFormat,
    limits: ImageLimits,
) -> Result<Vec<u8>, ImageError> {
    #[cfg(not(feature = "runtime"))]
    {
        let _ = (bytes.into(), crop_rect, max_side, format, limits);
        Err(crate::runtime_stub::runtime_disabled_error())
    }
    #[cfg(all(
        feature = "runtime",
        target_arch = "wasm32",
        target_os = "unknown",
        feature = "web-browser"
    ))]
    {
        web::crop_and_encode(bytes.into(), crop_rect, max_side, format, limits).await
    }
    #[cfg(all(
        feature = "runtime",
        not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))
    ))]
    {
        native::crop_and_encode(bytes.into(), crop_rect, max_side, format, limits).await
    }
}

/// Encodes straight-alpha sRGB RGBA8 pixels (`width * height * 4` bytes, rows top first) into a
/// lossless PNG off the UI thread.
///
/// On browser `wasm32` (`web-browser`), this delegates asynchronously to Canvas 2D
/// `convertToBlob`/`toBlob` so encoding stays off the UI thread without pulling a Rust PNG encoder
/// into the WASM bundle. Because 2D canvas backing stores premultiply alpha, RGB values where
/// `alpha == 0` can be cleared and low-alpha RGB precision can be quantized; callers that need
/// bit-exact straight-alpha PNG output on `wasm32` can call the synchronous
/// [`crate::encode_png_rgba8`] helper (requires `feature = "png"`).
pub async fn to_png(
    width: u32,
    height: u32,
    rgba: impl Into<Arc<[u8]>>,
) -> Result<Vec<u8>, ImageError> {
    #[cfg(not(feature = "runtime"))]
    {
        let _ = (width, height, rgba.into());
        Err(crate::runtime_stub::runtime_disabled_error())
    }
    #[cfg(all(
        feature = "runtime",
        target_arch = "wasm32",
        target_os = "unknown",
        feature = "web-browser"
    ))]
    {
        web::to_png(width, height, rgba.into()).await
    }
    #[cfg(all(
        feature = "runtime",
        not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))
    ))]
    {
        native::to_png(width, height, rgba.into()).await
    }
}

#[cfg(all(
    test,
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "png"
))]
#[path = "transform_tests.rs"]
mod tests;
