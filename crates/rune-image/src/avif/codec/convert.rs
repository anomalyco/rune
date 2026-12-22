#![forbid(unsafe_code)]

use std::ffi::c_int;

use super::dav1d::{DAV1D_MC_IDENTITY, DAV1D_MC_UNKNOWN, Dav1dMatrixCoefficients, Dav1dPicture};

use super::super::checked_rgba_bytes_with;
use super::super::color::{ColorTransform, NclxColor};
use super::super::limits::too_large;
use super::invalid;
use super::picture::{
    Chroma, Matrix, Plane, matrix_from_cicp, picture_chroma, picture_matrix, picture_range,
    plane_u8, plane_u16, seq_hdr,
};
use crate::{ImageError, ImageLimits};

mod sdr;

#[cfg(test)]
use sdr::YcbcrTransform;
use sdr::{convert_color, convert_mono};

/// Fixed-point shift for exact ceiling-reciprocal channel scaling (`ceil(2^41 / y_span)`).
/// For all `y_span <= 65_535`, `(y_span * 255 + y_span / 2) * (y_span - 1) < 2^41` and the
/// product fits within 49 bits, matching `(clamped * 255 + span / 2) / span` exactly.
const SCALE_SHIFT: u32 = 41;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Range {
    Limited,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum StandardMatrix {
    Bt601,
    Bt709,
    Bt2020,
    Smpte240,
    #[cfg_attr(not(test), allow(dead_code))]
    Bt470_6,
    Fcc,
    #[cfg_attr(not(test), allow(dead_code))]
    Custom(f64, f64),
}

impl StandardMatrix {
    #[inline]
    fn kr_kb(self) -> (f64, f64) {
        match self {
            Self::Bt601 => (0.299, 0.114),
            Self::Bt709 => (0.2126, 0.0722),
            Self::Bt2020 => (0.2627, 0.0593),
            Self::Smpte240 => (0.212, 0.087),
            Self::Bt470_6 => (0.2220, 0.0713),
            Self::Fcc => (0.30, 0.11),
            Self::Custom(kr, kb) => (kr, kb),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ColorMatrix {
    Identity,
    YCgCo,
    Standard(StandardMatrix),
}

impl ColorMatrix {
    #[inline]
    fn from_picture(matrix: Matrix) -> Self {
        match matrix {
            Matrix::Identity => Self::Identity,
            Matrix::YCgCo => Self::YCgCo,
            Matrix::Standard(m) => Self::Standard(m),
        }
    }
}

trait Sample: Copy {
    const MAX_BPC: u32;
    fn to_i32(self) -> i32;
}

impl Sample for u8 {
    const MAX_BPC: u32 = 8;
    #[inline]
    fn to_i32(self) -> i32 { i32::from(self) }
}

impl Sample for u16 {
    const MAX_BPC: u32 = 16;
    #[inline]
    fn to_i32(self) -> i32 { i32::from(self) }
}

#[derive(Clone, Copy)]
struct YuvPlanes<'a, T> {
    y: Plane<'a, T>,
    u: Plane<'a, T>,
    v: Plane<'a, T>,
}

enum AlphaData { U8(Vec<u8>), U16(Vec<u16>) }

/// Validated auxiliary alpha plane retained across primary decode so premultiplied HDR/BT.709
/// frames unpremultiply before evaluating a floating-point [`ColorTransform`].
pub(super) struct AlphaBuf {
    width: u32,
    height: u32,
    bpc: u32,
    range: Range,
    matrix: Option<Dav1dMatrixCoefficients>,
    data: AlphaData,
}

impl AlphaBuf {
    fn validate_for(&self, w: u32, h: u32, color_mc: Option<Dav1dMatrixCoefficients>) -> Result<(), ImageError> {
        if self.width != w || self.height != h {
            return Err(invalid("alpha dimensions do not match primary image"));
        }
        validate_alpha_matrix(self.matrix, color_mc)
    }

    fn as_premul(&self) -> Result<PremulAlpha<'_>, ImageError> {
        let s = self.width as usize;
        let samples = match &self.data {
            AlphaData::U8(v) => AlphaSamples::U8(Plane::new(v, s)),
            AlphaData::U16(v) => AlphaSamples::U16(Plane::new(v, s)),
        };
        PremulAlpha::new(samples, self.bpc, self.range)
    }

    pub(super) fn apply(&self, w: u32, h: u32, pixels: &mut [u8], color_mc: Option<Dav1dMatrixCoefficients>) -> Result<(), ImageError> {
        self.validate_for(w, h, color_mc)?;
        let (wu, hu) = (w as usize, h as usize);
        validate_dst(wu, hu, pixels)?;
        match &self.data {
            AlphaData::U8(v) => write_alpha_plane(Plane::new(v, wu), wu, hu, 8, self.range, pixels, true),
            AlphaData::U16(v) => write_alpha_plane(Plane::new(v, wu), wu, hu, self.bpc, self.range, pixels, true),
        }
    }
}

#[derive(Clone, Copy)]
enum AlphaSamples<'a> { U8(Plane<'a, u8>), U16(Plane<'a, u16>) }

#[derive(Clone, Copy)]
enum AlphaRow<'a> { U8(&'a [u8]), U16(&'a [u16]) }

#[derive(Clone, Copy)]
struct PremulAlpha<'a> { samples: AlphaSamples<'a>, params: RangeParams, inv_span: f32 }

impl<'a> PremulAlpha<'a> {
    fn new(samples: AlphaSamples<'a>, bpc: u32, range: Range) -> Result<Self, ImageError> {
        match samples { AlphaSamples::U8(_) => validate_bpc::<u8>(bpc)?, AlphaSamples::U16(_) => validate_bpc::<u16>(bpc)? }
        let params = RangeParams::new(bpc, range);
        Ok(Self { samples, params, inv_span: 1.0 / params.y_span as f32 })
    }
    fn validate(self, w: usize, h: usize) -> Result<(), ImageError> {
        match self.samples { AlphaSamples::U8(p) => p.validate(w, h), AlphaSamples::U16(p) => p.validate(w, h) }
    }
    #[inline]
    fn row(self, y: usize, w: usize) -> AlphaRow<'a> {
        match self.samples { AlphaSamples::U8(p) => AlphaRow::U8(p.row(y, w)), AlphaSamples::U16(p) => AlphaRow::U16(p.row(y, w)) }
    }
    #[inline]
    fn sample_at(self, row: AlphaRow<'_>, x: usize) -> (f32, u8) {
        let raw = match row { AlphaRow::U8(r) => i32::from(r[x]), AlphaRow::U16(r) => i32::from(r[x]) } - self.params.y_bias;
        ((raw as f32 * self.inv_span).clamp(0.0, 1.0), self.params.scale_y(raw))
    }
}

