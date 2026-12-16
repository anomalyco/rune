//! OpenType Myanmar (`mym2` / legacy `mymr`) shaper: syllable segmentation, `kinzi` / medial `RA`
//! / pre-base `E` vowel reordering, canonical `asat` / dot-below ordering, and staged
//! per-syllable `rphf`/`pref`/`blwf`/`pstf` feature application (matching HarfBuzz).

use alloc::vec::Vec;

use crate::be::{Tag, tags};
use crate::error::FontError;
use crate::ot::complex::{MAX_SYLLABLE_LEN, merge_clusters, sort_marks_by_class};
use crate::ot::layout::GlyphInfo;

/// First `GSUB` stage executed after `mym2` reordering (`rphf`/`pref`/`blwf`/`pstf`).
pub(crate) const REORDER_STAGE: u8 = 1;
/// First `GSUB` stage executed after clearing `mym2` syllable boundaries (`pres`/`abvs`/`blws`/`psts`).
pub(crate) const CLEAR_STAGE: u8 = 5;

const CAT_NON_MYANMAR: u8 = 0x80;

const POS_PRE_M: u8 = 2;
const POS_PRE_C: u8 = 3;
const POS_BASE_C: u8 = 4;
const POS_AFTER_MAIN: u8 = 5;
const POS_BEFORE_SUB: u8 = 7;
const POS_BELOW_C: u8 = 8;
const POS_AFTER_SUB: u8 = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum MyanmarCat {
    Other = 0,
    C = 1,
    Iv = 2,
    Db = 3,
    H = 4,
    Zwnj = 5,
    Zwj = 6,
    Sm = 7,
    A = 8,
    Gb = 9,
    DottedCircle = 10,
    Ra = 11,
    VAbv = 12,
    VBlw = 13,
    VPre = 14,
    VPst = 15,
    As = 16,
    Mh = 17,
    Mr = 18,
    Mw = 19,
    My = 20,
    Ml = 21,
    Pt = 22,
    Vs = 23,
}

#[inline]
const fn categorize(ch: char) -> MyanmarCat {
    match ch as u32 {
        0x1004 | 0x101B | 0x105A => MyanmarCat::Ra,
        0x1000..=0x1003
        | 0x1005..=0x101A
        | 0x101C..=0x1020
        | 0x103F
        | 0x104E
        | 0x1050..=0x1051
        | 0x105B..=0x105D
        | 0x1061
        | 0x1065..=0x1066
        | 0x106E..=0x1070
        | 0x1075..=0x1081
        | 0x108E
        | 0xA9E0..=0xA9E4
        | 0xA9E7..=0xA9EF
        | 0xA9FA..=0xA9FE
        | 0xAA60..=0xAA6F
        | 0xAA71..=0xAA73
        | 0xAA7A
        | 0xAA7E..=0xAA7F => MyanmarCat::C,
        0x1021..=0x102A | 0x1052..=0x1055 => MyanmarCat::Iv,
        0x102B..=0x102C | 0x1056..=0x1057 | 0x1062 | 0x1067..=0x1068 | 0x1083 => MyanmarCat::VPst,
        0x102D..=0x102E | 0x1033..=0x1035 | 0x1071..=0x1074 | 0x1085..=0x1086 | 0x109D | 0xA9E5 => {
            MyanmarCat::VAbv
        }
        0x102F..=0x1030 | 0x1058..=0x1059 => MyanmarCat::VBlw,
        0x1031 | 0x1084 => MyanmarCat::VPre,
        0x1032 | 0x1036 => MyanmarCat::A,
        0x1037 | 0xAA7C..=0xAA7D => MyanmarCat::Db,
        0x1038 | 0x1087..=0x108D | 0x108F | 0x109A..=0x109C => MyanmarCat::Sm,
        0x1039 => MyanmarCat::H,
        0x103A => MyanmarCat::As,
        0x103B | 0x105E..=0x105F => MyanmarCat::My,
        0x103C => MyanmarCat::Mr,
        0x103D | 0x1082 => MyanmarCat::Mw,
        0x103E => MyanmarCat::Mh,
        0x1060 => MyanmarCat::Ml,
        0x1063..=0x1064 | 0x1069..=0x106D | 0xAA7B => MyanmarCat::Pt,
        0x00A0
        | 0x1040..=0x104B
        | 0x1090..=0x1099
        | 0xA9F0..=0xA9F9
        | 0xAA74..=0xAA76
        | 0x116D0..=0x116E3 => MyanmarCat::Gb,
        0x200C => MyanmarCat::Zwnj,
        0x200D => MyanmarCat::Zwj,
        0x25CC => MyanmarCat::DottedCircle,
        0xFE00..=0xFE0F => MyanmarCat::Vs,
        _ => MyanmarCat::Other,
    }
}

