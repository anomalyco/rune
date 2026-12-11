//! `x86_64` SSE2 (4-pixel) and AVX2 (8-pixel) row blend kernels.

#![allow(unsafe_code)]

use std::arch::x86_64::*;

use super::MAGIC;
use super::lanes::{INV_255, gather_lcd, gather_mask};
use super::super::raster::LCD_MEAN_ENTRIES;

macro_rules! div255_sse2 {
    ($prod:expr, $c128:expr) => {{
        let t = _mm_add_epi16($prod, $c128);
        _mm_srli_epi16::<8>(_mm_add_epi16(t, _mm_srli_epi16::<8>(t)))
    }};
}

macro_rules! steps_sse2 {
    ($v:expr, $lo:expr, $hi:expr, $magic:expr) => {
        _mm_sub_ps(_mm_add_ps(_mm_min_ps(_mm_max_ps(_mm_mul_ps($v, $hi), $lo), $hi), $magic), $magic)
    };
}

macro_rules! blend_ch_sse2 {
    ($s:expr, $d:expr, $keep:expr, $lo:expr, $hi:expr, $magic:expr, $byte:expr) => {
        _mm_and_si128(
            _mm_castps_si128(_mm_add_ps(
                _mm_min_ps(_mm_max_ps(_mm_add_ps($s, _mm_mul_ps($d, $keep)), $lo), $hi),
                $magic,
            )),
            $byte,
        )
    };
}

macro_rules! div255_avx2 {
    ($prod:expr, $c128:expr) => {{
        let t = _mm256_add_epi16($prod, $c128);
        _mm256_srli_epi16::<8>(_mm256_add_epi16(t, _mm256_srli_epi16::<8>(t)))
    }};
}

macro_rules! steps_avx2 {
    ($v:expr, $lo:expr, $hi:expr, $magic:expr) => {
        _mm256_sub_ps(_mm256_add_ps(_mm256_min_ps(_mm256_max_ps(_mm256_mul_ps($v, $hi), $lo), $hi), $magic), $magic)
    };
}

macro_rules! blend_ch_avx2 {
    ($s:expr, $d:expr, $keep:expr, $lo:expr, $hi:expr, $magic:expr, $byte:expr) => {
        _mm256_and_si256(
            _mm256_castps_si256(_mm256_add_ps(
                _mm256_min_ps(_mm256_max_ps(_mm256_add_ps($s, _mm256_mul_ps($d, $keep)), $lo), $hi),
                $magic,
            )),
            $byte,
        )
    };
}

#[inline(always)]
fn blend_quad_sse2(p: &mut [u8; 16], r: __m128, g: __m128, b: __m128, a: __m128) {
    // SAFETY: SSE2 is baseline on x86_64 and `p` is a 16-byte mutable array.
    unsafe {
        let (lo, hi, magic, one, inv) = (_mm_setzero_ps(), _mm_set1_ps(255.0), _mm_set1_ps(MAGIC), _mm_set1_ps(1.0), _mm_set1_ps(INV_255));
        let byte = _mm_set1_epi32(0xff);
        let (sr, sg, sb, sa) = (steps_sse2!(r, lo, hi, magic), steps_sse2!(g, lo, hi, magic), steps_sse2!(b, lo, hi, magic), steps_sse2!(a, lo, hi, magic));
        let keep = _mm_sub_ps(one, _mm_mul_ps(sa, inv));
        let px = _mm_loadu_si128(p.as_ptr().cast::<__m128i>());
        let ob = blend_ch_sse2!(sb, _mm_cvtepi32_ps(_mm_and_si128(px, byte)), keep, lo, hi, magic, byte);
        let og = blend_ch_sse2!(sg, _mm_cvtepi32_ps(_mm_and_si128(_mm_srli_epi32::<8>(px), byte)), keep, lo, hi, magic, byte);
        let or = blend_ch_sse2!(sr, _mm_cvtepi32_ps(_mm_and_si128(_mm_srli_epi32::<16>(px), byte)), keep, lo, hi, magic, byte);
        let oa = blend_ch_sse2!(sa, _mm_cvtepi32_ps(_mm_srli_epi32::<24>(px)), keep, lo, hi, magic, byte);
        let packed = _mm_or_si128(_mm_or_si128(ob, _mm_slli_epi32::<8>(og)), _mm_or_si128(_mm_slli_epi32::<16>(or), _mm_slli_epi32::<24>(oa)));
        _mm_storeu_si128(p.as_mut_ptr().cast::<__m128i>(), packed);
    }
}