#[derive(Clone, Copy, Debug)]
struct RangeParams {
    y_bias: i32,
    c_bias: i32,
    y_span: i32,
    c_span: i32,
    half_y: u32,
    y_recip: u64,
}

impl RangeParams {
    #[inline]
    fn new(bpc: u32, range: Range) -> Self {
        debug_assert!(matches!(bpc, 8 | 10 | 12 | 16));
        let shift = bpc - 8;
        let c_bias = 1i32 << (bpc - 1);
        let (y_bias, y_span, c_span) = match range {
            Range::Full => { let span = (1i32 << bpc) - 1; (0, span, span) }
            Range::Limited => (16 << shift, 219 << shift, 224 << shift),
        };
        let span_u = y_span as u32;
        let y_recip = (1u64 << SCALE_SHIFT).div_ceil(u64::from(span_u));
        Self { y_bias, c_bias, y_span, c_span, half_y: span_u / 2, y_recip }
    }

    #[inline]
    fn scale_y(self, val: i32) -> u8 {
        let clamped = val.clamp(0, self.y_span) as u32;
        ((u64::from(clamped * 255 + self.half_y) * self.y_recip) >> SCALE_SHIFT) as u8
    }
}

#[derive(Clone, Copy, Debug)]
struct YcbcrFloat {
    y_bias: f32,
    c_bias: f32,
    inv_y_span: f32,
    inv_c_span: f32,
    cr_r: f32,
    cb_b: f32,
    cr_g: f32,
    cb_g: f32,
}

