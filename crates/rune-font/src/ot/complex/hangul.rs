//! OpenType Hangul shaping: Jamo composition/decomposition and `ljmo`/`vjmo`/`tjmo` masks.

use alloc::vec::Vec;

use crate::be::{GlyphId, Tag, tags, try_reserve};
use crate::cmap::Cmap;
use crate::error::FontError;
use crate::ot::complex::glyph_mask;
use crate::ot::layout::GlyphInfo;

const S_BASE: u32 = 0xAC00;
const L_BASE: u32 = 0x1100;
const V_BASE: u32 = 0x1161;
const T_BASE: u32 = 0x11A7;
const L_COUNT: u32 = 19;
const V_COUNT: u32 = 21;
const T_COUNT: u32 = 28;
const N_COUNT: u32 = V_COUNT * T_COUNT;
const S_COUNT: u32 = L_COUNT * N_COUNT;

#[inline]
const fn is_combining_l(cp: u32) -> bool {
    cp >= L_BASE && cp < L_BASE + L_COUNT
}

#[inline]
const fn is_combining_v(cp: u32) -> bool {
    cp >= V_BASE && cp < V_BASE + V_COUNT
}

#[inline]
const fn is_combining_t(cp: u32) -> bool {
    cp > T_BASE && cp < T_BASE + T_COUNT
}

#[inline]
const fn is_l(cp: u32) -> bool {
    (cp >= 0x1100 && cp <= 0x115F) || (cp >= 0xA960 && cp <= 0xA97C)
}

#[inline]
const fn is_v(cp: u32) -> bool {
    (cp >= 0x1160 && cp <= 0x11A7) || (cp >= 0xD7B0 && cp <= 0xD7C6)
}

#[inline]
const fn is_t(cp: u32) -> bool {
    (cp >= 0x11A8 && cp <= 0x11FF) || (cp >= 0xD7CB && cp <= 0xD7FB)
}

/// Returns `true` when `ch` is a precomposed Hangul syllable (`U+AC00..=U+D7A3`).
#[inline]
pub const fn is_hangul_syllable(ch: char) -> bool {
    let cp = ch as u32;
    cp >= S_BASE && cp < S_BASE + S_COUNT
}

/// Decomposes a precomposed Hangul syllable (`U+AC00..=U+D7A3`) into `(L, V, Option<T>)`.
#[inline]
pub const fn decompose_syllable(ch: char) -> Option<(char, char, Option<char>)> {
    let s_idx = (ch as u32).wrapping_sub(S_BASE);
    if s_idx >= S_COUNT {
        return None;
    }
    let l = char::from_u32(L_BASE + s_idx / N_COUNT);
    let v = char::from_u32(V_BASE + (s_idx % N_COUNT) / T_COUNT);
    let t_idx = s_idx % T_COUNT;
    let t = if t_idx == 0 {
        None
    } else {
        char::from_u32(T_BASE + t_idx)
    };
    match (l, v) {
        (Some(l), Some(v)) => Some((l, v, t)),
        _ => None,
    }
}

/// Composes standard combining Jamo `(L, V, Option<T>)` into a precomposed Hangul syllable.
#[inline]
pub const fn compose_syllable(l: char, v: char, t: Option<char>) -> Option<char> {
    let lc = l as u32;
    let vc = v as u32;
    if !is_combining_l(lc) || !is_combining_v(vc) {
        return None;
    }
    let t_idx = match t {
        None => 0,
        Some(tc) => {
            let tu = tc as u32;
            if !is_combining_t(tu) {
                return None;
            }
            tu - T_BASE
        }
    };
    let s = S_BASE + (lc - L_BASE) * N_COUNT + (vc - V_BASE) * T_COUNT + t_idx;
    char::from_u32(s)
}