pub(super) fn over_row_sse2(row: &mut [u8], px: [u8; 4]) {
    // SAFETY: SSE2 is baseline on x86_64; every chunk `p` is a 16-byte mutable array.
    unsafe {
        let (zero, c128) = (_mm_setzero_si128(), _mm_set1_epi16(128));
        let inv = _mm_set1_epi16((255u16 - u16::from(px[3])) as i16);
        let src = _mm_set1_epi32(i32::from_ne_bytes(px));
        for p in row.as_chunks_mut::<16>().0 {
            let d = _mm_loadu_si128(p.as_ptr().cast::<__m128i>());
            let lo = div255_sse2!(_mm_mullo_epi16(_mm_unpacklo_epi8(d, zero), inv), c128);
            let hi = div255_sse2!(_mm_mullo_epi16(_mm_unpackhi_epi8(d, zero), inv), c128);
            _mm_storeu_si128(p.as_mut_ptr().cast::<__m128i>(), _mm_adds_epu8(src, _mm_packus_epi16(lo, hi)));
        }
    }
}

pub(super) fn over_bgra8_row_sse2(dst: &mut [u8], src: &[u8]) {
    // SAFETY: SSE2 is baseline on x86_64; every `d` and `s` is a 16-byte array.
    unsafe {
        let (zero, c128, c255) = (_mm_setzero_si128(), _mm_set1_epi16(128), _mm_set1_epi16(255));
        for (d, s) in dst.as_chunks_mut::<16>().0.iter_mut().zip(src.as_chunks::<16>().0) {
            if *s == [0; 16] { continue; }
            if (s[3] & s[7] & s[11] & s[15]) == 255 { d.copy_from_slice(s); continue; }
            let sv = _mm_loadu_si128(s.as_ptr().cast::<__m128i>());
            let dv = _mm_loadu_si128(d.as_ptr().cast::<__m128i>());
            let (s_lo, s_hi) = (_mm_unpacklo_epi8(sv, zero), _mm_unpackhi_epi8(sv, zero));
            let a_lo = _mm_shufflehi_epi16::<0xff>(_mm_shufflelo_epi16::<0xff>(s_lo));
            let a_hi = _mm_shufflehi_epi16::<0xff>(_mm_shufflelo_epi16::<0xff>(s_hi));
            let lo = div255_sse2!(_mm_mullo_epi16(_mm_unpacklo_epi8(dv, zero), _mm_sub_epi16(c255, a_lo)), c128);
            let hi = div255_sse2!(_mm_mullo_epi16(_mm_unpackhi_epi8(dv, zero), _mm_sub_epi16(c255, a_hi)), c128);
            _mm_storeu_si128(d.as_mut_ptr().cast::<__m128i>(), _mm_adds_epu8(sv, _mm_packus_epi16(lo, hi)));
        }
    }
}

