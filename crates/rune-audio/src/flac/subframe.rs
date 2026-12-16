//! RFC 9639 FLAC subframe and Rice/Rice2 residual decoding.

use crate::error::AudioError;

use super::bits::{BitReader, sample_bounds};

/// Maximum zigzag-folded Rice/Rice2 residual representable in signed 32-bit range (RFC 9639 §9.2.7).
const MAX_FOLDED_RESIDUAL: u64 = u32::MAX as u64;

/// Decodes one FLAC subframe (`block_size` samples at `subframe_bps` bits, up to 33 for stereo
/// side channels) into `out[..block_size]`.
pub(crate) fn decode_subframe(
    reader: &mut BitReader<'_>,
    block_size: usize,
    subframe_bps: u32,
    out: &mut [i64],
) -> Result<(), AudioError> {
    if block_size == 0 || subframe_bps == 0 || subframe_bps > 33 || out.len() < block_size {
        return Err(AudioError::InvalidData);
    }

    let header = reader.read_byte()?;
    // RFC 9639 §9.2: leading zero bit padding is mandatory.
    if (header & 0x80) != 0 {
        return Err(AudioError::InvalidData);
    }
    let kind = (header >> 1) & 0x3F;
    let wasted_bits = if (header & 0x01) != 0 {
        if subframe_bps <= 1 {
            return Err(AudioError::InvalidData);
        }
        // k = zeros + 1 must leave at least 1 coded bit, so zeros <= subframe_bps - 2 (<= 31).
        let zeros = reader.read_unary_bounded(subframe_bps - 2)?;
        zeros + 1
    } else {
        0
    };

    let bps = subframe_bps - wasted_bits;
    let dst = &mut out[..block_size];
    match kind {
        0 => {
            let value = reader.read_signed(bps)?;
            dst.fill(value);
        }
        1 => {
            for slot in dst.iter_mut() {
                *slot = reader.read_signed(bps)?;
            }
        }
        8..=12 => {
            let order = usize::from(kind - 8);
            decode_fixed(reader, block_size, order, bps, dst)?;
        }
        32..=63 => {
            let order = usize::from(kind - 31);
            decode_lpc(reader, block_size, order, bps, dst)?;
        }
        _ => return Err(AudioError::InvalidData),
    }

    if wasted_bits > 0 {
        for slot in dst.iter_mut() {
            *slot <<= wasted_bits;
        }
    }
    Ok(())
}

fn decode_fixed(
    reader: &mut BitReader<'_>,
    block_size: usize,
    order: usize,
    bps: u32,
    out: &mut [i64],
) -> Result<(), AudioError> {
    if order > block_size {
        return Err(AudioError::InvalidData);
    }
    for slot in &mut out[..order] {
        *slot = reader.read_signed(bps)?;
    }
    // |sample| <= 2^(bps-1) and FIXED |pred| <= (2^order - 1) * 2^(bps-1).
    let max_folded = (2u64 << (bps - 1 + order as u32)).min(MAX_FOLDED_RESIDUAL);
    decode_residual(reader, block_size, order, max_folded, &mut out[order..block_size])?;

    let (min_val, max_val) = sample_bounds(bps);
    for i in order..block_size {
        // Prior samples are validated in [-2^32, 2^32 - 1], so the linear combination fits in i64.
        let pred = match order {
            0 => 0,
            1 => out[i - 1],
            2 => 2 * out[i - 1] - out[i - 2],
            3 => 3 * out[i - 1] - 3 * out[i - 2] + out[i - 3],
            4 => 4 * out[i - 1] - 6 * out[i - 2] + 4 * out[i - 3] - out[i - 4],
            _ => return Err(AudioError::InvalidData),
        };
        let sample = out[i].checked_add(pred).ok_or(AudioError::InvalidData)?;
        if sample < min_val || sample > max_val {
            return Err(AudioError::InvalidData);
        }
        out[i] = sample;
    }
    Ok(())
}

