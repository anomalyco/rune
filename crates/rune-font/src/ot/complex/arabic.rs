//! Unicode §9.2 Arabic and Syriac cursive joining engine and feature ordering.
//!
//! The compact 3-stage joining-type lookup table (873 bytes) is derived from the
//! Unicode Character Database `ArabicShaping` data (`Copyright © Unicode, Inc.`,
//! `SPDX-License-Identifier: Unicode-3.0`).

use crate::be::{Tag, tags};
use crate::ot::complex::glyph_mask;
use crate::ot::layout::GlyphInfo;
use rune_unicode::GeneralCategory;

/// Total static `.rodata` footprint (in bytes) of the packed `ArabicShaping` lookup tables.
pub const JOINING_TABLE_BYTES: usize = STAGE0.len() + STAGE1.len() + STAGE2.len() + LEAVES.len();

const MAX_TABLE_CP: u32 = 0x1EA00;

/// Unicode `Joining_Type` property (UAX #44 / Unicode §9.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum JoiningType {
    /// `U` — does not join on either side (includes `U+200C` ZWNJ and non-joining characters).
    NonJoining = 0,
    /// `L` — joins only to the logical-next character.
    LeftJoining = 1,
    /// `R` — joins only to the logical-previous character (e.g. Arabic Alef, Reh, Dal).
    RightJoining = 2,
    /// `D` — joins on both sides (e.g. Arabic Beh, Meem, Lam, Heh).
    DualJoining = 3,
    /// `C` — join-causing without being a standard letter (e.g. `U+0640` Tatweel, `U+200D` ZWJ).
    JoinCausing = 4,
    /// `T` — transparent combining/format mark ignored during joining (e.g. Fatha, Shadda).
    Transparent = 5,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum RawJoining {
    U = 0,
    L = 1,
    R = 2,
    D = 3,
    Alaph = 4,
    DalathRish = 5,
    T = 6,
}

const ACT_ISOL: u8 = 0;
const ACT_FINA: u8 = 1;
const ACT_FIN2: u8 = 2;
const ACT_FIN3: u8 = 3;
const ACT_MEDI: u8 = 4;
const ACT_MED2: u8 = 5;
const ACT_INIT: u8 = 6;
const ACT_NONE: u8 = 7;

const ARABIC_FORM_MASK: u32 = glyph_mask::ISOL
    | glyph_mask::FINA
    | glyph_mask::FIN2
    | glyph_mask::FIN3
    | glyph_mask::MEDI
    | glyph_mask::MED2
    | glyph_mask::INIT;

#[inline]
const fn action_mask(action: u8) -> u32 {
    match action {
        ACT_ISOL => glyph_mask::ISOL,
        ACT_FINA => glyph_mask::FINA,
        ACT_FIN2 => glyph_mask::FIN2,
        ACT_FIN3 => glyph_mask::FIN3,
        ACT_MEDI => glyph_mask::MEDI,
        ACT_MED2 => glyph_mask::MED2,
        ACT_INIT => glyph_mask::INIT,
        _ => 0,
    }
}

