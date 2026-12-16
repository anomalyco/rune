//! RFC 6716 §4.2.7.5 NLSF dequantization, stabilization, and NLSF-to-LPC conversion.
//!
//! Converts stage-1/stage-2 quantized Normalized Line Spectral Frequencies (Q15) into stable
//! Q12 autoregressive LPC prediction coefficients via Laroia weighting, minimum-spacing
//! stabilization (including RFC 8251 §7 saturation), Chebyshev polynomial expansion, Schur
//! reflection-coefficient stability checks (including RFC 8251 §6 overflow checks), and
//! bandwidth expansion.

use super::math::{
    MAX_LPC_ORDER, clz32, inverse32_varq, rshift_round, rshift_round64, sat16, shl, smlabb, smlawb,
    smmul, smulbb, smulww, sqrt_approx,
};
use super::tables::{LSF_COS_TAB_Q12, NlsfCodebook};

const NLSF_W_Q: i32 = 2;
const NLSF_QUANT_MAX_AMPLITUDE: i32 = 4;
/// `round(0.1 * 1_024)` — stage-2 dead-zone/midpoint offset in Q10.
const NLSF_QUANT_LEVEL_ADJ_Q10: i32 = 102;
const MAX_STABILIZE_LOOPS: usize = 20;

const POLY_QA: i32 = 16;
const INV_GAIN_QA: i32 = 24;
/// `round(0.99975 * 2^24)` — maximum reflection coefficient magnitude in Q24.
const A_LIMIT_Q24: i32 = 16_773_022;
/// `round(1e-4 * 2^30)` — reciprocal of maximum LPC prediction power gain (10^4).
const MIN_INV_PRED_GAIN_Q30: i32 = 107_374;
/// `round(0.999 * 65_536)` — initial chirp base when scaling oversized Q12 coefficients.
const SC_BASE_Q16: i32 = 65_470;
const MAX_LPC_SCALE_ITERS: usize = 10;
const MAX_LPC_STABILIZE_ITERS: i32 = 16;

/// Root insertion ordering that minimizes fixed-point rounding error in [`find_poly`].
const ORDERING_16: [usize; 16] = [0, 15, 8, 7, 4, 11, 12, 3, 2, 13, 10, 5, 6, 9, 14, 1];
const ORDERING_10: [usize; 10] = [0, 9, 6, 3, 4, 5, 8, 1, 2, 7];

/// Unpacks stage-2 entropy table offsets and backward prediction weights for `cb1_index`.
pub(super) fn nlsf_unpack(
    ec_ix: &mut [usize; MAX_LPC_ORDER],
    pred_q8: &mut [u8; MAX_LPC_ORDER],
    cb: &NlsfCodebook,
    cb1_index: usize,
) {
    let order = cb.order;
    let stride = (2 * NLSF_QUANT_MAX_AMPLITUDE + 1) as usize;
    let sel = &cb.ec_sel[cb1_index * (order / 2)..];
    let mut i = 0usize;
    while i < order {
        let entry = usize::from(sel[i / 2]);
        ec_ix[i] = ((entry >> 1) & 7) * stride;
        pred_q8[i] = cb.pred_q8[i + (entry & 1) * (order - 1)];
        ec_ix[i + 1] = ((entry >> 5) & 7) * stride;
        pred_q8[i + 1] = cb.pred_q8[i + ((entry >> 4) & 1) * (order - 1) + 1];
        i += 2;
    }
}

/// Decodes and stabilizes a Q15 NLSF vector from `nlsf_indices[0..=cb.order]`.
pub(super) fn nlsf_decode(
    nlsf_q15: &mut [i16; MAX_LPC_ORDER],
    nlsf_indices: &[i8; MAX_LPC_ORDER + 1],
    cb: &NlsfCodebook,
) {
    let order = cb.order;
    let cb1_index = nlsf_indices[0] as usize;
    let cb1_vec = &cb.cb1_nlsf_q8[cb1_index * order..(cb1_index + 1) * order];
    for i in 0..order {
        nlsf_q15[i] = i16::from(cb1_vec[i]) << 7;
    }

    let mut ec_ix = [0usize; MAX_LPC_ORDER];
    let mut pred_q8 = [0u8; MAX_LPC_ORDER];
    nlsf_unpack(&mut ec_ix, &mut pred_q8, cb, cb1_index);

    let mut res_q10 = [0i16; MAX_LPC_ORDER];
    residual_dequant(
        &mut res_q10[..order],
        &nlsf_indices[1..=order],
        &pred_q8[..order],
        i32::from(cb.quant_step_size_q16),
    );

    let mut weights_qw = [0i16; MAX_LPC_ORDER];
    laroia_weights(&mut weights_qw[..order], &nlsf_q15[..order]);

    for i in 0..order {
        let w_q9 = sqrt_approx(shl(i32::from(weights_qw[i]), 18 - NLSF_W_Q)).max(1);
        let val = i32::from(nlsf_q15[i]) + shl(i32::from(res_q10[i]), 14) / w_q9;
        nlsf_q15[i] = val.clamp(0, i32::from(i16::MAX)) as i16;
    }

    nlsf_stabilize(&mut nlsf_q15[..order], cb.delta_min_q15);
}

