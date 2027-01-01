//! Compact OpenType Indic syllable categorization, reordering, and per-glyph feature masks.
//!
//! Covers Devanagari, Bengali, Gurmukhi, Gujarati, Oriya, Tamil, Telugu, Kannada, Malayalam,
//! and Sinhala (both v1 and v2 OpenType script tags). Syllables are strictly bounded to
//! [`MAX_SYLLABLE_LEN`] glyphs so malformed inputs always complete in bounded time with zero panics.

use alloc::vec::Vec;

use crate::be::{Tag, tags, try_reserve};
use crate::cmap::Cmap;
use crate::error::FontError;
use crate::ot::complex::{INSERTION_SORT_LIMIT, glyph_mask, merge_cluster_range, sort_by_indic_pos};
use crate::ot::layout::GlyphInfo;
use rune_unicode::Decomposed;

/// Hard upper bound on a single Indic syllable slice (prevents pathological O(n²) work).
pub const MAX_SYLLABLE_LEN: usize = 256;

/// First `GSUB` stage executed *after* Indic final reordering (presentation forms).
pub(crate) const FINAL_STAGE: u8 = 12;

/// Supported Indic/South-Asian scripts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum IndicScript {
    Devanagari, Bengali, Gurmukhi, Gujarati, Oriya,
    Tamil, Telugu, Kannada, Malayalam, Sinhala,
}

/// Coarse Indic shaping category used for syllable segmentation and reordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum IndicCategory {
    Other = 0, Consonant = 1, Ra = 2, Vowel = 3, Nukta = 4, Halant = 5,
    MatraPre = 6, MatraPost = 7, MatraAbove = 8, MatraBelow = 9,
    SyllableModifier = 10, Zwj = 11, Zwnj = 12, DottedCircle = 13,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RephPos { None, AfterMain, AfterSub, AfterPost }

#[derive(Clone, Copy, PartialEq, Eq)]
enum BasePos { Last, First }

#[derive(Clone, Copy)]
struct ScriptConfig {
    block_base: u32,
    virama: u32,
    ra: u32,
    reph_pos: RephPos,
    base_pos: BasePos,
}

const POS_REPH: u8 = 1;
const POS_PRE_M: u8 = 2;
pub(crate) const POS_PRE_C: u8 = 3;
pub(crate) const POS_BASE_C: u8 = 4;
const POS_AFTER_MAIN: u8 = 5;
const POS_BELOW_C: u8 = 6;
const POS_AFTER_SUB: u8 = 7;
const POS_ABOVE_C: u8 = 8;
const POS_POST_C: u8 = 9;
const POS_AFTER_POST: u8 = 10;
const POS_SMVD: u8 = 11;

const fn cfg_of(s: IndicScript) -> ScriptConfig {
    use BasePos::{First, Last};
    use RephPos::{AfterMain, AfterPost, AfterSub, None};
    let (block_base, virama, ra, reph_pos, base_pos) = match s {
        IndicScript::Devanagari => (0x0900, 0x094D, 0x0930, AfterPost, Last),
        IndicScript::Bengali => (0x0980, 0x09CD, 0x09B0, AfterSub, Last),
        IndicScript::Gurmukhi => (0x0A00, 0x0A4D, 0x0A30, None, Last),
        IndicScript::Gujarati => (0x0A80, 0x0ACD, 0x0AB0, AfterPost, Last),
        IndicScript::Oriya => (0x0B00, 0x0B4D, 0x0B30, AfterMain, Last),
        IndicScript::Tamil => (0x0B80, 0x0BCD, 0x0BB0, AfterPost, Last),
        IndicScript::Telugu => (0x0C00, 0x0C4D, 0x0C30, AfterPost, Last),
        IndicScript::Kannada => (0x0C80, 0x0CCD, 0x0CB0, AfterPost, Last),
        IndicScript::Malayalam => (0x0D00, 0x0D4D, 0x0D30, AfterMain, Last),
        IndicScript::Sinhala => (0x0D80, 0x0DCA, 0x0DBB, AfterMain, First),
    };
    ScriptConfig { block_base, virama, ra, reph_pos, base_pos }
}

