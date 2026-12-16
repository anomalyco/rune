//! CELT band helpers: denormalization, anti-collapse, stereo merging, Haar/Hadamard shuffling,
//! and split-angle (`itheta`) decoding.

use core::f32::consts::{FRAC_1_SQRT_2, SQRT_2};

use super::super::range::{BITRES, RangeDecoder};
use super::NB_EBANDS;
use super::cwrs_vq::renormalise_vector;
use super::math::{
    bitexact_cos, bitexact_log2tan, celt_lcg_rand, exp2_f32, frac_mul16, isqrt32, sqrt_f32,
};
use super::tables::{
    E_BANDS, E_MEANS, LOG_N, MAX_BAND_SIZE, QTHETA_OFFSET, QTHETA_OFFSET_TWOPHASE, SHORT_MDCT_SIZE,
};

const ORDERY_TABLE: [usize; 30] = [
    1, 0, 3, 0, 2, 1, 7, 0, 4, 3, 6, 1, 5, 2, 15, 0, 8, 7, 12, 3, 11, 4, 14, 1, 9, 6, 13, 2, 10, 5,
];
const EXP2_TABLE8: [i32; 8] = [
    16_384, 17_866, 19_483, 21_247, 23_170, 25_267, 27_554, 30_048,
];
pub(super) const ONE_BIT: i32 = 1 << BITRES;

pub(super) struct BandCtx<'a, 'b> {
    pub band: usize,
    pub intensity: usize,
    pub spread: usize,
    pub tf_change: i32,
    pub rd: &'a mut RangeDecoder<'b>,
    pub remaining_bits: i32,
    pub seed: u32,
    pub disable_inv: bool,
}

pub(super) struct SplitCtx {
    pub inv: bool,
    pub imid: i32,
    pub iside: i32,
    pub delta: i32,
    pub itheta: i32,
    pub qalloc: i32,
}

/// Denormalizes unit-energy residual bands `x` into `freq` using `band_log_e + E_MEANS`.
pub(super) fn denormalise_bands(
    x: &[f32],
    freq: &mut [f32],
    band_log_e: &[f32],
    start: usize,
    end: usize,
    m: usize,
    silence: bool,
) {
    let n = m * SHORT_MDCT_SIZE;
    if silence || start >= end {
        freq[..n].fill(0.0);
        return;
    }
    let lead = m * E_BANDS[start];
    freq[..lead].fill(0.0);
    for i in start..end {
        let lo = m * E_BANDS[i];
        let hi = m * E_BANDS[i + 1];
        let lg = (band_log_e[i] + E_MEANS[i]).min(32.0);
        let g = exp2_f32(lg);
        for (dst, &src) in freq[lo..hi].iter_mut().zip(&x[lo..hi]) {
            *dst = src * g;
        }
    }
    let bound = m * E_BANDS[end];
    freq[bound..n].fill(0.0);
}

