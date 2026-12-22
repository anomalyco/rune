//! In-place premultiplied-to-straight RGBA8/BGRA8 conversion for subtree capture readbacks.

#![forbid(unsafe_code)]

use std::sync::OnceLock;

/// Bitmask selecting the two alpha bytes (indices 3 and 7) inside a little-endian `u64` pixel pair.
const ALPHA_MASK_2PX: u64 = 0xFF00_0000_FF00_0000;
/// Bitmask selecting the alpha and green bytes (indices 1, 3, 5, 7) in a little-endian `u64` pair.
const AG_MASK_2PX: u64 = 0xFF00_FF00_FF00_FF00;
/// Bitmask selecting byte 2 and byte 6 inside a little-endian `u64` pixel pair.
const R_MASK_2PX: u64 = 0x00FF_0000_00FF_0000;
/// Bitmask selecting byte 0 and byte 4 inside a little-endian `u64` pixel pair.
const B_MASK_2PX: u64 = 0x0000_00FF_0000_00FF;

/// Q32 ceiling reciprocals `ceil(2^32 / a)` for `a in 1..=255` (`0` for `a == 0`).
///
/// For every `c in 0..=255` and `a in 1..=254`, `numer = c * 255 + (a >> 1) <= 65_152`, so
/// `numer * RECIP_255_U32[a] <= 65_152 << 32` (no `u64` overflow) and
/// `(numer * RECIP_255_U32[a]) >> 32 == numer / a` across all `65_536` `(c, a)` byte pairs.
static RECIP_255_U32: [u64; 256] = {
    let mut table = [0u64; 256];
    let mut a = 1usize;
    while a < 256 {
        table[a] = (1u64 << 32).div_ceil(a as u64);
        a += 1;
    }
    table
};

// Heap-allocated 254x256 (63.5 KiB) table for `1 <= alpha <= 254` (full 256 columns because
// sRGB-encoded premultiplied bytes can exceed `alpha`), avoiding a 63.5 KiB stack frame.
#[cold]
#[inline(never)]
fn srgb_unpremul_lut() -> &'static [[u8; 256]] {
    static LUT: OnceLock<Box<[[u8; 256]]>> = OnceLock::new();
    LUT.get_or_init(|| {
        let decode: [f32; 256] =
            std::array::from_fn(|c| rune_core::color::srgb_decode(c as f32 / 255.0));
        let mut rows = vec![[0u8; 256]; 254];
        for (idx, row) in rows.iter_mut().enumerate() {
            let alpha = f32::from((idx + 1) as u8) / 255.0;
            for (c, out) in row.iter_mut().enumerate() {
                let linear = decode[c] / alpha;
                *out =
                    (rune_core::color::srgb_encode(linear.clamp(0.0, 1.0)) * 255.0).round() as u8;
            }
        }
        rows.into_boxed_slice()
    })
}

#[inline]
const fn block_words_le(block: &[u8; 16]) -> (u64, u64) {
    let w0 = u64::from_le_bytes([
        block[0], block[1], block[2], block[3], block[4], block[5], block[6], block[7],
    ]);
    let w1 = u64::from_le_bytes([
        block[8], block[9], block[10], block[11], block[12], block[13], block[14], block[15],
    ]);
    (w0, w1)
}

/// Swaps lanes 0/2 and 4/6 inside two packed little-endian RGBA8/BGRA8 pixels (`[b, g, r, a]`).
#[inline]
const fn swap_rb_2px_le(w: u64) -> u64 {
    (w & AG_MASK_2PX) | ((w & B_MASK_2PX) << 16) | ((w & R_MASK_2PX) >> 16)
}

#[inline]
fn write_swapped_block_le(block: &mut [u8; 16], w0: u64, w1: u64) {
    let lo = swap_rb_2px_le(w0).to_le_bytes();
    let hi = swap_rb_2px_le(w1).to_le_bytes();
    block[..8].copy_from_slice(&lo);
    block[8..].copy_from_slice(&hi);
}

