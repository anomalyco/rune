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
        .set_max_height(source_side as usize);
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
    } else if !budget.fits(dw, dh, 4) {
        return Err(over_budget());
    }

    // Request RGB directly when downscaling (3 BPP avoids a full-size RGBA8 intermediate),
    // and RGBA directly at 1:1 (zune-jpeg's SIMD YCbCr->RGBA writes 4 BPP in one pass!).
    let out_cs = if downscaling { ColorSpace::RGB } else { ColorSpace::RGBA };
    let bpp = out_cs.num_components() as u64;
    if max_px.is_some() {
        if !budget.source_fits_alloc(dw, dh, bpp) {
            return Err(over_budget());
        }
    } else if !budget.fits(dw, dh, bpp) {
        return Err(over_budget());
    }

    let opts = decoder.options().jpeg_set_out_colorspace(out_cs);
    decoder.set_options(opts);
    let out_size = decoder.output_buffer_size().ok_or_else(over_budget)?;
    if (out_size as u64) > source_alloc {
        return Err(over_budget());
    }

    let icc_profile = decoder.icc_profile();
    let orientation = decoder
        .exif()
        .and_then(|e| Orientation::from_exif_chunk(e))
        .unwrap_or(Orientation::NoTransforms);

    let mut raw = Vec::new();
    raw.try_reserve_exact(out_size).map_err(|_| over_budget())?;
    raw.resize(out_size, 0);
    decoder.decode_into(&mut raw).map_err(|e| ImageError(e.to_string()))?;

    if downscaling {
        let gamut = icc::apply_rgb(icc_profile.as_deref(), None, &mut raw);
        let (sw, sh, rgba) =
            mips::downsample_rgb_to_rgba_with_max_source(dw, dh, &raw, tw, th, source_side)?;
        let (ow, oh, rgba) = orientation.apply_rgba(sw, sh, rgba)?;
        if !budget.fits(ow, oh, 4) {
            return Err(over_budget());
        }
        Ok((ow, oh, rgba, gamut))
    } else {
        let gamut = icc::apply_rgba(icc_profile.as_deref(), None, &mut raw);
        let (ow, oh, rgba) = orientation.apply_rgba(dw, dh, raw)?;
        if !budget.fits(ow, oh, 4) {
            return Err(over_budget());
        }
        Ok((ow, oh, rgba, gamut))
    }
}