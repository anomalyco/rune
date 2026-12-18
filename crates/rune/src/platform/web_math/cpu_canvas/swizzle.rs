//! BGRA-to-RGBA strip swizzling and straight-alpha unpremultiplication for `CpuCanvas`.
//!
//! Kept in `platform/web_math` so every scalar, SWAR, and fixed-point unpremultiplication path
//! compiles and runs in native unit tests off `wasm32`, while `wasm32` `simd128` builds take the
//! 128-bit vector fast paths.

const UNPREMUL_SHIFT: u32 = 16;
const UNPREMUL_ROUND: u32 = 1 << (UNPREMUL_SHIFT - 1);

/// Fixed-point Q16 ceiling reciprocals `ceil((255 << 16) / a)` for `a in 1..=255` (`0` for `0`).
///
/// Exhaustively matches `((c * 255 + (a >> 1)) / a).min(255)` bit-for-bit across all 65,536
/// `(c, a)` pairs in `0..=255`, with max numerator `255 * (255 << 16) + 32_768 = 4_261_511_168`
/// (`< u32::MAX`).
const UNPREMUL_RECIP: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut a = 1u32;
    while a <= 255 {
        table[a as usize] = ((255u32 << UNPREMUL_SHIFT) + a - 1) / a;
        a += 1;
    }
    table
};