#[inline]
fn unpremul_blocks_in_place<const BGRA: bool>(
    pixels: &mut [u8],
    mut convert_pixel: impl FnMut(&mut [u8; 4]),
) {
    let (blocks, tail) = pixels.as_chunks_mut::<16>();
    for block in blocks {
        let (w0, w1) = block_words_le(block);
        let or = w0 | w1;
        if or == 0 {
            continue;
        }
        if (w0 & w1 & ALPHA_MASK_2PX) == ALPHA_MASK_2PX {
            if BGRA {
                write_swapped_block_le(block, w0, w1);
            }
            continue;
        }
        if (or & ALPHA_MASK_2PX) == 0 {
            *block = [0u8; 16];
            continue;
        }
        for p in block.as_chunks_mut::<4>().0 {
            convert_pixel(p);
        }
    }
    for p in tail.as_chunks_mut::<4>().0 {
        convert_pixel(p);
    }
}

fn srgb_unpremul_in_place<const BGRA: bool>(pixels: &mut [u8]) {
    let mut lut: Option<&'static [[u8; 256]]> = None;
    let mut last: Option<(u8, &'static [u8; 256])> = None;
    unpremul_blocks_in_place::<BGRA>(pixels, |p| match p[3] {
        0 => p[..3].fill(0),
        255 if BGRA => p.swap(0, 2),
        255 => {}
        a => {
            let row = match last {
                Some((last_a, row)) if last_a == a => row,
                _ => {
                    let table = *lut.get_or_insert_with(srgb_unpremul_lut);
                    let row = &table[usize::from(a - 1)];
                    last = Some((a, row));
                    row
                }
            };
            let (r, b) = if BGRA { (p[2], p[0]) } else { (p[0], p[2]) };
            p[0] = row[usize::from(r)];
            p[1] = row[usize::from(p[1])];
            p[2] = row[usize::from(b)];
        }
    });
}

fn linear_unpremul_in_place<const BGRA: bool>(pixels: &mut [u8]) {
    let mut last_a = 0u8;
    let mut recip = 0u64;
    let mut half = 0u64;
    unpremul_blocks_in_place::<BGRA>(pixels, |p| match p[3] {
        0 => p[..3].fill(0),
        255 if BGRA => p.swap(0, 2),
        255 => {}
        a => {
            if last_a != a {
                last_a = a;
                recip = RECIP_255_U32[usize::from(a)];
                half = u64::from(a >> 1);
            }
            let (r, b) = if BGRA { (p[2], p[0]) } else { (p[0], p[2]) };
            p[0] = (((u64::from(r) * 255 + half) * recip) >> 32).min(255) as u8;
            p[1] = (((u64::from(p[1]) * 255 + half) * recip) >> 32).min(255) as u8;
            p[2] = (((u64::from(b) * 255 + half) * recip) >> 32).min(255) as u8;
        }
    });
}

/// Un-premultiplies `*Srgb` target RGBA8 pixels in linear light into straight sRGB bytes.
pub fn straight_alpha(pixels: &mut [u8]) {
    srgb_unpremul_in_place::<false>(pixels);
}

/// Converts premultiplied RGBA8/BGRA8 target pixels in place into straight-alpha sRGB RGBA8
/// pixels suitable for `Pixels::set`.
pub fn premul_to_straight_rgba(pixels: &mut [u8], bgra: bool, srgb_target: bool) {
    match (bgra, srgb_target) {
        (false, true) => srgb_unpremul_in_place::<false>(pixels),
        (true, true) => srgb_unpremul_in_place::<true>(pixels),
        (false, false) => linear_unpremul_in_place::<false>(pixels),
        (true, false) => linear_unpremul_in_place::<true>(pixels),
    }
}

#[cfg(test)]
#[path = "rgba_tests.rs"]
mod rgba_tests;
#[cfg(test)]
#[path = "rgba_fast_tests.rs"]
mod fast_tests;
