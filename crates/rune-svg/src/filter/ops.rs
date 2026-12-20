//! SVG filter pixel operations: sRGB <-> linearRGB conversion, `feOffset`, `feFlood`,
//! `feColorMatrix`, `feBlend`, `feComposite`, and `feMerge`.

use std::sync::OnceLock;

use crate::blit::pixmap::{BlendMode, Pixmap, blend_mode_pixel, premul_rgba, src_over_pixel};
use crate::compile::{ColorMatrixOp, CompositeOp};
use crate::limits::SvgError;

use super::blur::{checked_rgba_len, try_alloc_capacity, try_alloc_zeroed, try_clone_slice};

/// Number of entries in a packed triangular `(a, c <= a)` table for `a in 0..=255`.
const TRI_LUT_LEN: usize = 256 * 257 / 2;

#[inline]
fn premul_pixmap(width: u32, height: u32, data: Vec<u8>) -> Result<Pixmap, SvgError> {
    Pixmap::from_premul_vec(width, height, data)
        .ok_or_else(|| SvgError::new("SVG filter buffer size mismatch"))
}

#[inline]
fn tri_lut_row(a: u8) -> usize {
    let au = usize::from(a);
    au * (au + 1) / 2
}

#[inline]
fn srgb_to_lin_channel(c: u8, a: u8) -> u8 {
    let af = f32::from(a) / 255.0;
    let inv_a = 1.0 / af;
    let s = (f32::from(c) / 255.0 * inv_a).clamp(0.0, 1.0);
    let lin = srgb_to_lin_f32(s);
    ((lin * af).clamp(0.0, 1.0) * 255.0).round() as u8
}

#[inline]
fn lin_to_srgb_channel(c: u8, a: u8) -> u8 {
    let af = f32::from(a) / 255.0;
    let inv_a = 1.0 / af;
    let lin = (f32::from(c) / 255.0 * inv_a).clamp(0.0, 1.0);
    let s = lin_to_srgb_f32(lin);
    ((s * af).clamp(0.0, 1.0) * 255.0).round() as u8
}

fn build_premul_lut(channel_fn: fn(u8, u8) -> u8) -> Box<[u8; TRI_LUT_LEN]> {
    let mut lut = vec![0u8; TRI_LUT_LEN];
    for a in 1..=255u8 {
        let row = tri_lut_row(a);
        for c in 0..=a {
            lut[row + usize::from(c)] = channel_fn(c, a);
        }
    }
    Box::<[u8; TRI_LUT_LEN]>::try_from(lut.into_boxed_slice())
        .expect("triangular LUT length matches TRI_LUT_LEN")
}

fn srgb_to_lin_opaque() -> &'static [u8; 256] {
    static LUT: OnceLock<[u8; 256]> = OnceLock::new();
    LUT.get_or_init(|| std::array::from_fn(|c| srgb_to_lin_channel(c as u8, 255)))
}

fn lin_to_srgb_opaque() -> &'static [u8; 256] {
    static LUT: OnceLock<[u8; 256]> = OnceLock::new();
    LUT.get_or_init(|| std::array::from_fn(|c| lin_to_srgb_channel(c as u8, 255)))
}

fn srgb_to_lin_premul() -> &'static [u8; TRI_LUT_LEN] {
    static LUT: OnceLock<Box<[u8; TRI_LUT_LEN]>> = OnceLock::new();
    LUT.get_or_init(|| build_premul_lut(srgb_to_lin_channel))
}

fn lin_to_srgb_premul() -> &'static [u8; TRI_LUT_LEN] {
    static LUT: OnceLock<Box<[u8; TRI_LUT_LEN]>> = OnceLock::new();
    LUT.get_or_init(|| build_premul_lut(lin_to_srgb_channel))
}

