#![forbid(unsafe_code)]
//! Direct still GIF decoding via the `gif` crate without pulling `dep:image`.

use std::io::Cursor;

use crate::{ImageError, ImageLimits, icc, mips};

use super::{DecodedRgba, over_budget};

/// Decodes a still (single-frame) GIF directly via `gif::DecodeOptions` into straight-alpha
/// RGBA8, compositing sub-rect frame offsets onto a transparent canvas and applying ICC +
/// optional downscaling.
pub(crate) fn decode_gif(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: Option<u32>,
) -> Result<DecodedRgba, ImageError> {
    let source_side = if max_px.is_some() { budget.max_source_side() } else { budget.max_side() };
    let source_alloc = if max_px.is_some() { budget.max_source_alloc() } else { budget.max_alloc() };

    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::RGBA);
    if let Some(limit) = std::num::NonZeroU64::new(source_alloc) {
        opts.set_memory_limit(gif::MemoryLimit::Bytes(limit));
    } else {
        return Err(over_budget());
    }
    let mut decoder = opts
        .read_info(Cursor::new(bytes))
        .map_err(|e| ImageError(e.to_string()))?;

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
    let frame = decoder
        .read_next_frame()
        .map_err(|e| ImageError(e.to_string()))?
        .ok_or_else(|| ImageError("GIF contains no frames".into()))?;

    let (fw, fh) = (u32::from(frame.width), u32::from(frame.height));
    let (left, top) = (u32::from(frame.left), u32::from(frame.top));
    let mut rgba = if (left, top) == (0, 0) && (fw, fh) == (dw, dh) {
        frame.buffer.to_vec()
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
        let src = frame.buffer.as_ref();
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