#[inline]
const fn cat_of(g: GlyphInfo) -> MyanmarCat {
    match g.indic_cat & 0x7F {
        1 => MyanmarCat::C,
        2 => MyanmarCat::Iv,
        3 => MyanmarCat::Db,
        4 => MyanmarCat::H,
        5 => MyanmarCat::Zwnj,
        6 => MyanmarCat::Zwj,
        7 => MyanmarCat::Sm,
        8 => MyanmarCat::A,
        9 => MyanmarCat::Gb,
        10 => MyanmarCat::DottedCircle,
        11 => MyanmarCat::Ra,
        12 => MyanmarCat::VAbv,
        13 => MyanmarCat::VBlw,
        14 => MyanmarCat::VPre,
        15 => MyanmarCat::VPst,
        16 => MyanmarCat::As,
        17 => MyanmarCat::Mh,
        18 => MyanmarCat::Mr,
        19 => MyanmarCat::Mw,
        20 => MyanmarCat::My,
        21 => MyanmarCat::Ml,
        22 => MyanmarCat::Pt,
        23 => MyanmarCat::Vs,
        _ => MyanmarCat::Other,
    }
}

#[inline]
const fn is_cons(c: MyanmarCat) -> bool {
    matches!(c, MyanmarCat::C | MyanmarCat::Ra)
}

#[inline]
const fn is_cons_or_iv(c: MyanmarCat) -> bool {
    is_cons(c) || matches!(c, MyanmarCat::Iv)
}

#[inline]
const fn is_base(c: MyanmarCat) -> bool {
    matches!(
        c,
        MyanmarCat::C | MyanmarCat::Ra | MyanmarCat::Iv | MyanmarCat::Gb | MyanmarCat::DottedCircle
    )
}

#[inline]
const fn is_joiner(c: MyanmarCat) -> bool {
    matches!(c, MyanmarCat::Zwj | MyanmarCat::Zwnj)
}

#[inline]
fn at_cat(glyphs: &[GlyphInfo], i: usize, limit: usize) -> MyanmarCat {
    if i < limit {
        categorize(glyphs[i].codepoint)
    } else {
        MyanmarCat::Other
    }
}

fn has_kinzi_at(glyphs: &[GlyphInfo], i: usize, limit: usize) -> bool {
    i + 2 < limit
        && categorize(glyphs[i].codepoint) == MyanmarCat::Ra
        && categorize(glyphs[i + 1].codepoint) == MyanmarCat::As
        && categorize(glyphs[i + 2].codepoint) == MyanmarCat::H
}