#[inline]
const fn swap_rb_u64(w: u64) -> u64 {
    (w & 0xff00_ff00_ff00_ff00)
        | ((w >> 16) & 0x0000_00ff_0000_00ff)
        | ((w & 0x0000_00ff_0000_00ff) << 16)
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn load_v128(src: &[u8; 16]) -> core::arch::wasm32::v128 {
    #[allow(unsafe_code)]
    // SAFETY: `[u8; 16]` guarantees 16 readable bytes; `v128_load` allows unaligned wasm32 loads.
    unsafe {
        core::arch::wasm32::v128_load(src.as_ptr().cast())
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn store_v128(dst: &mut [u8; 16], v: core::arch::wasm32::v128) {
    #[allow(unsafe_code)]
    // SAFETY: `[u8; 16]` guarantees 16 writable bytes; `v128_store` allows unaligned wasm32 stores.
    unsafe {
        core::arch::wasm32::v128_store(dst.as_mut_ptr().cast(), v);
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn swap_rb_16(v: core::arch::wasm32::v128) -> core::arch::wasm32::v128 {
    core::arch::wasm32::u8x16_shuffle::<2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15>(v, v)
}

#[inline]
fn unpremul_with_recip(c: u8, recip: u32) -> u8 {
    ((u32::from(c) * recip + UNPREMUL_ROUND) >> UNPREMUL_SHIFT).min(255) as u8
}

/// Swizzles BGRA bytes to RGBA while preserving each pixel's alpha byte unchanged.
fn swizzle_opaque_row(src: &[u8], dst: &mut [u8]) {
    debug_assert_eq!(src.len(), dst.len());
    debug_assert_eq!(src.len() % 4, 0);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let (src, dst) = {
        let (s_chunks, s_tail) = src.as_chunks::<16>();
        let (d_chunks, d_tail) = dst.as_chunks_mut::<16>();
        let (s4, s1) = s_chunks.as_chunks::<4>();
        let (d4, d1) = d_chunks.as_chunks_mut::<4>();
        for (sc, dc) in s4.iter().zip(d4.iter_mut()) {
            let v0 = load_v128(&sc[0]);
            let v1 = load_v128(&sc[1]);
            let v2 = load_v128(&sc[2]);
            let v3 = load_v128(&sc[3]);
            store_v128(&mut dc[0], swap_rb_16(v0));
            store_v128(&mut dc[1], swap_rb_16(v1));
            store_v128(&mut dc[2], swap_rb_16(v2));
            store_v128(&mut dc[3], swap_rb_16(v3));
        }
        for (sc, dc) in s1.iter().zip(d1.iter_mut()) {
            store_v128(dc, swap_rb_16(load_v128(sc)));
        }
        (s_tail, d_tail)
    };
    let swar_bytes = src.len() & !7;
    let (s_head, s_tail) = src.split_at(swar_bytes);
    let (d_head, d_tail) = dst.split_at_mut(swar_bytes);
    for (sc, dc) in s_head.chunks_exact(8).zip(d_head.chunks_exact_mut(8)) {
        let w = u64::from_le_bytes([sc[0], sc[1], sc[2], sc[3], sc[4], sc[5], sc[6], sc[7]]);
        dc.copy_from_slice(&swap_rb_u64(w).to_le_bytes());
    }
    for (sc, dc) in s_tail.chunks_exact(4).zip(d_tail.chunks_exact_mut(4)) {
        dc[0] = sc[2];
        dc[1] = sc[1];
        dc[2] = sc[0];
        dc[3] = sc[3];
    }
}

#[inline]
fn swizzle_premul_pixel(sc: &[u8], dc: &mut [u8]) {
    let a = sc[3];
    if a == 255 {
        dc[0] = sc[2];
        dc[1] = sc[1];
        dc[2] = sc[0];
        dc[3] = 255;
    } else if a == 0 {
        dc[0] = 0;
        dc[1] = 0;
        dc[2] = 0;
        dc[3] = 0;
    } else {
        let recip = UNPREMUL_RECIP[usize::from(a)];
        dc[0] = unpremul_with_recip(sc[2], recip);
        dc[1] = unpremul_with_recip(sc[1], recip);
        dc[2] = unpremul_with_recip(sc[0], recip);
        dc[3] = a;
    }
}

/// Swizzles premultiplied sRGB BGRA bytes into straight sRGB RGBA bytes.
fn swizzle_transparent_row(src: &[u8], dst: &mut [u8]) {
    debug_assert_eq!(src.len(), dst.len());
    debug_assert_eq!(src.len() % 4, 0);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let (src, dst) = {
        use core::arch::wasm32::{u32x4_all_true, u32x4_eq, u32x4_splat, v128_and, v128_any_true};
        let alpha_mask = u32x4_splat(0xff00_0000);
        let (s_chunks, s_tail) = src.as_chunks::<16>();
        let (d_chunks, d_tail) = dst.as_chunks_mut::<16>();
        for (sc, dc) in s_chunks.iter().zip(d_chunks.iter_mut()) {
            let v = load_v128(sc);
            let alphas = v128_and(v, alpha_mask);
            if u32x4_all_true(u32x4_eq(alphas, alpha_mask)) {
                store_v128(dc, swap_rb_16(v));
            } else if !v128_any_true(alphas) {
                dc.fill(0);
            } else {
                swizzle_premul_pixel(&sc[0..4], &mut dc[0..4]);
                swizzle_premul_pixel(&sc[4..8], &mut dc[4..8]);
                swizzle_premul_pixel(&sc[8..12], &mut dc[8..12]);
                swizzle_premul_pixel(&sc[12..16], &mut dc[12..16]);
            }
        }
        (s_tail, d_tail)
    };
    let swar_bytes = src.len() & !7;
    let (s_head, s_tail) = src.split_at(swar_bytes);
    let (d_head, d_tail) = dst.split_at_mut(swar_bytes);
    for (sc, dc) in s_head.chunks_exact(8).zip(d_head.chunks_exact_mut(8)) {
        let w = u64::from_le_bytes([sc[0], sc[1], sc[2], sc[3], sc[4], sc[5], sc[6], sc[7]]);
        let alphas = w & 0xff00_0000_ff00_0000;
        if alphas == 0xff00_0000_ff00_0000 {
            dc.copy_from_slice(&swap_rb_u64(w).to_le_bytes());
        } else if alphas == 0 {
            dc.fill(0);
        } else {
            swizzle_premul_pixel(&sc[0..4], &mut dc[0..4]);
            swizzle_premul_pixel(&sc[4..8], &mut dc[4..8]);
        }
    }
    for (sc, dc) in s_tail.chunks_exact(4).zip(d_tail.chunks_exact_mut(4)) {
        swizzle_premul_pixel(sc, dc);
    }
}

/// Swizzles dirty strip `[x0, x0 + rw) x [0, rh)` from row-aligned BGRA bytes (`bgra_rows`,
/// covering `rh` rows at `canvas_w` pixels per row) into tightly packed RGBA bytes in the first
/// `out_len = rw * rh * 4` bytes of `out_rgba`.
///
/// `out_rgba` grows monotonically to its high-water mark instead of shrinking on smaller strips,
/// avoiding repeated zero-fills on the next full-size strip; callers must read `&out_rgba[..n]`
/// using the returned byte count. When `transparent` is `true`, unpremultiplies translucent pixels
/// (`0 < a < 255`) from `CpuPainter`'s premultiplied sRGB BGRA into HTML Canvas 2D `ImageData`'s
/// straight sRGB RGBA. Returns `None` (leaving `out_rgba` empty) when bounds or slice lengths are
/// invalid.
pub(crate) fn swizzle_bgra_strip_to_rgba(
    bgra_rows: &[u8],
    canvas_w: u32,
    x0: u32,
    rw: u32,
    rh: u32,
    transparent: bool,
    out_rgba: &mut Vec<u8>,
) -> Option<usize> {
    let Some(x1) = x0.checked_add(rw) else {
        out_rgba.clear();
        return None;
    };
    if canvas_w == 0 || rw == 0 || rh == 0 || x1 > canvas_w {
        out_rgba.clear();
        return None;
    }
    let Some(src_row_bytes) = (canvas_w as usize).checked_mul(4) else {
        out_rgba.clear();
        return None;
    };
    let Some(need_src) = (rh as usize).checked_mul(src_row_bytes) else {
        out_rgba.clear();
        return None;
    };
    let Some(dst_row_bytes) = (rw as usize).checked_mul(4) else {
        out_rgba.clear();
        return None;
    };
    let Some(out_len) = (rh as usize).checked_mul(dst_row_bytes) else {
        out_rgba.clear();
        return None;
    };
    if bgra_rows.len() < need_src {
        out_rgba.clear();
        return None;
    }
    if out_rgba.len() < out_len {
        out_rgba.reserve_exact(out_len - out_rgba.len());
        out_rgba.resize(out_len, 0);
    }
    if x0 == 0 && rw == canvas_w {
        if transparent {
            swizzle_transparent_row(&bgra_rows[..out_len], &mut out_rgba[..out_len]);
        } else {
            swizzle_opaque_row(&bgra_rows[..out_len], &mut out_rgba[..out_len]);
        }
    } else {
        let x0_bytes = (x0 as usize) * 4;
        for row in 0..rh as usize {
            let s0 = row * src_row_bytes + x0_bytes;
            let d0 = row * dst_row_bytes;
            if transparent {
                swizzle_transparent_row(
                    &bgra_rows[s0..s0 + dst_row_bytes],
                    &mut out_rgba[d0..d0 + dst_row_bytes],
                );
            } else {
                swizzle_opaque_row(
                    &bgra_rows[s0..s0 + dst_row_bytes],
                    &mut out_rgba[d0..d0 + dst_row_bytes],
                );
            }
        }
    }
    Some(out_len)
}

#[cfg(test)]
#[path = "swizzle_tests.rs"]
mod tests;
