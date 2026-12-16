//! Delay-compensated SILK-to-48 kHz IIR/FIR resampler (RFC 6716 / libopus `resampler_private_IIR_FIR`).
//!
//! For all three SILK internal rates (8, 12, and 16 kHz) targeting 48 kHz output, the reference
//! decoder applies an input delay from the decoder delay matrix (`0`, `4`, or `7` samples so SILK
//! aligns cleanly with the CELT crossover in Hybrid mode), upsamples 2× via two 3-section
//! all-pass IIR chains, and interpolates to 48 kHz with an 8-tap symmetric 12-phase polyphase FIR.

use super::math::{OUTPUT_RATE_KHZ, rshift_round, sat16, smlabb, smlawb, smulbb, smulwb};

const FIR_ORDER: usize = 8;
const MAX_BATCH_MS: usize = 10;
const MAX_BATCH_IN: usize = 16 * MAX_BATCH_MS;

/// Even-sample 3-section all-pass IIR coefficients for 2× HQ upsampling (Q16).
const UP2_HQ_0: [i16; 3] = [1_746, 14_986, -26_453];
/// Odd-sample 3-section all-pass IIR coefficients for 2× HQ upsampling (Q16).
const UP2_HQ_1: [i16; 3] = [6_854, 25_769, -9_994];

/// Half-kernels for the symmetric 8-tap fractional-delay FIR (phases `1/24, 3/24, ..., 23/24`, Q15).
const FRAC_FIR_12: [[i16; FIR_ORDER / 2]; 12] = [
    [189, -600, 617, 30_567],
    [117, -159, -1_070, 29_704],
    [52, 221, -2_392, 28_276],
    [-4, 529, -3_350, 26_341],
    [-48, 758, -3_956, 23_973],
    [-80, 905, -4_235, 21_254],
    [-99, 972, -4_222, 18_278],
    [-107, 967, -3_957, 15_143],
    [-103, 896, -3_487, 11_950],
    [-91, 773, -2_865, 8_798],
    [-71, 611, -2_143, 5_784],
    [-46, 425, -1_375, 2_996],
];

/// Per-channel rational IIR/FIR resampler from 8/12/16 kHz to 48 kHz.
#[derive(Clone, Debug)]
pub(super) struct Resampler {
    s_iir: [i32; 6],
    s_fir: [i16; FIR_ORDER],
    delay_buf: [i16; 16],
    fs_in_khz: usize,
    input_delay: usize,
    inv_ratio_q16: i32,
}

impl Resampler {
    pub(super) const fn new() -> Self {
        Self {
            s_iir: [0; 6],
            s_fir: [0; FIR_ORDER],
            delay_buf: [0; 16],
            fs_in_khz: 0,
            input_delay: 0,
            inv_ratio_q16: 0,
        }
    }

    /// Resets filter memory and configures delay/ratio constants for `fs_in_khz` (`8`, `12`, or `16`).
    pub(super) fn init(&mut self, fs_in_khz: usize) {
        self.s_iir = [0; 6];
        self.s_fir = [0; FIR_ORDER];
        self.delay_buf = [0; 16];
        self.fs_in_khz = fs_in_khz;
        // RFC 6716 decoder delay compensation matrix column for 48 kHz output, and Q16 step
        // rounded up so `smulww(inv_ratio_q16, 48_000) >= 2 * fs_in_hz`.
        let (delay, ratio) = match fs_in_khz {
            8 => (0, 21_846),
            12 => (4, 32_768),
            _ => (7, 43_691),
        };
        self.input_delay = delay;
        self.inv_ratio_q16 = ratio;
    }

    /// Resamples `input` (at `fs_in_khz`, length `10 * fs_in_khz` or `20 * fs_in_khz`) to 48 kHz.
    pub(super) fn process(&mut self, out: &mut [i16], input: &[i16]) {
        let fs_in = self.fs_in_khz;
        let delay = self.input_delay;
        let head = fs_in - delay;
        let tail_len = input.len() - fs_in;

        self.delay_buf[delay..fs_in].copy_from_slice(&input[..head]);
        let delay_block = self.delay_buf;
        self.iir_fir(&mut out[..OUTPUT_RATE_KHZ], &delay_block[..fs_in]);
        self.iir_fir(&mut out[OUTPUT_RATE_KHZ..], &input[head..head + tail_len]);
        self.delay_buf[..delay].copy_from_slice(&input[input.len() - delay..]);
    }

