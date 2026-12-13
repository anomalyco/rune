//! Still raster image decoding via the `image` crate (and codec-specific fast paths) plus
//! disabled-codec error reporting and single-format PNG decode helpers.

#[cfg(any(
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
use crate::{ColorGamut, icc, mips};
use crate::{ImageError, ImageLimits};

use super::DecodedRgba;
#[cfg(any(
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
use super::over_budget;

/// Returns an actionable [`ImageError`] naming the required Cargo feature when `bytes` sniff
/// as a recognised native raster format whose decoder feature is disabled in this build.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(unused_variables)]
pub(crate) fn disabled_codec_error(bytes: &[u8]) -> Option<ImageError> {
    #[cfg(not(feature = "png"))]
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(ImageError("PNG images need rune's `png` feature".into()));
    }
    #[cfg(not(feature = "jpeg"))]
    if bytes.starts_with(&[0xff, 0xd8]) {
        return Some(ImageError("JPEG images need rune's `jpeg` feature".into()));
    }
    #[cfg(not(feature = "gif"))]
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(ImageError("GIF images need rune's `gif` feature".into()));
    }
    #[cfg(not(feature = "webp"))]
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(ImageError("WebP images need rune's `webp` feature".into()));
    }
    #[cfg(not(feature = "bmp"))]
    if bytes.starts_with(b"BM") {
        return Some(ImageError("BMP images need rune's `bmp` feature".into()));
    }
    #[cfg(not(feature = "ico"))]
    if bytes.len() >= 4
        && bytes[0] == 0
        && bytes[1] == 0
        && matches!(bytes[2], 1 | 2)
        && bytes[3] == 0
    {
        return Some(ImageError("ICO images need rune's `ico` feature".into()));
    }
    #[cfg(not(feature = "exr"))]
    if crate::exr::is_exr(bytes) {
        return Some(ImageError("OpenEXR images need rune's `exr` feature".into()));
    }
    None
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(unused_variables)]
pub(super) fn decode_still_raster_with_limits(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: Option<u32>,
    alive: &dyn Fn() -> bool,
) -> Option<Result<DecodedRgba, ImageError>> {
    if let Some(err) = disabled_codec_error(bytes) {
        return Some(Err(err));
    }
    if let Some(max_px) = max_px {
        #[cfg(feature = "png")]
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            match crate::scaled::decode_png_scaled(bytes, budget, max_px, alive) {
                crate::scaled::ScaledDecodeOutcome::Decoded(res) => return Some(res),
                crate::scaled::ScaledDecodeOutcome::Cancelled => return None,
                crate::scaled::ScaledDecodeOutcome::Fallback => {}
            }
        }
        #[cfg(feature = "jpeg")]
        if bytes.starts_with(&[0xff, 0xd8]) {
            match crate::scaled::decode_jpeg_scaled(bytes, budget, max_px) {
                crate::scaled::ScaledDecodeOutcome::Decoded(res) => return Some(res),
                crate::scaled::ScaledDecodeOutcome::Cancelled => return None,
                crate::scaled::ScaledDecodeOutcome::Fallback => {}
            }
        }
    }
    if !alive() {
        return None;
    }
    #[cfg(any(
        feature = "png",
        feature = "jpeg",
        feature = "gif",
        feature = "webp",
        feature = "bmp",
        feature = "ico",
        feature = "exr"
    ))]
    {
        Some(decode_still_raster_image_crate(bytes, budget, max_px))
    }
    #[cfg(not(any(
        feature = "png",
        feature = "jpeg",
        feature = "gif",
        feature = "webp",
        feature = "bmp",
        feature = "ico",
        feature = "exr"
    )))]
    {
        Some(Err(ImageError(
            "unsupported image format (no raster image codecs enabled)".into(),
        )))
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "png"))]
pub(super) fn decode_still_raster_with_limits(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: Option<u32>,
    alive: &dyn Fn() -> bool,
) -> Option<Result<DecodedRgba, ImageError>> {
    if let Some(max_px) = max_px
        && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
    {
        match crate::scaled::decode_png_scaled(bytes, budget, max_px, alive) {
            crate::scaled::ScaledDecodeOutcome::Decoded(res) => return Some(res),
            crate::scaled::ScaledDecodeOutcome::Cancelled => return None,
            crate::scaled::ScaledDecodeOutcome::Fallback => {}
        }
    }
    if !alive() {
        return None;
    }
    Some(decode_still_raster_image_crate(bytes, budget, max_px))
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "png")))]
pub(super) fn decode_still_raster_with_limits(
    _bytes: &[u8],
    _budget: ImageLimits,
    _max_px: Option<u32>,
    _alive: &dyn Fn() -> bool,
) -> Option<Result<DecodedRgba, ImageError>> {
    Some(Err(ImageError(
        "Rust raster decoding is disabled on wasm32 without the `png` feature".into(),
    )))
}

