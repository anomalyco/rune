//! `aarch64` NEON (4-pixel) row blend kernels.

#![allow(unsafe_code)]

use std::arch::aarch64::*;

use super::MAGIC;
use super::lanes::{INV_255, gather_lcd, gather_mask};
use super::super::raster::LCD_MEAN_ENTRIES;

macro_rules! div255_neon {
    ($prod:expr, $c128:expr) => {{
        let t = vaddq_u16($prod, $c128);
        vshrn_n_u16::<8>(vaddq_u16(t, vshrq_n_u16::<8>(t)))
    }};
}

/// Clamps `$v` to `0.0..=255.0`, mapping `NaN` and `-0.0` to `+0.0` instead of propagating
/// `NaN` through `vmaxq_f32`, matching scalar `q`/`steps` and `x86_64` `_mm_max_ps(x, 0.0)`.
macro_rules! clamp255_neon {
    ($v:expr, $lo:expr, $hi:expr) => {{
        let x = $v;
        let non_neg = vreinterpretq_f32_u32(vandq_u32(vreinterpretq_u32_f32(x), vcgtq_f32(x, $lo)));
        vminq_f32(non_neg, $hi)
    }};
}

macro_rules! steps_neon {
    ($v:expr, $lo:expr, $hi:expr, $magic:expr) => {
        vsubq_f32(vaddq_f32(clamp255_neon!(vmulq_f32($v, $hi), $lo, $hi), $magic), $magic)
    };
}

macro_rules! q_neon {
    ($v:expr, $lo:expr, $hi:expr, $magic:expr, $byte:expr) => {
        vandq_u32(vreinterpretq_u32_f32(vaddq_f32(clamp255_neon!($v, $lo, $hi), $magic)), $byte)
    };
}

macro_rules! blend_ch_neon {
    ($s:expr, $d:expr, $keep:expr, $lo:expr, $hi:expr, $magic:expr, $byte:expr) => {
        vandq_u32(
            vreinterpretq_u32_f32(vaddq_f32(
                clamp255_neon!(vaddq_f32($s, vmulq_f32($d, $keep)), $lo, $hi),
                $magic,
            )),
            $byte,
        )
    };
}

#[inline(always)]
fn blend_quad_neon(p: &mut [u8; 16], r: float32x4_t, g: float32x4_t, b: float32x4_t, a: float32x4_t) {
    // SAFETY: NEON is enabled via `#[cfg(target_feature = "neon")]` and `p` holds 16 bytes.
    unsafe {
        let (lo, hi, magic, one, inv) = (vdupq_n_f32(0.0), vdupq_n_f32(255.0), vdupq_n_f32(MAGIC), vdupq_n_f32(1.0), vdupq_n_f32(INV_255));
        let byte = vdupq_n_u32(0xff);
        let (sr, sg, sb, sa) = (steps_neon!(r, lo, hi, magic), steps_neon!(g, lo, hi, magic), steps_neon!(b, lo, hi, magic), steps_neon!(a, lo, hi, magic));
        let keep = vsubq_f32(one, vmulq_f32(sa, inv));
        let px = vreinterpretq_u32_u8(vld1q_u8(p.as_ptr()));
        let ob = blend_ch_neon!(sb, vcvtq_f32_u32(vandq_u32(px, byte)), keep, lo, hi, magic, byte);
        let og = blend_ch_neon!(sg, vcvtq_f32_u32(vandq_u32(vshrq_n_u32::<8>(px), byte)), keep, lo, hi, magic, byte);
        let or = blend_ch_neon!(sr, vcvtq_f32_u32(vandq_u32(vshrq_n_u32::<16>(px), byte)), keep, lo, hi, magic, byte);
        let oa = blend_ch_neon!(sa, vcvtq_f32_u32(vshrq_n_u32::<24>(px)), keep, lo, hi, magic, byte);
        let packed = vorrq_u32(vorrq_u32(ob, vshlq_n_u32::<8>(og)), vorrq_u32(vshlq_n_u32::<16>(or), vshlq_n_u32::<24>(oa)));
        vst1q_u8(p.as_mut_ptr(), vreinterpretq_u8_u32(packed));
    }
}

