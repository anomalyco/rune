//! MSB-first bitstream reader, Layer III bit reservoir, and ISO/IEC 11172-3 Annex B Huffman
//! decoding for `big_values` and `count1` partitions.
//!
//! Each full binary Huffman tree is stored in DFS pre-order as a 1-bit-per-node topology mask
//! (`0` = internal, `1` = leaf) paired with its leaf byte values, then expanded at compile time
//! into a flat `u16` table (left child at `idx + 1`, right child at `entry`, leaf tagged with
//! `0x8000 | sym`).

use super::requant_stereo::pow43;
use super::{GranuleChannel, Mp3Error};

const LEAF_BIT: u16 = 0x8000;
const MAX_TREE_DEPTH: usize = 24;
/// Maximum bit-reservoir capacity in bytes (max `main_data_begin` 511 + max MPEG-1 L3 body 1420).
const RESERVOIR_CAP: usize = 2048;

/// Number of unsigned escape (`linbits`) bits appended when a decoded `big_values` sample is 15.
const LINBITS: [u32; 32] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 6, 8, 10, 13, 4, 5, 6, 7, 8, 9, 11,
    13,
];

/// Bounded MSB-first bitstream reader over a byte slice.
#[derive(Clone, Copy)]
pub(super) struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
    bit_end: usize,
}

impl<'a> BitReader<'a> {
    #[inline]
    pub(super) const fn new(data: &'a [u8], bit_pos: usize, bit_end: usize) -> Self {
        let cap = data.len().saturating_mul(8);
        let end = if bit_end < cap { bit_end } else { cap };
        let pos = if bit_pos < end { bit_pos } else { end };
        Self {
            data,
            bit_pos: pos,
            bit_end: end,
        }
    }

    #[inline]
    pub(super) const fn remaining(&self) -> usize {
        self.bit_end - self.bit_pos
    }

    #[inline]
    pub(super) fn read_bit(&mut self) -> Result<bool, Mp3Error> {
        if self.bit_pos >= self.bit_end {
            return Err(Mp3Error::UnexpectedEof);
        }
        let byte = self.data[self.bit_pos >> 3];
        let shift = 7 - (self.bit_pos & 7);
        self.bit_pos += 1;
        Ok(((byte >> shift) & 1) != 0)
    }

    #[inline]
    pub(super) fn read_bits(&mut self, count: u32) -> Result<u32, Mp3Error> {
        let n = count as usize;
        if n == 0 {
            return Ok(0);
        }
        if n > 32 || self.bit_end - self.bit_pos < n {
            return Err(Mp3Error::UnexpectedEof);
        }
        let mut val = 0u32;
        for _ in 0..n {
            let byte = self.data[self.bit_pos >> 3];
            let shift = 7 - (self.bit_pos & 7);
            self.bit_pos += 1;
            val = (val << 1) | u32::from((byte >> shift) & 1);
        }
        Ok(val)
    }

    #[inline]
    pub(super) fn skip_bits(&mut self, count: u32) -> Result<(), Mp3Error> {
        let n = count as usize;
        if self.bit_end - self.bit_pos < n {
            return Err(Mp3Error::UnexpectedEof);
        }
        self.bit_pos += n;
        Ok(())
    }
}

/// Linear bit reservoir holding unread trailing bytes from previous Layer III frames.
#[derive(Clone, Debug)]
pub(super) struct BitReservoir {
    buf: [u8; RESERVOIR_CAP],
    len: usize,
    consumed: usize,
}

impl BitReservoir {
    pub(super) const fn new() -> Self {
        Self {
            buf: [0; RESERVOIR_CAP],
            len: 0,
            consumed: 0,
        }
    }

    pub(super) fn clear(&mut self) {
        self.len = 0;
        self.consumed = 0;
    }