fn residual_dequant(
    out: &mut [i16],
    indices: &[i8],
    pred_coef_q8: &[u8],
    quant_step_size_q16: i32,
) {
    let mut prev_q10 = 0i32;
    for i in (0..out.len()).rev() {
        let pred_q10 = smulbb(prev_q10, i32::from(pred_coef_q8[i])) >> 8;
        let mut val = shl(i32::from(indices[i]), 10);
        if val > 0 {
            val -= NLSF_QUANT_LEVEL_ADJ_Q10;
        } else if val < 0 {
            val += NLSF_QUANT_LEVEL_ADJ_Q10;
        }
        prev_q10 = smlawb(pred_q10, val, quant_step_size_q16);
        out[i] = prev_q10 as i16;
    }
}

fn laroia_weights(out: &mut [i16], nlsf_q15: &[i16]) {
    let d = nlsf_q15.len();
    let num = 1i32 << (15 + NLSF_W_Q);
    let cap = i32::from(i16::MAX);

    let d0 = i32::from(nlsf_q15[0]).max(1);
    let mut prev = num / (i32::from(nlsf_q15[1]) - i32::from(nlsf_q15[0])).max(1);
    out[0] = (num / d0 + prev).min(cap) as i16;

    let mut k = 1usize;
    while k < d - 1 {
        let cur = num / (i32::from(nlsf_q15[k + 1]) - i32::from(nlsf_q15[k])).max(1);
        out[k] = (cur + prev).min(cap) as i16;
        prev = num / (i32::from(nlsf_q15[k + 2]) - i32::from(nlsf_q15[k + 1])).max(1);
        out[k + 1] = (cur + prev).min(cap) as i16;
        k += 2;
    }

    let last = num / ((1 << 15) - i32::from(nlsf_q15[d - 1])).max(1);
    out[d - 1] = (last + prev).min(cap) as i16;
}

/// Enforces `delta_min_q15` minimum spacing between consecutive Q15 NLSFs and `[0, 32768]`.
fn nlsf_stabilize(nlsf: &mut [i16], delta_min: &[i16]) {
    let len = nlsf.len();
    for _ in 0..MAX_STABILIZE_LOOPS {
        let mut min_diff = i32::from(nlsf[0]) - i32::from(delta_min[0]);
        let mut idx = 0usize;
        for i in 1..len {
            let diff = i32::from(nlsf[i]) - (i32::from(nlsf[i - 1]) + i32::from(delta_min[i]));
            if diff < min_diff {
                min_diff = diff;
                idx = i;
            }
        }
        let tail_diff = (1 << 15) - (i32::from(nlsf[len - 1]) + i32::from(delta_min[len]));
        if tail_diff < min_diff {
            min_diff = tail_diff;
            idx = len;
        }
        if min_diff >= 0 {
            return;
        }

        if idx == 0 {
            nlsf[0] = delta_min[0];
        } else if idx == len {
            nlsf[len - 1] = ((1 << 15) - i32::from(delta_min[len])) as i16;
        } else {
            let half_gap = i32::from(delta_min[idx]) >> 1;
            let mut min_center = half_gap;
            for &dm in &delta_min[..idx] {
                min_center += i32::from(dm);
            }
            let mut max_center = (1 << 15) - half_gap;
            for &dm in &delta_min[idx + 1..=len] {
                max_center -= i32::from(dm);
            }
            let mid = rshift_round(i32::from(nlsf[idx - 1]) + i32::from(nlsf[idx]), 1);
            let center = mid.clamp(min_center, max_center);
            nlsf[idx - 1] = (center - half_gap) as i16;
            nlsf[idx] = (i32::from(nlsf[idx - 1]) + i32::from(delta_min[idx])) as i16;
        }
    }

    // Fallback when iterative separation does not converge (RFC 8251 §7 saturating forward pass).
    nlsf.sort_unstable();
    nlsf[0] = nlsf[0].max(delta_min[0]);
    for i in 1..len {
        let floor = sat16(i32::from(nlsf[i - 1]).wrapping_add(i32::from(delta_min[i])));
        nlsf[i] = nlsf[i].max(floor);
    }
    nlsf[len - 1] = nlsf[len - 1].min(((1 << 15) - i32::from(delta_min[len])) as i16);
    for i in (0..len - 1).rev() {
        let ceil = nlsf[i + 1] - delta_min[i + 1];
        nlsf[i] = nlsf[i].min(ceil);
    }
}

