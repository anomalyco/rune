//! RFC 6716 / libopus SILK Packet Loss Concealment (PLC) and frame-boundary gluing.

use super::math::{
    ChannelState, FrameControl, LTP_ORDER, MAX_FRAME_LEN, MAX_LPC_ORDER, MAX_SUBFRAME_LEN,
    TYPE_VOICED, clz32, inverse32_varq, next_rand, rshift_round, sat16, shl, smlawb, smulbb,
    smulwb, smulww, sqrt_approx, sum_sqr_shift,
};
use super::nlsf_lpc::{bwexpander, lpc_analysis_filter, lpc_inverse_pred_gain};

const HARM_ATT_Q15: [i32; 2] = [32_440, 31_130];
const RAND_ATT_V_Q15: [i32; 2] = [31_130, 26_214];
const RAND_ATT_UV_Q15: [i32; 2] = [32_440, 29_491];

/// `round(0.99 * 65_536)` — bandwidth expansion applied per lost frame.
const BWE_COEF_Q16: i32 = 64_881;
const V_PITCH_GAIN_START_MIN_Q14: i32 = 11_469;
const V_PITCH_GAIN_START_MAX_Q14: i32 = 15_565;
const MAX_PITCH_LAG_MS: usize = 18;
const RAND_BUF_SIZE: usize = 128;
const RAND_BUF_MASK: i32 = (RAND_BUF_SIZE - 1) as i32;
const LOG2_INV_LPC_GAIN_HIGH_THRES: i32 = 3;
const LOG2_INV_LPC_GAIN_LOW_THRES: i32 = 8;
const PITCH_DRIFT_FAC_Q16: i32 = 655;

fn plc_reset(ch: &mut ChannelState) {
    ch.plc.pitch_l_q8 = shl(ch.frame_len as i32, 7);
    ch.plc.prev_gain_q16 = [1 << 16, 1 << 16];
    ch.plc.subfr_len = 20;
    ch.plc.nb_subfr = 2;
}

/// Updates PLC state from a decoded frame (`lost == false`) or synthesizes a concealed frame.
pub(super) fn plc_process(
    ch: &mut ChannelState,
    ctrl: &mut FrameControl,
    frame: &mut [i16],
    lost: bool,
) {
    if ch.fs_khz != ch.plc.fs_khz {
        plc_reset(ch);
        ch.plc.fs_khz = ch.fs_khz;
    }
    if lost {
        plc_conceal(ch, ctrl, frame);
        ch.loss_cnt = ch.loss_cnt.saturating_add(1);
    } else {
        plc_update(ch, ctrl);
    }
}

fn plc_update(ch: &mut ChannelState, ctrl: &FrameControl) {
    ch.prev_signal_type = ch.indices.signal_type;
    if ch.indices.signal_type == TYPE_VOICED {
        let mut ltp_gain_q14 = 0i32;
        let last_pitch = ctrl.pitch_l[ch.nb_subfr - 1];
        for j in 0..ch.nb_subfr {
            if (j * ch.subfr_len) as i32 >= last_pitch {
                break;
            }
            let sf = ch.nb_subfr - 1 - j;
            let row = sf * LTP_ORDER;
            let mut sum = 0i32;
            for i in 0..LTP_ORDER {
                sum += i32::from(ctrl.ltp_coef_q14[row + i]);
            }
            if sum > ltp_gain_q14 {
                ltp_gain_q14 = sum;
                ch.plc
                    .ltp_coef_q14
                    .copy_from_slice(&ctrl.ltp_coef_q14[row..row + LTP_ORDER]);
                ch.plc.pitch_l_q8 = shl(ctrl.pitch_l[sf], 8);
            }
        }

        ch.plc.ltp_coef_q14.fill(0);
        ch.plc.ltp_coef_q14[LTP_ORDER / 2] = ltp_gain_q14 as i16;

        if ltp_gain_q14 < V_PITCH_GAIN_START_MIN_Q14 {
            // Widen before shifting: LTP codebook entry [0, 0, 2, 0, 0] gives ltp_gain_q14 = 256
            // and scale_q10 = 45_876, which smulbb would truncate to -19_660 and invert the tap.
            let scale_q10 = shl(V_PITCH_GAIN_START_MIN_Q14, 10) / ltp_gain_q14.max(1);
            for c in &mut ch.plc.ltp_coef_q14 {
                *c = ((i64::from(*c) * i64::from(scale_q10)) >> 10) as i16;
            }
        } else if ltp_gain_q14 > V_PITCH_GAIN_START_MAX_Q14 {
            let scale_q14 = shl(V_PITCH_GAIN_START_MAX_Q14, 14) / ltp_gain_q14.max(1);
            for c in &mut ch.plc.ltp_coef_q14 {
                *c = ((i64::from(*c) * i64::from(scale_q14)) >> 14) as i16;
            }
        }
    } else {
        ch.plc.pitch_l_q8 = shl((ch.fs_khz * MAX_PITCH_LAG_MS) as i32, 8);
        ch.plc.ltp_coef_q14.fill(0);
    }

    let order = ch.lpc_order;
    ch.plc.prev_lpc_q12[..order].copy_from_slice(&ctrl.pred_coef_q12[1][..order]);
    ch.plc.prev_ltp_scale_q14 = ctrl.ltp_scale_q14 as i16;
    ch.plc
        .prev_gain_q16
        .copy_from_slice(&ctrl.gains_q16[ch.nb_subfr - 2..ch.nb_subfr]);
    ch.plc.subfr_len = ch.subfr_len;
    ch.plc.nb_subfr = ch.nb_subfr;
}

