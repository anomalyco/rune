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
fn map_premul_pixel(
    px: [u8; 4],
    opaque: &[u8; 256],
    premul: &mut Option<&'static [u8; TRI_LUT_LEN]>,
    premul_init: fn() -> &'static [u8; TRI_LUT_LEN],
    channel_fn: fn(u8, u8) -> u8,
) -> [u8; 4] {
    let a = px[3];
    if a == 255 {
        return [
            opaque[usize::from(px[0])],
            opaque[usize::from(px[1])],
            opaque[usize::from(px[2])],
            255,
        ];
    }
    if a == 0 {
        return [0, 0, 0, 0];
    }
    let [r, g, b, _] = px;
    if r.max(g).max(b) <= a {
        let table = *premul.get_or_insert_with(premul_init);
        let row = tri_lut_row(a);
        let row_slice = &table[row..=row + usize::from(a)];
        [
            row_slice[usize::from(r)],
            row_slice[usize::from(g)],
            row_slice[usize::from(b)],
            a,
        ]
    } else {
        // Out-of-gamut premultiplied input (`c > a`): fall back to the exact formula so
        // every `(a, c)` pair stays bit-identical across all `libm` implementations.
        [channel_fn(r, a), channel_fn(g, a), channel_fn(b, a), a]
    }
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
        let mapped = map_premul_pixel(
            [src[0], src[1], src[2], src[3]],
            opaque,
            &mut premul,
            premul_init,
            channel_fn,
        );
        data.extend_from_slice(&mapped);
    }
    premul_pixmap(pm.width(), pm.height(), data)
}

#[inline]
fn map_premul_in_place(
    pm: &mut Pixmap,
    opaque: &[u8; 256],
    premul_init: fn() -> &'static [u8; TRI_LUT_LEN],
    channel_fn: fn(u8, u8) -> u8,
) {
    let mut premul: Option<&'static [u8; TRI_LUT_LEN]> = None;
    for px in pm.data_mut().chunks_exact_mut(4) {
        let src = [px[0], px[1], px[2], px[3]];
        if src == [0, 0, 0, 0] {
            continue;
        }
        let mapped = map_premul_pixel(src, opaque, &mut premul, premul_init, channel_fn);
        px.copy_from_slice(&mapped);
    }
}

/// Extracts the `SourceAlpha` premultiplied pixmap (`[0, 0, 0, a]`).
pub(crate) fn source_alpha(src: &Pixmap) -> Result<Pixmap, SvgError> {
    let src_bytes = src.data();
    let mut data = try_alloc_capacity(src_bytes.len())?;
    let mut tile = [0u8; 1024];
    for chunk in src_bytes.chunks(tile.len()) {
        let out = &mut tile[..chunk.len()];
        for (dst, s) in out.chunks_exact_mut(4).zip(chunk.chunks_exact(4)) {
            dst[3] = s[3];
        }
        data.extend_from_slice(out);
    }
    premul_pixmap(src.width(), src.height(), data)
}

/// Converts a premultiplied sRGB pixmap to premultiplied linear-RGB (8-bit quantized).
pub(crate) fn srgb_to_linear_pixmap(pm: &Pixmap) -> Result<Pixmap, SvgError> {
    map_premul_pixmap(pm, srgb_to_lin_opaque(), srgb_to_lin_premul, srgb_to_lin_channel)
}

/// Converts a premultiplied sRGB pixmap to premultiplied linear-RGB in place.
pub(super) fn srgb_to_linear_in_place(pm: &mut Pixmap) {
    map_premul_in_place(pm, srgb_to_lin_opaque(), srgb_to_lin_premul, srgb_to_lin_channel);
}

/// Converts a premultiplied linear-RGB pixmap back to premultiplied sRGB.
#[cfg(test)]
pub(crate) fn linear_to_srgb_pixmap(pm: &Pixmap) -> Result<Pixmap, SvgError> {
    map_premul_pixmap(pm, lin_to_srgb_opaque(), lin_to_srgb_premul, lin_to_srgb_channel)
}

