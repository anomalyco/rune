//! RFC 6716 §4.3.4 CELT residual band decoding, recursive partitioning, and folding.

use super::super::range::{BITRES, RangeDecoder};
use super::NB_EBANDS;
use super::cwrs_vq::{alg_unquant, renormalise_vector};
use super::folding::{
    BandCtx, ONE_BIT, decode_theta, deinterleave_hadamard, haar1, interleave_hadamard, stereo_merge,
};
use super::math::{celt_lcg_rand, sqrt_f32};
use super::rate::{bits2pulses, get_pulses, pulse_cache_row, pulses2bits};
use super::tables::{E_BANDS, MAX_BAND_SIZE, SHORT_MDCT_SIZE, SPREAD_AGGRESSIVE};

const BIT_INTERLEAVE_TABLE: [u32; 16] = [0, 1, 1, 1, 2, 3, 3, 3, 2, 3, 3, 3, 2, 3, 3, 3];
const BIT_DEINTERLEAVE_TABLE: [u32; 16] = [
    0x00, 0x03, 0x0C, 0x0F, 0x30, 0x33, 0x3C, 0x3F, 0xC0, 0xC3, 0xCC, 0xCF, 0xF0, 0xF3, 0xFC, 0xFF,
];

fn unquant_band_n1(
    ctx: &mut BandCtx<'_, '_>,
    x: &mut [f32],
    y: Option<&mut [f32]>,
    lowband_out: Option<&mut [f32]>,
) -> u32 {
    let mut sign0 = 0u32;
    if ctx.remaining_bits >= ONE_BIT {
        sign0 = ctx.rd.dec_bits(1);
        ctx.remaining_bits -= ONE_BIT;
    }
    x[0] = if sign0 != 0 { -1.0 } else { 1.0 };
    if let Some(y_slice) = y {
        let mut sign1 = 0u32;
        if ctx.remaining_bits >= ONE_BIT {
            sign1 = ctx.rd.dec_bits(1);
            ctx.remaining_bits -= ONE_BIT;
        }
        y_slice[0] = if sign1 != 0 { -1.0 } else { 1.0 };
    }
    if let Some(out) = lowband_out {
        out[0] = x[0];
    }
    1
}

