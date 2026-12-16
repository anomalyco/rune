//! CELT frame-header helpers (postfilter, TF resolution, post-loss energy guard), pitch comb
//! postfilter, IMDCT synthesis, and 0.85 de-emphasis.

use super::super::range::RangeDecoder;
use super::folding::denormalise_bands;
use super::mdct::MdctPlan;
use super::tables::{
    COMB_GAINS, COMBFILTER_MAXPERIOD, COMBFILTER_MINPERIOD, INV_SIG_SCALE, MAX_LM, PREEMPH_COEF,
    SHORT_MDCT_SIZE, TAPSET_ICDF, TF_SELECT_TABLE, VERY_SMALL, WINDOW120,
};
use super::{DECODE_BUFFER_SIZE, MAX_CHANNELS, MAX_FRAME_SIZE, NB_EBANDS, OVERLAP};

pub(super) const MEM_STRIDE: usize = DECODE_BUFFER_SIZE + OVERLAP;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PostfilterState {
    pub period: usize,
    pub gain: f32,
    pub tapset: usize,
}

#[inline]
pub(super) fn shift_decode_mem(decode_mem: &mut [f32], channels: usize, n: usize) {
    for c in 0..channels {
        let ch = &mut decode_mem[c * MEM_STRIDE..(c + 1) * MEM_STRIDE];
        ch.copy_within(n..MEM_STRIDE, 0);
    }
}

pub(super) fn decode_postfilter(rd: &mut RangeDecoder<'_>, total_bits: i32) -> PostfilterState {
    let octave = rd.dec_uint(6);
    let pitch = ((16usize << octave) + rd.dec_bits(4 + octave) as usize - 1)
        .clamp(COMBFILTER_MINPERIOD, COMBFILTER_MAXPERIOD - 1);
    let qg = rd.dec_bits(3);
    let tapset = if rd.tell() + 2 <= total_bits {
        rd.dec_icdf(&TAPSET_ICDF, 2).min(2)
    } else {
        0
    };
    PostfilterState {
        period: pitch,
        gain: 0.09375 * ((qg + 1) as f32),
        tapset,
    }
}

pub(super) fn apply_plc_energy_safety(
    old_band_e: &mut [f32; 2 * NB_EBANDS],
    old_log_e: &[f32; 2 * NB_EBANDS],
    old_log_e2: &[f32; 2 * NB_EBANDS],
    start: usize,
    end: usize,
    lm: usize,
    loss_duration: u32,
) {
    let safety = match lm {
        0 => 1.5f32,
        1 => 0.5f32,
        _ => 0.0f32,
    };
    let missing = (loss_duration >> lm).min(10) as f32;
    for c in 0..2 {
        let base = c * NB_EBANDS;
        for i in start..end {
            let idx = base + i;
            let e0 = old_band_e[idx];
            let e1 = old_log_e[idx];
            let e2 = old_log_e2[idx];
            let updated = if e0 < e1.max(e2) {
                let slope = (e1 - e0).max(0.5 * (e2 - e0)).max(0.0);
                (e0 - (1.0 + missing) * slope).max(-20.0)
            } else {
                e0.min(e1).min(e2)
            };
            old_band_e[idx] = updated - safety;
        }
    }
}

pub(super) fn tf_decode(
    start: usize,
    end: usize,
    is_transient: bool,
    tf_res: &mut [i32; NB_EBANDS],
    lm: usize,
    rd: &mut RangeDecoder<'_>,
) {
    let mut budget = (rd.storage() * 8) as i32;
    let mut tell = rd.tell();
    let mut logp = if is_transient { 2u32 } else { 4u32 };
    let tf_select_rsv = i32::from(lm > 0 && tell + (logp as i32) + 1 <= budget);
    budget -= tf_select_rsv;
    let mut curr = 0usize;
    let mut tf_changed = 0usize;
    for slot in &mut tf_res[start..end] {
        if tell + (logp as i32) <= budget {
            curr ^= rd.dec_bit_logp(logp) as usize;
            tell = rd.tell();
            tf_changed |= curr;
        }
        *slot = curr as i32;
        logp = if is_transient { 4 } else { 5 };
    }
    let row = &TF_SELECT_TABLE[lm];
    let base = if is_transient { 4 } else { 0 };
    let tf_select = if tf_select_rsv != 0 && row[base + tf_changed] != row[base + 2 + tf_changed] {
        rd.dec_bit_logp(1) as usize
    } else {
        0
    };
    for slot in &mut tf_res[start..end] {
        *slot = i32::from(row[base + 2 * tf_select + (*slot as usize)]);
    }
}