pub(super) fn over_row_neon(row: &mut [u8], px: [u8; 4]) {
    // SAFETY: NEON is enabled via `#[cfg(target_feature = "neon")]`; every `p` holds 16 bytes.
    unsafe {
        let c128 = vdupq_n_u16(128);
        let inv = vdupq_n_u16(255u16 - u16::from(px[3]));
        let src = vreinterpretq_u8_u32(vdupq_n_u32(u32::from_ne_bytes(px)));
        for p in row.as_chunks_mut::<16>().0 {
            let d = vld1q_u8(p.as_ptr());
            let lo = div255_neon!(vmulq_u16(vmovl_u8(vget_low_u8(d)), inv), c128);
            let hi = div255_neon!(vmulq_u16(vmovl_u8(vget_high_u8(d)), inv), c128);
            vst1q_u8(p.as_mut_ptr(), vqaddq_u8(src, vcombine_u8(lo, hi)));
        }
    }
}

pub(super) fn over_bgra8_row_neon(dst: &mut [u8], src: &[u8]) {
    const ALPHA_IDX: [u8; 16] = [3, 3, 3, 3, 7, 7, 7, 7, 11, 11, 11, 11, 15, 15, 15, 15];
    // SAFETY: NEON is enabled via `#[cfg(target_feature = "neon")]`; every `d` and `s` holds 16 bytes.
    unsafe {
        let (c128, c255, alpha_idx) = (vdupq_n_u16(128), vdupq_n_u8(255), vld1q_u8(ALPHA_IDX.as_ptr()));
        for (d, s) in dst.as_chunks_mut::<16>().0.iter_mut().zip(src.as_chunks::<16>().0) {
            if *s == [0; 16] { continue; }
            if (s[3] & s[7] & s[11] & s[15]) == 255 { d.copy_from_slice(s); continue; }
            let (sv, dv) = (vld1q_u8(s.as_ptr()), vld1q_u8(d.as_ptr()));
            let inv = vsubq_u8(c255, vqtbl1q_u8(sv, alpha_idx));
            let lo = div255_neon!(vmulq_u16(vmovl_u8(vget_low_u8(dv)), vmovl_u8(vget_low_u8(inv))), c128);
            let hi = div255_neon!(vmulq_u16(vmovl_u8(vget_high_u8(dv)), vmovl_u8(vget_high_u8(inv))), c128);
            vst1q_u8(d.as_mut_ptr(), vqaddq_u8(sv, vcombine_u8(lo, hi)));
        }
    }
}

pub(super) fn over_bgra8_row_by_neon(dst: &mut [u8], src: &[u8], opacity: f32) {
    // SAFETY: NEON is enabled via `#[cfg(target_feature = "neon")]`; every `d` and `s` holds 16 bytes.
    unsafe {
        let (k, byte) = (vdupq_n_f32(opacity / 255.0), vdupq_n_u32(0xff));
        for (d, s) in dst.as_chunks_mut::<16>().0.iter_mut().zip(src.as_chunks::<16>().0) {
            if *s == [0; 16] { continue; }
            let sv = vreinterpretq_u32_u8(vld1q_u8(s.as_ptr()));
            let b = vmulq_f32(vcvtq_f32_u32(vandq_u32(sv, byte)), k);
            let g = vmulq_f32(vcvtq_f32_u32(vandq_u32(vshrq_n_u32::<8>(sv), byte)), k);
            let r = vmulq_f32(vcvtq_f32_u32(vandq_u32(vshrq_n_u32::<16>(sv), byte)), k);
            let a = vmulq_f32(vcvtq_f32_u32(vshrq_n_u32::<24>(sv)), k);
            blend_quad_neon(d, r, g, b, a);
        }
    }
}

pub(super) fn composite_row_by_neon(row: &mut [u8], src: &[[f32; 4]], opacity: f32) {
    // SAFETY: NEON is enabled via `#[cfg(target_feature = "neon")]`; each `s` holds 16 aligned `f32` values.
    unsafe {
        let k = vdupq_n_f32(opacity);
        for (p, s) in row.as_chunks_mut::<16>().0.iter_mut().zip(src.as_chunks::<4>().0) {
            if *s == [[0.0; 4]; 4] { continue; }
            let t = vld4q_f32(s.as_ptr().cast::<f32>());
            blend_quad_neon(p, vmulq_f32(t.0, k), vmulq_f32(t.1, k), vmulq_f32(t.2, k), vmulq_f32(t.3, k));
        }
    }
}

