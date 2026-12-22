//! In-place premultiplied-to-straight RGBA8/BGRA8 conversion for subtree capture readbacks.

#![forbid(unsafe_code)]

use std::sync::OnceLock;

/// Q32 ceiling reciprocals `ceil(2^32 / a)` for `a in 1..=255` (`0` for `a == 0`).
///
/// For every `c in 0..=255` and `a in 1..=254`, `numer = c * 255 + (a >> 1) <= 65_152`, so
/// `numer * RECIP_255_U32[a] <= 65_152 << 32` (no `u64` overflow) and
/// `(numer * RECIP_255_U32[a]) >> 32 == numer / a` across all `65_536` `(c, a)` byte pairs.
const RECIP_255_U32: [u64; 256] = {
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

fn srgb_unpremul_in_place<const BGRA: bool>(pixels: &mut [u8]) {
    let mut lut: Option<&'static [[u8; 256]]> = None;
    for p in pixels.as_chunks_mut::<4>().0 {
        match p[3] {
            0 => p[..3].fill(0),
            255 if BGRA => p.swap(0, 2),
            255 => {}
            a => {
                let table = *lut.get_or_insert_with(srgb_unpremul_lut);
                let row = &table[usize::from(a - 1)];
                let (r, b) = if BGRA { (p[2], p[0]) } else { (p[0], p[2]) };
                p[0] = row[usize::from(r)];
                p[1] = row[usize::from(p[1])];
                p[2] = row[usize::from(b)];
            }
        }
    }
}

fn linear_unpremul_in_place<const BGRA: bool>(pixels: &mut [u8]) {
    for p in pixels.as_chunks_mut::<4>().0 {
        match p[3] {
            0 => p[..3].fill(0),
            255 if BGRA => p.swap(0, 2),
            255 => {}
            a => {
                let recip = RECIP_255_U32[usize::from(a)];
                let half = u64::from(a >> 1);
                let (r, b) = if BGRA { (p[2], p[0]) } else { (p[0], p[2]) };
                p[0] = (((u64::from(r) * 255 + half) * recip) >> 32).min(255) as u8;
                p[1] = (((u64::from(p[1]) * 255 + half) * recip) >> 32).min(255) as u8;
                p[2] = (((u64::from(b) * 255 + half) * recip) >> 32).min(255) as u8;
            }
        }
    }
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