#[cfg(any(
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
pub(crate) fn decode_still_raster_image_crate(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: Option<u32>,
) -> Result<DecodedRgba, ImageError> {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    if let Some(err) = disabled_codec_error(bytes) {
        return Err(err);
    }
    if crate::exr::is_exr(bytes) {
        #[cfg(not(all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown")))))]
        return Err(ImageError("OpenEXR images need rune's `exr` feature".into()));
        #[cfg(all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown"))))]
        {
            let exr_budget = if max_px.is_some() { budget.for_source_decode() } else { budget };
            let (_w, _h) = crate::exr::dimensions_with_limits(bytes, exr_budget)?;
        }
    }
    use crate::image_crate::{self as image, ImageDecoder};
    let error = |e: image::ImageError| ImageError(e.to_string());
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| ImageError(e.to_string()))?;
    let source_side = if max_px.is_some() { budget.max_source_side() } else { budget.max_side() };
    let source_alloc = if max_px.is_some() { budget.max_source_alloc() } else { budget.max_alloc() };
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(source_side);
    limits.max_image_height = Some(source_side);
    limits.max_alloc = Some(source_alloc);
    reader.limits(limits.clone());
    // `ImageReader::decode`, keeping the decoder to read its EXIF orientation (a phone's JPEG
    // stores its pixels as the sensor saw them and says how to turn them upright).
    let mut decoder = reader.into_decoder().map_err(error)?;
    let (dw, dh) = decoder.dimensions();
    let total_bytes = decoder.total_bytes();
    if let Some(max_px) = max_px {
        if !budget.source_fits_dimensions(dw, dh) {
            return Err(over_budget());
        }
        let (tw, th) = mips::scaled_dimensions(dw, dh, max_px);
        if !budget.fits(tw, th, 4) {
            return Err(over_budget());
        }
        let is_rgb8_downscale = decoder.color_type() == image::ColorType::Rgb8 && (tw, th) != (dw, dh);
        let bpp = if is_rgb8_downscale { 3 } else { 4 };
        if !budget.source_fits_alloc(dw, dh, bpp) || total_bytes > source_alloc {
            return Err(over_budget());
        }
    } else if !budget.fits(dw, dh, 4) || total_bytes > source_alloc {
        return Err(over_budget());
    }
    limits.reserve(total_bytes).map_err(error)?;
    decoder.set_limits(limits).map_err(error)?;
    let mut orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    if orientation == image::metadata::Orientation::NoTransforms && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        orientation = crate::scaled::png_exif_orientation(bytes);
    }
    let icc = decoder.icc_profile().ok().flatten();
    let cicp = icc::png_cicp_gamut(bytes);
    let image = image::DynamicImage::from_decoder(decoder).map_err(error)?;
    let (w, h) = (image.width(), image.height());
    let (tw, th) = max_px.map_or((w, h), |max_px| mips::scaled_dimensions(w, h, max_px));
    if (tw, th) != (w, h) {
        // Downsample in sensor coordinates before applying EXIF orientation so rotating a large
        // source operates on the small output buffer rather than duplicating a full-size frame.
        let (sw, sh, rgba, gamut) = match image {
            // Skip the full-size RGBA8 intermediate for opaque RGB8 images that are downscaling:
            // classify/convert ICC in place on the 3-byte RGB8 buffer and resample directly to RGBA8.
            image::DynamicImage::ImageRgb8(rgb) => {
                let mut raw = rgb.into_raw();
                let gamut = icc::apply_rgb(icc.as_deref(), cicp, &mut raw);
                let (sw, sh, rgba) = mips::downsample_rgb_to_rgba_with_max_source(w, h, &raw, tw, th, source_side)?;
                (sw, sh, rgba, gamut)
            }
            image::DynamicImage::ImageRgb32F(rgb) => {
                let (sw, sh, rgba) = crate::exr::downsample_linear_rgb32f_to_srgb_rgba(w, h, rgb.as_raw(), tw, th)?;
                (sw, sh, rgba, ColorGamut::Srgb)
            }
            image::DynamicImage::ImageRgba32F(rgba) => {
                let (sw, sh, rgba) = crate::exr::downsample_linear_rgba32f_to_srgb_rgba(w, h, rgba.as_raw(), tw, th)?;
                (sw, sh, rgba, ColorGamut::Srgb)
            }
            other => {
                let mut raw = other.into_rgba8().into_raw();
                let gamut = icc::apply_rgba(icc.as_deref(), cicp, &mut raw);
                let (sw, sh, rgba) = mips::downsample_rgba_to_with_max_source(w, h, raw, tw, th, source_side)?;
                (sw, sh, rgba, gamut)
            }
        };
        let (ow, oh, rgba) = crate::scaled::apply_orientation_rgba(sw, sh, rgba, orientation)?;
        if !budget.fits(ow, oh, 4) {
            return Err(over_budget());
        }
        Ok((ow, oh, rgba, gamut))
    } else {
        let mut image = image;
        image.apply_orientation(orientation);
        let (w, h) = (image.width(), image.height());
        if !budget.fits(w, h, 4) {
            return Err(over_budget());
        }
        let (raw, gamut) = match image {
            image::DynamicImage::ImageRgb32F(rgb) => (
                crate::exr::linear_rgb32f_to_srgb_rgba(w, h, rgb.as_raw())?,
                ColorGamut::Srgb,
            ),
            image::DynamicImage::ImageRgba32F(rgba) => (
                crate::exr::linear_rgba32f_to_srgb_rgba(w, h, rgba.as_raw())?,
                ColorGamut::Srgb,
            ),
            other => {
                let mut raw = other.into_rgba8().into_raw();
                let gamut = icc::apply_rgba(icc.as_deref(), cicp, &mut raw);
                (raw, gamut)
            }
        };
        let expected = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4));
        if expected != Some(raw.len()) {
            return Err(ImageError("RGBA image dimensions or byte length are invalid".into()));
        }
        Ok((w, h, raw, gamut))
    }
}