pub(super) fn over_bgra8_row_by_sse2(dst: &mut [u8], src: &[u8], opacity: f32) {
    // SAFETY: SSE2 is baseline on x86_64; every `d` and `s` is a 16-byte array.
    unsafe {
        let (k, byte) = (_mm_set1_ps(opacity / 255.0), _mm_set1_epi32(0xff));
        for (d, s) in dst.as_chunks_mut::<16>().0.iter_mut().zip(src.as_chunks::<16>().0) {
            if *s == [0; 16] { continue; }
            let sv = _mm_loadu_si128(s.as_ptr().cast::<__m128i>());
            let b = _mm_mul_ps(_mm_cvtepi32_ps(_mm_and_si128(sv, byte)), k);
            let g = _mm_mul_ps(_mm_cvtepi32_ps(_mm_and_si128(_mm_srli_epi32::<8>(sv), byte)), k);
            let r = _mm_mul_ps(_mm_cvtepi32_ps(_mm_and_si128(_mm_srli_epi32::<16>(sv), byte)), k);
            let a = _mm_mul_ps(_mm_cvtepi32_ps(_mm_srli_epi32::<24>(sv)), k);
            blend_quad_sse2(d, r, g, b, a);
        }
    }
}

pub(super) fn composite_row_by_sse2(row: &mut [u8], src: &[[f32; 4]], opacity: f32) {
    // SAFETY: SSE2 is baseline on x86_64; each `p` is 16 bytes and each `s` has four `[f32; 4]` texels.
    unsafe {
        let k = _mm_set1_ps(opacity);
        for (p, s) in row.as_chunks_mut::<16>().0.iter_mut().zip(src.as_chunks::<4>().0) {
            if *s == [[0.0; 4]; 4] { continue; }
            let mut t0 = _mm_mul_ps(_mm_loadu_ps(s[0].as_ptr()), k);
            let mut t1 = _mm_mul_ps(_mm_loadu_ps(s[1].as_ptr()), k);
            let mut t2 = _mm_mul_ps(_mm_loadu_ps(s[2].as_ptr()), k);
            let mut t3 = _mm_mul_ps(_mm_loadu_ps(s[3].as_ptr()), k);
            _MM_TRANSPOSE4_PS(&mut t0, &mut t1, &mut t2, &mut t3);
            blend_quad_sse2(p, t0, t1, t2, t3);
        }
    }
}

pub(super) fn over_mask_row_sse2(dst: &mut [u8], mask: &[u8], fill: [f32; 4], lut: &[f32; 256]) -> u64 {
    let mut drawn = 0u64;
    // SAFETY: SSE2 is baseline on x86_64; `cov` holds 4 floats and each `p` is 16 bytes.
    unsafe {
        let (fr, fg, fb, fa) = (_mm_set1_ps(fill[0]), _mm_set1_ps(fill[1]), _mm_set1_ps(fill[2]), _mm_set1_ps(fill[3]));
        for (p, m) in dst.as_chunks_mut::<16>().0.iter_mut().zip(mask.as_chunks::<4>().0) {
            if *m == [0; 4] { continue; }
            let (cov, n) = gather_mask(m, lut);
            drawn += n;
            let c = _mm_loadu_ps(cov.as_ptr());
            blend_quad_sse2(p, _mm_mul_ps(fr, c), _mm_mul_ps(fg, c), _mm_mul_ps(fb, c), _mm_mul_ps(fa, c));
        }
    }
    drawn
}

