//! RFC 7932 command, block-length, window-bits, and distance tables.

use crate::bit::BitReader;
use crate::error::BrotliError;

pub(crate) const WINDOW_GAP: usize = 16;
pub(crate) const NUM_DISTANCE_SHORT_CODES: usize = 16;
pub(crate) const MAX_ALLOWED_DISTANCE: u64 = 0x7FFF_FFFC;
pub(crate) const NUM_BLOCK_LENGTH_CODES: usize = 26;
pub(crate) const NUM_LITERAL_CODES: usize = 256;
pub(crate) const NUM_INSERT_AND_COPY_CODES: usize = 704;
pub(crate) const MAX_META_BLOCK_LEN: u32 = 1 << 24;

/// Initial distance ring buffer `[16, 15, 11, 4]` where `4` is the most recent distance
/// (RFC 7932 section 4).
pub(crate) const INITIAL_DIST_RB: [u64; 4] = [16, 15, 11, 4];

/// Ring-buffer slot offset (modulo 4) for each of the 16 distance short codes.
pub(crate) const SHORT_DIST_INDEX_OFFSET: [usize; NUM_DISTANCE_SHORT_CODES] =
    [3, 2, 1, 0, 3, 3, 3, 3, 3, 3, 2, 2, 2, 2, 2, 2];

/// Signed delta applied to the selected ring-buffer distance for each of the 16 short codes.
pub(crate) const SHORT_DIST_VALUE_OFFSET: [i8; NUM_DISTANCE_SHORT_CODES] =
    [0, 0, 0, 0, -1, 1, -2, 2, -3, 3, -1, 1, -2, 2, -3, 3];

/// Base offset and extra-bit count for a block-length prefix code (RFC 7932 section 6).
#[derive(Clone, Copy)]
pub(crate) struct PrefixCodeRange {
    pub(crate) offset: u16,
    pub(crate) nbits: u8,
}

const fn range(offset: u16, nbits: u8) -> PrefixCodeRange {
    PrefixCodeRange { offset, nbits }
}

pub(crate) const BLOCK_LEN_PREFIX: [PrefixCodeRange; NUM_BLOCK_LENGTH_CODES] = [
    range(1, 2),
    range(5, 2),
    range(9, 2),
    range(13, 2),
    range(17, 3),
    range(25, 3),
    range(33, 3),
    range(41, 3),
    range(49, 4),
    range(65, 4),
    range(81, 4),
    range(97, 4),
    range(113, 5),
    range(145, 5),
    range(177, 5),
    range(209, 5),
    range(241, 6),
    range(305, 6),
    range(369, 7),
    range(497, 8),
    range(753, 9),
    range(1265, 10),
    range(2289, 11),
    range(4337, 12),
    range(8433, 13),
    range(16625, 24),
];

/// Decoded insert-and-copy command entry (RFC 7932 section 5).
#[derive(Clone, Copy)]
pub(crate) struct CmdLutEntry {
    pub(crate) insert_offset: u16,
    pub(crate) copy_offset: u16,
    pub(crate) insert_extra: u8,
    pub(crate) copy_extra: u8,
    pub(crate) implicit_distance: bool,
    pub(crate) dist_context: u8,
}

pub(crate) const CMD_LUT: [CmdLutEntry; NUM_INSERT_AND_COPY_CODES] = build_cmd_lut();

const fn build_cmd_lut() -> [CmdLutEntry; NUM_INSERT_AND_COPY_CODES] {
    const INS_BASE: [u16; 24] = [
        0, 1, 2, 3, 4, 5, 6, 8, 10, 14, 18, 26, 34, 50, 66, 98, 130, 194, 322, 578, 1090, 2114,
        6210, 22594,
    ];
    const INS_EXTRA: [u8; 24] = [
        0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 12, 14, 24,
    ];
    const COPY_BASE: [u16; 24] = [
        2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 14, 18, 22, 30, 38, 54, 70, 102, 134, 198, 326, 582, 1094,
        2118,
    ];
    const COPY_EXTRA: [u8; 24] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 24,
    ];
    const RANGE_INS: [usize; 11] = [0, 0, 0, 0, 8, 8, 0, 16, 8, 16, 16];
    const RANGE_COPY: [usize; 11] = [0, 8, 0, 8, 0, 8, 16, 0, 16, 8, 16];
    const EMPTY: CmdLutEntry = CmdLutEntry {
        insert_offset: 0,
        copy_offset: 0,
        insert_extra: 0,
        copy_extra: 0,
        implicit_distance: false,
        dist_context: 0,
    };

    let mut lut = [EMPTY; NUM_INSERT_AND_COPY_CODES];
    let mut code = 0usize;
    while code < NUM_INSERT_AND_COPY_CODES {
        let band = code >> 6;
        let ins_idx = RANGE_INS[band] + ((code >> 3) & 7);
        let copy_idx = RANGE_COPY[band] + (code & 7);
        let copy_offset = COPY_BASE[copy_idx];
        let dist_context = if copy_offset >= 5 {
            3
        } else {
            (copy_offset - 2) as u8
        };
        lut[code] = CmdLutEntry {
            insert_offset: INS_BASE[ins_idx],
            copy_offset,
            insert_extra: INS_EXTRA[ins_idx],
            copy_extra: COPY_EXTRA[copy_idx],
            implicit_distance: code < 128,
            dist_context,
        };
        code += 1;
    }
    lut
}

/// Decodes RFC 7932 section 9.1 `WBITS` in `10..=24`, rejecting reserved `0x11`.
pub(crate) fn decode_window_bits(bits: &mut BitReader<'_>) -> Result<u32, BrotliError> {
    if bits.read_bits(1)? == 0 {
        return Ok(16);
    }
    let hi = bits.read_bits(3)?;
    if hi != 0 {
        return Ok(17 + hi);
    }
    match bits.read_bits(3)? {
        0 => Ok(17),
        1 => Err(BrotliError::InvalidWindowBits),
        lo => Ok(8 + lo),
    }
}

/// Computes the standard RFC 7932 section 4 distance alphabet size (`MAXNBITS = 24`).
#[inline]
pub(crate) const fn distance_alphabet_size(npostfix: u32, ndirect: usize) -> usize {
    NUM_DISTANCE_SHORT_CODES + ndirect + (48usize << npostfix)
}