/// Classifies `ch` for Indic syllable shaping under `script`.
pub const fn categorize(ch: char, script: IndicScript) -> IndicCategory {
    let cp = ch as u32;
    match cp {
        0x200C => return IndicCategory::Zwnj,
        0x200D => return IndicCategory::Zwj,
        0x25CC => return IndicCategory::DottedCircle,
        _ => {}
    }
    let cfg = cfg_of(script);
    if cp == cfg.virama {
        return IndicCategory::Halant;
    }
    if cp == cfg.ra || (matches!(script, IndicScript::Bengali) && cp == 0x09F0) {
        return IndicCategory::Ra;
    }
    if cp < cfg.block_base || cp >= cfg.block_base + 0x80 {
        return IndicCategory::Other;
    }
    let off = (cp - cfg.block_base) as u8;
    if matches!(script, IndicScript::Sinhala) {
        return match off {
            0x02..=0x03 => IndicCategory::SyllableModifier,
            0x05..=0x16 => IndicCategory::Vowel,
            0x1A..=0x46 => IndicCategory::Consonant,
            0x59..=0x5B => IndicCategory::MatraPre,
            0x52..=0x53 => IndicCategory::MatraAbove,
            0x54 | 0x56 => IndicCategory::MatraBelow,
            0x4F..=0x51 | 0x58 | 0x5C..=0x5F | 0x72..=0x73 => IndicCategory::MatraPost,
            _ => IndicCategory::Other,
        };
    }
    match off {
        0x00..=0x03 | 0x51..=0x54 | 0x70..=0x71 => IndicCategory::SyllableModifier,
        0x04..=0x14 | 0x60..=0x61 | 0x72..=0x77 => IndicCategory::Vowel,
        0x15..=0x39 | 0x58..=0x5F | 0x78..=0x7F => IndicCategory::Consonant,
        0x3C => IndicCategory::Nukta,
        0x3A | 0x3E..=0x4C | 0x4E..=0x4F | 0x55..=0x57 | 0x62..=0x63 => match (script, off) {
            (IndicScript::Devanagari, 0x3F | 0x4E)
            | (IndicScript::Bengali, 0x3F | 0x47 | 0x48)
            | (IndicScript::Gurmukhi | IndicScript::Gujarati, 0x3F)
            | (IndicScript::Oriya, 0x47)
            | (IndicScript::Tamil | IndicScript::Malayalam, 0x46..=0x48) => IndicCategory::MatraPre,
            (_, 0x41..=0x44 | 0x62..=0x63) => IndicCategory::MatraBelow,
            (_, 0x3A | 0x45..=0x48 | 0x55..=0x56) => IndicCategory::MatraAbove,
            _ => IndicCategory::MatraPost,
        },
        _ => IndicCategory::Other,
    }
}

#[inline]
const fn is_cons(c: IndicCategory) -> bool {
    matches!(c, IndicCategory::Consonant | IndicCategory::Ra)
}

#[inline]
const fn is_base_cons(c: IndicCategory) -> bool {
    is_cons(c) || matches!(c, IndicCategory::Vowel | IndicCategory::DottedCircle)
}

#[inline]
const fn is_matra(c: IndicCategory) -> bool {
    matches!(c, IndicCategory::MatraPre | IndicCategory::MatraPost | IndicCategory::MatraAbove | IndicCategory::MatraBelow)
}

#[inline]
const fn is_joiner(c: IndicCategory) -> bool {
    matches!(c, IndicCategory::Zwj | IndicCategory::Zwnj)
}

#[inline]
const fn cat_of(g: GlyphInfo) -> IndicCategory {
    match g.indic_cat {
        1 => IndicCategory::Consonant, 2 => IndicCategory::Ra, 3 => IndicCategory::Vowel,
        4 => IndicCategory::Nukta, 5 => IndicCategory::Halant, 6 => IndicCategory::MatraPre,
        7 => IndicCategory::MatraPost, 8 => IndicCategory::MatraAbove, 9 => IndicCategory::MatraBelow,
        10 => IndicCategory::SyllableModifier, 11 => IndicCategory::Zwj, 12 => IndicCategory::Zwnj,
        13 => IndicCategory::DottedCircle, _ => IndicCategory::Other,
    }
}