/// Applies progressive chirp bandwidth expansion (`a[k] *= chirp^(k + 1)`) to Q12 coefficients.
pub(super) fn bwexpander(ar: &mut [i16], mut chirp_q16: i32) {
    let chirp_m1 = chirp_q16 - (1 << 16);
    if let Some((last, init)) = ar.split_last_mut() {
        for coeff in init {
            *coeff = rshift_round(chirp_q16.wrapping_mul(i32::from(*coeff)), 16) as i16;
            chirp_q16 += rshift_round(chirp_q16.wrapping_mul(chirp_m1), 16);
        }
        *last = rshift_round(chirp_q16.wrapping_mul(i32::from(*last)), 16) as i16;
    }
}

fn bwexpander_32(ar: &mut [i32], mut chirp_q16: i32) {
    let chirp_m1 = chirp_q16 - (1 << 16);
    if let Some((last, init)) = ar.split_last_mut() {
        for coeff in init {
            *coeff = smulww(chirp_q16, *coeff);
            chirp_q16 += rshift_round(chirp_q16.wrapping_mul(chirp_m1), 16);
        }
        *last = smulww(chirp_q16, *last);
    }
}

/// Computes the inverse prediction power gain in Q30 via step-down Schur recursion, returning `0`
/// if the filter is unstable or overflows Q24 (RFC 8251 §6).
pub(super) fn lpc_inverse_pred_gain(a_q12: &[i16], order: usize) -> i32 {
    let mut rows = [[0i32; MAX_LPC_ORDER]; 2];
    let mut cur = order & 1;
    let mut dc_resp = 0i32;
    for k in 0..order {
        let a = i32::from(a_q12[k]);
        dc_resp += a;
        rows[cur][k] = shl(a, INV_GAIN_QA - 12);
    }
    if dc_resp >= 4_096 {
        return 0;
    }

    let mut inv_gain_q30 = 1i32 << 30;
    for k in (1..order).rev() {
        let a_last = rows[cur][k];
        if a_last > A_LIMIT_Q24 || a_last < -A_LIMIT_Q24 {
            return 0;
        }
        let rc_q31 = -shl(a_last, 31 - INV_GAIN_QA);
        let rc_mult1_q30 = (1i32 << 30) - smmul(rc_q31, rc_q31);
        let mult2_q = 32 - clz32(rc_mult1_q30.wrapping_abs());
        let rc_mult2 = inverse32_varq(rc_mult1_q30, mult2_q + 30);
        inv_gain_q30 = shl(smmul(inv_gain_q30, rc_mult1_q30), 2);

        let old = cur;
        cur = k & 1;
        for n in 0..k {
            let cross =
                rshift_round64(i64::from(rows[old][k - n - 1]) * i64::from(rc_q31), 31) as i32;
            let tmp = rows[old][n].saturating_sub(cross);
            let scaled = rshift_round64(i64::from(tmp) * i64::from(rc_mult2), mult2_q);
            let Ok(coef) = i32::try_from(scaled) else {
                return 0;
            };
            rows[cur][n] = coef;
        }
    }

    let a0 = rows[cur][0];
    if a0 > A_LIMIT_Q24 || a0 < -A_LIMIT_Q24 {
        return 0;
    }
    let rc_q31 = -shl(a0, 31 - INV_GAIN_QA);
    let rc_mult1_q30 = (1i32 << 30) - smmul(rc_q31, rc_q31);
    shl(smmul(inv_gain_q30, rc_mult1_q30), 2)
}

