#![forbid(unsafe_code)]
//! Direct JPEG decoding via first-party `rune-jpeg` (zero external JPEG dependencies), preserving
//! EXIF orientation, APP2 ICC profile extraction, bounded allocation, mid-decode cancellation
//! polling, and direct RGB8 downsampling (or direct RGBA8 decode when unscaled).

use rune_jpeg::{DecodeLimits, Encoding, JpegError};

use crate::mips::ResizeTarget;
use crate::{ImageError, ImageLimits, icc, mips};

use super::orient::Orientation;
#[cfg(test)]
use super::DecodedRgba;
use super::over_budget;
use super::raster::{StillRaster, oriented_intrinsic, swaps_axes};

/// Fixed scratch floor allowing `rune-jpeg`'s subsampled MCU rolling strip buffers and small
/// embedded metadata blobs even when a caller sets a tight pixel-buffer `ImageLimits::max_alloc`.
/// Output RGB8/RGBA8 buffer allocations stay strictly bounded by `source_alloc` below.
const JPEG_SCRATCH_FLOOR_BYTES: u64 = 64 * 1024;

#[inline]
fn map_jpeg_err(err: JpegError) -> ImageError {
    match err {
        JpegError::DimensionsExceeded { .. }
        | JpegError::PixelsExceeded { .. }
        | JpegError::MemoryLimitExceeded { .. }
        | JpegError::OutOfMemory => over_budget(),
        other => ImageError(other.to_string()),
    }
}

/// Decodes a JPEG stream directly via `rune-jpeg` with bounded dimensions/allocation, APP2 ICC
/// colour management, EXIF orientation, mid-decode `alive` polling, direct RGB8->RGBA8 downscaling
/// when `resize` shrinks the image, and direct RGBA8 output when unscaled.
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
    let source_pixels =
        if resize.is_some() { budget.max_source_pixels() } else { budget.max_pixels() };
    let source_alloc = if resize.is_some() { budget.max_source_alloc() } else { budget.max_alloc() };
    if source_alloc == 0 {
        return Some(Err(over_budget()));
    }

    let max_bytes =
        usize::try_from(source_alloc.max(JPEG_SCRATCH_FLOOR_BYTES)).unwrap_or(usize::MAX);
    let limits = DecodeLimits::new(source_side, source_side, source_pixels, max_bytes);
    let info = match rune_jpeg::decode_info(bytes, limits) {
        Ok(info) => info,
        Err(e) => return Some(Err(map_jpeg_err(e))),
    };

    let (dw, dh) = (info.width, info.height);
    let rgb8_len = info.rgb8_byte_len();
    let rgba8_len = info.rgba8_byte_len();
    let coeff_scratch_bytes = if info.encoding == Encoding::Progressive {
        let comps = info.components();
        let max_h = comps.iter().map(|c| u64::from(c.h_samp)).max().unwrap_or(1).max(1);
        let max_v = comps.iter().map(|c| u64::from(c.v_samp)).max().unwrap_or(1).max(1);
        let mcus_x = u64::from(dw).div_ceil(max_h * 8);
        let mcus_y = u64::from(dh).div_ceil(max_v * 8);
        let mut total = 0u64;
        for c in comps {
            let pbx = mcus_x.saturating_mul(u64::from(c.h_samp));
            let pby = mcus_y.saturating_mul(u64::from(c.v_samp));
            total = total.saturating_add(pbx.saturating_mul(pby).saturating_mul(64 * 2));
        }
        total.min(source_alloc.saturating_mul(3))
    } else {
        0
    };
    let orientation = info
        .exif
        .as_deref()
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms);
    let icc_profile = info.icc_profile;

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

    if !alive() {
        return None;
    }

    let decode_max_bytes = usize::try_from(
        source_alloc.max(coeff_scratch_bytes).max(JPEG_SCRATCH_FLOOR_BYTES),
    )
    .unwrap_or(usize::MAX);
    let decode_limits = DecodeLimits::new(source_side, source_side, source_pixels, decode_max_bytes);

    if downscaling {
        let Some(out_size) = rgb8_len else {
            return Some(Err(over_budget()));
        };
        if (out_size as u64) > source_alloc {
            return Some(Err(over_budget()));
        }
        let mut rgb = Vec::new();
        if rgb.try_reserve_exact(out_size).is_err() {
            return Some(Err(over_budget()));
        }
        rgb.resize(out_size, 0);
        if let Err(e) = rune_jpeg::decode_rgb8_into(bytes, decode_limits, &mut rgb) {
            return Some(Err(map_jpeg_err(e)));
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
        let Some(rgba_len) = rgba8_len else {
            return Some(Err(over_budget()));
        };
        if (rgba_len as u64) > source_alloc {
            return Some(Err(over_budget()));
        }
        let mut rgba = Vec::new();
        if rgba.try_reserve_exact(rgba_len).is_err() {
            return Some(Err(over_budget()));
        }
        rgba.resize(rgba_len, 0);
        if let Err(e) = rune_jpeg::decode_rgba8_into(bytes, decode_limits, &mut rgba) {
            return Some(Err(map_jpeg_err(e)));
        }
        if !alive() {
            return None;
        }
        let gamut = icc::apply_rgba(icc_profile.as_deref(), None, &mut rgba);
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