/// Decomposes canonical two-part matras when both halves exist in `cmap`, segments Indic
/// syllables, and seeds initial `indic_cat` / `indic_pos` slots ahead of stage-0 `locl`/`ccmp`.
pub(crate) fn preprocess(
    cmap: &Cmap<'_>,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    script: IndicScript,
    max_len: usize,
) -> Result<(), FontError> {
    split_two_part_matras(cmap, glyphs, scratch, script, max_len)?;
    let mut syl_id = 1u8;
    let mut i = 0usize;
    let n = glyphs.len();
    while i < n {
        let end = scan_syllable(glyphs, i, script);
        let id = syl_id;
        syl_id = syl_id.wrapping_add(1).max(1);
        for g in &mut glyphs[i..end] {
            g.syllable = id;
            if g.indic_cat == 0 {
                g.indic_cat = categorize(g.codepoint, script) as u8;
            }
            g.indic_pos = POS_BASE_C;
        }
        i = end;
    }
    Ok(())
}

/// Assigns per-glyph feature masks and performs initial canonical Indic reordering for every
/// syllable in `glyphs` (invoked after stage-0 `rvrn`/`locl`/`ccmp`, matching HarfBuzz).
pub(crate) fn initial_reorder(
    glyphs: &mut [GlyphInfo],
    scratch: &mut Vec<GlyphInfo>,
    script: IndicScript,
    is_v2: bool,
    has_rphf: bool,
) -> Result<(), FontError> {
    let n = glyphs.len();
    let mut start = 0usize;
    while start < n {
        let id = glyphs[start].syllable;
        let mut end = start + 1;
        while end < n && glyphs[end].syllable == id {
            end += 1;
        }
        initial_reorder_syllable(&mut glyphs[start..end], scratch, script, is_v2, has_rphf)?;
        start = end;
    }
    Ok(())
}

#[inline]
const fn effective_cat(g: GlyphInfo, script: IndicScript) -> IndicCategory {
    if g.indic_cat != 0 { cat_of(g) } else { categorize(g.codepoint, script) }
}

fn split_two_part_matras(
    cmap: &Cmap<'_>,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    script: IndicScript,
    max_len: usize,
) -> Result<(), FontError> {
    if !glyphs.iter().any(|g| is_matra(categorize(g.codepoint, script))) {
        return Ok(());
    }
    scratch.clear();
    for &g in glyphs.iter() {
        if is_matra(categorize(g.codepoint, script)) {
            if let Decomposed::Expansion(a, b) = rune_unicode::decompose_canonical_one(g.codepoint) {
                // Keep split-matra trailing al-lakuna/virama (e.g. Sinhala U+0DDA -> U+0DD9 + U+0DCA,
                // U+0DDD -> U+0DD9 + U+0DCF + U+0DCA) inside the syllable as a post-base matra.
                let b_cat = if categorize(b, script) == IndicCategory::Halant {
                    IndicCategory::MatraPost as u8
                } else {
                    0
                };
                if let Decomposed::Expansion(a1, a2) = rune_unicode::decompose_canonical_one(a) {
                    if let (Some(g1), Some(g2), Some(gb)) = (cmap.map(a1), cmap.map(a2), cmap.map(b)) {
                        if scratch.len().saturating_add(3) > max_len {
                            return Err(FontError::ExpansionLimitExceeded);
                        }
                        try_reserve(scratch, 3)?;
                        scratch.push(GlyphInfo { gid: g1, codepoint: a1, ..g });
                        scratch.push(GlyphInfo { gid: g2, codepoint: a2, ..g });
                        scratch.push(GlyphInfo { gid: gb, codepoint: b, indic_cat: b_cat, ..g });
                        continue;
                    }
                }
                if let (Some(ga), Some(gb)) = (cmap.map(a), cmap.map(b)) {
                    if scratch.len().saturating_add(2) > max_len {
                        return Err(FontError::ExpansionLimitExceeded);
                    }
                    try_reserve(scratch, 2)?;
                    scratch.push(GlyphInfo { gid: ga, codepoint: a, ..g });
                    scratch.push(GlyphInfo { gid: gb, codepoint: b, indic_cat: b_cat, ..g });
                    continue;
                }
            }
        }
        if scratch.len() >= max_len {
            return Err(FontError::ExpansionLimitExceeded);
        }
        try_reserve(scratch, 1)?;
        scratch.push(g);
    }
    core::mem::swap(glyphs, scratch);
    scratch.clear();
    Ok(())
}

