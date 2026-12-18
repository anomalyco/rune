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
        use core::arch::wasm32::{v128, v128_load, v128_store};
        let simd64 = src.len() & !63;
        let (s64, s_rem) = src.split_at(simd64);
        let (d64, d_rem) = dst.split_at_mut(simd64);
        for (sc, dc) in s64.chunks_exact(64).zip(d64.chunks_exact_mut(64)) {
            let sp = sc.as_ptr();
            let dp = dc.as_mut_ptr();
            #[allow(unsafe_code)]
            // SAFETY: `chunks_exact(64)` and `chunks_exact_mut(64)` guarantee 64 readable/writable
            // bytes (`4 * 16`); `v128_load`/`v128_store` perform unaligned loads/stores on wasm32.
            unsafe {
                let v0 = v128_load(sp.cast::<v128>());
                let v1 = v128_load(sp.add(16).cast::<v128>());
                let v2 = v128_load(sp.add(32).cast::<v128>());
                let v3 = v128_load(sp.add(48).cast::<v128>());
                v128_store(dp.cast::<v128>(), swap_rb_16(v0));
                v128_store(dp.add(16).cast::<v128>(), swap_rb_16(v1));
                v128_store(dp.add(32).cast::<v128>(), swap_rb_16(v2));
                v128_store(dp.add(48).cast::<v128>(), swap_rb_16(v3));
            }
        }
        let simd16 = s_rem.len() & !15;
        let (s16, s_tail) = s_rem.split_at(simd16);
        let (d16, d_tail) = d_rem.split_at_mut(simd16);
        for (sc, dc) in s16.chunks_exact(16).zip(d16.chunks_exact_mut(16)) {
            #[allow(unsafe_code)]
            // SAFETY: `chunks_exact(16)` and `chunks_exact_mut(16)` guarantee 16 readable/writable
            // bytes; `v128_load`/`v128_store` perform unaligned loads/stores on wasm32.
            unsafe {
                let v = v128_load(sc.as_ptr().cast::<v128>());
                v128_store(dc.as_mut_ptr().cast::<v128>(), swap_rb_16(v));
            }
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
        use core::arch::wasm32::{
            u32x4_all_true, u32x4_eq, u32x4_splat, v128, v128_and, v128_any_true, v128_load,
            v128_store,
        };
        let alpha_mask = u32x4_splat(0xff00_0000);
        let simd16 = src.len() & !15;
        let (s_head, s_tail) = src.split_at(simd16);
        let (d_head, d_tail) = dst.split_at_mut(simd16);
        for (sc, dc) in s_head.chunks_exact(16).zip(d_head.chunks_exact_mut(16)) {
            #[allow(unsafe_code)]
            // SAFETY: `chunks_exact(16)` guarantees 16 readable bytes; `v128_load` performs an
            // unaligned load on wasm32.
            let v = unsafe { v128_load(sc.as_ptr().cast::<v128>()) };
            let alphas = v128_and(v, alpha_mask);
            if u32x4_all_true(u32x4_eq(alphas, alpha_mask)) {
                #[allow(unsafe_code)]
                // SAFETY: `chunks_exact_mut(16)` guarantees 16 writable bytes for `v128_store`.
                unsafe {
                    v128_store(dc.as_mut_ptr().cast::<v128>(), swap_rb_16(v));
                }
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
