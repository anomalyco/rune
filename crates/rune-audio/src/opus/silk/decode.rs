//! RFC 6716 §4.2.7–§4.2.8 SILK side-info decoding, parameter reconstruction, core synthesis,
//! and Comfort Noise Generation (CNG).

use super::RangeDecoder;
use super::math::{
    ChannelState, CodingMode, DecodeKind, FrameControl, LTP_ORDER, MAX_FRAME_LEN, MAX_LPC_ORDER,
    MAX_NB_SUBFR, MAX_SUBFRAME_LEN, TYPE_NO_VOICE_ACTIVITY, TYPE_VOICED, div32_varq,
    inverse32_varq, log2lin, lshift_sat32, next_rand, rshift_round, sat16, shl, smlawb, smultt,
    smulwb, smulww, sqrt_approx,
};
use super::nlsf_lpc::{bwexpander, lpc_analysis_filter, nlsf_decode, nlsf_to_a, nlsf_unpack};
use super::plc::{plc_glue_frames, plc_process};
use super::pulses::decode_pulses;
use super::tables::{
    DELTA_GAIN_ICDF, GAIN_ICDF, LTP_GAIN_ICDF_PTRS, LTP_PER_INDEX_ICDF, LTP_SCALE_ICDF,
    LTP_SCALES_Q14, LTP_VQ_PTRS_Q7, NLSF_EXT_ICDF, NLSF_INTERP_FACTOR_ICDF,
    PITCH_CONTOUR_10MS_ICDF, PITCH_CONTOUR_10MS_NB_ICDF, PITCH_CONTOUR_ICDF, PITCH_CONTOUR_NB_ICDF,
    PITCH_DELTA_ICDF, PITCH_LAG_ICDF, PITCH_STAGE2, PITCH_STAGE2_10MS, PITCH_STAGE3,
    PITCH_STAGE3_10MS, QUANT_OFFSETS_Q10, TYPE_OFFSET_NO_VAD_ICDF, TYPE_OFFSET_VAD_ICDF,
    UNIFORM4_ICDF, UNIFORM6_ICDF, UNIFORM8_ICDF,
};

const NLSF_QUANT_MAX_AMPLITUDE: i32 = 4;
const N_LEVELS_QGAIN: i32 = 64;
const MAX_DELTA_GAIN_QUANT: i32 = 36;
const MIN_DELTA_GAIN_QUANT: i32 = -4;
/// `(2 * 128) / 6 + 16 * 128` — minimum Q7 log2 gain offset.
const GAIN_OFFSET: i32 = 2_090;
/// `(65_536 * (((88 - 2) * 128) / 6)) / (64 - 1)` — Q16 gain-step scale.
const GAIN_INV_SCALE_Q16: i32 = 1_907_825;
const MAX_LOG2_GAIN_Q7: i32 = 3_967;

const BWE_AFTER_LOSS_Q16: i32 = 63_570;
const QUANT_LEVEL_ADJUST_Q10: i32 = 80;
/// `round(0.25 * 16_384)` — smoothing center tap when transitioning from voiced PLC to unvoiced.
const LTP_TRANSITION_TAP_Q14: i16 = 4_096;

const MIN_PITCH_LAG_MS: i32 = 2;
const MAX_PITCH_LAG_MS: i32 = 18;

const CNG_BUF_MASK_MAX: usize = 255;
const CNG_GAIN_SMTH_Q16: i32 = 4_634;
const CNG_GAIN_SMTH_THRESHOLD_Q16: i32 = 46_396;
const CNG_NLSF_SMTH_Q16: i32 = 16_348;