    /// Retains `main_data_begin` unread bytes (or all available unread bytes on underflow), appends
    /// `pkt_main`, and returns the number of missing bytes on underflow.
    pub(super) fn fill(
        &mut self,
        pkt_main: &[u8],
        main_data_begin: usize,
    ) -> Result<usize, Mp3Error> {
        let end = main_data_begin
            .checked_add(pkt_main.len())
            .ok_or(Mp3Error::InvalidData)?;
        if end > RESERVOIR_CAP {
            return Err(Mp3Error::InvalidData);
        }
        let unread = self.len.saturating_sub(self.consumed);
        let underflow = if main_data_begin <= unread {
            let src_start = self.len - main_data_begin;
            self.buf.copy_within(src_start..self.len, 0);
            self.buf[main_data_begin..end].copy_from_slice(pkt_main);
            self.len = end;
            0
        } else {
            let src_start = self.len - unread;
            self.buf.copy_within(src_start..self.len, 0);
            let new_len = unread + pkt_main.len();
            self.buf[unread..new_len].copy_from_slice(pkt_main);
            self.len = new_len;
            main_data_begin - unread
        };
        self.consumed = 0;
        Ok(underflow)
    }

    pub(super) fn consume(&mut self, bytes: usize) {
        self.consumed = self.len.min(self.consumed.saturating_add(bytes));
    }

    pub(super) fn as_slice(&self) -> &[u8] {
        &self.buf[self.consumed..self.len]
    }
}

/// Expands a pre-order full binary Huffman tree into a flat `u16` lookup array at compile time.
const fn build_tree<const N: usize>(topo: &[u8], syms: &[u8]) -> [u16; N] {
    let mut out = [0u16; N];
    let mut stack = [0usize; MAX_TREE_DEPTH];
    let mut sp = 0usize;
    let mut sym_i = 0usize;
    let mut pos = 0usize;
    while pos < N {
        let is_leaf = ((topo[pos >> 3] >> (pos & 7)) & 1) != 0;
        if is_leaf {
            out[pos] = LEAF_BIT | (syms[sym_i] as u16);
            sym_i += 1;
            if sp > 0 {
                sp -= 1;
                out[stack[sp]] = (pos + 1) as u16;
            }
        } else {
            stack[sp] = pos;
            sp += 1;
        }
        pos += 1;
    }
    out
}

