//! SDR AVIF plane-to-RGBA8 conversion with direct slice writes and paired 4:2:0/4:2:2 chroma.

use super::super::invalid;
use super::super::picture::{Chroma, Plane};
use super::{
    ColorMatrix, Range, RangeParams, Sample, StandardMatrix, YuvPlanes, chroma_dims, validate_bpc,
    validate_dst_cap, write_sampled,
};
use crate::ImageError;

/// Fractional precision bits for the 8-bit fixed-point inverse YCbCr matrix (higher bit depths
/// shift by `FIXED_SHIFT + (bpc - 8)` so coefficients keep >= 20 significant bits at every depth).
const FIXED_SHIFT: u32 = 20;

#[derive(Clone, Copy, Debug)]
pub(super) struct YcbcrTransform {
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
    pub(super) fn new(matrix: StandardMatrix, bpc: u32, range: Range) -> Result<Self, ImageError> {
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
    fn chroma_terms(self, u: i32, v: i32) -> (i64, i64, i64) {
        let cb = i64::from(u) - self.c_bias;
        let cr = i64::from(v) - self.c_bias;
        (
            self.round + self.cr_r * cr,
            self.round - self.cr_g * cr - self.cb_g * cb,
            self.round + self.cb_b * cb,
        )
    }

    #[inline]
    fn apply_luma(self, y: i32, chroma: (i64, i64, i64)) -> [u8; 4] {
        let ys = (i64::from(y) - self.y_bias) * self.y_coef;
        let r = ((ys + chroma.0) >> self.shift).clamp(0, 255) as u8;
        let g = ((ys + chroma.1) >> self.shift).clamp(0, 255) as u8;
        let b = ((ys + chroma.2) >> self.shift).clamp(0, 255) as u8;
        [r, g, b, 255]
    }

    #[inline]
    fn pixel(self, y: i32, u: i32, v: i32) -> [u8; 4] {
        self.apply_luma(y, self.chroma_terms(u, v))
    }
}

pub(super) fn convert_mono<T: Sample>(
    y_plane: Plane<'_, T>,
    w: usize,
    h: usize,
    bpc: u32,
    range: Range,
    pixels: &mut Vec<u8>,
) -> Result<(), ImageError> {
    validate_bpc::<T>(bpc)?;
    let total = validate_dst_cap(w, h, pixels.capacity())?;
    y_plane.validate(w, h)?;
    let params = RangeParams::new(bpc, range);
    pixels.resize(total, 0);
    let dst = pixels.as_chunks_mut::<4>().0;
    for (row, d_row) in dst.chunks_exact_mut(w).enumerate() {
        for (&v, px) in y_plane.row(row, w).iter().zip(d_row) {
            let g = params.scale_y(v.to_i32() - params.y_bias);
            *px = [g, g, g, 255];
        }
    }
    Ok(())
}

pub(super) fn convert_color<T: Sample>(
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
    let total = validate_dst_cap(w, h, pixels.capacity())?;
    planes.y.validate(w, h)?;
    let (cw, ch) = chroma_dims(w, h, chroma);
    planes.u.validate(cw, ch)?;
    planes.v.validate(cw, ch)?;

    match matrix {
        ColorMatrix::Identity => {
            pixels.resize(total, 0);
            write_gbr(planes, w, RangeParams::new(bpc, range), pixels.as_chunks_mut::<4>().0);
        }
        ColorMatrix::YCgCo => {
            let params = RangeParams::new(bpc, range);
            write_sampled(planes, w, h, cw, chroma, None, pixels, |y, u, v, _| ycgco_pixel(y, u, v, params));
        }
        ColorMatrix::Standard(m) => {
            let transform = YcbcrTransform::new(m, bpc, range)?;
            pixels.resize(total, 0);
            let dst = pixels.as_chunks_mut::<4>().0;
            match chroma {
                Chroma::Cs420 => write_ycbcr_420(planes, w, h, cw, transform, dst),
                Chroma::Cs422 => write_ycbcr_422(planes, w, cw, transform, dst),
                Chroma::Cs444 => write_ycbcr_444(planes, w, transform, dst),
                Chroma::Mono => unreachable!("monochrome rejected above"),
            }
        }
    }
    Ok(())
}

#[inline]
fn write_ycbcr_row_half_x<T: Sample>(
    y_row: &[T],
    u_row: &[T],
    v_row: &[T],
    dst_row: &mut [[u8; 4]],
    transform: YcbcrTransform,
) {
    let (y_pairs, y_rem) = y_row.as_chunks::<2>();
    let (d_pairs, d_rem) = dst_row.as_chunks_mut::<2>();
    for (((yp, dp), &u), &v) in y_pairs.iter().zip(d_pairs).zip(u_row).zip(v_row) {
        let chroma = transform.chroma_terms(u.to_i32(), v.to_i32());
        dp[0] = transform.apply_luma(yp[0].to_i32(), chroma);
        dp[1] = transform.apply_luma(yp[1].to_i32(), chroma);
    }
    if let (Some(&y), Some(d)) = (y_rem.first(), d_rem.first_mut()) {
        let tail = y_pairs.len();
        *d = transform.pixel(y.to_i32(), u_row[tail].to_i32(), v_row[tail].to_i32());
    }
}

fn write_ycbcr_420<T: Sample>(
    planes: YuvPlanes<'_, T>,
    w: usize,
    h: usize,
    cw: usize,
    transform: YcbcrTransform,
    dst: &mut [[u8; 4]],
) {
    let mut row_pairs = dst.chunks_exact_mut(w * 2);
    for (cy, pair) in row_pairs.by_ref().enumerate() {
        let (d_row0, d_row1) = pair.split_at_mut(w);
        let (y0_pairs, y0_rem) = planes.y.row(cy * 2, w).as_chunks::<2>();
        let (y1_pairs, y1_rem) = planes.y.row(cy * 2 + 1, w).as_chunks::<2>();
        let u_row = planes.u.row(cy, cw);
        let v_row = planes.v.row(cy, cw);
        let (d0_pairs, d0_rem) = d_row0.as_chunks_mut::<2>();
        let (d1_pairs, d1_rem) = d_row1.as_chunks_mut::<2>();
        for (((((y0p, y1p), d0p), d1p), &u), &v) in y0_pairs
            .iter()
            .zip(y1_pairs)
            .zip(d0_pairs)
            .zip(d1_pairs)
            .zip(u_row)
            .zip(v_row)
        {
            let chroma = transform.chroma_terms(u.to_i32(), v.to_i32());
            d0p[0] = transform.apply_luma(y0p[0].to_i32(), chroma);
            d0p[1] = transform.apply_luma(y0p[1].to_i32(), chroma);
            d1p[0] = transform.apply_luma(y1p[0].to_i32(), chroma);
            d1p[1] = transform.apply_luma(y1p[1].to_i32(), chroma);
        }
        if let (Some(&y0), Some(&y1), Some(d0), Some(d1)) =
            (y0_rem.first(), y1_rem.first(), d0_rem.first_mut(), d1_rem.first_mut())
        {
            let tail = y0_pairs.len();
            let chroma = transform.chroma_terms(u_row[tail].to_i32(), v_row[tail].to_i32());
            *d0 = transform.apply_luma(y0.to_i32(), chroma);
            *d1 = transform.apply_luma(y1.to_i32(), chroma);
        }
    }
    let rem = row_pairs.into_remainder();
    if !rem.is_empty() {
        let last_cy = h / 2;
        write_ycbcr_row_half_x(
            planes.y.row(last_cy * 2, w),
            planes.u.row(last_cy, cw),
            planes.v.row(last_cy, cw),
            rem,
            transform,
        );
    }
}

fn write_ycbcr_422<T: Sample>(
    planes: YuvPlanes<'_, T>,
    w: usize,
    cw: usize,
    transform: YcbcrTransform,
    dst: &mut [[u8; 4]],
) {
    for (row, d_row) in dst.chunks_exact_mut(w).enumerate() {
        write_ycbcr_row_half_x(
            planes.y.row(row, w),
            planes.u.row(row, cw),
            planes.v.row(row, cw),
            d_row,
            transform,
        );
    }
}

fn write_ycbcr_444<T: Sample>(
    planes: YuvPlanes<'_, T>,
    w: usize,
    transform: YcbcrTransform,
    dst: &mut [[u8; 4]],
) {
    for (row, d_row) in dst.chunks_exact_mut(w).enumerate() {
        let y_row = planes.y.row(row, w);
        let u_row = planes.u.row(row, w);
        let v_row = planes.v.row(row, w);
        for (((&y, &u), &v), px) in y_row.iter().zip(u_row).zip(v_row).zip(d_row) {
            *px = transform.pixel(y.to_i32(), u.to_i32(), v.to_i32());
        }
    }
}

fn write_gbr<T: Sample>(planes: YuvPlanes<'_, T>, w: usize, params: RangeParams, dst: &mut [[u8; 4]]) {
    for (row, d_row) in dst.chunks_exact_mut(w).enumerate() {
        // AV1 / H.273 Identity order: plane 0 = G, plane 1 = B, plane 2 = R.
        let g_row = planes.y.row(row, w);
        let b_row = planes.u.row(row, w);
        let r_row = planes.v.row(row, w);
        for (((&g, &b), &r), px) in g_row.iter().zip(b_row).zip(r_row).zip(d_row) {
            *px = [
                params.scale_y(r.to_i32() - params.y_bias),
                params.scale_y(g.to_i32() - params.y_bias),
                params.scale_y(b.to_i32() - params.y_bias),
                255,
            ];
        }
    }
}

/// Inverse YCgCo to RGBA8; range expansion applies after the transform, matching `yuv` 0.8.
#[inline]
fn ycgco_pixel(y: i32, u: i32, v: i32, params: RangeParams) -> [u8; 4] {
    let (yv, cg, co) = (y - params.y_bias, u - params.c_bias, v - params.c_bias);
    let t = yv - cg;
    [
        params.scale_y(t + co),
        params.scale_y(yv + cg),
        params.scale_y(t - co),
        255,
    ]
}
