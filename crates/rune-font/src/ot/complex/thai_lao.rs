//! OpenType Thai (`thai`) and Lao (`lao `) shaping: `SARA AM` decomposition, above-base mark
//! reordering, modified canonical combining-class ordering, and legacy Thai PUA fallback.

use alloc::vec::Vec;

use crate::be::{F2Dot14, GlyphId, Tag, tags, try_reserve, try_resize_fill, u16_at, u32_at};
use crate::cmap::Cmap;
use crate::error::FontError;
use crate::ot::complex::{merge_cluster_range, sort_marks_by_class};
use crate::ot::gpos::Gpos;
use crate::ot::gsub::Gsub;
use crate::ot::layout::{
    GlyphInfo, LayoutTable, build_feature_subst_index, lookup_indexed_feature_subst,
    resolve_feature_value,
};
use crate::ot::shape::FeatureSetting;

/// Returns the Thai/Lao-modified canonical combining class (matches HarfBuzz / Uniscribe).
///
/// Remaps Thai `U+0E38` (`SARA U`) and `U+0E39` (`SARA UU`) from CCC `103` to `3` so they order
/// before `U+0E3A` (`PHINTHU`, CCC `9`) while leaving Lao classes (`118`, `122`) unchanged.
#[inline]
pub fn modified_combining_class(ch: char) -> u8 {
    match rune_unicode::canonical_combining_class(ch) {
        103 => 3,
        other => other,
    }
}

/// Returns `true` when the font provides standard OpenType Thai shaping (`thai` script in `GSUB`,
/// or an enabled non-empty `ccmp`, `mark`, or `mkmk` feature), so legacy PUA fallback is skipped.
pub(crate) fn has_ot_shaping(
    gsub: Option<&Gsub<'_>>,
    gpos: Option<&Gpos<'_>>,
    script: Tag,
    language: Option<Tag>,
    features: &[FeatureSetting],
    coords: &[F2Dot14],
) -> bool {
    if let Some(gsub) = gsub {
        if gsub.layout.has_script(tags::THAI)
            || layout_has_enabled_feature(
                &gsub.layout,
                script,
                language,
                features,
                coords,
                tags::CCMP,
            )
        {
            return true;
        }
    }
    if let Some(gpos) = gpos {
        if layout_has_enabled_feature(&gpos.layout, script, language, features, coords, tags::MARK)
            || layout_has_enabled_feature(
                &gpos.layout,
                script,
                language,
                features,
                coords,
                tags::MKMK,
            )
        {
            return true;
        }
    }
    false
}

fn layout_has_enabled_feature(
    layout: &LayoutTable<'_>,
    script: Tag,
    language: Option<Tag>,
    features: &[FeatureSetting],
    coords: &[F2Dot14],
    target: Tag,
) -> bool {
    let Some(lang_sys) = layout.find_lang_sys(script, language) else {
        return false;
    };
    let Some(total_feats) = u16_at(layout.feature_list, 0) else {
        return false;
    };
    let valid_features = (total_feats as usize).min(layout.feature_list.len().saturating_sub(2) / 6);
    if valid_features == 0 {
        return false;
    }
    let mut stack_seen = [0u64; 16];
    let mut heap_seen = Vec::new();
    let seen: &mut [u64] = if valid_features <= 1024 {
        &mut stack_seen[..valid_features.div_ceil(64)]
    } else {
        if try_resize_fill(&mut heap_seen, valid_features.div_ceil(64), 0u64).is_err() {
            return false;
        }
        &mut heap_seen[..]
    };
    let subst_table = layout.matching_feature_subst(coords);
    let mut subst_index: Option<Vec<(u16, u16, u32)>> = None;
    let mut check = |fi: u16, required: bool| -> bool {
        let idx = fi as usize;
        if idx >= valid_features {
            return false;
        }
        let bit = 1u64 << (idx & 63);
        let slot = &mut seen[idx >> 6];
        if (*slot & bit) != 0 {
            return false;
        }
        *slot |= bit;
        let Some(raw) = u32_at(layout.feature_list, 2 + idx * 6) else {
            return false;
        };
        let tag = Tag::from_u32(raw);
        if tag != target || resolve_feature_value(tag, required, false, features) == 0 {
            return false;
        }
        let feat = subst_table
            .and_then(|st| {
                let records = subst_index
                    .get_or_insert_with(|| build_feature_subst_index(st).unwrap_or_default());
                lookup_indexed_feature_subst(st, records, fi)
            })
            .or_else(|| layout.feature_table(fi, None));
        feat.and_then(|ft| u16_at(ft, 2))
            .is_some_and(|count| count > 0)
    };
    let req_idx = u16_at(lang_sys, 2).unwrap_or(0xFFFF);
    if req_idx != 0xFFFF && check(req_idx, true) {
        return true;
    }
    let feat_count = u16_at(lang_sys, 4).unwrap_or(0) as usize;
    let max_feats = lang_sys.len().saturating_sub(6) / 2;
    for i in 0..feat_count.min(max_feats) {
        if u16_at(lang_sys, 6 + i * 2).is_some_and(|fi| check(fi, false)) {
            return true;
        }
    }
    false
}