pub(super) fn over_lcd_row_sse2(
    dst: &mut [u8],
    mask_rgb: &[u8],
    fill: [f32; 4],
    channel: &[f32; 256],
    lcd_mean: &[f32; LCD_MEAN_ENTRIES],
) -> u64 {
    let mut drawn = 0u64;
    // SAFETY: SSE2 is baseline on x86_64; arrays hold 4 floats and each `p` holds 16 bytes.
    unsafe {
        let (lo, hi, magic, one, inv) = (_mm_setzero_ps(), _mm_set1_ps(255.0), _mm_set1_ps(MAGIC), _mm_set1_ps(1.0), _mm_set1_ps(INV_255));
        let (fr, fg, fb, fa) = (_mm_set1_ps(fill[0]), _mm_set1_ps(fill[1]), _mm_set1_ps(fill[2]), _mm_set1_ps(fill[3]));
        let byte = _mm_set1_epi32(0xff);
        for (p, m) in dst.as_chunks_mut::<16>().0.iter_mut().zip(mask_rgb.as_chunks::<12>().0) {
            if *m == [0; 12] { continue; }
            let (kr, kg, kb, ma, n, active) = gather_lcd::<4>(m, channel, lcd_mean);
            drawn += n;
            if !active { continue; }
            let (vkr, vkg, vkb, vma) = (_mm_loadu_ps(kr.as_ptr()), _mm_loadu_ps(kg.as_ptr()), _mm_loadu_ps(kb.as_ptr()), _mm_loadu_ps(ma.as_ptr()));
            let sr = steps_sse2!(_mm_mul_ps(fr, vkr), lo, hi, magic);
            let sg = steps_sse2!(_mm_mul_ps(fg, vkg), lo, hi, magic);
            let sb = steps_sse2!(_mm_mul_ps(fb, vkb), lo, hi, magic);
            let sa = steps_sse2!(_mm_mul_ps(fa, vma), lo, hi, magic);
            let keep_r = _mm_sub_ps(one, _mm_mul_ps(steps_sse2!(_mm_mul_ps(fa, vkr), lo, hi, magic), inv));
            let keep_g = _mm_sub_ps(one, _mm_mul_ps(steps_sse2!(_mm_mul_ps(fa, vkg), lo, hi, magic), inv));
            let keep_b = _mm_sub_ps(one, _mm_mul_ps(steps_sse2!(_mm_mul_ps(fa, vkb), lo, hi, magic), inv));
            let keep_a = _mm_sub_ps(one, _mm_mul_ps(sa, inv));
            let px = _mm_loadu_si128(p.as_ptr().cast::<__m128i>());
            let ob = blend_ch_sse2!(sb, _mm_cvtepi32_ps(_mm_and_si128(px, byte)), keep_b, lo, hi, magic, byte);
            let og = blend_ch_sse2!(sg, _mm_cvtepi32_ps(_mm_and_si128(_mm_srli_epi32::<8>(px), byte)), keep_g, lo, hi, magic, byte);
            let or = blend_ch_sse2!(sr, _mm_cvtepi32_ps(_mm_and_si128(_mm_srli_epi32::<16>(px), byte)), keep_r, lo, hi, magic, byte);
            let oa = blend_ch_sse2!(sa, _mm_cvtepi32_ps(_mm_srli_epi32::<24>(px)), keep_a, lo, hi, magic, byte);
            let packed = _mm_or_si128(_mm_or_si128(ob, _mm_slli_epi32::<8>(og)), _mm_or_si128(_mm_slli_epi32::<16>(or), _mm_slli_epi32::<24>(oa)));
            _mm_storeu_si128(p.as_mut_ptr().cast::<__m128i>(), packed);
        }
    }
    drawn
}

#[target_feature(enable = "avx2")]
#[inline]
unsafe fn blend_octet_avx2(p: &mut [u8; 32], r: __m256, g: __m256, b: __m256, a: __m256) {
    // SAFETY: Caller verified AVX2 support and `p` is a 32-byte mutable array.
    unsafe {
        let (lo, hi, magic, one, inv) = (_mm256_setzero_ps(), _mm256_set1_ps(255.0), _mm256_set1_ps(MAGIC), _mm256_set1_ps(1.0), _mm256_set1_ps(INV_255));
        let byte = _mm256_set1_epi32(0xff);
        let (sr, sg, sb, sa) = (steps_avx2!(r, lo, hi, magic), steps_avx2!(g, lo, hi, magic), steps_avx2!(b, lo, hi, magic), steps_avx2!(a, lo, hi, magic));
        let keep = _mm256_sub_ps(one, _mm256_mul_ps(sa, inv));
        let px = _mm256_loadu_si256(p.as_ptr().cast::<__m256i>());
        let ob = blend_ch_avx2!(sb, _mm256_cvtepi32_ps(_mm256_and_si256(px, byte)), keep, lo, hi, magic, byte);
        let og = blend_ch_avx2!(sg, _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32::<8>(px), byte)), keep, lo, hi, magic, byte);
        let or = blend_ch_avx2!(sr, _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32::<16>(px), byte)), keep, lo, hi, magic, byte);
        let oa = blend_ch_avx2!(sa, _mm256_cvtepi32_ps(_mm256_srli_epi32::<24>(px)), keep, lo, hi, magic, byte);
        let packed = _mm256_or_si256(_mm256_or_si256(ob, _mm256_slli_epi32::<8>(og)), _mm256_or_si256(_mm256_slli_epi32::<16>(or), _mm256_slli_epi32::<24>(oa)));
        _mm256_storeu_si256(p.as_mut_ptr().cast::<__m256i>(), packed);
    }
}