/// Composes/decomposes Hangul syllables against `cmap` and applies `ljmo`/`vjmo`/`tjmo` masks
/// (suppressing `calt` on decomposed Jamo glyphs per HarfBuzz/Uniscribe Hangul convention).
pub(crate) fn preprocess(
    cmap: &Cmap<'_>,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    max_len: usize,
) -> Result<(), FontError> {
    scratch.clear();
    let n = glyphs.len();
    let mut i = 0usize;
    while i < n {
        let g = glyphs[i];
        let cp = g.codepoint as u32;
        if let Some((l, v, t)) = decompose_syllable(g.codepoint) {
            let has_pre = cmap.map(g.codepoint).is_some();
            if t.is_none() && i + 1 < n && is_t(glyphs[i + 1].codepoint as u32) {
                let next_t = glyphs[i + 1].codepoint;
                if let Some(composed) = compose_syllable(l, v, Some(next_t)) {
                    if let Some(gid) = cmap.map(composed) {
                        let cluster = g.cluster.min(glyphs[i + 1].cluster);
                        push_slot(
                            scratch,
                            GlyphInfo {
                                gid,
                                cluster,
                                codepoint: composed,
                                mask: g.mask | glyph_mask::CALT,
                                ..g
                            },
                            max_len,
                        )?;
                        i += 2;
                        continue;
                    }
                }
                if let (Some(lg), Some(vg)) = (cmap.map(l), cmap.map(v)) {
                    let cluster = g.cluster.min(glyphs[i + 1].cluster);
                    push_jamo(scratch, g, l, lg, cluster, glyph_mask::LJMO, max_len)?;
                    push_jamo(scratch, g, v, vg, cluster, glyph_mask::VJMO, max_len)?;
                    let mut tg = glyphs[i + 1];
                    tg.cluster = cluster;
                    tg.mask |= glyph_mask::TJMO;
                    push_slot(scratch, tg, max_len)?;
                    i += 2;
                    continue;
                }
            }
            if !has_pre {
                if let (Some(lg), Some(vg)) = (cmap.map(l), cmap.map(v)) {
                    let t_mapped = match t {
                        None => Some(None),
                        Some(tc) => cmap.map(tc).map(Some),
                    };
                    if let Some(tg_opt) = t_mapped {
                        push_jamo(scratch, g, l, lg, g.cluster, glyph_mask::LJMO, max_len)?;
                        push_jamo(scratch, g, v, vg, g.cluster, glyph_mask::VJMO, max_len)?;
                        if let (Some(tc), Some(tg)) = (t, tg_opt) {
                            push_jamo(scratch, g, tc, tg, g.cluster, glyph_mask::TJMO, max_len)?;
                        }
                        i += 1;
                        continue;
                    }
                }
            }
            let mut keep = g;
            keep.mask |= glyph_mask::CALT;
            push_slot(scratch, keep, max_len)?;
            i += 1;
        } else if is_l(cp) {
            let l_start = i;
            while i < n && is_l(glyphs[i].codepoint as u32) {
                i += 1;
            }
            let v_start = i;
            while i < n && is_v(glyphs[i].codepoint as u32) {
                i += 1;
            }
            let t_start = i;
            while i < n && is_t(glyphs[i].codepoint as u32) {
                i += 1;
            }
            let end = i;
            let l_len = v_start - l_start;
            let v_len = t_start - v_start;
            let t_len = end - t_start;
            if l_len == 1 && v_len == 1 && t_len <= 1 {
                let lc = glyphs[l_start].codepoint;
                let vc = glyphs[v_start].codepoint;
                let tc = if t_len == 1 {
                    Some(glyphs[t_start].codepoint)
                } else {
                    None
                };
                if let Some(composed) = compose_syllable(lc, vc, tc) {
                    if let Some(gid) = cmap.map(composed) {
                        let mut cluster = glyphs[l_start].cluster;
                        for s in &glyphs[l_start..end] {
                            cluster = cluster.min(s.cluster);
                        }
                        push_slot(
                            scratch,
                            GlyphInfo {
                                gid,
                                cluster,
                                codepoint: composed,
                                mask: g.mask | glyph_mask::CALT,
                                ..g
                            },
                            max_len,
                        )?;
                        continue;
                    }
                }
            }
            if v_len > 0 {
                for slot in &glyphs[l_start..v_start] {
                    let mut out = *slot;
                    out.mask |= glyph_mask::LJMO;
                    push_slot(scratch, out, max_len)?;
                }
                for slot in &glyphs[v_start..t_start] {
                    let mut out = *slot;
                    out.mask |= glyph_mask::VJMO;
                    push_slot(scratch, out, max_len)?;
                }
                for slot in &glyphs[t_start..end] {
                    let mut out = *slot;
                    out.mask |= glyph_mask::TJMO;
                    push_slot(scratch, out, max_len)?;
                }
            } else {
                for slot in &glyphs[l_start..end] {
                    let mut out = *slot;
                    out.mask |= glyph_mask::CALT;
                    push_slot(scratch, out, max_len)?;
                }
            }
        } else {
            let mut out = g;
            out.mask |= glyph_mask::CALT;
            push_slot(scratch, out, max_len)?;
            i += 1;
        }
    }
    core::mem::swap(glyphs, scratch);
    scratch.clear();
    Ok(())
}

fn push_jamo(
    out: &mut Vec<GlyphInfo>,
    base: GlyphInfo,
    ch: char,
    gid: GlyphId,
    cluster: u32,
    mask: u32,
    max_len: usize,
) -> Result<(), FontError> {
    push_slot(
        out,
        GlyphInfo {
            gid,
            cluster,
            codepoint: ch,
            mask: base.mask | mask,
            ..base
        },
        max_len,
    )
}

fn push_slot(out: &mut Vec<GlyphInfo>, slot: GlyphInfo, max_len: usize) -> Result<(), FontError> {
    if out.len() >= max_len {
        return Err(FontError::ExpansionLimitExceeded);
    }
    try_reserve(out, 1)?;
    out.push(slot);
    Ok(())
}

/// Returns `Some((stage, mask))` for a default-enabled Hangul `GSUB` feature tag.
pub(crate) fn gsub_feature_stage(tag: Tag) -> Option<(u8, u32)> {
    match tag {
        tags::CCMP | tags::LOCL => Some((0, 0)),
        tags::LJMO => Some((1, glyph_mask::LJMO)),
        tags::VJMO => Some((1, glyph_mask::VJMO)),
        tags::TJMO => Some((1, glyph_mask::TJMO)),
        tags::RLIG | tags::RCLT | tags::LIGA | tags::CLIG => Some((2, 0)),
        tags::CALT => Some((2, glyph_mask::CALT)),
        _ => None,
    }
}

/// Returns `Some((stage, mask))` for a default-enabled Hangul `GPOS` feature tag.
pub(crate) fn gpos_feature_stage(tag: Tag) -> Option<(u8, u32)> {
    match tag {
        tags::KERN | tags::MARK | tags::MKMK => Some((0, 0)),
        _ => None,
    }
}
