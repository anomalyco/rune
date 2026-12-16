//! Direct single-threaded OpenEXR decoder built on first-party `rune-exr` (pure Rust, zero
//! external dependencies, zero thread pool).
#![forbid(unsafe_code)]

use rune_exr::{
    Compression, DEFAULT_MAX_CHANNELS, DEFAULT_MAX_HEADER_BYTES, ExrError, ExrLimits,
    PIZ_TABLE_BYTES,
};

use super::{invalid, over_budget};
use crate::mips::ResizeTarget;
use crate::{ImageError, ImageLimits};

/// Fixed scratch floor allowing `rune-exr`'s channel metadata and small scanline chunks even when
/// a caller sets a tight pixel-buffer `ImageLimits::max_alloc`. `displayWindow` and `dataWindow`
/// float buffers remain strictly bounded by `source_alloc` below.
const EXR_HEADER_SCRATCH_BYTES: u64 = 64 * 1024;

#[inline]
fn map_exr_err(err: ExrError) -> ImageError {
    match err {
        ExrError::DimensionsExceeded { .. }
        | ExrError::PixelsExceeded { .. }
        | ExrError::MemoryLimitExceeded { .. }
        | ExrError::OutOfMemory => over_budget(),
        other => invalid(&other.to_string()),
    }
}

/// Decoded linear float OpenEXR image ready for sRGB conversion or row-streamed downsampling.
pub(crate) struct DecodedExr {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) has_alpha: bool,
    /// Interleaved linear `f32` samples (`width * height * (4 if has_alpha else 3)`).
    pub(crate) samples: Vec<f32>,
}

/// Decodes an OpenEXR image (single-part scanline, single-part `ONE_LEVEL` tiled, or the first
/// non-deep RGB part of a multipart flat file) containing `R`, `G`, and `B` channels into linear
/// `f32` samples placed in `displayWindow`, enforcing `limits` before any pixel buffer allocation.
pub(crate) fn decode_f32(
    bytes: &[u8],
    limits: ImageLimits,
    resize: Option<ResizeTarget>,
) -> Result<DecodedExr, ImageError> {
    let exr_budget = if resize.is_some() { limits.for_source_decode() } else { limits };
    super::dimensions_with_limits(bytes, exr_budget)?;

    let source_side = if resize.is_some() { limits.max_source_side() } else { limits.max_side() };
    let source_pixels =
        if resize.is_some() { limits.max_source_pixels() } else { limits.max_pixels() };
    let source_alloc = if resize.is_some() { limits.max_source_alloc() } else { limits.max_alloc() };
    if source_alloc == 0 {
        return Err(over_budget());
    }

    let info_max_bytes =
        usize::try_from(source_alloc.max(EXR_HEADER_SCRATCH_BYTES)).unwrap_or(usize::MAX);
    let info_limits = ExrLimits::new(
        source_side,
        source_side,
        source_pixels,
        info_max_bytes,
        DEFAULT_MAX_CHANNELS,
        DEFAULT_MAX_HEADER_BYTES,
    );
    let info = rune_exr::decode_info(bytes, info_limits).map_err(map_exr_err)?;
    if !info.has_rgb() {
        return Err(invalid("image does not contain non-deep RGB channels"));
    }

    let has_alpha = info.has_alpha();
    let bpp = if has_alpha { 16u64 } else { 12u64 };
    let w = info.display_width();
    let h = info.display_height();
    if w == 0 || h == 0 {
        return Err(invalid("empty displayWindow"));
    }

    let total_bytes = u64::from(w)
        .checked_mul(u64::from(h))
        .and_then(|px| px.checked_mul(bpp))
        .ok_or_else(over_budget)?;

    if let Some(target) = resize {
        if !limits.source_fits_dimensions(w, h) {
            return Err(over_budget());
        }
        let (tw, th) = target.dimensions(w, h);
        if !limits.fits(tw, th, 4)
            || !limits.source_fits_alloc(w, h, 4)
            || total_bytes > source_alloc
        {
            return Err(over_budget());
        }
    } else if !limits.fits(w, h, 4) || total_bytes > source_alloc {
        return Err(over_budget());
    }

    let data_w = info.width();
    let data_h = info.height();
    if !exr_budget.fits(data_w, data_h, bpp) {
        return Err(over_budget());
    }

    let decode_max_u64 = if info.compression == Compression::Piz {
        source_alloc.saturating_add(PIZ_TABLE_BYTES as u64)
    } else {
        source_alloc
    };
    let decode_max_bytes =
        usize::try_from(decode_max_u64.max(EXR_HEADER_SCRATCH_BYTES)).unwrap_or(usize::MAX);
    let decode_limits = ExrLimits::new(
        source_side,
        source_side,
        source_pixels,
        decode_max_bytes,
        DEFAULT_MAX_CHANNELS,
        DEFAULT_MAX_HEADER_BYTES,
    );
    let decoded = rune_exr::decode_display_f32(bytes, decode_limits).map_err(map_exr_err)?;
    Ok(DecodedExr {
        width: decoded.width,
        height: decoded.height,
        has_alpha: decoded.has_alpha,
        samples: decoded.pixels,
    })
}