/// Decodes a single 10 ms or 20 ms SILK frame for one channel into `out[..ch.frame_len]`.
pub(super) fn decode_single_frame(
    ch: &mut ChannelState,
    rd: &mut RangeDecoder<'_>,
    out: &mut [i16],
    kind: DecodeKind,
    coding: CodingMode,
) {
    let mut ctrl = FrameControl::zeroed();
    let frame_len = ch.frame_len;
    let frame_idx = ch.n_frames_decoded;

    let decode_payload =
        kind == DecodeKind::Normal || (kind == DecodeKind::Lbrr && ch.lbrr_flags[frame_idx]);

    if decode_payload {
        let mut pulses = [0i32; MAX_FRAME_LEN];
        decode_indices(ch, rd, frame_idx, kind == DecodeKind::Lbrr, coding);
        decode_pulses(
            rd,
            &mut pulses,
            ch.indices.signal_type,
            ch.indices.quant_offset_type,
            frame_len,
        );
        decode_parameters(ch, &mut ctrl, coding);
        decode_core(ch, &mut ctrl, &mut out[..frame_len], &pulses);
        plc_process(ch, &mut ctrl, &mut out[..frame_len], false);
        ch.loss_cnt = 0;
        ch.prev_signal_type = ch.indices.signal_type;
        ch.first_frame_after_reset = false;
    } else {
        plc_process(ch, &mut ctrl, &mut out[..frame_len], true);
    }

    let mv_len = ch.ltp_mem_len - frame_len;
    ch.out_buf.copy_within(frame_len..frame_len + mv_len, 0);
    ch.out_buf[mv_len..mv_len + frame_len].copy_from_slice(&out[..frame_len]);

    cng_process(ch, &ctrl, &mut out[..frame_len]);
    plc_glue_frames(ch, &mut out[..frame_len]);

    ch.lag_prev = ctrl.pitch_l[ch.nb_subfr - 1];
}

