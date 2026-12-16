//! RFC 7932 section 7 literal context lookup tables and context-map decoding.
//
// Lookup table values match the RFC 7932 specification and Google's Brotli reference
// implementation (Copyright 2013 Google Inc., MIT license; see `../LICENSE-MIT`).

use alloc::vec::Vec;

use crate::bit::BitReader;
use crate::error::{BrotliError, try_vec_zeroed};
use crate::huffman::HuffmanTable;

pub(crate) const LITERAL_CONTEXT_BITS: usize = 6;
pub(crate) const DISTANCE_CONTEXT_BITS: usize = 2;

const UTF8_P1_ASCII: [u8; 128] = [
     0,  0,  0,  0,  0,  0,  0,  0,  0,  4,  4,  0,  0,  4,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     8, 12, 16, 12, 12, 20, 12, 16, 24, 28, 12, 12, 32, 12, 36, 12,
    44, 44, 44, 44, 44, 44, 44, 44, 44, 44, 32, 32, 24, 40, 28, 12,
    12, 48, 52, 52, 52, 48, 52, 52, 52, 48, 52, 52, 52, 52, 52, 48,
    52, 52, 52, 52, 52, 48, 52, 52, 52, 52, 52, 24, 12, 28, 12, 12,
    12, 56, 60, 60, 60, 56, 60, 60, 60, 56, 60, 60, 60, 60, 60, 56,
    60, 60, 60, 60, 60, 56, 60, 60, 60, 60, 60, 24, 12, 28, 12,  0,
];

const UTF8_P2_ASCII: [u8; 128] = [
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     0,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,
     2,  2,  2,  2,  2,  2,  2,  2,  2,  2,  1,  1,  1,  1,  1,  1,
     1,  2,  2,  2,  2,  2,  2,  2,  2,  2,  2,  2,  2,  2,  2,  2,
     2,  2,  2,  2,  2,  2,  2,  2,  2,  2,  2,  1,  1,  1,  1,  1,
     1,  3,  3,  3,  3,  3,  3,  3,  3,  3,  3,  3,  3,  3,  3,  3,
     3,  3,  3,  3,  3,  3,  3,  3,  3,  3,  3,  1,  1,  1,  1,  0,
];

static CONTEXT_LUT: [[u8; 512]; 4] = build_context_lut();

const fn signed_bucket(byte: usize) -> u8 {
    match byte {
        0 => 0,
        1..=15 => 1,
        16..=63 => 2,
        64..=127 => 3,
        128..=191 => 4,
        192..=239 => 5,
        240..=254 => 6,
        _ => 7,
    }
}

const fn build_context_lut() -> [[u8; 512]; 4] {
    let mut lut = [[0u8; 512]; 4];
    let mut i = 0usize;
    while i < 256 {
        // Mode 0: LSB6.
        lut[0][i] = (i & 63) as u8;
        // Mode 1: MSB6.
        lut[1][i] = (i >> 2) as u8;
        // Mode 2: UTF8.
        lut[2][i] = if i < 128 {
            UTF8_P1_ASCII[i]
        } else if i < 192 {
            (i & 1) as u8
        } else {
            (2 | (i & 1)) as u8
        };
        lut[2][256 + i] = if i < 128 {
            UTF8_P2_ASCII[i]
        } else if i < 224 {
            0
        } else {
            2
        };
        // Mode 3: SIGNED.
        let bucket = signed_bucket(i);
        lut[3][i] = bucket << 3;
        lut[3][256 + i] = bucket;
        i += 1;
    }
    lut
}

#[inline]
pub(crate) fn context_lookup(mode: u8) -> &'static [u8; 512] {
    &CONTEXT_LUT[usize::from(mode & 3)]
}

/// Decodes a literal or distance context map of length `size`, returning `(num_trees, map)`.
pub(crate) fn decode_context_map(
    bits: &mut BitReader<'_>,
    size: usize,
) -> Result<(usize, Vec<u8>), BrotliError> {
    let num_trees = bits.decode_var_len_uint8()? + 1;
    let mut map = try_vec_zeroed(size)?;
    if num_trees == 1 {
        return Ok((1, map));
    }

    let rle_max = if bits.read_bits(1)? != 0 {
        bits.read_bits(4)? as usize + 1
    } else {
        0
    };
    let tree = HuffmanTable::read(bits, num_trees + rle_max)?;

    let mut idx = 0usize;
    while idx < size {
        let code = usize::from(tree.decode(bits)?);
        if code == 0 {
            idx += 1;
        } else if code <= rle_max {
            let extra = bits.read_bits(code as u32)? as usize;
            let reps = (1usize << code) + extra;
            if reps > size - idx {
                return Err(BrotliError::InvalidContextMap);
            }
            idx += reps;
        } else {
            map[idx] = (code - rle_max) as u8;
            idx += 1;
        }
    }

    if bits.read_bits(1)? != 0 {
        inverse_move_to_front(&mut map);
    }
    Ok((num_trees, map))
}

fn inverse_move_to_front(map: &mut [u8]) {
    let mut mtf: [u8; 256] = core::array::from_fn(|i| i as u8);
    for slot in map.iter_mut() {
        let index = usize::from(*slot);
        let value = mtf[index];
        *slot = value;
        if index != 0 {
            mtf.copy_within(0..index, 1);
            mtf[0] = value;
        }
    }
}