pub(super) fn over_mask_row_neon(dst: &mut [u8], mask: &[u8], fill: [f32; 4], lut: &[f32; 256]) -> u64 {
    let mut drawn = 0u64;
    // SAFETY: NEON is enabled via `#[cfg(target_feature = "neon")]`; `cov` holds 4 aligned floats.
    unsafe {
        let (fr, fg, fb, fa) = (vdupq_n_f32(fill[0]), vdupq_n_f32(fill[1]), vdupq_n_f32(fill[2]), vdupq_n_f32(fill[3]));
        for (p, m) in dst.as_chunks_mut::<16>().0.iter_mut().zip(mask.as_chunks::<4>().0) {
            if *m == [0; 4] { continue; }
            let (cov, n) = gather_mask(m, lut);
            drawn += n;
            let c = vld1q_f32(cov.as_ptr());
            blend_quad_neon(p, vmulq_f32(fr, c), vmulq_f32(fg, c), vmulq_f32(fb, c), vmulq_f32(fa, c));
        }
    }
    drawn
}

pub(super) fn over_lcd_row_neon(
    dst: &mut [u8],
    mask_rgb: &[u8],
    fill: [f32; 4],
    channel: &[f32; 256],
    lcd_mean: &[f32; LCD_MEAN_ENTRIES],
) -> u64 {
    let mut drawn = 0u64;
    // SAFETY: NEON is enabled via `#[cfg(target_feature = "neon")]`; arrays hold 4 aligned floats and `p` holds 16 bytes.
    unsafe {
        let (lo, hi, magic, one, inv) = (vdupq_n_f32(0.0), vdupq_n_f32(255.0), vdupq_n_f32(MAGIC), vdupq_n_f32(1.0), vdupq_n_f32(INV_255));
        let (fr, fg, fb, fa) = (vdupq_n_f32(fill[0]), vdupq_n_f32(fill[1]), vdupq_n_f32(fill[2]), vdupq_n_f32(fill[3]));
        let byte = vdupq_n_u32(0xff);
        for (p, m) in dst.as_chunks_mut::<16>().0.iter_mut().zip(mask_rgb.as_chunks::<12>().0) {
            if *m == [0; 12] { continue; }
            let (kr, kg, kb, ma, n, active) = gather_lcd::<4>(m, channel, lcd_mean);
            drawn += n;
            if !active { continue; }
            let (vkr, vkg, vkb, vma) = (vld1q_f32(kr.as_ptr()), vld1q_f32(kg.as_ptr()), vld1q_f32(kb.as_ptr()), vld1q_f32(ma.as_ptr()));
            let sr = steps_neon!(vmulq_f32(fr, vkr), lo, hi, magic);
            let sg = steps_neon!(vmulq_f32(fg, vkg), lo, hi, magic);
            let sb = steps_neon!(vmulq_f32(fb, vkb), lo, hi, magic);
            let sa = steps_neon!(vmulq_f32(fa, vma), lo, hi, magic);
            let keep_r = vsubq_f32(one, vmulq_f32(steps_neon!(vmulq_f32(fa, vkr), lo, hi, magic), inv));
            let keep_g = vsubq_f32(one, vmulq_f32(steps_neon!(vmulq_f32(fa, vkg), lo, hi, magic), inv));
            let keep_b = vsubq_f32(one, vmulq_f32(steps_neon!(vmulq_f32(fa, vkb), lo, hi, magic), inv));
            let keep_a = vsubq_f32(one, vmulq_f32(sa, inv));
            let px = vreinterpretq_u32_u8(vld1q_u8(p.as_ptr()));
            let ob = blend_ch_neon!(sb, vcvtq_f32_u32(vandq_u32(px, byte)), keep_b, lo, hi, magic, byte);
            let og = blend_ch_neon!(sg, vcvtq_f32_u32(vandq_u32(vshrq_n_u32::<8>(px), byte)), keep_g, lo, hi, magic, byte);
            let or = blend_ch_neon!(sr, vcvtq_f32_u32(vandq_u32(vshrq_n_u32::<16>(px), byte)), keep_r, lo, hi, magic, byte);
            let oa = blend_ch_neon!(sa, vcvtq_f32_u32(vshrq_n_u32::<24>(px)), keep_a, lo, hi, magic, byte);
            let packed = vorrq_u32(vorrq_u32(ob, vshlq_n_u32::<8>(og)), vorrq_u32(vshlq_n_u32::<16>(or), vshlq_n_u32::<24>(oa)));
            vst1q_u8(p.as_mut_ptr(), vreinterpretq_u8_u32(packed));
        }
    }
    drawn
}