const T1: [u16; 7] = build_tree(&[120], &[17, 1, 16, 0]);
const T2: [u16; 17] = build_tree(&[192, 221, 1], &[34, 2, 18, 33, 32, 17, 1, 16, 0]);
const T3: [u16; 17] = build_tree(&[192, 189, 1], &[34, 2, 18, 33, 32, 16, 17, 1, 0]);
const T5: [u16; 31] = build_tree(
    &[0, 207, 102, 119],
    &[51, 35, 50, 49, 19, 3, 48, 34, 18, 33, 2, 32, 17, 1, 16, 0],
);
const T6: [u16; 31] = build_tree(
    &[128, 219, 156, 107],
    &[51, 3, 35, 50, 48, 19, 49, 34, 2, 18, 33, 32, 1, 17, 16, 0],
);
const T7: [u16; 71] = build_tree(
    &[0, 108, 115, 90, 227, 134, 109, 78, 119],
    &[
        85, 69, 84, 83, 53, 68, 37, 82, 21, 81, 5, 52, 80, 67, 51, 36, 66, 20, 65, 64, 4, 35, 50,
        3, 19, 49, 48, 34, 18, 33, 2, 32, 17, 1, 16, 0,
    ],
);
const T8: [u16; 71] = build_tree(
    &[0, 120, 206, 105, 142, 179, 97, 183, 115],
    &[
        85, 84, 69, 83, 53, 68, 37, 82, 5, 21, 81, 52, 67, 80, 51, 36, 66, 20, 65, 4, 64, 35, 50,
        19, 49, 3, 48, 34, 2, 32, 18, 33, 17, 1, 16, 0,
    ],
);
const T9: [u16; 71] = build_tree(
    &[0, 174, 217, 172, 177, 141, 107, 220, 108],
    &[
        85, 69, 53, 83, 84, 5, 68, 37, 82, 21, 81, 52, 67, 80, 4, 36, 66, 51, 64, 20, 65, 35, 50,
        19, 49, 3, 48, 34, 2, 18, 33, 32, 17, 1, 16, 0,
    ],
);
const T10: [u16; 127] = build_tree(
    &[
        0, 216, 156, 141, 185, 225, 154, 142, 198, 53, 107, 176, 205, 102, 99, 119,
    ],
    &[
        119, 103, 118, 87, 117, 102, 71, 116, 86, 101, 55, 115, 70, 85, 84, 99, 39, 114, 100, 7,
        112, 98, 69, 53, 6, 83, 68, 23, 113, 54, 38, 37, 82, 21, 81, 52, 67, 22, 97, 96, 5, 80, 36,
        66, 51, 4, 20, 65, 64, 35, 50, 3, 19, 49, 48, 34, 18, 33, 2, 32, 17, 1, 16, 0,
    ],
);
const T11: [u16; 127] = build_tree(
    &[
        0, 108, 214, 184, 97, 215, 52, 107, 240, 156, 166, 13, 182, 141, 167, 115,
    ],
    &[
        119, 103, 118, 117, 102, 71, 116, 87, 85, 86, 101, 55, 115, 70, 69, 84, 53, 83, 39, 114,
        100, 7, 113, 23, 112, 54, 99, 96, 68, 37, 82, 5, 21, 98, 38, 6, 22, 97, 81, 52, 80, 67, 51,
        36, 66, 20, 65, 4, 64, 35, 50, 19, 49, 3, 48, 34, 33, 18, 2, 32, 17, 1, 16, 0,
    ],
);
const T12: [u16; 127] = build_tree(
    &[
        0, 220, 108, 230, 216, 180, 97, 109, 154, 13, 27, 55, 27, 188, 13, 111,
    ],
    &[
        119, 103, 118, 87, 117, 102, 71, 116, 101, 86, 55, 115, 85, 39, 114, 70, 100, 23, 113, 7,
        112, 54, 99, 69, 84, 68, 6, 5, 38, 98, 97, 22, 96, 53, 83, 37, 82, 21, 81, 52, 67, 80, 4,
        36, 66, 20, 51, 65, 35, 50, 64, 3, 48, 19, 49, 34, 18, 33, 2, 32, 0, 17, 1, 16,
    ],
);
const T13: [u16; 511] = build_tree(
    &[
        0, 0, 248, 102, 99, 109, 184, 217, 176, 166, 211, 28, 54, 27, 115, 13, 115, 156, 195, 181,
        161, 217, 180, 97, 179, 177, 13, 220, 52, 135, 103, 195, 54, 115, 208, 26, 215, 104, 77,
        199, 108, 108, 131, 57, 206, 198, 156, 102, 99, 54, 186, 129, 107, 108, 54, 205, 6, 183,
        177, 57, 52, 103, 179, 121,
    ],
    &[
        254, 252, 253, 237, 255, 239, 223, 238, 207, 222, 191, 251, 206, 220, 175, 233, 236, 221,
        250, 205, 190, 235, 159, 249, 234, 189, 219, 143, 248, 204, 174, 158, 142, 127, 126, 247,
        218, 173, 188, 203, 246, 111, 232, 95, 157, 217, 245, 231, 172, 187, 79, 244, 202, 230,
        243, 63, 141, 216, 47, 242, 110, 156, 15, 201, 94, 171, 125, 215, 78, 200, 214, 62, 185,
        155, 170, 31, 241, 240, 186, 229, 228, 140, 109, 227, 226, 46, 14, 30, 225, 224, 93, 213,
        124, 199, 77, 139, 184, 212, 154, 169, 108, 198, 61, 211, 123, 45, 210, 29, 183, 92, 197,
        153, 122, 195, 167, 151, 75, 209, 13, 208, 138, 168, 76, 196, 107, 182, 60, 44, 194, 91,
        181, 137, 28, 193, 152, 12, 192, 180, 106, 166, 121, 59, 179, 136, 90, 43, 165, 105, 164,
        120, 135, 148, 119, 118, 178, 27, 177, 11, 176, 150, 74, 58, 163, 89, 149, 42, 162, 26,
        161, 10, 104, 160, 134, 73, 147, 57, 88, 133, 103, 41, 146, 87, 117, 56, 131, 102, 71, 116,
        86, 101, 115, 25, 145, 9, 144, 72, 132, 114, 70, 100, 40, 130, 24, 55, 39, 23, 113, 85, 7,
        112, 54, 99, 69, 84, 38, 98, 53, 129, 8, 128, 22, 97, 6, 96, 83, 68, 37, 82, 5, 21, 81, 52,
        67, 80, 36, 66, 51, 20, 65, 4, 64, 35, 50, 19, 49, 3, 48, 34, 18, 33, 2, 32, 17, 1, 16, 0,
    ],
);
const T15: [u16; 511] = build_tree(
    &[
        0, 96, 107, 108, 141, 205, 134, 205, 198, 102, 13, 179, 217, 152, 179, 193, 154, 141, 205,
        134, 205, 198, 166, 13, 108, 141, 109, 184, 105, 195, 166, 141, 181, 6, 54, 27, 103, 163,
        53, 54, 135, 205, 28, 155, 54, 176, 53, 54, 27, 27, 155, 13, 155, 57, 54, 115, 208, 102,
        142, 173, 49, 231, 176, 115,
    ],
    &[
        255, 239, 254, 223, 238, 253, 207, 252, 222, 237, 191, 251, 206, 236, 221, 175, 250, 190,
        235, 205, 220, 159, 249, 234, 189, 219, 143, 248, 204, 158, 233, 127, 247, 173, 218, 188,
        111, 174, 15, 203, 246, 142, 232, 95, 157, 245, 126, 231, 172, 202, 187, 217, 141, 79, 244,
        63, 243, 216, 230, 47, 242, 110, 240, 31, 241, 156, 201, 94, 171, 186, 229, 125, 215, 78,
        228, 140, 200, 62, 109, 214, 227, 155, 185, 46, 170, 226, 30, 225, 14, 224, 93, 213, 124,
        199, 77, 139, 212, 184, 154, 169, 108, 198, 61, 211, 210, 45, 13, 29, 123, 183, 209, 92,
        208, 197, 138, 168, 76, 196, 107, 182, 153, 12, 60, 195, 122, 167, 166, 192, 11, 194, 44,
        91, 181, 28, 137, 152, 193, 75, 180, 106, 59, 121, 179, 151, 136, 43, 90, 178, 165, 27,
        177, 176, 105, 150, 74, 164, 120, 135, 58, 163, 89, 149, 42, 162, 26, 161, 10, 160, 104,
        134, 73, 148, 57, 147, 119, 9, 88, 133, 41, 103, 118, 146, 145, 25, 144, 72, 132, 87, 117,
        56, 131, 102, 71, 40, 130, 24, 129, 116, 8, 128, 86, 101, 55, 115, 70, 39, 114, 100, 23,
        85, 113, 7, 112, 54, 99, 69, 84, 38, 98, 22, 6, 96, 53, 97, 83, 68, 37, 82, 21, 81, 5, 80,
        52, 67, 36, 66, 51, 65, 20, 4, 35, 50, 64, 3, 19, 49, 48, 34, 18, 33, 2, 32, 17, 1, 16, 0,
    ],
);
const T16: [u16; 511] = build_tree(
    &[
        0, 216, 108, 154, 99, 135, 155, 2, 93, 107, 230, 104, 142, 15, 23, 52, 27, 219, 176, 53,
        107, 112, 77, 199, 102, 3, 54, 199, 230, 112, 173, 97, 211, 177, 53, 216, 28, 55, 154, 141,
        115, 128, 115, 60, 205, 198, 156, 102, 131, 115, 230, 104, 227, 161, 217, 172, 209, 214,
        192, 230, 180, 153, 179, 121,
    ],
    &[
        239, 254, 223, 253, 207, 252, 191, 251, 175, 250, 159, 249, 248, 143, 127, 247, 111, 246,
        255, 95, 245, 79, 244, 243, 240, 63, 206, 236, 221, 222, 233, 234, 217, 238, 237, 235, 190,
        205, 220, 219, 174, 204, 173, 218, 126, 172, 202, 201, 125, 94, 189, 242, 47, 15, 31, 241,
        158, 188, 203, 142, 232, 157, 231, 187, 141, 216, 110, 230, 156, 171, 186, 229, 215, 78,
        228, 140, 200, 62, 109, 214, 155, 185, 170, 225, 212, 184, 169, 123, 183, 208, 227, 14,
        224, 93, 213, 124, 199, 77, 139, 154, 108, 198, 61, 92, 197, 13, 138, 168, 153, 76, 182,
        122, 60, 91, 137, 28, 192, 152, 121, 226, 46, 30, 211, 45, 210, 209, 59, 151, 136, 29, 196,
        107, 195, 167, 44, 194, 181, 193, 12, 75, 180, 106, 166, 179, 90, 165, 43, 178, 27, 177,
        11, 176, 105, 150, 74, 164, 120, 135, 163, 58, 89, 42, 149, 104, 161, 134, 119, 148, 73,
        87, 103, 162, 26, 10, 160, 57, 147, 88, 133, 41, 146, 118, 9, 25, 145, 144, 72, 132, 117,
        56, 131, 102, 40, 130, 71, 116, 24, 129, 128, 8, 86, 55, 115, 101, 70, 39, 114, 100, 85, 7,
        23, 113, 112, 54, 99, 69, 84, 38, 98, 22, 97, 6, 96, 83, 53, 68, 37, 82, 81, 21, 5, 52, 67,
        80, 36, 66, 51, 20, 65, 4, 64, 35, 50, 19, 49, 3, 48, 34, 18, 33, 2, 32, 17, 1, 16, 0,
    ],
);
const T24: [u16; 511] = build_tree(
    &[
        0, 155, 77, 27, 110, 54, 108, 26, 217, 216, 108, 216, 108, 108, 118, 0, 27, 143, 27, 109,
        230, 176, 217, 216, 108, 176, 217, 216, 108, 216, 204, 177, 217, 192, 198, 57, 205, 28,
        115, 108, 131, 155, 141, 205, 6, 54, 27, 155, 13, 155, 54, 58, 135, 205, 198, 198, 13, 88,
        107, 54, 218, 134, 215, 108,
    ],
    &[
        239, 254, 223, 253, 207, 252, 191, 251, 250, 175, 159, 249, 248, 143, 127, 247, 111, 246,
        95, 245, 79, 244, 63, 243, 47, 242, 241, 31, 240, 15, 238, 222, 237, 206, 236, 221, 190,
        235, 205, 220, 174, 234, 189, 219, 204, 158, 233, 173, 218, 188, 203, 142, 232, 157, 217,
        126, 231, 172, 255, 202, 187, 141, 216, 14, 224, 13, 230, 110, 156, 201, 94, 186, 229, 171,
        125, 215, 228, 140, 200, 78, 46, 62, 109, 214, 227, 155, 185, 170, 226, 30, 225, 93, 213,
        124, 199, 77, 139, 184, 212, 154, 169, 108, 198, 61, 211, 45, 210, 29, 123, 183, 209, 92,
        197, 138, 168, 153, 76, 196, 107, 182, 208, 12, 60, 195, 122, 167, 44, 194, 91, 181, 28,
        137, 152, 193, 75, 192, 11, 59, 176, 10, 26, 180, 106, 166, 121, 151, 160, 9, 144, 179,
        136, 43, 90, 178, 165, 27, 177, 105, 150, 164, 74, 120, 135, 58, 163, 89, 149, 42, 162,
        161, 104, 134, 119, 73, 148, 57, 147, 88, 133, 41, 103, 118, 146, 25, 145, 72, 132, 87,
        117, 56, 131, 102, 40, 130, 24, 71, 116, 129, 8, 128, 86, 101, 23, 7, 112, 115, 55, 39,
        114, 70, 100, 85, 113, 54, 99, 69, 84, 38, 98, 22, 97, 6, 96, 53, 83, 68, 37, 82, 21, 5,
        80, 81, 52, 67, 36, 66, 51, 20, 65, 4, 64, 35, 50, 19, 49, 3, 48, 34, 18, 33, 2, 32, 17, 1,
        16, 0,
    ],
);
const QUAD_A: [u16; 31] = build_tree(
    &[192, 230, 108, 118],
    &[11, 15, 13, 14, 7, 5, 9, 6, 3, 10, 12, 2, 1, 4, 8, 0],
);
const QUAD_B: [u16; 31] = build_tree(
    &[176, 217, 216, 108],
    &[15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0],
);