/// Seven-state Arabic/Syriac joining automaton indexed by `[state][raw_joining_col]`.
///
/// Each entry holds `(prev_action, current_action, next_state)` per Unicode §9.2 & §9.3.
const STATE_TABLE: [[(u8, u8, u8); 6]; 7] = [
    // State 0: previous was non-joining (U) or start of run.
    [
        (ACT_NONE, ACT_NONE, 0),
        (ACT_NONE, ACT_ISOL, 2),
        (ACT_NONE, ACT_ISOL, 1),
        (ACT_NONE, ACT_ISOL, 2),
        (ACT_NONE, ACT_ISOL, 1),
        (ACT_NONE, ACT_ISOL, 6),
    ],
    // State 1: previous was R or isolated Alaph (not willing to join forward).
    [
        (ACT_NONE, ACT_NONE, 0),
        (ACT_NONE, ACT_ISOL, 2),
        (ACT_NONE, ACT_ISOL, 1),
        (ACT_NONE, ACT_ISOL, 2),
        (ACT_NONE, ACT_FIN2, 5),
        (ACT_NONE, ACT_ISOL, 6),
    ],
    // State 2: previous was D/L in ISOL form (willing to join forward).
    [
        (ACT_NONE, ACT_NONE, 0),
        (ACT_NONE, ACT_ISOL, 2),
        (ACT_INIT, ACT_FINA, 1),
        (ACT_INIT, ACT_FINA, 3),
        (ACT_INIT, ACT_FINA, 4),
        (ACT_INIT, ACT_FINA, 6),
    ],
    // State 3: previous was D in FINA form (willing to join forward).
    [
        (ACT_NONE, ACT_NONE, 0),
        (ACT_NONE, ACT_ISOL, 2),
        (ACT_MEDI, ACT_FINA, 1),
        (ACT_MEDI, ACT_FINA, 3),
        (ACT_MEDI, ACT_FINA, 4),
        (ACT_MEDI, ACT_FINA, 6),
    ],
    // State 4: previous was FINA Syriac Alaph.
    [
        (ACT_NONE, ACT_NONE, 0),
        (ACT_NONE, ACT_ISOL, 2),
        (ACT_MED2, ACT_ISOL, 1),
        (ACT_MED2, ACT_ISOL, 2),
        (ACT_MED2, ACT_FIN2, 5),
        (ACT_MED2, ACT_ISOL, 6),
    ],
    // State 5: previous was FIN2/FIN3 Syriac Alaph.
    [
        (ACT_NONE, ACT_NONE, 0),
        (ACT_NONE, ACT_ISOL, 2),
        (ACT_ISOL, ACT_ISOL, 1),
        (ACT_ISOL, ACT_ISOL, 2),
        (ACT_ISOL, ACT_FIN2, 5),
        (ACT_ISOL, ACT_ISOL, 6),
    ],
    // State 6: previous was Syriac Dalath/Rish.
    [
        (ACT_NONE, ACT_NONE, 0),
        (ACT_NONE, ACT_ISOL, 2),
        (ACT_NONE, ACT_ISOL, 1),
        (ACT_NONE, ACT_ISOL, 2),
        (ACT_NONE, ACT_FIN3, 5),
        (ACT_NONE, ACT_ISOL, 6),
    ],
];

#[inline]
const fn is_join_causing(cp: u32) -> bool {
    matches!(cp, 0x0640 | 0x07FA | 0x0883..=0x0885 | 0x180A | 0x200D)
}

#[inline]
fn lookup_raw(ch: char) -> RawJoining {
    let cp = ch as u32;
    if cp < MAX_TABLE_CP {
        let u = cp as usize;
        let i1 = STAGE0[u >> 9] as usize;
        let i2 = STAGE1[(i1 << 3) | ((u >> 6) & 7)] as usize;
        let i3 = STAGE2[(i2 << 3) | ((u >> 3) & 7)] as usize;
        let byte = LEAVES[(i3 << 2) | ((u >> 1) & 3)];
        match (byte >> ((u & 1) << 2)) & 0x0F {
            0 => return RawJoining::U,
            1 => return RawJoining::L,
            2 => return RawJoining::R,
            3 => return RawJoining::D,
            4 => return RawJoining::Alaph,
            5 => return RawJoining::DalathRish,
            6 => return RawJoining::T,
            _ => {}
        }
    }
    match rune_unicode::general_category(ch) {
        GeneralCategory::NonspacingMark
        | GeneralCategory::EnclosingMark
        | GeneralCategory::Format => RawJoining::T,
        _ => RawJoining::U,
    }
}

/// Returns the Unicode `Joining_Type` for `ch`, falling back to `General_Category` (`Mn`/`Me`/`Cf`
/// -> `Transparent`, everything else -> `NonJoining`) for unlisted characters.
#[inline]
pub fn joining_type(ch: char) -> JoiningType {
    if is_join_causing(ch as u32) {
        return JoiningType::JoinCausing;
    }
    match lookup_raw(ch) {
        RawJoining::U => JoiningType::NonJoining,
        RawJoining::L => JoiningType::LeftJoining,
        RawJoining::R | RawJoining::Alaph | RawJoining::DalathRish => JoiningType::RightJoining,
        RawJoining::D => JoiningType::DualJoining,
        RawJoining::T => JoiningType::Transparent,
    }
}

/// Computes logical-order `isol`/`fina`/`medi`/`init` (and Syriac `fin2`/`fin3`/`med2` when
/// `syriac` is `true`) bitmasks from [`glyph_mask`] into `out`.
pub fn compute_joining_masks(chars: &[char], syriac: bool, out: &mut [u32]) {
    let n = chars.len().min(out.len());
    out[..n].fill(0);
    run_joining(
        n,
        syriac,
        |i| chars[i],
        |i, bits| {
            out[i] = bits;
        },
    );
}