/// Inserts deterministic LCG noise into collapsed short-block slots during transients.
pub(super) fn anti_collapse(
    x_all: &mut [f32],
    collapse_masks: &[u8; 2 * NB_EBANDS],
    lm: usize,
    channels: usize,
    size: usize,
    start: usize,
    end: usize,
    log_e: &[f32; 2 * NB_EBANDS],
    prev1_log_e: &[f32; 2 * NB_EBANDS],
    prev2_log_e: &[f32; 2 * NB_EBANDS],
    pulses: &[i32; NB_EBANDS],
    mut seed: u32,
) {
    let sub_blocks = 1usize << lm;
    for (i, &pulse_bits) in pulses.iter().enumerate().take(end).skip(start) {
        let n0 = E_BANDS[i + 1] - E_BANDS[i];
        let depth = ((1 + pulse_bits) / (n0 as i32)) >> lm;
        let thresh = 0.5 * exp2_f32(-0.125 * (depth as f32));
        let sqrt_1 = 1.0 / sqrt_f32((n0 << lm) as f32);

        for c in 0..channels {
            let mut prev1 = prev1_log_e[c * NB_EBANDS + i];
            let mut prev2 = prev2_log_e[c * NB_EBANDS + i];
            if channels == 1 {
                prev1 = prev1.max(prev1_log_e[NB_EBANDS + i]);
                prev2 = prev2.max(prev2_log_e[NB_EBANDS + i]);
            }
            let e_diff = (log_e[c * NB_EBANDS + i] - prev1.min(prev2)).max(0.0);
            let mut r = 2.0 * exp2_f32(-e_diff);
            if lm == 3 {
                r *= SQRT_2;
            }
            r = r.min(thresh) * sqrt_1;

            let boffs = c * size + (E_BANDS[i] << lm);
            let band = &mut x_all[boffs..boffs + (n0 << lm)];
            let mask = collapse_masks[i * channels + c];
            let mut renormalize = false;
            for k in 0..sub_blocks {
                if (mask & (1u8 << k)) == 0 {
                    for j in 0..n0 {
                        seed = celt_lcg_rand(seed);
                        band[(j << lm) + k] = if (seed & 0x8000) != 0 { r } else { -r };
                    }
                    renormalize = true;
                }
            }
            if renormalize {
                renormalise_vector(band, 1.0);
            }
        }
    }
}

pub(super) fn stereo_merge(x: &mut [f32], y: &mut [f32], mid: f32) {
    let mut xp = 0.0f32;
    let mut side = 0.0f32;
    for (&xv, &yv) in x.iter().zip(y.iter()) {
        xp += yv * xv;
        side += yv * yv;
    }
    xp *= mid;
    let el = mid * mid + side - 2.0 * xp;
    let er = mid * mid + side + 2.0 * xp;
    if er < 6e-4 || el < 6e-4 {
        y.copy_from_slice(x);
        return;
    }
    let lgain = 1.0 / sqrt_f32(el);
    let rgain = 1.0 / sqrt_f32(er);
    for (xv, yv) in x.iter_mut().zip(y.iter_mut()) {
        let l = mid * *xv;
        let r = *yv;
        *xv = lgain * (l - r);
        *yv = rgain * (l + r);
    }
}

pub(super) fn deinterleave_hadamard(x: &mut [f32], n0: usize, stride: usize, hadamard: bool) {
    let n = n0 * stride;
    let mut tmp = [0.0f32; MAX_BAND_SIZE];
    if hadamard {
        let ordery = &ORDERY_TABLE[stride - 2..];
        for i in 0..stride {
            let dst_row = ordery[i] * n0;
            for j in 0..n0 {
                tmp[dst_row + j] = x[j * stride + i];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                tmp[i * n0 + j] = x[j * stride + i];
            }
        }
    }
    x[..n].copy_from_slice(&tmp[..n]);
}

pub(super) fn interleave_hadamard(x: &mut [f32], n0: usize, stride: usize, hadamard: bool) {
    let n = n0 * stride;
    let mut tmp = [0.0f32; MAX_BAND_SIZE];
    if hadamard {
        let ordery = &ORDERY_TABLE[stride - 2..];
        for i in 0..stride {
            let src_row = ordery[i] * n0;
            for j in 0..n0 {
                tmp[j * stride + i] = x[src_row + j];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                tmp[j * stride + i] = x[i * n0 + j];
            }
        }
    }
    x[..n].copy_from_slice(&tmp[..n]);
}

pub(super) fn haar1(x: &mut [f32], n0: usize, stride: usize) {
    let half = n0 >> 1;
    for i in 0..stride {
        for j in 0..half {
            let idx0 = stride * (2 * j) + i;
            let idx1 = stride * (2 * j + 1) + i;
            let tmp1 = FRAC_1_SQRT_2 * x[idx0];
            let tmp2 = FRAC_1_SQRT_2 * x[idx1];
            x[idx0] = tmp1 + tmp2;
            x[idx1] = tmp1 - tmp2;
        }
    }
}