impl YcbcrFloat {
    fn new(matrix: StandardMatrix, bpc: u32, range: Range) -> Result<Self, ImageError> {
        let (kr, kb) = matrix.kr_kb();
        let kg = 1.0 - kr - kb;
        if !kr.is_finite() || !kb.is_finite() || !kg.is_finite() || kg.abs() < 1e-6 {
            return Err(invalid("invalid YCbCr matrix coefficients"));
        }
        let params = RangeParams::new(bpc, range);
        Ok(Self {
            y_bias: params.y_bias as f32,
            c_bias: params.c_bias as f32,
            inv_y_span: 1.0 / params.y_span as f32,
            inv_c_span: 1.0 / params.c_span as f32,
            cr_r: (2.0 * (1.0 - kr)) as f32,
            cb_b: (2.0 * (1.0 - kb)) as f32,
            cr_g: (2.0 * (1.0 - kr) * kr / kg) as f32,
            cb_g: (2.0 * (1.0 - kb) * kb / kg) as f32,
        })
    }

    #[inline]
    fn pixel_rgb(self, y: i32, u: i32, v: i32) -> [f32; 3] {
        let yn = (y as f32 - self.y_bias) * self.inv_y_span;
        let cb = (u as f32 - self.c_bias) * self.inv_c_span;
        let cr = (v as f32 - self.c_bias) * self.inv_c_span;
        [
            yn + self.cr_r * cr,
            yn - self.cr_g * cr - self.cb_g * cb,
            yn + self.cb_b * cb,
        ]
    }
}

pub(super) fn picture_to_rgba(
    pic: &Dav1dPicture,
    limits: ImageLimits,
    cicp_override: Option<NclxColor>,
    transform: Option<ColorTransform>,
    premul_alpha: Option<&AlphaBuf>,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let (Ok(w), Ok(h)) = (usize::try_from(pic.p.w), usize::try_from(pic.p.h)) else {
        return Err(too_large());
    };
    let (w32, h32, byte_len) = checked_rgba_bytes_with(w, h, limits)?;
    let premul = match premul_alpha {
        Some(alpha) => {
            alpha.validate_for(w32, h32, seq_hdr(pic).map(|s| s.mtrx))?;
            Some(alpha.as_premul()?)
        }
        None => None,
    };
    let chroma = picture_chroma(pic.p.layout)?;
    let bpc = match pic.p.bpc {
        8 | 10 | 12 | 16 => pic.p.bpc as u32,
        _ => return Err(invalid("unsupported bit depth")),
    };
    let range = match cicp_override {
        Some(c) => if c.full_range { Range::Full } else { Range::Limited },
        None => picture_range(pic),
    };
    let resolve_matrix = || -> Result<ColorMatrix, ImageError> {
        let m = match cicp_override {
            Some(c) => matrix_from_cicp(c.matrix_coefficients)?,
            None => picture_matrix(pic)?,
        };
        Ok(ColorMatrix::from_picture(m))
    };

    let mut pixels = Vec::new();
    pixels.try_reserve_exact(byte_len).map_err(|_| too_large())?;

    match (chroma, bpc) {
        (Chroma::Mono, 8) => {
            let y = plane_u8(pic, 0, w, h, chroma)?;
            if let Some(tf) = transform {
                convert_mono_hdr(y, w, h, 8, range, tf, premul, &mut pixels)?;
            } else {
                convert_mono(y, w, h, 8, range, &mut pixels)?;
            }
        }
        (Chroma::Mono, _) => {
            let y = plane_u16(pic, 0, w, h, chroma)?;
            if let Some(tf) = transform {
                convert_mono_hdr(y.as_plane(), w, h, bpc, range, tf, premul, &mut pixels)?;
            } else {
                convert_mono(y.as_plane(), w, h, bpc, range, &mut pixels)?;
            }
        }
        (_, 8) => {
            let matrix = resolve_matrix()?;
            let planes = YuvPlanes {
                y: plane_u8(pic, 0, w, h, chroma)?,
                u: plane_u8(pic, 1, w, h, chroma)?,
                v: plane_u8(pic, 2, w, h, chroma)?,
            };
            if let Some(tf) = transform {
                convert_color_hdr(planes, w, h, 8, chroma, matrix, range, tf, premul, &mut pixels)?;
            } else {
                convert_color(planes, w, h, 8, chroma, matrix, range, &mut pixels)?;
            }
        }
        (_, _) => {
            let matrix = resolve_matrix()?;
            let y = plane_u16(pic, 0, w, h, chroma)?;
            let u = plane_u16(pic, 1, w, h, chroma)?;
            let v = plane_u16(pic, 2, w, h, chroma)?;
            let planes = YuvPlanes { y: y.as_plane(), u: u.as_plane(), v: v.as_plane() };
            if let Some(tf) = transform {
                convert_color_hdr(planes, w, h, bpc, chroma, matrix, range, tf, premul, &mut pixels)?;
            } else {
                convert_color(planes, w, h, bpc, chroma, matrix, range, &mut pixels)?;
            }
        }
    }
    debug_assert_eq!(pixels.len(), byte_len);
    Ok((w32, h32, pixels))
}

