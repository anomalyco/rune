//! RFC 6716 §4.3.2 CELT coarse, fine, and residual energy decoding.

use super::super::range::RangeDecoder;
use super::NB_EBANDS;
use super::tables::{
    BETA_COEF, BETA_INTRA, E_PROB_MODEL, MAX_FINE_BITS, PRED_COEF, SMALL_ENERGY_ICDF,
};

/// Decodes coarse log-energy values in `start..end` using Laplace coding and 2D AR prediction.
pub(super) fn unquant_coarse_energy(
    start: usize,
    end: usize,
    old_e_bands: &mut [f32; 2 * NB_EBANDS],
    intra: bool,
    rd: &mut RangeDecoder<'_>,
    channels: usize,
    lm: usize,
) {
    let prob_model = &E_PROB_MODEL[lm][usize::from(intra)];
    let (coef, beta) = if intra {
        (0.0, BETA_INTRA)
    } else {
        (PRED_COEF[lm], BETA_COEF[lm])
    };
    let budget = (rd.storage() * 8) as i32;
    let mut prev = [0.0f32; 2];

    for i in start..end {
        for (c, prev_c) in prev.iter_mut().enumerate().take(channels) {
            let tell = rd.tell();
            let qi = if budget - tell >= 15 {
                let pi = 2 * i.min(20);
                rd.dec_laplace(
                    u32::from(prob_model[pi]) << 7,
                    u32::from(prob_model[pi + 1]) << 6,
                )
            } else if budget - tell >= 2 {
                let raw = rd.dec_icdf(&SMALL_ENERGY_ICDF, 2) as i32;
                (raw >> 1) ^ -(raw & 1)
            } else if budget - tell >= 1 {
                -(rd.dec_bit_logp(1) as i32)
            } else {
                -1
            };
            let q = qi as f32;
            let idx = c * NB_EBANDS + i;
            let old_e = old_e_bands[idx].max(-9.0);
            old_e_bands[idx] = coef * old_e + *prev_c + q;
            *prev_c += q - beta * q;
        }
    }
}

/// Decodes scalar fine-energy refinement bits for bands in `start..end`.
pub(super) fn unquant_fine_energy(
    start: usize,
    end: usize,
    old_e_bands: &mut [f32; 2 * NB_EBANDS],
    fine_quant: &[i32; NB_EBANDS],
    rd: &mut RangeDecoder<'_>,
    channels: usize,
) {
    for (i, &fq) in fine_quant.iter().enumerate().take(end).skip(start) {
        if fq <= 0 {
            continue;
        }
        let step = ((1u32 << (14 - fq)) as f32) * (1.0 / 16_384.0);
        for c in 0..channels {
            let q2 = rd.dec_bits(fq as u32) as f32;
            old_e_bands[c * NB_EBANDS + i] += (q2 + 0.5) * step - 0.5;
        }
    }
}

/// Consumes any leftover whole bits after PVQ decoding to refine band energies by 1 bit/band.
pub(super) fn unquant_energy_finalise(
    start: usize,
    end: usize,
    old_e_bands: &mut [f32; 2 * NB_EBANDS],
    fine_quant: &[i32; NB_EBANDS],
    fine_priority: &[u8; NB_EBANDS],
    mut bits_left: i32,
    rd: &mut RangeDecoder<'_>,
    channels: usize,
) {
    let ch_i32 = channels as i32;
    for prio in 0u8..2 {
        for i in start..end {
            if bits_left < ch_i32 {
                break;
            }
            if fine_quant[i] >= MAX_FINE_BITS || fine_priority[i] != prio {
                continue;
            }
            let step = ((1u32 << (14 - fine_quant[i] - 1)) as f32) * (1.0 / 16_384.0);
            for c in 0..channels {
                let q2 = rd.dec_bits(1) as f32;
                old_e_bands[c * NB_EBANDS + i] += (q2 - 0.5) * step;
                bits_left -= 1;
            }
        }
    }
}
