//! OpenType Khmer (`khmr`) shaper: split-matra decomposition, syllable segmentation,
//! `Coeng + Ro` and pre-base vowel reordering, and `pref`/`blwf`/`abvf`/`pstf`/`cfar` masks.

use alloc::vec::Vec;

use crate::be::{GlyphId, Tag, tags, try_reserve};
use crate::cmap::Cmap;
use crate::error::FontError;
use crate::ot::complex::{MAX_SYLLABLE_LEN, glyph_mask, merge_cluster_range};
use crate::ot::layout::GlyphInfo;

/// First `GSUB` stage executed after clearing Khmer syllable boundaries (presentation forms).
pub(crate) const CLEAR_STAGE: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum KhmerCat {
    Other = 0,
    C = 1,
    V = 2,
    H = 3,
    Zwnj = 4,
    Zwj = 5,
    Placeholder = 6,
    DottedCircle = 7,
    Ra = 8,
    VAbv = 9,
    VBlw = 10,
    VPre = 11,
    VPst = 12,
    Robatic = 13,
    Xgroup = 14,
    Ygroup = 15,
}

#[inline]
const fn categorize(ch: char) -> KhmerCat {
    match ch as u32 {
        0x1780..=0x1799 | 0x179B..=0x17A2 => KhmerCat::C,
        0x179A => KhmerCat::Ra,
        0x17A3..=0x17B3 => KhmerCat::V,
        0x17D2 => KhmerCat::H,
        0x200C => KhmerCat::Zwnj,
        0x200D => KhmerCat::Zwj,
        0x00A0 | 0x17D9 | 0x17E0..=0x17E9 => KhmerCat::Placeholder,
        0x25CC => KhmerCat::DottedCircle,
        0x17B7..=0x17BA | 0x17BE => KhmerCat::VAbv,
        0x17BB..=0x17BD => KhmerCat::VBlw,
        0x17C1..=0x17C3 => KhmerCat::VPre,
        0x17B6 | 0x17BF..=0x17C0 | 0x17C4..=0x17C5 => KhmerCat::VPst,
        0x17C9..=0x17CA | 0x17CC => KhmerCat::Robatic,
        0x17C6 | 0x17CB | 0x17CD..=0x17D1 => KhmerCat::Xgroup,
        0x17C7..=0x17C8 | 0x17D3 | 0x17DD => KhmerCat::Ygroup,
        _ => KhmerCat::Other,
    }
}

#[inline]
const fn cat_of(g: GlyphInfo) -> KhmerCat {
    match g.indic_cat {
        1 => KhmerCat::C,
        2 => KhmerCat::V,
        3 => KhmerCat::H,
        4 => KhmerCat::Zwnj,
        5 => KhmerCat::Zwj,
        6 => KhmerCat::Placeholder,
        7 => KhmerCat::DottedCircle,
        8 => KhmerCat::Ra,
        9 => KhmerCat::VAbv,
        10 => KhmerCat::VBlw,
        11 => KhmerCat::VPre,
        12 => KhmerCat::VPst,
        13 => KhmerCat::Robatic,
        14 => KhmerCat::Xgroup,
        15 => KhmerCat::Ygroup,
        _ => KhmerCat::Other,
    }
}

#[inline]
const fn is_c(c: KhmerCat) -> bool {
    matches!(c, KhmerCat::C | KhmerCat::Ra | KhmerCat::V)
}

#[inline]
const fn is_joiner(c: KhmerCat) -> bool {
    matches!(c, KhmerCat::Zwj | KhmerCat::Zwnj)
}

#[inline]
const fn is_split_matra(ch: char) -> bool {
    matches!(
        ch,
        '\u{17BE}' | '\u{17BF}' | '\u{17C0}' | '\u{17C4}' | '\u{17C5}'
    )
}