#[inline]
fn map_premul_pixmap(
    pm: &Pixmap,
    opaque: &[u8; 256],
    premul_init: fn() -> &'static [u8; TRI_LUT_LEN],
    channel_fn: fn(u8, u8) -> u8,
) -> Result<Pixmap, SvgError> {
    let src_bytes = pm.data();
    let mut data = try_alloc_capacity(src_bytes.len())?;
    let mut premul: Option<&'static [u8; TRI_LUT_LEN]> = None;
    for src in src_bytes.chunks_exact(4) {
        let a = src[3];
        if a == 255 {
            data.extend_from_slice(&[
                opaque[usize::from(src[0])],
                opaque[usize::from(src[1])],
                opaque[usize::from(src[2])],
                255,
            ]);
        } else if a == 0 {
            data.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            let r = src[0];
            let g = src[1];
            let b = src[2];
            if r.max(g).max(b) <= a {
                let table = *premul.get_or_insert_with(premul_init);
                let row = tri_lut_row(a);
                let row_slice = &table[row..=row + usize::from(a)];
                data.extend_from_slice(&[
                    row_slice[usize::from(r)],
                    row_slice[usize::from(g)],
                    row_slice[usize::from(b)],
                    a,
                ]);
            } else {
                // Out-of-gamut premultiplied input (`c > a`): fall back to the exact formula so
                // every `(a, c)` pair stays bit-identical across all `libm` implementations.
                data.extend_from_slice(&[channel_fn(r, a), channel_fn(g, a), channel_fn(b, a), a]);
            }
        }
    }
    premul_pixmap(pm.width(), pm.height(), data)
}

/// Extracts the `SourceAlpha` premultiplied pixmap (`[0, 0, 0, a]`).
pub(crate) fn source_alpha(src: &Pixmap) -> Result<Pixmap, SvgError> {
    let mut data = try_alloc_zeroed(src.data().len())?;
    for (dst, s) in data.chunks_exact_mut(4).zip(src.data().chunks_exact(4)) {
        dst[3] = s[3];
    }
    premul_pixmap(src.width(), src.height(), data)
}

/// Converts a premultiplied sRGB pixmap to premultiplied linear-RGB (8-bit quantized).
pub(crate) fn srgb_to_linear_pixmap(pm: &Pixmap) -> Result<Pixmap, SvgError> {
    map_premul_pixmap(pm, srgb_to_lin_opaque(), srgb_to_lin_premul, srgb_to_lin_channel)
}

/// Converts a premultiplied linear-RGB pixmap back to premultiplied sRGB.
pub(crate) fn linear_to_srgb_pixmap(pm: &Pixmap) -> Result<Pixmap, SvgError> {
    map_premul_pixmap(pm, lin_to_srgb_opaque(), lin_to_srgb_premul, lin_to_srgb_channel)
}