#[target_feature(enable = "avx2")]
pub(super) unsafe fn over_row_avx2(row: &mut [u8], px: [u8; 4]) {
    // SAFETY: Caller verified AVX2 support; every chunk `p` is a 32-byte mutable array.
    unsafe {
        let (zero, c128) = (_mm256_setzero_si256(), _mm256_set1_epi16(128));
        let inv = _mm256_set1_epi16((255u16 - u16::from(px[3])) as i16);
        let src = _mm256_set1_epi32(i32::from_ne_bytes(px));
        for p in row.as_chunks_mut::<32>().0 {
            let d = _mm256_loadu_si256(p.as_ptr().cast::<__m256i>());
            let lo = div255_avx2!(_mm256_mullo_epi16(_mm256_unpacklo_epi8(d, zero), inv), c128);
            let hi = div255_avx2!(_mm256_mullo_epi16(_mm256_unpackhi_epi8(d, zero), inv), c128);
            _mm256_storeu_si256(p.as_mut_ptr().cast::<__m256i>(), _mm256_adds_epu8(src, _mm256_packus_epi16(lo, hi)));
        }
    }
}

#[target_feature(enable = "avx2")]
pub(super) unsafe fn over_bgra8_row_avx2(dst: &mut [u8], src: &[u8]) {
    // SAFETY: Caller verified AVX2 support; every `d` and `s` is a 32-byte array.
    unsafe {
        let (zero, c128, c255) = (_mm256_setzero_si256(), _mm256_set1_epi16(128), _mm256_set1_epi16(255));
        for (d, s) in dst.as_chunks_mut::<32>().0.iter_mut().zip(src.as_chunks::<32>().0) {
            if *s == [0; 32] { continue; }
            if (s[3] & s[7] & s[11] & s[15] & s[19] & s[23] & s[27] & s[31]) == 255 { d.copy_from_slice(s); continue; }
            let sv = _mm256_loadu_si256(s.as_ptr().cast::<__m256i>());
            let dv = _mm256_loadu_si256(d.as_ptr().cast::<__m256i>());
            let (s_lo, s_hi) = (_mm256_unpacklo_epi8(sv, zero), _mm256_unpackhi_epi8(sv, zero));
            let a_lo = _mm256_shufflehi_epi16::<0xff>(_mm256_shufflelo_epi16::<0xff>(s_lo));
            let a_hi = _mm256_shufflehi_epi16::<0xff>(_mm256_shufflelo_epi16::<0xff>(s_hi));
            let lo = div255_avx2!(_mm256_mullo_epi16(_mm256_unpacklo_epi8(dv, zero), _mm256_sub_epi16(c255, a_lo)), c128);
            let hi = div255_avx2!(_mm256_mullo_epi16(_mm256_unpackhi_epi8(dv, zero), _mm256_sub_epi16(c255, a_hi)), c128);
            _mm256_storeu_si256(d.as_mut_ptr().cast::<__m256i>(), _mm256_adds_epu8(sv, _mm256_packus_epi16(lo, hi)));
        }
    }
}