/// Splits Khmer two-part matras (`U+17BE..=U+17C0`, `U+17C4..=U+17C5`) into `U+17C1` + self when
/// both exist in `cmap`, segments syllables, assigns basic-form masks, and reorders `Coeng + Ro`
/// and pre-base vowels (`U+17C1..=U+17C3`) to the start of each syllable.
pub(crate) fn preprocess(
    cmap: &Cmap<'_>,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    max_len: usize,
) -> Result<(), FontError> {
    if glyphs.iter().any(|g| is_split_matra(g.codepoint)) {
        split_matras(cmap, glyphs, scratch, max_len)?;
    }
    let mut syl_id = 1u8;
    let mut i = 0usize;
    let n = glyphs.len();
    while i < n {
        let (end, is_khmer) = scan_syllable(glyphs, i);
        let id = syl_id;
        syl_id = syl_id.wrapping_add(1).max(1);
        for g in &mut glyphs[i..end] {
            g.syllable = id;
            g.indic_cat = categorize(g.codepoint) as u8;
        }
        if is_khmer {
            reorder_consonant_syllable(&mut glyphs[i..end]);
        }
        i = end;
    }
    Ok(())
}

fn split_matras(
    cmap: &Cmap<'_>,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    max_len: usize,
) -> Result<(), FontError> {
    let Some(pre_gid) = cmap.map('\u{17C1}').filter(|&id| id != GlyphId::NOTDEF) else {
        return Ok(());
    };
    let splits = glyphs
        .iter()
        .filter(|g| is_split_matra(g.codepoint) && g.gid != GlyphId::NOTDEF)
        .count();
    let out_len = glyphs
        .len()
        .checked_add(splits)
        .ok_or(FontError::ExpansionLimitExceeded)?;
    if out_len > max_len {
        return Err(FontError::ExpansionLimitExceeded);
    }
    if splits == 0 {
        return Ok(());
    }
    scratch.clear();
    try_reserve(scratch, out_len)?;
    for &g in glyphs.iter() {
        if is_split_matra(g.codepoint) && g.gid != GlyphId::NOTDEF {
            scratch.push(GlyphInfo {
                gid: pre_gid,
                codepoint: '\u{17C1}',
                ..g
            });
        }
        scratch.push(g);
    }
    core::mem::swap(glyphs, scratch);
    scratch.clear();
    Ok(())
}

fn consume_cn(glyphs: &[GlyphInfo], mut i: usize, limit: usize) -> usize {
    if i >= limit || !is_c(categorize(glyphs[i].codepoint)) {
        return i;
    }
    i += 1;
    if i < limit && categorize(glyphs[i].codepoint) == KhmerCat::Robatic {
        i += 1;
    } else if i + 1 < limit
        && is_joiner(categorize(glyphs[i].codepoint))
        && categorize(glyphs[i + 1].codepoint) == KhmerCat::Robatic
    {
        i += 2;
    }
    i
}

fn consume_xgroup(glyphs: &[GlyphInfo], mut i: usize, limit: usize) -> usize {
    loop {
        let mut j = i;
        while j < limit && is_joiner(categorize(glyphs[j].codepoint)) {
            j += 1;
        }
        if j < limit && categorize(glyphs[j].codepoint) == KhmerCat::Xgroup {
            i = j + 1;
        } else {
            return i;
        }
    }
}

