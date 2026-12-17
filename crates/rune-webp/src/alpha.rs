//! `ALPH` chunk decoder (RFC 9649 Section 2.7.1.3).

use alloc::vec::Vec;

use crate::error::{DecodeLimits, WebpError, try_alloc_filled};
use crate::vp8l;

/// Decodes an `ALPH` chunk into a tightly packed `width * height` 8-bit alpha plane.
pub(crate) fn decode_alpha(
    chunk: &[u8],
    width: u32,
    height: u32,
    limits: DecodeLimits,
) -> Result<Vec<u8>, WebpError> {
    let &header = chunk.first().ok_or(WebpError::UnexpectedEof)?;
    let compression = header & 0x03;
    let filter = (header >> 2) & 0x03;
    let preprocessing = (header >> 4) & 0x03;
    if (header & 0xc0) != 0 || preprocessing > 1 {
        return Err(WebpError::InvalidAlpha);
    }

    let count = limits.check_image_bytes(width, height, 1)?;
    let payload = &chunk[1..];

    let mut alpha = match compression {
        0 => {
            if payload.len() < count {
                return Err(WebpError::UnexpectedEof);
            }
            let mut buf = try_alloc_filled(count, 0u8, limits.max_bytes)?;
            buf.copy_from_slice(&payload[..count]);
            buf
        }
        1 => {
            let argb = vp8l::decode_payload(payload, width, height, limits)?;
            let mut buf = try_alloc_filled(count, 0u8, limits.max_bytes)?;
            for (dst, &px) in buf.iter_mut().zip(argb.iter()) {
                // RFC 9649 Section 2.7.1.3: alpha samples are carried in the green channel.
                *dst = ((px >> 8) & 0xff) as u8;
            }
            buf
        }
        _ => return Err(WebpError::UnsupportedFormat),
    };

    unfilter(&mut alpha, width as usize, height as usize, filter)?;
    Ok(alpha)
}

fn unfilter(alpha: &mut [u8], w: usize, h: usize, filter: u8) -> Result<(), WebpError> {
    match filter {
        0 => {}
        1 => {
            // Horizontal: (0, 0) -> 0; (0, y) -> (0, y - 1); (x, y) -> (x - 1, y).
            for y in 0..h {
                let row = y * w;
                if y > 0 {
                    alpha[row] = alpha[row].wrapping_add(alpha[row - w]);
                }
                for x in 1..w {
                    alpha[row + x] = alpha[row + x].wrapping_add(alpha[row + x - 1]);
                }
            }
        }
        2 => {
            // Vertical: (0, 0) -> 0; (x, 0) -> (x - 1, 0); (x, y) -> (x, y - 1).
            for x in 1..w {
                alpha[x] = alpha[x].wrapping_add(alpha[x - 1]);
            }
            for y in 1..h {
                let row = y * w;
                for x in 0..w {
                    alpha[row + x] = alpha[row + x].wrapping_add(alpha[row - w + x]);
                }
            }
        }
        3 => {
            // Gradient: (0, 0) -> 0; edges use horizontal/vertical; interior clamps L + T - TL.
            for x in 1..w {
                alpha[x] = alpha[x].wrapping_add(alpha[x - 1]);
            }
            for y in 1..h {
                let row = y * w;
                alpha[row] = alpha[row].wrapping_add(alpha[row - w]);
                for x in 1..w {
                    let left = i32::from(alpha[row + x - 1]);
                    let top = i32::from(alpha[row - w + x]);
                    let top_left = i32::from(alpha[row - w + x - 1]);
                    let pred = (left + top - top_left).clamp(0, 255) as u8;
                    alpha[row + x] = alpha[row + x].wrapping_add(pred);
                }
            }
        }
        _ => return Err(WebpError::InvalidAlpha),
    }
    Ok(())
}

/// Writes an 8-bit alpha plane into the alpha channel of a packed `RGBA8` buffer.
#[inline]
pub(crate) fn apply_alpha_rgba8(rgba: &mut [u8], alpha: &[u8]) {
    for (px, &a) in rgba.chunks_exact_mut(4).zip(alpha.iter()) {
        px[3] = a;
    }
}