/// Decodes side-information entropy indices for frame `frame_idx` (RFC 6716 §4.2.7).
pub(super) fn decode_indices(
    ch: &mut ChannelState,
    rd: &mut RangeDecoder<'_>,
    frame_idx: usize,
    is_lbrr: bool,
    coding: CodingMode,
) {
    let type_offset = if is_lbrr || ch.vad_flags[frame_idx] {
        rd.dec_icdf(&TYPE_OFFSET_VAD_ICDF, 8) as u8 + 2
    } else {
        rd.dec_icdf(&TYPE_OFFSET_NO_VAD_ICDF, 8) as u8
    };
    ch.indices.signal_type = type_offset >> 1;
    ch.indices.quant_offset_type = type_offset & 1;

    if coding == CodingMode::Conditional {
        ch.indices.gains_indices[0] = rd.dec_icdf(&DELTA_GAIN_ICDF, 8) as i8;
    } else {
        let msb = rd.dec_icdf(&GAIN_ICDF[usize::from(ch.indices.signal_type)], 8) as i32;
        let lsb = rd.dec_icdf(&UNIFORM8_ICDF, 8) as i32;
        ch.indices.gains_indices[0] = ((msb << 3) + lsb) as i8;
    }
    for i in 1..ch.nb_subfr {
        ch.indices.gains_indices[i] = rd.dec_icdf(&DELTA_GAIN_ICDF, 8) as i8;
    }

    let cb = ch.nlsf_cb();
    let voiced_row = usize::from(ch.indices.signal_type >> 1) * cb.n_vectors;
    let cb1_idx = rd.dec_icdf(&cb.cb1_icdf[voiced_row..], 8);
    ch.indices.nlsf_indices[0] = cb1_idx as i8;

    let mut ec_ix = [0usize; MAX_LPC_ORDER];
    let mut pred_q8 = [0u8; MAX_LPC_ORDER];
    nlsf_unpack(&mut ec_ix, &mut pred_q8, cb, cb1_idx);

    for i in 0..cb.order {
        let mut ix = rd.dec_icdf(&cb.ec_icdf[ec_ix[i]..], 8) as i32;
        if ix == 0 {
            ix -= rd.dec_icdf(&NLSF_EXT_ICDF, 8) as i32;
        } else if ix == 2 * NLSF_QUANT_MAX_AMPLITUDE {
            ix += rd.dec_icdf(&NLSF_EXT_ICDF, 8) as i32;
        }
        ch.indices.nlsf_indices[i + 1] = (ix - NLSF_QUANT_MAX_AMPLITUDE) as i8;
    }

    ch.indices.nlsf_interp_coef_q2 = if ch.nb_subfr == MAX_NB_SUBFR {
        rd.dec_icdf(&NLSF_INTERP_FACTOR_ICDF, 8) as i8
    } else {
        4
    };

    if ch.indices.signal_type == TYPE_VOICED {
        let mut decode_abs = true;
        if coding == CodingMode::Conditional && ch.ec_prev_signal_type == TYPE_VOICED {
            let delta = rd.dec_icdf(&PITCH_DELTA_ICDF, 8) as i16;
            if delta > 0 {
                ch.indices.lag_index = ch.ec_prev_lag_index.wrapping_add(delta - 9);
                decode_abs = false;
            }
        }
        if decode_abs {
            let high = rd.dec_icdf(&PITCH_LAG_ICDF, 8) as i16;
            let low_icdf: &[u8] = match ch.fs_khz {
                16 => &UNIFORM8_ICDF,
                12 => &UNIFORM6_ICDF,
                _ => &UNIFORM4_ICDF,
            };
            let low = rd.dec_icdf(low_icdf, 8) as i16;
            ch.indices.lag_index = high * (ch.fs_khz as i16 >> 1) + low;
        }
        ch.ec_prev_lag_index = ch.indices.lag_index;

        let contour_icdf: &[u8] = match (ch.fs_khz == 8, ch.nb_subfr == MAX_NB_SUBFR) {
            (true, true) => &PITCH_CONTOUR_NB_ICDF,
            (true, false) => &PITCH_CONTOUR_10MS_NB_ICDF,
            (false, true) => &PITCH_CONTOUR_ICDF,
            (false, false) => &PITCH_CONTOUR_10MS_ICDF,
        };
        ch.indices.contour_index = rd.dec_icdf(contour_icdf, 8) as u8;

        let per_idx = rd.dec_icdf(&LTP_PER_INDEX_ICDF, 8);
        ch.indices.per_index = per_idx as u8;
        let ltp_icdf = LTP_GAIN_ICDF_PTRS[per_idx];
        for k in 0..ch.nb_subfr {
            ch.indices.ltp_index[k] = rd.dec_icdf(ltp_icdf, 8) as u8;
        }

        ch.indices.ltp_scale_index = if coding == CodingMode::Independent {
            rd.dec_icdf(&LTP_SCALE_ICDF, 8) as u8
        } else {
            0
        };
    }

    ch.ec_prev_signal_type = ch.indices.signal_type;
    ch.indices.seed = rd.dec_icdf(&UNIFORM4_ICDF, 8) as u8;
}

fn gains_dequant(
    gains_q16: &mut [i32],
    indices: &[i8],
    prev_ind: &mut i8,
    conditional: bool,
    nb_subfr: usize,
) {
    for k in 0..nb_subfr {
        let mut prev = i32::from(*prev_ind);
        if k == 0 && !conditional {
            prev = i32::from(indices[k]).max(prev - 16);
        } else {
            let delta = i32::from(indices[k]) + MIN_DELTA_GAIN_QUANT;
            let dbl_thresh = 2 * MAX_DELTA_GAIN_QUANT - N_LEVELS_QGAIN + prev;
            if delta > dbl_thresh {
                prev += shl(delta, 1) - dbl_thresh;
            } else {
                prev += delta;
            }
        }
        prev = prev.clamp(0, N_LEVELS_QGAIN - 1);
        *prev_ind = prev as i8;
        let log_q7 = (smulwb(GAIN_INV_SCALE_Q16, prev) + GAIN_OFFSET).min(MAX_LOG2_GAIN_Q7);
        gains_q16[k] = log2lin(log_q7);
    }
}