#[target_feature(enable = "avx2")]
pub(super) unsafe fn over_bgra8_row_by_avx2(dst: &mut [u8], src: &[u8], opacity: f32) {
    // SAFETY: Caller verified AVX2 support; every `d` and `s` is a 32-byte array.
    unsafe {
        let (k, byte) = (_mm256_set1_ps(opacity / 255.0), _mm256_set1_epi32(0xff));
        for (d, s) in dst.as_chunks_mut::<32>().0.iter_mut().zip(src.as_chunks::<32>().0) {
            if *s == [0; 32] { continue; }
            let sv = _mm256_loadu_si256(s.as_ptr().cast::<__m256i>());
            let b = _mm256_mul_ps(_mm256_cvtepi32_ps(_mm256_and_si256(sv, byte)), k);
            let g = _mm256_mul_ps(_mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32::<8>(sv), byte)), k);
            let r = _mm256_mul_ps(_mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32::<16>(sv), byte)), k);
            let a = _mm256_mul_ps(_mm256_cvtepi32_ps(_mm256_srli_epi32::<24>(sv)), k);
            blend_octet_avx2(d, r, g, b, a);
        }
    }
}

#[target_feature(enable = "avx2")]
pub(super) unsafe fn composite_row_by_avx2(row: &mut [u8], src: &[[f32; 4]], opacity: f32) {
    // SAFETY: Caller verified AVX2 support; each `p` is 32 bytes and each `s` has eight `[f32; 4]` texels.
    unsafe {
        let k = _mm_set1_ps(opacity);
        for (p, s) in row.as_chunks_mut::<32>().0.iter_mut().zip(src.as_chunks::<8>().0) {
            if *s == [[0.0; 4]; 8] { continue; }
            let mut l0 = _mm_mul_ps(_mm_loadu_ps(s[0].as_ptr()), k);
            let mut l1 = _mm_mul_ps(_mm_loadu_ps(s[1].as_ptr()), k);
            let mut l2 = _mm_mul_ps(_mm_loadu_ps(s[2].as_ptr()), k);
            let mut l3 = _mm_mul_ps(_mm_loadu_ps(s[3].as_ptr()), k);
            _MM_TRANSPOSE4_PS(&mut l0, &mut l1, &mut l2, &mut l3);
            let mut h0 = _mm_mul_ps(_mm_loadu_ps(s[4].as_ptr()), k);
            let mut h1 = _mm_mul_ps(_mm_loadu_ps(s[5].as_ptr()), k);
            let mut h2 = _mm_mul_ps(_mm_loadu_ps(s[6].as_ptr()), k);
            let mut h3 = _mm_mul_ps(_mm_loadu_ps(s[7].as_ptr()), k);
            _MM_TRANSPOSE4_PS(&mut h0, &mut h1, &mut h2, &mut h3);
            let r = _mm256_insertf128_ps::<1>(_mm256_castps128_ps256(l0), h0);
            let g = _mm256_insertf128_ps::<1>(_mm256_castps128_ps256(l1), h1);
            let b = _mm256_insertf128_ps::<1>(_mm256_castps128_ps256(l2), h2);
            let a = _mm256_insertf128_ps::<1>(_mm256_castps128_ps256(l3), h3);
            blend_octet_avx2(p, r, g, b, a);
        }
    }
}

#[target_feature(enable = "avx2")]
pub(super) unsafe fn over_mask_row_avx2(dst: &mut [u8], mask: &[u8], fill: [f32; 4], lut: &[f32; 256]) -> u64 {
    let mut drawn = 0u64;
    // SAFETY: Caller verified AVX2 support; `cov` holds 8 floats and each `p` holds 32 bytes.
    unsafe {
        let (fr, fg, fb, fa) = (_mm256_set1_ps(fill[0]), _mm256_set1_ps(fill[1]), _mm256_set1_ps(fill[2]), _mm256_set1_ps(fill[3]));
        for (p, m) in dst.as_chunks_mut::<32>().0.iter_mut().zip(mask.as_chunks::<8>().0) {
            if *m == [0; 8] { continue; }
            let (cov, n) = gather_mask(m, lut);
            drawn += n;
            let c = _mm256_loadu_ps(cov.as_ptr());
            blend_octet_avx2(p, _mm256_mul_ps(fr, c), _mm256_mul_ps(fg, c), _mm256_mul_ps(fb, c), _mm256_mul_ps(fa, c));
        }
    }
    drawn
}