    fn iir_fir(&mut self, out: &mut [i16], mut rem: &[i16]) {
        let mut buf = [0i16; 2 * MAX_BATCH_IN + FIR_ORDER];
        buf[..FIR_ORDER].copy_from_slice(&self.s_fir);

        let batch_size = self.fs_in_khz * MAX_BATCH_MS;
        let mut out_off = 0usize;
        while !rem.is_empty() {
            let n = rem.len().min(batch_size);
            let (chunk, rest) = rem.split_at(n);
            up2_hq(
                &mut self.s_iir,
                &mut buf[FIR_ORDER..FIR_ORDER + 2 * n],
                chunk,
            );
            let max_idx_q16 = (n as i32) << 17;
            out_off += interp_fir(&mut out[out_off..], &buf, max_idx_q16, self.inv_ratio_q16);
            buf.copy_within(2 * n..2 * n + FIR_ORDER, 0);
            rem = rest;
        }
        self.s_fir.copy_from_slice(&buf[..FIR_ORDER]);
    }
}

fn up2_hq(state: &mut [i32; 6], out: &mut [i16], input: &[i16]) {
    for (k, &sample) in input.iter().enumerate() {
        let in32 = i32::from(sample) << 10;

        // Even output branch (3 cascaded first-order all-pass sections in Q10).
        let y0 = in32.wrapping_sub(state[0]);
        let x0 = smulwb(y0, i32::from(UP2_HQ_0[0]));
        let o0 = state[0].wrapping_add(x0);
        state[0] = in32.wrapping_add(x0);

        let y1 = o0.wrapping_sub(state[1]);
        let x1 = smulwb(y1, i32::from(UP2_HQ_0[1]));
        let o1 = state[1].wrapping_add(x1);
        state[1] = o0.wrapping_add(x1);

        let y2 = o1.wrapping_sub(state[2]);
        let x2 = smlawb(y2, y2, i32::from(UP2_HQ_0[2]));
        let even = state[2].wrapping_add(x2);
        state[2] = o1.wrapping_add(x2);
        out[2 * k] = sat16(rshift_round(even, 10));

        // Odd output branch.
        let y3 = in32.wrapping_sub(state[3]);
        let x3 = smulwb(y3, i32::from(UP2_HQ_1[0]));
        let o3 = state[3].wrapping_add(x3);
        state[3] = in32.wrapping_add(x3);

        let y4 = o3.wrapping_sub(state[4]);
        let x4 = smulwb(y4, i32::from(UP2_HQ_1[1]));
        let o4 = state[4].wrapping_add(x4);
        state[4] = o3.wrapping_add(x4);

        let y5 = o4.wrapping_sub(state[5]);
        let x5 = smlawb(y5, y5, i32::from(UP2_HQ_1[2]));
        let odd = state[5].wrapping_add(x5);
        state[5] = o4.wrapping_add(x5);
        out[2 * k + 1] = sat16(rshift_round(odd, 10));
    }
}

#[inline]
fn interp_fir(out: &mut [i16], buf: &[i16], max_idx_q16: i32, step_q16: i32) -> usize {
    let mut count = 0usize;
    let mut idx_q16 = 0i32;
    while idx_q16 < max_idx_q16 {
        let phase = smulwb(idx_q16 & 0xFFFF, 12) as usize;
        let b = (idx_q16 >> 16) as usize;
        let fwd = FRAC_FIR_12[phase];
        let rev = FRAC_FIR_12[11 - phase];

        let mut acc = smulbb(i32::from(buf[b]), i32::from(fwd[0]));
        acc = smlabb(acc, i32::from(buf[b + 1]), i32::from(fwd[1]));
        acc = smlabb(acc, i32::from(buf[b + 2]), i32::from(fwd[2]));
        acc = smlabb(acc, i32::from(buf[b + 3]), i32::from(fwd[3]));
        acc = smlabb(acc, i32::from(buf[b + 4]), i32::from(rev[3]));
        acc = smlabb(acc, i32::from(buf[b + 5]), i32::from(rev[2]));
        acc = smlabb(acc, i32::from(buf[b + 6]), i32::from(rev[1]));
        acc = smlabb(acc, i32::from(buf[b + 7]), i32::from(rev[0]));

        out[count] = sat16(rshift_round(acc, 15));
        count += 1;
        idx_q16 += step_q16;
    }
    count
}
