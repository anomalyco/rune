//! UAX #9 `Bidi_Mirroring_Glyph`, `Bidi_Mirrored`, and `Bidi_Paired_Bracket_Type`.

use crate::lookup;
use crate::tables::bidi::{BIDI_MIRROR_BRACKETS, BIDI_MIRROR_OVERFLOW};

/// Unicode `Bidi_Paired_Bracket_Type` property (UAX #9 N0).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BidiPairedBracketType {
    /// Not a paired bracket.
    #[default]
    None = 0,
    /// Opening paired bracket (`o`).
    Open = 1,
    /// Closing paired bracket (`c`).
    Close = 2,
}

/// Combined bidi mirroring and paired-bracket record for a Unicode scalar value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BidiMirroringGlyph {
    /// Canonical mirroring glyph when one exists in `BidiMirroring.txt`.
    pub mirroring_glyph: Option<char>,
    /// Whether `ch` carries the binary `Bidi_Mirrored` property.
    pub mirrored: bool,
    /// Paired bracket role in `BidiBrackets.txt`.
    pub paired_bracket_type: BidiPairedBracketType,
}

/// Returns the canonical bracket representative for UAX #9 N0 matching
/// (`U+2329 <-> U+3008` and `U+232A <-> U+3009`).
#[inline(always)]
pub const fn canonical_bracket_equivalent(ch: char) -> char {
    match ch {
        '\u{2329}' => '\u{3008}',
        '\u{232A}' => '\u{3009}',
        other => other,
    }
}

/// Returns `true` when `actual_close` matches `expected_close` under UAX #9 N0
/// canonical bracket equivalence.
#[inline(always)]
pub const fn bidi_brackets_match(expected_close: char, actual_close: char) -> bool {
    expected_close == actual_close
        || canonical_bracket_equivalent(expected_close)
            == canonical_bracket_equivalent(actual_close)
}

/// Looks up `BidiMirroringGlyph` for `ch` (O(1) fast return when not mirrored).
#[inline]
pub fn bidi_mirroring_glyph(ch: char) -> BidiMirroringGlyph {
    if !lookup(ch).is_bidi_mirrored() {
        return BidiMirroringGlyph::default();
    }
    let cp = ch as u32;
    let Ok(idx) = BIDI_MIRROR_BRACKETS.binary_search_by_key(&cp, |&e| e & 0x001F_FFFF) else {
        return BidiMirroringGlyph {
            mirroring_glyph: None,
            mirrored: true,
            paired_bracket_type: BidiPairedBracketType::None,
        };
    };
    let entry = BIDI_MIRROR_BRACKETS[idx];
    let paired_bracket_type = match (entry >> 21) & 0x3 {
        1 => BidiPairedBracketType::Open,
        2 => BidiPairedBracketType::Close,
        _ => BidiPairedBracketType::None,
    };
    let payload = (entry >> 24) as u8;
    let mirror_cp = if (entry & (1 << 23)) != 0 {
        BIDI_MIRROR_OVERFLOW[usize::from(payload)]
    } else {
        cp.wrapping_add_signed(i32::from(payload as i8))
    };
    BidiMirroringGlyph {
        mirroring_glyph: char::from_u32(mirror_cp),
        mirrored: true,
        paired_bracket_type,
    }
}
