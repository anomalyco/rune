//! Basic noise-based CELT packet-loss concealment (RFC 6716 / libopus `celt_decode_lost`).

use super::cwrs_vq::renormalise_vector;
use super::math::celt_lcg_rand;
use super::tables::{E_BANDS, SHORT_MDCT_SIZE};
use super::{
    DECODE_BUFFER_SIZE, MAX_FRAME_SIZE, NB_EBANDS, OVERLAP, celt_synthesis, mdct::MdctPlan,
};

/// Synthesizes one concealed frame using decaying band-matched LCG comfort noise.
pub(super) fn decode_lost_noise(
    mdct: &MdctPlan,
    decode_mem: &mut [f32],
    old_band_e: &mut [f32; 2 * NB_EBANDS],
    background_log_e: &[f32; 2 * NB_EBANDS],
    rng: &mut u32,
    channels: usize,
    start: usize,
    end: usize,
    lm: usize,
    loss_duration: u32,
) {
    let n = SHORT_MDCT_SIZE << lm;
    let mem_stride = DECODE_BUFFER_SIZE + OVERLAP;
    for c in 0..channels {
        let ch = &mut decode_mem[c * mem_stride..(c + 1) * mem_stride];
        ch.copy_within(n..mem_stride, 0);
    }

    let mut x = [0.0f32; 2 * MAX_FRAME_SIZE];
    if end <= start {
        celt_synthesis(
            mdct,
            &x[..channels * n],
            decode_mem,
            old_band_e,
            0,
            0,
            channels,
            channels,
            false,
            lm,
            true,
        );
        return;
    }

    let decay = if loss_duration == 0 { 1.5 } else { 0.5 };
    for c in 0..channels {
        for i in start..end {
            let idx = c * NB_EBANDS + i;
            old_band_e[idx] = background_log_e[idx].max(old_band_e[idx] - decay);
        }
    }

    let mut seed = *rng;
    for c in 0..channels {
        for i in start..end {
            let boffs = c * n + (E_BANDS[i] << lm);
            let blen = (E_BANDS[i + 1] - E_BANDS[i]) << lm;
            for slot in &mut x[boffs..boffs + blen] {
                seed = celt_lcg_rand(seed);
                *slot = ((seed as i32) >> 20) as f32;
            }
            renormalise_vector(&mut x[boffs..boffs + blen], 1.0);
        }
    }
    *rng = seed;

    celt_synthesis(
        mdct,
        &x[..channels * n],
        decode_mem,
        old_band_e,
        start,
        end,
        channels,
        channels,
        false,
        lm,
        false,
    );
}