/// Assigns Arabic/Syriac joining-form masks onto `glyphs` in logical order, taking read-only
/// `pre` and `post` logical-order context characters into account without emitting glyphs.
pub(crate) fn apply_masks_with_context(
    glyphs: &mut [GlyphInfo],
    pre: &[char],
    post: &[char],
    syriac: bool,
) {
    let mut prev: Option<usize> = None;
    let mut state = 0u8;
    for &ch in pre {
        let _ = step_joining(usize::MAX, ch, syriac, &mut prev, &mut state);
    }
    for i in 0..glyphs.len() {
        let ch = glyphs[i].codepoint;
        let Some((prev_idx, prev_mask, cur_mask)) =
            step_joining(i, ch, syriac, &mut prev, &mut state)
        else {
            continue;
        };
        if let Some(p) = prev_idx
            && p < glyphs.len()
            && glyphs[p].codepoint != '\u{200D}'
        {
            glyphs[p].mask = (glyphs[p].mask & !ARABIC_FORM_MASK) | prev_mask;
        }
        if ch != '\u{200D}' {
            glyphs[i].mask = (glyphs[i].mask & !ARABIC_FORM_MASK) | cur_mask;
        }
    }
    for &ch in post {
        let Some((prev_idx, prev_mask, _)) =
            step_joining(usize::MAX, ch, syriac, &mut prev, &mut state)
        else {
            continue;
        };
        if let Some(p) = prev_idx
            && p < glyphs.len()
            && glyphs[p].codepoint != '\u{200D}'
        {
            glyphs[p].mask = (glyphs[p].mask & !ARABIC_FORM_MASK) | prev_mask;
        }
    }
}

fn run_joining(
    len: usize,
    syriac: bool,
    char_at: impl Fn(usize) -> char,
    mut set_mask: impl FnMut(usize, u32),
) {
    let mut prev: Option<usize> = None;
    let mut state = 0u8;
    for i in 0..len {
        let ch = char_at(i);
        let Some((prev_idx, prev_mask, cur_mask)) = step_joining(i, ch, syriac, &mut prev, &mut state)
        else {
            continue;
        };
        if let Some(p) = prev_idx && char_at(p) != '\u{200D}' {
            set_mask(p, prev_mask);
        }
        if ch != '\u{200D}' {
            set_mask(i, cur_mask);
        }
    }
}

#[inline]
fn step_joining(
    index: usize,
    ch: char,
    syriac: bool,
    prev: &mut Option<usize>,
    state: &mut u8,
) -> Option<(Option<usize>, u32, u32)> {
    let raw = lookup_raw(ch);
    if raw == RawJoining::T {
        return None;
    }
    let col = match raw {
        RawJoining::Alaph | RawJoining::DalathRish if !syriac => RawJoining::R as usize,
        other => other as usize,
    };
    let (prev_act, cur_act, next_state) = STATE_TABLE[*state as usize][col];
    let prev_update = if prev_act != ACT_NONE { *prev } else { None };
    *prev = Some(index);
    *state = next_state;
    Some((prev_update, action_mask(prev_act), action_mask(cur_act)))
}

/// Returns `Some((stage, mask))` for a default-enabled Arabic/Syriac `GSUB` feature tag.
pub(crate) fn gsub_feature_stage(tag: Tag, syriac: bool, is_rtl: bool) -> Option<(u8, u32)> {
    match tag {
        tags::STCH => Some((0, 0)),
        tags::CCMP | tags::LOCL => Some((1, 0)),
        tags::RTLA | tags::RTLM if is_rtl => Some((1, 0)),
        tags::ISOL => Some((2, glyph_mask::ISOL)),
        tags::FINA => Some((3, glyph_mask::FINA)),
        tags::FIN2 if syriac => Some((4, glyph_mask::FIN2)),
        tags::FIN3 if syriac => Some((5, glyph_mask::FIN3)),
        tags::MEDI => Some((6, glyph_mask::MEDI)),
        tags::MED2 if syriac => Some((7, glyph_mask::MED2)),
        tags::INIT => Some((8, glyph_mask::INIT)),
        tags::RLIG => Some((9, 0)),
        tags::RCLT | tags::CALT => Some((10, 0)),
        tags::LIGA | tags::CLIG => Some((11, 0)),
        tags::MSET => Some((12, 0)),
        _ => None,
    }
}

/// Returns `Some((stage, mask))` for a default-enabled Arabic/Syriac `GPOS` feature tag.
pub(crate) fn gpos_feature_stage(tag: Tag) -> Option<(u8, u32)> {
    match tag {
        tags::CURS | tags::KERN | tags::MARK | tags::MKMK => Some((0, 0)),
        _ => None,
    }
}

static STAGE0: [u8; 245] = [
      0,  0,  0,  1,  2,  0,  0,  0,  0,  0,  0,  0,  3,  0,  0,  0,  4,  0,  0,  0,  0,  0,  0,  0,
      0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
      0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
      0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  5,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
      0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
      0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  6,  7,  8,  9,  0,  0,  0,  0,  0,  0,  0,
      0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
      0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
      0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
      0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
      0,  0,  0,  0, 10,
];