fn unquant_partition(
    ctx: &mut BandCtx<'_, '_>,
    x: &mut [f32],
    mut b: i32,
    mut blocks: usize,
    lowband: Option<&[f32]>,
    mut lm: i32,
    gain: f32,
    mut fill: u32,
) -> u32 {
    let mut n = x.len();
    let blocks0 = blocks;
    let cache = pulse_cache_row(ctx.band, lm);
    let max_idx = usize::from(cache[0]);

    if lm != -1 && b > i32::from(cache[max_idx]) + 12 && n > 2 {
        n >>= 1;
        lm -= 1;
        if blocks == 1 {
            fill = (fill & 1) | (fill << 1);
        }
        blocks = (blocks + 1) >> 1;

        let sctx = decode_theta(ctx, n, &mut b, blocks, blocks0, lm, false, &mut fill);
        let mid = (1.0 / 32_768.0) * (sctx.imid as f32);
        let side = (1.0 / 32_768.0) * (sctx.iside as f32);
        let mut delta = sctx.delta;

        if blocks0 > 1 && (sctx.itheta & 0x3fff) != 0 {
            if sctx.itheta > 8_192 {
                delta -= delta >> (4 - lm);
            } else {
                delta = 0.min(delta + (((n as i32) << BITRES) >> (5 - lm)));
            }
        }
        let mut mbits = if b <= 0 {
            0
        } else {
            ((b - delta) / 2).clamp(0, b)
        };
        let mut sbits = b - mbits;
        ctx.remaining_bits -= sctx.qalloc;

        let (x_lo, x_hi) = x.split_at_mut(n);
        let (lb_lo, lb_hi) = match lowband {
            Some(lb) => (Some(&lb[..n]), Some(&lb[n..2 * n])),
            None => (None, None),
        };
        let shift_cm = blocks0 >> 1;
        let rebalance_start = ctx.remaining_bits;
        if mbits >= sbits {
            let cm0 = unquant_partition(ctx, x_lo, mbits, blocks, lb_lo, lm, gain * mid, fill);
            let rebalance = mbits - (rebalance_start - ctx.remaining_bits);
            if rebalance > 3 * ONE_BIT && sctx.itheta != 0 {
                sbits += rebalance - 3 * ONE_BIT;
            }
            let cm1 = unquant_partition(
                ctx,
                x_hi,
                sbits,
                blocks,
                lb_hi,
                lm,
                gain * side,
                fill >> blocks,
            );
            cm0 | (cm1 << shift_cm)
        } else {
            let cm1 = unquant_partition(
                ctx,
                x_hi,
                sbits,
                blocks,
                lb_hi,
                lm,
                gain * side,
                fill >> blocks,
            );
            let rebalance = sbits - (rebalance_start - ctx.remaining_bits);
            if rebalance > 3 * ONE_BIT && sctx.itheta != 16_384 {
                mbits += rebalance - 3 * ONE_BIT;
            }
            let cm0 = unquant_partition(ctx, x_lo, mbits, blocks, lb_lo, lm, gain * mid, fill);
            (cm1 << shift_cm) | cm0
        }
    } else {
        let mut q = bits2pulses(ctx.band, lm, b);
        let mut curr_bits = pulses2bits(ctx.band, lm, q);
        ctx.remaining_bits -= curr_bits;
        while ctx.remaining_bits < 0 && q > 0 {
            ctx.remaining_bits += curr_bits;
            q -= 1;
            curr_bits = pulses2bits(ctx.band, lm, q);
            ctx.remaining_bits -= curr_bits;
        }
        if q != 0 {
            let k = get_pulses(q);
            alg_unquant(x, k, ctx.spread, blocks, ctx.rd, gain)
        } else {
            let cm_mask = (1u32 << blocks) - 1;
            fill &= cm_mask;
            if fill == 0 {
                x.fill(0.0);
                return 0;
            }
            let cm = if let Some(lb) = lowband {
                for (dst, &lv) in x.iter_mut().zip(lb.iter()) {
                    ctx.seed = celt_lcg_rand(ctx.seed);
                    let jitter = if (ctx.seed & 0x8000) != 0 {
                        1.0 / 256.0
                    } else {
                        -1.0 / 256.0
                    };
                    *dst = lv + jitter;
                }
                fill
            } else {
                for dst in x.iter_mut() {
                    ctx.seed = celt_lcg_rand(ctx.seed);
                    *dst = ((ctx.seed as i32) >> 20) as f32;
                }
                cm_mask
            };
            renormalise_vector(x, gain);
            cm
        }
    }
}

fn unquant_band(
    ctx: &mut BandCtx<'_, '_>,
    x: &mut [f32],
    b: i32,
    mut blocks: usize,
    lowband_in: Option<&[f32]>,
    lm: i32,
    lowband_out: Option<&mut [f32]>,
    gain: f32,
    mut fill: u32,
) -> u32 {
    let n = x.len();
    if n == 1 {
        return unquant_band_n1(ctx, x, None, lowband_out);
    }
    let long_blocks = blocks == 1;
    let mut n_b = n / blocks;
    let mut tf_change = ctx.tf_change;
    let recombine = if tf_change > 0 { tf_change as usize } else { 0 };

    let mut lb_buf = [0.0f32; MAX_BAND_SIZE];
    let has_lb = if let Some(src) = lowband_in {
        lb_buf[..n].copy_from_slice(&src[..n]);
        true
    } else {
        false
    };

    for k in 0..recombine {
        if has_lb {
            haar1(&mut lb_buf[..n], n >> k, 1usize << k);
        }
        fill = BIT_INTERLEAVE_TABLE[(fill & 0xF) as usize]
            | (BIT_INTERLEAVE_TABLE[((fill >> 4) & 0xF) as usize] << 2);
    }
    blocks >>= recombine;
    n_b <<= recombine;

    let mut time_divide = 0usize;
    while (n_b & 1) == 0 && tf_change < 0 {
        if has_lb {
            haar1(&mut lb_buf[..n], n_b, blocks);
        }
        fill |= fill << blocks;
        blocks <<= 1;
        n_b >>= 1;
        time_divide += 1;
        tf_change += 1;
    }
    let blocks0 = blocks;
    let n_b0 = n_b;

    if blocks0 > 1 && has_lb {
        deinterleave_hadamard(
            &mut lb_buf[..n],
            n_b >> recombine,
            blocks0 << recombine,
            long_blocks,
        );
    }

    let lb_ref = if has_lb { Some(&lb_buf[..n]) } else { None };
    let mut cm = unquant_partition(ctx, x, b, blocks, lb_ref, lm, gain, fill);

    if blocks0 > 1 {
        interleave_hadamard(x, n_b >> recombine, blocks0 << recombine, long_blocks);
    }
    n_b = n_b0;
    blocks = blocks0;
    for _ in 0..time_divide {
        blocks >>= 1;
        n_b <<= 1;
        cm |= cm >> blocks;
        haar1(x, n_b, blocks);
    }
    for k in 0..recombine {
        cm = BIT_DEINTERLEAVE_TABLE[(cm & 0xF) as usize];
        haar1(x, n >> k, 1usize << k);
    }
    blocks <<= recombine;

    if let Some(out) = lowband_out {
        let scale = sqrt_f32(n as f32);
        for (dst, &src) in out[..n].iter_mut().zip(x.iter()) {
            *dst = scale * src;
        }
    }
    cm & ((1u32 << blocks) - 1)
}

