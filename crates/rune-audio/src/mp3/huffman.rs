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
const LUT_BITS: u32 = 8;
const LUT_SIZE: usize = 1 << LUT_BITS;
/// Tag bit for root-LUT entries whose codeword is longer than [`LUT_BITS`]; the lower 15 bits
/// store the flat tree node index reached after consuming [`LUT_BITS`] bits.
const LUT_DEEP_BIT: u16 = 0x8000;
const MAX_TREE_DEPTH: usize = 24;
/// Maximum bit-reservoir capacity in bytes (max `main_data_begin` 511 + max MPEG-1 L3 body 1420).
const RESERVOIR_CAP: usize = 2048;

/// Number of unsigned escape (`linbits`) bits appended when a decoded `big_values` sample is 15.
static LINBITS: [u32; 32] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 6, 8, 10, 13, 4, 5, 6, 7, 8, 9, 11,
    13,
];

/// Bounded MSB-first bitstream reader over a byte slice backed by a 64-bit reservoir.
#[derive(Clone, Copy)]
pub(super) struct BitReader<'a> {
    data: &'a [u8],
    /// Next unread byte index in `data` to pull into `buf` (byte-aligned whenever `rem > bits`).
    byte_pos: usize,
    /// Total unread bits remaining within the bounded `[bit_pos, bit_end)` window.
    rem: usize,
    /// Left-aligned MSB-first bit cache; top `bits` bits are valid, lower `64 - bits` are `0`.
    buf: u64,
    /// Number of valid bits currently cached in `buf` (`0..=64`, always `<= rem`).
    bits: u32,
}

impl<'a> BitReader<'a> {
    #[inline]
    pub(super) const fn new(data: &'a [u8], bit_pos: usize, bit_end: usize) -> Self {
        let cap = data.len().saturating_mul(8);
        let end = if bit_end < cap { bit_end } else { cap };
        let pos = if bit_pos < end { bit_pos } else { end };
        let rem = end - pos;
        if rem == 0 {
            return Self {
                data,
                byte_pos: data.len(),
                rem: 0,
                buf: 0,
                bits: 0,
            };
        }
        let start_byte = pos >> 3;
        let bit_off = (pos & 7) as u32;
        if bit_off == 0 {
            return Self {
                data,
                byte_pos: start_byte,
                rem,
                buf: 0,
                bits: 0,
            };
        }
        let avail_in_first = 8 - bit_off;
        let first_bits = if rem < avail_in_first as usize {
            rem as u32
        } else {
            avail_in_first
        };
        let shifted = (data[start_byte] as u64) << (56 + bit_off);
        let buf = shifted & (!0u64 << (64 - first_bits));
        Self {
            data,
            byte_pos: start_byte + 1,
            rem,
            buf,
            bits: first_bits,
        }
    }

    #[inline]
    pub(super) const fn remaining(&self) -> usize {
        self.rem
    }