#[inline]
const fn is_sara_am(ch: char) -> bool {
    matches!(ch, '\u{0E33}' | '\u{0EB3}')
}

#[inline]
const fn is_above_base_mark(ch: char) -> bool {
    let u = (ch as u32) & !0x0080;
    matches!(u, 0x0E31 | 0x0E34..=0x0E37 | 0x0E3B | 0x0E47..=0x0E4E)
}

/// Decomposes Thai `U+0E33` and Lao `U+0EB3` (`SARA AM`) into `NIKHAHIT` + `SARA AA`, moves the
/// decomposed `NIKHAHIT` before any contiguous above-base marks, orders combining marks via
/// [`modified_combining_class`], and applies legacy Win/Mac PUA fallback for Thai when `!has_ot`.
pub(crate) fn preprocess(
    cmap: &Cmap<'_>,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    is_lao: bool,
    has_ot: bool,
    max_len: usize,
) -> Result<(), FontError> {
    if glyphs.iter().any(|g| is_sara_am(g.codepoint)) {
        decompose_sara_am(cmap, glyphs, scratch, max_len)?;
    }
    sort_marks_by_class(glyphs, scratch, modified_combining_class)?;
    if !is_lao && !has_ot {
        apply_pua_fallback(cmap, glyphs);
    }
    Ok(())
}

fn sara_am_parts(cmap: &Cmap<'_>, ch: char) -> Option<(char, GlyphId, char, GlyphId)> {
    let (nik, aa) = match ch {
        '\u{0E33}' => ('\u{0E4D}', '\u{0E32}'),
        '\u{0EB3}' => ('\u{0ECD}', '\u{0EB2}'),
        _ => return None,
    };
    let nik_gid = cmap.map(nik).filter(|&id| id != GlyphId::NOTDEF)?;
    let aa_gid = cmap.map(aa).filter(|&id| id != GlyphId::NOTDEF)?;
    Some((nik, nik_gid, aa, aa_gid))
}