fn validate_bpc<T: Sample>(bpc: u32) -> Result<(), ImageError> {
    if matches!(bpc, 8 | 10 | 12 | 16) && bpc <= T::MAX_BPC {
        Ok(())
    } else {
        Err(invalid("unsupported bit depth"))
    }
}

fn checked_dst_len(w: usize, h: usize) -> Result<usize, ImageError> {
    if w == 0 || h == 0 {
        return Err(invalid("invalid plane dimensions"));
    }
    w.checked_mul(h).and_then(|n| n.checked_mul(4)).ok_or_else(too_large)
}

fn validate_dst(w: usize, h: usize, pixels: &[u8]) -> Result<(), ImageError> {
    if pixels.len() < checked_dst_len(w, h)? {
        return Err(invalid("destination RGBA buffer is too small"));
    }
    Ok(())
}

fn validate_dst_cap(w: usize, h: usize, cap: usize) -> Result<usize, ImageError> {
    let len = checked_dst_len(w, h)?;
    if cap < len {
        return Err(invalid("destination RGBA buffer is too small"));
    }
    Ok(len)
}

struct PixelBatch<'a> {
    dst: &'a mut Vec<u8>,
    buf: [u8; 256],
    len: usize,
}

impl<'a> PixelBatch<'a> {
    #[inline]
    fn new(dst: &'a mut Vec<u8>) -> Self {
        dst.clear();
        Self { dst, buf: [0u8; 256], len: 0 }
    }

    #[inline]
    fn push(&mut self, px: [u8; 4]) {
        self.buf[self.len..self.len + 4].copy_from_slice(&px);
        self.len += 4;
        if self.len == self.buf.len() {
            self.dst.extend_from_slice(&self.buf);
            self.len = 0;
        }
    }

    #[inline]
    fn finish(self) {
        if self.len > 0 {
            self.dst.extend_from_slice(&self.buf[..self.len]);
        }
    }
}

#[inline]
fn chroma_dims(w: usize, h: usize, chroma: Chroma) -> (usize, usize) {
    match chroma {
        Chroma::Mono | Chroma::Cs444 => (w, h),
        Chroma::Cs422 => (w.div_ceil(2), h),
        Chroma::Cs420 => (w.div_ceil(2), h.div_ceil(2)),
    }
}

fn convert_mono_hdr<T: Sample>(
    y_plane: Plane<'_, T>,
    w: usize,
    h: usize,
    bpc: u32,
    range: Range,
    transform: ColorTransform,
    alpha: Option<PremulAlpha<'_>>,
    pixels: &mut Vec<u8>,
) -> Result<(), ImageError> {
    validate_bpc::<T>(bpc)?;
    validate_dst_cap(w, h, pixels.capacity())?;
    y_plane.validate(w, h)?;
    if let Some(a) = alpha {
        a.validate(w, h)?;
    }
    let params = RangeParams::new(bpc, range);
    let inv_y = 1.0 / params.y_span as f32;
    let mut out = PixelBatch::new(pixels);
    for row in 0..h {
        let src = y_plane.row(row, w);
        let a_row = alpha.map(|a| (a, a.row(row, w)));
        for (x, &v) in src.iter().enumerate() {
            let luma = (v.to_i32() - params.y_bias) as f32 * inv_y;
            out.push(match a_row {
                Some((a, r)) => {
                    let (af, a_u8) = a.sample_at(r, x);
                    transform.map_premul_mono_with_alpha_u8(luma, af, a_u8)
                }
                None => {
                    let g = transform.map_mono_to_srgb_u8(luma);
                    [g, g, g, 255]
                }
            });
        }
    }
    out.finish();
    Ok(())
}