fn consume_medial_group(glyphs: &[GlyphInfo], mut i: usize, limit: usize) -> usize {
    if at_cat(glyphs, i, limit) == MyanmarCat::My {
        i += 1;
    }
    if at_cat(glyphs, i, limit) == MyanmarCat::As {
        i += 1;
    }
    if at_cat(glyphs, i, limit) == MyanmarCat::Mr {
        i += 1;
    }
    let before_tail = i;
    match at_cat(glyphs, i, limit) {
        MyanmarCat::Mw => {
            i += 1;
            if at_cat(glyphs, i, limit) == MyanmarCat::Mh {
                i += 1;
            }
            if at_cat(glyphs, i, limit) == MyanmarCat::Ml {
                i += 1;
            }
        }
        MyanmarCat::Mh => {
            i += 1;
            if at_cat(glyphs, i, limit) == MyanmarCat::Ml {
                i += 1;
            }
        }
        MyanmarCat::Ml => {
            i += 1;
        }
        _ => {}
    }
    if i > before_tail && at_cat(glyphs, i, limit) == MyanmarCat::As {
        i += 1;
    }
    i
}

fn consume_syllable_tail(glyphs: &[GlyphInfo], mut i: usize, limit: usize) -> usize {
    while i + 1 < limit
        && categorize(glyphs[i].codepoint) == MyanmarCat::H
        && is_cons_or_iv(categorize(glyphs[i + 1].codepoint))
    {
        i += 2;
        if at_cat(glyphs, i, limit) == MyanmarCat::Vs {
            i += 1;
        }
    }
    if at_cat(glyphs, i, limit) == MyanmarCat::H {
        return i + 1;
    }
    while at_cat(glyphs, i, limit) == MyanmarCat::As {
        i += 1;
    }
    i = consume_medial_group(glyphs, i, limit);
    // main_vowel_group = (VPre VS?)* VAbv* VBlw* A* (DB As?)?
    while at_cat(glyphs, i, limit) == MyanmarCat::VPre {
        i += 1;
        if at_cat(glyphs, i, limit) == MyanmarCat::Vs {
            i += 1;
        }
    }
    while at_cat(glyphs, i, limit) == MyanmarCat::VAbv {
        i += 1;
    }
    while at_cat(glyphs, i, limit) == MyanmarCat::VBlw {
        i += 1;
    }
    while at_cat(glyphs, i, limit) == MyanmarCat::A {
        i += 1;
    }
    if at_cat(glyphs, i, limit) == MyanmarCat::Db {
        i += 1;
        if at_cat(glyphs, i, limit) == MyanmarCat::As {
            i += 1;
        }
    }
    // post_vowel_group* = (VPst MH? ML? As* VAbv* A* (DB As?)?)*
    while at_cat(glyphs, i, limit) == MyanmarCat::VPst {
        i += 1;
        if at_cat(glyphs, i, limit) == MyanmarCat::Mh {
            i += 1;
        }
        if at_cat(glyphs, i, limit) == MyanmarCat::Ml {
            i += 1;
        }
        while at_cat(glyphs, i, limit) == MyanmarCat::As {
            i += 1;
        }
        while at_cat(glyphs, i, limit) == MyanmarCat::VAbv {
            i += 1;
        }
        while at_cat(glyphs, i, limit) == MyanmarCat::A {
            i += 1;
        }
        if at_cat(glyphs, i, limit) == MyanmarCat::Db {
            i += 1;
            if at_cat(glyphs, i, limit) == MyanmarCat::As {
                i += 1;
            }
        }
    }
    // tone_group* = (Sm | PT A* DB? As?)*
    loop {
        match at_cat(glyphs, i, limit) {
            MyanmarCat::Sm => i += 1,
            MyanmarCat::Pt => {
                i += 1;
                while at_cat(glyphs, i, limit) == MyanmarCat::A {
                    i += 1;
                }
                if at_cat(glyphs, i, limit) == MyanmarCat::Db {
                    i += 1;
                }
                if at_cat(glyphs, i, limit) == MyanmarCat::As {
                    i += 1;
                }
            }
            _ => break,
        }
    }
    if is_joiner(at_cat(glyphs, i, limit)) {
        i += 1;
    }
    i
}