fn decompose_sara_am(
    cmap: &Cmap<'_>,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    max_len: usize,
) -> Result<(), FontError> {
    let mut out_len = 0usize;
    for &g in glyphs.iter() {
        let add = 1 + usize::from(sara_am_parts(cmap, g.codepoint).is_some());
        out_len = out_len
            .checked_add(add)
            .ok_or(FontError::ExpansionLimitExceeded)?;
        if out_len > max_len {
            return Err(FontError::ExpansionLimitExceeded);
        }
    }
    if out_len == glyphs.len() {
        return Ok(());
    }
    scratch.clear();
    try_reserve(scratch, out_len)?;
    for &g in glyphs.iter() {
        if let Some((nik, nik_gid, aa, aa_gid)) = sara_am_parts(cmap, g.codepoint) {
            scratch.push(GlyphInfo {
                gid: nik_gid,
                codepoint: nik,
                ..g
            });
            scratch.push(GlyphInfo {
                gid: aa_gid,
                codepoint: aa,
                ..g
            });
            let end = scratch.len();
            let nikhahit = end - 2;
            let mut start = nikhahit;
            while start > 0 && is_above_base_mark(scratch[start - 1].codepoint) {
                start -= 1;
            }
            if start < nikhahit {
                scratch[start..=nikhahit].rotate_right(1);
            }
            merge_cluster_range(scratch, start.saturating_sub(1), end);
        } else {
            scratch.push(g);
        }
    }
    core::mem::swap(glyphs, scratch);
    scratch.clear();
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    Av,
    Bv,
    Tone,
    None,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AboveState {
    T0,
    T1,
    T2,
    T3,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BelowState {
    B0,
    B1,
    B2,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Nop,
    Sd,
    Sl,
    Sdl,
    Rd,
}

fn mark_of(ch: char) -> Mark {
    match ch as u32 {
        0x0E31 | 0x0E34..=0x0E37 | 0x0E47 | 0x0E4D..=0x0E4E => Mark::Av,
        0x0E38..=0x0E3A => Mark::Bv,
        0x0E48..=0x0E4C => Mark::Tone,
        _ => Mark::None,
    }
}

fn start_states(ch: char) -> (AboveState, BelowState) {
    match ch as u32 {
        0x0E1B | 0x0E1D | 0x0E1F => (AboveState::T1, BelowState::B0),
        0x0E0D | 0x0E10 => (AboveState::T0, BelowState::B1),
        0x0E0E | 0x0E0F => (AboveState::T0, BelowState::B2),
        0x0E01..=0x0E2E => (AboveState::T0, BelowState::B0),
        _ => (AboveState::T3, BelowState::B2),
    }
}

fn above_step(state: AboveState, mt: Mark) -> (Action, AboveState) {
    use AboveState::{T0, T1, T2, T3};
    use Action::{Nop, Sd, Sdl, Sl};
    match (state, mt) {
        (T0, Mark::Av) => (Nop, T3),
        (T0, Mark::Bv) => (Nop, T0),
        (T0, Mark::Tone) => (Sd, T3),
        (T1, Mark::Av) => (Sl, T2),
        (T1, Mark::Bv) => (Nop, T1),
        (T1, Mark::Tone) => (Sdl, T2),
        (T2, Mark::Av) => (Nop, T3),
        (T2, Mark::Bv) => (Nop, T2),
        (T2, Mark::Tone) => (Sl, T3),
        (T3, _) | (_, Mark::None) => (Nop, T3),
    }
}

fn below_step(state: BelowState, mt: Mark) -> (Action, BelowState) {
    match (state, mt) {
        (BelowState::B0, Mark::Bv) => (Action::Nop, BelowState::B2),
        (BelowState::B1, Mark::Bv) => (Action::Rd, BelowState::B2),
        (BelowState::B2, Mark::Bv) => (Action::Sd, BelowState::B2),
        _ => (Action::Nop, state),
    }
}

fn pua_candidates(ch: char, action: Action) -> Option<(char, char)> {
    match (action, ch) {
        (Action::Sd, '\u{0E48}') => Some(('\u{F70A}', '\u{F88B}')),
        (Action::Sd, '\u{0E49}') => Some(('\u{F70B}', '\u{F88E}')),
        (Action::Sd, '\u{0E4A}') => Some(('\u{F70C}', '\u{F891}')),
        (Action::Sd, '\u{0E4B}') => Some(('\u{F70D}', '\u{F894}')),
        (Action::Sd, '\u{0E4C}') => Some(('\u{F70E}', '\u{F897}')),
        (Action::Sd, '\u{0E38}') => Some(('\u{F718}', '\u{F89B}')),
        (Action::Sd, '\u{0E39}') => Some(('\u{F719}', '\u{F89C}')),
        (Action::Sd, '\u{0E3A}') => Some(('\u{F71A}', '\u{F89D}')),
        (Action::Sdl, '\u{0E48}') => Some(('\u{F705}', '\u{F88C}')),
        (Action::Sdl, '\u{0E49}') => Some(('\u{F706}', '\u{F88F}')),
        (Action::Sdl, '\u{0E4A}') => Some(('\u{F707}', '\u{F892}')),
        (Action::Sdl, '\u{0E4B}') => Some(('\u{F708}', '\u{F895}')),
        (Action::Sdl, '\u{0E4C}') => Some(('\u{F709}', '\u{F898}')),
        (Action::Sl, '\u{0E48}') => Some(('\u{F713}', '\u{F88A}')),
        (Action::Sl, '\u{0E49}') => Some(('\u{F714}', '\u{F88D}')),
        (Action::Sl, '\u{0E4A}') => Some(('\u{F715}', '\u{F890}')),
        (Action::Sl, '\u{0E4B}') => Some(('\u{F716}', '\u{F893}')),
        (Action::Sl, '\u{0E4C}') => Some(('\u{F717}', '\u{F896}')),
        (Action::Sl, '\u{0E31}') => Some(('\u{F710}', '\u{F884}')),
        (Action::Sl, '\u{0E34}') => Some(('\u{F701}', '\u{F885}')),
        (Action::Sl, '\u{0E35}') => Some(('\u{F702}', '\u{F886}')),
        (Action::Sl, '\u{0E36}') => Some(('\u{F703}', '\u{F887}')),
        (Action::Sl, '\u{0E37}') => Some(('\u{F704}', '\u{F888}')),
        (Action::Sl, '\u{0E47}') => Some(('\u{F712}', '\u{F889}')),
        (Action::Sl, '\u{0E4D}') => Some(('\u{F711}', '\u{F899}')),
        (Action::Rd, '\u{0E0D}') => Some(('\u{F70F}', '\u{F89A}')),
        (Action::Rd, '\u{0E10}') => Some(('\u{F700}', '\u{F89E}')),
        _ => None,
    }
}

fn apply_pua_fallback(cmap: &Cmap<'_>, glyphs: &mut [GlyphInfo]) {
    let mut above = AboveState::T3;
    let mut below = BelowState::B2;
    let mut base = 0usize;
    for i in 0..glyphs.len() {
        let mt = mark_of(glyphs[i].codepoint);
        if mt == Mark::None {
            (above, below) = start_states(glyphs[i].codepoint);
            base = i;
            continue;
        }
        let (a_act, next_a) = above_step(above, mt);
        let (b_act, next_b) = below_step(below, mt);
        above = next_a;
        below = next_b;
        let action = if a_act != Action::Nop { a_act } else { b_act };
        if action == Action::Nop {
            continue;
        }
        let target = if action == Action::Rd { base } else { i };
        if let Some((win, mac)) = pua_candidates(glyphs[target].codepoint, action) {
            if let Some(gid) = cmap
                .map(win)
                .filter(|&id| id != GlyphId::NOTDEF)
                .or_else(|| cmap.map(mac).filter(|&id| id != GlyphId::NOTDEF))
            {
                glyphs[target].gid = gid;
            }
        }
    }
}

/// Returns `Some((stage, mask))` for a default-enabled Thai/Lao `GSUB` feature tag.
pub(crate) fn gsub_feature_stage(tag: Tag) -> Option<(u8, u32)> {
    match tag {
        tags::CCMP | tags::LOCL => Some((0, 0)),
        tags::RLIG | tags::RCLT | tags::CALT | tags::LIGA | tags::CLIG => Some((1, 0)),
        _ => None,
    }
}

/// Returns `Some((stage, mask))` for a default-enabled Thai/Lao `GPOS` feature tag.
pub(crate) fn gpos_feature_stage(tag: Tag) -> Option<(u8, u32)> {
    match tag {
        tags::KERN | tags::MARK | tags::MKMK => Some((0, 0)),
        _ => None,
    }
}
