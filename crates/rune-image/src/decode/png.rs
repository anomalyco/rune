#![forbid(unsafe_code)]
//! Direct PNG decoding via [`rune_codecs::png`], handling 1/2/4/8/16-bit grayscale,
//! grayscale-alpha, indexed (`PLTE` + `tRNS`), RGB, and RGBA PNGs (with rounded 16→8-bit
//! down-conversion) plus `iCCP`, `cICP`, `sRGB`, `gAMA`, `cHRM`, `pHYs`, and pre-/post-`IDAT`
//! `eXIf` orientation with zero external codec dependencies.

use rune_codecs::png::{BitDepth, ColorType, InterlaceMethod, PngInfo, decode_rgb8, decode_rgba8, read_header};
use rune_codecs::{CodecError, DecodeLimits};

use crate::mips::ResizeTarget;
use crate::{ColorGamut, ImageError, ImageLimits, icc, mips};

#[cfg(any(test, all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "ico")))]
use super::DecodedRgba;
use super::orient::Orientation;
use super::raster::{StillRaster, oriented_intrinsic, swaps_axes};
use super::{RgbaImage, over_budget};

/// Upper bound on PNG per-scanline filter-tag overhead for `height` rows so exact `w * h * bpp`
/// pixel-buffer budgets still accept the matching filtered scanline buffer (`+1` byte per row for
/// non-interlaced PNGs; `<= 2 * height + 4` across all 7 Adam7 passes).
#[inline]
pub(crate) const fn png_filter_overhead(height: u32, interlace: InterlaceMethod) -> u64 {
    match interlace {
        InterlaceMethod::None => height as u64,
        InterlaceMethod::Adam7 => (height as u64).saturating_mul(2).saturating_add(4),
    }
}

#[inline]
fn png_decode_limits(
    max_side: u32,
    max_pixels: u64,
    max_alloc: u64,
    height: u32,
    interlace: InterlaceMethod,
) -> DecodeLimits {
    let max_bytes = usize::try_from(max_alloc.saturating_add(png_filter_overhead(height, interlace)))
        .unwrap_or(usize::MAX);
    DecodeLimits::new(max_side, max_side, max_pixels, max_bytes)
}

#[inline]
fn map_png_err(err: CodecError) -> ImageError {
    match err {
        CodecError::DimensionsExceeded { .. }
        | CodecError::PixelsExceeded { .. }
        | CodecError::MemoryLimitExceeded { .. }
        | CodecError::OutOfMemory => over_budget(),
        other => ImageError(other.to_string()),
    }
}

#[inline]
fn png_cicp(info: &PngInfo, bytes: &[u8]) -> Option<ColorGamut> {
    info.cicp
        .and_then(|c| {
            icc::cicp_gamut(
                c.color_primaries,
                c.transfer_characteristics,
                c.matrix_coefficients,
                c.video_full_range,
            )
        })
        .or_else(|| icc::png_cicp_gamut(bytes))
}