fn convert_color_hdr<T: Sample>(
    planes: YuvPlanes<'_, T>,
    w: usize,
    h: usize,
    bpc: u32,
    chroma: Chroma,
    matrix: ColorMatrix,
    range: Range,
    transform: ColorTransform,
    alpha: Option<PremulAlpha<'_>>,
    pixels: &mut Vec<u8>,
) -> Result<(), ImageError> {
    validate_bpc::<T>(bpc)?;
    if chroma == Chroma::Mono {
        return Err(invalid("monochrome in color conversion"));
    }
    if matches!(matrix, ColorMatrix::Identity) && chroma != Chroma::Cs444 {
        return Err(invalid("identity matrix requires 4:4:4 sampling"));
    }
    validate_dst_cap(w, h, pixels.capacity())?;
    planes.y.validate(w, h)?;
    let (cw, ch) = chroma_dims(w, h, chroma);
    planes.u.validate(cw, ch)?;
    planes.v.validate(cw, ch)?;
    if let Some(a) = alpha {
        a.validate(w, h)?;
    }

    let finish = |rgb: [f32; 3], a_sample: Option<(f32, u8)>| match a_sample {
        Some((af, a_u8)) => transform.map_premul_with_alpha_u8(rgb, af, a_u8),
        None => { let [r, g, b] = transform.map_rgb_to_srgb_u8(rgb); [r, g, b, 255] }
    };
    match matrix {
        ColorMatrix::Identity => {
            let params = RangeParams::new(bpc, range);
            let inv = 1.0 / params.y_span as f32;
            write_sampled(planes, w, h, cw, chroma, alpha, pixels, |g, b, r, a| {
                finish([(r - params.y_bias) as f32 * inv, (g - params.y_bias) as f32 * inv, (b - params.y_bias) as f32 * inv], a)
            });
        }
        ColorMatrix::YCgCo => {
            let params = RangeParams::new(bpc, range);
            let inv = 1.0 / params.y_span as f32;
            write_sampled(planes, w, h, cw, chroma, alpha, pixels, |y, u, v, a| {
                let (yv, cg, co) = (y - params.y_bias, u - params.c_bias, v - params.c_bias);
                let t = yv - cg;
                finish([(t + co) as f32 * inv, (yv + cg) as f32 * inv, (t - co) as f32 * inv], a)
            });
        }
        ColorMatrix::Standard(m) => {
            let ycbcr = YcbcrFloat::new(m, bpc, range)?;
            write_sampled(planes, w, h, cw, chroma, alpha, pixels, |y, u, v, a| {
                finish(ycbcr.pixel_rgb(y, u, v), a)
            });
        }
    }
    Ok(())
}

fn write_sampled<T: Sample, F: Fn(i32, i32, i32, Option<(f32, u8)>) -> [u8; 4]>(
    planes: YuvPlanes<'_, T>,
    w: usize,
    h: usize,
    cw: usize,
    chroma: Chroma,
    alpha: Option<PremulAlpha<'_>>,
    pixels: &mut Vec<u8>,
    pixel: F,
) {
    let y_shift = usize::from(chroma == Chroma::Cs420);
    let halve_x = chroma != Chroma::Cs444;
    let mut out = PixelBatch::new(pixels);
    for row in 0..h {
        let y_row = planes.y.row(row, w);
        let c_row = row >> y_shift;
        let u_row = planes.u.row(c_row, cw);
        let v_row = planes.v.row(c_row, cw);
        let a_row = alpha.map(|a| (a, a.row(row, w)));
        let alpha_at = |x: usize| a_row.map(|(a, r)| a.sample_at(r, x));
        if halve_x {
            let pairs = w / 2;
            for cx in 0..pairs {
                let (u, v, x) = (u_row[cx].to_i32(), v_row[cx].to_i32(), cx * 2);
                out.push(pixel(y_row[x].to_i32(), u, v, alpha_at(x)));
                out.push(pixel(y_row[x + 1].to_i32(), u, v, alpha_at(x + 1)));
            }
            if w % 2 != 0 {
                let x = pairs * 2;
                out.push(pixel(y_row[x].to_i32(), u_row[pairs].to_i32(), v_row[pairs].to_i32(), alpha_at(x)));
            }
        } else {
            for x in 0..w {
                out.push(pixel(y_row[x].to_i32(), u_row[x].to_i32(), v_row[x].to_i32(), alpha_at(x)));
            }
        }
    }
    out.finish();
}