/// Converts a premultiplied linear-RGB pixmap back to premultiplied sRGB in place.
pub(super) fn linear_to_srgb_in_place(pm: &mut Pixmap) {
    map_premul_in_place(pm, lin_to_srgb_opaque(), lin_to_srgb_premul, lin_to_srgb_channel);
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

static IDENTITY_COLOR_MATRIX: [f32; 20] = [
    1.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 1.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 0.0, 1.0, 0.0,
];

#[inline]
fn clamp01(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }
}

/// Zeroes RGB bytes on every transparent (`alpha == 0`) premultiplied RGBA8 pixel in `bytes`.
#[inline]
pub(super) fn clear_transparent_rgb(bytes: &mut [u8]) {
    for px in bytes.chunks_exact_mut(4) {
        if px[3] == 0 && (px[0] | px[1] | px[2]) != 0 {
            px.copy_from_slice(&[0, 0, 0, 0]);
        }
    }
}

struct OffsetOverlap {
    sx0: usize,
    sy0: usize,
    dx0: usize,
    dy0: usize,
    copy_w: usize,
    copy_h: usize,
}

#[inline]
fn offset_overlap(w: u32, h: u32, ox: i32, oy: i32) -> Option<OffsetOverlap> {
    let (wi, hi) = (i64::from(w), i64::from(h));
    let (ox64, oy64) = (i64::from(ox), i64::from(oy));
    let x0 = ox64.max(0);
    let y0 = oy64.max(0);
    let x1 = (ox64 + wi).min(wi);
    let y1 = (oy64 + hi).min(hi);
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    Some(OffsetOverlap {
        sx0: (x0 - ox64) as usize,
        sy0: (y0 - oy64) as usize,
        dx0: x0 as usize,
        dy0: y0 as usize,
        copy_w: (x1 - x0) as usize,
        copy_h: (y1 - y0) as usize,
    })
}

/// `feOffset` in place: translates `pm` by `(dx, dy)` rounded integer pixels, zeroing
/// uncovered strips and transparent-alpha RGB bytes to match compositing over transparent black.
pub(super) fn fe_offset_in_place(pm: &mut Pixmap, dx: f32, dy: f32) {
    if !dx.is_finite() || !dy.is_finite() {
        return;
    }
    let (ox, oy) = (dx.round() as i32, dy.round() as i32);
    let (w, h) = (pm.width(), pm.height());
    let data = pm.data_mut();
    if ox == 0 && oy == 0 {
        clear_transparent_rgb(data);
        return;
    }
    let Some(ov) = offset_overlap(w, h, ox, oy) else {
        data.fill(0);
        return;
    };
    let row_bytes = (w as usize) * 4;
    if ox == 0 {
        let (s_off, d_off, total) = (ov.sy0 * row_bytes, ov.dy0 * row_bytes, ov.copy_h * row_bytes);
        data.copy_within(s_off..s_off + total, d_off);
        clear_transparent_rgb(&mut data[d_off..d_off + total]);
    } else {
        let (sx_b, dx_b, cw_b) = (ov.sx0 * 4, ov.dx0 * 4, ov.copy_w * 4);
        let shift_row = |buf: &mut [u8], i: usize| {
            let s_off = (ov.sy0 + i) * row_bytes + sx_b;
            let d_row = (ov.dy0 + i) * row_bytes;
            let d_off = d_row + dx_b;
            buf.copy_within(s_off..s_off + cw_b, d_off);
            clear_transparent_rgb(&mut buf[d_off..d_off + cw_b]);
            if dx_b > 0 {
                buf[d_row..d_off].fill(0);
            }
            if dx_b + cw_b < row_bytes {
                buf[d_off + cw_b..d_row + row_bytes].fill(0);
            }
        };
        if oy > 0 {
            for i in (0..ov.copy_h).rev() {
                shift_row(data, i);
            }
        } else {
            for i in 0..ov.copy_h {
                shift_row(data, i);
            }
        }
    }
    if ov.dy0 > 0 {
        data[..ov.dy0 * row_bytes].fill(0);
    }
    let end_y = ov.dy0 + ov.copy_h;
    if end_y < h as usize {
        data[end_y * row_bytes..].fill(0);
    }
}

