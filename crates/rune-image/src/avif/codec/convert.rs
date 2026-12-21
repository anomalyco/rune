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

/// Fractional precision bits for the 8-bit fixed-point inverse YCbCr matrix (higher bit depths
/// shift by `FIXED_SHIFT + (bpc - 8)` so coefficients keep >= 20 significant bits at every depth).
const FIXED_SHIFT: u32 = 20;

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
        ((raw as f32 * self.inv_span).clamp(0.0, 1.0), scale_clamped_to_u8(raw, self.params.y_span))
    }
}

#[derive(Clone, Copy, Debug)]
struct RangeParams {
    y_bias: i32,
    c_bias: i32,
    y_span: i32,
    c_span: i32,
}

impl RangeParams {
    #[inline]
    fn new(bpc: u32, range: Range) -> Self {
        let shift = bpc - 8;
        let c_bias = 1i32 << (bpc - 1);
        match range {
            Range::Full => {
                let span = (1i32 << bpc) - 1;
                Self { y_bias: 0, c_bias, y_span: span, c_span: span }
            }
            Range::Limited => Self { y_bias: 16 << shift, c_bias, y_span: 219 << shift, c_span: 224 << shift },
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct YcbcrTransform {
    y_bias: i64,
    c_bias: i64,
    y_coef: i64,
    cr_r: i64,
    cb_b: i64,
    cr_g: i64,
    cb_g: i64,
    shift: u32,
    round: i64,
}

impl YcbcrTransform {
    fn new(matrix: StandardMatrix, bpc: u32, range: Range) -> Result<Self, ImageError> {
        let (kr, kb) = matrix.kr_kb();
        let kg = 1.0 - kr - kb;
        if !kr.is_finite() || !kb.is_finite() || !kg.is_finite() || kg.abs() < 1e-6 {
            return Err(invalid("invalid YCbCr matrix coefficients"));
        }
        let params = RangeParams::new(bpc, range);
        let shift = FIXED_SHIFT + (bpc - 8);
        let scale = f64::from(1u32 << shift);
        let y_scale = 255.0 / f64::from(params.y_span) * scale;
        let c_scale = 255.0 / f64::from(params.c_span) * scale;

        let to_fixed = |v: f64| -> Result<i64, ImageError> {
            // Keep `coef * (sample - bias)` (magnitude <= 65_535) far below `i64::MAX`.
            if !v.is_finite() || v.abs() > 1e12 {
                return Err(invalid("YCbCr matrix coefficient out of range"));
            }
            Ok(v.round() as i64)
        };

        Ok(Self {
            y_bias: i64::from(params.y_bias),
            c_bias: i64::from(params.c_bias),
            y_coef: to_fixed(y_scale)?,
            cr_r: to_fixed(2.0 * (1.0 - kr) * c_scale)?,
            cb_b: to_fixed(2.0 * (1.0 - kb) * c_scale)?,
            cr_g: to_fixed(2.0 * (1.0 - kr) * kr / kg * c_scale)?,
            cb_g: to_fixed(2.0 * (1.0 - kb) * kb / kg * c_scale)?,
            shift,
            round: 1i64 << (shift - 1),
        })
    }

    #[inline]
    fn pixel(self, y: i32, u: i32, v: i32) -> [u8; 4] {
        let ys = (i64::from(y) - self.y_bias) * self.y_coef;
        let cb = i64::from(u) - self.c_bias;
        let cr = i64::from(v) - self.c_bias;
        let r = ((ys + self.cr_r * cr + self.round) >> self.shift).clamp(0, 255) as u8;
        let g = ((ys - self.cr_g * cr - self.cb_g * cb + self.round) >> self.shift).clamp(0, 255) as u8;
        let b = ((ys + self.cb_b * cb + self.round) >> self.shift).clamp(0, 255) as u8;
        [r, g, b, 255]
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

fn validate_dst_cap(w: usize, h: usize, cap: usize) -> Result<(), ImageError> {
    if cap < checked_dst_len(w, h)? {
        return Err(invalid("destination RGBA buffer is too small"));
    }
    Ok(())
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

fn convert_mono<T: Sample>(
    y_plane: Plane<'_, T>,
    w: usize,
    h: usize,
    bpc: u32,
    range: Range,
    pixels: &mut Vec<u8>,
) -> Result<(), ImageError> {
    validate_bpc::<T>(bpc)?;
    validate_dst_cap(w, h, pixels.capacity())?;
    y_plane.validate(w, h)?;
    let params = RangeParams::new(bpc, range);
    let mut out = PixelBatch::new(pixels);
    for row in 0..h {
        for &v in y_plane.row(row, w) {
            let g = scale_clamped_to_u8(v.to_i32() - params.y_bias, params.y_span);
            out.push([g, g, g, 255]);
        }
    }
    out.finish();
    Ok(())
}

fn convert_color<T: Sample>(
    planes: YuvPlanes<'_, T>,
    w: usize,
    h: usize,
    bpc: u32,
    chroma: Chroma,
    matrix: ColorMatrix,
    range: Range,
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

    match matrix {
        ColorMatrix::Identity => write_gbr(planes, w, h, RangeParams::new(bpc, range), pixels),
        ColorMatrix::YCgCo => {
            let params = RangeParams::new(bpc, range);
            write_sampled(planes, w, h, cw, chroma, None, pixels, |y, u, v, _| ycgco_pixel(y, u, v, params));
        }
        ColorMatrix::Standard(m) => {
            let transform = YcbcrTransform::new(m, bpc, range)?;
            write_sampled(planes, w, h, cw, chroma, None, pixels, |y, u, v, _| transform.pixel(y, u, v));
        }
    }
    Ok(())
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

fn write_gbr<T: Sample>(planes: YuvPlanes<'_, T>, w: usize, h: usize, params: RangeParams, pixels: &mut Vec<u8>) {
    let mut out = PixelBatch::new(pixels);
    for row in 0..h {
        // AV1 / H.273 Identity order: plane 0 = G, plane 1 = B, plane 2 = R.
        let g_row = planes.y.row(row, w);
        let b_row = planes.u.row(row, w);
        let r_row = planes.v.row(row, w);
        for x in 0..w {
            out.push([
                scale_clamped_to_u8(r_row[x].to_i32() - params.y_bias, params.y_span),
                scale_clamped_to_u8(g_row[x].to_i32() - params.y_bias, params.y_span),
                scale_clamped_to_u8(b_row[x].to_i32() - params.y_bias, params.y_span),
                255,
            ]);
        }
    }
    out.finish();
}

/// Inverse YCgCo to RGBA8; range expansion applies after the transform, matching `yuv` 0.8.
#[inline]
fn ycgco_pixel(y: i32, u: i32, v: i32, params: RangeParams) -> [u8; 4] {
    let (yv, cg, co) = (y - params.y_bias, u - params.c_bias, v - params.c_bias);
    let t = yv - cg;
    [
        scale_clamped_to_u8(t + co, params.y_span),
        scale_clamped_to_u8(yv + cg, params.y_span),
        scale_clamped_to_u8(t - co, params.y_span),
        255,
    ]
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
            px[3] = scale_clamped_to_u8(a.to_i32() - params.y_bias, params.y_span);
        }
        if premultiplied {
            super::super::unpremultiply_row(dst);
        }
    }
    Ok(())
}

#[inline]
fn scale_clamped_to_u8(val: i32, span: i32) -> u8 {
    let clamped = val.clamp(0, span) as u32;
    let span_u = span as u32;
    ((clamped * 255 + span_u / 2) / span_u) as u8
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in super::super) fn convert_mono_u8_into(
        y: &[u8],
        w: usize,
        h: usize,
        range: Range,
        hdr: bool,
        out: &mut Vec<u8>,
    ) -> Result<(), ImageError> {
        if hdr {
            let tf = ColorTransform::new(crate::ColorGamut::Srgb, super::super::super::color::TransferKind::Linear);
            convert_mono_hdr(Plane::new(y, w), w, h, 8, range, tf, None, out)
        } else {
            convert_mono(Plane::new(y, w), w, h, 8, range, out)
        }
    }

    pub(in super::super) fn convert_color_u8_into(
        y: &[u8],
        u: &[u8],
        v: &[u8],
        dims: (usize, usize),
        chroma: Chroma,
        mode: u8,
        out: &mut Vec<u8>,
    ) -> Result<(), ImageError> {
        let (w, h) = dims;
        let (cw, _) = chroma_dims(w, h, chroma);
        let planes = YuvPlanes { y: Plane::new(y, w), u: Plane::new(u, cw), v: Plane::new(v, cw) };
        match mode {
            0 => convert_color(planes, w, h, 8, chroma, ColorMatrix::Identity, Range::Full, out),
            1 => convert_color(planes, w, h, 8, chroma, ColorMatrix::Standard(StandardMatrix::Bt709), Range::Full, out),
            2 => convert_color(planes, w, h, 8, chroma, ColorMatrix::YCgCo, Range::Full, out),
            _ => {
                let tf = ColorTransform::new(crate::ColorGamut::Srgb, super::super::super::color::TransferKind::Linear);
                convert_color_hdr(planes, w, h, 8, chroma, ColorMatrix::Standard(StandardMatrix::Bt709), Range::Full, tf, None, out)
            }
        }
    }

    fn run_packed(
        y: &[u16],
        u: &[u16],
        v: &[u16],
        w: usize,
        h: usize,
        bpc: u32,
        chroma: Chroma,
        matrix: ColorMatrix,
        range: Range,
    ) -> Vec<u8> {
        let (cw, _) = chroma_dims(w, h, chroma);
        let mut out = Vec::with_capacity(w * h * 4);
        if bpc == 8 {
            let y8: Vec<u8> = y.iter().map(|&s| s as u8).collect();
            let u8p: Vec<u8> = u.iter().map(|&s| s as u8).collect();
            let v8p: Vec<u8> = v.iter().map(|&s| s as u8).collect();
            let planes = YuvPlanes { y: Plane::new(&y8, w), u: Plane::new(&u8p, cw), v: Plane::new(&v8p, cw) };
            convert_color(planes, w, h, 8, chroma, matrix, range, &mut out).unwrap();
        } else {
            let planes = YuvPlanes { y: Plane::new(y, w), u: Plane::new(u, cw), v: Plane::new(v, cw) };
            convert_color(planes, w, h, bpc, chroma, matrix, range, &mut out).unwrap();
        }
        out
    }

    fn encode_ycbcr(rgb: [f64; 3], matrix: StandardMatrix, bpc: u32, range: Range) -> [u16; 3] {
        let (kr, kb) = matrix.kr_kb();
        let kg = 1.0 - kr - kb;
        let [r, g, b] = rgb;
        let y = kr * r + kg * g + kb * b;
        let cb = (b - y) / (2.0 * (1.0 - kb));
        let cr = (r - y) / (2.0 * (1.0 - kr));
        let p = RangeParams::new(bpc, range);
        let max = f64::from((1u32 << bpc) - 1);
        let q = |v: f64| v.round().clamp(0.0, max) as u16;
        [
            q(f64::from(p.y_bias) + y * f64::from(p.y_span)),
            q(f64::from(p.c_bias) + cb * f64::from(p.c_span)),
            q(f64::from(p.c_bias) + cr * f64::from(p.c_span)),
        ]
    }

    fn encode_ycgco(rgb: [f64; 3], bpc: u32, range: Range) -> [u16; 3] {
        let p = RangeParams::new(bpc, range);
        let [r, g, b] = rgb.map(|c| c * f64::from(p.y_span));
        let max = f64::from((1u32 << bpc) - 1);
        let q = |v: f64| v.round().clamp(0.0, max) as u16;
        [
            q(f64::from(p.y_bias) + 0.25 * r + 0.5 * g + 0.25 * b),
            q(f64::from(p.c_bias) - 0.25 * r + 0.5 * g - 0.25 * b),
            q(f64::from(p.c_bias) + 0.5 * r - 0.5 * b),
        ]
    }

    #[test]
    fn standard_matrices_roundtrip_primaries_across_depths_and_ranges() {
        let matrices = [
            StandardMatrix::Bt601,
            StandardMatrix::Bt709,
            StandardMatrix::Bt2020,
            StandardMatrix::Fcc,
            StandardMatrix::Smpte240,
            StandardMatrix::Bt470_6,
        ];
        let colors: [(&str, [f64; 3], [u8; 3], bool); 9] = [
            ("black", [0.0, 0.0, 0.0], [0, 0, 0], true),
            ("white", [1.0, 1.0, 1.0], [255, 255, 255], true),
            ("red", [1.0, 0.0, 0.0], [255, 0, 0], false),
            ("green", [0.0, 1.0, 0.0], [0, 255, 0], false),
            ("blue", [0.0, 0.0, 1.0], [0, 0, 255], false),
            ("cyan", [0.0, 1.0, 1.0], [0, 255, 255], false),
            ("magenta", [1.0, 0.0, 1.0], [255, 0, 255], false),
            ("yellow", [1.0, 1.0, 0.0], [255, 255, 0], false),
            ("midgray", [0.5, 0.5, 0.5], [128, 128, 128], false),
        ];
        let samplings = [(Chroma::Cs444, "444"), (Chroma::Cs422, "422"), (Chroma::Cs420, "420")];
        for matrix in matrices {
            for range in [Range::Limited, Range::Full] {
                for bpc in [8u32, 10, 12, 16] {
                    for (chroma, cname) in samplings {
                        let (cw, ch) = chroma_dims(3, 3, chroma);
                        for (label, rgb, exp, exact) in colors {
                            let [y, u, v] = encode_ycbcr(rgb, matrix, bpc, range);
                            let (up, vp) = (vec![u; cw * ch], vec![v; cw * ch]);
                            let out = run_packed(&[y; 9], &up, &vp, 3, 3, bpc, chroma, ColorMatrix::Standard(matrix), range);
                            let tol = u8::from(!exact);
                            for px in out.as_chunks::<4>().0 {
                                assert_eq!(px[3], 255);
                                for c in 0..3 {
                                    assert!(
                                        px[c].abs_diff(exp[c]) <= tol,
                                        "{matrix:?} {range:?} {bpc}b {cname} {label}: got {px:?}, want {exp:?}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn matrices_produce_distinct_outputs_for_same_chroma() {
        let greens = [StandardMatrix::Bt601, StandardMatrix::Bt709, StandardMatrix::Bt2020].map(|m| {
            run_packed(&[128], &[40], &[220], 1, 1, 8, Chroma::Cs444, ColorMatrix::Standard(m), Range::Full)[1]
        });
        assert_eq!(greens, [93, 101, 90]);
    }

    #[test]
    fn identity_gbr_and_ycgco_across_depths_and_ranges() {
        for bpc in [8u32, 10, 12, 16] {
            for range in [Range::Limited, Range::Full] {
                let p = RangeParams::new(bpc, range);
                let (lo, hi) = (p.y_bias as u16, (p.y_bias + p.y_span) as u16);
                let g = [lo, hi, lo, hi, lo];
                let b = [lo, hi, lo, lo, hi];
                let r = [lo, hi, hi, lo, lo];
                let out = run_packed(&g, &b, &r, 5, 1, bpc, Chroma::Cs444, ColorMatrix::Identity, range);
                assert_eq!(
                    out,
                    [0, 0, 0, 255, 255, 255, 255, 255, 255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255],
                    "GBR {bpc}b {range:?}"
                );
                let primaries = [
                    ([0.0, 0.0, 0.0], [0u8, 0, 0]),
                    ([1.0, 1.0, 1.0], [255, 255, 255]),
                    ([1.0, 0.0, 0.0], [255, 0, 0]),
                    ([0.0, 1.0, 0.0], [0, 255, 0]),
                    ([0.0, 0.0, 1.0], [0, 0, 255]),
                ];
                for (rgb, exp) in primaries {
                    let [y, u, v] = encode_ycgco(rgb, bpc, range);
                    let got = run_packed(&[y], &[u], &[v], 1, 1, bpc, Chroma::Cs444, ColorMatrix::YCgCo, range);
                    assert_eq!(got[3], 255);
                    for c in 0..3 {
                        assert!(got[c].abs_diff(exp[c]) <= 1, "YCgCo {bpc}b {range:?}: got {got:?}, want {exp:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn monochrome_400_limited_full_and_clamping() {
        let mut out8 = Vec::with_capacity(20);
        let y8 = [0u8, 16, 126, 235, 255];
        convert_mono(Plane::new(&y8, 5), 5, 1, 8, Range::Limited, &mut out8).unwrap();
        assert_eq!(out8, [0, 0, 0, 255, 0, 0, 0, 255, 128, 128, 128, 255, 255, 255, 255, 255, 255, 255, 255, 255]);
        convert_mono(Plane::new(&y8, 5), 5, 1, 8, Range::Full, &mut out8).unwrap();
        assert_eq!([out8[0], out8[4], out8[16]], [0, 16, 255]);

        for (bpc, mid_full, lo_lim, hi_lim) in
            [(10u32, 512u16, 64u16, 940u16), (12, 2048, 256, 3760), (16, 32768, 4096, 60160)]
        {
            let mut out = Vec::with_capacity(12);
            convert_mono(Plane::new(&[0u16, mid_full, u16::MAX], 3), 3, 1, bpc, Range::Full, &mut out).unwrap();
            assert_eq!([out[0], out[4], out[8]], [0, 128, 255]);
            convert_mono(Plane::new(&[0u16, lo_lim, hi_lim], 3), 3, 1, bpc, Range::Limited, &mut out).unwrap();
            assert_eq!([out[0], out[4], out[8]], [0, 0, 255]);
        }
    }

    #[test]
    fn odd_dimensions_subsampling_and_padded_strides() {
        fn px(buf: &[u8], x: usize, y: usize) -> &[u8] { &buf[(y * 3 + x) * 4..(y * 3 + x + 1) * 4] }
        let m = ColorMatrix::Standard(StandardMatrix::Bt709);
        let y_packed = [128u16; 9];
        let packed_out = run_packed(&y_packed, &[40, 220, 200, 60], &[220, 40, 200, 60], 3, 3, 8, Chroma::Cs420, m, Range::Full);
        // Stride 5 with poison padding (0x55) and a tight last row (2 * 5 + 3 = 13).
        let y_padded = [128u8, 128, 128, 0x55, 0x55, 128, 128, 128, 0x55, 0x55, 128, 128, 128];
        let u_padded = [40u8, 220, 0x55, 200, 60];
        let v_padded = [220u8, 40, 0x55, 200, 60];
        let mut padded_out = Vec::with_capacity(36);
        let planes = YuvPlanes { y: Plane::new(&y_padded, 5), u: Plane::new(&u_padded, 3), v: Plane::new(&v_padded, 3) };
        convert_color(planes, 3, 3, 8, Chroma::Cs420, m, Range::Full, &mut padded_out).unwrap();
        assert_eq!(packed_out.as_slice(), padded_out.as_slice());

        assert_eq!(px(&packed_out, 0, 0), px(&packed_out, 1, 0));
        assert_eq!(px(&packed_out, 0, 0), px(&packed_out, 0, 1));
        assert_ne!(px(&packed_out, 0, 0), px(&packed_out, 2, 0));
        assert_ne!(px(&packed_out, 0, 0), px(&packed_out, 0, 2));
        assert_eq!(px(&packed_out, 0, 2), px(&packed_out, 1, 2));
        assert_ne!(px(&packed_out, 0, 2), px(&packed_out, 2, 2));

        let out422 = run_packed(&y_packed, &[40, 220, 200, 60, 100, 180], &[220, 40, 200, 60, 180, 100], 3, 3, 8, Chroma::Cs422, m, Range::Full);
        assert_eq!(px(&out422, 0, 0), px(&out422, 1, 0));
        assert_ne!(px(&out422, 0, 0), px(&out422, 0, 1));
        assert_eq!(px(&out422, 0, 1), px(&out422, 1, 1));
        assert_ne!(px(&out422, 0, 1), px(&out422, 2, 1));
    }

    #[test]
    fn rejects_invalid_planes_dimensions_and_matrices() {
        let mut out = Vec::with_capacity(16);
        let buf4 = [128u8; 4];
        let ok = Plane::new(&buf4, 2);
        let ok3 = YuvPlanes { y: ok, u: ok, v: ok };
        let bt601 = ColorMatrix::Standard(StandardMatrix::Bt601);
        assert!(convert_mono(ok, 0, 1, 8, Range::Full, &mut out).is_err());
        assert!(convert_mono(ok, 1, 0, 8, Range::Full, &mut out).is_err());
        assert!(convert_mono(Plane::new(&[0u8; 4], 1), 2, 2, 8, Range::Full, &mut out).is_err());
        assert!(convert_mono(Plane::new(&[0u8; 4], usize::MAX), 2, 2, 8, Range::Full, &mut out).is_err());
        let short_u = YuvPlanes { y: ok, u: Plane::new(&[128u8; 1], 2), v: ok };
        assert!(convert_color(short_u, 2, 2, 8, Chroma::Cs444, bt601, Range::Full, &mut out).is_err());
        assert!(convert_mono(ok, 2, 2, 8, Range::Full, &mut Vec::with_capacity(15)).is_err());
        assert!(convert_mono(ok, 2, 2, 9, Range::Full, &mut out).is_err());
        assert!(convert_mono(ok, 2, 2, 10, Range::Full, &mut out).is_err());
        assert!(convert_color(ok3, 2, 2, 8, Chroma::Cs420, ColorMatrix::Identity, Range::Full, &mut out).is_err());
        assert!(convert_color(ok3, 2, 2, 8, Chroma::Mono, bt601, Range::Full, &mut out).is_err());
        for (kr, kb) in [(0.5, 0.5), (f64::NAN, 0.1), (f64::INFINITY, 0.0)] {
            assert!(YcbcrTransform::new(StandardMatrix::Custom(kr, kb), 8, Range::Full).is_err());
        }
        // Reject unsupported BT.2020 constant-luminance (10); BT.2020 NCL (9) succeeds.
        assert!(matrix_from_cicp(10).is_err());
        assert!(matrix_from_cicp(9).is_ok());
    }

    #[test]
    fn alpha_plane_writes_straight_and_unpremultiplied() {
        let mut pixels = [64u8, 0, 128, 99, 200, 100, 50, 99];
        write_alpha_plane(Plane::new(&[128u8, 0], 2), 2, 1, 8, Range::Full, &mut pixels, false).unwrap();
        assert_eq!(pixels, [64, 0, 128, 128, 200, 100, 50, 0]);
        write_alpha_plane(Plane::new(&[128u8, 0], 2), 2, 1, 8, Range::Full, &mut pixels, true).unwrap();
        assert_eq!(pixels, [128, 0, 255, 128, 0, 0, 0, 0]);

        let mut p10 = [0u8; 12];
        write_alpha_plane(Plane::new(&[64u16, 502, 940], 3), 3, 1, 10, Range::Limited, &mut p10, false).unwrap();
        assert_eq!([p10[3], p10[7], p10[11]], [0, 128, 255]);
    }

    #[test]
    fn hdr_10_and_12_bit_conversion_tonemaps_before_8_bit_quantization() {
        use super::super::super::color::TransferKind;
        use crate::ColorGamut;

        let pq = ColorTransform::new(ColorGamut::Bt2020, TransferKind::Pq);
        let hlg = ColorTransform::new(ColorGamut::Bt2020, TransferKind::Hlg);

        // 10-bit full-range PQ: 393 and 395 both quantize to 8-bit 98, yet remain distinct when
        // converted directly from u16 planes before 8-bit quantization.
        let y_pair = [393u16, 395u16];
        let mut mono_out = Vec::with_capacity(8);
        convert_mono_hdr(Plane::new(&y_pair, 2), 2, 1, 10, Range::Full, pq, None, &mut mono_out).unwrap();
        assert!(mono_out[4] > mono_out[0], "got {mono_out:?}");

        // 10-bit and 12-bit limited-range BT.2020 PQ/HLG neutral ramps stay monotonic and map
        // black -> 0, peak -> 255, and PQ diffuse white brighter than naive 8-bit quantization.
        for (bpc, lo, hi, mid) in [(10u32, 64u16, 940u16, 573u16), (12, 256, 3760, 2292)] {
            let chroma_mid = 1u16 << (bpc - 1);
            let y = [0u16, lo, mid, hi];
            let uv = [chroma_mid; 4];
            let planes = YuvPlanes { y: Plane::new(&y, 4), u: Plane::new(&uv, 4), v: Plane::new(&uv, 4) };
            for tf in [pq, hlg] {
                let mut out = Vec::with_capacity(16);
                convert_color_hdr(planes, 4, 1, bpc, Chroma::Cs444, ColorMatrix::Standard(StandardMatrix::Bt2020), Range::Limited, tf, None, &mut out).unwrap();
                assert_eq!([out[0], out[4], out[12]], [0, 0, 255]);
                assert!(out[8] > out[4] && out[8] < out[12], "{bpc}b {tf:?}: {out:?}");
            }
            let mut pq_out = Vec::with_capacity(16);
            let mut raw_out = Vec::with_capacity(16);
            convert_color_hdr(planes, 4, 1, bpc, Chroma::Cs444, ColorMatrix::Standard(StandardMatrix::Bt2020), Range::Limited, pq, None, &mut pq_out).unwrap();
            convert_color(planes, 4, 1, bpc, Chroma::Cs444, ColorMatrix::Standard(StandardMatrix::Bt2020), Range::Limited, &mut raw_out).unwrap();
            assert!(pq_out[8] > raw_out[8] + 50, "{bpc}b pq={} raw={}", pq_out[8], raw_out[8]);
        }

        // Reject invalid custom matrix in HDR float path as well.
        assert!(YcbcrFloat::new(StandardMatrix::Custom(0.5, 0.5), 10, Range::Full).is_err());
    }

    #[test]
    fn premultiplied_hdr_unpremultiplies_before_transfer_and_tonemap() {
        use super::super::super::color::TransferKind;
        use crate::ColorGamut;

        let linear = ColorTransform::new(ColorGamut::Srgb, TransferKind::Linear);
        let pq = ColorTransform::new(ColorGamut::Srgb, TransferKind::Pq);
        let hlg = ColorTransform::new(ColorGamut::Srgb, TransferKind::Hlg);

        // Linear premultiplied 0.25 at alpha 0.5 -> straight 0.5 -> sRGB ~188 (not 255).
        // Also cover alpha == 0 (zeroed) and rgb > alpha (clamped to 1.0 -> 255).
        let y8 = [64u8, 200, 200];
        let a8 = [128u8, 0, 64];
        let premul8 = PremulAlpha::new(AlphaSamples::U8(Plane::new(&a8, 3)), 8, Range::Full).unwrap();
        let mut out8 = Vec::with_capacity(12);
        convert_mono_hdr(Plane::new(&y8, 3), 3, 1, 8, Range::Full, linear, Some(premul8), &mut out8).unwrap();
        assert_eq!(out8, [188, 188, 188, 128, 0, 0, 0, 0, 255, 255, 255, 64]);

        // 10-bit Identity GBR and YCbCr color paths (odd width 3 exercises pair + tail).
        let c10 = [256u16, 256, 800];
        let a10 = [512u16, 0, 200];
        let premul10 = PremulAlpha::new(AlphaSamples::U16(Plane::new(&a10, 3)), 10, Range::Full).unwrap();
        let gbr = YuvPlanes { y: Plane::new(&c10, 3), u: Plane::new(&c10, 3), v: Plane::new(&c10, 3) };
        let mut out10 = Vec::with_capacity(12);
        convert_color_hdr(gbr, 3, 1, 10, Chroma::Cs444, ColorMatrix::Identity, Range::Full, linear, Some(premul10), &mut out10).unwrap();
        assert_eq!(out10, [188, 188, 188, 128, 0, 0, 0, 0, 255, 255, 255, 50]);

        let uv10 = [512u16, 512];
        let yuv = YuvPlanes { y: Plane::new(&c10, 3), u: Plane::new(&uv10, 2), v: Plane::new(&uv10, 2) };
        let mut yuv_out = Vec::with_capacity(12);
        convert_color_hdr(yuv, 3, 1, 10, Chroma::Cs420, ColorMatrix::Standard(StandardMatrix::Bt709), Range::Full, linear, Some(premul10), &mut yuv_out).unwrap();
        assert_eq!(yuv_out, [188, 188, 188, 128, 0, 0, 0, 0, 255, 255, 255, 50]);

        // PQ and HLG 10-bit 256 at alpha 512 unpremultiply to straight 0.5 before EOTF/OETF.
        for tf in [pq, hlg] {
            let mut out = Vec::with_capacity(12);
            convert_mono_hdr(Plane::new(&c10, 3), 3, 1, 10, Range::Full, tf, Some(premul10), &mut out).unwrap();
            let want = tf.map_mono_to_srgb_u8(0.5);
            assert_eq!(&out[0..4], &[want, want, want, 128], "{tf:?}");
            assert_eq!(&out[4..8], &[0, 0, 0, 0], "{tf:?}");
            assert_eq!(&out[8..12], &[255, 255, 255, 50], "{tf:?}");
        }

        // Undersized alpha plane is rejected cleanly.
        let short_a = PremulAlpha::new(AlphaSamples::U8(Plane::new(&[128u8], 1)), 8, Range::Full).unwrap();
        assert!(convert_mono_hdr(Plane::new(&y8, 3), 3, 1, 8, Range::Full, linear, Some(short_a), &mut out8).is_err());
    }
}
