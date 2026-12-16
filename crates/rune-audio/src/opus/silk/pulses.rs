//! RFC 6716 §4.2.7.8 SILK linear prediction residual pulse, shell, LSB, and sign decoding.

use super::RangeDecoder;
use super::math::{MAX_FRAME_LEN, shl};
use super::tables::{
    LSB_ICDF, PULSES_PER_BLOCK_ICDF, RATE_LEVELS_ICDF, SHELL_CODE_OFFSETS, SHELL_CODE_TABLE_0,
    SHELL_CODE_TABLE_1, SHELL_CODE_TABLE_2, SHELL_CODE_TABLE_3, SIGN_ICDF,
};

const SHELL_BLOCK_LEN: usize = 16;
const LOG2_SHELL_BLOCK_LEN: usize = 4;
const MAX_SHELL_BLOCKS: usize = MAX_FRAME_LEN / SHELL_BLOCK_LEN;
const MAX_PULSES: i32 = 16;
const ESCAPE_RATE_LEVEL: usize = 9;
const MAX_LSHIFTS: i32 = 10;

/// Decodes quantized signed excitation pulses for `frame_len` samples.
///
/// For 10 ms mediumband (`frame_len == 120`), rounds up to 8 shell blocks (128 samples) per
/// RFC 6716 §4.2.7.8; `pulses` must have length `MAX_FRAME_LEN`.
pub(super) fn decode_pulses(
    rd: &mut RangeDecoder<'_>,
    pulses: &mut [i32; MAX_FRAME_LEN],
    signal_type: u8,
    quant_offset_type: u8,
    frame_len: usize,
) {
    let mut sum_pulses = [0i32; MAX_SHELL_BLOCKS];
    let mut n_lshifts = [0i32; MAX_SHELL_BLOCKS];

    let voiced_idx = usize::from(signal_type >> 1);
    let rate_level = rd.dec_icdf(&RATE_LEVELS_ICDF[voiced_idx], 8);
    let n_blocks = (frame_len + SHELL_BLOCK_LEN / 2) >> LOG2_SHELL_BLOCK_LEN;

    let rate_icdf = &PULSES_PER_BLOCK_ICDF[rate_level];
    for i in 0..n_blocks {
        let mut shifts = 0i32;
        let mut count = rd.dec_icdf(rate_icdf, 8) as i32;
        while count == MAX_PULSES + 1 {
            shifts += 1;
            let off = usize::from(shifts == MAX_LSHIFTS);
            count = rd.dec_icdf(&PULSES_PER_BLOCK_ICDF[ESCAPE_RATE_LEVEL][off..], 8) as i32;
        }
        sum_pulses[i] = count;
        n_lshifts[i] = shifts;
    }

    for i in 0..n_blocks {
        let block = &mut pulses[i * SHELL_BLOCK_LEN..(i + 1) * SHELL_BLOCK_LEN];
        if sum_pulses[i] > 0 {
            shell_decode(block, rd, sum_pulses[i]);
        } else {
            block.fill(0);
        }
    }

    for i in 0..n_blocks {
        let shifts = n_lshifts[i];
        if shifts > 0 {
            let block = &mut pulses[i * SHELL_BLOCK_LEN..(i + 1) * SHELL_BLOCK_LEN];
            for slot in block.iter_mut() {
                for _ in 0..shifts {
                    *slot = shl(*slot, 1) + rd.dec_icdf(&LSB_ICDF, 8) as i32;
                }
            }
            // Mark the block non-zero so sign decoding still inspects LSB-only pulses.
            sum_pulses[i] |= shifts << 5;
        }
    }

    decode_signs(
        rd,
        pulses,
        n_blocks,
        signal_type,
        quant_offset_type,
        &sum_pulses,
    );
}

#[inline]
fn decode_split(children: &mut [i32], rd: &mut RangeDecoder<'_>, total: i32, table: &[u8]) {
    if total > 0 {
        let off = usize::from(SHELL_CODE_OFFSETS[total as usize]);
        let left = rd.dec_icdf(&table[off..], 8) as i32;
        children[0] = left;
        children[1] = total - left;
    } else {
        children[0] = 0;
        children[1] = 0;
    }
}

fn shell_decode(p0: &mut [i32], rd: &mut RangeDecoder<'_>, total: i32) {
    let mut p3 = [0i32; 2];
    let mut p2 = [0i32; 4];
    let mut p1 = [0i32; 8];

    decode_split(&mut p3, rd, total, &SHELL_CODE_TABLE_3);
    for half in 0..2 {
        decode_split(
            &mut p2[half * 2..half * 2 + 2],
            rd,
            p3[half],
            &SHELL_CODE_TABLE_2,
        );
        for q in 0..2 {
            let i2 = half * 2 + q;
            decode_split(&mut p1[i2 * 2..i2 * 2 + 2], rd, p2[i2], &SHELL_CODE_TABLE_1);
            for leaf in 0..2 {
                let i1 = i2 * 2 + leaf;
                decode_split(&mut p0[i1 * 2..i1 * 2 + 2], rd, p1[i1], &SHELL_CODE_TABLE_0);
            }
        }
    }
}

fn decode_signs(
    rd: &mut RangeDecoder<'_>,
    pulses: &mut [i32; MAX_FRAME_LEN],
    n_blocks: usize,
    signal_type: u8,
    quant_offset_type: u8,
    sum_pulses: &[i32; MAX_SHELL_BLOCKS],
) {
    let base = 7 * (usize::from(quant_offset_type) + (usize::from(signal_type) << 1));
    let mut icdf = [0u8, 0u8];
    for (i, &p) in sum_pulses.iter().take(n_blocks).enumerate() {
        if p > 0 {
            icdf[0] = SIGN_ICDF[base + (p & 0x1F).min(6) as usize];
            let block = &mut pulses[i * SHELL_BLOCK_LEN..(i + 1) * SHELL_BLOCK_LEN];
            for slot in block.iter_mut() {
                if *slot > 0 {
                    if rd.dec_icdf(&icdf, 8) == 0 {
                        *slot = -*slot;
                    }
                }
            }
        }
    }
}
