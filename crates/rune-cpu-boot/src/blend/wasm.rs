//! `wasm32` `simd128` (4-pixel) row blend kernels, bit-exact against `lanes::scalar`.

#![allow(unsafe_code)]

use core::arch::wasm32::*;
use core::array;

use super::super::raster::{F16_MAX, LCD_MEAN_ENTRIES};
use super::MAGIC;
use super::lanes::{INV_255, gather_lcd, gather_mask};

#[derive(Clone, Copy)]
struct Quant {
    lo: v128,
    hi: v128,
    magic: v128,
    byte: v128,
}

impl Quant {
    #[inline(always)]
    fn new() -> Self {
        Self {
            lo: f32x4_splat(0.0),
            hi: f32x4_splat(255.0),
            magic: f32x4_splat(MAGIC),
            byte: u32x4_splat(0xff),
        }
    }

    /// Clamps `v` to `0.0..=255.0`, mapping `NaN` and `-0.0` to `+0.0` via `pmax(0, v)`
    /// (`a < b ? b : a`) and `pmin(255, y)` (`b < a ? b : a`), matching scalar `q` and `steps`.
    #[inline(always)]
    fn clamp(self, v: v128) -> v128 {
        f32x4_pmin(self.hi, f32x4_pmax(self.lo, v))
    }

    #[inline(always)]
    fn steps(self, v: v128) -> v128 {
        let c = self.clamp(f32x4_mul(v, self.hi));
        f32x4_sub(f32x4_add(c, self.magic), self.magic)
    }

    #[inline(always)]
    fn q(self, v: v128) -> v128 {
        v128_and(f32x4_add(self.clamp(v), self.magic), self.byte)
    }

    #[inline(always)]
    fn q_unit(self, v: v128) -> v128 {
        self.q(f32x4_mul(v, self.hi))
    }

    #[inline(always)]
    fn blend(self, s: v128, d: v128, keep: v128) -> v128 {
        self.q(f32x4_add(s, f32x4_mul(d, keep)))
    }
}

#[inline(always)]
fn load_u8x16(p: &[u8; 16]) -> v128 {
    // SAFETY: `p` is a valid 16-byte array; `v128_load` performs a 1-aligned load on wasm32.
    unsafe { v128_load(p.as_ptr().cast::<v128>()) }
}

#[inline(always)]
fn store_u8x16(p: &mut [u8; 16], v: v128) {
    // SAFETY: `p` is a valid mutable 16-byte array; `v128_store` performs a 1-aligned store on wasm32.
    unsafe { v128_store(p.as_mut_ptr().cast::<v128>(), v) }
}

#[inline(always)]
fn load_f32x4(p: &[f32; 4]) -> v128 {
    // SAFETY: `p` is a valid 16-byte array; `v128_load` performs a 1-aligned load on wasm32.
    unsafe { v128_load(p.as_ptr().cast::<v128>()) }
}

#[inline(always)]
fn store_f32x4(p: &mut [f32; 4], v: v128) {
    // SAFETY: `p` is a valid mutable 16-byte array; `v128_store` performs a 1-aligned store on wasm32.
    unsafe { v128_store(p.as_mut_ptr().cast::<v128>(), v) }
}

#[inline(always)]
fn rgba_to_bgra(c: v128) -> v128 {
    i32x4_shuffle::<2, 1, 0, 3>(c, c)
}

#[inline(always)]
fn div255(prod: v128, c128: v128) -> v128 {
    let t = i16x8_add(prod, c128);
    u16x8_shr(i16x8_add(t, u16x8_shr(t, 8)), 8)
}

#[inline(always)]
fn pack_u8x16(q: [v128; 4]) -> v128 {
    u8x16_narrow_i16x8(
        i16x8_narrow_i32x4(q[0], q[1]),
        i16x8_narrow_i32x4(q[2], q[3]),
    )
}

#[inline(always)]
fn unpack_u8x16_f32(v: v128) -> [v128; 4] {
    let (lo, hi) = (i16x8_extend_low_u8x16(v), i16x8_extend_high_u8x16(v));
    [
        f32x4_convert_u32x4(i32x4_extend_low_u16x8(lo)),
        f32x4_convert_u32x4(i32x4_extend_high_u16x8(lo)),
        f32x4_convert_u32x4(i32x4_extend_low_u16x8(hi)),
        f32x4_convert_u32x4(i32x4_extend_high_u16x8(hi)),
    ]
}

