//! Exact `f64` separable area resampling for extreme downscale ratios (`> 16,384×` along either
//! axis) where 24-bit fixed-point tap weights would quantize unevenly or allocate large weight
//! tables. Accumulates interior integer taps in `u64` and fractional boundary taps in `f64` with
//! `O(dst_width)` scratch memory.

use super::area::{
    ALIVE_ROW_STRIDE, ALIVE_SRC_STRIDE, ResampleDims, SourcePixel, alloc_rgba_out, try_vec_zeroed,
};
use super::srgb::SRGB;
use crate::ImageError;

/// Computes the exact `f64` source span `[s0, s1]` and integer tap bounds `[start, end)` for one
/// destination index `d` along an axis of length `src_len -> dst_len`.
#[inline(always)]
fn axis_span_f64(src_len: u32, dst_len: u32, d: u32) -> (f64, f64, u32, u32, f64) {
    let src_f = f64::from(src_len);
    let dst_f = f64::from(dst_len);
    let s0 = (f64::from(d) * src_f / dst_f).min(src_f);
    let s1 = if d + 1 == dst_len {
        src_f
    } else {
        (f64::from(d + 1) * src_f / dst_f).min(src_f)
    };
    let start = (s0.floor() as u32).min(src_len.saturating_sub(1));
    let end = (s1.ceil() as u32).clamp(start + 1, src_len);
    let span_len = (s1 - s0).max(f64::EPSILON);
    (s0, s1, start, end, span_len)
}

/// Horizontal exact `f64` linear-light filter for one opaque pixel row.
#[inline]
fn horiz_opaque_f64<P: SourcePixel>(row: &[P], w: u32, nw: u32, horiz: &mut [[f64; 3]]) {
    let dec = &SRGB.decode_u16;
    for (d, acc) in (0..nw).zip(horiz.iter_mut()) {
        let (s0, s1, start, end, span_len) = axis_span_f64(w, nw, d);
        if start + 1 == end {
            let [r, g, b] = row[start as usize].rgb();
            *acc = [
                f64::from(dec[r as usize]),
                f64::from(dec[g as usize]),
                f64::from(dec[b as usize]),
            ];
            continue;
        }
        let w0 = (f64::from(start + 1) - s0).max(0.0);
        let w1 = (s1 - f64::from(end - 1)).max(0.0);
        let [r0, g0, b0] = row[start as usize].rgb();
        let [r1, g1, b1] = row[(end - 1) as usize].rgb();
        let mut ir = 0u64;
        let mut ig = 0u64;
        let mut ib = 0u64;
        for p in &row[(start + 1) as usize..(end - 1) as usize] {
            let [pr, pg, pb] = p.rgb();
            ir += u64::from(dec[pr as usize]);
            ig += u64::from(dec[pg as usize]);
            ib += u64::from(dec[pb as usize]);
        }
        let inv = 1.0 / span_len;
        *acc = [
            (f64::from(dec[r0 as usize]) * w0 + ir as f64 + f64::from(dec[r1 as usize]) * w1) * inv,
            (f64::from(dec[g0 as usize]) * w0 + ig as f64 + f64::from(dec[g1 as usize]) * w1) * inv,
            (f64::from(dec[b0 as usize]) * w0 + ib as f64 + f64::from(dec[b1 as usize]) * w1) * inv,
        ];
    }
}

