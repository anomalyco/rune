#![forbid(unsafe_code)]
//! Direct still WebP decoding via `image-webp` without pulling `dep:image`.

use std::io::Cursor;

use crate::{ImageError, ImageLimits, icc, mips};

use super::orient::Orientation;
use super::{DecodedRgba, over_budget};

/// Decodes a still WebP image directly via `image_webp::WebPDecoder`, applying ICC colour
/// management, optional downscaling, and EXIF orientation.
pub(crate) fn decode_webp(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: Option<u32>,
) -> Result<DecodedRgba, ImageError> {
    let source_side = if max_px.is_some() { budget.max_source_side() } else { budget.max_side() };
    let source_alloc = if max_px.is_some() { budget.max_source_alloc() } else { budget.max_alloc() };

    let mut decoder =
        image_webp::WebPDecoder::new(Cursor::new(bytes)).map_err(|e| ImageError(e.to_string()))?;
    decoder.set_memory_limit(usize::try_from(source_alloc).unwrap_or(usize::MAX));

    let (dw, dh) = decoder.dimensions();
    let (tw, th) = max_px.map_or((dw, dh), |m| mips::scaled_dimensions(dw, dh, m));
    let has_alpha = decoder.has_alpha();
    let is_rgb8_downscale = !has_alpha && (tw, th) != (dw, dh);
    let check_bpp = if is_rgb8_downscale { 3 } else { 4 };

    if max_px.is_some() {
        if !budget.source_fits_dimensions(dw, dh)
            || !budget.fits(tw, th, 4)
            || !budget.source_fits_alloc(dw, dh, check_bpp)
        {
            return Err(over_budget());
        }
    } else if !budget.fits(dw, dh, 4) {
        return Err(over_budget());
    }

    let raw_size = decoder.output_buffer_size().ok_or_else(over_budget)?;
    if (raw_size as u64) > source_alloc {
        return Err(over_budget());
    }

    let icc_profile = decoder.icc_profile().ok().flatten();
    let mut orientation = decoder
        .exif_metadata()
        .ok()
        .flatten()
        .and_then(|e| Orientation::from_exif_chunk(&e))
        .unwrap_or(Orientation::NoTransforms);
    if orientation == Orientation::NoTransforms {
        orientation = crate::scaled::webp_exif_orientation(bytes);
    }

    let mut raw = Vec::new();
    raw.try_reserve_exact(raw_size).map_err(|_| over_budget())?;
    raw.resize(raw_size, 0);
    decoder.read_image(&mut raw).map_err(|e| ImageError(e.to_string()))?;

    if is_rgb8_downscale {
        let gamut = icc::apply_rgb(icc_profile.as_deref(), None, &mut raw);
        let (sw, sh, rgba) =
            mips::downsample_rgb_to_rgba_with_max_source(dw, dh, &raw, tw, th, source_side)?;
        let (ow, oh, rgba) = orientation.apply_rgba(sw, sh, rgba)?;
        if !budget.fits(ow, oh, 4) {
            return Err(over_budget());
        }
        return Ok((ow, oh, rgba, gamut));
    }

    let mut rgba = if has_alpha {
        raw
    } else {
        let out_len = (dw as usize)
            .checked_mul(dh as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(over_budget)?;
        let mut out = Vec::new();
        out.try_reserve_exact(out_len).map_err(|_| over_budget())?;
        for p in raw.as_chunks::<3>().0 {
            out.extend_from_slice(&[p[0], p[1], p[2], 255]);
        }
        out
    };

    let gamut = icc::apply_rgba(icc_profile.as_deref(), None, &mut rgba);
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