#[inline]
pub(super) fn write_opaque_row_neon(dst: &mut [u8], src: &[[f32; 4]]) {
    // SAFETY: NEON is enabled via `#[cfg(target_feature = "neon")]`; each `p` holds 16 bytes and each `s` holds 16 contiguous `f32` values.
    unsafe {
        let (lo, hi, magic, byte) =
            (vdupq_n_f32(0.0), vdupq_n_f32(255.0), vdupq_n_f32(MAGIC), vdupq_n_u32(0xff));
        for (p, s) in dst.as_chunks_mut::<16>().0.iter_mut().zip(src.as_chunks::<4>().0) {
            let t = vld4q_f32(s.as_ptr().cast::<f32>());
            let ob = q_neon!(vmulq_f32(t.2, hi), lo, hi, magic, byte);
            let og = q_neon!(vmulq_f32(t.1, hi), lo, hi, magic, byte);
            let or = q_neon!(vmulq_f32(t.0, hi), lo, hi, magic, byte);
            let oa = q_neon!(vmulq_f32(t.3, hi), lo, hi, magic, byte);
            let packed = vorrq_u32(vorrq_u32(ob, vshlq_n_u32::<8>(og)), vorrq_u32(vshlq_n_u32::<16>(or), vshlq_n_u32::<24>(oa)));
            vst1q_u8(p.as_mut_ptr(), vreinterpretq_u8_u32(packed));
        }
    }
}

#[inline]
pub(super) fn lerp_row_const_cov_neon(dst: &mut [u8], src: &[[f32; 4]], cov: f32, keep: f32) {
    // SAFETY: NEON is enabled via `#[cfg(target_feature = "neon")]`; each `p` holds 16 bytes and each `s` holds 16 contiguous `f32` values.
    unsafe {
        let (lo, hi, magic) = (vdupq_n_f32(0.0), vdupq_n_f32(255.0), vdupq_n_f32(MAGIC));
        let (vcov, vkeep, byte) = (vdupq_n_f32(cov), vdupq_n_f32(keep), vdupq_n_u32(0xff));
        for (p, s) in dst.as_chunks_mut::<16>().0.iter_mut().zip(src.as_chunks::<4>().0) {
            let t = vld4q_f32(s.as_ptr().cast::<f32>());
            let sb = steps_neon!(vmulq_f32(t.2, vcov), lo, hi, magic);
            let sg = steps_neon!(vmulq_f32(t.1, vcov), lo, hi, magic);
            let sr = steps_neon!(vmulq_f32(t.0, vcov), lo, hi, magic);
            let sa = steps_neon!(vmulq_f32(t.3, vcov), lo, hi, magic);
            let px = vreinterpretq_u32_u8(vld1q_u8(p.as_ptr()));
            let ob = blend_ch_neon!(sb, vcvtq_f32_u32(vandq_u32(px, byte)), vkeep, lo, hi, magic, byte);
            let og = blend_ch_neon!(sg, vcvtq_f32_u32(vandq_u32(vshrq_n_u32::<8>(px), byte)), vkeep, lo, hi, magic, byte);
            let or = blend_ch_neon!(sr, vcvtq_f32_u32(vandq_u32(vshrq_n_u32::<16>(px), byte)), vkeep, lo, hi, magic, byte);
            let oa = blend_ch_neon!(sa, vcvtq_f32_u32(vshrq_n_u32::<24>(px)), vkeep, lo, hi, magic, byte);
            let packed = vorrq_u32(vorrq_u32(ob, vshlq_n_u32::<8>(og)), vorrq_u32(vshlq_n_u32::<16>(or), vshlq_n_u32::<24>(oa)));
            vst1q_u8(p.as_mut_ptr(), vreinterpretq_u8_u32(packed));
        }
    }
}