fn scan_syllable(glyphs: &[GlyphInfo], start: usize, script: IndicScript) -> usize {
    let limit = glyphs.len().min(start.saturating_add(MAX_SYLLABLE_LEN));
    let mut i = start;
    let first = effective_cat(glyphs[i], script);
    if is_base_cons(first) {
        i += 1;
        if i < limit && effective_cat(glyphs[i], script) == IndicCategory::Nukta {
            i += 1;
        }
        while i < limit {
            let h = if is_joiner(effective_cat(glyphs[i], script)) { i + 1 } else { i };
            if h >= limit || effective_cat(glyphs[h], script) != IndicCategory::Halant {
                break;
            }
            i = h + 1;
            if i < limit && is_joiner(effective_cat(glyphs[i], script)) {
                i += 1;
            }
            if i < limit && is_cons(effective_cat(glyphs[i], script)) {
                i += 1;
                if i < limit && effective_cat(glyphs[i], script) == IndicCategory::Nukta {
                    i += 1;
                }
            } else {
                break;
            }
        }
    } else {
        return start + 1;
    }
    while i < limit {
        let c = effective_cat(glyphs[i], script);
        if is_matra(c) || c == IndicCategory::Nukta { i += 1; } else { break; }
    }
    while i < limit && effective_cat(glyphs[i], script) == IndicCategory::SyllableModifier {
        i += 1;
    }
    i.max(start + 1)
}

