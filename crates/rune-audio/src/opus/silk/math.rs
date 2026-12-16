//! Fixed-point arithmetic helpers and internal state structures for RFC 6716 §4.2 SILK decoding.
//!
//! All arithmetic matches the two's-complement 16/32/64-bit semantics specified by RFC 6716 §4.2
//! so bitstream entropy state, LPC synthesis, PLC, CNG, and delay-compensated resampling align
//! sample-for-sample with the reference codec without using `std` or `unsafe`.

use super::resample::Resampler;
use super::tables::{NLSF_CB_NB_MB, NLSF_CB_WB, NlsfCodebook};

const MAX_FRAMES_PER_PACKET: usize = 3;
pub(super) const MAX_NB_SUBFR: usize = 4;
pub(super) const MAX_LPC_ORDER: usize = 16;
const MIN_LPC_ORDER: usize = 10;
const MAX_FS_KHZ: usize = 16;
const SUBFRAME_MS: usize = 5;
const LTP_MEM_MS: usize = 20;
pub(super) const MAX_FRAME_LEN: usize = SUBFRAME_MS * MAX_NB_SUBFR * MAX_FS_KHZ;
pub(super) const MAX_SUBFRAME_LEN: usize = SUBFRAME_MS * MAX_FS_KHZ;
pub(super) const LTP_ORDER: usize = 5;
pub(super) const OUTPUT_RATE_KHZ: usize = 48;

pub(super) const TYPE_NO_VOICE_ACTIVITY: u8 = 0;
pub(super) const TYPE_VOICED: u8 = 2;

