//! RFC 6716 §4.2.7.2 stereo mid-side predictor decoding and MS-to-LR unmixing.

use super::RangeDecoder;
use super::math::{StereoState, rshift_round, sat16, smlabb, smlawb, smulbb, smulwb};
use super::tables::{
    STEREO_ONLY_CODE_MID_ICDF, STEREO_PRED_JOINT_ICDF, STEREO_PRED_QUANT_Q13, UNIFORM3_ICDF,
    UNIFORM5_ICDF,
};

const STEREO_INTERP_MS: usize = 8;
/// `round(0.5 / 5 * 65_536)` — sub-step width factor in Q16.
const STEP_SCALE_Q16: i32 = 6_554;

/// Decodes the two Q13 mid-side prediction weights into `pred_q13`.
pub(super) fn decode_pred(rd: &mut RangeDecoder<'_>, pred_q13: &mut [i32; 2]) {
    let joint = rd.dec_icdf(&STEREO_PRED_JOINT_ICDF, 8) as i32;
    let coarse = [joint / 5, joint % 5];
    let mut mid_fine = [[0i32; 2]; 2];
    for pair in &mut mid_fine {
        pair[0] = rd.dec_icdf(&UNIFORM3_ICDF, 8) as i32;
        pair[1] = rd.dec_icdf(&UNIFORM5_ICDF, 8) as i32;
    }

    for ch in 0..2 {
        let base_idx = (3 * coarse[ch] + mid_fine[ch][0]) as usize;
        let low = i32::from(STEREO_PRED_QUANT_Q13[base_idx]);
        let high = i32::from(STEREO_PRED_QUANT_Q13[base_idx + 1]);
        let step = smulwb(high - low, STEP_SCALE_Q16);
        pred_q13[ch] = smlabb(low, step, 2 * mid_fine[ch][1] + 1);
    }
    pred_q13[0] -= pred_q13[1];
}

/// Decodes the mid-only stereo flag (`true` when the side channel is omitted).
pub(super) fn decode_mid_only(rd: &mut RangeDecoder<'_>) -> bool {
    rd.dec_icdf(&STEREO_ONLY_CODE_MID_ICDF, 8) != 0
}

/// Converts mid (`mid[2..2 + frame_len]`) and side (`side[2..2 + frame_len]`) buffers in place
/// into left (`mid[1..1 + frame_len]`) and right (`side[1..1 + frame_len]`) samples with a
/// 1-sample lookahead and 8 ms linear predictor interpolation.
pub(super) fn ms_to_lr(
    state: &mut StereoState,
    mid: &mut [i16],
    side: &mut [i16],
    pred_q13: &[i32; 2],
    fs_khz: usize,
    frame_len: usize,
) {
    mid[..2].copy_from_slice(&state.s_mid);
    side[..2].copy_from_slice(&state.s_side);
    state.s_mid.copy_from_slice(&mid[frame_len..frame_len + 2]);
    state
        .s_side
        .copy_from_slice(&side[frame_len..frame_len + 2]);

    let interp_len = STEREO_INTERP_MS * fs_khz;
    let denom_q16 = (1 << 16) / (interp_len as i32);
    let mut p0 = i32::from(state.pred_prev_q13[0]);
    let mut p1 = i32::from(state.pred_prev_q13[1]);
    let d0 = rshift_round(smulbb(pred_q13[0] - p0, denom_q16), 16);
    let d1 = rshift_round(smulbb(pred_q13[1] - p1, denom_q16), 16);

    for n in 0..interp_len {
        p0 += d0;
        p1 += d1;
        side[n + 1] = predict_side(mid, side[n + 1], n, p0, p1);
    }
    for n in interp_len..frame_len {
        side[n + 1] = predict_side(mid, side[n + 1], n, pred_q13[0], pred_q13[1]);
    }

    state.pred_prev_q13[0] = pred_q13[0] as i16;
    state.pred_prev_q13[1] = pred_q13[1] as i16;

    for n in 0..frame_len {
        let m = i32::from(mid[n + 1]);
        let s = i32::from(side[n + 1]);
        mid[n + 1] = sat16(m + s);
        side[n + 1] = sat16(m - s);
    }
}

#[inline]
fn predict_side(mid: &[i16], cur_side: i16, n: usize, p0: i32, p1: i32) -> i16 {
    let m0 = i32::from(mid[n]);
    let m1 = i32::from(mid[n + 1]);
    let m2 = i32::from(mid[n + 2]);
    let smooth_q11 = (m0 + m2 + (m1 << 1)) << 9;
    let sum = smlawb(i32::from(cur_side) << 8, smooth_q11, p0);
    let sum = smlawb(sum, m1 << 11, p1);
    sat16(rshift_round(sum, 8))
}