fn unquant_band_stereo(
    ctx: &mut BandCtx<'_, '_>,
    x: &mut [f32],
    y: &mut [f32],
    mut b: i32,
    blocks: usize,
    lowband: Option<&[f32]>,
    lm: i32,
    lowband_out: Option<&mut [f32]>,
    mut fill: u32,
) -> u32 {
    let n = x.len();
    if n == 1 {
        return unquant_band_n1(ctx, x, Some(y), lowband_out);
    }
    let orig_fill = fill;
    let sctx = decode_theta(ctx, n, &mut b, blocks, blocks, lm, true, &mut fill);
    let mid = (1.0 / 32_768.0) * (sctx.imid as f32);
    let side = (1.0 / 32_768.0) * (sctx.iside as f32);

    let cm = if n == 2 {
        let sbits = if sctx.itheta != 0 && sctx.itheta != 16_384 {
            ONE_BIT
        } else {
            0
        };
        let mbits = b - sbits;
        let swap = sctx.itheta > 8_192;
        ctx.remaining_bits -= sctx.qalloc + sbits;
        let sign_bit = if sbits != 0 {
            ctx.rd.dec_bits(1) as i32
        } else {
            0
        };
        let sign = (1 - 2 * sign_bit) as f32;
        let cm = if swap {
            let cm = unquant_band(
                ctx,
                y,
                mbits,
                blocks,
                lowband,
                lm,
                lowband_out,
                1.0,
                orig_fill,
            );
            x[0] = -sign * y[1];
            x[1] = sign * y[0];
            cm
        } else {
            let cm = unquant_band(
                ctx,
                x,
                mbits,
                blocks,
                lowband,
                lm,
                lowband_out,
                1.0,
                orig_fill,
            );
            y[0] = -sign * x[1];
            y[1] = sign * x[0];
            cm
        };
        x[0] *= mid;
        x[1] *= mid;
        y[0] *= side;
        y[1] *= side;
        let t0 = x[0];
        x[0] = t0 - y[0];
        y[0] = t0 + y[0];
        let t1 = x[1];
        x[1] = t1 - y[1];
        y[1] = t1 + y[1];
        cm
    } else {
        let mut mbits = if b <= 0 {
            0
        } else {
            ((b - sctx.delta) / 2).clamp(0, b)
        };
        let mut sbits = b - mbits;
        ctx.remaining_bits -= sctx.qalloc;
        let rebalance_start = ctx.remaining_bits;
        if mbits >= sbits {
            let cm0 = unquant_band(ctx, x, mbits, blocks, lowband, lm, lowband_out, 1.0, fill);
            let rebalance = mbits - (rebalance_start - ctx.remaining_bits);
            if rebalance > 3 * ONE_BIT && sctx.itheta != 0 {
                sbits += rebalance - 3 * ONE_BIT;
            }
            let cm1 = unquant_band(ctx, y, sbits, blocks, None, lm, None, side, fill >> blocks);
            cm0 | cm1
        } else {
            let cm0 = unquant_band(ctx, y, sbits, blocks, None, lm, None, side, fill >> blocks);
            let rebalance = sbits - (rebalance_start - ctx.remaining_bits);
            if rebalance > 3 * ONE_BIT && sctx.itheta != 16_384 {
                mbits += rebalance - 3 * ONE_BIT;
            }
            let cm1 = unquant_band(ctx, x, mbits, blocks, lowband, lm, lowband_out, 1.0, fill);
            cm0 | cm1
        }
    };

    if n != 2 {
        stereo_merge(x, y, mid);
    }
    if sctx.inv {
        for v in y.iter_mut() {
            *v = -*v;
        }
    }
    cm
}