pub(super) const SAMPLE_SCALE_F32: f32 = 1.0 / 32_768.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CodingMode {
    Independent,
    IndependentNoLtpScaling,
    Conditional,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DecodeKind {
    Normal,
    PacketLost,
    Lbrr,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct SideInfo {
    pub(super) gains_indices: [i8; MAX_NB_SUBFR],
    pub(super) ltp_index: [u8; MAX_NB_SUBFR],
    pub(super) nlsf_indices: [i8; MAX_LPC_ORDER + 1],
    pub(super) lag_index: i16,
    pub(super) contour_index: u8,
    pub(super) signal_type: u8,
    pub(super) quant_offset_type: u8,
    pub(super) nlsf_interp_coef_q2: i8,
    pub(super) per_index: u8,
    pub(super) ltp_scale_index: u8,
    pub(super) seed: u8,
}

pub(super) struct FrameControl {
    pub(super) pitch_l: [i32; MAX_NB_SUBFR],
    pub(super) gains_q16: [i32; MAX_NB_SUBFR],
    pub(super) pred_coef_q12: [[i16; MAX_LPC_ORDER]; 2],
    pub(super) ltp_coef_q14: [i16; LTP_ORDER * MAX_NB_SUBFR],
    pub(super) ltp_scale_q14: i32,
}

impl FrameControl {
    pub(super) const fn zeroed() -> Self {
        Self {
            pitch_l: [0; MAX_NB_SUBFR],
            gains_q16: [0; MAX_NB_SUBFR],
            pred_coef_q12: [[0; MAX_LPC_ORDER]; 2],
            ltp_coef_q14: [0; LTP_ORDER * MAX_NB_SUBFR],
            ltp_scale_q14: 0,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct StereoState {
    pub(super) pred_prev_q13: [i16; 2],
    pub(super) s_mid: [i16; 2],
    pub(super) s_side: [i16; 2],
}

#[derive(Clone, Debug)]
pub(super) struct CngState {
    pub(super) exc_buf_q14: [i32; MAX_FRAME_LEN],
    pub(super) smth_nlsf_q15: [i16; MAX_LPC_ORDER],
    pub(super) synth_state: [i32; MAX_LPC_ORDER],
    pub(super) smth_gain_q16: i32,
    pub(super) rand_seed: i32,
    pub(super) fs_khz: usize,
}

impl CngState {
    const fn new() -> Self {
        Self {
            exc_buf_q14: [0; MAX_FRAME_LEN],
            smth_nlsf_q15: [0; MAX_LPC_ORDER],
            synth_state: [0; MAX_LPC_ORDER],
            smth_gain_q16: 0,
            rand_seed: 3_176_576,
            fs_khz: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct PlcState {
    pub(super) pitch_l_q8: i32,
    pub(super) ltp_coef_q14: [i16; LTP_ORDER],
    pub(super) prev_lpc_q12: [i16; MAX_LPC_ORDER],
    pub(super) last_frame_lost: bool,
    pub(super) rand_seed: i32,
    pub(super) rand_scale_q14: i16,
    pub(super) conc_energy: i32,
    pub(super) conc_energy_shift: i32,
    pub(super) prev_ltp_scale_q14: i16,
    pub(super) prev_gain_q16: [i32; 2],
    pub(super) fs_khz: usize,
    pub(super) nb_subfr: usize,
    pub(super) subfr_len: usize,
}

impl PlcState {
    const fn new() -> Self {
        Self {
            pitch_l_q8: 0,
            ltp_coef_q14: [0; LTP_ORDER],
            prev_lpc_q12: [0; MAX_LPC_ORDER],
            last_frame_lost: false,
            rand_seed: 0,
            rand_scale_q14: 0,
            conc_energy: 0,
            conc_energy_shift: 0,
            prev_ltp_scale_q14: 0,
            prev_gain_q16: [1 << 16, 1 << 16],
            fs_khz: 0,
            nb_subfr: 2,
            subfr_len: 20,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct ChannelState {
    pub(super) prev_gain_q16: i32,
    pub(super) exc_q14: [i32; MAX_FRAME_LEN],
    pub(super) s_lpc_q14_buf: [i32; MAX_LPC_ORDER],
    pub(super) out_buf: [i16; MAX_FRAME_LEN + 2 * MAX_SUBFRAME_LEN],
    pub(super) lag_prev: i32,
    pub(super) last_gain_index: i8,
    pub(super) fs_khz: usize,
    pub(super) nb_subfr: usize,
    pub(super) frame_len: usize,
    pub(super) subfr_len: usize,
    pub(super) ltp_mem_len: usize,
    pub(super) lpc_order: usize,
    pub(super) prev_nlsf_q15: [i16; MAX_LPC_ORDER],
    pub(super) first_frame_after_reset: bool,
    pub(super) n_frames_decoded: usize,
    pub(super) ec_prev_signal_type: u8,
    pub(super) ec_prev_lag_index: i16,
    pub(super) vad_flags: [bool; MAX_FRAMES_PER_PACKET],
    pub(super) lbrr_flag: bool,
    pub(super) lbrr_flags: [bool; MAX_FRAMES_PER_PACKET],
    pub(super) resampler: Resampler,
    pub(super) indices: SideInfo,
    pub(super) cng: CngState,
    pub(super) loss_cnt: i32,
    pub(super) prev_signal_type: u8,
    pub(super) plc: PlcState,
}

impl ChannelState {
    pub(super) const fn new() -> Self {
        Self {
            prev_gain_q16: 1 << 16,
            exc_q14: [0; MAX_FRAME_LEN],
            s_lpc_q14_buf: [0; MAX_LPC_ORDER],
            out_buf: [0; MAX_FRAME_LEN + 2 * MAX_SUBFRAME_LEN],
            lag_prev: 0,
            last_gain_index: 0,
            fs_khz: 0,
            nb_subfr: 0,
            frame_len: 0,
            subfr_len: 0,
            ltp_mem_len: 0,
            lpc_order: 0,
            prev_nlsf_q15: [0; MAX_LPC_ORDER],
            first_frame_after_reset: true,
            n_frames_decoded: 0,
            ec_prev_signal_type: TYPE_NO_VOICE_ACTIVITY,
            ec_prev_lag_index: 0,
            vad_flags: [false; MAX_FRAMES_PER_PACKET],
            lbrr_flag: false,
            lbrr_flags: [false; MAX_FRAMES_PER_PACKET],
            resampler: Resampler::new(),
            indices: SideInfo {
                gains_indices: [0; MAX_NB_SUBFR],
                ltp_index: [0; MAX_NB_SUBFR],
                nlsf_indices: [0; MAX_LPC_ORDER + 1],
                lag_index: 0,
                contour_index: 0,
                signal_type: TYPE_NO_VOICE_ACTIVITY,
                quant_offset_type: 0,
                nlsf_interp_coef_q2: 0,
                per_index: 0,
                ltp_scale_index: 0,
                seed: 0,
            },
            cng: CngState::new(),
            loss_cnt: 0,
            prev_signal_type: TYPE_NO_VOICE_ACTIVITY,
            plc: PlcState::new(),
        }
    }

    pub(super) fn configure_fs(&mut self, fs_khz: usize) {
        self.subfr_len = SUBFRAME_MS * fs_khz;
        let new_frame_len = self.nb_subfr * self.subfr_len;
        if self.fs_khz != fs_khz {
            self.resampler.init(fs_khz);
            self.ltp_mem_len = LTP_MEM_MS * fs_khz;
            self.lpc_order = if fs_khz == 16 {
                MAX_LPC_ORDER
            } else {
                MIN_LPC_ORDER
            };
            self.first_frame_after_reset = true;
            self.lag_prev = 100;
            self.last_gain_index = 10;
            self.prev_signal_type = TYPE_NO_VOICE_ACTIVITY;
            self.out_buf.fill(0);
            self.s_lpc_q14_buf.fill(0);
            self.fs_khz = fs_khz;
        }
        self.frame_len = new_frame_len;
    }

    #[inline]
    pub(super) fn nlsf_cb(&self) -> &'static NlsfCodebook {
        if self.fs_khz == 16 {
            &NLSF_CB_WB
        } else {
            &NLSF_CB_NB_MB
        }
    }
}

#[inline]
pub(super) const fn clz32(x: i32) -> i32 {
    (x as u32).leading_zeros() as i32
}

#[inline]
const fn clz_frac(x: i32) -> (i32, i32) {
    let lz = clz32(x);
    let rot = (24 - lz).rem_euclid(32) as u32;
    let frac_q7 = ((x as u32).rotate_right(rot) as i32) & 0x7F;
    (lz, frac_q7)
}

#[inline]
pub(super) const fn shl(a: i32, shift: i32) -> i32 {
    a.wrapping_shl(shift as u32)
}

#[inline]
pub(super) const fn rshift_round(a: i32, shift: i32) -> i32 {
    if shift == 1 {
        (a >> 1) + (a & 1)
    } else {
        ((a >> (shift - 1)) + 1) >> 1
    }
}

#[inline]
pub(super) const fn rshift_round64(a: i64, shift: i32) -> i64 {
    if shift == 1 {
        (a >> 1) + (a & 1)
    } else {
        ((a >> (shift - 1)) + 1) >> 1
    }
}

#[inline]
pub(super) fn sat16(a: i32) -> i16 {
    a.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

#[inline]
pub(super) fn lshift_sat32(a: i32, shift: i32) -> i32 {
    let shift = shift.clamp(0, 31);
    let lo = i32::MIN >> shift;
    let hi = i32::MAX >> shift;
    a.clamp(lo, hi).wrapping_shl(shift as u32)
}

#[inline]
pub(super) const fn smultt(a: i32, b: i32) -> i32 {
    (a >> 16).wrapping_mul(b >> 16)
}

#[inline]
pub(super) const fn smulbb(a: i32, b: i32) -> i32 {
    (a as i16 as i32).wrapping_mul(b as i16 as i32)
}

#[inline]
pub(super) const fn smlabb(acc: i32, a: i32, b: i32) -> i32 {
    acc.wrapping_add(smulbb(a, b))
}

#[inline]
pub(super) const fn smulwb(a: i32, b: i32) -> i32 {
    let b16 = b as i16 as i32;
    let hi = (a >> 16).wrapping_mul(b16);
    let lo = (a & 0xFFFF).wrapping_mul(b16) >> 16;
    hi.wrapping_add(lo)
}

#[inline]
pub(super) const fn smlawb(acc: i32, a: i32, b: i32) -> i32 {
    acc.wrapping_add(smulwb(a, b))
}

#[inline]
pub(super) const fn smulww(a: i32, b: i32) -> i32 {
    smulwb(a, b).wrapping_add(a.wrapping_mul(rshift_round(b, 16)))
}

#[inline]
const fn smlaww(acc: i32, a: i32, b: i32) -> i32 {
    smlawb(acc, a, b).wrapping_add(a.wrapping_mul(rshift_round(b, 16)))
}

#[inline]
pub(super) const fn smmul(a: i32, b: i32) -> i32 {
    ((a as i64).wrapping_mul(b as i64) >> 32) as i32
}

#[inline]
pub(super) const fn next_rand(seed: i32) -> i32 {
    907_633_515i32.wrapping_add(seed.wrapping_mul(196_314_165))
}

/// Computes `round((1 << qres) / b)` using one Newton refinement step (RFC 6716 §4.2).
#[inline]
pub(super) fn inverse32_varq(b: i32, qres: i32) -> i32 {
    if b == 0 {
        return i32::MAX;
    }
    let b_headrm = (clz32(b.wrapping_abs()) - 1).max(0);
    let b_nrm = shl(b, b_headrm);
    let denom = b_nrm >> 16;
    if denom == 0 {
        return i32::MAX;
    }
    let b_inv = (i32::MAX >> 2) / denom;
    let result = shl(b_inv, 16);
    let err_q32 = shl((1 << 29) - smulwb(b_nrm, b_inv), 3);
    let refined = smlaww(result, err_q32, b_inv);
    let rshift = 61 - b_headrm - qres;
    if rshift <= 0 {
        lshift_sat32(refined, -rshift)
    } else if rshift < 32 {
        refined >> rshift
    } else {
        0
    }
}

/// Computes `(a << qres) / b` using one Newton refinement step (RFC 6716 §4.2).
#[inline]
pub(super) fn div32_varq(a: i32, b: i32, qres: i32) -> i32 {
    if a == 0 {
        return 0;
    }
    if b == 0 {
        return if a > 0 { i32::MAX } else { i32::MIN };
    }
    let a_headrm = (clz32(a.wrapping_abs()) - 1).max(0);
    let mut a_nrm = shl(a, a_headrm);
    let b_headrm = (clz32(b.wrapping_abs()) - 1).max(0);
    let b_nrm = shl(b, b_headrm);
    let denom = b_nrm >> 16;
    if denom == 0 {
        return if a > 0 { i32::MAX } else { i32::MIN };
    }
    let b_inv = (i32::MAX >> 2) / denom;
    let mut result = smulwb(a_nrm, b_inv);
    a_nrm = a_nrm.wrapping_sub(shl(smmul(b_nrm, result), 3));
    result = smlawb(result, a_nrm, b_inv);
    let rshift = 29 + a_headrm - b_headrm - qres;
    if rshift < 0 {
        lshift_sat32(result, -rshift)
    } else if rshift < 32 {
        result >> rshift
    } else {
        0
    }
}

/// Fast piecewise-linear integer square root matching RFC 6716 `silk_SQRT_APPROX`.
#[inline]
pub(super) const fn sqrt_approx(x: i32) -> i32 {
    if x <= 0 {
        return 0;
    }
    let (lz, frac_q7) = clz_frac(x);
    let base = if (lz & 1) != 0 { 32_768 } else { 46_214 };
    let y = base >> (lz >> 1);
    smlawb(y, y, smulbb(213, frac_q7))
}

/// Converts a Q7 log2 gain to a linear integer using piecewise-parabolic approximation.
#[inline]
pub(super) const fn log2lin(in_log_q7: i32) -> i32 {
    if in_log_q7 < 0 {
        return 0;
    }
    let out = shl(1, in_log_q7 >> 7);
    let frac_q7 = in_log_q7 & 0x7F;
    let corr = smlawb(frac_q7, smulbb(frac_q7, 128 - frac_q7), -174);
    if in_log_q7 < 2_048 {
        out.wrapping_add(out.wrapping_mul(corr) >> 7)
    } else {
        out.wrapping_add((out >> 7).wrapping_mul(corr))
    }
}

/// Returns `(energy, right_shift)` for the sum of squares of `x` with at least two leading zeros.
pub(super) fn sum_sqr_shift(x: &[i16]) -> (i32, i32) {
    let mut nrg = 0i32;
    let mut shift = 0i32;
    let pair_end = x.len().saturating_sub(1);
    let mut i = 0usize;

    while i < pair_end {
        let a = i32::from(x[i]);
        let b = i32::from(x[i + 1]);
        nrg = smlabb(nrg, a, a);
        nrg = smlabb(nrg, b, b);
        i += 2;
        if nrg < 0 {
            nrg = ((nrg as u32) >> 2) as i32;
            shift = 2;
            break;
        }
    }
    while i < pair_end {
        let a = i32::from(x[i]);
        let b = i32::from(x[i + 1]);
        let tmp = smlabb(smulbb(a, a), b, b);
        nrg = (nrg as u32).wrapping_add((tmp as u32) >> shift) as i32;
        if nrg < 0 {
            nrg = ((nrg as u32) >> 2) as i32;
            shift += 2;
        }
        i += 2;
    }
    if i == pair_end && !x.is_empty() {
        let a = i32::from(x[i]);
        let tmp = smulbb(a, a);
        nrg = (nrg as u32).wrapping_add((tmp as u32) >> shift) as i32;
    }
    if (nrg as u32 & 0xC000_0000) != 0 {
        nrg = ((nrg as u32) >> 2) as i32;
        shift += 2;
    }
    (nrg, shift)
}
