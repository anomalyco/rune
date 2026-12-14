#![forbid(unsafe_code)]
//! Direct JPEG decoding via `zune-jpeg`, replacing the duplicate `image/jpeg` + `jpeg-decoder`
//! stack while preserving EXIF orientation, APP2 ICC profile extraction, bounded allocation,
//! mid-decode cancellation polling, and opaque RGB8 direct downsampling.

use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;

use crate::mips::ResizeTarget;
use crate::{ImageError, ImageLimits, icc, mips};

use super::orient::Orientation;
#[cfg(test)]
use super::DecodedRgba;
use super::over_budget;
use super::raster::{StillRaster, oriented_intrinsic, swaps_axes};

/// Decodes a JPEG stream directly via `zune-jpeg` with bounded dimensions/allocation, APP2 ICC
/// colour management (deferred onto the downscaled buffer when resizing), EXIF orientation,
/// mid-decode `alive` polling, and direct RGB8->RGBA8 downscaling when `resize` is set.
///
/// Always configures `ColorSpace::RGB` **before** `decode_headers()` so `zune-jpeg` selects the
/// RGB conversion kernel during header parsing (and avoids its RGBA bug on CMYK/YCCK inputs),
/// then expands RGB8 to opaque RGBA8 explicitly when not downscaling.
pub(crate) fn decode_jpeg_alive(
    bytes: &[u8],
    budget: ImageLimits,
    resize: Option<ResizeTarget>,
    alive: &dyn Fn() -> bool,
) -> Option<Result<StillRaster, ImageError>> {
    if !alive() {
        return None;
    }
    let source_side = if resize.is_some() { budget.max_source_side() } else { budget.max_side() };
    let source_alloc = if resize.is_some() { budget.max_source_alloc() } else { budget.max_alloc() };

    let opts = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(source_side as usize)
        .set_max_height(source_side as usize)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    if let Err(e) = decoder.decode_headers() {
        return Some(Err(ImageError(e.to_string())));
    }

    let Some((dw_usize, dh_usize)) = decoder.dimensions() else {
        return Some(Err(ImageError("JPEG missing dimensions".into())));
    };
    let (Ok(dw), Ok(dh)) = (u32::try_from(dw_usize), u32::try_from(dh_usize)) else {
        return Some(Err(over_budget()));
    };

    let icc_profile = decoder.icc_profile();
    let orientation = decoder
        .exif()
        .and_then(|e| Orientation::from_exif_chunk(e))
        .unwrap_or(Orientation::NoTransforms);
    let sensor_resize = resize.map(|r| r.for_sensor_orientation(swaps_axes(orientation)));
    let (tw, th) = sensor_resize.map_or((dw, dh), |r| r.dimensions(dw, dh));
    let downscaling = (tw, th) != (dw, dh);
    let intrinsic = oriented_intrinsic(dw, dh, orientation, resize);

    if resize.is_some() {
        if !budget.source_fits_dimensions(dw, dh) || !budget.fits(tw, th, 4) {
            return Some(Err(over_budget()));
        }
        let check_bpp = if downscaling { 3 } else { 4 };
        if !budget.source_fits_alloc(dw, dh, check_bpp) {
            return Some(Err(over_budget()));
        }
    } else if !budget.fits(dw, dh, 4) {
        return Some(Err(over_budget()));
    }

    let Some(out_size) = decoder.output_buffer_size() else {
        return Some(Err(over_budget()));
    };
    let Some(expected_rgb) = (dw as usize).checked_mul(dh as usize).and_then(|n| n.checked_mul(3)) else {
        return Some(Err(over_budget()));
    };
    if out_size != expected_rgb || (out_size as u64) > source_alloc {
        return Some(Err(over_budget()));
    }
    if !alive() {
        return None;
    }

    let mut rgb = Vec::new();
    if rgb.try_reserve_exact(out_size).is_err() {
        return Some(Err(over_budget()));
    }
    rgb.resize(out_size, 0);
    if let Err(e) = decoder.decode_into(&mut rgb) {
        return Some(Err(ImageError(e.to_string())));
    }
    if !alive() {
        return None;
    }

    // Untagged, sRGB, and Display P3 profiles keep pixels untouched; `Convert` profiles
    // (such as Linear RGB or Adobe RGB) convert to sRGB before linear-light downsampling so
    // the resampler never applies sRGB decoding to a non-sRGB transfer curve.
    let gamut = icc::apply_rgb(icc_profile.as_deref(), None, &mut rgb);
    if !alive() {
        return None;
    }

    if downscaling {
        let (sw, sh, rgba) = match mips::downsample_rgb_to_rgba_with_max_source_alive(
            dw,
            dh,
            &rgb,
            tw,
            th,
            source_side,
            alive,
        )? {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        drop(rgb);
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
        Some(Ok(StillRaster { width: ow, height: oh, rgba, gamut, intrinsic }))
    } else {
        let Some(rgba_len) = (dw as usize).checked_mul(dh as usize).and_then(|n| n.checked_mul(4)) else {
            return Some(Err(over_budget()));
        };
        let mut rgba = Vec::new();
        if rgba.try_reserve_exact(rgba_len).is_err() {
            return Some(Err(over_budget()));
        }
        let chunk_pixels = (dw as usize).saturating_mul(64).max(1);
        for (chunk_idx, chunk) in rgb.as_chunks::<3>().0.chunks(chunk_pixels).enumerate() {
            if chunk_idx > 0 && !alive() {
                return None;
            }
            for p in chunk {
                rgba.extend_from_slice(&[p[0], p[1], p[2], 255]);
            }
        }
        drop(rgb);
        if !alive() {
            return None;
        }
        let (ow, oh, rgba) = match orientation.apply_rgba(dw, dh, rgba) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        if !budget.fits(ow, oh, 4) {
            return Some(Err(over_budget()));
        }
        Some(Ok(StillRaster { width: ow, height: oh, rgba, gamut, intrinsic }))
    }
}

#[cfg(test)]
pub(crate) fn decode_jpeg(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: Option<u32>,
) -> Result<DecodedRgba, ImageError> {
    decode_jpeg_alive(bytes, budget, max_px.map(ResizeTarget::max_square), &|| true)
        .expect("always alive")
        .map(StillRaster::into_rgba)
}