fn plc_conceal(ch: &mut ChannelState, ctrl: &mut FrameControl, frame: &mut [i16]) {
    let mut exc_buf = [0i16; 2 * MAX_SUBFRAME_LEN];
    let mut s_ltp = [0i16; MAX_FRAME_LEN];
    let mut s_ltp_q14 = [0i32; 2 * MAX_FRAME_LEN];
    let prev_gain_q10 = [ch.plc.prev_gain_q16[0] >> 6, ch.plc.prev_gain_q16[1] >> 6];

    if ch.first_frame_after_reset {
        ch.plc.prev_lpc_q12.fill(0);
    }

    let plc_sf_len = ch.plc.subfr_len;
    let plc_nb_sf = ch.plc.nb_subfr;
    for k in 0..2 {
        let src_off = (k + plc_nb_sf - 2) * plc_sf_len;
        let dst_off = k * plc_sf_len;
        for i in 0..plc_sf_len {
            exc_buf[dst_off + i] = sat16(smulww(ch.exc_q14[src_off + i], prev_gain_q10[k]) >> 8);
        }
    }

    let (e1, s1) = sum_sqr_shift(&exc_buf[..plc_sf_len]);
    let (e2, s2) = sum_sqr_shift(&exc_buf[plc_sf_len..2 * plc_sf_len]);
    let rand_off = if (e1 >> s2.min(31)) < (e2 >> s1.min(31)) {
        ((plc_nb_sf - 1) * plc_sf_len).saturating_sub(RAND_BUF_SIZE)
    } else {
        (plc_nb_sf * plc_sf_len).saturating_sub(RAND_BUF_SIZE)
    };

    let att_idx = ch.loss_cnt.min(1) as usize;
    let harm_gain_q15 = HARM_ATT_Q15[att_idx];
    let mut rand_gain_q15 = if ch.prev_signal_type == TYPE_VOICED {
        RAND_ATT_V_Q15[att_idx]
    } else {
        RAND_ATT_UV_Q15[att_idx]
    };

    let order = ch.lpc_order;
    bwexpander(&mut ch.plc.prev_lpc_q12[..order], BWE_COEF_Q16);
    let a_q12 = ch.plc.prev_lpc_q12;

    let mut rand_scale_q14 = ch.plc.rand_scale_q14;
    if ch.loss_cnt == 0 {
        rand_scale_q14 = 1 << 14;
        if ch.prev_signal_type == TYPE_VOICED {
            for &c in &ch.plc.ltp_coef_q14 {
                rand_scale_q14 = rand_scale_q14.wrapping_sub(c);
            }
            rand_scale_q14 = rand_scale_q14.max(3_277);
            rand_scale_q14 = (smulbb(
                i32::from(rand_scale_q14),
                i32::from(ch.plc.prev_ltp_scale_q14),
            ) >> 14) as i16;
        } else {
            let inv_gain_q30 = lpc_inverse_pred_gain(&a_q12, order);
            let lo = (1 << 30) >> LOG2_INV_LPC_GAIN_LOW_THRES;
            let hi = (1 << 30) >> LOG2_INV_LPC_GAIN_HIGH_THRES;
            let down_q30 = shl(inv_gain_q30.clamp(lo, hi), LOG2_INV_LPC_GAIN_HIGH_THRES);
            rand_gain_q15 = smulwb(down_q30, rand_gain_q15) >> 14;
        }
    }

    let mut rand_seed = ch.plc.rand_seed;
    let max_lag = ch.fs_khz * MAX_PITCH_LAG_MS;
    let min_lag = ch.fs_khz * 2;
    let mut lag = rshift_round(ch.plc.pitch_l_q8, 8).clamp(min_lag as i32, max_lag as i32) as usize;
    let mut buf_idx = ch.ltp_mem_len;

    let idx = ch.ltp_mem_len - lag - order - LTP_ORDER / 2;
    let len = ch.ltp_mem_len - idx;
    lpc_analysis_filter(
        &mut s_ltp[idx..idx + len],
        &ch.out_buf[idx..idx + len],
        &a_q12[..order],
        order,
    );

    let inv_gain_q30 = inverse32_varq(ch.plc.prev_gain_q16[1], 46).min(i32::MAX >> 1);
    for i in idx + order..ch.ltp_mem_len {
        s_ltp_q14[i] = smulwb(inv_gain_q30, i32::from(s_ltp[i]));
    }

    for _ in 0..ch.nb_subfr {
        let pred_base = buf_idx - lag + LTP_ORDER / 2;
        for i in 0..ch.subfr_len {
            let off = pred_base + i;
            let mut ltp_q12 = 2i32;
            for t in 0..LTP_ORDER {
                ltp_q12 = smlawb(
                    ltp_q12,
                    s_ltp_q14[off - t],
                    i32::from(ch.plc.ltp_coef_q14[t]),
                );
            }
            rand_seed = next_rand(rand_seed);
            let ridx = ((rand_seed >> 25) & RAND_BUF_MASK) as usize;
            let exc = smlawb(
                ltp_q12,
                ch.exc_q14[rand_off + ridx],
                i32::from(rand_scale_q14),
            );
            s_ltp_q14[buf_idx] = shl(exc, 2);
            buf_idx += 1;
        }

        for c in &mut ch.plc.ltp_coef_q14 {
            *c = (smulbb(harm_gain_q15, i32::from(*c)) >> 15) as i16;
        }
        rand_scale_q14 = (smulbb(i32::from(rand_scale_q14), rand_gain_q15) >> 15) as i16;

        ch.plc.pitch_l_q8 = smlawb(ch.plc.pitch_l_q8, ch.plc.pitch_l_q8, PITCH_DRIFT_FAC_Q16)
            .min(shl(max_lag as i32, 8));
        lag = rshift_round(ch.plc.pitch_l_q8, 8).clamp(min_lag as i32, max_lag as i32) as usize;
    }

    let lpc_off = ch.ltp_mem_len - MAX_LPC_ORDER;
    s_ltp_q14[lpc_off..lpc_off + MAX_LPC_ORDER].copy_from_slice(&ch.s_lpc_q14_buf);
    for (i, slot) in frame.iter_mut().enumerate() {
        let base = lpc_off + MAX_LPC_ORDER + i;
        let mut pred_q10 = (order as i32) >> 1;
        for j in 0..order {
            pred_q10 = smlawb(pred_q10, s_ltp_q14[base - 1 - j], i32::from(a_q12[j]));
        }
        s_ltp_q14[base] = s_ltp_q14[base].wrapping_add(shl(pred_q10, 4));
        *slot = sat16(rshift_round(smulww(s_ltp_q14[base], prev_gain_q10[1]), 8));
    }
    ch.s_lpc_q14_buf.copy_from_slice(
        &s_ltp_q14[lpc_off + ch.frame_len..lpc_off + ch.frame_len + MAX_LPC_ORDER],
    );

    ch.plc.rand_seed = rand_seed;
    ch.plc.rand_scale_q14 = rand_scale_q14;
    ctrl.pitch_l.fill(lag as i32);
}