#[inline]
fn big_values_tree(select: u8) -> Option<&'static [u16]> {
    match select {
        1 => Some(&T1),
        2 => Some(&T2),
        3 => Some(&T3),
        5 => Some(&T5),
        6 => Some(&T6),
        7 => Some(&T7),
        8 => Some(&T8),
        9 => Some(&T9),
        10 => Some(&T10),
        11 => Some(&T11),
        12 => Some(&T12),
        13 => Some(&T13),
        15 => Some(&T15),
        16..=23 => Some(&T16),
        24..=31 => Some(&T24),
        _ => None,
    }
}

#[inline]
fn decode_sym(
    bs: &mut BitReader<'_>,
    tree: &[u16],
    bits_read: &mut u32,
    part3_bits: u32,
) -> Result<Option<u8>, Mp3Error> {
    let mut idx = 0usize;
    loop {
        let entry = *tree.get(idx).ok_or(Mp3Error::InvalidData)?;
        if (entry & LEAF_BIT) != 0 {
            return Ok(Some((entry & 0xFF) as u8));
        }
        if *bits_read >= part3_bits || bs.remaining() == 0 {
            return Ok(None);
        }
        let bit = bs.read_bit()?;
        *bits_read += 1;
        idx = if bit { usize::from(entry) } else { idx + 1 };
    }
}