fn compute_qn(n: usize, b: i32, offset: i32, pulse_cap: i32, stereo: bool) -> i32 {
    let mut n2 = 2 * (n as i32) - 1;
    if stereo && n == 2 {
        n2 -= 1;
    }
    let mut qb = (b + n2 * offset) / n2;
    qb = qb.min(b - pulse_cap - (4 << BITRES)).min(8 << BITRES);
    if qb < ((1i32 << BITRES) >> 1) {
        1
    } else {
        let qn = EXP2_TABLE8[(qb & 0x7) as usize] >> (14 - (qb >> BITRES));
        ((qn + 1) >> 1) << 1
    }
}

pub(super) fn decode_theta(
    ctx: &mut BandCtx<'_, '_>,
    n: usize,
    b: &mut i32,
    blocks: usize,
    blocks0: usize,
    lm: i32,
    stereo: bool,
    fill: &mut u32,
) -> SplitCtx {
    let pulse_cap = LOG_N[ctx.band] + lm * ONE_BIT;
    let offset = (pulse_cap >> 1)
        - if stereo && n == 2 {
            QTHETA_OFFSET_TWOPHASE
        } else {
            QTHETA_OFFSET
        };
    let mut qn = compute_qn(n, *b, offset, pulse_cap, stereo);
    if stereo && ctx.band >= ctx.intensity {
        qn = 1;
    }
    let tell = ctx.rd.tell_frac() as i32;
    let mut itheta = 0i32;
    let mut inv = false;

    if qn != 1 {
        let qn_u = qn as u32;
        if stereo && n > 2 {
            let p0 = 3u32;
            let x0 = qn_u / 2;
            let ft = p0 * (x0 + 1) + x0;
            let fs = ctx.rd.decode(ft);
            let x = if fs < (x0 + 1) * p0 {
                fs / p0
            } else {
                x0 + 1 + (fs - (x0 + 1) * p0)
            };
            let fl = if x <= x0 {
                p0 * x
            } else {
                (x - 1 - x0) + (x0 + 1) * p0
            };
            let fh = if x <= x0 {
                p0 * (x + 1)
            } else {
                (x - x0) + (x0 + 1) * p0
            };
            ctx.rd.update(fl, fh, ft);
            itheta = x as i32;
        } else if blocks0 > 1 || stereo {
            itheta = ctx.rd.dec_uint(qn_u + 1) as i32;
        } else {
            let half = qn_u >> 1;
            let ft = (half + 1) * (half + 1);
            let fm = ctx.rd.decode(ft);
            let (fl, fs, it) = if fm < ((half * (half + 1)) >> 1) {
                let it = (isqrt32(8 * fm + 1) - 1) >> 1;
                ((it * (it + 1)) >> 1, it + 1, it)
            } else {
                let it = (2 * (qn_u + 1) - isqrt32(8 * (ft - fm - 1) + 1)) >> 1;
                let rem = qn_u + 1 - it;
                (ft - ((rem * (rem + 1)) >> 1), rem, it)
            };
            itheta = it as i32;
            ctx.rd.update(fl, fl + fs, ft);
        }
        itheta = (itheta * 16_384) / qn;
    } else if stereo {
        if *b > 2 * ONE_BIT && ctx.remaining_bits > 2 * ONE_BIT {
            inv = ctx.rd.dec_bit_logp(2) != 0;
        }
        if ctx.disable_inv {
            inv = false;
        }
    }

    let qalloc = ctx.rd.tell_frac() as i32 - tell;
    *b -= qalloc;

    let (imid, iside, delta) = if itheta == 0 {
        *fill &= (1u32 << blocks) - 1;
        (32_767, 0, -16_384)
    } else if itheta == 16_384 {
        *fill &= ((1u32 << blocks) - 1) << blocks;
        (0, 32_767, 16_384)
    } else {
        let im = bitexact_cos(itheta);
        let is = bitexact_cos(16_384 - itheta);
        let d = frac_mul16(((n as i32) - 1) << 7, bitexact_log2tan(is, im));
        (im, is, d)
    };

    SplitCtx {
        inv,
        imid,
        iside,
        delta,
        itheta,
        qalloc,
    }
}
