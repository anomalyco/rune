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
    let out = &mut out[..block_size];
    // Prior samples are validated in [-2^32, 2^32 - 1], so the linear combination fits in i64.
    match order {
        0 => {
            for &sample in out.iter() {
                if sample < min_val || sample > max_val {
                    return Err(AudioError::InvalidData);
                }
            }
        }
        1 => {
            let mut s0 = out[0];
            for slot in &mut out[1..] {
                s0 = checked_sample(*slot, s0, min_val, max_val)?;
                *slot = s0;
            }
        }
        2 => {
            let (mut s1, mut s0) = (out[0], out[1]);
            for slot in &mut out[2..] {
                let sample = checked_sample(*slot, 2 * s0 - s1, min_val, max_val)?;
                s1 = s0;
                s0 = sample;
                *slot = sample;
            }
        }
        3 => {
            let (mut s2, mut s1, mut s0) = (out[0], out[1], out[2]);
            for slot in &mut out[3..] {
                let sample = checked_sample(*slot, 3 * s0 - 3 * s1 + s2, min_val, max_val)?;
                s2 = s1;
                s1 = s0;
                s0 = sample;
                *slot = sample;
            }
        }
        4 => {
            let (mut s3, mut s2, mut s1, mut s0) = (out[0], out[1], out[2], out[3]);
            for slot in &mut out[4..] {
                let pred = 4 * s0 - 6 * s1 + 4 * s2 - s3;
                let sample = checked_sample(*slot, pred, min_val, max_val)?;
                s3 = s2;
                s2 = s1;
                s1 = s0;
                s0 = sample;
                *slot = sample;
            }
        }
        _ => return Err(AudioError::InvalidData),
    }
    Ok(())
}

#[inline]
fn checked_sample(res: i64, pred: i64, min_val: i64, max_val: i64) -> Result<i64, AudioError> {
    let sample = res.checked_add(pred).ok_or(AudioError::InvalidData)?;
    if sample < min_val || sample > max_val {
        return Err(AudioError::InvalidData);
    }
    Ok(sample)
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

    // Store coefficients reversed in the tail of `coeffs_rev` so the inner dot product walks both
    // `coeffs_rev[32 - order..]` and `out[i - order..i]` forward contiguously.
    let mut coeffs_rev = [0i64; 32];
    let mut coeff_abs_sum = 0u64;
    for coeff in coeffs_rev[32 - order..].iter_mut().rev() {
        let c = reader.read_signed(precision)?;
        *coeff = c;
        coeff_abs_sum += c.unsigned_abs();
    }
    let half = 1u64 << (bps - 1);
    let max_pred = (coeff_abs_sum.saturating_mul(half) >> shift).saturating_add(1);
    let max_folded = half.saturating_add(max_pred).saturating_mul(2).min(MAX_FOLDED_RESIDUAL);
    decode_residual(reader, block_size, order, max_folded, &mut out[order..block_size])?;

    let taps = &coeffs_rev[32 - order..];
    let out = &mut out[..block_size];
    let (min_val, max_val) = sample_bounds(bps);
    for i in order..block_size {
        // order <= 32, |coeff| <= 2^14, |out| <= 2^32 => |sum| <= 2^51, so exact i64 addition
        // never overflows regardless of traversal direction.
        let mut sum = 0i64;
        for (&coeff, &prev) in taps.iter().zip(&out[i - order..i]) {
            sum += coeff * prev;
        }
        out[i] = checked_sample(out[i], sum >> shift, min_val, max_val)?;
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
            reader.read_rice_partition_fast(param, max_folded, dst)?;
        }
    }
    Ok(())
}