/// Converts Q15 NLSFs of length `order` (`10` or `16`) to stable Q12 LPC coefficients.
pub(super) fn nlsf_to_a(
    a_q12: &mut [i16; MAX_LPC_ORDER],
    nlsf: &[i16; MAX_LPC_ORDER],
    order: usize,
) {
    let ordering: &[usize] = if order == 16 {
        &ORDERING_16
    } else {
        &ORDERING_10
    };
    let mut cos_lsf = [0i32; MAX_LPC_ORDER];
    for k in 0..order {
        let val = i32::from(nlsf[k]).max(0);
        let f_int = (val >> 8).min(127) as usize;
        let f_frac = val - ((f_int as i32) << 8);
        let c0 = i32::from(LSF_COS_TAB_Q12[f_int]);
        let delta = i32::from(LSF_COS_TAB_Q12[f_int + 1]) - c0;
        cos_lsf[ordering[k]] = rshift_round(shl(c0, 8) + delta * f_frac, 20 - POLY_QA);
    }

    let half = order / 2;
    let mut p_poly = [0i32; MAX_LPC_ORDER / 2 + 1];
    let mut q_poly = [0i32; MAX_LPC_ORDER / 2 + 1];
    find_poly(&mut p_poly, &cos_lsf, half);
    find_poly(&mut q_poly, &cos_lsf[1..], half);

    let mut a32 = [0i32; MAX_LPC_ORDER];
    for k in 0..half {
        let p_tmp = p_poly[k + 1].wrapping_add(p_poly[k]);
        let q_tmp = q_poly[k + 1].wrapping_sub(q_poly[k]);
        a32[k] = (-q_tmp).wrapping_sub(p_tmp);
        a32[order - k - 1] = q_tmp.wrapping_sub(p_tmp);
    }

    let shift = POLY_QA + 1 - 12;
    let mut scaled_down = false;
    for _ in 0..MAX_LPC_SCALE_ITERS {
        let mut max_abs = 0i32;
        let mut max_idx = 0usize;
        for (k, &v) in a32.iter().take(order).enumerate() {
            let av = v.wrapping_abs();
            if av > max_abs {
                max_abs = av;
                max_idx = k;
            }
        }
        let max_q12 = rshift_round(max_abs, shift);
        if max_q12 <= i32::from(i16::MAX) {
            scaled_down = true;
            break;
        }
        let capped = max_q12.min(163_838);
        let denom = ((capped * (max_idx as i32 + 1)) >> 2).max(1);
        let sc_q16 = SC_BASE_Q16 - shl(capped - i32::from(i16::MAX), 14) / denom;
        bwexpander_32(&mut a32[..order], sc_q16);
    }

    if scaled_down {
        for k in 0..order {
            a_q12[k] = rshift_round(a32[k], shift) as i16;
        }
    } else {
        for k in 0..order {
            a_q12[k] = sat16(rshift_round(a32[k], shift));
            a32[k] = shl(i32::from(a_q12[k]), shift);
        }
    }

    for iter in 0..MAX_LPC_STABILIZE_ITERS {
        if lpc_inverse_pred_gain(a_q12, order) >= MIN_INV_PRED_GAIN_Q30 {
            break;
        }
        bwexpander_32(&mut a32[..order], 65_536 - shl(2, iter));
        for k in 0..order {
            a_q12[k] = rshift_round(a32[k], shift) as i16;
        }
    }
}

#[inline]
fn find_poly(out: &mut [i32], c_lsf: &[i32], half: usize) {
    out[0] = shl(1, POLY_QA);
    out[1] = -c_lsf[0];
    for k in 1..half {
        let ftmp = c_lsf[2 * k];
        let prod_k = rshift_round64(i64::from(ftmp) * i64::from(out[k]), POLY_QA) as i32;
        out[k + 1] = shl(out[k - 1], 1).wrapping_sub(prod_k);
        for n in (2..=k).rev() {
            let prod = rshift_round64(i64::from(ftmp) * i64::from(out[n - 1]), POLY_QA) as i32;
            out[n] = out[n].wrapping_add(out[n - 2].wrapping_sub(prod));
        }
        out[1] = out[1].wrapping_sub(ftmp);
    }
}

/// Runs the Q12 LPC analysis (whitening) filter `out[n] = input[n] - sum(b[j] * input[n - 1 - j])`.
/// The first `order` output samples are zeroed.
pub(super) fn lpc_analysis_filter(out: &mut [i16], input: &[i16], b: &[i16], order: usize) {
    let len = out.len();
    for ix in order..len {
        let mut acc = smulbb(i32::from(input[ix - 1]), i32::from(b[0]));
        for j in 1..order {
            acc = smlabb(acc, i32::from(input[ix - 1 - j]), i32::from(b[j]));
        }
        let residual = shl(i32::from(input[ix]), 12).wrapping_sub(acc);
        out[ix] = sat16(rshift_round(residual, 12));
    }
    out[..order].fill(0);
}