pub(super) fn comb_filter(
    mem: &mut [f32],
    start: usize,
    len: usize,
    pf0: PostfilterState,
    pf1: PostfilterState,
) {
    if pf0.gain == 0.0 && pf1.gain == 0.0 {
        return;
    }
    let t0 = pf0
        .period
        .clamp(COMBFILTER_MINPERIOD, COMBFILTER_MAXPERIOD - 1);
    let t1 = pf1
        .period
        .clamp(COMBFILTER_MINPERIOD, COMBFILTER_MAXPERIOD - 1);
    let g0 = COMB_GAINS[pf0.tapset.min(2)];
    let g1 = COMB_GAINS[pf1.tapset.min(2)];
    let (g00, g01, g02) = (pf0.gain * g0[0], pf0.gain * g0[1], pf0.gain * g0[2]);
    let (g10, g11, g12) = (pf1.gain * g1[0], pf1.gain * g1[1], pf1.gain * g1[2]);

    let overlap = if pf0.gain == pf1.gain && t0 == t1 && pf0.tapset == pf1.tapset {
        0
    } else {
        OVERLAP.min(len)
    };

    for i in 0..overlap {
        let pos = start + i;
        let w = WINDOW120[i];
        let f = w * w;
        let omf = 1.0 - f;
        let p0 = pos - t0;
        let p1 = pos - t1;
        let s0 = omf
            * (g00 * mem[p0]
                + g01 * (mem[p0 + 1] + mem[p0 - 1])
                + g02 * (mem[p0 + 2] + mem[p0 - 2]));
        let s1 = f
            * (g10 * mem[p1]
                + g11 * (mem[p1 + 1] + mem[p1 - 1])
                + g12 * (mem[p1 + 2] + mem[p1 - 2]));
        mem[pos] += s0 + s1;
    }
    if pf1.gain == 0.0 {
        return;
    }
    for i in overlap..len {
        let pos = start + i;
        let p1 = pos - t1;
        mem[pos] +=
            g10 * mem[p1] + g11 * (mem[p1 + 1] + mem[p1 - 1]) + g12 * (mem[p1 + 2] + mem[p1 - 2]);
    }
}

pub(super) fn celt_synthesis(
    mdct: &MdctPlan,
    x_all: &[f32],
    decode_mem: &mut [f32],
    old_band_e: &[f32; 2 * NB_EBANDS],
    start: usize,
    end: usize,
    c_coded: usize,
    c_out: usize,
    is_transient: bool,
    lm: usize,
    silence: bool,
) {
    let m = 1usize << lm;
    let n = m * SHORT_MDCT_SIZE;
    let (blocks, nb, shift) = if is_transient {
        (m, SHORT_MDCT_SIZE, MAX_LM)
    } else {
        (1, n, MAX_LM - lm)
    };
    let out_start = DECODE_BUFFER_SIZE - n;
    let mut freq = [0.0f32; MAX_FRAME_SIZE];

    if c_out == 2 && c_coded == 1 {
        denormalise_bands(
            &x_all[..n],
            &mut freq[..n],
            &old_band_e[..NB_EBANDS],
            start,
            end,
            m,
            silence,
        );
        for c in 0..2 {
            let mem = &mut decode_mem[c * MEM_STRIDE + out_start..(c + 1) * MEM_STRIDE];
            for b in 0..blocks {
                mdct.backward(&freq[b..n], &mut mem[nb * b..], shift, blocks);
            }
        }
    } else if c_out == 1 && c_coded == 2 {
        let mut freq2 = [0.0f32; MAX_FRAME_SIZE];
        denormalise_bands(
            &x_all[..n],
            &mut freq[..n],
            &old_band_e[..NB_EBANDS],
            start,
            end,
            m,
            silence,
        );
        denormalise_bands(
            &x_all[n..2 * n],
            &mut freq2[..n],
            &old_band_e[NB_EBANDS..2 * NB_EBANDS],
            start,
            end,
            m,
            silence,
        );
        for (a, &b) in freq[..n].iter_mut().zip(&freq2[..n]) {
            *a = 0.5 * (*a + b);
        }
        let mem = &mut decode_mem[out_start..MEM_STRIDE];
        for b in 0..blocks {
            mdct.backward(&freq[b..n], &mut mem[nb * b..], shift, blocks);
        }
    } else {
        for c in 0..c_out {
            denormalise_bands(
                &x_all[c * n..(c + 1) * n],
                &mut freq[..n],
                &old_band_e[c * NB_EBANDS..(c + 1) * NB_EBANDS],
                start,
                end,
                m,
                silence,
            );
            let mem = &mut decode_mem[c * MEM_STRIDE + out_start..(c + 1) * MEM_STRIDE];
            for b in 0..blocks {
                mdct.backward(&freq[b..n], &mut mem[nb * b..], shift, blocks);
            }
        }
    }
}

pub(super) fn deemphasis(
    decode_mem: &[f32],
    preemph_mem: &mut [f32; MAX_CHANNELS],
    out_48k: &mut [f32],
    frame_size: usize,
    channels: usize,
) {
    let out_start = DECODE_BUFFER_SIZE - frame_size;
    for (c, mem_c) in preemph_mem.iter_mut().enumerate().take(channels) {
        let src = &decode_mem[c * MEM_STRIDE + out_start..c * MEM_STRIDE + DECODE_BUFFER_SIZE];
        let mut m = *mem_c;
        for (j, &xv) in src.iter().enumerate() {
            let tmp = xv + VERY_SMALL + m;
            m = PREEMPH_COEF * tmp;
            let sample = tmp * INV_SIG_SCALE;
            out_48k[j * channels + c] = if sample.is_finite() { sample } else { 0.0 };
        }
        *mem_c = if m.is_finite() { m } else { 0.0 };
    }
}
