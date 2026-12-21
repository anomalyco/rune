//! `ALPH` chunk decoder (RFC 9649 Section 2.7.1.3).

use crate::error::{DecodeLimits, WebpError};
use crate::vp8l;

/// Validated `ALPH` chunk header and payload slice (after the 1-byte header).
pub(crate) enum ParsedAlpha<'a> {
    /// Uncompressed alpha plane (`compression == 0`), sliced to exact `width * height` bytes.
    Raw { filter: u8, payload: &'a [u8] },
    /// Headerless `VP8L`-compressed alpha plane (`compression == 1`), alpha carried in green.
    Lossless { filter: u8, payload: &'a [u8] },
}

/// Validates an `ALPH` chunk header, dimensions/budget, and raw payload length before allocation.
pub(crate) fn parse_alpha<'a>(
    chunk: &'a [u8],
    width: u32,
    height: u32,
    limits: DecodeLimits,
) -> Result<ParsedAlpha<'a>, WebpError> {
    let &header = chunk.first().ok_or(WebpError::UnexpectedEof)?;
    let compression = header & 0x03;
    let filter = (header >> 2) & 0x03;
    let preprocessing = (header >> 4) & 0x03;
    if (header & 0xc0) != 0 || preprocessing > 1 {
        return Err(WebpError::InvalidAlpha);
    }

    let count = limits.check_image_bytes(width, height, 1)?;
    let payload = &chunk[1..];
    match compression {
        0 => {
            if payload.len() < count {
                return Err(WebpError::UnexpectedEof);
            }
            Ok(ParsedAlpha::Raw { filter, payload: &payload[..count] })
        }
        1 => Ok(ParsedAlpha::Lossless { filter, payload }),
        _ => Err(WebpError::UnsupportedFormat),
    }
}

/// Decodes an `ALPH` chunk directly into the alpha lane (`dst[i * 4 + 3]`) of a packed `RGBA8`
/// buffer of length `width * height * 4` without allocating a separate alpha plane.
///
/// For `compression == 1` (lossless `VP8L`), RGB lanes `0..=2` are used as decode scratch and
/// must be written afterward with alpha preservation enabled.
pub(crate) fn decode_alpha_into_rgba8(
    chunk: &[u8],
    width: u32,
    height: u32,
    limits: DecodeLimits,
    dst: &mut [u8],
) -> Result<(), WebpError> {
    let parsed = parse_alpha(chunk, width, height, limits)?;
    let expected = limits.check_image_bytes(width, height, 4)?;
    if dst.len() != expected {
        return Err(WebpError::InvalidBufferLength { expected, actual: dst.len() });
    }
    let w = width as usize;
    let h = height as usize;
    match parsed {
        ParsedAlpha::Raw { filter, payload } => apply_raw_alpha_rgba8(dst, w, h, filter, payload),
        ParsedAlpha::Lossless { filter, payload } => {
            vp8l::decode_payload_rgba_into(payload, width, height, limits, dst)?;
            extract_and_unfilter_rgba8(dst, w, h, filter)
        }
    }
}

/// Copies a raw `ALPH` payload (`w * h` bytes) into `dst[i * 4 + 3]` and runs `filter` in place.
pub(crate) fn apply_raw_alpha_rgba8(
    dst: &mut [u8],
    w: usize,
    h: usize,
    filter: u8,
    payload: &[u8],
) -> Result<(), WebpError> {
    for (px, &a) in dst.chunks_exact_mut(4).zip(payload.iter()) {
        px[3] = a;
    }
    unfilter_rgba8_alpha(dst, w, h, filter)
}

/// Moves the `VP8L`-decoded green channel (`dst[i * 4 + 1]`) into `dst[i * 4 + 3]` and runs
/// `filter` in place.
pub(crate) fn extract_and_unfilter_rgba8(
    dst: &mut [u8],
    w: usize,
    h: usize,
    filter: u8,
) -> Result<(), WebpError> {
    for px in dst.chunks_exact_mut(4) {
        // RFC 9649 Section 2.7.1.3: alpha samples are carried in the green channel.
        px[3] = px[1];
    }
    unfilter_rgba8_alpha(dst, w, h, filter)
}

fn unfilter_rgba8_alpha(
    rgba: &mut [u8],
    w: usize,
    h: usize,
    filter: u8,
) -> Result<(), WebpError> {
    if filter > 3 {
        return Err(WebpError::InvalidAlpha);
    }
    if w == 0 || h == 0 || filter == 0 {
        return Ok(());
    }
    let pixels = rgba.as_chunks_mut::<4>().0;
    match filter {
        1 => {
            // Horizontal: (0, 0) -> 0; (0, y) -> (0, y - 1); (x, y) -> (x - 1, y).
            for y in 0..h {
                let row = y * w;
                if y > 0 {
                    pixels[row][3] = pixels[row][3].wrapping_add(pixels[row - w][3]);
                }
                for x in 1..w {
                    pixels[row + x][3] = pixels[row + x][3].wrapping_add(pixels[row + x - 1][3]);
                }
            }
        }
        2 => {
            // Vertical: (0, 0) -> 0; (x, 0) -> (x - 1, 0); (x, y) -> (x, y - 1).
            for x in 1..w {
                pixels[x][3] = pixels[x][3].wrapping_add(pixels[x - 1][3]);
            }
            for y in 1..h {
                let row = y * w;
                for x in 0..w {
                    pixels[row + x][3] = pixels[row + x][3].wrapping_add(pixels[row - w + x][3]);
                }
            }
        }
        3 => {
            // Gradient: (0, 0) -> 0; edges use horizontal/vertical; interior clamps L + T - TL.
            for x in 1..w {
                pixels[x][3] = pixels[x][3].wrapping_add(pixels[x - 1][3]);
            }
            for y in 1..h {
                let row = y * w;
                pixels[row][3] = pixels[row][3].wrapping_add(pixels[row - w][3]);
                for x in 1..w {
                    let left = i32::from(pixels[row + x - 1][3]);
                    let top = i32::from(pixels[row - w + x][3]);
                    let top_left = i32::from(pixels[row - w + x - 1][3]);
                    let pred = (left + top - top_left).clamp(0, 255) as u8;
                    pixels[row + x][3] = pixels[row + x][3].wrapping_add(pred);
                }
            }
        }
        _ => return Err(WebpError::InvalidAlpha),
    }
    Ok(())
}
