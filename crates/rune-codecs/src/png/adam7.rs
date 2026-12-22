//! Adam7 7-pass interlacing geometry and scatter helpers.

use super::{BitDepth, ColorType, PngHeader};

const PASS_X_START: [u32; 7] = [0, 4, 0, 2, 0, 1, 0];
const PASS_Y_START: [u32; 7] = [0, 0, 4, 0, 2, 0, 1];
const PASS_X_STEP: [u32; 7] = [8, 8, 4, 4, 2, 2, 1];
const PASS_Y_STEP: [u32; 7] = [8, 8, 8, 4, 4, 2, 2];

/// Returns `(pass_width, pass_height)` for Adam7 `pass` (`0..7`).
///
/// If either dimension is zero, the pass contains no pixels and emits zero scanlines.
#[inline]
pub(crate) const fn pass_dimensions(pass: usize, width: u32, height: u32) -> (u32, u32) {
    let x0 = PASS_X_START[pass];
    let y0 = PASS_Y_START[pass];
    if width <= x0 || height <= y0 {
        return (0, 0);
    }
    let pw = (width - 1 - x0) / PASS_X_STEP[pass] + 1;
    let ph = (height - 1 - y0) / PASS_Y_STEP[pass] + 1;
    (pw, ph)
}

/// Computes the total inflated byte count across all non-empty Adam7 passes (including filter bytes).
pub(crate) fn total_filtered_bytes(header: &PngHeader, width: u32, height: u32) -> Option<u64> {
    let mut total = 0u64;
    for pass in 0..7 {
        let (pw, ph) = pass_dimensions(pass, width, height);
        if pw == 0 || ph == 0 {
            continue;
        }
        let row = header.row_bytes(pw)?.checked_add(1)?;
        let pass_bytes = row.checked_mul(u64::from(ph))?;
        total = total.checked_add(pass_bytes)?;
    }
    Some(total)
}

/// Scatters one expanded byte-aligned row (`bytes_per_pixel` per pixel) from Adam7 `pass` row
/// `pass_y` into its final positions inside `dst` (stride `full_width * bytes_per_pixel`).
#[inline]
pub(crate) fn scatter_row_bytes(
    pass: usize,
    pass_y: u32,
    pass_width: u32,
    full_width: u32,
    bytes_per_pixel: usize,
    src_row: &[u8],
    dst: &mut [u8],
) {
    let x0 = PASS_X_START[pass] as usize;
    let dx = PASS_X_STEP[pass] as usize;
    let y = (PASS_Y_START[pass] + pass_y * PASS_Y_STEP[pass]) as usize;
    let fw = full_width as usize;
    let row_base = y * fw;
    let pw = pass_width as usize;
    if pw == 0 {
        return;
    }

    if dx == 1 && x0 == 0 {
        let row_len = pw * bytes_per_pixel;
        let d0 = row_base * bytes_per_pixel;
        dst[d0..d0 + row_len].copy_from_slice(&src_row[..row_len]);
        return;
    }

    match bytes_per_pixel {
        4 => scatter_row_fixed::<4>(
            x0,
            dx,
            &src_row[..pw * 4],
            &mut dst[row_base * 4..(row_base + fw) * 4],
        ),
        3 => scatter_row_fixed::<3>(
            x0,
            dx,
            &src_row[..pw * 3],
            &mut dst[row_base * 3..(row_base + fw) * 3],
        ),
        _ => {
            for px in 0..pw {
                let dst_px = row_base + x0 + px * dx;
                let s = px * bytes_per_pixel;
                let d = dst_px * bytes_per_pixel;
                dst[d..d + bytes_per_pixel].copy_from_slice(&src_row[s..s + bytes_per_pixel]);
            }
        }
    }
}

#[inline]
fn scatter_row_fixed<const BPP: usize>(x0: usize, dx: usize, src_row: &[u8], dst_row: &mut [u8]) {
    let (src_px, _) = src_row.as_chunks::<BPP>();
    let (dst_px, _) = dst_row.as_chunks_mut::<BPP>();
    for (i, &pixel) in src_px.iter().enumerate() {
        dst_px[x0 + i * dx] = pixel;
    }
}

/// Scatters one unfiltered native PNG row (including sub-byte 1/2/4-bit packed samples) from
/// Adam7 `pass` row `pass_y` into a zero-initialized native output buffer `dst`.
pub(crate) fn scatter_row_native(
    pass: usize,
    pass_y: u32,
    pass_width: u32,
    full_width: u32,
    full_row_bytes: usize,
    color_type: ColorType,
    bit_depth: BitDepth,
    src_row: &[u8],
    dst: &mut [u8],
) {
    let bits = bit_depth.bits();
    if bits >= 8 {
        let bpp = color_type.channels() * usize::from(bits / 8);
        scatter_row_bytes(pass, pass_y, pass_width, full_width, bpp, src_row, dst);
        return;
    }

    let x0 = PASS_X_START[pass] as usize;
    let dx = PASS_X_STEP[pass] as usize;
    let y = (PASS_Y_START[pass] + pass_y * PASS_Y_STEP[pass]) as usize;
    let dst_row = &mut dst[y * full_row_bytes..(y + 1) * full_row_bytes];
    let pw = pass_width as usize;

    if dx == 1 && x0 == 0 {
        let ppb = 8 / usize::from(bits);
        let full_bytes = pw / ppb;
        dst_row[..full_bytes].copy_from_slice(&src_row[..full_bytes]);
        let rem_bits = (pw % ppb) * usize::from(bits);
        if rem_bits > 0 {
            let mask = 0xFFu8 << (8 - rem_bits);
            dst_row[full_bytes] = (dst_row[full_bytes] & !mask) | (src_row[full_bytes] & mask);
        }
        return;
    }

    match bit_depth {
        BitDepth::One => {
            for px in 0..pw {
                let v = (src_row[px >> 3] >> (7 - (px & 7))) & 1;
                let x = x0 + px * dx;
                dst_row[x >> 3] |= v << (7 - (x & 7));
            }
        }
        BitDepth::Two => {
            for px in 0..pw {
                let v = (src_row[px >> 2] >> (6 - 2 * (px & 3))) & 3;
                let x = x0 + px * dx;
                dst_row[x >> 2] |= v << (6 - 2 * (x & 3));
            }
        }
        BitDepth::Four => {
            for px in 0..pw {
                let v = (src_row[px >> 1] >> (4 - 4 * (px & 1))) & 15;
                let x = x0 + px * dx;
                dst_row[x >> 1] |= v << (4 - 4 * (x & 1));
            }
        }
        BitDepth::Eight | BitDepth::Sixteen => unreachable!(),
    }
}