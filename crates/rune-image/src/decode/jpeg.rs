#![forbid(unsafe_code)]
//! Direct JPEG decoding via first-party `rune-jpeg` (zero external JPEG dependencies), preserving
//! EXIF orientation, APP2 ICC profile extraction, bounded allocation, mid-decode cancellation
//! polling, row-streamed RGB8 downsampling (when shrinking), and unzeroed RGBA8 decode (at 1:1).

use rune_jpeg::{DecodeLimits, DecodeOptions, Encoding, IdctScale, JpegError};

use crate::mips::ResizeTarget;
use crate::scaled::RowDownsampler;
use crate::{ColorGamut, ImageError, ImageLimits, icc};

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

enum RowAbort {
    Cancelled,
    Error(ImageError),
}

/// Decodes a JPEG stream directly via `rune-jpeg` with bounded dimensions/allocation, APP2 ICC
/// colour management, EXIF orientation, mid-decode `alive` polling, row-streamed RGB8->RGBA8
/// downscaling when `resize` shrinks the image, and unzeroed RGBA8 output when unscaled.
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
    let sensor_resize = resize.map(|r| r.for_sensor_orientation(swaps_axes(orientation)));
    let (tw, th) = sensor_resize.map_or((dw, dh), |r| r.dimensions(dw, dh));
    let downscaling = (tw, th) != (dw, dh);
    let idct_scale = if downscaling {
        info.effective_scale(IdctScale::for_target(dw, dh, tw, th))
    } else {
        IdctScale::Full
    };
    let icc_profile = info.icc_profile;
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
        let (src_w, src_h) = idct_scale.dimensions(dw, dh);
        let Some(row_bytes) = (src_w as usize).checked_mul(3) else {
            return Some(Err(over_budget()));
        };
        // Classify ICC before streaming: untagged, sRGB, and Display P3 profiles keep pixels
        // untouched; `Convert` profiles (such as Linear RGB or Adobe RGB) convert to sRGB per row
        // before linear-light downsampling so the resampler never applies sRGB decoding to a
        // non-sRGB transfer curve.
        let (gamut, rgb_icc) = match icc::classify_rgb(icc_profile.as_deref(), None) {
            icc::RgbColorAction::Keep(gamut) => (gamut, None),
            icc::RgbColorAction::Convert(t) => (ColorGamut::Srgb, Some(t)),
        };
        let mut row_buf = Vec::new();
        if rgb_icc.is_some() {
            if row_buf.try_reserve_exact(row_bytes).is_err() {
                return Some(Err(over_budget()));
            }
            row_buf.resize(row_bytes, 0);
        }
        // When reduced IDCT already lands on the exact target dimensions, expand RGB8->RGBA8
        // directly without an sRGB->linear->sRGB resampling round-trip. Otherwise stream into
        // `RowDownsampler` (matching PNG/EXR; 24-bit separable weights stay overflow-free and
        // within ±1 LSB of `downsample_rgb_to_rgba`).
        let mut direct_rgba = Vec::new();
        let mut downsampler = if (src_w, src_h) == (tw, th) {
            let Some(dst_bytes) = (tw as usize).checked_mul(th as usize).and_then(|n| n.checked_mul(4)) else {
                return Some(Err(over_budget()));
            };
            if direct_rgba.try_reserve_exact(dst_bytes).is_err() {
                return Some(Err(over_budget()));
            }
            None
        } else {
            match RowDownsampler::new(src_w, src_h, tw, th, true) {
                Ok(d) => Some(d),
                Err(e) => return Some(Err(e)),
            }
        };
        let mut abort = None;
        let mut row_idx = 0u32;
        let decode_opts = DecodeOptions::new(decode_limits);
        let decode_res = rune_jpeg::decode_rgb8_rows_scaled(bytes, decode_opts, idct_scale, |row| {
            if row_idx % 64 == 0 && !alive() {
                abort = Some(RowAbort::Cancelled);
                return Err(JpegError::UnexpectedEof);
            }
            row_idx += 1;
            let src_row = if let Some(t) = &rgb_icc {
                row_buf.copy_from_slice(row);
                t.apply_rgb(&mut row_buf);
                row_buf.as_slice()
            } else {
                row
            };
            if let Some(ds) = &mut downsampler {
                if let Err(e) = ds.push_rgb_row(src_row) {
                    abort = Some(RowAbort::Error(e));
                    return Err(JpegError::UnexpectedEof);
                }
            } else {
                for px in src_row.as_chunks::<3>().0 {
                    direct_rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
            }
            Ok(())
        });
        match abort {
            Some(RowAbort::Cancelled) => return None,
            Some(RowAbort::Error(e)) => return Some(Err(e)),
            None => {}
        }
        if let Err(e) = decode_res {
            return Some(Err(map_jpeg_err(e)));
        }
        if !alive() {
            return None;
        }
        let (sw, sh, rgba) = match downsampler {
            Some(ds) => match ds.finish() {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            },
            None => (tw, th, direct_rgba),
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
        let Some(rgba_len) = rgba8_len else {
            return Some(Err(over_budget()));
        };
        if (rgba_len as u64) > source_alloc {
            return Some(Err(over_budget()));
        }
        let mut rgba = match rune_jpeg::decode_rgba8_pixels(bytes, decode_limits) {
            Ok(v) => v,
            Err(e) => return Some(Err(map_jpeg_err(e))),
        };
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
