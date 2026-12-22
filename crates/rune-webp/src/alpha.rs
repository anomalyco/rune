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

#[inline]
fn validate_alpha_grid(
    dst_len: usize,
    w: usize,
    h: usize,
    filter: u8,
) -> Result<usize, WebpError> {
    if filter > 3 {
        return Err(WebpError::InvalidAlpha);
    }
    let count = w.checked_mul(h).ok_or(WebpError::InvalidAlpha)?;
    let expected = count.checked_mul(4).ok_or(WebpError::InvalidAlpha)?;
    if dst_len != expected {
        return Err(WebpError::InvalidBufferLength { expected, actual: dst_len });
    }
    Ok(count)
}

#[inline]
fn gradient_pred(left: u8, top: u8, top_left: u8) -> u8 {
    (i32::from(left) + i32::from(top) - i32::from(top_left)).clamp(0, 255) as u8
}

#[inline]
fn unfilter_raw_row0(row: &mut [[u8; 4]], src: &[u8]) {
    let mut acc = 0u8;
    for (px, &raw) in row.iter_mut().zip(src) {
        acc = acc.wrapping_add(raw);
        px[3] = acc;
    }
}

#[inline]
fn unfilter_green_row0(row: &mut [[u8; 4]]) {
    let mut acc = 0u8;
    for px in row {
        acc = acc.wrapping_add(px[1]);
        px[3] = acc;
    }
}

/// Scatters and unfilters a raw `ALPH` payload (`w * h` bytes) into `dst[i * 4 + 3]` in one pass.
///
/// Validates `filter` and buffer lengths before modifying `dst`.
pub(crate) fn apply_raw_alpha_rgba8(
    dst: &mut [u8],
    w: usize,
    h: usize,
    filter: u8,
    payload: &[u8],
) -> Result<(), WebpError> {
    let count = validate_alpha_grid(dst.len(), w, h, filter)?;
    if payload.len() < count {
        return Err(WebpError::UnexpectedEof);
    }
    if count == 0 {
        return Ok(());
    }
    let pixels = dst.as_chunks_mut::<4>().0;
    let payload = &payload[..count];
    match filter {
        0 => {
            for (px, &raw) in pixels.iter_mut().zip(payload) {
                px[3] = raw;
            }
        }
        1 => {
            // Horizontal: (0, 0) -> 0; (0, y) -> (0, y - 1); (x, y) -> (x - 1, y).
            let mut col0 = 0u8;
            for (dst_row, src_row) in pixels.chunks_exact_mut(w).zip(payload.chunks_exact(w)) {
                let mut acc = col0.wrapping_add(src_row[0]);
                dst_row[0][3] = acc;
                col0 = acc;
                for (px, &raw) in dst_row[1..].iter_mut().zip(&src_row[1..]) {
                    acc = acc.wrapping_add(raw);
                    px[3] = acc;
                }
            }
        }
        2 => {
            // Vertical: (0, 0) -> 0; (x, 0) -> (x - 1, 0); (x, y) -> (x, y - 1).
            unfilter_raw_row0(&mut pixels[..w], &payload[..w]);
            for y in 1..h {
                let row = y * w;
                let (prev_rows, cur_and_rest) = pixels.split_at_mut(row);
                let prev_row = &prev_rows[row - w..row];
                let cur_row = &mut cur_and_rest[..w];
                let cur_src = &payload[row..row + w];
                for ((px, up), &raw) in cur_row.iter_mut().zip(prev_row).zip(cur_src) {
                    px[3] = raw.wrapping_add(up[3]);
                }
            }
        }
        3 => {
            // Gradient: (0, 0) -> 0; edges use horizontal/vertical; interior clamps L + T - TL.
            unfilter_raw_row0(&mut pixels[..w], &payload[..w]);
            for y in 1..h {
                let row = y * w;
                let (prev_rows, cur_and_rest) = pixels.split_at_mut(row);
                let prev_row = &prev_rows[row - w..row];
                let cur_row = &mut cur_and_rest[..w];
                let cur_src = &payload[row..row + w];
                let mut top_left = prev_row[0][3];
                let mut left = cur_src[0].wrapping_add(top_left);
                cur_row[0][3] = left;
                for ((px, up), &raw) in
                    cur_row[1..].iter_mut().zip(&prev_row[1..]).zip(&cur_src[1..])
                {
                    let top = up[3];
                    let val = raw.wrapping_add(gradient_pred(left, top, top_left));
                    px[3] = val;
                    top_left = top;
                    left = val;
                }
            }
        }
        _ => return Err(WebpError::InvalidAlpha),
    }
    Ok(())
}

/// Extracts the `VP8L`-decoded green channel (`dst[i * 4 + 1]`) and runs `filter` into
/// `dst[i * 4 + 3]` in one pass.
///
/// Validates `filter` and buffer length before modifying `dst`.
pub(crate) fn extract_and_unfilter_rgba8(
    dst: &mut [u8],
    w: usize,
    h: usize,
    filter: u8,
) -> Result<(), WebpError> {
    let count = validate_alpha_grid(dst.len(), w, h, filter)?;
    if count == 0 {
        return Ok(());
    }
    let pixels = dst.as_chunks_mut::<4>().0;
    // RFC 9649 Section 2.7.1.3: alpha samples are carried in the green channel.
    match filter {
        0 => {
            for px in pixels {
                px[3] = px[1];
            }
        }
        1 => {
            // Horizontal: (0, 0) -> 0; (0, y) -> (0, y - 1); (x, y) -> (x - 1, y).
            let mut col0 = 0u8;
            for row in pixels.chunks_exact_mut(w) {
                let mut acc = col0.wrapping_add(row[0][1]);
                row[0][3] = acc;
                col0 = acc;
                for px in &mut row[1..] {
                    acc = acc.wrapping_add(px[1]);
                    px[3] = acc;
                }
            }
        }
        2 => {
            // Vertical: (0, 0) -> 0; (x, 0) -> (x - 1, 0); (x, y) -> (x, y - 1).
            unfilter_green_row0(&mut pixels[..w]);
            for y in 1..h {
                let row = y * w;
                let (prev_rows, cur_and_rest) = pixels.split_at_mut(row);
                let prev_row = &prev_rows[row - w..row];
                let cur_row = &mut cur_and_rest[..w];
                for (px, up) in cur_row.iter_mut().zip(prev_row) {
                    px[3] = px[1].wrapping_add(up[3]);
                }
            }
        }
        3 => {
            // Gradient: (0, 0) -> 0; edges use horizontal/vertical; interior clamps L + T - TL.
            unfilter_green_row0(&mut pixels[..w]);
            for y in 1..h {
                let row = y * w;
                let (prev_rows, cur_and_rest) = pixels.split_at_mut(row);
                let prev_row = &prev_rows[row - w..row];
                let cur_row = &mut cur_and_rest[..w];
                let mut top_left = prev_row[0][3];
                let mut left = cur_row[0][1].wrapping_add(top_left);
                cur_row[0][3] = left;
                for (px, up) in cur_row[1..].iter_mut().zip(&prev_row[1..]) {
                    let top = up[3];
                    let val = px[1].wrapping_add(gradient_pred(left, top, top_left));
                    px[3] = val;
                    top_left = top;
                    left = val;
                }
            }
        }
        _ => return Err(WebpError::InvalidAlpha),
    }
    Ok(())
}