/// Horizontal exact `f64` linear-premultiplied filter for one straight-alpha RGBA8 row.
#[inline]
fn horiz_rgba_f64<P: SourcePixel, const PREMUL: bool>(row: &[P], w: u32, nw: u32, horiz: &mut [[f64; 4]]) {
    let dec = &SRGB.decode_u16;
    for (d, acc) in (0..nw).zip(horiz.iter_mut()) {
        let (s0, s1, start, end, span_len) = axis_span_f64(w, nw, d);
        if start + 1 == end {
            let p = row[start as usize];
            let pa = u64::from(p.alpha_u8());
            if pa == 0 {
                *acc = [0.0; 4];
            } else {
                let [r, g, b] = p.rgb();
                let af = pa as f64;
                let rf = if PREMUL { 255.0 } else { af };
                *acc = [
                    f64::from(dec[r as usize]) * rf,
                    f64::from(dec[g as usize]) * rf,
                    f64::from(dec[b as usize]) * rf,
                    af,
                ];
            }
            continue;
        }
        let w0 = (f64::from(start + 1) - s0).max(0.0);
        let w1 = (s1 - f64::from(end - 1)).max(0.0);
        let p0 = row[start as usize];
        let p1 = row[(end - 1) as usize];
        let a0 = f64::from(p0.alpha_u8()) * w0;
        let a1 = f64::from(p1.alpha_u8()) * w1;
        let rw0 = if PREMUL && p0.alpha_u8() != 0 { 255.0 * w0 } else { a0 };
        let rw1 = if PREMUL && p1.alpha_u8() != 0 { 255.0 * w1 } else { a1 };
        let [r0, g0, b0] = p0.rgb();
        let [r1, g1, b1] = p1.rgb();
        let mut ir = 0u64;
        let mut ig = 0u64;
        let mut ib = 0u64;
        let mut ia = 0u64;
        for p in &row[(start + 1) as usize..(end - 1) as usize] {
            let pa = u64::from(p.alpha_u8());
            if pa == 0 {
                continue;
            }
            let [pr, pg, pb] = p.rgb();
            let rw = if PREMUL { 255 } else { pa };
            ir += u64::from(dec[pr as usize]) * rw;
            ig += u64::from(dec[pg as usize]) * rw;
            ib += u64::from(dec[pb as usize]) * rw;
            ia += pa;
        }
        let inv = 1.0 / span_len;
        *acc = [
            (f64::from(dec[r0 as usize]) * rw0 + ir as f64 + f64::from(dec[r1 as usize]) * rw1) * inv,
            (f64::from(dec[g0 as usize]) * rw0 + ig as f64 + f64::from(dec[g1 as usize]) * rw1) * inv,
            (f64::from(dec[b0 as usize]) * rw0 + ib as f64 + f64::from(dec[b1 as usize]) * rw1) * inv,
            (a0 + ia as f64 + a1) * inv,
        ];
    }
}

#[inline(never)]
fn downsample_opaque_f64_inner(
    dims: ResampleDims,
    alive: &dyn Fn() -> bool,
    fill_row: &mut dyn FnMut(usize, &mut [[f64; 3]]),
) -> Option<Result<Vec<u8>, ImageError>> {
    let mut out = match alloc_rgba_out(dims.nw, dims.nh) {
        Ok(out) => out,
        Err(err) => return Some(Err(err)),
    };
    let srgb = &*SRGB;
    let mut horiz = match try_vec_zeroed(dims.nw as usize, [0.0f64; 3]) {
        Ok(v) => v,
        Err(err) => return Some(Err(err)),
    };
    let mut vert = match try_vec_zeroed(dims.nw as usize, [0.0f64; 3]) {
        Ok(v) => v,
        Err(err) => return Some(Err(err)),
    };
    for y in 0..dims.nh {
        if y % ALIVE_ROW_STRIDE == 0 && !alive() {
            return None;
        }
        vert.fill([0.0; 3]);
        let (y0, y1, ystart, yend, yspan) = axis_span_f64(dims.h, dims.nh, y);
        for (yi, sy) in (ystart..yend).enumerate() {
            if yi > 0 && yi % ALIVE_SRC_STRIDE == 0 && !alive() {
                return None;
            }
            let wy = f64::from(sy + 1).min(y1) - f64::from(sy).max(y0);
            if wy <= 0.0 {
                continue;
            }
            fill_row(sy as usize, &mut horiz);
            for (dst, hpx) in vert.iter_mut().zip(&horiz) {
                dst[0] += hpx[0] * wy;
                dst[1] += hpx[1] * wy;
                dst[2] += hpx[2] * wy;
            }
        }
        let inv_y = 1.0 / yspan;
        for v in &vert {
            let r = (v[0] * inv_y).round().clamp(0.0, 65535.0) as u16;
            let g = (v[1] * inv_y).round().clamp(0.0, 65535.0) as u16;
            let b = (v[2] * inv_y).round().clamp(0.0, 65535.0) as u16;
            out.extend_from_slice(&[
                srgb.encode_u16_opaque(r),
                srgb.encode_u16_opaque(g),
                srgb.encode_u16_opaque(b),
                255,
            ]);
        }
    }
    Some(Ok(out))
}