/// `feOffset`: translates `src` by `(dx, dy)` integer pixels.
pub(crate) fn fe_offset(src: &Pixmap, dx: f32, dy: f32) -> Result<Pixmap, SvgError> {
    let (w, h, src_bytes) = (src.width(), src.height(), src.data());
    if !dx.is_finite() || !dy.is_finite() {
        return premul_pixmap(w, h, try_clone_slice(src_bytes)?);
    }
    let (ox, oy) = (dx.round() as i32, dy.round() as i32);
    if ox == 0 && oy == 0 {
        let mut data = try_clone_slice(src_bytes)?;
        clear_transparent_rgb(&mut data);
        return premul_pixmap(w, h, data);
    }
    let mut data = try_alloc_zeroed(src_bytes.len())?;
    if let Some(ov) = offset_overlap(w, h, ox, oy) {
        let row_bytes = (w as usize) * 4;
        if ox == 0 {
            let (s_off, d_off, total) = (ov.sy0 * row_bytes, ov.dy0 * row_bytes, ov.copy_h * row_bytes);
            data[d_off..d_off + total].copy_from_slice(&src_bytes[s_off..s_off + total]);
            clear_transparent_rgb(&mut data[d_off..d_off + total]);
        } else {
            let (sx_b, dx_b, cw_b) = (ov.sx0 * 4, ov.dx0 * 4, ov.copy_w * 4);
            for i in 0..ov.copy_h {
                let s_off = (ov.sy0 + i) * row_bytes + sx_b;
                let d_off = (ov.dy0 + i) * row_bytes + dx_b;
                data[d_off..d_off + cw_b].copy_from_slice(&src_bytes[s_off..s_off + cw_b]);
                clear_transparent_rgb(&mut data[d_off..d_off + cw_b]);
            }
        }
    }
    premul_pixmap(w, h, data)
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

/// Precomputed `1.0 / (255.0 * (a / 255.0))` in IEEE-754 `f32` (entry `0` is unused).
static INV_255_A: [f32; 256] = {
    let mut table = [0.0f32; 256];
    let mut i = 1usize;
    while i < 256 {
        let a = (i as f32) / 255.0;
        table[i] = 1.0 / (255.0 * a);
        i += 1;
    }
    table
};

fn resolve_color_matrix(op: &ColorMatrixOp) -> [f32; 20] {
    match op {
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
    }
}

/// Matches `INV_255_A[255]` (`1.0 / (255.0 * (255.0 / 255.0))`) bit-for-bit in IEEE-754 `f32`.
const INV_255: f32 = 1.0 / 255.0;

#[inline]
fn preserves_alpha(m: &[f32; 20]) -> bool {
    m[15] == 0.0 && m[16] == 0.0 && m[17] == 0.0 && m[18] == 1.0 && m[19] == 0.0
}

#[inline]
fn luminance_to_alpha_pixel(s: [u8; 4]) -> [u8; 4] {
    let a_u8 = s[3];
    if a_u8 == 0 {
        return [0, 0, 0, 0];
    }
    let inv = INV_255_A[usize::from(a_u8)];
    let (r, g, b) = (f32::from(s[0]) * inv, f32::from(s[1]) * inv, f32::from(s[2]) * inv);
    let na = clamp01(0.2126 * r + 0.7152 * g + 0.0722 * b);
    [0, 0, 0, (na * 255.0).round() as u8]
}

#[inline]
fn color_matrix_opaque_pixel(s: [u8; 4], m: &[f32; 20]) -> [u8; 4] {
    let (r, g, b) = (
        f32::from(s[0]) * INV_255,
        f32::from(s[1]) * INV_255,
        f32::from(s[2]) * INV_255,
    );
    let nr = clamp01(m[0] * r + m[1] * g + m[2] * b + m[3] + m[4]);
    let ng = clamp01(m[5] * r + m[6] * g + m[7] * b + m[8] + m[9]);
    let nb = clamp01(m[10] * r + m[11] * g + m[12] * b + m[13] + m[14]);
    [
        (nr * 255.0).round() as u8,
        (ng * 255.0).round() as u8,
        (nb * 255.0).round() as u8,
        255,
    ]
}

#[inline]
fn color_matrix_pixel(s: [u8; 4], m: &[f32; 20]) -> [u8; 4] {
    let a_u8 = s[3];
    let a = f32::from(a_u8) / 255.0;
    let (r, g, b) = if a_u8 > 0 {
        let inv = INV_255_A[usize::from(a_u8)];
        (f32::from(s[0]) * inv, f32::from(s[1]) * inv, f32::from(s[2]) * inv)
    } else {
        (0.0, 0.0, 0.0)
    };
    let nr = clamp01(m[0] * r + m[1] * g + m[2] * b + m[3] * a + m[4]);
    let ng = clamp01(m[5] * r + m[6] * g + m[7] * b + m[8] * a + m[9]);
    let nb = clamp01(m[10] * r + m[11] * g + m[12] * b + m[13] * a + m[14]);
    let na = clamp01(m[15] * r + m[16] * g + m[17] * b + m[18] * a + m[19]);
    [
        ((nr * na) * 255.0).round() as u8,
        ((ng * na) * 255.0).round() as u8,
        ((nb * na) * 255.0).round() as u8,
        (na * 255.0).round() as u8,
    ]
}

#[inline]
fn map_color_matrix_in_place(
    data: &mut [u8],
    zero_px: [u8; 4],
    mut f: impl FnMut([u8; 4]) -> [u8; 4],
) {
    for s in data.chunks_exact_mut(4) {
        let px = [s[0], s[1], s[2], s[3]];
        if px[3] == 0 {
            if px != zero_px {
                s.copy_from_slice(&zero_px);
            }
            continue;
        }
        s.copy_from_slice(&f(px));
    }
}

#[inline]
fn map_color_matrix_alloc(
    src: &Pixmap,
    zero_px: [u8; 4],
    mut f: impl FnMut([u8; 4]) -> [u8; 4],
) -> Result<Pixmap, SvgError> {
    let mut data = try_alloc_capacity(src.data().len())?;
    for s in src.data().chunks_exact(4) {
        let px = [s[0], s[1], s[2], s[3]];
        let out = if px[3] == 0 { zero_px } else { f(px) };
        data.extend_from_slice(&out);
    }
    premul_pixmap(src.width(), src.height(), data)
}

/// `feColorMatrix` in place: transforms unpremultiplied RGBA channels by a 4x5 matrix and
/// re-premultiplies, reusing a hoisted transparent output pixel and fast paths for
/// `LuminanceToAlpha` and opaque alpha-preserving matrices.
pub(super) fn fe_color_matrix_in_place(pm: &mut Pixmap, op: &ColorMatrixOp) {
    if matches!(op, ColorMatrixOp::LuminanceToAlpha) {
        map_color_matrix_in_place(pm.data_mut(), [0, 0, 0, 0], luminance_to_alpha_pixel);
        return;
    }
    let m = resolve_color_matrix(op);
    let zero_px = color_matrix_pixel([0, 0, 0, 0], &m);
    if preserves_alpha(&m) {
        map_color_matrix_in_place(pm.data_mut(), zero_px, |px| {
            if px[3] == 255 { color_matrix_opaque_pixel(px, &m) } else { color_matrix_pixel(px, &m) }
        });
    } else {
        map_color_matrix_in_place(pm.data_mut(), zero_px, |px| color_matrix_pixel(px, &m));
    }
}

/// `feColorMatrix`: transforms unpremultiplied RGBA channels by a 4x5 matrix and re-premultiplies.
pub(crate) fn fe_color_matrix(src: &Pixmap, op: &ColorMatrixOp) -> Result<Pixmap, SvgError> {
    if matches!(op, ColorMatrixOp::LuminanceToAlpha) {
        return map_color_matrix_alloc(src, [0, 0, 0, 0], luminance_to_alpha_pixel);
    }
    let m = resolve_color_matrix(op);
    let zero_px = color_matrix_pixel([0, 0, 0, 0], &m);
    if preserves_alpha(&m) {
        map_color_matrix_alloc(src, zero_px, |px| {
            if px[3] == 255 { color_matrix_opaque_pixel(px, &m) } else { color_matrix_pixel(px, &m) }
        })
    } else {
        map_color_matrix_alloc(src, zero_px, |px| color_matrix_pixel(px, &m))
    }
}

/// `feBlend` in place: blends `src` (`in1`) over `dst` (`in2`) with `mode`.
pub(super) fn fe_blend_in_place(src: &Pixmap, dst: &mut Pixmap, mode: BlendMode) {
    for (d, s) in dst.data_mut().chunks_exact_mut(4).zip(src.data().chunks_exact(4)) {
        let sp = [s[0], s[1], s[2], s[3]];
        if mode == BlendMode::Normal {
            src_over_pixel(d, sp);
        } else {
            blend_mode_pixel(d, sp, mode);
        }
    }
}

/// `feBlend`: blends `in1` over `in2` with `mode`.
pub(crate) fn fe_blend(in1: &Pixmap, in2: &Pixmap, mode: BlendMode) -> Result<Pixmap, SvgError> {
    let mut out = premul_pixmap(in2.width(), in2.height(), try_clone_slice(in2.data())?)?;
    fe_blend_in_place(in1, &mut out, mode);
    Ok(out)
}

#[inline]
fn sanitize_composite_op(op: CompositeOp) -> CompositeOp {
    match op {
        CompositeOp::Arithmetic { k1, k2, k3, k4 } => CompositeOp::Arithmetic {
            k1: if k1.is_finite() { k1 } else { 0.0 },
            k2: if k2.is_finite() { k2 } else { 0.0 },
            k3: if k3.is_finite() { k3 } else { 0.0 },
            k4: if k4.is_finite() { k4 } else { 0.0 },
        },
        other => other,
    }
}

#[inline]
fn clamp_premul(px: [u8; 4]) -> [u8; 4] {
    let a = px[3];
    [px[0].min(a), px[1].min(a), px[2].min(a), a]
}

#[inline]
fn composite_pixel(s1: [u8; 4], s2: [u8; 4], op: CompositeOp) -> [u8; 4] {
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
    clamp_premul(px)
}

#[inline]
fn composite_pixel_fast(
    s1: [u8; 4],
    s2: [u8; 4],
    op: CompositeOp,
    zero_arith: [u8; 4],
) -> [u8; 4] {
    match op {
        CompositeOp::Over => {
            if s1[3] == 255 {
                return s1;
            }
            if s2 == [0; 4] {
                return clamp_premul(s1);
            }
            if s1 == [0; 4] {
                return clamp_premul(s2);
            }
        }
        CompositeOp::In => {
            if s1[3] == 0 || s2[3] == 0 {
                return [0; 4];
            }
            if s2[3] == 255 {
                return clamp_premul(s1);
            }
        }
        CompositeOp::Out => {
            if s1[3] == 0 || s2[3] == 255 {
                return [0; 4];
            }
            if s2[3] == 0 {
                return clamp_premul(s1);
            }
        }
        CompositeOp::Atop => {
            if s2[3] == 0 {
                return [0; 4];
            }
            if s1[3] == 255 && s2[3] == 255 {
                return s1;
            }
            if s1 == [0; 4] {
                return clamp_premul(s2);
            }
        }
        CompositeOp::Xor => {
            if (s1[3] == 0 && s2[3] == 0) || (s1[3] == 255 && s2[3] == 255) {
                return [0; 4];
            }
            if s1 == [0; 4] {
                return clamp_premul(s2);
            }
            if s2 == [0; 4] {
                return clamp_premul(s1);
            }
        }
        CompositeOp::Lighter => {
            return clamp_premul([
                s1[0].saturating_add(s2[0]),
                s1[1].saturating_add(s2[1]),
                s1[2].saturating_add(s2[2]),
                s1[3].saturating_add(s2[3]),
            ]);
        }
        CompositeOp::Arithmetic { .. } => {
            if s1 == [0; 4] && s2 == [0; 4] {
                return zero_arith;
            }
        }
    }
    composite_pixel(s1, s2, op)
}

#[inline]
fn composite_in_place_loop(
    s1_data: &mut [u8],
    s2_data: &[u8],
    op: CompositeOp,
    zero_arith: [u8; 4],
) {
    for (s1, s2) in s1_data.chunks_exact_mut(4).zip(s2_data.chunks_exact(4)) {
        let cur = [s1[0], s1[1], s1[2], s1[3]];
        let px = composite_pixel_fast(cur, [s2[0], s2[1], s2[2], s2[3]], op, zero_arith);
        if px != cur {
            s1.copy_from_slice(&px);
        }
    }
}

#[inline]
fn composite_alloc_loop(
    s1_data: &[u8],
    s2_data: &[u8],
    data: &mut Vec<u8>,
    op: CompositeOp,
    zero_arith: [u8; 4],
) {
    for (s1, s2) in s1_data.chunks_exact(4).zip(s2_data.chunks_exact(4)) {
        let px = composite_pixel_fast(
            [s1[0], s1[1], s1[2], s1[3]],
            [s2[0], s2[1], s2[2], s2[3]],
            op,
            zero_arith,
        );
        data.extend_from_slice(&px);
    }
}

/// `feComposite` in place: writes Porter-Duff or arithmetic compositing of `in1` over `in2`
/// directly into `in1`, zero-filling any trailing bytes when `in2` is shorter than `in1`.
pub(super) fn fe_composite_in_place(in1: &mut Pixmap, in2: &Pixmap, op: CompositeOp) {
    let op = sanitize_composite_op(op);
    let s1_data = in1.data_mut();
    let s2_data = in2.data();
    let common_bytes = (s1_data.len() / 4).min(s2_data.len() / 4) * 4;
    let (dst, src) = (&mut s1_data[..common_bytes], &s2_data[..common_bytes]);
    match op {
        CompositeOp::Over => composite_in_place_loop(dst, src, CompositeOp::Over, [0; 4]),
        CompositeOp::In => composite_in_place_loop(dst, src, CompositeOp::In, [0; 4]),
        CompositeOp::Out => composite_in_place_loop(dst, src, CompositeOp::Out, [0; 4]),
        CompositeOp::Atop => composite_in_place_loop(dst, src, CompositeOp::Atop, [0; 4]),
        CompositeOp::Xor => composite_in_place_loop(dst, src, CompositeOp::Xor, [0; 4]),
        CompositeOp::Lighter => composite_in_place_loop(dst, src, CompositeOp::Lighter, [0; 4]),
        CompositeOp::Arithmetic { k4, .. } => {
            let zero_arith = [(clamp01(k4) * 255.0).round() as u8; 4];
            composite_in_place_loop(dst, src, op, zero_arith);
        }
    }
    if common_bytes < s1_data.len() {
        s1_data[common_bytes..].fill(0);
    }
}

/// `feComposite`: Porter-Duff or arithmetic compositing of `in1` over `in2`.
pub(crate) fn fe_composite(in1: &Pixmap, in2: &Pixmap, op: CompositeOp) -> Result<Pixmap, SvgError> {
    let op = sanitize_composite_op(op);
    let s1_data = in1.data();
    let s2_data = in2.data();
    let len = s1_data.len();
    let mut data = try_alloc_capacity(len)?;
    match op {
        CompositeOp::Over => composite_alloc_loop(s1_data, s2_data, &mut data, CompositeOp::Over, [0; 4]),
        CompositeOp::In => composite_alloc_loop(s1_data, s2_data, &mut data, CompositeOp::In, [0; 4]),
        CompositeOp::Out => composite_alloc_loop(s1_data, s2_data, &mut data, CompositeOp::Out, [0; 4]),
        CompositeOp::Atop => composite_alloc_loop(s1_data, s2_data, &mut data, CompositeOp::Atop, [0; 4]),
        CompositeOp::Xor => composite_alloc_loop(s1_data, s2_data, &mut data, CompositeOp::Xor, [0; 4]),
        CompositeOp::Lighter => composite_alloc_loop(s1_data, s2_data, &mut data, CompositeOp::Lighter, [0; 4]),
        CompositeOp::Arithmetic { k4, .. } => {
            let zero_arith = [(clamp01(k4) * 255.0).round() as u8; 4];
            composite_alloc_loop(s1_data, s2_data, &mut data, op, zero_arith);
        }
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

    #[test]
    fn inv_255_a_lut_is_bit_identical_to_f32_division() {
        assert_eq!(INV_255_A[0].to_bits(), 0.0f32.to_bits());
        for a in 1..=255u8 {
            let expected = 1.0f32 / (255.0 * (f32::from(a) / 255.0));
            assert_eq!(INV_255_A[usize::from(a)].to_bits(), expected.to_bits(), "a={a}");
        }
    }

    #[test]
    fn srgb_and_linear_in_place_match_out_of_place_for_all_pairs() {
        let mut raw = Vec::with_capacity(256 * 256 * 4);
        for a in 0..=255u8 {
            for c in 0..=255u8 {
                let b = if a == 0 && c == 0 { 0 } else { 255 - c };
                raw.extend_from_slice(&[c, c.wrapping_mul(3).wrapping_add(a), b, a]);
            }
        }
        let pm = Pixmap::from_premul_vec(256, 256, raw).unwrap();
        let expected_lin = srgb_to_linear_pixmap(&pm).unwrap();
        let expected_srgb = linear_to_srgb_pixmap(&pm).unwrap();

        let mut in_place_lin = pm.clone();
        srgb_to_linear_in_place(&mut in_place_lin);
        assert_eq!(in_place_lin, expected_lin);
        assert_eq!(&in_place_lin.data()[..4], &[0u8; 4]);
        assert_eq!(&in_place_lin.data()[255 * 4..256 * 4], &[0u8; 4]);

        let mut in_place_srgb = pm;
        linear_to_srgb_in_place(&mut in_place_srgb);
        assert_eq!(in_place_srgb, expected_srgb);
        assert_eq!(&in_place_srgb.data()[..4], &[0u8; 4]);
        assert_eq!(&in_place_srgb.data()[255 * 4..256 * 4], &[0u8; 4]);
    }

    #[test]
    fn color_matrix_in_place_matches_out_of_place_and_reference() {
        let src = Pixmap::from_premul_vec(
            7,
            1,
            vec![
                0, 0, 0, 0, 255, 0, 0, 0, 0, 128, 255, 0, 1, 0, 1, 1, 50, 100, 25, 128, 200, 150,
                100, 50, 255, 128, 64, 255,
            ],
        )
        .unwrap();
        let zero_off_custom = [
            0.5, 0.25, 0.0, 0.1, 0.0, 0.0, 0.75, 0.2, 0.0, -0.0, 0.1, 0.0, 0.8, 0.2, 0.0, 0.0,
            0.0, 0.0, 1.0, -0.0,
        ];
        let nonzero_off = [
            0.5, 0.0, 0.0, 0.0, 0.25, 0.0, 0.5, 0.0, 0.0, 0.1, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.5, 0.5,
        ];
        let ops = [
            ColorMatrixOp::Matrix(IDENTITY_COLOR_MATRIX),
            ColorMatrixOp::Matrix(zero_off_custom),
            ColorMatrixOp::Matrix(nonzero_off),
            ColorMatrixOp::Matrix([f32::NAN; 20]),
            ColorMatrixOp::Saturate(0.35),
            ColorMatrixOp::HueRotate(90.0),
            ColorMatrixOp::LuminanceToAlpha,
        ];
        for op in &ops {
            let expected = fe_color_matrix(&src, op).unwrap();
            let mut actual = src.clone();
            fe_color_matrix_in_place(&mut actual, op);
            assert_eq!(actual, expected, "fe_color_matrix mismatch for {op:?}");
            let m = resolve_color_matrix(op);
            for (got, s) in actual.data().chunks_exact(4).zip(src.data().chunks_exact(4)) {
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
                let ref_px = [
                    ((nr * na) * 255.0).round() as u8,
                    ((ng * na) * 255.0).round() as u8,
                    ((nb * na) * 255.0).round() as u8,
                    (na * 255.0).round() as u8,
                ];
                assert_eq!(got, ref_px.as_slice(), "ref mismatch for {op:?} on {s:?}");
            }
        }
        // Malformed `[255, 0, 0, 0]` is cleared to `[0, 0, 0, 0]` under zero-offset matrices,
        // while non-zero offsets still transform transparent pixels.
        let mut cleared = Pixmap::from_premul_vec(1, 1, vec![255, 0, 0, 0]).unwrap();
        fe_color_matrix_in_place(&mut cleared, &ColorMatrixOp::Matrix(IDENTITY_COLOR_MATRIX));
        assert_eq!(cleared.data(), &[0u8; 4]);
        let mut offset = Pixmap::from_premul_vec(1, 1, vec![0, 0, 0, 0]).unwrap();
        fe_color_matrix_in_place(&mut offset, &ColorMatrixOp::Matrix(nonzero_off));
        assert_eq!(offset.data()[3], 128);
    }

    #[test]
    fn blend_and_composite_in_place_match_out_of_place_including_short_tails() {
        let wide_a =
            Pixmap::from_premul_vec(3, 1, vec![0, 0, 0, 0, 90, 40, 20, 128, 200, 100, 50, 255])
                .unwrap();
        let wide_b =
            Pixmap::from_premul_vec(3, 1, vec![10, 20, 30, 255, 255, 0, 0, 0, 60, 120, 180, 200])
                .unwrap();
        let short = Pixmap::from_premul_vec(1, 1, vec![40, 80, 120, 160]).unwrap();

        let modes = [
            BlendMode::Normal, BlendMode::Multiply, BlendMode::Screen, BlendMode::Overlay,
            BlendMode::Darken, BlendMode::Lighten, BlendMode::ColorDodge, BlendMode::ColorBurn,
            BlendMode::HardLight, BlendMode::SoftLight, BlendMode::Difference, BlendMode::Exclusion,
        ];
        for (in1, in2) in [(&wide_a, &wide_b), (&short, &wide_b), (&wide_a, &short)] {
            for mode in modes {
                let expected = fe_blend(in1, in2, mode).unwrap();
                let mut actual = in2.clone();
                fe_blend_in_place(in1, &mut actual, mode);
                assert_eq!(actual, expected, "fe_blend mismatch for {mode:?}");
            }
        }

        let comp_ops = [
            CompositeOp::Over, CompositeOp::In, CompositeOp::Out, CompositeOp::Atop,
            CompositeOp::Xor, CompositeOp::Lighter,
            CompositeOp::Arithmetic { k1: 0.5, k2: 0.25, k3: 0.25, k4: 0.1 },
            CompositeOp::Arithmetic {
                k1: f32::NAN, k2: 1.0, k3: f32::INFINITY, k4: f32::NEG_INFINITY,
            },
        ];
        for (in1, in2) in [(&wide_a, &wide_b), (&wide_a, &short), (&short, &wide_b)] {
            for op in comp_ops {
                let expected = fe_composite(in1, in2, op).unwrap();
                let mut actual = in1.clone();
                fe_composite_in_place(&mut actual, in2, op);
                assert_eq!(actual, expected, "fe_composite mismatch for {op:?}");
            }
        }
        let mut padded = wide_a;
        fe_composite_in_place(&mut padded, &short, CompositeOp::Over);
        assert_eq!(&padded.data()[4..], &[0u8; 8]);
    }
}
