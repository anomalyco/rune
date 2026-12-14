#![forbid(unsafe_code)]
//! Direct JPEG decoding via `zune-jpeg`, replacing the duplicate `image/jpeg` + `jpeg-decoder`
//! stack while preserving EXIF orientation, APP2 ICC profile extraction, bounded allocation,
//! and opaque RGB8 direct downsampling.

use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;

use crate::{ImageError, ImageLimits, icc, mips};

use super::orient::Orientation;
use super::{DecodedRgba, over_budget};

/// Decodes a JPEG stream directly via `zune-jpeg` with bounded dimensions/allocation, APP2 ICC
/// colour management, EXIF orientation, and direct RGB8->RGBA8 downscaling when `max_px` is set.
///
/// Always configures `ColorSpace::RGB` **before** `decode_headers()` so `zune-jpeg` selects the
/// RGB conversion kernel during header parsing (and avoids its RGBA bug on CMYK/YCCK inputs),
/// then expands RGB8 to opaque RGBA8 explicitly when not downscaling.
pub(crate) fn decode_jpeg(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: Option<u32>,
) -> Result<DecodedRgba, ImageError> {
    let source_side = if max_px.is_some() { budget.max_source_side() } else { budget.max_side() };
    let source_alloc = if max_px.is_some() { budget.max_source_alloc() } else { budget.max_alloc() };

    let opts = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(source_side as usize)
        .set_max_height(source_side as usize)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    decoder.decode_headers().map_err(|e| ImageError(e.to_string()))?;

    let (dw_usize, dh_usize) = decoder
        .dimensions()
        .ok_or_else(|| ImageError("JPEG missing dimensions".into()))?;
    let dw = u32::try_from(dw_usize).map_err(|_| over_budget())?;
    let dh = u32::try_from(dh_usize).map_err(|_| over_budget())?;

    let (tw, th) = max_px.map_or((dw, dh), |m| mips::scaled_dimensions(dw, dh, m));
    let downscaling = (tw, th) != (dw, dh);
    if max_px.is_some() {
        if !budget.source_fits_dimensions(dw, dh) || !budget.fits(tw, th, 4) {
            return Err(over_budget());
        }
        let check_bpp = if downscaling { 3 } else { 4 };
        if !budget.source_fits_alloc(dw, dh, check_bpp) {
            return Err(over_budget());
        }
    } else if !budget.fits(dw, dh, 4) {
        return Err(over_budget());
    }

    let out_size = decoder.output_buffer_size().ok_or_else(over_budget)?;
    let expected_rgb = (dw as usize)
        .checked_mul(dh as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(over_budget)?;
    if out_size != expected_rgb || (out_size as u64) > source_alloc {
        return Err(over_budget());
    }

    let icc_profile = decoder.icc_profile();
    let orientation = decoder
        .exif()
        .and_then(|e| Orientation::from_exif_chunk(e))
        .unwrap_or(Orientation::NoTransforms);

    let mut rgb = Vec::new();
    rgb.try_reserve_exact(out_size).map_err(|_| over_budget())?;
    rgb.resize(out_size, 0);
    decoder.decode_into(&mut rgb).map_err(|e| ImageError(e.to_string()))?;

    let gamut = icc::apply_rgb(icc_profile.as_deref(), None, &mut rgb);
    if downscaling {
        let (sw, sh, rgba) =
            mips::downsample_rgb_to_rgba_with_max_source(dw, dh, &rgb, tw, th, source_side)?;
        let (ow, oh, rgba) = orientation.apply_rgba(sw, sh, rgba)?;
        if !budget.fits(ow, oh, 4) {
            return Err(over_budget());
        }
        Ok((ow, oh, rgba, gamut))
    } else {
        let rgba_len = (dw as usize)
            .checked_mul(dh as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(over_budget)?;
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(rgba_len).map_err(|_| over_budget())?;
        for p in rgb.as_chunks::<3>().0 {
            rgba.extend_from_slice(&[p[0], p[1], p[2], 255]);
        }
        drop(rgb);
        let (ow, oh, rgba) = orientation.apply_rgba(dw, dh, rgba)?;
        if !budget.fits(ow, oh, 4) {
            return Err(over_budget());
        }
        Ok((ow, oh, rgba, gamut))
    }
}