fn scan_syllable(glyphs: &[GlyphInfo], start: usize) -> (usize, bool) {
    let limit = glyphs.len().min(start.saturating_add(MAX_SYLLABLE_LEN));
    if start >= limit {
        return (limit, false);
    }
    let first = categorize(glyphs[start].codepoint);
    if is_joiner(first) {
        return (start + 1, false);
    }
    if has_kinzi_at(glyphs, start, limit) && is_base(at_cat(glyphs, start + 3, limit)) {
        let mut i = start + 4;
        if at_cat(glyphs, i, limit) == MyanmarCat::Vs {
            i += 1;
        }
        return (consume_syllable_tail(glyphs, i, limit), true);
    }
    if is_base(first) {
        let mut i = start + 1;
        if at_cat(glyphs, i, limit) == MyanmarCat::Vs {
            i += 1;
        }
        return (consume_syllable_tail(glyphs, i, limit), true);
    }
    // broken_cluster = k? VS? syllable_tail
    let mut i = start;
    if has_kinzi_at(glyphs, i, limit) {
        i += 3;
    }
    if at_cat(glyphs, i, limit) == MyanmarCat::Vs {
        i += 1;
    }
    let end = consume_syllable_tail(glyphs, i, limit);
    if end > start {
        (end, true)
    } else {
        (start + 1, false)
    }
}

/// Applies canonical combining-class sorting (ordering `U+1037` dot below before `U+103A` asat)
/// and tags each `mym2` glyph with its syllable ID and category before `locl`/`ccmp`.
pub(crate) fn preprocess(
    glyphs: &mut [GlyphInfo],
    scratch: &mut Vec<GlyphInfo>,
) -> Result<(), FontError> {
    sort_marks_by_class(glyphs, scratch, rune_unicode::canonical_combining_class)?;
    let mut syl_id = 1u8;
    let mut i = 0usize;
    let n = glyphs.len();
    while i < n {
        let (end, is_myanmar) = scan_syllable(glyphs, i);
        let id = syl_id;
        syl_id = syl_id.wrapping_add(1).max(1);
        for g in &mut glyphs[i..end] {
            g.syllable = id;
            let raw = categorize(g.codepoint) as u8;
            g.indic_cat = if is_myanmar {
                raw
            } else {
                raw | CAT_NON_MYANMAR
            };
            g.indic_pos = POS_BASE_C;
        }
        i = end;
    }
    Ok(())
}

/// Reorders each `mym2` syllable (`VPre`, medial
/// `RA`, `kinzi` after base, anusvara before below-base vowels) after `locl`/`ccmp`.
pub(crate) fn reorder(glyphs: &mut [GlyphInfo]) {
    let n = glyphs.len();
    let mut start = 0usize;
    while start < n {
        let id = glyphs[start].syllable;
        let mut end = start + 1;
        while end < n && glyphs[end].syllable == id {
            end += 1;
        }
        if (glyphs[start].indic_cat & CAT_NON_MYANMAR) == 0 {
            reorder_consonant_syllable(&mut glyphs[start..end]);
        }
        start = end;
    }
}

