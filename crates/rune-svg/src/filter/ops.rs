//! SVG filter pixel operations: sRGB <-> linearRGB conversion, `feOffset`, `feFlood`,
//! `feColorMatrix`, `feBlend`, `feComposite`, and `feMerge`.

use crate::blit::pixmap::{BlendMode, Pixmap, blend_mode_pixel, premul_rgba, src_over_pixel};
use crate::compile::{ColorMatrixOp, CompositeOp};
use crate::limits::SvgError;

use super::blur::{try_alloc_zeroed, try_clone_slice, try_new_pixmap};

#[inline]
fn premul_pixmap(width: u32, height: u32, data: Vec<u8>) -> Result<Pixmap, SvgError> {
    Pixmap::from_premul_vec(width, height, data)
        .ok_or_else(|| SvgError::new("SVG filter buffer size mismatch"))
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
    let mut data = try_alloc_zeroed(pm.data().len())?;
    for (dst, src) in data.chunks_exact_mut(4).zip(pm.data().chunks_exact(4)) {
        let a = src[3];
        if a == 0 {
            continue;
        }
        let af = f32::from(a) / 255.0;
        let inv_a = 1.0 / af;
        for c in 0..3 {
            let s = (f32::from(src[c]) / 255.0 * inv_a).clamp(0.0, 1.0);
            let lin = srgb_to_lin_f32(s);
            dst[c] = ((lin * af).clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        dst[3] = a;
    }
    premul_pixmap(pm.width(), pm.height(), data)
}

/// Converts a premultiplied linear-RGB pixmap back to premultiplied sRGB.
pub(crate) fn linear_to_srgb_pixmap(pm: &Pixmap) -> Result<Pixmap, SvgError> {
    let mut data = try_alloc_zeroed(pm.data().len())?;
    for (dst, src) in data.chunks_exact_mut(4).zip(pm.data().chunks_exact(4)) {
        let a = src[3];
        if a == 0 {
            continue;
        }
        let af = f32::from(a) / 255.0;
        let inv_a = 1.0 / af;
        for c in 0..3 {
            let lin = (f32::from(src[c]) / 255.0 * inv_a).clamp(0.0, 1.0);
            let s = lin_to_srgb_f32(lin);
            dst[c] = ((s * af).clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        dst[3] = a;
    }
    premul_pixmap(pm.width(), pm.height(), data)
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
    let mut pm = try_new_pixmap(w, h)?;
    let p = premul_rgba(color[0], color[1], color[2], color[3]);
    for px in pm.data_mut().chunks_exact_mut(4) {
        px.copy_from_slice(&p);
    }
    Ok(pm)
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

    let mut data = try_alloc_zeroed(src.data().len())?;
    for (dst, s) in data.chunks_exact_mut(4).zip(src.data().chunks_exact(4)) {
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
        dst[0] = ((nr * na) * 255.0).round() as u8;
        dst[1] = ((ng * na) * 255.0).round() as u8;
        dst[2] = ((nb * na) * 255.0).round() as u8;
        dst[3] = (na * 255.0).round() as u8;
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
    let mut data = try_alloc_zeroed(in1.data().len())?;
    for ((dst, s1), s2) in data
        .chunks_exact_mut(4)
        .zip(in1.data().chunks_exact(4))
        .zip(in2.data().chunks_exact(4))
    {
        let a1 = f32::from(s1[3]) / 255.0;
        let a2 = f32::from(s2[3]) / 255.0;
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
            dst[c] = (clamp01(v) * 255.0).round() as u8;
        }
        // Keep premultiplied invariant `rgb <= a`.
        let a = dst[3];
        dst[0] = dst[0].min(a);
        dst[1] = dst[1].min(a);
        dst[2] = dst[2].min(a);
    }
    premul_pixmap(in1.width(), in1.height(), data)
}