/// Smoothly fades a newly recovered good frame up from the concealed frame's energy level.
pub(super) fn plc_glue_frames(ch: &mut ChannelState, frame: &mut [i16]) {
    if ch.loss_cnt != 0 {
        let (energy, shift) = sum_sqr_shift(frame);
        ch.plc.conc_energy = energy;
        ch.plc.conc_energy_shift = shift;
        ch.plc.last_frame_lost = true;
        return;
    }

    if ch.plc.last_frame_lost {
        let (mut energy, shift) = sum_sqr_shift(frame);
        if shift > ch.plc.conc_energy_shift {
            ch.plc.conc_energy >>= (shift - ch.plc.conc_energy_shift).min(31);
        } else if shift < ch.plc.conc_energy_shift {
            energy >>= (ch.plc.conc_energy_shift - shift).min(31);
        }
        if energy > ch.plc.conc_energy {
            let lz = (clz32(ch.plc.conc_energy) - 1).max(0);
            ch.plc.conc_energy = shl(ch.plc.conc_energy, lz);
            energy >>= (24 - lz).clamp(0, 31);
            let frac_q24 = ch.plc.conc_energy / energy.max(1);
            let mut gain_q16 = shl(sqrt_approx(frac_q24), 4);
            let slope_q16 = shl(((1 << 16) - gain_q16) / (frame.len() as i32), 2);
            for slot in frame.iter_mut() {
                *slot = smulwb(gain_q16, i32::from(*slot)) as i16;
                gain_q16 += slope_q16;
                if gain_q16 > (1 << 16) {
                    break;
                }
            }
        }
    }
    ch.plc.last_frame_lost = false;
}
