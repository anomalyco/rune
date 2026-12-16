//! Direct single-threaded OpenEXR decoder built on the pure-Rust `exr` crate (zero `image` crate
//! middleware and zero `rayon` thread pool).
#![forbid(unsafe_code)]

use std::io::Cursor;

use exr::prelude::*;

use super::{invalid, over_budget};
use crate::mips::ResizeTarget;
use crate::{ImageError, ImageLimits};

/// Decoded linear float OpenEXR image ready for sRGB conversion or row-streamed downsampling.
pub(crate) struct DecodedExr {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) has_alpha: bool,
    /// Interleaved linear `f32` samples (`width * height * (4 if has_alpha else 3)`).
    pub(crate) samples: Vec<f32>,
}

/// Decodes the first non-deep RGB(A) layer of an OpenEXR file into linear `f32` samples,
/// enforcing `limits` before any pixel buffer allocation.
pub(crate) fn decode_f32(
    bytes: &[u8],
    limits: ImageLimits,
    resize: Option<ResizeTarget>,
) -> std::result::Result<DecodedExr, ImageError> {
    let exr_budget = if resize.is_some() { limits.for_source_decode() } else { limits };
    super::dimensions_with_limits(bytes, exr_budget)?;

    let exr_reader = exr::block::read(Cursor::new(bytes), false)
        .map_err(|e| invalid(&e.to_string()))?;

    let header_index = exr_reader
        .headers()
        .iter()
        .position(|header| {
            let has_rgb = ["R", "G", "B"].iter().all(|&ch| {
                header.channels.find_index_of_channel(&Text::from(ch)).is_some()
            });
            !header.deep && has_rgb
        })
        .ok_or_else(|| invalid("image does not contain non-deep RGB channels"))?;

    let header = &exr_reader.headers()[header_index];
    let has_alpha = header.channels.find_index_of_channel(&Text::from("A")).is_some();
    let channel_count = if has_alpha { 4usize } else { 3usize };
    let bpp = (channel_count * 4) as u64;

    let display_window = header.shared_attributes.display_window;
    let w = u32::try_from(display_window.size.width()).map_err(|_| over_budget())?;
    let h = u32::try_from(display_window.size.height()).map_err(|_| over_budget())?;
    if w == 0 || h == 0 {
        return Err(invalid("empty displayWindow"));
    }

    let source_alloc = if resize.is_some() { limits.max_source_alloc() } else { limits.max_alloc() };
    let total_bytes = u64::from(w)
        .checked_mul(u64::from(h))
        .and_then(|px| px.checked_mul(bpp))
        .ok_or_else(over_budget)?;

    if let Some(target) = resize {
        if !limits.source_fits_dimensions(w, h) {
            return Err(over_budget());
        }
        let (tw, th) = target.dimensions(w, h);
        if !limits.fits(tw, th, 4) || !limits.source_fits_alloc(w, h, 4) || total_bytes > source_alloc {
            return Err(over_budget());
        }
    } else if !limits.fits(w, h, 4) || total_bytes > source_alloc {
        return Err(over_budget());
    }

    // Also bound the layer's dataWindow against the source decode budget before reading chunks.
    let data_w = u32::try_from(header.layer_size.width()).map_err(|_| over_budget())?;
    let data_h = u32::try_from(header.layer_size.height()).map_err(|_| over_budget())?;
    if !exr_budget.fits(data_w, data_h, bpp) {
        return Err(over_budget());
    }

    let float_count = (w as usize)
        .checked_mul(h as usize)
        .and_then(|px| px.checked_mul(channel_count))
        .ok_or_else(over_budget)?;
    let mut prealloc = Vec::new();
    prealloc.try_reserve_exact(float_count).map_err(|_| over_budget())?;
    prealloc.resize(float_count, 0.0f32);
    let slot = std::sync::Mutex::new(Some(prealloc));

    let data_window_offset = header.own_attributes.layer_position - display_window.position;
    let disp_w = display_window.size.width() as i32;
    let disp_h = display_window.size.height() as i32;

    let image = read()
        .no_deep_data()
        .largest_resolution_level()
        .rgba_channels(
            move |_size, _channels| {
                slot.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                    .unwrap_or_else(|| vec![0.0f32; float_count])
            },
            move |buffer: &mut Vec<f32>, pos, (r, g, b, a): (f32, f32, f32, f32)| {
                let dp = pos.to_i32() + data_window_offset;
                if dp.x() >= 0 && dp.y() >= 0 && dp.x() < disp_w && dp.y() < disp_h {
                    let idx = (dp.y() as usize * display_window.size.width() + dp.x() as usize)
                        * channel_count;
                    if let Some(dst) = buffer.get_mut(idx..idx + channel_count) {
                        dst.copy_from_slice(&[r, g, b, a][..channel_count]);
                    }
                }
            },
        )
        .first_valid_layer()
        .all_attributes()
        .from_chunks(exr_reader)
        .map_err(|e| invalid(&e.to_string()))?;

    Ok(DecodedExr {
        width: w,
        height: h,
        has_alpha,
        samples: image.layer_data.channel_data.pixels,
    })
}