fn decode_pitch(
    lag_index: i16,
    contour_index: u8,
    pitch_l: &mut [i32; MAX_NB_SUBFR],
    fs_khz: usize,
    nb_subfr: usize,
) {
    let min_lag = MIN_PITCH_LAG_MS * fs_khz as i32;
    let max_lag = MAX_PITCH_LAG_MS * fs_khz as i32;
    let base_lag = min_lag + i32::from(lag_index);
    let c_idx = usize::from(contour_index);

    for (k, slot) in pitch_l.iter_mut().take(nb_subfr).enumerate() {
        let offset = match (fs_khz == 8, nb_subfr == MAX_NB_SUBFR) {
            (true, true) => PITCH_STAGE2[k][c_idx],
            (true, false) => PITCH_STAGE2_10MS[k][c_idx],
            (false, true) => PITCH_STAGE3[k][c_idx],
            (false, false) => PITCH_STAGE3_10MS[k][c_idx],
        };
        *slot = (base_lag + i32::from(offset)).clamp(min_lag, max_lag);
    }
}

fn decode_parameters(ch: &mut ChannelState, ctrl: &mut FrameControl, coding: CodingMode) {
    gains_dequant(
        &mut ctrl.gains_q16,
        &ch.indices.gains_indices,
        &mut ch.last_gain_index,
        coding == CodingMode::Conditional,
        ch.nb_subfr,
    );

    let mut nlsf_q15 = [0i16; MAX_LPC_ORDER];
    let cb = ch.nlsf_cb();
    nlsf_decode(&mut nlsf_q15, &ch.indices.nlsf_indices, cb);

    let order = ch.lpc_order;
    nlsf_to_a(&mut ctrl.pred_coef_q12[1], &nlsf_q15, order);

    if ch.first_frame_after_reset {
        ch.indices.nlsf_interp_coef_q2 = 4;
    }

    let interp_q2 = i32::from(ch.indices.nlsf_interp_coef_q2);
    if interp_q2 < 4 {
        let mut nlsf0_q15 = [0i16; MAX_LPC_ORDER];
        for i in 0..order {
            let prev = i32::from(ch.prev_nlsf_q15[i]);
            let diff = i32::from(nlsf_q15[i]) - prev;
            nlsf0_q15[i] = (prev + ((interp_q2 * diff) >> 2)) as i16;
        }
        nlsf_to_a(&mut ctrl.pred_coef_q12[0], &nlsf0_q15, order);
    } else {
        let (first, second) = ctrl.pred_coef_q12.split_at_mut(1);
        first[0][..order].copy_from_slice(&second[0][..order]);
    }
    ch.prev_nlsf_q15[..order].copy_from_slice(&nlsf_q15[..order]);

    if ch.loss_cnt != 0 {
        bwexpander(&mut ctrl.pred_coef_q12[0][..order], BWE_AFTER_LOSS_Q16);
        bwexpander(&mut ctrl.pred_coef_q12[1][..order], BWE_AFTER_LOSS_Q16);
    }

    if ch.indices.signal_type == TYPE_VOICED {
        decode_pitch(
            ch.indices.lag_index,
            ch.indices.contour_index,
            &mut ctrl.pitch_l,
            ch.fs_khz,
            ch.nb_subfr,
        );
        let codebook = LTP_VQ_PTRS_Q7[usize::from(ch.indices.per_index)];
        for k in 0..ch.nb_subfr {
            let entry = codebook[usize::from(ch.indices.ltp_index[k])];
            for i in 0..LTP_ORDER {
                ctrl.ltp_coef_q14[k * LTP_ORDER + i] = i16::from(entry[i]) << 7;
            }
        }
        ctrl.ltp_scale_q14 = i32::from(LTP_SCALES_Q14[usize::from(ch.indices.ltp_scale_index)]);
    } else {
        ctrl.pitch_l[..ch.nb_subfr].fill(0);
        ctrl.ltp_coef_q14[..LTP_ORDER * ch.nb_subfr].fill(0);
        ch.indices.per_index = 0;
        ctrl.ltp_scale_q14 = 0;
    }
}