/// A PNG decoded to 8-bit RGBA by the PNG decoder alone. `image::load_from_memory_with_format`
/// dispatches on the format at run time, which links every codec the crate is built with (JPEG,
/// WebP, GIF, BMP, ICO) into an app that only ever reads PNGs from the clipboard or a cursor.
/// The same decoder and limits as that call's PNG arm, with embedded RGB ICC profiles converted
/// to sRGB when the `icc` feature is enabled.
#[cfg(feature = "png")]
#[doc(hidden)]
pub fn png_rgba8(bytes: &[u8]) -> crate::image_crate::ImageResult<crate::image_crate::RgbaImage> {
    use crate::image_crate::{self as image, ImageDecoder};
    let mut decoder = image::codecs::png::PngDecoder::with_limits(std::io::Cursor::new(bytes), image::Limits::default())?;
    let icc = decoder.icc_profile().ok().flatten();
    let cicp = icc::png_cicp_gamut(bytes);
    let mut rgba = image::DynamicImage::from_decoder(decoder)?.into_rgba8();
    match cicp {
        Some(ColorGamut::DisplayP3) => mips::convert_straight_p3_to_srgb(&mut rgba),
        Some(ColorGamut::Bt2020) => mips::convert_straight_bt2020_to_srgb(&mut rgba),
        Some(ColorGamut::Srgb) => {}
        None => icc::convert_rgba_to_srgb(icc.as_deref(), &mut rgba),
    }
    Ok(rgba)
}

/// Decodes PNG bytes into straight-alpha sRGB RGBA8 `(width, height, bytes)` without exposing
/// `image::RgbaImage` to downstream crates (used by `rune-text` for `sbix`/`CBDT` emoji strikes).
#[cfg(feature = "png")]
#[doc(hidden)]
pub fn png_rgba_bytes(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let img = png_rgba8(bytes).ok()?;
    Some((img.width(), img.height(), img.into_raw()))
}