fn reorder_consonant_syllable(syl: &mut [GlyphInfo]) {
    let len = syl.len();
    if len == 0 {
        return;
    }
    let has_reph = len >= 3
        && cat_of(syl[0]) == MyanmarCat::Ra
        && cat_of(syl[1]) == MyanmarCat::As
        && cat_of(syl[2]) == MyanmarCat::H;
    let limit = if has_reph { 3 } else { 0 };
    let mut base = 0usize;
    for i in limit..len {
        if is_base(cat_of(syl[i])) {
            base = i;
            break;
        }
    }

    let mut i = 0usize;
    while i < limit {
        syl[i].indic_pos = POS_AFTER_MAIN;
        i += 1;
    }
    while i < base {
        syl[i].indic_pos = POS_PRE_C;
        i += 1;
    }
    if i < len {
        syl[i].indic_pos = POS_BASE_C;
        i += 1;
    }
    let mut pos = POS_AFTER_MAIN;
    for k in i..len {
        let cat = cat_of(syl[k]);
        if cat == MyanmarCat::Mr {
            syl[k].indic_pos = POS_PRE_C;
        } else if cat == MyanmarCat::VPre {
            syl[k].indic_pos = POS_PRE_M;
        } else if cat == MyanmarCat::Vs {
            if k > 0 {
                syl[k].indic_pos = syl[k - 1].indic_pos;
            }
        } else if pos == POS_AFTER_MAIN && cat == MyanmarCat::VBlw {
            pos = POS_BELOW_C;
            syl[k].indic_pos = pos;
        } else if pos == POS_BELOW_C && cat == MyanmarCat::A {
            syl[k].indic_pos = POS_BEFORE_SUB;
        } else if pos == POS_BELOW_C && cat != MyanmarCat::VBlw {
            pos = POS_AFTER_SUB;
            syl[k].indic_pos = pos;
        } else {
            syl[k].indic_pos = pos;
        }
    }

    let mut moved = false;
    for a in 1..len {
        let key = syl[a];
        let mut b = a;
        while b > 0 && syl[b - 1].indic_pos > key.indic_pos {
            syl[b] = syl[b - 1];
            b -= 1;
            moved = true;
        }
        syl[b] = key;
    }

    // Flip multi-left-matra sequences (matching HarfBuzz issue #3863), preserving attached VS order.
    let mut first_left = len;
    let mut last_left = len;
    for (idx, g) in syl.iter().enumerate() {
        if g.indic_pos == POS_PRE_M {
            if first_left == len {
                first_left = idx;
            }
            last_left = idx;
        }
    }
    if first_left < last_left {
        syl[first_left..=last_left].reverse();
        let mut seg = first_left;
        for j in first_left..=last_left {
            if cat_of(syl[j]) == MyanmarCat::VPre {
                syl[seg..=j].reverse();
                seg = j + 1;
            }
        }
        moved = true;
    }
    if moved {
        merge_clusters(syl);
    }
}

/// Returns `Some((stage, mask))` for a default-enabled Myanmar `GSUB` feature tag.
///
/// Legacy `mymr` (`is_v2 = false`) follows HarfBuzz by disabling `mym2` syllable reordering and
/// using the standard default OpenType feature set.
pub(crate) fn gsub_feature_stage(tag: Tag, is_v2: bool) -> Option<(u8, u32)> {
    if !is_v2 {
        return match tag {
            tags::CCMP | tags::LOCL => Some((0, 0)),
            tags::RLIG | tags::RCLT | tags::CALT | tags::LIGA | tags::CLIG => Some((1, 0)),
            _ => None,
        };
    }
    match tag {
        tags::LOCL | tags::CCMP => Some((0, 0)),
        tags::RPHF => Some((REORDER_STAGE, 0)),
        tags::PREF => Some((REORDER_STAGE + 1, 0)),
        tags::BLWF => Some((REORDER_STAGE + 2, 0)),
        tags::PSTF => Some((REORDER_STAGE + 3, 0)),
        tags::PRES | tags::ABVS | tags::BLWS | tags::PSTS => Some((CLEAR_STAGE, 0)),
        tags::RLIG | tags::RCLT | tags::CALT | tags::LIGA | tags::CLIG => {
            Some((CLEAR_STAGE + 1, 0))
        }
        _ => None,
    }
}

/// Returns `Some((stage, mask))` for a default-enabled Myanmar `GPOS` feature tag.
pub(crate) fn gpos_feature_stage(tag: Tag, is_v2: bool) -> Option<(u8, u32)> {
    match tag {
        tags::DIST | tags::ABVM | tags::BLWM if is_v2 => Some((0, 0)),
        tags::KERN | tags::MARK | tags::MKMK => Some((0, 0)),
        _ => None,
    }
}