#[inline(always)]
fn over_bgra8_quad(d: &mut [u8; 16], sv: v128, c128: v128, c255: v128) {
    let dv = load_u8x16(d);
    let alpha = i8x16_shuffle::<3, 3, 3, 3, 7, 7, 7, 7, 11, 11, 11, 11, 15, 15, 15, 15>(sv, sv);
    let inv = i8x16_sub(c255, alpha);
    let lo = div255(
        i16x8_mul(i16x8_extend_low_u8x16(dv), i16x8_extend_low_u8x16(inv)),
        c128,
    );
    let hi = div255(
        i16x8_mul(i16x8_extend_high_u8x16(dv), i16x8_extend_high_u8x16(inv)),
        c128,
    );
    store_u8x16(d, u8x16_add_sat(sv, u8x16_narrow_i16x8(lo, hi)));
}

#[inline]
pub(super) fn over_rgba_px(p: &mut [u8], c: [f32; 4]) {
    assert!(p.len() >= 4);
    let (q, c128, c255) = (Quant::new(), u16x8_splat(128), u16x8_splat(255));
    let sv32 = q.q_unit(rgba_to_bgra(load_f32x4(&c)));
    let sv16 = i16x8_narrow_i32x4(sv32, sv32);
    let alpha = i16x8_shuffle::<3, 3, 3, 3, 3, 3, 3, 3>(sv16, sv16);
    let dv16 = i16x8_extend_low_u8x16(u32x4_splat(u32::from_ne_bytes([p[0], p[1], p[2], p[3]])));
    let kept = div255(i16x8_mul(dv16, i16x8_sub(c255, alpha)), c128);
    let out = u8x16_add_sat(
        u8x16_narrow_i16x8(sv16, sv16),
        u8x16_narrow_i16x8(kept, kept),
    );
    p[..4].copy_from_slice(&u32x4_extract_lane::<0>(out).to_ne_bytes());
}

pub(super) fn over_row_wasm(row: &mut [u8], px: [u8; 4]) {
    let c128 = u16x8_splat(128);
    let inv = u16x8_splat(255u16 - u16::from(px[3]));
    let src = u32x4_splat(u32::from_ne_bytes(px));
    for p in row.as_chunks_mut::<16>().0 {
        let d = load_u8x16(p);
        let lo = div255(i16x8_mul(i16x8_extend_low_u8x16(d), inv), c128);
        let hi = div255(i16x8_mul(i16x8_extend_high_u8x16(d), inv), c128);
        store_u8x16(p, u8x16_add_sat(src, u8x16_narrow_i16x8(lo, hi)));
    }
}

pub(super) fn over_bgra8_row_wasm(dst: &mut [u8], src: &[u8]) {
    let (c128, c255) = (u16x8_splat(128), u8x16_splat(255));
    for (d, s) in dst
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<16>().0)
    {
        if *s == [0; 16] {
            continue;
        }
        if (s[3] & s[7] & s[11] & s[15]) == 255 {
            d.copy_from_slice(s);
            continue;
        }
        over_bgra8_quad(d, load_u8x16(s), c128, c255);
    }
}

pub(super) fn over_bgra8_row_by_wasm(dst: &mut [u8], src: &[u8], opacity: f32) {
    let (q, k, c128, c255) = (
        Quant::new(),
        f32x4_splat(opacity / 255.0),
        u16x8_splat(128),
        u8x16_splat(255),
    );
    for (d, s) in dst
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<16>().0)
    {
        if *s == [0; 16] {
            continue;
        }
        let packed = pack_u8x16(unpack_u8x16_f32(load_u8x16(s)).map(|f| q.q_unit(f32x4_mul(f, k))));
        over_bgra8_quad(d, packed, c128, c255);
    }
}

