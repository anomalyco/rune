//! RFC 6716 §4.3.4.2 CWRS pulse-vector decoding and PVQ rotation/normalization.

use core::f64::consts::FRAC_PI_2;

use super::super::range::RangeDecoder;
use super::math::{sin_cos_f64, sqrt_f32};
use super::tables::{CELT_MAX_PULSES, EPSILON, MAX_BAND_SIZE, SPREAD_NONE};

const SPREAD_FACTOR: [usize; 3] = [15, 10, 5];

#[inline]
fn unext(u: &mut [u64], mut ui0: u64) {
    for j in 1..u.len() {
        let ui1 = u[j].saturating_add(u[j - 1]).saturating_add(ui0);
        u[j - 1] = ui0;
        ui0 = ui1;
    }
    if let Some(last) = u.last_mut() {
        *last = ui0;
    }
}

#[inline]
fn uprev(u: &mut [u64], mut ui0: u64) {
    for j in 1..u.len() {
        let ui1 = u[j].wrapping_sub(u[j - 1]).wrapping_sub(ui0);
        u[j - 1] = ui0;
        ui0 = ui1;
    }
    if let Some(last) = u.last_mut() {
        *last = ui0;
    }
}

/// Computes row `n` of `U(n, 0..=k + 1)` using overflow-safe `u64` arithmetic and returns
/// `V(n, k) = U(n, k) + U(n, k + 1)`.
///
/// Requires `n >= 2`, `k >= 1`, and `u.len() >= k + 2`.
pub fn ncwrs_urow(n: usize, k: usize, u: &mut [u64]) -> u64 {
    u[0] = 0;
    for (j, slot) in u.iter_mut().enumerate().take(k + 2).skip(1) {
        *slot = (2 * j - 1) as u64;
    }
    for _ in 2..n {
        unext(&mut u[1..k + 2], 1);
    }
    u[k].saturating_add(u[k + 1])
}

/// Unranks CWRS codeword `idx` (in `0..V(n, k)`) into signed pulse vector `y[..n]` and returns
/// the squared L2 norm `sum(y[j]^2)`. Destructively modifies `u[..=k + 1]`.
pub fn cwrsi(n: usize, mut k: usize, mut idx: u64, y: &mut [i32], u: &mut [u64]) -> f32 {
    let mut yy = 0.0f32;
    for (j, slot) in y.iter_mut().enumerate().take(n) {
        let p = u[k + 1];
        let neg = idx >= p;
        if neg {
            idx -= p;
        }
        let k0 = k;
        while k > 0 && u[k] > idx {
            k -= 1;
        }
        idx = idx.saturating_sub(u[k]);
        let mag = (k0 - k) as i32;
        let val = if neg { -mag } else { mag };
        *slot = val;
        let vf = val as f32;
        yy += vf * vf;
        if j + 1 < n {
            uprev(&mut u[..k + 2], 0);
        }
    }
    yy
}

/// Decodes an `n`-dimensional CWRS pulse vector of L1 norm `k` from `rd` into `y[..n]`,
/// returning its squared L2 norm `sum(y[j]^2)`.
pub(super) fn decode_pulses(y: &mut [i32], n: usize, k: usize, rd: &mut RangeDecoder<'_>) -> f32 {
    let mut u = [0u64; CELT_MAX_PULSES + 2];
    if n < 2 || k == 0 || k > CELT_MAX_PULSES {
        y[..n].fill(0);
        return 0.0;
    }
    let count = ncwrs_urow(n, k, &mut u);
    let ft = count.min(u64::from(u32::MAX)) as u32;
    let idx = u64::from(rd.dec_uint(ft));
    cwrsi(n, k, idx, y, &mut u)
}

fn exp_rotation1(x: &mut [f32], stride: usize, c: f32, s: f32) {
    let len = x.len();
    for i in 0..len.saturating_sub(stride) {
        let x1 = x[i];
        let x2 = x[i + stride];
        x[i + stride] = c * x2 + s * x1;
        x[i] = c * x1 - s * x2;
    }
    if len > 2 * stride {
        for i in (0..=(len - 2 * stride - 1)).rev() {
            let x1 = x[i];
            let x2 = x[i + stride];
            x[i + stride] = c * x2 + s * x1;
            x[i] = c * x1 - s * x2;
        }
    }
}

/// Applies the RFC 6716 §4.3.4.2 spreading Givens rotation (`dir < 0` for inverse/decode).
pub fn exp_rotation(x: &mut [f32], dir: i32, stride: usize, k: usize, spread: usize) {
    let len = x.len();
    if 2 * k >= len || spread == SPREAD_NONE || stride == 0 {
        return;
    }
    let factor = SPREAD_FACTOR[(spread - 1).min(2)];
    let gain = (len as f32) / ((len + factor * k) as f32);
    let theta = 0.5 * gain * gain;
    let (s64, c64) = sin_cos_f64(FRAC_PI_2 * f64::from(theta));
    let c = c64 as f32;
    let s = s64 as f32;

    let mut stride2 = 0usize;
    if len >= 8 * stride {
        stride2 = 1;
        while (stride2 * stride2 + stride2) * stride + (stride >> 2) < len {
            stride2 += 1;
        }
    }
    let sub_len = len / stride;
    for chunk in x.chunks_exact_mut(sub_len).take(stride) {
        if dir < 0 {
            if stride2 > 0 {
                exp_rotation1(chunk, stride2, s, c);
            }
            exp_rotation1(chunk, 1, c, s);
        } else {
            exp_rotation1(chunk, 1, c, -s);
            if stride2 > 0 {
                exp_rotation1(chunk, stride2, s, -c);
            }
        }
    }
}

fn normalise_residual(iy: &[i32], x: &mut [f32], ryy: f32, gain: f32) {
    let g = gain / sqrt_f32(ryy + EPSILON);
    for (dst, &src) in x.iter_mut().zip(iy.iter()) {
        *dst = g * (src as f32);
    }
}

fn extract_collapse_mask(iy: &[i32], n: usize, blocks: usize) -> u32 {
    if blocks <= 1 {
        return 1;
    }
    let n0 = n / blocks;
    let mut mask = 0u32;
    for i in 0..blocks {
        let mut acc = 0i32;
        for &v in &iy[i * n0..(i + 1) * n0] {
            acc |= v;
        }
        if acc != 0 {
            mask |= 1u32 << i;
        }
    }
    mask
}

/// Decodes a PVQ sub-vector (`alg_unquant`), normalizing to `gain`, undoing spreading, and
/// returning the per-sub-block non-zero collapse mask.
pub(super) fn alg_unquant(
    x: &mut [f32],
    k: usize,
    spread: usize,
    blocks: usize,
    rd: &mut RangeDecoder<'_>,
    gain: f32,
) -> u32 {
    let n = x.len();
    let mut iy = [0i32; MAX_BAND_SIZE];
    let ryy = decode_pulses(&mut iy[..n], n, k, rd);
    normalise_residual(&iy[..n], x, ryy, gain);
    exp_rotation(x, -1, blocks, k, spread);
    extract_collapse_mask(&iy[..n], n, blocks)
}

/// Scales `x` in place so its L2 norm equals `gain` (with an `EPSILON` floor).
pub fn renormalise_vector(x: &mut [f32], gain: f32) {
    let mut energy = EPSILON;
    for &v in x.iter() {
        energy += v * v;
    }
    let g = gain / sqrt_f32(energy);
    for v in x.iter_mut() {
        *v *= g;
    }
}