#[inline(never)]
fn downsample_rgba_f64_inner(
    dims: ResampleDims,
    alive: &dyn Fn() -> bool,
    fill_row: &mut dyn FnMut(usize, &mut [[f64; 4]]),
) -> Option<Result<Vec<u8>, ImageError>> {
    let mut out = match alloc_rgba_out(dims.nw, dims.nh) {
        Ok(out) => out,
        Err(err) => return Some(Err(err)),
    };
    let srgb = &*SRGB;
    let mut horiz = match try_vec_zeroed(dims.nw as usize, [0.0f64; 4]) {
        Ok(v) => v,
        Err(err) => return Some(Err(err)),
    };
    let mut vert = match try_vec_zeroed(dims.nw as usize, [0.0f64; 4]) {
        Ok(v) => v,
        Err(err) => return Some(Err(err)),
    };
    for y in 0..dims.nh {
        if y % ALIVE_ROW_STRIDE == 0 && !alive() {
            return None;
        }
        vert.fill([0.0; 4]);
        let (y0, y1, ystart, yend, yspan) = axis_span_f64(dims.h, dims.nh, y);
        for (yi, sy) in (ystart..yend).enumerate() {
            if yi > 0 && yi % ALIVE_SRC_STRIDE == 0 && !alive() {
                return None;
            }
            let wy = f64::from(sy + 1).min(y1) - f64::from(sy).max(y0);
            if wy <= 0.0 {
                continue;
            }
            fill_row(sy as usize, &mut horiz);
            for (dst, hpx) in vert.iter_mut().zip(&horiz) {
                dst[0] += hpx[0] * wy;
                dst[1] += hpx[1] * wy;
                dst[2] += hpx[2] * wy;
                dst[3] += hpx[3] * wy;
            }
        }
        let inv_y = 1.0 / yspan;
        for v in &vert {
            let va = v[3];
            let a = (va * inv_y).round().clamp(0.0, 255.0) as u8;
            if a == 0 || va <= 0.0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let inv_a = 1.0 / va;
                let r = (v[0] * inv_a).round().clamp(0.0, 65535.0) as u16;
                let g = (v[1] * inv_a).round().clamp(0.0, 65535.0) as u16;
                let b = (v[2] * inv_a).round().clamp(0.0, 65535.0) as u16;
                out.extend_from_slice(&[
                    srgb.encode_u16_opaque(r),
                    srgb.encode_u16_opaque(g),
                    srgb.encode_u16_opaque(b),
                    a,
                ]);
            }
        }
    }
    Some(Ok(out))
}

/// Exact `f64` separable area resampler for opaque inputs when either axis exceeds the 24-bit
/// fixed-point ratio ceiling, returning `None` if `alive` becomes false mid-resample.
#[inline]
pub(super) fn downsample_opaque_f64_alive<P: SourcePixel>(
    dims: ResampleDims, src: &[P], alive: &dyn Fn() -> bool,
) -> Option<Result<Vec<u8>, ImageError>> {
    let w_usize = dims.w as usize;
    downsample_opaque_f64_inner(dims, alive, &mut |sy, horiz| {
        horiz_opaque_f64(&src[sy * w_usize..(sy + 1) * w_usize], dims.w, dims.nw, horiz);
    })
}

/// Exact `f64` separable area resampler for translucent inputs when either axis exceeds the 24-bit
/// fixed-point ratio ceiling, returning `None` if `alive` becomes false mid-resample.
#[inline]
pub(super) fn downsample_rgba_f64_alive<P: SourcePixel, const PREMUL: bool>(
    dims: ResampleDims, src: &[P], alive: &dyn Fn() -> bool,
) -> Option<Result<Vec<u8>, ImageError>> {
    let w_usize = dims.w as usize;
    downsample_rgba_f64_inner(dims, alive, &mut |sy, horiz| {
        horiz_rgba_f64::<P, PREMUL>(&src[sy * w_usize..(sy + 1) * w_usize], dims.w, dims.nw, horiz);
    })
}