#[inline]
fn decode_component(
    bs: &mut BitReader<'_>,
    raw: u32,
    linbits: u32,
    bits_read: &mut u32,
    part3_bits: u32,
) -> Result<Option<f32>, Mp3Error> {
    if raw == 0 {
        return Ok(Some(0.0));
    }
    let mut mag = raw;
    if mag == 15 && linbits > 0 {
        if part3_bits.saturating_sub(*bits_read) < linbits {
            return Ok(None);
        }
        mag += bs.read_bits(linbits)?;
        *bits_read += linbits;
    }
    if *bits_read >= part3_bits {
        return Ok(None);
    }
    let neg = bs.read_bit()?;
    *bits_read += 1;
    let scaled = pow43(mag as u16);
    Ok(Some(if neg { -scaled } else { scaled }))
}

/// Decodes the `big_values` and `count1` Huffman partitions into `buf`, raising each decoded
/// integer magnitude to `4/3` and strictly enforcing the `part3_bits` boundary.
pub(super) fn read_huffman_samples(
    bs: &mut BitReader<'_>,
    channel: &GranuleChannel,
    part3_bits: u32,
    buf: &mut [f32; 576],
) -> Result<usize, Mp3Error> {
    if part3_bits == 0 {
        buf.fill(0.0);
        return Ok(0);
    }

    let mut bits_read = 0u32;
    let mut i = 0usize;
    let bv_len = (usize::from(channel.big_values) * 2).min(576);
    let regions = [
        channel.region1_start.min(bv_len),
        channel.region2_start.min(bv_len),
        bv_len,
    ];
    let mut halted = false;

    for (reg_idx, &reg_end) in regions.iter().enumerate() {
        let select = channel.table_select[reg_idx];
        let linbits = LINBITS[usize::from(select)];
        let Some(tree) = big_values_tree(select) else {
            while i < reg_end {
                buf[i] = 0.0;
                i += 1;
            }
            continue;
        };

        while i + 1 < reg_end && bits_read < part3_bits {
            let Some(sym) = decode_sym(bs, tree, &mut bits_read, part3_bits)? else {
                halted = true;
                break;
            };
            let Some(x) =
                decode_component(bs, u32::from(sym >> 4), linbits, &mut bits_read, part3_bits)?
            else {
                halted = true;
                break;
            };
            let Some(y) = decode_component(
                bs,
                u32::from(sym & 0xF),
                linbits,
                &mut bits_read,
                part3_bits,
            )?
            else {
                halted = true;
                break;
            };
            buf[i] = x;
            buf[i + 1] = y;
            i += 2;
        }
        if halted {
            break;
        }
    }

    if !halted {
        let quad_tree: &[u16] = if channel.count1_table_select == 0 {
            &QUAD_A
        } else {
            &QUAD_B
        };
        while i <= 572 && bits_read < part3_bits {
            let Some(sym) = decode_sym(bs, quad_tree, &mut bits_read, part3_bits)? else {
                break;
            };
            let ones = u32::from(sym & 0xF).count_ones();
            if part3_bits.saturating_sub(bits_read) < ones {
                break;
            }
            for q in 0..4 {
                if (sym & (8 >> q)) != 0 {
                    let neg = bs.read_bit()?;
                    bits_read += 1;
                    buf[i + q] = if neg { -1.0 } else { 1.0 };
                } else {
                    buf[i + q] = 0.0;
                }
            }
            i += 4;
        }
    }

    buf[i..].fill(0.0);
    Ok(i)
}