/// Decodes a still PNG directly via [`rune_codecs::png`], applying ICC/cICP color management,
/// optional downsampling in sensor coordinates (skipping RGBA8 expansion for opaque RGB8
/// downscales), mid-decode `alive` polling, and pre-/post-`IDAT` EXIF orientation.
pub(crate) fn decode_png_alive(
    bytes: &[u8],
    budget: ImageLimits,
    resize: Option<ResizeTarget>,
    alive: &dyn Fn() -> bool,
) -> Option<Result<StillRaster, ImageError>> {
    if !alive() {
        return None;
    }
    let source_side = if resize.is_some() { budget.max_source_side() } else { budget.max_side() };
    let source_pixels =
        if resize.is_some() { budget.max_source_pixels() } else { budget.max_pixels() };
    let source_alloc = if resize.is_some() { budget.max_source_alloc() } else { budget.max_alloc() };

    let header = match read_header(bytes) {
        Ok(h) => h,
        Err(e) => return Some(Err(ImageError(e.to_string()))),
    };
    let (dw, dh) = (header.width, header.height);
    let pre_orientation = crate::scaled::png_exif_orientation(bytes);
    let sensor_resize = resize.map(|r| r.for_sensor_orientation(swaps_axes(pre_orientation)));
    let (tw, th) = sensor_resize.map_or((dw, dh), |r| r.dimensions(dw, dh));
    if resize.is_some() {
        if !budget.source_fits_dimensions(dw, dh) || !budget.fits(tw, th, 4) {
            return Some(Err(over_budget()));
        }
    } else if !budget.fits(dw, dh, 4) {
        return Some(Err(over_budget()));
    }

    let native_bytes = header.row_bytes(dw).and_then(|r| r.checked_mul(u64::from(dh)));
    if native_bytes.is_none_or(|n| n > source_alloc) {
        return Some(Err(over_budget()));
    }

    let downscaling = (tw, th) != (dw, dh);
    let try_rgb8 =
        downscaling && header.color_type == ColorType::Rgb && header.bit_depth == BitDepth::Eight;
    let limits = png_decode_limits(source_side, source_pixels, source_alloc, dh, header.interlace);

    if try_rgb8 {
        if resize.is_some() && !budget.source_fits_alloc(dw, dh, 3) {
            return Some(Err(over_budget()));
        }
        if !alive() {
            return None;
        }
        match decode_rgb8(bytes, limits) {
            Ok(decoded) => {
                if !alive() {
                    return None;
                }
                let cicp = png_cicp(&decoded.info, bytes);
                let orientation = if pre_orientation != Orientation::NoTransforms {
                    pre_orientation
                } else {
                    decoded
                        .info
                        .exif
                        .as_deref()
                        .and_then(Orientation::from_exif_chunk)
                        .unwrap_or(Orientation::NoTransforms)
                };
                let intrinsic = oriented_intrinsic(dw, dh, orientation, resize);
                let mut raw = decoded.pixels;
                let gamut = icc::apply_rgb(decoded.info.icc_profile(), cicp, &mut raw);
                if !alive() {
                    return None;
                }
                let (sw, sh, rgba) = match mips::downsample_rgb_to_rgba_with_max_source_alive(
                    dw,
                    dh,
                    &raw,
                    tw,
                    th,
                    source_side,
                    alive,
                )? {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                drop(raw);
                if !alive() {
                    return None;
                }
                let (ow, oh, rgba) = match orientation.apply_rgba(sw, sh, rgba) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                if !budget.fits(ow, oh, 4) {
                    return Some(Err(over_budget()));
                }
                return Some(Ok(StillRaster { width: ow, height: oh, rgba, gamut, intrinsic }));
            }
            // RGB8 with `tRNS` is not opaque; fall through to RGBA8 decoding below.
            Err(CodecError::UnsupportedFormat) => {}
            Err(e) => return Some(Err(map_png_err(e))),
        }
    }

    if resize.is_some() && !budget.source_fits_alloc(dw, dh, 4) {
        return Some(Err(over_budget()));
    }
    if !alive() {
        return None;
    }

    let decoded = match decode_rgba8(bytes, limits) {
        Ok(d) => d,
        Err(e) => return Some(Err(map_png_err(e))),
    };
    if !alive() {
        return None;
    }
    let cicp = png_cicp(&decoded.info, bytes);
    let orientation = if pre_orientation != Orientation::NoTransforms {
        pre_orientation
    } else {
        decoded
            .info
            .exif
            .as_deref()
            .and_then(Orientation::from_exif_chunk)
            .unwrap_or(Orientation::NoTransforms)
    };
    let intrinsic = oriented_intrinsic(dw, dh, orientation, resize);

    let mut rgba = decoded.pixels;
    let gamut = icc::apply_rgba(decoded.info.icc_profile(), cicp, &mut rgba);
    if !alive() {
        return None;
    }
    let (rw, rh, rgba) = if downscaling {
        let (sw, sh, rgba) = match mips::downsample_rgba_to_with_max_source_alive(
            dw,
            dh,
            rgba,
            tw,
            th,
            source_side,
            alive,
        )? {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        if !alive() {
            return None;
        }
        (sw, sh, rgba)
    } else {
        (dw, dh, rgba)
    };
    let (ow, oh, rgba) = match orientation.apply_rgba(rw, rh, rgba) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    if !budget.fits(ow, oh, 4) {
        return Some(Err(over_budget()));
    }
    Some(Ok(StillRaster { width: ow, height: oh, rgba, gamut, intrinsic }))
}

#[cfg(any(test, all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "ico")))]
pub(crate) fn decode_png(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: Option<u32>,
) -> Result<DecodedRgba, ImageError> {
    decode_png_alive(bytes, budget, max_px.map(ResizeTarget::max_square), &|| true)
        .expect("always alive")
        .map(StillRaster::into_rgba)
}

/// Decodes a still PNG directly into straight-alpha RGBA8 with its preserved [`ColorGamut`]
/// (used by ICO PNG entries).
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "ico"))]
pub(crate) fn decode_png_rgba(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<DecodedRgba, ImageError> {
    decode_png(bytes, limits, None)
}

/// Colour-space conversion policy for [`png_rgba8_with_options`].
///
/// Follows the Web Platform `colorSpaceConversion` naming (`"default"` vs `"none"`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ColorSpaceConversion {
    /// Convert embedded Display P3 / BT.2020 `cICP` tags and RGB/Gray ICC profiles (when the
    /// `icc` feature is enabled) to sRGB, matching [`png_rgba8`].
    #[default]
    Default,
    /// Skip embedded `cICP` and ICC colour-space transforms, preserving the PNG's encoded channel
    /// values after expansion to straight-alpha RGBA8.
    ///
    /// Pixels returned in this mode retain the source PNG's colour space and are not guaranteed to
    /// be sRGB.
    None,
}