fn decode_lpc(
    reader: &mut BitReader<'_>,
    block_size: usize,
    order: usize,
    bps: u32,
    out: &mut [i64],
) -> Result<(), AudioError> {
    if order == 0 || order > 32 || order > block_size {
        return Err(AudioError::InvalidData);
    }
    for slot in &mut out[..order] {
        *slot = reader.read_signed(bps)?;
    }
    let prec_raw = reader.read_bits(4)? as u32;
    if prec_raw == 15 {
        return Err(AudioError::InvalidData);
    }
    let precision = prec_raw + 1;
    let shift_signed = reader.read_signed(5)?;
    if shift_signed < 0 {
        return Err(AudioError::InvalidData);
    }
    let shift = shift_signed as u32;

    let mut coeffs = [0i64; 32];
    let mut coeff_abs_sum = 0u64;
    for coeff in &mut coeffs[..order] {
        let c = reader.read_signed(precision)?;
        *coeff = c;
        coeff_abs_sum += c.unsigned_abs();
    }
    let half = 1u64 << (bps - 1);
    let max_pred = (coeff_abs_sum.saturating_mul(half) >> shift).saturating_add(1);
    let max_folded = half.saturating_add(max_pred).saturating_mul(2).min(MAX_FOLDED_RESIDUAL);
    decode_residual(reader, block_size, order, max_folded, &mut out[order..block_size])?;

    let (min_val, max_val) = sample_bounds(bps);
    for i in order..block_size {
        // order <= 32, |coeff| <= 2^14, |out| <= 2^32 => |sum| <= 2^51, well within i64.
        let mut sum = 0i64;
        for (j, &coeff) in coeffs[..order].iter().enumerate() {
            sum += coeff * out[i - 1 - j];
        }
        let sample = out[i]
            .checked_add(sum >> shift)
            .ok_or(AudioError::InvalidData)?;
        if sample < min_val || sample > max_val {
            return Err(AudioError::InvalidData);
        }
        out[i] = sample;
    }
    Ok(())
}

fn decode_residual(
    reader: &mut BitReader<'_>,
    block_size: usize,
    predictor_order: usize,
    max_folded: u64,
    residuals: &mut [i64],
) -> Result<(), AudioError> {
    let method = reader.read_bits(2)?;
    let (param_bits, escape_param) = match method {
        0 => (4u32, 0x0Fu32),
        1 => (5u32, 0x1Fu32),
        _ => return Err(AudioError::InvalidData),
    };
    let partition_order = reader.read_bits(4)? as u32;
    let partitions = 1usize << partition_order;
    if block_size % partitions != 0 {
        return Err(AudioError::InvalidData);
    }
    let part_size = block_size / partitions;
    if part_size < predictor_order {
        return Err(AudioError::InvalidData);
    }

    let mut cursor = 0usize;
    for partition in 0..partitions {
        let count = if partition == 0 {
            part_size - predictor_order
        } else {
            part_size
        };
        let dst = &mut residuals[cursor..cursor + count];
        cursor += count;

        let param = reader.read_bits(param_bits)? as u32;
        if param == escape_param {
            let raw_bits = reader.read_bits(5)? as u32;
            if raw_bits == 0 {
                dst.fill(0);
            } else {
                let needed_bits = (count as u64).saturating_mul(u64::from(raw_bits));
                if reader.remaining_bits() < needed_bits {
                    return Err(AudioError::UnexpectedEof);
                }
                for slot in dst {
                    *slot = reader.read_signed(raw_bits)?;
                }
            }
        } else {
            let min_step = 1u64 + u64::from(param);
            let quotient_cap = max_folded >> param;
            for (idx, slot) in dst.iter_mut().enumerate() {
                let min_needed = ((count - idx) as u64).saturating_mul(min_step);
                let rem_bits = reader.remaining_bits();
                if rem_bits < min_needed {
                    return Err(AudioError::UnexpectedEof);
                }
                let max_q = quotient_cap.min(rem_bits - min_needed).min(u64::from(u32::MAX)) as u32;
                let quotient = reader.read_unary_bounded(max_q)?;
                let remainder = reader.read_bits(param)?;
                let folded = (u64::from(quotient) << param) | remainder;
                if folded > max_folded {
                    return Err(AudioError::InvalidData);
                }
                *slot = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
            }
        }
    }
    Ok(())
}