fn consume_broken_cluster(glyphs: &[GlyphInfo], mut i: usize, limit: usize) -> usize {
    if i < limit && categorize(glyphs[i].codepoint) == KhmerCat::Robatic {
        i += 1;
    }
    while i + 1 < limit
        && categorize(glyphs[i].codepoint) == KhmerCat::H
        && is_c(categorize(glyphs[i + 1].codepoint))
    {
        i = consume_cn(glyphs, i + 1, limit);
    }
    if i < limit && categorize(glyphs[i].codepoint) == KhmerCat::H {
        return i + 1;
    }
    // syllable_tail = xgroup matra_group xgroup (H c)? ygroup
    i = consume_xgroup(glyphs, i, limit);
    if i < limit && categorize(glyphs[i].codepoint) == KhmerCat::VPre {
        i += 1;
    }
    i = consume_xgroup(glyphs, i, limit);
    if i < limit && categorize(glyphs[i].codepoint) == KhmerCat::VBlw {
        i += 1;
    }
    i = consume_xgroup(glyphs, i, limit);
    if i < limit && categorize(glyphs[i].codepoint) == KhmerCat::VAbv {
        i += 1;
    } else if i + 1 < limit
        && is_joiner(categorize(glyphs[i].codepoint))
        && categorize(glyphs[i + 1].codepoint) == KhmerCat::VAbv
    {
        i += 2;
    }
    i = consume_xgroup(glyphs, i, limit);
    if i < limit && categorize(glyphs[i].codepoint) == KhmerCat::VPst {
        i += 1;
    }
    i = consume_xgroup(glyphs, i, limit);
    if i + 1 < limit
        && categorize(glyphs[i].codepoint) == KhmerCat::H
        && is_c(categorize(glyphs[i + 1].codepoint))
    {
        i += 2;
    }
    while i < limit && categorize(glyphs[i].codepoint) == KhmerCat::Ygroup {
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
    if is_c(first) || matches!(first, KhmerCat::Placeholder | KhmerCat::DottedCircle) {
        let after_base = if is_c(first) {
            consume_cn(glyphs, start, limit)
        } else {
            start + 1
        };
        let end = consume_broken_cluster(glyphs, after_base, limit);
        return (end.max(start + 1), true);
    }
    let end = consume_broken_cluster(glyphs, start, limit);
    if end > start {
        (end, true)
    } else {
        (start + 1, false)
    }
}

fn reorder_consonant_syllable(syl: &mut [GlyphInfo]) {
    let len = syl.len();
    if len <= 1 {
        return;
    }
    let post_mask = glyph_mask::BLWF | glyph_mask::ABVF | glyph_mask::PSTF;
    for g in &mut syl[1..] {
        g.mask |= post_mask;
    }
    let mut num_coengs = 0u8;
    for i in 1..len {
        let cat = cat_of(syl[i]);
        if cat == KhmerCat::H && num_coengs < 2 && i + 1 < len {
            num_coengs += 1;
            if cat_of(syl[i + 1]) == KhmerCat::Ra {
                syl[i].mask |= glyph_mask::PREF;
                syl[i + 1].mask |= glyph_mask::PREF;
                merge_cluster_range(syl, 0, i + 2);
                syl[..i + 2].rotate_right(2);
                // Mark subsequent glyphs with `cfar` so subscript ordering stays distinguishable
                // (e.g. U+1784 U+17D2 U+179A U+17D2 U+1782 vs U+1784 U+17D2 U+1782 U+17D2 U+179A).
                for g in &mut syl[i + 2..] {
                    g.mask |= glyph_mask::CFAR;
                }
                num_coengs = 2;
            }
        } else if cat == KhmerCat::VPre {
            merge_cluster_range(syl, 0, i + 1);
            syl[..=i].rotate_right(1);
        }
    }
}

/// Returns `Some((stage, mask))` for a default-enabled Khmer `GSUB` feature tag.
///
/// Basic features run together in stage `0` (per-syllable, matching HarfBuzz issue #974); `liga`
/// is left off by default per the Khmer spec unless explicitly enabled by the caller.
pub(crate) fn gsub_feature_stage(tag: Tag) -> Option<(u8, u32)> {
    match tag {
        tags::LOCL | tags::CCMP => Some((0, 0)),
        tags::PREF => Some((0, glyph_mask::PREF)),
        tags::BLWF => Some((0, glyph_mask::BLWF)),
        tags::ABVF => Some((0, glyph_mask::ABVF)),
        tags::PSTF => Some((0, glyph_mask::PSTF)),
        tags::CFAR => Some((0, glyph_mask::CFAR)),
        tags::PRES
        | tags::ABVS
        | tags::BLWS
        | tags::PSTS
        | tags::RLIG
        | tags::RCLT
        | tags::CALT
        | tags::CLIG => Some((CLEAR_STAGE, 0)),
        _ => None,
    }
}

/// Returns `Some((stage, mask))` for a default-enabled Khmer `GPOS` feature tag.
pub(crate) fn gpos_feature_stage(tag: Tag) -> Option<(u8, u32)> {
    match tag {
        tags::DIST | tags::ABVM | tags::BLWM | tags::KERN | tags::MARK | tags::MKMK => Some((0, 0)),
        _ => None,
    }
}
