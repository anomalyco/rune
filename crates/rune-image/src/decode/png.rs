#![forbid(unsafe_code)]
//! Direct PNG decoding via the `png` crate (`0.18`), handling 1/2/4/8/16-bit grayscale,
//! grayscale-alpha, indexed (`PLTE` + `tRNS`), RGB, and RGBA PNGs (with rounded 16→8-bit
//! down-conversion matching `image`) plus `iCCP`, `cICP`, and pre-/post-`IDAT` `eXIf` orientation
//! without pulling `dep:image`.

use std::io::Cursor;

use crate::{ColorGamut, ImageError, ImageLimits, icc, mips};

use super::orient::Orientation;
use super::{DecodedRgba, RgbaImage, over_budget};

/// Rounds a big-endian 16-bit PNG channel sample to 8 bits, matching `image::color::FromPrimitive`
/// (`round(c * 255 / 65535) == (c + 128) / 257`).
#[inline]
fn round_u16_to_u8(hi: u8, lo: u8) -> u8 {
    let v = u32::from(u16::from_be_bytes([hi, lo]));
    ((v + 128) / 257) as u8
}

/// Decodes a still PNG directly via `png::Decoder`, applying ICC/cICP color management,
/// optional downsampling in sensor coordinates (skipping RGBA8 expansion for opaque RGB8
/// downscales), and EXIF orientation.
pub(crate) fn decode_png(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: Option<u32>,
) -> Result<DecodedRgba, ImageError> {
    let source_side = if max_px.is_some() { budget.max_source_side() } else { budget.max_side() };
    let source_alloc = if max_px.is_some() { budget.max_source_alloc() } else { budget.max_alloc() };
    let png_limit = usize::try_from(source_alloc).unwrap_or(usize::MAX);
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: png_limit });
    decoder.set_ignore_text_chunk(true);
    // Use EXPAND (not STRIP_16) so 16-bit PNGs retain all 16 bits for rounded 16->8 conversion.
    decoder.set_transformations(png::Transformations::EXPAND);

    let info = decoder.read_header_info().map_err(|e| ImageError(e.to_string()))?;
    let (dw, dh) = (info.width, info.height);
    let (tw, th) = max_px.map_or((dw, dh), |m| mips::scaled_dimensions(dw, dh, m));
    if max_px.is_some() {
        if !budget.source_fits_dimensions(dw, dh) || !budget.fits(tw, th, 4) {
            return Err(over_budget());
        }
    } else if !budget.fits(dw, dh, 4) {
        return Err(over_budget());
    }

    let mut reader = decoder.read_info().map_err(|e| ImageError(e.to_string()))?;
    let (color_type, bit_depth) = reader.output_color_type();
    if !matches!(bit_depth, png::BitDepth::Eight | png::BitDepth::Sixteen) {
        return Err(ImageError(format!("unsupported expanded PNG bit depth {bit_depth:?}")));
    }
    let raw_size = reader.output_buffer_size().ok_or_else(over_budget)?;
    let is_rgb8_downscale =
        color_type == png::ColorType::Rgb && bit_depth == png::BitDepth::Eight && (tw, th) != (dw, dh);
    let check_bpp = if is_rgb8_downscale { 3 } else { 4 };
    if max_px.is_some() {
        if !budget.source_fits_alloc(dw, dh, check_bpp) || (raw_size as u64) > source_alloc {
            return Err(over_budget());
        }
    } else if (raw_size as u64) > source_alloc {
        return Err(over_budget());
    }

    let mut raw = Vec::new();
    raw.try_reserve_exact(raw_size).map_err(|_| over_budget())?;
    raw.resize(raw_size, 0);
    let out_info = reader.next_frame(&mut raw).map_err(|e| ImageError(e.to_string()))?;
    raw.truncate(out_info.buffer_size());
    // Drain trailing chunks (e.g. post-IDAT `eXIf`).
    reader.finish().ok();

    let icc_profile = reader.info().icc_profile.as_deref().map(<[u8]>::to_vec);
    let cicp = reader
        .info()
        .coding_independent_code_points
        .and_then(|c| {
            icc::cicp_gamut(
                c.color_primaries,
                c.transfer_function,
                c.matrix_coefficients,
                c.is_video_full_range_image,
            )
        })
        .or_else(|| icc::png_cicp_gamut(bytes));
    let mut orientation = reader
        .info()
        .exif_metadata
        .as_deref()
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms);
    if orientation == Orientation::NoTransforms {
        orientation = crate::scaled::png_exif_orientation(bytes);
    }

    if is_rgb8_downscale {
        let gamut = icc::apply_rgb(icc_profile.as_deref(), cicp, &mut raw);
        let (sw, sh, rgba) =
            mips::downsample_rgb_to_rgba_with_max_source(dw, dh, &raw, tw, th, source_side)?;
        let (ow, oh, rgba) = orientation.apply_rgba(sw, sh, rgba)?;
        if !budget.fits(ow, oh, 4) {
            return Err(over_budget());
        }
        return Ok((ow, oh, rgba, gamut));
    }

    let mut rgba = png_buffer_to_rgba8_depth(dw, dh, color_type, bit_depth, raw)?;
    let gamut = icc::apply_rgba(icc_profile.as_deref(), cicp, &mut rgba);
    if (tw, th) != (dw, dh) {
        let (sw, sh, rgba) =
            mips::downsample_rgba_to_with_max_source(dw, dh, rgba, tw, th, source_side)?;
        let (ow, oh, rgba) = orientation.apply_rgba(sw, sh, rgba)?;
        if !budget.fits(ow, oh, 4) {
            return Err(over_budget());
        }
        Ok((ow, oh, rgba, gamut))
    } else {
        let (ow, oh, rgba) = orientation.apply_rgba(dw, dh, rgba)?;
        if !budget.fits(ow, oh, 4) {
            return Err(over_budget());
        }
        Ok((ow, oh, rgba, gamut))
    }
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

