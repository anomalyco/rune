#![forbid(unsafe_code)]
//! Direct still WebP decoding via `image-webp` without pulling `dep:image`.

use std::io::Cursor;

use crate::mips::ResizeTarget;
use crate::{ImageError, ImageLimits, icc, mips};

use super::orient::Orientation;
#[cfg(test)]
use super::DecodedRgba;
use super::over_budget;
use super::raster::{StillRaster, oriented_intrinsic, swaps_axes};

/// Decodes a still WebP image directly via `image_webp::WebPDecoder`, applying optional
/// downscaling (deferring ICC conversion onto the downscaled buffer), EXIF orientation, and
/// mid-decode `alive` polling.
pub(crate) fn decode_webp_alive(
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

    let mut decoder = match image_webp::WebPDecoder::new(Cursor::new(bytes)) {
        Ok(d) => d,
        Err(e) => return Some(Err(ImageError(e.to_string()))),
    };
    decoder.set_memory_limit(usize::try_from(source_alloc).unwrap_or(usize::MAX));

    let (dw, dh) = decoder.dimensions();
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

    let sensor_resize = resize.map(|r| r.for_sensor_orientation(swaps_axes(orientation)));
    let (tw, th) = sensor_resize.map_or((dw, dh), |r| r.dimensions(dw, dh));
    let intrinsic = oriented_intrinsic(dw, dh, orientation, resize);
    let has_alpha = decoder.has_alpha();
    let downscaling = (tw, th) != (dw, dh);
    let is_rgb8_downscale = !has_alpha && downscaling;
    let check_bpp = if is_rgb8_downscale { 3 } else { 4 };

    if resize.is_some() {
        if !budget.source_fits_dimensions(dw, dh)
            || !budget.fits(tw, th, 4)
            || !budget.source_fits_alloc(dw, dh, check_bpp)
        {
            return Some(Err(over_budget()));
        }
    } else if !budget.fits(dw, dh, 4) {
        return Some(Err(over_budget()));
    }

    let Some(raw_size) = decoder.output_buffer_size() else {
        return Some(Err(over_budget()));
    };
    if (raw_size as u64) > source_alloc {
        return Some(Err(over_budget()));
    }
    if !alive() {
        return None;
    }

    let mut raw = Vec::new();
    if raw.try_reserve_exact(raw_size).is_err() {
        return Some(Err(over_budget()));
    }
    raw.resize(raw_size, 0);
    if let Err(e) = decoder.read_image(&mut raw) {
        return Some(Err(ImageError(e.to_string())));
    }
    if !alive() {
        return None;
    }

    if is_rgb8_downscale {
        // Keep Display P3 / sRGB untouched; convert non-sRGB ICC profiles before linear-light
        // downsampling so non-sRGB transfer curves never run through SRGB.decode_u16.
        let gamut = icc::apply_rgb(icc_profile.as_deref(), None, &mut raw);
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

    let mut rgba = if has_alpha {
        raw
    } else {
        let Some(out_len) = (dw as usize).checked_mul(dh as usize).and_then(|n| n.checked_mul(4)) else {
            return Some(Err(over_budget()));
        };
        let mut out = Vec::new();
        if out.try_reserve_exact(out_len).is_err() {
            return Some(Err(over_budget()));
        }
        let chunk_pixels = (dw as usize).saturating_mul(64).max(1);
        for (chunk_idx, chunk) in raw.as_chunks::<3>().0.chunks(chunk_pixels).enumerate() {
            if chunk_idx > 0 && !alive() {
                return None;
            }
            for p in chunk {
                out.extend_from_slice(&[p[0], p[1], p[2], 255]);
            }
        }
        out
    };
    if !alive() {
        return None;
    }

    let gamut = icc::apply_rgba(icc_profile.as_deref(), None, &mut rgba);
    if !alive() {
        return None;
    }
    if downscaling {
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
        let (ow, oh, rgba) = match orientation.apply_rgba(sw, sh, rgba) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        if !budget.fits(ow, oh, 4) {
            return Some(Err(over_budget()));
        }
        Some(Ok(StillRaster { width: ow, height: oh, rgba, gamut, intrinsic }))
    } else {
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
#[allow(dead_code)]
pub(crate) fn decode_webp(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: Option<u32>,
) -> Result<DecodedRgba, ImageError> {
    decode_webp_alive(bytes, budget, max_px.map(ResizeTarget::max_square), &|| true)
        .expect("always alive")
        .map(StillRaster::into_rgba)
}