fn decode_core(
    ch: &mut ChannelState,
    ctrl: &mut FrameControl,
    xq: &mut [i16],
    pulses: &[i32; MAX_FRAME_LEN],
) {
    let offset_q10 = i32::from(
        QUANT_OFFSETS_Q10[usize::from(ch.indices.signal_type >> 1)]
            [usize::from(ch.indices.quant_offset_type)],
    );
    let interp_active = ch.indices.nlsf_interp_coef_q2 < 4;

    // Reconstruct dithered Q14 excitation from signed pulses (RFC 6716 §4.2.7.9).
    let mut rand_seed = i32::from(ch.indices.seed);
    for i in 0..ch.frame_len {
        rand_seed = next_rand(rand_seed);
        let p = pulses[i];
        let mut v = shl(p, 14);
        if v > 0 {
            v = v.wrapping_sub(QUANT_LEVEL_ADJUST_Q10 << 4);
        } else if v < 0 {
            v = v.wrapping_add(QUANT_LEVEL_ADJUST_Q10 << 4);
        }
        v = v.wrapping_add(offset_q10 << 4);
        if rand_seed < 0 {
            v = v.wrapping_neg();
        }
        ch.exc_q14[i] = v;
        rand_seed = rand_seed.wrapping_add(p);
    }

    let mut s_ltp = [0i16; MAX_FRAME_LEN];
    let mut s_ltp_q15 = [0i32; 2 * MAX_FRAME_LEN];
    let mut res_q14 = [0i32; MAX_SUBFRAME_LEN];
    let mut s_lpc_q14 = [0i32; MAX_SUBFRAME_LEN + MAX_LPC_ORDER];
    s_lpc_q14[..MAX_LPC_ORDER].copy_from_slice(&ch.s_lpc_q14_buf);

    let order = ch.lpc_order;
    let sf_len = ch.subfr_len;
    let mut s_ltp_idx = ch.ltp_mem_len;

    for k in 0..ch.nb_subfr {
        let a_q12 = ctrl.pred_coef_q12[k >> 1];
        let b_off = k * LTP_ORDER;
        let mut signal_type = ch.indices.signal_type;

        let gain_q16 = ctrl.gains_q16[k];
        let gain_q10 = gain_q16 >> 6;
        let mut inv_gain_q31 = inverse32_varq(gain_q16, 47);

        let gain_adj_q16 = if gain_q16 != ch.prev_gain_q16 {
            let adj = div32_varq(ch.prev_gain_q16, gain_q16, 16);
            for slot in &mut s_lpc_q14[..MAX_LPC_ORDER] {
                *slot = smulww(adj, *slot);
            }
            adj
        } else {
            1 << 16
        };
        ch.prev_gain_q16 = gain_q16;

        // Smooth transition from voiced PLC back into an unvoiced decoded frame.
        if ch.loss_cnt != 0
            && ch.prev_signal_type == TYPE_VOICED
            && ch.indices.signal_type != TYPE_VOICED
            && k < MAX_NB_SUBFR / 2
        {
            ctrl.ltp_coef_q14[b_off..b_off + LTP_ORDER].fill(0);
            ctrl.ltp_coef_q14[b_off + LTP_ORDER / 2] = LTP_TRANSITION_TAP_Q14;
            signal_type = TYPE_VOICED;
            ctrl.pitch_l[k] = ch.lag_prev;
        }

        let exc_off = k * sf_len;
        let use_ltp = signal_type == TYPE_VOICED;
        if use_ltp {
            let lag = ctrl.pitch_l[k] as usize;
            if k == 0 || (k == 2 && interp_active) {
                let start = ch.ltp_mem_len - lag - order - LTP_ORDER / 2;
                if k == 2 {
                    let copy_len = 2 * sf_len;
                    ch.out_buf[ch.ltp_mem_len..ch.ltp_mem_len + copy_len]
                        .copy_from_slice(&xq[..copy_len]);
                }
                let len = ch.ltp_mem_len - start;
                let src_off = start + k * sf_len;
                lpc_analysis_filter(
                    &mut s_ltp[start..start + len],
                    &ch.out_buf[src_off..src_off + len],
                    &a_q12[..order],
                    order,
                );
                if k == 0 {
                    inv_gain_q31 = shl(smulwb(inv_gain_q31, ctrl.ltp_scale_q14), 2);
                }
                for i in 0..lag + LTP_ORDER / 2 {
                    s_ltp_q15[s_ltp_idx - i - 1] =
                        smulwb(inv_gain_q31, i32::from(s_ltp[ch.ltp_mem_len - i - 1]));
                }
            } else if gain_adj_q16 != (1 << 16) {
                for i in 0..lag + LTP_ORDER / 2 {
                    let pos = s_ltp_idx - i - 1;
                    s_ltp_q15[pos] = smulww(gain_adj_q16, s_ltp_q15[pos]);
                }
            }

            let mut pred_off = s_ltp_idx - lag + LTP_ORDER / 2;
            for i in 0..sf_len {
                let mut ltp_q13 = 2i32;
                for t in 0..LTP_ORDER {
                    ltp_q13 = smlawb(
                        ltp_q13,
                        s_ltp_q15[pred_off - t],
                        i32::from(ctrl.ltp_coef_q14[b_off + t]),
                    );
                }
                pred_off += 1;
                let res = ch.exc_q14[exc_off + i].wrapping_add(shl(ltp_q13, 1));
                res_q14[i] = res;
                s_ltp_q15[s_ltp_idx] = shl(res, 1);
                s_ltp_idx += 1;
            }
        }

        for i in 0..sf_len {
            let residual = if use_ltp {
                res_q14[i]
            } else {
                ch.exc_q14[exc_off + i]
            };
            let base = MAX_LPC_ORDER + i;
            let mut pred_q10 = (order as i32) >> 1;
            for j in 0..order {
                pred_q10 = smlawb(pred_q10, s_lpc_q14[base - 1 - j], i32::from(a_q12[j]));
            }
            let synth = residual.wrapping_add(shl(pred_q10, 4));
            s_lpc_q14[base] = synth;
            xq[exc_off + i] = sat16(rshift_round(smulww(synth, gain_q10), 8));
        }

        s_lpc_q14.copy_within(sf_len..sf_len + MAX_LPC_ORDER, 0);
    }

    ch.s_lpc_q14_buf
        .copy_from_slice(&s_lpc_q14[..MAX_LPC_ORDER]);
}