/// Converts a normalized 8-bit `png` output buffer into packed straight-alpha RGBA8.
pub(crate) fn png_buffer_to_rgba8(
    w: u32,
    h: u32,
    color_type: png::ColorType,
    raw: Vec<u8>,
) -> Result<Vec<u8>, ImageError> {
    png_buffer_to_rgba8_depth(w, h, color_type, png::BitDepth::Eight, raw)
}

/// Converts an expanded 8-bit or 16-bit `png` output buffer into packed straight-alpha RGBA8,
/// rounding 16-bit channels rather than truncating.
fn png_buffer_to_rgba8_depth(
    w: u32,
    h: u32,
    color_type: png::ColorType,
    bit_depth: png::BitDepth,
    raw: Vec<u8>,
) -> Result<Vec<u8>, ImageError> {
    let pixels = (w as usize).checked_mul(h as usize).ok_or_else(over_budget)?;
    let out_len = pixels.checked_mul(4).ok_or_else(over_budget)?;
    match (color_type, bit_depth) {
        (png::ColorType::Rgba, png::BitDepth::Eight) => {
            if raw.len() != out_len {
                return Err(ImageError("PNG RGBA buffer length mismatch".into()));
            }
            Ok(raw)
        }
        (png::ColorType::Rgb, png::BitDepth::Eight) => {
            if raw.len() != pixels.checked_mul(3).ok_or_else(over_budget)? {
                return Err(ImageError("PNG RGB buffer length mismatch".into()));
            }
            let mut out = Vec::new();
            out.try_reserve_exact(out_len).map_err(|_| over_budget())?;
            for p in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[p[0], p[1], p[2], 255]);
            }
            Ok(out)
        }
        (png::ColorType::Grayscale, png::BitDepth::Eight) => {
            if raw.len() != pixels {
                return Err(ImageError("PNG grayscale buffer length mismatch".into()));
            }
            let mut out = Vec::new();
            out.try_reserve_exact(out_len).map_err(|_| over_budget())?;
            for &g in &raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            Ok(out)
        }
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight) => {
            if raw.len() != pixels.checked_mul(2).ok_or_else(over_budget)? {
                return Err(ImageError("PNG grayscale-alpha buffer length mismatch".into()));
            }
            let mut out = Vec::new();
            out.try_reserve_exact(out_len).map_err(|_| over_budget())?;
            for &[g, a] in raw.as_chunks::<2>().0 {
                out.extend_from_slice(&[g, g, g, a]);
            }
            Ok(out)
        }
        (png::ColorType::Rgba, png::BitDepth::Sixteen) => {
            if raw.len() != pixels.checked_mul(8).ok_or_else(over_budget)? {
                return Err(ImageError("PNG RGBA16 buffer length mismatch".into()));
            }
            let mut out = Vec::new();
            out.try_reserve_exact(out_len).map_err(|_| over_budget())?;
            for p in raw.as_chunks::<8>().0 {
                out.extend_from_slice(&[
                    round_u16_to_u8(p[0], p[1]),
                    round_u16_to_u8(p[2], p[3]),
                    round_u16_to_u8(p[4], p[5]),
                    round_u16_to_u8(p[6], p[7]),
                ]);
            }
            Ok(out)
        }
        (png::ColorType::Rgb, png::BitDepth::Sixteen) => {
            if raw.len() != pixels.checked_mul(6).ok_or_else(over_budget)? {
                return Err(ImageError("PNG RGB16 buffer length mismatch".into()));
            }
            let mut out = Vec::new();
            out.try_reserve_exact(out_len).map_err(|_| over_budget())?;
            for p in raw.as_chunks::<6>().0 {
                out.extend_from_slice(&[
                    round_u16_to_u8(p[0], p[1]),
                    round_u16_to_u8(p[2], p[3]),
                    round_u16_to_u8(p[4], p[5]),
                    255,
                ]);
            }
            Ok(out)
        }
        (png::ColorType::Grayscale, png::BitDepth::Sixteen) => {
            if raw.len() != pixels.checked_mul(2).ok_or_else(over_budget)? {
                return Err(ImageError("PNG L16 buffer length mismatch".into()));
            }
            let mut out = Vec::new();
            out.try_reserve_exact(out_len).map_err(|_| over_budget())?;
            for p in raw.as_chunks::<2>().0 {
                let g = round_u16_to_u8(p[0], p[1]);
                out.extend_from_slice(&[g, g, g, 255]);
            }
            Ok(out)
        }
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Sixteen) => {
            if raw.len() != pixels.checked_mul(4).ok_or_else(over_budget)? {
                return Err(ImageError("PNG LA16 buffer length mismatch".into()));
            }
            let mut out = Vec::new();
            out.try_reserve_exact(out_len).map_err(|_| over_budget())?;
            for p in raw.as_chunks::<4>().0 {
                let g = round_u16_to_u8(p[0], p[1]);
                let a = round_u16_to_u8(p[2], p[3]);
                out.extend_from_slice(&[g, g, g, a]);
            }
            Ok(out)
        }
        (png::ColorType::Indexed, _) => Err(ImageError("unexpected unexpanded indexed PNG".into())),
        (_, other) => Err(ImageError(format!("unsupported PNG bit depth {other:?}"))),
    }
}