/// Per-call options for [`png_rgba8_with_options`].
///
/// Defaults match [`png_rgba8`]: straight-alpha RGBA8 output with embedded `cICP` and ICC profiles
/// converted to sRGB under Rune's 256 MiB decode ceiling. Use [`Self::with_limits`] to also
/// enforce tighter per-call [`ImageLimits`] budgets before allocating decoded pixel buffers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PngDecodeOptions {
    color_space_conversion: ColorSpaceConversion,
    limits: Option<ImageLimits>,
}

impl PngDecodeOptions {
    /// Creates PNG decode options matching [`png_rgba8`]'s defaults.
    #[inline]
    pub const fn new() -> Self {
        Self { color_space_conversion: ColorSpaceConversion::Default, limits: None }
    }

    /// Sets whether embedded `cICP` and ICC colour-space conversions are applied to decoded
    /// pixels.
    #[inline]
    pub const fn with_color_space_conversion(
        mut self,
        conversion: ColorSpaceConversion,
    ) -> Self {
        self.color_space_conversion = conversion;
        self
    }

    /// Returns the configured [`ColorSpaceConversion`] policy.
    #[inline]
    pub const fn color_space_conversion(self) -> ColorSpaceConversion {
        self.color_space_conversion
    }

    /// Sets per-call [`ImageLimits`] (`max_side`, `max_pixels`, `max_alloc`, and
    /// `max_encoded_bytes`, all clamped to Rune's hard ceilings by [`ImageLimits`]) enforced
    /// before allocating decoded pixel buffers.
    ///
    /// When unset (the default), [`png_rgba8_with_options`] uses [`png_rgba8`]'s 256 MiB decode
    /// allocation cap. When set, images exceeding the budget fail with an error rather than
    /// resizing.
    #[inline]
    pub const fn with_limits(mut self, limits: ImageLimits) -> Self {
        self.limits = Some(limits);
        self
    }

    /// Returns the configured caller [`ImageLimits`], or `None` when using [`png_rgba8`]'s default
    /// bounds.
    #[inline]
    pub const fn limits(self) -> Option<ImageLimits> {
        self.limits
    }
}

type IccConvertRgbaFn = fn(Option<&[u8]>, &mut [u8]);

#[cold]
#[inline(never)]
fn encoded_over_budget() -> ImageError {
    ImageError("encoded image exceeds byte limit".into())
}

fn png_rgba8_inner(
    bytes: &[u8],
    options: PngDecodeOptions,
    convert_icc: Option<IccConvertRgbaFn>,
) -> Result<RgbaImage, ImageError> {
    let (max_side, max_pixels, max_alloc, max_encoded_bytes) = match options.limits {
        Some(l) => (l.max_side(), l.max_pixels(), l.max_alloc(), Some(l.max_encoded_bytes())),
        None => (u32::MAX, u64::MAX, crate::MAX_ALLOC, None),
    };
    if let Some(max_encoded) = max_encoded_bytes
        && (bytes.len() as u64) > max_encoded
    {
        return Err(encoded_over_budget());
    }
    let header = read_header(bytes).map_err(|e| ImageError(e.to_string()))?;
    let (w, h) = (header.width, header.height);
    let pixels = u64::from(w) * u64::from(h);
    if w == 0
        || h == 0
        || w > max_side
        || h > max_side
        || pixels > max_pixels
        || pixels.checked_mul(4).is_none_or(|b| b > max_alloc)
        || header
            .row_bytes(w)
            .and_then(|r| r.checked_mul(u64::from(h)))
            .is_none_or(|b| b > max_alloc)
    {
        return Err(over_budget());
    }
    let limits = png_decode_limits(max_side, max_pixels, max_alloc, h, header.interlace);
    let decoded = decode_rgba8(bytes, limits).map_err(map_png_err)?;
    let mut rgba = decoded.pixels;
    if options.color_space_conversion == ColorSpaceConversion::Default {
        let cicp = png_cicp(&decoded.info, bytes);
        match cicp {
            Some(ColorGamut::DisplayP3) => mips::convert_straight_p3_to_srgb(&mut rgba),
            Some(ColorGamut::Bt2020) => mips::convert_straight_bt2020_to_srgb(&mut rgba),
            Some(ColorGamut::Srgb) => {}
            None => {
                if let Some(convert) = convert_icc {
                    convert(decoded.info.icc_profile(), &mut rgba);
                }
            }
        }
    }
    Ok(RgbaImage::new(w, h, rgba))
}