pub(super) fn composite_row_by_wasm(row: &mut [u8], src: &[[f32; 4]], opacity: f32) {
    let (q, k, abs_mask) = (Quant::new(), f32x4_splat(opacity), u32x4_splat(0x7fff_ffff));
    let (c128, c255) = (u16x8_splat(128), u8x16_splat(255));
    for (p, s) in row
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<4>().0)
    {
        let cs = s.each_ref().map(load_f32x4);
        // Clearing sign bits treats `+0.0` and `-0.0` identically without touching `NaN`/subnormals.
        let any = v128_or(v128_or(cs[0], cs[1]), v128_or(cs[2], cs[3]));
        if !v128_any_true(v128_and(any, abs_mask)) {
            continue;
        }
        let packed = pack_u8x16(cs.map(|c| q.q_unit(f32x4_mul(rgba_to_bgra(c), k))));
        over_bgra8_quad(p, packed, c128, c255);
    }
}

pub(super) fn over_mask_row_wasm(
    dst: &mut [u8],
    mask: &[u8],
    fill: [f32; 4],
    lut: &[f32; 256],
) -> u64 {
    let mut drawn = 0u64;
    let (q, c128, c255) = (Quant::new(), u16x8_splat(128), u8x16_splat(255));
    let bf = f32x4(fill[2], fill[1], fill[0], fill[3]);
    for (p, m) in dst
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .zip(mask.as_chunks::<4>().0)
    {
        if *m == [0; 4] {
            continue;
        }
        let (cov, n) = gather_mask(m, lut);
        drawn += n;
        let packed = pack_u8x16(cov.map(|c| q.q_unit(f32x4_mul(bf, f32x4_splat(c)))));
        over_bgra8_quad(p, packed, c128, c255);
    }
    drawn
}

/// Bit-identical to `f16x4(sanitize_layer_rgba(v))` (maps `NaN` to `+0.0`, clamps `±Inf` and
/// finite magnitudes to `±F16_MAX`, truncates toward zero, and preserves `-0.0`).
#[inline(always)]
fn f16x4_sanitize(v: v128) -> v128 {
    let non_nan = v128_and(v, f32x4_eq(v, v));
    let clamped = f32x4_pmin(
        f32x4_splat(F16_MAX),
        f32x4_pmax(f32x4_splat(-F16_MAX), non_nan),
    );
    let is_normal = f32x4_ge(f32x4_abs(clamped), f32x4_splat(6.103_515_6e-5));
    let normal = v128_and(clamped, u32x4_splat(0xffff_e000));
    let sub = f32x4_mul(
        f32x4_trunc(f32x4_mul(clamped, f32x4_splat(16_777_216.0))),
        f32x4_splat(1.0 / 16_777_216.0),
    );
    v128_bitselect(normal, sub, is_normal)
}

#[inline(always)]
fn blend_layer_span(
    dst: &mut [[f32; 4]],
    mask: &[u8],
    fill4: v128,
    one: v128,
    lut: &[f32; 256],
    additive: bool,
) -> u64 {
    let mut drawn = 0u64;
    for (d, &v) in dst.iter_mut().zip(mask) {
        if v == 0 {
            continue;
        }
        drawn += 1;
        let cov = lut[v as usize];
        if !cov.is_finite() {
            continue;
        }
        let c = f16x4_sanitize(f32x4_mul(fill4, f32x4_splat(cov)));
        let k = if additive {
            one
        } else {
            f32x4_sub(one, i32x4_shuffle::<3, 3, 3, 3>(c, c))
        };
        store_f32x4(d, f16x4_sanitize(f32x4_add(c, f32x4_mul(load_f32x4(d), k))));
    }
    drawn
}

pub(super) fn over_mask_layer_row_wasm(
    dst: &mut [[f32; 4]],
    mask: &[u8],
    fill: [f32; 4],
    lut: &[f32; 256],
    additive: bool,
) -> u64 {
    let n = dst.len().min(mask.len());
    if !fill.iter().all(|v| v.is_finite()) {
        return mask[..n].iter().filter(|&&v| v != 0).count() as u64;
    }
    let (fill4, one) = (load_f32x4(&fill), f32x4_splat(1.0));
    let mut drawn = 0u64;
    let (dst_octets, dst_tail) = dst[..n].as_chunks_mut::<8>();
    let (mask_octets, mask_tail) = mask[..n].as_chunks::<8>();
    for (d8, m8) in dst_octets.iter_mut().zip(mask_octets) {
        if u64::from_ne_bytes(*m8) != 0 {
            drawn += blend_layer_span(d8, m8, fill4, one, lut, additive);
        }
    }
    drawn + blend_layer_span(dst_tail, mask_tail, fill4, one, lut, additive)
}