    #[inline]
    fn refill(&mut self) {
        if self.bits >= 56 {
            return;
        }
        let unpulled = self.rem - self.bits as usize;
        if unpulled == 0 {
            return;
        }
        if unpulled >= 64 {
            let src = &self.data[self.byte_pos..self.byte_pos + 8];
            let chunk = u64::from_be_bytes([
                src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7],
            ]);
            let take_bytes = ((64 - self.bits) >> 3) as usize;
            let new_bits = self.bits + ((take_bytes as u32) << 3);
            self.buf = (self.buf | (chunk >> self.bits)) & (!0u64 << (64 - new_bits));
            self.byte_pos += take_bytes;
            self.bits = new_bits;
            return;
        }
        while self.bits <= 56 {
            let left = self.rem - self.bits as usize;
            if left == 0 {
                break;
            }
            let byte = self.data[self.byte_pos];
            self.byte_pos += 1;
            if left >= 8 {
                self.buf |= u64::from(byte) << (56 - self.bits);
                self.bits += 8;
            } else {
                let take = left as u32;
                let shifted = u64::from(byte) << (56 - self.bits);
                let shift_mask = 64 - self.bits - take;
                self.buf |= shifted & (!0u64 << shift_mask);
                self.bits += take;
                break;
            }
        }
    }

    #[inline]
    pub(super) fn read_bit(&mut self) -> Result<bool, Mp3Error> {
        if self.rem == 0 {
            return Err(Mp3Error::UnexpectedEof);
        }
        if self.bits == 0 {
            self.refill();
        }
        let bit = (self.buf >> 63) != 0;
        self.buf <<= 1;
        self.bits -= 1;
        self.rem -= 1;
        Ok(bit)
    }

    #[inline]
    pub(super) fn read_bits(&mut self, count: u32) -> Result<u32, Mp3Error> {
        if count == 0 {
            return Ok(0);
        }
        if count > 32 || self.rem < count as usize {
            return Err(Mp3Error::UnexpectedEof);
        }
        if self.bits < count {
            self.refill();
        }
        let val = (self.buf >> (64 - count)) as u32;
        self.buf <<= count;
        self.bits -= count;
        self.rem -= count as usize;
        Ok(val)
    }

    #[inline]
    pub(super) fn skip_bits(&mut self, count: u32) -> Result<(), Mp3Error> {
        let n = count as usize;
        if self.rem < n {
            return Err(Mp3Error::UnexpectedEof);
        }
        if count <= self.bits {
            if count == 64 {
                self.buf = 0;
            } else {
                self.buf <<= count;
            }
            self.bits -= count;
            self.rem -= n;
            return Ok(());
        }
        let extra = n - self.bits as usize;
        self.rem -= n;
        self.byte_pos += extra >> 3;
        let bit_off = (extra & 7) as u32;
        if bit_off == 0 {
            self.buf = 0;
            self.bits = 0;
        } else {
            let take_from_byte = 8 - bit_off;
            let keep = take_from_byte.min(self.rem.min(8) as u32);
            if keep == 0 {
                self.buf = 0;
                self.bits = 0;
            } else {
                let shifted = u64::from(self.data[self.byte_pos]) << (56 + bit_off);
                self.buf = shifted & (!0u64 << (64 - keep));
                self.bits = keep;
            }
            self.byte_pos += 1;
        }
        Ok(())
    }

    #[inline]
    fn peek_u8(&mut self) -> Option<usize> {
        if self.bits < LUT_BITS {
            self.refill();
            if self.bits < LUT_BITS {
                return None;
            }
        }
        Some((self.buf >> 56) as usize)
    }

    #[inline]
    fn consume_buffered(&mut self, count: u32) {
        debug_assert!(count <= LUT_BITS && count <= self.bits);
        self.buf <<= count;
        self.bits -= count;
        self.rem -= count as usize;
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
static T7: [u16; 71] = build_tree(
    &[0, 108, 115, 90, 227, 134, 109, 78, 119],
    &[
        85, 69, 84, 83, 53, 68, 37, 82, 21, 81, 5, 52, 80, 67, 51, 36, 66, 20, 65, 64, 4, 35, 50,
        3, 19, 49, 48, 34, 18, 33, 2, 32, 17, 1, 16, 0,
    ],
);
static T8: [u16; 71] = build_tree(
    &[0, 120, 206, 105, 142, 179, 97, 183, 115],
    &[
        85, 84, 69, 83, 53, 68, 37, 82, 5, 21, 81, 52, 67, 80, 51, 36, 66, 20, 65, 4, 64, 35, 50,
        19, 49, 3, 48, 34, 2, 32, 18, 33, 17, 1, 16, 0,
    ],
);
static T9: [u16; 71] = build_tree(
    &[0, 174, 217, 172, 177, 141, 107, 220, 108],
    &[
        85, 69, 53, 83, 84, 5, 68, 37, 82, 21, 81, 52, 67, 80, 4, 36, 66, 51, 64, 20, 65, 35, 50,
        19, 49, 3, 48, 34, 2, 18, 33, 32, 17, 1, 16, 0,
    ],
);
static T10: [u16; 127] = build_tree(
    &[
        0, 216, 156, 141, 185, 225, 154, 142, 198, 53, 107, 176, 205, 102, 99, 119,
    ],
    &[
        119, 103, 118, 87, 117, 102, 71, 116, 86, 101, 55, 115, 70, 85, 84, 99, 39, 114, 100, 7,
        112, 98, 69, 53, 6, 83, 68, 23, 113, 54, 38, 37, 82, 21, 81, 52, 67, 22, 97, 96, 5, 80, 36,
        66, 51, 4, 20, 65, 64, 35, 50, 3, 19, 49, 48, 34, 18, 33, 2, 32, 17, 1, 16, 0,
    ],
);
static T11: [u16; 127] = build_tree(
    &[
        0, 108, 214, 184, 97, 215, 52, 107, 240, 156, 166, 13, 182, 141, 167, 115,
    ],
    &[
        119, 103, 118, 117, 102, 71, 116, 87, 85, 86, 101, 55, 115, 70, 69, 84, 53, 83, 39, 114,
        100, 7, 113, 23, 112, 54, 99, 96, 68, 37, 82, 5, 21, 98, 38, 6, 22, 97, 81, 52, 80, 67, 51,
        36, 66, 20, 65, 4, 64, 35, 50, 19, 49, 3, 48, 34, 33, 18, 2, 32, 17, 1, 16, 0,
    ],
);
static T12: [u16; 127] = build_tree(
    &[
        0, 220, 108, 230, 216, 180, 97, 109, 154, 13, 27, 55, 27, 188, 13, 111,
    ],
    &[
        119, 103, 118, 87, 117, 102, 71, 116, 101, 86, 55, 115, 85, 39, 114, 70, 100, 23, 113, 7,
        112, 54, 99, 69, 84, 68, 6, 5, 38, 98, 97, 22, 96, 53, 83, 37, 82, 21, 81, 52, 67, 80, 4,
        36, 66, 20, 51, 65, 35, 50, 64, 3, 48, 19, 49, 34, 18, 33, 2, 32, 0, 17, 1, 16,
    ],
);
static T13: [u16; 511] = build_tree(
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
static T15: [u16; 511] = build_tree(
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
static T16: [u16; 511] = build_tree(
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
static T24: [u16; 511] = build_tree(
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

/// Expands the top [`LUT_BITS`] levels of a non-trivial full binary Huffman tree into a 256-entry
/// root lookup table at compile time.
const fn build_lut(tree: &[u16]) -> [u16; LUT_SIZE] {
    let mut lut = [0u16; LUT_SIZE];
    let mut prefix = 0usize;
    while prefix < LUT_SIZE {
        let mut idx = 0usize;
        let mut step = 0u16;
        let mut packed = 0u16;
        while step < LUT_BITS as u16 {
            let entry = tree[idx];
            let bit = (prefix >> (7 - step as usize)) & 1;
            idx = if bit != 0 { entry as usize } else { idx + 1 };
            step += 1;
            let next = tree[idx];
            if (next & LEAF_BIT) != 0 {
                packed = (step << 8) | (next & 0xFF);
                break;
            }
            if step == LUT_BITS as u16 {
                packed = LUT_DEEP_BIT | (idx as u16);
            }
        }
        lut[prefix] = packed;
        prefix += 1;
    }
    lut
}

static T1_LUT: [u16; LUT_SIZE] = build_lut(&T1);
static T2_LUT: [u16; LUT_SIZE] = build_lut(&T2);
static T3_LUT: [u16; LUT_SIZE] = build_lut(&T3);
static T5_LUT: [u16; LUT_SIZE] = build_lut(&T5);
static T6_LUT: [u16; LUT_SIZE] = build_lut(&T6);
static T7_LUT: [u16; LUT_SIZE] = build_lut(&T7);
static T8_LUT: [u16; LUT_SIZE] = build_lut(&T8);
static T9_LUT: [u16; LUT_SIZE] = build_lut(&T9);
static T10_LUT: [u16; LUT_SIZE] = build_lut(&T10);
static T11_LUT: [u16; LUT_SIZE] = build_lut(&T11);
static T12_LUT: [u16; LUT_SIZE] = build_lut(&T12);
static T13_LUT: [u16; LUT_SIZE] = build_lut(&T13);
static T15_LUT: [u16; LUT_SIZE] = build_lut(&T15);
static T16_LUT: [u16; LUT_SIZE] = build_lut(&T16);
static T24_LUT: [u16; LUT_SIZE] = build_lut(&T24);
static QUAD_A_LUT: [u16; LUT_SIZE] = build_lut(&QUAD_A);
static QUAD_B_LUT: [u16; LUT_SIZE] = build_lut(&QUAD_B);

#[inline]
fn big_values_tree(select: u8) -> Option<(&'static [u16], &'static [u16; LUT_SIZE])> {
    match select {
        1 => Some((&T1, &T1_LUT)),
        2 => Some((&T2, &T2_LUT)),
        3 => Some((&T3, &T3_LUT)),
        5 => Some((&T5, &T5_LUT)),
        6 => Some((&T6, &T6_LUT)),
        7 => Some((&T7, &T7_LUT)),
        8 => Some((&T8, &T8_LUT)),
        9 => Some((&T9, &T9_LUT)),
        10 => Some((&T10, &T10_LUT)),
        11 => Some((&T11, &T11_LUT)),
        12 => Some((&T12, &T12_LUT)),
        13 => Some((&T13, &T13_LUT)),
        15 => Some((&T15, &T15_LUT)),
        16..=23 => Some((&T16, &T16_LUT)),
        24..=31 => Some((&T24, &T24_LUT)),
        _ => None,
    }
}

#[inline]
fn decode_sym(
    bs: &mut BitReader<'_>,
    tree: &[u16],
    lut: &[u16; LUT_SIZE],
    bits_read: &mut u32,
    part3_bits: u32,
) -> Result<Option<u8>, Mp3Error> {
    let mut idx = 0usize;
    if part3_bits.saturating_sub(*bits_read) >= LUT_BITS {
        if let Some(prefix) = bs.peek_u8() {
            let packed = lut[prefix];
            if (packed & LUT_DEEP_BIT) == 0 {
                let len = u32::from(packed >> 8);
                bs.consume_buffered(len);
                *bits_read += len;
                return Ok(Some((packed & 0xFF) as u8));
            }
            bs.consume_buffered(LUT_BITS);
            *bits_read += LUT_BITS;
            idx = usize::from(packed & !LUT_DEEP_BIT);
        }
    }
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
    let mut bits_read = 0u32;
    let mut i = 0usize;
    let bv_len = (usize::from(channel.big_values) * 2).min(576);
    if part3_bits == 0 && bv_len == 0 {
        buf.fill(0.0);
        return Ok(0);
    }
    let regions = [
        channel.region1_start.min(bv_len),
        channel.region2_start.min(bv_len),
        bv_len,
    ];

    for (reg_idx, &reg_end) in regions.iter().enumerate() {
        if i >= reg_end {
            continue;
        }
        let select = channel.table_select[reg_idx];
        if select == 4 || select == 14 {
            return Err(Mp3Error::InvalidData);
        }
        let linbits = LINBITS[usize::from(select)];
        let Some((tree, lut)) = big_values_tree(select) else {
            while i < reg_end {
                buf[i] = 0.0;
                i += 1;
            }
            continue;
        };

        while i + 1 < reg_end {
            let sym = decode_sym(bs, tree, lut, &mut bits_read, part3_bits)?
                .ok_or(Mp3Error::InvalidData)?;
            let x = decode_component(bs, u32::from(sym >> 4), linbits, &mut bits_read, part3_bits)?
                .ok_or(Mp3Error::InvalidData)?;
            let y = decode_component(
                bs,
                u32::from(sym & 0xF),
                linbits,
                &mut bits_read,
                part3_bits,
            )?
            .ok_or(Mp3Error::InvalidData)?;
            buf[i] = x;
            buf[i + 1] = y;
            i += 2;
        }
    }

    let (quad_tree, quad_lut): (&[u16], &[u16; LUT_SIZE]) = if channel.count1_table_select == 0 {
        (&QUAD_A, &QUAD_A_LUT)
    } else {
        (&QUAD_B, &QUAD_B_LUT)
    };
    while i <= 572 && bits_read < part3_bits {
        let Some(sym) = decode_sym(bs, quad_tree, quad_lut, &mut bits_read, part3_bits)? else {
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

    buf[i..].fill(0.0);
    Ok(i)
}

#[cfg(test)]
mod tests {
    use super::{
        BitReader, LEAF_BIT, LUT_BITS, LUT_DEEP_BIT, Mp3Error, QUAD_A, QUAD_A_LUT, QUAD_B,
        QUAD_B_LUT, big_values_tree, decode_sym,
    };

    fn bit_at(data: &[u8], pos: usize) -> u32 {
        u32::from((data[pos >> 3] >> (7 - (pos & 7))) & 1)
    }

    fn read_ref(data: &[u8], pos: &mut usize, count: u32) -> u32 {
        let mut val = 0u32;
        for _ in 0..count {
            val = (val << 1) | bit_at(data, *pos);
            *pos += 1;
        }
        val
    }

    fn decode_ref(data: &[u8], pos: &mut usize, end: usize, tree: &[u16], left: &mut u32) -> Option<u8> {
        let mut idx = 0usize;
        loop {
            let entry = tree[idx];
            if (entry & LEAF_BIT) != 0 {
                return Some((entry & 0xFF) as u8);
            }
            if *left == 0 || *pos >= end {
                return None;
            }
            idx = if bit_at(data, *pos) != 0 { usize::from(entry) } else { idx + 1 };
            *pos += 1;
            *left -= 1;
        }
    }

    #[test]
    fn bit_reader_reservoir_matches_reference_across_alignments() {
        let mut data = [0u8; 40];
        for (i, b) in data.iter_mut().enumerate() { *b = (i as u8).wrapping_mul(73).wrapping_add(0x2D); }
        for start in 0..=9 {
            let end = start + 247;
            let (mut br, mut pos) = (BitReader::new(&data, start, end), start);
            for w in [0, 1, 7, 8, 3, 32, 13, 29, 5, 16, 1, 31, 4, 9, 2] {
                assert_eq!(br.remaining(), end - pos);
                assert_eq!(br.read_bits(w), Ok(read_ref(&data, &mut pos, w)));
            }
            assert_eq!(br.skip_bits(64), Ok(()));
            assert_eq!(br.skip_bits(11), Ok(()));
            pos += 75;
            while pos < end {
                assert_eq!(br.read_bit(), Ok(bit_at(&data, pos) != 0));
                pos += 1;
            }
            assert_eq!((br.remaining(), br.read_bit(), br.skip_bits(1)), (0, Err(Mp3Error::UnexpectedEof), Err(Mp3Error::UnexpectedEof)));
        }
        let mut empty = BitReader::new(&data, 12, 5);
        assert_eq!((empty.remaining(), empty.read_bits(0), empty.read_bits(33)), (0, Ok(0), Err(Mp3Error::UnexpectedEof)));
    }

    #[test]
    fn huffman_root_luts_match_tree_walk_and_bounds() {
        let mut data = [0u8; 32];
        for (i, b) in data.iter_mut().enumerate() { *b = (i as u8).wrapping_mul(131).wrapping_add(0x5A); }
        let check_table = |tree: &[u16], lut: &[u16; 256]| {
            for prefix in 0..256usize {
                let (mut idx, mut expected) = (0usize, 0u16);
                for step in 1..=LUT_BITS as u16 {
                    let bit = (prefix >> (8 - step as usize)) & 1;
                    idx = if bit != 0 { usize::from(tree[idx]) } else { idx + 1 };
                    let next = tree[idx];
                    if (next & LEAF_BIT) != 0 {
                        expected = (step << 8) | (next & 0xFF);
                        break;
                    }
                    if step == LUT_BITS as u16 {
                        expected = LUT_DEEP_BIT | (idx as u16);
                    }
                }
                assert_eq!(lut[prefix], expected);
            }
            for part3 in [0u32, 1, 5, 8, 9, 15, 64, 200] {
                let (mut br, mut pos, mut read, mut left) = (BitReader::new(&data, 3, 193), 3, 0, part3);
                loop {
                    let got = decode_sym(&mut br, tree, lut, &mut read, part3).unwrap();
                    assert_eq!(got, decode_ref(&data, &mut pos, 193, tree, &mut left));
                    assert_eq!(br.remaining(), 193 - pos);
                    if got.is_none() {
                        break;
                    }
                }
            }
        };
        for sel in [1, 2, 3, 5, 6, 7, 8, 9, 10, 11, 12, 13, 15, 16, 24] {
            let (tree, lut) = big_values_tree(sel).unwrap();
            check_table(tree, lut);
        }
        check_table(&QUAD_A, &QUAD_A_LUT);
        check_table(&QUAD_B, &QUAD_B_LUT);
    }
}