#[inline]
fn srgb_to_lin_f32(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn lin_to_srgb_f32(c: f32) -> f32 {
    if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

const IDENTITY_COLOR_MATRIX: [f32; 20] = [
    1.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 1.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 0.0, 1.0, 0.0,
];

#[inline]
fn clamp01(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }
}

/// `feOffset`: translates `src` by `(dx, dy)` integer pixels.
pub(crate) fn fe_offset(src: &Pixmap, dx: f32, dy: f32) -> Result<Pixmap, SvgError> {
    if !dx.is_finite() || !dy.is_finite() {
        return premul_pixmap(src.width(), src.height(), try_clone_slice(src.data())?);
    }
    let mut out = premul_pixmap(src.width(), src.height(), try_alloc_zeroed(src.data().len())?)?;
    out.composite_pixmap(src, dx.round() as i32, dy.round() as i32, 1.0, BlendMode::Normal);
    Ok(out)
}

/// `feFlood`: fills a `w x h` pixmap with `color` (straight sRGB RGBA8).
pub(crate) fn fe_flood(w: u32, h: u32, color: [u8; 4]) -> Result<Pixmap, SvgError> {
    let len = checked_rgba_len(w, h)?;
    let mut data = try_alloc_capacity(len)?;
    let p = premul_rgba(color[0], color[1], color[2], color[3]);
    data.extend_from_slice(&p);
    while data.len() < len {
        let copy = data.len().min(len - data.len());
        data.extend_from_within(..copy);
    }
    premul_pixmap(w, h, data)
}

/// `feColorMatrix`: transforms unpremultiplied RGBA channels by a 4x5 matrix and re-premultiplies.
pub(crate) fn fe_color_matrix(src: &Pixmap, op: &ColorMatrixOp) -> Result<Pixmap, SvgError> {
    let m: [f32; 20] = match op {
        ColorMatrixOp::Matrix(mat) => {
            if mat.iter().all(|v| v.is_finite()) {
                *mat
            } else {
                IDENTITY_COLOR_MATRIX
            }
        }
        ColorMatrixOp::Saturate(s) => {
            let s = *s;
            if !s.is_finite() {
                IDENTITY_COLOR_MATRIX
            } else {
                [
                    0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s, 0.0, 0.0,
                    0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s, 0.0, 0.0,
                    0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s, 0.0, 0.0,
                    0.0, 0.0, 0.0, 1.0, 0.0,
                ]
            }
        }
        ColorMatrixOp::HueRotate(deg) => {
            if !deg.is_finite() {
                IDENTITY_COLOR_MATRIX
            } else {
                let rad = deg.to_radians();
                let (sin, cos) = rad.sin_cos();
                if !rad.is_finite() || !sin.is_finite() || !cos.is_finite() {
                    IDENTITY_COLOR_MATRIX
                } else {
                    [
                        0.213 + cos * 0.787 - sin * 0.213, 0.715 - cos * 0.715 - sin * 0.715, 0.072 - cos * 0.072 + sin * 0.928, 0.0, 0.0,
                        0.213 - cos * 0.213 + sin * 0.143, 0.715 + cos * 0.285 + sin * 0.140, 0.072 - cos * 0.072 - sin * 0.283, 0.0, 0.0,
                        0.213 - cos * 0.213 - sin * 0.787, 0.715 - cos * 0.715 + sin * 0.715, 0.072 + cos * 0.928 + sin * 0.072, 0.0, 0.0,
                        0.0, 0.0, 0.0, 1.0, 0.0,
                    ]
                }
            }
        }
        ColorMatrixOp::LuminanceToAlpha => [
            0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0,
            0.2126, 0.7152, 0.0722, 0.0, 0.0,
        ],
    };

    let mut data = try_alloc_capacity(src.data().len())?;
    for s in src.data().chunks_exact(4) {
        let a = f32::from(s[3]) / 255.0;
        let (r, g, b) = if a > 0.0 {
            let inv = 1.0 / (255.0 * a);
            (f32::from(s[0]) * inv, f32::from(s[1]) * inv, f32::from(s[2]) * inv)
        } else {
            (0.0, 0.0, 0.0)
        };
        let nr = clamp01(m[0] * r + m[1] * g + m[2] * b + m[3] * a + m[4]);
        let ng = clamp01(m[5] * r + m[6] * g + m[7] * b + m[8] * a + m[9]);
        let nb = clamp01(m[10] * r + m[11] * g + m[12] * b + m[13] * a + m[14]);
        let na = clamp01(m[15] * r + m[16] * g + m[17] * b + m[18] * a + m[19]);
        data.extend_from_slice(&[
            ((nr * na) * 255.0).round() as u8,
            ((ng * na) * 255.0).round() as u8,
            ((nb * na) * 255.0).round() as u8,
            (na * 255.0).round() as u8,
        ]);
    }
    premul_pixmap(src.width(), src.height(), data)
}

/// `feBlend`: blends `in1` over `in2` with `mode`.
pub(crate) fn fe_blend(in1: &Pixmap, in2: &Pixmap, mode: BlendMode) -> Result<Pixmap, SvgError> {
    let mut out = premul_pixmap(in2.width(), in2.height(), try_clone_slice(in2.data())?)?;
    for (dst, src) in out.data_mut().chunks_exact_mut(4).zip(in1.data().chunks_exact(4)) {
        let sp = [src[0], src[1], src[2], src[3]];
        if mode == BlendMode::Normal {
            src_over_pixel(dst, sp);
        } else {
            blend_mode_pixel(dst, sp, mode);
        }
    }
    Ok(out)
}

/// `feComposite`: Porter-Duff or arithmetic compositing of `in1` over `in2`.
pub(crate) fn fe_composite(in1: &Pixmap, in2: &Pixmap, op: CompositeOp) -> Result<Pixmap, SvgError> {
    let op = match op {
        CompositeOp::Arithmetic { k1, k2, k3, k4 } => CompositeOp::Arithmetic {
            k1: if k1.is_finite() { k1 } else { 0.0 },
            k2: if k2.is_finite() { k2 } else { 0.0 },
            k3: if k3.is_finite() { k3 } else { 0.0 },
            k4: if k4.is_finite() { k4 } else { 0.0 },
        },
        other => other,
    };
    let len = in1.data().len();
    let mut data = try_alloc_capacity(len)?;
    for (s1, s2) in in1.data().chunks_exact(4).zip(in2.data().chunks_exact(4)) {
        let a1 = f32::from(s1[3]) / 255.0;
        let a2 = f32::from(s2[3]) / 255.0;
        let mut px = [0u8; 4];
        for c in 0..4 {
            let c1 = f32::from(s1[c]) / 255.0;
            let c2 = f32::from(s2[c]) / 255.0;
            let v = match op {
                CompositeOp::Over => c1 + c2 * (1.0 - a1),
                CompositeOp::In => c1 * a2,
                CompositeOp::Out => c1 * (1.0 - a2),
                CompositeOp::Atop => c1 * a2 + c2 * (1.0 - a1),
                CompositeOp::Xor => c1 * (1.0 - a2) + c2 * (1.0 - a1),
                CompositeOp::Lighter => c1 + c2,
                CompositeOp::Arithmetic { k1, k2, k3, k4 } => k1 * c1 * c2 + k2 * c1 + k3 * c2 + k4,
            };
            px[c] = (clamp01(v) * 255.0).round() as u8;
        }
        // Keep premultiplied invariant `rgb <= a`.
        let a = px[3];
        px[0] = px[0].min(a);
        px[1] = px[1].min(a);
        px[2] = px[2].min(a);
        data.extend_from_slice(&px);
    }
    data.resize(len, 0);
    premul_pixmap(in1.width(), in1.height(), data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ref_convert_pixel(src: [u8; 4], transfer: fn(f32) -> f32) -> [u8; 4] {
        let a = src[3];
        if a == 0 {
            return [0, 0, 0, 0];
        }
        let af = f32::from(a) / 255.0;
        let inv_a = 1.0 / af;
        let mut out = [0, 0, 0, a];
        for c in 0..3 {
            let unpremul = (f32::from(src[c]) / 255.0 * inv_a).clamp(0.0, 1.0);
            let mapped = transfer(unpremul);
            out[c] = ((mapped * af).clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        out
    }

    fn assert_pixmap_matches_ref(w: u32, h: u32, raw: Vec<u8>) {
        let pm = Pixmap::from_premul_vec(w, h, raw.clone()).unwrap();
        let lin = srgb_to_linear_pixmap(&pm).unwrap();
        let srgb = linear_to_srgb_pixmap(&pm).unwrap();
        for (i, src) in raw.chunks_exact(4).enumerate() {
            let px = [src[0], src[1], src[2], src[3]];
            let off = i * 4;
            assert_eq!(
                &lin.data()[off..off + 4],
                ref_convert_pixel(px, srgb_to_lin_f32).as_slice(),
                "srgb_to_linear mismatch for {px:?}"
            );
            assert_eq!(
                &srgb.data()[off..off + 4],
                ref_convert_pixel(px, lin_to_srgb_f32).as_slice(),
                "linear_to_srgb mismatch for {px:?}"
            );
        }
    }

    #[test]
    fn srgb_and_linear_luts_match_reference_for_all_65536_pairs() {
        assert_eq!(TRI_LUT_LEN, 32_896);

        // Verify triangular index bijection over `0..=32_895`.
        let mut expected_idx = 0usize;
        for a in 0..=255u8 {
            let row = tri_lut_row(a);
            for c in 0..=a {
                assert_eq!(row + usize::from(c), expected_idx);
                expected_idx += 1;
            }
        }
        assert_eq!(expected_idx, TRI_LUT_LEN);

        // Uniform RGB hits the triangular LUT fast path for all `c <= a` (`1 <= a <= 254`), the
        // opaque LUT for `a == 255`, transparent zeroing for `a == 0`, and fallback for `c > a`.
        let mut uniform = Vec::with_capacity(256 * 256 * 4);
        // Mixed RGB mixes `c <= a` and `c > a` within the same pixel.
        let mut mixed = Vec::with_capacity(256 * 256 * 4);
        for a in 0..=255u8 {
            for c in 0..=255u8 {
                let g = if a > 0 && c <= a { a - c } else { c };
                let b = if a > 0 && c <= a { c / 2 } else { c };
                uniform.extend_from_slice(&[c, g, b, a]);
                mixed.extend_from_slice(&[c, 255 - c, c.wrapping_add(a), a]);
            }
        }
        assert_pixmap_matches_ref(256, 256, uniform);
        assert_pixmap_matches_ref(256, 256, mixed);

        // Verify packed triangular tables match `channel_fn` and the opaque row (`a == 255`).
        let s2l_tri = srgb_to_lin_premul();
        let l2s_tri = lin_to_srgb_premul();
        let s2l_op = srgb_to_lin_opaque();
        let l2s_op = lin_to_srgb_opaque();
        for a in 1..=255u8 {
            let row = tri_lut_row(a);
            for c in 0..=a {
                let idx = row + usize::from(c);
                assert_eq!(s2l_tri[idx], srgb_to_lin_channel(c, a));
                assert_eq!(l2s_tri[idx], lin_to_srgb_channel(c, a));
                if a == 255 {
                    assert_eq!(s2l_op[usize::from(c)], s2l_tri[idx]);
                    assert_eq!(l2s_op[usize::from(c)], l2s_tri[idx]);
                }
            }
        }
    }

    #[test]
    fn flood_color_matrix_and_composite_without_zero_init_match_expected() {
        for (w, h) in [(1, 1), (2, 1), (3, 1), (4, 1), (5, 7)] {
            let color = [200, 100, 50, 128];
            let expected_px = premul_rgba(color[0], color[1], color[2], color[3]);
            let pm = fe_flood(w, h, color).unwrap();
            assert_eq!(pm.data(), expected_px.repeat((w * h) as usize).as_slice());
        }
        assert!(fe_flood(0, 1, [0; 4]).is_err());
        assert!(fe_flood(u32::MAX, u32::MAX, [0; 4]).is_err());

        let src =
            Pixmap::from_premul_vec(3, 1, vec![0, 0, 0, 0, 50, 100, 25, 128, 255, 0, 128, 255])
                .unwrap();
        let ident = fe_color_matrix(&src, &ColorMatrixOp::Matrix(IDENTITY_COLOR_MATRIX)).unwrap();
        assert_eq!(ident.data(), src.data());

        let in2 =
            Pixmap::from_premul_vec(3, 1, vec![10, 20, 30, 255, 60, 40, 20, 200, 200, 200, 200, 255])
                .unwrap();
        let lighter = fe_composite(&src, &in2, CompositeOp::Lighter).unwrap();
        for px in lighter.data().chunks_exact(4) {
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
        }
        assert_eq!(&lighter.data()[..4], &[10u8, 20, 30, 255]);

        let short = Pixmap::from_premul_vec(1, 1, vec![10, 20, 30, 255]).unwrap();
        let padded = fe_composite(&src, &short, CompositeOp::Over).unwrap();
        assert_eq!(padded.data().len(), src.data().len());
        assert_eq!(&padded.data()[4..], &[0u8; 8]);
    }
}
