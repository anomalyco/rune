#![forbid(unsafe_code)]
//! Direct still GIF decoding via [`rune_codecs::gif`] with zero external codec dependencies.

use rune_codecs::gif::GifDecoder;
use rune_codecs::{CodecError, DecodeLimits};

use crate::{ImageError, ImageLimits, icc, mips};

use super::{DecodedRgba, over_budget};

/// Fixed scratch floor allowing `rune_codecs::gif`'s reusable 24 KiB LZW dictionary even when a
/// caller sets a tight frame-buffer `ImageLimits::max_alloc` (for example `1024` bytes for a tiny
/// GIF). Output canvas, frame buffer, and ICC profile sizes are still strictly bounded by
/// `max_alloc` below.
const GIF_LZW_SCRATCH_BYTES: u64 = 32 * 1024;

#[inline]
fn map_gif_err(err: CodecError) -> ImageError {
    match err {
        CodecError::DimensionsExceeded { .. }
        | CodecError::PixelsExceeded { .. }
        | CodecError::MemoryLimitExceeded { .. }
        | CodecError::OutOfMemory => over_budget(),
        other => ImageError(other.to_string()),
    }
}

/// Decodes a still (single-frame) GIF directly via [`GifDecoder`] into straight-alpha RGBA8,
/// compositing sub-rect frame offsets onto a transparent canvas and applying ICC + optional
/// downscaling.
pub(crate) fn decode_gif(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: Option<u32>,
) -> Result<DecodedRgba, ImageError> {
    let source_side = if max_px.is_some() { budget.max_source_side() } else { budget.max_side() };
    let source_pixels =
        if max_px.is_some() { budget.max_source_pixels() } else { budget.max_pixels() };
    let source_alloc = if max_px.is_some() { budget.max_source_alloc() } else { budget.max_alloc() };

    if source_alloc == 0 {
        return Err(over_budget());
    }
    let max_bytes = usize::try_from(source_alloc.max(GIF_LZW_SCRATCH_BYTES)).unwrap_or(usize::MAX);
    let limits = DecodeLimits::new(source_side, source_side, source_pixels, max_bytes);
    let mut decoder = GifDecoder::new(bytes, limits).map_err(map_gif_err)?;

    let dw = u32::from(decoder.width());
    let dh = u32::from(decoder.height());
    let (tw, th) = max_px.map_or((dw, dh), |m| mips::scaled_dimensions(dw, dh, m));
    if max_px.is_some() {
        if !budget.source_fits_alloc(dw, dh, 4) || !budget.fits(tw, th, 4) {
            return Err(over_budget());
        }
    } else if !budget.fits(dw, dh, 4) {
        return Err(over_budget());
    }

    let icc_profile = decoder.icc_profile().map(<[u8]>::to_vec);
    if icc_profile.as_ref().is_some_and(|p| (p.len() as u64) > source_alloc) {
        return Err(over_budget());
    }
    let frame = decoder
        .next_frame()
        .map_err(map_gif_err)?
        .ok_or_else(|| ImageError("GIF contains no frames".into()))?;

    let (fw, fh) = (u32::from(frame.info.width), u32::from(frame.info.height));
    let (left, top) = (u32::from(frame.info.left), u32::from(frame.info.top));
    let mut rgba = if (left, top) == (0, 0) && (fw, fh) == (dw, dh) {
        frame.pixels
    } else {
        let out_len = (dw as usize)
            .checked_mul(dh as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(over_budget)?;
        let mut canvas = Vec::new();
        canvas.try_reserve_exact(out_len).map_err(|_| over_budget())?;
        canvas.resize(out_len, 0);
        let wu = dw as usize;
        let hu = dh as usize;
        let fwu = fw as usize;
        let fhu = fh as usize;
        let lu = left as usize;
        let tu = top as usize;
        let src = frame.pixels.as_slice();
        for y in 0..fhu {
            let dy = tu + y;
            if dy >= hu {
                break;
            }
            for x in 0..fwu {
                let dx = lu + x;
                if dx >= wu {
                    break;
                }
                let si = (y * fwu + x) * 4;
                let di = (dy * wu + dx) * 4;
                if si + 4 <= src.len() {
                    canvas[di..di + 4].copy_from_slice(&src[si..si + 4]);
                }
            }
        }
        canvas
    };

    let gamut = icc::apply_rgba(icc_profile.as_deref(), None, &mut rgba);
    if (tw, th) != (dw, dh) {
        let (sw, sh, rgba) =
            mips::downsample_rgba_to_with_max_source(dw, dh, rgba, tw, th, source_side)?;
        if !budget.fits(sw, sh, 4) {
            return Err(over_budget());
        }
        Ok((sw, sh, rgba, gamut))
    } else {
        Ok((dw, dh, rgba, gamut))
    }
}