#[target_feature(enable = "avx2")]
pub(super) unsafe fn over_lcd_row_avx2(
    dst: &mut [u8],
    mask_rgb: &[u8],
    fill: [f32; 4],
    channel: &[f32; 256],
    lcd_mean: &[f32; LCD_MEAN_ENTRIES],
) -> u64 {
    let mut drawn = 0u64;
    // SAFETY: Caller verified AVX2 support; arrays hold 8 floats and each `p` holds 32 bytes.
    unsafe {
        let (lo, hi, magic, one, inv) = (_mm256_setzero_ps(), _mm256_set1_ps(255.0), _mm256_set1_ps(MAGIC), _mm256_set1_ps(1.0), _mm256_set1_ps(INV_255));
        let (fr, fg, fb, fa) = (_mm256_set1_ps(fill[0]), _mm256_set1_ps(fill[1]), _mm256_set1_ps(fill[2]), _mm256_set1_ps(fill[3]));
        let byte = _mm256_set1_epi32(0xff);
        for (p, m) in dst.as_chunks_mut::<32>().0.iter_mut().zip(mask_rgb.as_chunks::<24>().0) {
            if *m == [0; 24] { continue; }
            let (kr, kg, kb, ma, n, active) = gather_lcd::<8>(m, channel, lcd_mean);
            drawn += n;
            if !active { continue; }
            let (vkr, vkg, vkb, vma) = (_mm256_loadu_ps(kr.as_ptr()), _mm256_loadu_ps(kg.as_ptr()), _mm256_loadu_ps(kb.as_ptr()), _mm256_loadu_ps(ma.as_ptr()));
            let sr = steps_avx2!(_mm256_mul_ps(fr, vkr), lo, hi, magic);
            let sg = steps_avx2!(_mm256_mul_ps(fg, vkg), lo, hi, magic);
            let sb = steps_avx2!(_mm256_mul_ps(fb, vkb), lo, hi, magic);
            let sa = steps_avx2!(_mm256_mul_ps(fa, vma), lo, hi, magic);
            let keep_r = _mm256_sub_ps(one, _mm256_mul_ps(steps_avx2!(_mm256_mul_ps(fa, vkr), lo, hi, magic), inv));
            let keep_g = _mm256_sub_ps(one, _mm256_mul_ps(steps_avx2!(_mm256_mul_ps(fa, vkg), lo, hi, magic), inv));
            let keep_b = _mm256_sub_ps(one, _mm256_mul_ps(steps_avx2!(_mm256_mul_ps(fa, vkb), lo, hi, magic), inv));
            let keep_a = _mm256_sub_ps(one, _mm256_mul_ps(sa, inv));
            let px = _mm256_loadu_si256(p.as_ptr().cast::<__m256i>());
            let ob = blend_ch_avx2!(sb, _mm256_cvtepi32_ps(_mm256_and_si256(px, byte)), keep_b, lo, hi, magic, byte);
            let og = blend_ch_avx2!(sg, _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32::<8>(px), byte)), keep_g, lo, hi, magic, byte);
            let or = blend_ch_avx2!(sr, _mm256_cvtepi32_ps(_mm256_and_si256(_mm256_srli_epi32::<16>(px), byte)), keep_r, lo, hi, magic, byte);
            let oa = blend_ch_avx2!(sa, _mm256_cvtepi32_ps(_mm256_srli_epi32::<24>(px)), keep_a, lo, hi, magic, byte);
            let packed = _mm256_or_si256(_mm256_or_si256(ob, _mm256_slli_epi32::<8>(og)), _mm256_or_si256(_mm256_slli_epi32::<16>(or), _mm256_slli_epi32::<24>(oa)));
            _mm256_storeu_si256(p.as_mut_ptr().cast::<__m256i>(), packed);
        }
    }
    drawn
}