fn initial_reorder_syllable(
    syl: &mut [GlyphInfo],
    scratch: &mut Vec<GlyphInfo>,
    script: IndicScript,
    is_v2: bool,
    has_rphf: bool,
) -> Result<(), FontError> {
    let len = syl.len();
    if len == 0 {
        return Ok(());
    }
    let cfg = cfg_of(script);
    let global_syl = glyph_mask::NUKT | glyph_mask::AKHN | glyph_mask::RKRF | glyph_mask::VATU
        | glyph_mask::CJCT | glyph_mask::PRES | glyph_mask::ABVS | glyph_mask::BLWS | glyph_mask::PSTS;
    for g in syl.iter_mut() {
        g.mask |= global_syl;
    }

    let mut reph_end = 0usize;
    if cfg.reph_pos != RephPos::None && has_rphf && cat_of(syl[0]) == IndicCategory::Ra {
        let h = if 1 < len && cat_of(syl[1]) == IndicCategory::Nukta { 2 } else { 1 };
        if h < len && cat_of(syl[h]) == IndicCategory::Halant {
            let after = h + 1;
            let blocked = after < len && is_joiner(cat_of(syl[after]));
            if !blocked && syl[after..].iter().any(|g| is_cons(cat_of(*g))) {
                reph_end = after;
                for g in &mut syl[..reph_end] {
                    g.indic_pos = POS_REPH;
                    g.mask |= glyph_mask::RPHF;
                }
            }
        }
    }

    let Some(base) = find_base(syl, reph_end, cfg.base_pos, script) else {
        return Ok(());
    };

    for i in reph_end..len {
        syl[i].indic_pos = match cat_of(syl[i]) {
            IndicCategory::MatraPre => POS_PRE_M,
            IndicCategory::MatraAbove => POS_ABOVE_C,
            IndicCategory::MatraBelow => POS_BELOW_C,
            IndicCategory::MatraPost => POS_POST_C,
            IndicCategory::SyllableModifier => POS_SMVD,
            _ if i < base => POS_PRE_C,
            _ if i == base => POS_BASE_C,
            IndicCategory::Nukta if i == base + 1 => POS_BASE_C,
            IndicCategory::Halant if i > base && !syl[i + 1..].iter().any(|g| is_cons(cat_of(*g))) => {
                POS_AFTER_MAIN
            }
            _ => POS_BELOW_C,
        };
    }

    let mut i = reph_end;
    while i < base {
        if is_cons(cat_of(syl[i])) {
            let end = if i + 1 < base && cat_of(syl[i + 1]) == IndicCategory::Nukta { i + 2 } else { i + 1 };
            if end < base && cat_of(syl[end]) == IndicCategory::Halant {
                if !(end + 1 < base && cat_of(syl[end + 1]) == IndicCategory::Zwnj) {
                    for g in &mut syl[i..=end] {
                        g.mask |= glyph_mask::HALF;
                    }
                }
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }

    let post_mask = glyph_mask::PREF | glyph_mask::BLWF | glyph_mask::ABVF | glyph_mask::PSTF;
    let mut p = base + 1;
    while p < len {
        if cat_of(syl[p]) == IndicCategory::Halant {
            if p + 1 < len && is_cons(cat_of(syl[p + 1])) {
                let sub = subjoined_pos(syl, p + 1, script);
                if sub != 0 {
                    if p > base + 1 && is_joiner(cat_of(syl[p - 1])) {
                        syl[p - 1].indic_pos = sub;
                    }
                    syl[p].indic_pos = sub;
                    syl[p + 1].indic_pos = sub;
                    if p + 2 < len && cat_of(syl[p + 2]) == IndicCategory::Nukta {
                        syl[p + 2].indic_pos = sub;
                    }
                }
                syl[p].mask |= post_mask;
                syl[p + 1].mask |= post_mask;
                if !is_v2 {
                    syl.swap(p, p + 1);
                    merge_cluster_range(syl, p, p + 2);
                }
                p += 2;
                continue;
            }
            syl[base].mask |= glyph_mask::HALN;
            syl[p].mask |= glyph_mask::HALN;
        }
        p += 1;
    }

    // Defer pre-base matra cluster merging to `final_reorder_syllable` (matching HarfBuzz) so
    // matras moving back past preceding dead consonants leave their clusters unmerged. Merge
    // post-base inversions (e.g. a below-base matra sorting ahead of a `POS_POST_C` consonant)
    // so LTR clusters stay monotonic.
    if sort_by_indic_pos(syl, scratch)?
        && let Some(b) = syl.iter().position(|g| g.indic_pos == POS_BASE_C)
    {
        let mut max_c = syl[b].cluster;
        let mut merge_end = 0usize;
        for (k, g) in syl.iter().enumerate().skip(b + 1) {
            if g.cluster < max_c {
                merge_end = k + 1;
            } else {
                max_c = g.cluster;
            }
        }
        if merge_end > b + 1 {
            merge_cluster_range(syl, b, merge_end);
        }
    }
    Ok(())
}

fn subjoined_pos(syl: &[GlyphInfo], i: usize, script: IndicScript) -> u8 {
    if i == 0 || cat_of(syl[i - 1]) != IndicCategory::Halant {
        return 0;
    }
    let cp = syl[i].codepoint as u32;
    match script {
        IndicScript::Telugu | IndicScript::Kannada => POS_BELOW_C,
        IndicScript::Tamil => 0,
        IndicScript::Bengali => match cp {
            0x09AF => POS_POST_C,
            0x09AC | 0x09B0 | 0x09F0 => POS_BELOW_C,
            _ => 0,
        },
        IndicScript::Gurmukhi => match cp {
            0x0A2F => POS_POST_C,
            0x0A30 | 0x0A35 | 0x0A39 => POS_BELOW_C,
            _ => 0,
        },
        IndicScript::Oriya => match cp {
            0x0B2F => POS_POST_C,
            0x0B28 | 0x0B2C | 0x0B2E | 0x0B30 | 0x0B32 | 0x0B35 => POS_BELOW_C,
            _ => 0,
        },
        IndicScript::Malayalam => match cp {
            0x0D2F | 0x0D35 => POS_POST_C,
            0x0D30 => POS_BELOW_C,
            _ => 0,
        },
        _ if cat_of(syl[i]) == IndicCategory::Ra => POS_BELOW_C,
        _ => 0,
    }
}

fn find_base(syl: &[GlyphInfo], start: usize, base_pos: BasePos, script: IndicScript) -> Option<usize> {
    if start >= syl.len() {
        return None;
    }
    if base_pos == BasePos::First {
        return (start..syl.len()).find(|&i| is_base_cons(cat_of(syl[i])));
    }
    let mut base = None;
    let mut seen_below = false;
    for i in (start..syl.len()).rev() {
        let c = cat_of(syl[i]);
        if is_base_cons(c) {
            let sub = if i > start { subjoined_pos(syl, i, script) } else { 0 };
            if sub != POS_BELOW_C && (sub != POS_POST_C || seen_below) {
                return Some(i);
            }
            if sub == POS_BELOW_C {
                seen_below = true;
            }
            base = Some(i);
        } else if c == IndicCategory::Zwj && base.is_some() && i > start && cat_of(syl[i - 1]) == IndicCategory::Halant {
            break;
        }
    }
    base
}

/// Performs post-basic-GSUB Indic reordering (pre-base matra placement around explicit halants
/// and `Reph` relocation to the script's target anchor position) for every syllable in `glyphs`.
pub(crate) fn final_reorder(
    glyphs: &mut [GlyphInfo],
    scratch: &mut Vec<GlyphInfo>,
    script: IndicScript,
    has_rphf: bool,
) -> Result<(), FontError> {
    let n = glyphs.len();
    let mut start = 0usize;
    while start < n {
        let id = glyphs[start].syllable;
        let mut end = start + 1;
        while end < n && glyphs[end].syllable == id {
            end += 1;
        }
        final_reorder_syllable(&mut glyphs[start..end], scratch, script, has_rphf)?;
        // Apply `init` to a word-initial pre-base matra after reph relocation (matching HarfBuzz).
        if glyphs[start].indic_pos == POS_PRE_M
            && (start == 0 || !blocks_indic_init(glyphs[start - 1].codepoint))
        {
            glyphs[start].mask |= glyph_mask::INIT;
        }
        start = end;
    }
    Ok(())
}

#[inline]
fn blocks_indic_init(ch: char) -> bool {
    use rune_unicode::GeneralCategory as Gc;
    // Matches HarfBuzz `FLAG_RANGE(FORMAT, NON_SPACING_MARK)`: Cf, Cn, Co, Cs, L*, M*.
    matches!(
        rune_unicode::general_category(ch),
        Gc::Format
            | Gc::Unassigned
            | Gc::PrivateUse
            | Gc::Surrogate
            | Gc::LowercaseLetter
            | Gc::ModifierLetter
            | Gc::OtherLetter
            | Gc::TitlecaseLetter
            | Gc::UppercaseLetter
            | Gc::SpacingMark
            | Gc::EnclosingMark
            | Gc::NonspacingMark
    )
}

fn final_reorder_syllable(
    syl: &mut [GlyphInfo],
    scratch: &mut Vec<GlyphInfo>,
    script: IndicScript,
    has_rphf: bool,
) -> Result<(), FontError> {
    let len = syl.len();
    if len < 2 {
        return Ok(());
    }
    let cfg = cfg_of(script);
    // Match HarfBuzz `hb-ot-shaper-indic.cc`: Tamil and Malayalam pre-base matras stop immediately
    // before the base consonant instead of jumping left across ligated `half` forms.
    let stop_at_base = matches!(script, IndicScript::Tamil | IndicScript::Malayalam);
    let pre_m_target = |slice: &[GlyphInfo], lo: usize, base: usize| -> Option<usize> {
        if stop_at_base {
            return Some(base);
        }
        let last_h = (lo..base)
            .rev()
            .find(|&k| cat_of(slice[k]) == IndicCategory::Halant)?;
        let mut target = last_h + 1;
        if target < base && cat_of(slice[target]) == IndicCategory::Zwnj {
            target += 1;
        }
        Some(target)
    };

    let base_idx = (0..len)
        .find(|&i| syl[i].indic_pos == POS_BASE_C && is_cons(cat_of(syl[i])))
        .or_else(|| (0..len).find(|&i| syl[i].indic_pos == POS_BASE_C));
    if let Some(base) = base_idx {
        if base <= INSERTION_SORT_LIMIT {
            let mut m = 0usize;
            while m < base {
                if syl[m].indic_pos == POS_PRE_M
                    && let Some(target) = pre_m_target(syl, m + 1, base)
                    && target > m + 1
                    && target <= base
                    && syl[(m + 1)..target].iter().any(|g| g.indic_pos != POS_PRE_M)
                {
                    syl[m..target].rotate_left(1);
                    continue;
                }
                m += 1;
            }
        } else if let Some(target) = pre_m_target(syl, 0, base)
            && let Some(first_pre) = (0..target).find(|&k| syl[k].indic_pos == POS_PRE_M)
            && syl[first_pre..target].iter().any(|g| g.indic_pos != POS_PRE_M)
        {
            scratch.clear();
            try_reserve(scratch, target)?;
            scratch.extend_from_slice(&syl[..target]);
            let mut write = 0usize;
            for &g in &scratch[..target] {
                if g.indic_pos != POS_PRE_M {
                    syl[write] = g;
                    write += 1;
                }
            }
            if stop_at_base {
                for &g in &scratch[..target] {
                    if g.indic_pos == POS_PRE_M {
                        syl[write] = g;
                        write += 1;
                    }
                }
            } else {
                for &g in scratch[..target].iter().rev() {
                    if g.indic_pos == POS_PRE_M {
                        syl[write] = g;
                        write += 1;
                    }
                }
            }
            debug_assert_eq!(write, target);
            scratch.clear();
        }

        // Merge only from the leftmost reordered pre-base matra through the base (and any trailing
        // split/post-base glyphs originating at or before that matra's cluster), keeping preceding
        // dead consonants on their own clusters (e.g. Tamil `சென்னை`).
        if let Some(first_pre) = (0..base).find(|&i| syl[i].indic_pos == POS_PRE_M) {
            let max_pre_c = syl[first_pre..base]
                .iter()
                .filter(|g| g.indic_pos == POS_PRE_M)
                .map(|g| g.cluster)
                .max()
                .unwrap_or(0);
            let mut end = base + 1;
            while end < len && syl[end].cluster <= max_pre_c {
                end += 1;
            }
            merge_cluster_range(syl, first_pre, end);
        }
    }

    if has_rphf && cfg.reph_pos != RephPos::None && syl[0].indic_pos == POS_REPH {
        let reph_count = syl.iter().take_while(|g| g.indic_pos == POS_REPH).count();
        if reph_count == 1 && syl[0].lig_id != 0 {
            let max_pos = match cfg.reph_pos {
                RephPos::None => POS_REPH,
                RephPos::AfterMain => POS_AFTER_MAIN,
                RephPos::AfterSub => POS_AFTER_SUB,
                RephPos::AfterPost => POS_AFTER_POST,
            };
            let mut target = 1usize;
            while target < len && syl[target].indic_pos <= max_pos {
                target += 1;
            }
            if target > 1 {
                syl[0..target].rotate_left(1);
                merge_cluster_range(syl, 0, target);
            }
        }
    }

    Ok(())
}

/// Returns `Some((stage, mask))` for a default-enabled Indic `GSUB` feature tag.
pub(crate) fn gsub_feature_stage(tag: Tag) -> Option<(u8, u32)> {
    match tag {
        tags::LOCL | tags::CCMP => Some((0, 0)),
        tags::NUKT => Some((1, glyph_mask::NUKT)),
        tags::AKHN => Some((2, glyph_mask::AKHN)),
        tags::RPHF => Some((3, glyph_mask::RPHF)),
        tags::RKRF => Some((4, glyph_mask::RKRF)),
        tags::PREF => Some((5, glyph_mask::PREF)),
        tags::BLWF => Some((6, glyph_mask::BLWF)),
        tags::ABVF => Some((7, glyph_mask::ABVF)),
        tags::HALF => Some((8, glyph_mask::HALF)),
        tags::PSTF => Some((9, glyph_mask::PSTF)),
        tags::VATU => Some((10, glyph_mask::VATU)),
        tags::CJCT => Some((11, glyph_mask::CJCT)),
        tags::INIT => Some((FINAL_STAGE, glyph_mask::INIT)),
        tags::PRES => Some((FINAL_STAGE, glyph_mask::PRES)),
        tags::ABVS => Some((FINAL_STAGE, glyph_mask::ABVS)),
        tags::BLWS => Some((FINAL_STAGE, glyph_mask::BLWS)),
        tags::PSTS => Some((FINAL_STAGE, glyph_mask::PSTS)),
        tags::HALN => Some((FINAL_STAGE, glyph_mask::HALN)),
        tags::CALT | tags::CLIG | tags::LIGA | tags::RCLT | tags::RLIG => Some((FINAL_STAGE + 1, 0)),
        _ => None,
    }
}

/// Returns `Some((stage, mask))` for a default-enabled Indic `GPOS` feature tag.
pub(crate) fn gpos_feature_stage(tag: Tag) -> Option<(u8, u32)> {
    match tag {
        tags::DIST | tags::ABVM | tags::BLWM | tags::KERN | tags::MARK | tags::MKMK => Some((0, 0)),
        _ => None,
    }
}