pub(super) fn over_lcd_row_wasm(
    dst: &mut [u8],
    mask_rgb: &[u8],
    fill: [f32; 4],
    channel: &[f32; 256],
    lcd_mean: &[f32; LCD_MEAN_ENTRIES],
) -> u64 {
    let mut drawn = 0u64;
    let (q, one, inv) = (Quant::new(), f32x4_splat(1.0), f32x4_splat(INV_255));
    let (fr, fg, fb) = (
        f32x4_splat(fill[0]),
        f32x4_splat(fill[1]),
        f32x4_splat(fill[2]),
    );
    let fa = f32x4_splat(fill[3]);
    for (p, m) in dst
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .zip(mask_rgb.as_chunks::<12>().0)
    {
        if *m == [0; 12] {
            continue;
        }
        let (kr, kg, kb, ma, n, active) = gather_lcd::<4>(m, channel, lcd_mean);
        drawn += n;
        if !active {
            continue;
        }
        let (vkr, vkg, vkb) = (load_f32x4(&kr), load_f32x4(&kg), load_f32x4(&kb));
        let (sr, sg, sb) = (
            q.steps(f32x4_mul(fr, vkr)),
            q.steps(f32x4_mul(fg, vkg)),
            q.steps(f32x4_mul(fb, vkb)),
        );
        let sa = q.steps(f32x4_mul(fa, load_f32x4(&ma)));
        let keep_r = f32x4_sub(one, f32x4_mul(q.steps(f32x4_mul(fa, vkr)), inv));
        let keep_g = f32x4_sub(one, f32x4_mul(q.steps(f32x4_mul(fa, vkg)), inv));
        let keep_b = f32x4_sub(one, f32x4_mul(q.steps(f32x4_mul(fa, vkb)), inv));
        let keep_a = f32x4_sub(one, f32x4_mul(sa, inv));
        let px = load_u8x16(p);
        let ob = q.blend(sb, f32x4_convert_u32x4(v128_and(px, q.byte)), keep_b);
        let og = q.blend(
            sg,
            f32x4_convert_u32x4(v128_and(u32x4_shr(px, 8), q.byte)),
            keep_g,
        );
        let or = q.blend(
            sr,
            f32x4_convert_u32x4(v128_and(u32x4_shr(px, 16), q.byte)),
            keep_r,
        );
        let oa = q.blend(sa, f32x4_convert_u32x4(u32x4_shr(px, 24)), keep_a);
        let lo = v128_or(ob, i32x4_shl(og, 8));
        let hi = v128_or(i32x4_shl(or, 16), i32x4_shl(oa, 24));
        store_u8x16(p, v128_or(lo, hi));
    }
    drawn
}

#[inline]
pub(super) fn write_opaque_row_wasm(dst: &mut [u8], src: &[[f32; 4]]) {
    let q = Quant::new();
    for (p, s) in dst
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<4>().0)
    {
        store_u8x16(
            p,
            pack_u8x16(s.each_ref().map(|c| q.q_unit(rgba_to_bgra(load_f32x4(c))))),
        );
    }
}

#[inline]
pub(super) fn lerp_row_const_cov_wasm(dst: &mut [u8], src: &[[f32; 4]], cov: f32, keep: f32) {
    let (q, vcov, vkeep) = (Quant::new(), f32x4_splat(cov), f32x4_splat(keep));
    for (p, s) in dst
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<4>().0)
    {
        let d = unpack_u8x16_f32(load_u8x16(p));
        let out = array::from_fn(|i| {
            let sc = q.steps(f32x4_mul(rgba_to_bgra(load_f32x4(&s[i])), vcov));
            q.blend(sc, d[i], vkeep)
        });
        store_u8x16(p, pack_u8x16(out));
    }
}