fn special_hybrid_folding(
    norm: &mut [f32],
    norm2: &mut [f32],
    start: usize,
    m: usize,
    dual_stereo: bool,
) {
    let n1 = m * (E_BANDS[start + 1] - E_BANDS[start]);
    let n2 = m * (E_BANDS[start + 2] - E_BANDS[start + 1]);
    if n2 > n1 {
        let src_start = 2 * n1 - n2;
        norm.copy_within(src_start..n1, n1);
        if dual_stereo {
            norm2.copy_within(src_start..n1, n1);
        }
    }
}

/// Parameters for [`unquant_all_bands`].
pub(super) struct DecodeBandsParams<'a> {
    pub start: usize,
    pub end: usize,
    pub pulses: &'a [i32; NB_EBANDS],
    pub short_blocks: bool,
    pub spread: usize,
    pub dual_stereo: bool,
    pub intensity: usize,
    pub tf_res: &'a [i32; NB_EBANDS],
    pub total_bits: i32,
    pub balance: i32,
    pub lm: usize,
    pub coded_bands: usize,
    pub disable_inv: bool,
    pub channels: usize,
}

/// Decodes all normalized residual bands in `start..end` for mono or stereo CELT frames.
pub(super) fn unquant_all_bands(
    params: &DecodeBandsParams<'_>,
    x_all: &mut [f32],
    norm_buf: &mut [f32],
    collapse_masks: &mut [u8; 2 * NB_EBANDS],
    rd: &mut RangeDecoder<'_>,
    seed: &mut u32,
) {
    let m = 1usize << params.lm;
    let frame_size = m * SHORT_MDCT_SIZE;
    let blocks = if params.short_blocks { m } else { 1 };
    let norm_offset = m * E_BANDS[params.start];
    let norm_stride = m * E_BANDS[NB_EBANDS - 1] - norm_offset;
    let c_coded = params.channels;
    let (norm, norm2) = norm_buf.split_at_mut(norm_stride);
    let (x_ch, y_ch) = x_all.split_at_mut(frame_size);

    let mut dual_stereo = params.dual_stereo;
    let mut balance = params.balance;
    let mut lowband_offset = 0usize;
    let mut update_lowband = true;
    let mut lb_copy = [0.0f32; MAX_BAND_SIZE];
    let mut lb_copy2 = [0.0f32; MAX_BAND_SIZE];

    let mut ctx = BandCtx {
        band: params.start,
        intensity: params.intensity,
        spread: params.spread,
        tf_change: 0,
        rd,
        remaining_bits: 0,
        seed: *seed,
        disable_inv: params.disable_inv,
    };

    for i in params.start..params.end {
        ctx.band = i;
        let last = i + 1 == params.end;
        let lo = m * E_BANDS[i];
        let hi = m * E_BANDS[i + 1];
        let n = hi - lo;
        let tell = ctx.rd.tell_frac() as i32;

        if i != params.start {
            balance -= tell;
        }
        let remaining_bits = params.total_bits - tell - 1;
        ctx.remaining_bits = remaining_bits;
        let b = if i < params.coded_bands {
            let curr_balance = balance / 3.min((params.coded_bands - i) as i32);
            (params.pulses[i] + curr_balance)
                .min(remaining_bits + 1)
                .clamp(0, 16_383)
        } else {
            0
        };

        if (lo >= norm_offset + n || i == params.start + 1)
            && (update_lowband || lowband_offset == 0)
        {
            lowband_offset = i;
        }
        if i == params.start + 1 {
            special_hybrid_folding(norm, norm2, params.start, m, dual_stereo);
        }

        let tf_change = params.tf_res[i];
        ctx.tf_change = tf_change;

        let (effective_lowband, mut x_cm, mut y_cm) = if lowband_offset != 0
            && (params.spread != SPREAD_AGGRESSIVE || blocks > 1 || tf_change < 0)
        {
            let eff = (m * E_BANDS[lowband_offset]).saturating_sub(norm_offset + n);
            let mut fold_start = lowband_offset;
            while fold_start > 0 {
                fold_start -= 1;
                if m * E_BANDS[fold_start] <= eff + norm_offset {
                    break;
                }
            }
            let mut fold_end = lowband_offset - 1;
            loop {
                fold_end += 1;
                if fold_end >= i || m * E_BANDS[fold_end] >= eff + norm_offset + n {
                    break;
                }
            }
            let mut x_acc = 0u32;
            let mut y_acc = 0u32;
            for fold_i in fold_start..fold_end {
                x_acc |= u32::from(collapse_masks[fold_i * c_coded]);
                y_acc |= u32::from(collapse_masks[fold_i * c_coded + c_coded - 1]);
            }
            (Some(eff), x_acc, y_acc)
        } else {
            let full = (1u32 << blocks) - 1;
            (None, full, full)
        };

        if dual_stereo && i == params.intensity {
            dual_stereo = false;
            let limit = lo - norm_offset;
            for (n1, &n2) in norm[..limit].iter_mut().zip(&norm2[..limit]) {
                *n1 = 0.5 * (*n1 + n2);
            }
        }

        let lb_ref1 = if let Some(eff) = effective_lowband {
            lb_copy[..n].copy_from_slice(&norm[eff..eff + n]);
            Some(&lb_copy[..n])
        } else {
            None
        };
        let out_off = lo - norm_offset;
        let lm_i32 = params.lm as i32;

        if dual_stereo {
            let lb_ref2 = if let Some(eff) = effective_lowband {
                lb_copy2[..n].copy_from_slice(&norm2[eff..eff + n]);
                Some(&lb_copy2[..n])
            } else {
                None
            };
            let out1 = if last {
                None
            } else {
                Some(&mut norm[out_off..out_off + n])
            };
            let out2 = if last {
                None
            } else {
                Some(&mut norm2[out_off..out_off + n])
            };
            x_cm = unquant_band(
                &mut ctx,
                &mut x_ch[lo..hi],
                b / 2,
                blocks,
                lb_ref1,
                lm_i32,
                out1,
                1.0,
                x_cm,
            );
            y_cm = unquant_band(
                &mut ctx,
                &mut y_ch[lo..hi],
                b / 2,
                blocks,
                lb_ref2,
                lm_i32,
                out2,
                1.0,
                y_cm,
            );
        } else {
            let out1 = if last {
                None
            } else {
                Some(&mut norm[out_off..out_off + n])
            };
            let fill = x_cm | y_cm;
            if c_coded == 2 {
                x_cm = unquant_band_stereo(
                    &mut ctx,
                    &mut x_ch[lo..hi],
                    &mut y_ch[lo..hi],
                    b,
                    blocks,
                    lb_ref1,
                    lm_i32,
                    out1,
                    fill,
                );
            } else {
                x_cm = unquant_band(
                    &mut ctx,
                    &mut x_ch[lo..hi],
                    b,
                    blocks,
                    lb_ref1,
                    lm_i32,
                    out1,
                    1.0,
                    fill,
                );
            }
            y_cm = x_cm;
        }

        collapse_masks[i * c_coded] = x_cm as u8;
        collapse_masks[i * c_coded + c_coded - 1] = y_cm as u8;
        balance += params.pulses[i] + tell;
        update_lowband = b > ((n as i32) << BITRES);
    }

    *seed = ctx.seed;
}