/// Decodes a PNG into straight-alpha [`RgbaImage`] via [`rune_codecs::png`] using caller-supplied
/// [`PngDecodeOptions`].
///
/// With [`ColorSpaceConversion::Default`], embedded Display P3 / BT.2020 `cICP` tags and RGB/Gray
/// ICC profiles (when `icc` is enabled) are converted to sRGB, matching [`png_rgba8`].
/// With [`ColorSpaceConversion::None`], embedded colour transforms are skipped and the returned
/// [`RgbaImage`] preserves the PNG's encoded channel values after expansion to straight-alpha
/// RGBA8 (which may not be sRGB). When [`PngDecodeOptions::with_limits`] is set,
/// `limits.max_side()`, `limits.max_pixels()`, `limits.max_alloc()`, and
/// `limits.max_encoded_bytes()` (all clamped to Rune's hard ceilings by [`ImageLimits`]) are
/// enforced before allocating the decoded pixel buffer, failing with an error rather than resizing
/// when the image exceeds the budget. Input validation, CRC checks, and Rune's decode ceiling
/// remain active in all modes.
pub fn png_rgba8_with_options(
    bytes: &[u8],
    options: PngDecodeOptions,
) -> Result<RgbaImage, ImageError> {
    let convert_icc = match options.color_space_conversion {
        ColorSpaceConversion::Default => Some(icc::convert_rgba_to_srgb as IccConvertRgbaFn),
        ColorSpaceConversion::None => None,
    };
    png_rgba8_inner(bytes, options, convert_icc)
}

/// Decodes a PNG into straight-alpha sRGB [`RgbaImage`] via [`rune_codecs::png`], converting
/// embedded Display P3 / BT.2020 `cICP` tags and RGB ICC profiles (when `icc` is enabled) to sRGB.
pub fn png_rgba8(bytes: &[u8]) -> Result<RgbaImage, ImageError> {
    png_rgba8_with_options(bytes, PngDecodeOptions::new())
}

/// Decodes a PNG into straight-alpha sRGB [`RgbaImage`] via [`rune_codecs::png`] under
/// caller-supplied [`ImageLimits`], converting embedded Display P3 / BT.2020 `cICP` tags and
/// RGB ICC profiles (when `icc` is enabled) to sRGB.
///
/// Equivalent to calling [`png_rgba8_with_options`] with
/// `PngDecodeOptions::new().with_limits(limits)`. Enforces `limits.max_side()`,
/// `limits.max_pixels()`, `limits.max_alloc()`, and `limits.max_encoded_bytes()` (all clamped to
/// Rune's hard ceilings by [`ImageLimits`]) before allocating the decoded pixel buffer, failing
/// with an error rather than resizing when the image exceeds the budget.
pub fn png_rgba8_with_limits(bytes: &[u8], limits: ImageLimits) -> Result<RgbaImage, ImageError> {
    png_rgba8_with_options(bytes, PngDecodeOptions::new().with_limits(limits))
}

/// Decodes PNG bytes into straight-alpha sRGB RGBA8 `(width, height, bytes)` with full embedded
/// `cICP` and RGB ICC profile conversion to sRGB.
pub fn png_rgba_bytes(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let img = png_rgba8(bytes).ok()?;
    let (w, h) = img.dimensions();
    Some((w, h, img.into_raw()))
}

/// Decodes PNG bytes into straight-alpha sRGB RGBA8 `(width, height, bytes)` converting PNG3
/// `cICP` Display P3 / BT.2020 tags via pure-Rust math without invoking ICC profile transforms
/// (used by `rune-text` for `sbix`/`CBDT` bitmap emoji strikes).
pub fn png_rgba_bytes_srgb(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let img = png_rgba8_inner(bytes, PngDecodeOptions::new(), None).ok()?;
    let (w, h) = img.dimensions();
    Some((w, h, img.into_raw()))
}
