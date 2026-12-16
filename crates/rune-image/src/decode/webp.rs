#![forbid(unsafe_code)]
//! Direct still WebP decoding via first-party `rune-webp` (zero external WebP dependencies).

use rune_webp::{AlphaMode, AnimDecoder, DecodeLimits, WebpError};

use crate::mips::ResizeTarget;
use crate::{ImageError, ImageLimits, icc, mips};

use super::orient::Orientation;
#[cfg(test)]
use super::DecodedRgba;
use super::over_budget;
use super::raster::{StillRaster, oriented_intrinsic, swaps_axes};

/// Fixed scratch headroom allowing `rune-webp`'s VP8L prefix-code lookup tables, optional color
/// cache, and transform planes even when a caller sets a tight pixel-buffer `max_alloc`. Output
/// RGB8/RGBA8 buffers remain strictly bounded by `source_alloc` below.
const WEBP_DECODE_SCRATCH_BYTES: u64 = 64 * 1024;

#[inline]
fn map_webp_err(err: WebpError) -> ImageError {
    match err {
        WebpError::DimensionsExceeded { .. }
        | WebpError::PixelsExceeded { .. }
        | WebpError::MemoryLimitExceeded { .. }
        | WebpError::OutOfMemory => over_budget(),
        other => ImageError(other.to_string()),
    }
}

/// Decodes a still WebP image (or frame 0 of an animated WebP) directly via `rune-webp`, applying
/// optional downscaling, ICC colour management, EXIF orientation, and mid-decode `alive` polling.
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
    let source_pixels =
        if resize.is_some() { budget.max_source_pixels() } else { budget.max_pixels() };
    let source_alloc = if resize.is_some() { budget.max_source_alloc() } else { budget.max_alloc() };
    if source_alloc == 0 {
        return Some(Err(over_budget()));
    }

    let max_bytes = usize::try_from(
        source_alloc
            .saturating_add(source_alloc / 2)
            .saturating_add(WEBP_DECODE_SCRATCH_BYTES),
    )
    .unwrap_or(usize::MAX);
    let limits = DecodeLimits::new(source_side, source_side, source_pixels, max_bytes);
    let info = match rune_webp::decode_info(bytes, limits) {
        Ok(info) => info,
        Err(e) => return Some(Err(map_webp_err(e))),
    };

    let (dw, dh) = info.dimensions();
    let has_alpha = info.has_alpha;
    let is_animated = info.is_animated;
    let rgb8_len = info.rgb8_byte_len();
    let rgba8_len = info.rgba8_byte_len();
    let mut orientation = info
        .exif
        .as_deref()
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms);
    let icc_profile = info.icc_profile;
    if orientation == Orientation::NoTransforms {
        orientation = crate::scaled::webp_exif_orientation(bytes);
    }

    let sensor_resize = resize.map(|r| r.for_sensor_orientation(swaps_axes(orientation)));
    let (tw, th) = sensor_resize.map_or((dw, dh), |r| r.dimensions(dw, dh));
    let intrinsic = oriented_intrinsic(dw, dh, orientation, resize);
    let downscaling = (tw, th) != (dw, dh);
    let is_rgb8_downscale = !has_alpha && !is_animated && downscaling;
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

    let Some(raw_size) = (if is_rgb8_downscale { rgb8_len } else { rgba8_len }) else {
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
    let decode_res: Result<(), WebpError> = if is_rgb8_downscale {
        rune_webp::decode_rgb8_into(bytes, &mut raw, limits).map(|_| ())
    } else if is_animated {
        // Composite frame 0 onto transparent black rather than the embedded `ANIM` background
        // color, matching `WebPFrames` and browser behaviour for still/scaled loads.
        AnimDecoder::new(bytes, limits).and_then(|mut anim| {
            anim.set_background_color([0, 0, 0, 0]);
            anim.read_frame_into(&mut raw, AlphaMode::Straight).and_then(|dur| {
                if dur.is_some() { Ok(()) } else { Err(WebpError::MissingData) }
            })
        })
    } else {
        rune_webp::decode_rgba8_into(bytes, &mut raw, limits).map(|_| ())
    };
    if let Err(e) = decode_res {
        return Some(Err(map_webp_err(e)));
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

    let mut rgba = raw;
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