fn validate_alpha_matrix(
    alpha_mc: Option<Dav1dMatrixCoefficients>,
    color_mc: Option<Dav1dMatrixCoefficients>,
) -> Result<(), ImageError> {
    if let Some(alpha_mc) = alpha_mc
        && alpha_mc != DAV1D_MC_IDENTITY
        && alpha_mc != DAV1D_MC_UNKNOWN
        && color_mc.unwrap_or(DAV1D_MC_IDENTITY) != alpha_mc
    {
        return Err(invalid("alpha image has conflicting color matrix"));
    }
    Ok(())
}

fn copy_plane_rows<T: Copy>(plane: Plane<'_, T>, w: usize, h: usize) -> Result<Vec<T>, ImageError> {
    let count = w.checked_mul(h).ok_or_else(too_large)?;
    let mut out = Vec::new();
    out.try_reserve_exact(count).map_err(|_| too_large())?;
    for y in 0..h {
        out.extend_from_slice(plane.row(y, w));
    }
    Ok(out)
}

/// Copies and validates an auxiliary alpha plane under `limits` so premultiplied HDR/BT.709
/// frames can unpremultiply in floating point before transfer evaluation and tone mapping.
pub(super) fn extract_alpha(alpha: &Dav1dPicture, limits: ImageLimits) -> Result<AlphaBuf, ImageError> {
    let (Ok(w), Ok(h)) = (usize::try_from(alpha.p.w), usize::try_from(alpha.p.h)) else {
        return Err(too_large());
    };
    let (width, height, _) = checked_rgba_bytes_with(w, h, limits)?;
    let chroma = picture_chroma(alpha.p.layout)?;
    let bpc = match alpha.p.bpc {
        8 | 10 | 12 | 16 => alpha.p.bpc as u32,
        _ => return Err(invalid("unsupported alpha bit depth")),
    };
    let range = picture_range(alpha);
    let matrix = seq_hdr(alpha).map(|s| s.mtrx);
    let data = if bpc == 8 {
        AlphaData::U8(copy_plane_rows(plane_u8(alpha, 0, w, h, chroma)?, w, h)?)
    } else {
        let plane = plane_u16(alpha, 0, w, h, chroma)?;
        AlphaData::U16(copy_plane_rows(plane.as_plane(), w, h)?)
    };
    Ok(AlphaBuf { width, height, bpc, range, matrix, data })
}

pub(super) fn apply_alpha(
    alpha: &Dav1dPicture,
    w: u32,
    h: u32,
    pixels: &mut [u8],
    color_mc: Option<Dav1dMatrixCoefficients>,
    premultiplied: bool,
) -> Result<(), ImageError> {
    if alpha.p.w != w as c_int || alpha.p.h != h as c_int {
        return Err(invalid("alpha dimensions do not match primary image"));
    }
    validate_alpha_matrix(seq_hdr(alpha).map(|s| s.mtrx), color_mc)?;
    let chroma = picture_chroma(alpha.p.layout)?;
    let bpc = match alpha.p.bpc {
        8 | 10 | 12 | 16 => alpha.p.bpc as u32,
        _ => return Err(invalid("unsupported alpha bit depth")),
    };
    let range = picture_range(alpha);
    let (w_usize, h_usize) = (w as usize, h as usize);
    validate_dst(w_usize, h_usize, pixels)?;
    if bpc == 8 {
        let y = plane_u8(alpha, 0, w_usize, h_usize, chroma)?;
        write_alpha_plane(y, w_usize, h_usize, 8, range, pixels, premultiplied)
    } else {
        let y = plane_u16(alpha, 0, w_usize, h_usize, chroma)?;
        write_alpha_plane(y.as_plane(), w_usize, h_usize, bpc, range, pixels, premultiplied)
    }
}

fn write_alpha_plane<T: Sample>(
    plane: Plane<'_, T>,
    w: usize,
    h: usize,
    bpc: u32,
    range: Range,
    pixels: &mut [u8],
    premultiplied: bool,
) -> Result<(), ImageError> {
    validate_bpc::<T>(bpc)?;
    plane.validate(w, h)?;
    let params = RangeParams::new(bpc, range);
    let row_bytes = w * 4;
    for row in 0..h {
        let src = plane.row(row, w);
        let dst = &mut pixels[row * row_bytes..(row + 1) * row_bytes];
        for (&a, px) in src.iter().zip(dst.as_chunks_mut::<4>().0) {
            px[3] = params.scale_y(a.to_i32() - params.y_bias);
        }
        if premultiplied {
            super::super::unpremultiply_row(dst);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "convert_tests.rs"]
pub(super) mod tests;