fn cng_reset(ch: &mut ChannelState) {
    let step = i32::from(i16::MAX) / (ch.lpc_order as i32 + 1);
    let mut acc = 0i32;
    for i in 0..ch.lpc_order {
        acc += step;
        ch.cng.smth_nlsf_q15[i] = acc as i16;
    }
    ch.cng.smth_gain_q16 = 0;
    ch.cng.rand_seed = 3_176_576;
}

fn cng_process(ch: &mut ChannelState, ctrl: &FrameControl, frame: &mut [i16]) {
    if ch.fs_khz != ch.cng.fs_khz {
        cng_reset(ch);
        ch.cng.fs_khz = ch.fs_khz;
    }

    let order = ch.lpc_order;
    if ch.loss_cnt == 0 && ch.prev_signal_type == TYPE_NO_VOICE_ACTIVITY {
        for i in 0..order {
            let cur = i32::from(ch.cng.smth_nlsf_q15[i]);
            let diff = i32::from(ch.prev_nlsf_q15[i]) - cur;
            ch.cng.smth_nlsf_q15[i] = (cur + smulwb(diff, CNG_NLSF_SMTH_Q16)) as i16;
        }
        let mut max_gain = 0i32;
        let mut best_sf = 0usize;
        for i in 0..ch.nb_subfr {
            if ctrl.gains_q16[i] > max_gain {
                max_gain = ctrl.gains_q16[i];
                best_sf = i;
            }
        }
        let sf_len = ch.subfr_len;
        ch.cng
            .exc_buf_q14
            .copy_within(0..(ch.nb_subfr - 1) * sf_len, sf_len);
        ch.cng.exc_buf_q14[..sf_len]
            .copy_from_slice(&ch.exc_q14[best_sf * sf_len..(best_sf + 1) * sf_len]);
        for i in 0..ch.nb_subfr {
            ch.cng.smth_gain_q16 +=
                smulwb(ctrl.gains_q16[i] - ch.cng.smth_gain_q16, CNG_GAIN_SMTH_Q16);
            if smulww(ch.cng.smth_gain_q16, CNG_GAIN_SMTH_THRESHOLD_Q16) > ctrl.gains_q16[i] {
                ch.cng.smth_gain_q16 = ctrl.gains_q16[i];
            }
        }
    }

    if ch.loss_cnt != 0 {
        // Subtract the active PLC noise level from the smoothed CNG gain and synthesize the full
        // Q14 excitation + prediction signal (matching upstream libopus silk/CNG.c).
        let plc_gain_q14 = smulww(i32::from(ch.plc.rand_scale_q14), ch.plc.prev_gain_q16[1]);
        let gain_q16 = if plc_gain_q14 >= (1 << 21) || ch.cng.smth_gain_q16 > (1 << 23) {
            let plc_sq = smultt(plc_gain_q14, plc_gain_q14);
            let cng_sq = smultt(ch.cng.smth_gain_q16, ch.cng.smth_gain_q16);
            shl(sqrt_approx(cng_sq.wrapping_sub(shl(plc_sq, 5))), 16)
        } else {
            let plc_sq = smulww(plc_gain_q14, plc_gain_q14);
            let cng_sq = smulww(ch.cng.smth_gain_q16, ch.cng.smth_gain_q16);
            shl(sqrt_approx(cng_sq.wrapping_sub(shl(plc_sq, 5))), 8)
        };
        let gain_q10 = gain_q16 >> 6;

        let len = frame.len();
        let mut cng_sig_q14 = [0i32; MAX_FRAME_LEN + MAX_LPC_ORDER];
        let mut exc_mask = CNG_BUF_MASK_MAX;
        while exc_mask > len {
            exc_mask >>= 1;
        }
        let mut seed = ch.cng.rand_seed;
        for slot in &mut cng_sig_q14[MAX_LPC_ORDER..MAX_LPC_ORDER + len] {
            seed = next_rand(seed);
            let idx = ((seed >> 24) as usize) & exc_mask;
            *slot = ch.cng.exc_buf_q14[idx];
        }
        ch.cng.rand_seed = seed;

        let mut a_q12 = [0i16; MAX_LPC_ORDER];
        nlsf_to_a(&mut a_q12, &ch.cng.smth_nlsf_q15, order);

        cng_sig_q14[..MAX_LPC_ORDER].copy_from_slice(&ch.cng.synth_state);
        for (i, out_slot) in frame.iter_mut().enumerate() {
            let base = MAX_LPC_ORDER + i;
            let mut pred_q10 = (order as i32) >> 1;
            for j in 0..order {
                pred_q10 = smlawb(pred_q10, cng_sig_q14[base - 1 - j], i32::from(a_q12[j]));
            }
            cng_sig_q14[base] = cng_sig_q14[base].saturating_add(lshift_sat32(pred_q10, 4));
            let sample = sat16(rshift_round(smulww(cng_sig_q14[base], gain_q10), 8));
            *out_slot = out_slot.saturating_add(sample);
        }
        ch.cng
            .synth_state
            .copy_from_slice(&cng_sig_q14[len..len + MAX_LPC_ORDER]);
    } else {
        ch.cng.synth_state[..order].fill(0);
    }
}