/// Decodes a PNG into straight-alpha sRGB [`RgbaImage`] using only the `png` crate, converting
/// embedded Display P3 / BT.2020 `cICP` tags and RGB ICC profiles (when `icc` is enabled) to sRGB.
pub fn png_rgba8(bytes: &[u8]) -> Result<RgbaImage, ImageError> {
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(bytes),
        png::Limits { bytes: crate::MAX_ALLOC as usize },
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_transformations(png::Transformations::EXPAND);

    let info = decoder.read_header_info().map_err(|e| ImageError(e.to_string()))?;
    let (w, h) = (info.width, info.height);
    let max_bytes = crate::MAX_ALLOC;
    if w == 0
        || h == 0
        || u64::from(w)
            .checked_mul(u64::from(h))
            .and_then(|n| n.checked_mul(4))
            .is_none_or(|b| b > max_bytes)
    {
        return Err(over_budget());
    }
    let mut reader = decoder.read_info().map_err(|e| ImageError(e.to_string()))?;
    let (color_type, bit_depth) = reader.output_color_type();
    if !matches!(bit_depth, png::BitDepth::Eight | png::BitDepth::Sixteen) {
        return Err(ImageError(format!("unsupported expanded PNG bit depth {bit_depth:?}")));
    }
    let raw_size = reader.output_buffer_size().ok_or_else(over_budget)?;
    if (raw_size as u64) > max_bytes {
        return Err(over_budget());
    }
    let mut raw = Vec::new();
    raw.try_reserve_exact(raw_size).map_err(|_| over_budget())?;
    raw.resize(raw_size, 0);
    let out_info = reader.next_frame(&mut raw).map_err(|e| ImageError(e.to_string()))?;
    raw.truncate(out_info.buffer_size());

    let icc_profile = reader.info().icc_profile.as_deref().map(<[u8]>::to_vec);
    let cicp = reader
        .info()
        .coding_independent_code_points
        .and_then(|c| {
            icc::cicp_gamut(
                c.color_primaries,
                c.transfer_function,
                c.matrix_coefficients,
                c.is_video_full_range_image,
            )
        })
        .or_else(|| icc::png_cicp_gamut(bytes));

    let mut rgba = png_buffer_to_rgba8_depth(w, h, color_type, bit_depth, raw)?;
    match cicp {
        Some(ColorGamut::DisplayP3) => mips::convert_straight_p3_to_srgb(&mut rgba),
        Some(ColorGamut::Bt2020) => mips::convert_straight_bt2020_to_srgb(&mut rgba),
        Some(ColorGamut::Srgb) => {}
        None => icc::convert_rgba_to_srgb(icc_profile.as_deref(), &mut rgba),
    }
    Ok(RgbaImage::new(w, h, rgba))
}

/// Decodes PNG bytes into straight-alpha sRGB RGBA8 `(width, height, bytes)` (used by `rune-text`
/// for `sbix`/`CBDT` emoji strikes).
pub fn png_rgba_bytes(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let img = png_rgba8(bytes).ok()?;
    let (w, h) = img.dimensions();
    Some((w, h, img.into_raw()))
}