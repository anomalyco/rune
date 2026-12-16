//! Split-BMP 2-stage overlapped trie lookup returning a packed 8-byte [`CharProps`].

use crate::CharProps;
use crate::tables::ascii::ASCII_PROPS;
use crate::tables::bmp::BMP_IDX1;
use crate::tables::dict::PROPS_DICT;
use crate::tables::stage2::STAGE2;
use crate::tables::supp::{PLANE14_IDX1, SUPP_IDX1, SUPP_IDX2};

/// Reads a 12-bit little-endian `PROPS_DICT` index from `STAGE2`.
#[inline(always)]
const fn read_stage2(off: usize) -> usize {
    let bi = off + (off >> 1);
    let pair = u16::from_le_bytes([STAGE2[bi], STAGE2[bi + 1]]);
    ((pair >> ((off & 1) << 2)) & 0x0FFF) as usize
}

/// Returns all packed per-scalar Unicode properties for `ch` in O(1) time:
/// - ASCII (`U+0000..=U+007F`): 1 aligned `u64` load (`ASCII_PROPS`).
/// - BMP (`U+0080..=U+FFFF`): 2 trie loads (`BMP_IDX1`, 12-bit `STAGE2`) + 1 `u64` dict load.
/// - Planes 1–3 (`U+10000..=U+3FFFF`) & Plane 14 (`U+E0000..=U+E01FF`): overlapped page lookup.
/// - Remaining high planes (`U+40000..=U+10FFFF`): exact branch constants (0 table bytes).
#[inline(always)]
pub const fn lookup(ch: char) -> CharProps {
    let cp = ch as u32;
    if cp < 0x80 {
        return CharProps::from_raw(ASCII_PROPS[cp as usize]);
    }
    if cp < 0x10000 {
        let off = BMP_IDX1[((cp >> 4) - 8) as usize] as usize + (cp & 0xF) as usize;
        return CharProps::from_raw(PROPS_DICT[read_stage2(off)]);
    }
    lookup_supplementary(cp)
}

#[inline]
const fn lookup_supplementary(cp: u32) -> CharProps {
    if cp < 0x40000 {
        let rel = (cp - 0x10000) as usize;
        let mid_off = SUPP_IDX1[rel >> 9] as usize + ((rel >> 4) & 0x1F);
        let s2_off = SUPP_IDX2[mid_off] as usize + (rel & 0xF);
        return CharProps::from_raw(PROPS_DICT[read_stage2(s2_off)]);
    }
    if cp >= 0xE0000 && cp < 0xE0200 {
        let rel = (cp - 0xE0000) as usize;
        let s2_off = PLANE14_IDX1[rel >> 4] as usize + (rel & 0xF);
        return CharProps::from_raw(PROPS_DICT[read_stage2(s2_off)]);
    }
    if (cp & 0xFFFE) == 0xFFFE {
        return CharProps::NONCHARACTER;
    }
    if cp >= 0xE0200 && cp <= 0xE0FFF {
        return CharProps::PLANE14_IGNORABLE;
    }
    if cp >= 0xF0000 {
        return CharProps::PRIVATE_USE;
    }
    CharProps::UNASSIGNED
}