static STAGE1: [u8; 88] = [
      0,  0,  0,  0,  0,  0,  0,  0,  1,  2,  3,  4,  5,  6,  0,  7,  0,  8,  9, 10,  0,  0,  0,  0,
     11, 12, 13,  0,  0,  0,  0,  0, 14, 15,  0,  0,  0,  0,  0,  0,  0, 16,  0,  0,  0,  0,  0,  0,
      0,  0,  0, 17,  0,  0, 18,  0,  0,  0,  0,  0, 19,  0,  0,  0,  0,  0,  0, 20, 21, 22, 23, 24,
      0,  0, 25, 26,  0,  0,  0,  0,  0,  0,  0,  0, 27, 28,  0,  0,
];

static STAGE2: [u8; 232] = [
      0,  0,  0,  0,  0,  0,  0,  0,  1,  2,  0,  0,  3,  4,  5,  6,  6,  7,  0,  0,  0,  8,  9,  6,
      6, 10, 10, 11,  6,  6,  6,  6, 12, 13, 14, 15,  0, 16,  0, 17,  0, 18, 19, 20,  6, 21,  0,  0,
      0, 22,  6, 23,  6, 24, 25, 11,  0, 26,  6,  6,  6, 27,  0, 28, 29, 30, 31, 32, 33, 34, 10, 10,
     35, 36, 37,  0,  6, 38, 39, 30,  6, 40,  0,  0, 41,  0,  0,  0, 42, 43,  0,  0,  6,  6,  6,  6,
      6,  6,  6,  6,  6,  6,  6, 40, 44,  6,  6,  6,  6, 45,  0,  0,  0, 46,  0,  0,  0, 47,  0,  0,
      0,  0,  0,  0, 48, 37,  0,  0,  6,  6,  6,  6,  6,  6, 49,  0, 50, 51, 52, 53, 54, 55,  0,  0,
     56, 57, 58,  0,  0, 59,  0,  0, 60,  6,  6,  6, 61,  0,  0,  0, 62,  0,  0, 63, 64, 65,  0,  0,
      0,  0,  0,  0,  0,  0, 66,  6, 67,  0, 68,  0,  0,  0, 69,  6, 70,  0,  0,  0,  0,  0, 71, 72,
     73, 74,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0, 15,  0, 15,  0,  0,  0,  0,  0,  0,
      6,  6,  6,  6,  6,  6,  6,  6, 75, 76,  0,  0,  0,  0,  0,  0,
];

static LEAVES: [u8; 308] = [
    119,119,119,119,  0,  0,  0,119,112,  7,119,119,  3, 34, 34, 35, 35, 51, 51, 35, 34, 50, 51, 51,
     51, 51, 51, 51, 50,115,119,119,119,119,119, 51, 39, 34, 32, 34, 34, 34, 34, 34, 34, 51, 51, 51,
     50, 35, 34, 34, 34, 34, 35, 35, 51, 34, 39,119,119,119,  7,119,119,119,119, 34,119, 51,115, 55,
    119,119,119,103,116, 51, 83, 37, 34, 51, 51, 50, 50, 53, 50, 83,119,119, 39, 51, 35, 34, 51, 51,
     51, 35, 50, 51, 35, 35, 50, 51,119, 51, 51, 51, 51,115,119,119,119,115,119,119, 50, 51, 51, 34,
     35, 51, 51, 51, 51, 51, 50, 34,114,119,119,119,  3, 51, 51, 32, 35,114,119,119, 34, 50, 51,  3,
     48, 51, 51, 50,  0,119,119,119, 51, 34,  2, 50, 35, 50, 51, 51,115,119,119,119,119,112,119,119,
    119,119,119, 48,119,115,119,112,  0,  0, 96, 54,115,115,119,119,119,119, 48,119,119,119,119,  7,
    119,119,119,  0, 51,  1,119,119, 51, 51, 35, 32, 32,  2, 16, 34, 34, 50, 51, 19, 51, 51, 35, 51,
     35,  0,114,119,119, 55, 51, 35, 35, 35, 34, 51, 35, 51, 50, 34, 35,119,119,119, 39, 34, 50,  3,
     49, 51, 51, 51, 51, 50,119,119,119, 50,115, 51, 23, 17, 17, 17, 17, 17, 17, 17, 17, 17, 17,113,
     51, 35, 51, 51, 51, 51,  3,119, 55, 51,114,119, 51, 51, 34, 51, 51,119,119,119,  3, 51, 34,  2,
     35, 50, 35, 51, 48, 34,  3,  0, 32, 19,119,119, 51, 51,119,119,119,103,119,119,
];
