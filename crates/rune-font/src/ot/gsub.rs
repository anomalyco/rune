use alloc::vec::Vec;

use crate::be::{GlyphId, i16_at, slice_at, tags, tail_at, try_reserve, u16_at};
use crate::error::FontError;
use crate::ot::context::{
    ContextMatch, match_chain_context, match_context, match_cov_backward, match_cov_forward,
    nth_non_ignored,
};
use crate::ot::gdef::Gdef;
use crate::ot::layout::{GlyphInfo, LayoutTable, LookupHeader, coverage_index, next_glyph};

/// Maximum nesting depth for contextual `GSUB`/`GPOS` lookup invocations.
pub const MAX_NESTING_DEPTH: usize = 64;
/// Multiplier cap for `GSUB` buffer expansion (`input_len * 64 + 4096`).
pub const MAX_GSUB_EXPANSION_FACTOR: usize = 64;
/// Base additive cap for `GSUB` buffer expansion (`input_len * 64 + 4096`).
pub const MAX_GSUB_EXPANSION_BASE: usize = 4096;

const GSUB_SINGLE: u16 = 1;
const GSUB_MULTIPLE: u16 = 2;
const GSUB_ALTERNATE: u16 = 3;
const GSUB_LIGATURE: u16 = 4;
const GSUB_CONTEXT: u16 = 5;
const GSUB_CHAIN_CONTEXT: u16 = 6;
const GSUB_EXTENSION: u16 = 7;
const GSUB_REVERSE_CHAIN: u16 = 8;

/// Zero-copy `GSUB` (glyph substitution) table reader supporting lookup types 1 through 8.
#[derive(Clone, Copy, Debug)]
pub struct Gsub<'a> {
    pub(crate) layout: LayoutTable<'a>,
}

impl<'a> Gsub<'a> {
    /// Parses a `GSUB` table (version 1.0 or 1.1) from its raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        Ok(Self {
            layout: LayoutTable::parse(data, tags::GSUB)?,
        })
    }

    /// Returns the number of lookups stored in the table's `LookupList`.
    #[inline]
    pub const fn lookup_count(&self) -> u16 {
        self.layout.lookup_count
    }

    pub(crate) fn apply_lookup(
        &self,
        lookup_idx: u16,
        alt_value: u32,
        only_rtlm: bool,
        lookup_mask: u32,
        gdef: Option<&Gdef<'_>>,
        glyphs: &mut Vec<GlyphInfo>,
        next_lig_id: &mut u16,
        max_len: usize,
        budget: &mut usize,
    ) -> Result<(), FontError> {
        let Some(header) = self.layout.lookup(lookup_idx) else {
            return Ok(());
        };
        if header.subtable_count == 0 || glyphs.is_empty() {
            return Ok(());
        }
        let is_reverse = header
            .subtable(0, GSUB_EXTENSION)
            .is_some_and(|(t, _)| t == GSUB_REVERSE_CHAIN);
        if is_reverse {
            let mut pos = glyphs.len();
            while pos > 0 {
                pos -= 1;
                if (only_rtlm && !glyphs[pos].allow_rtlm)
                    || (lookup_mask != 0 && (glyphs[pos].mask & lookup_mask) == 0)
                    || header.should_skip(gdef, glyphs[pos].gid)
                {
                    continue;
                }
                let _ = self.apply_at(
                    &header, alt_value, lookup_mask, pos, glyphs.len(),
                    gdef, glyphs, next_lig_id, max_len, budget, 0,
                )?;
            }
            return Ok(());
        }

        let mut pos = 0usize;
        while pos < glyphs.len() {
            if (only_rtlm && !glyphs[pos].allow_rtlm)
                || (lookup_mask != 0 && (glyphs[pos].mask & lookup_mask) == 0)
                || header.should_skip(gdef, glyphs[pos].gid)
            {
                pos += 1;
                continue;
            }
            let limit = glyphs.len();
            if let Some(step) = self.apply_at(
                &header, alt_value, lookup_mask, pos, limit,
                gdef, glyphs, next_lig_id, max_len, budget, 0,
            )? {
                pos = step.next_pos;
            } else {
                pos += 1;
            }
        }
        Ok(())
    }

    fn apply_at(
        &self,
        header: &LookupHeader<'a>,
        alt_value: u32,
        lookup_mask: u32,
        pos: usize,
        limit: usize,
        gdef: Option<&Gdef<'_>>,
        glyphs: &mut Vec<GlyphInfo>,
        next_lig_id: &mut u16,
        max_len: usize,
        budget: &mut usize,
        depth: usize,
    ) -> Result<Option<SubStep>, FontError> {
        if depth >= MAX_NESTING_DEPTH || pos >= glyphs.len() || pos >= limit {
            return Ok(None);
        }
        if *budget == 0 {
            return Ok(None);
        }
        for s in 0..header.subtable_count as usize {
            let Some((kind, sub)) = header.subtable(s, GSUB_EXTENSION) else {
                continue;
            };
            let result = match kind {
                GSUB_SINGLE => apply_single(sub, glyphs, pos),
                GSUB_MULTIPLE => apply_multiple(sub, glyphs, pos, max_len)?,
                GSUB_ALTERNATE => apply_alternate(sub, glyphs, pos, alt_value),
                GSUB_LIGATURE => apply_ligature(sub, glyphs, pos, limit, lookup_mask, gdef, header, next_lig_id),
                GSUB_CONTEXT => {
                    if let Some(m) = match_context(sub, glyphs, pos, limit, gdef, header) {
                        Some(self.apply_context_records(
                            m,
                            pos,
                            alt_value,
                            header,
                            gdef,
                            glyphs,
                            next_lig_id,
                            max_len,
                            budget,
                            depth,
                        )?)
                    } else {
                        None
                    }
                }
                GSUB_CHAIN_CONTEXT => {
                    if let Some(m) = match_chain_context(sub, glyphs, pos, limit, gdef, header) {
                        Some(self.apply_context_records(
                            m,
                            pos,
                            alt_value,
                            header,
                            gdef,
                            glyphs,
                            next_lig_id,
                            max_len,
                            budget,
                            depth,
                        )?)
                    } else {
                        None
                    }
                }
                GSUB_REVERSE_CHAIN => apply_reverse_chain(sub, glyphs, pos, gdef, header),
                _ => None,
            };
            if result.is_some() {
                *budget = budget.saturating_sub(1);
                return Ok(result);
            }
        }
        Ok(None)
    }

    fn apply_context_records(
        &self,
        matched: ContextMatch<'a>,
        pos: usize,
        alt_value: u32,
        outer: &LookupHeader<'a>,
        gdef: Option<&Gdef<'_>>,
        glyphs: &mut Vec<GlyphInfo>,
        next_lig_id: &mut u16,
        max_len: usize,
        budget: &mut usize,
        depth: usize,
    ) -> Result<SubStep, FontError> {
        let mut span_end = matched.match_end;
        let orig_len = glyphs.len() as isize;
        for i in 0..matched.count {
            let Some(seq_idx) = u16_at(matched.records, i * 4).map(|v| v as usize) else {
                break;
            };
            let Some(lookup_idx) = u16_at(matched.records, i * 4 + 2) else {
                break;
            };
            let Some(target) = nth_non_ignored(glyphs, pos, span_end, seq_idx, gdef, outer) else {
                continue;
            };
            let Some(inner) = self.layout.lookup(lookup_idx) else {
                continue;
            };
            if target >= glyphs.len() || inner.should_skip(gdef, glyphs[target].gid) {
                continue;
            }
            let before = glyphs.len() as isize;
            let _ = self.apply_at(
                &inner,
                alt_value,
                0,
                target,
                span_end,
                gdef,
                glyphs,
                next_lig_id,
                max_len,
                budget,
                depth + 1,
            )?;
            let delta = glyphs.len() as isize - before;
            span_end = (span_end as isize + delta)
                .clamp(pos as isize, glyphs.len() as isize) as usize;
        }
        let total_delta = glyphs.len() as isize - orig_len;
        // When the entire matched span was deleted (span_end == pos), stay at `pos` for the shifted glyph.
        let next_pos = span_end.min(glyphs.len());
        Ok(SubStep { next_pos, _delta: total_delta })
    }
}

#[derive(Clone, Copy)]
struct SubStep {
    next_pos: usize,
    _delta: isize,
}

fn apply_single(sub: &[u8], glyphs: &mut [GlyphInfo], pos: usize) -> Option<SubStep> {
    let format = u16_at(sub, 0)?;
    let cov = tail_at(sub, u16_at(sub, 2)? as usize)?;
    let cov_idx = coverage_index(cov, glyphs[pos].gid)?;
    let replacement = match format {
        1 => {
            let delta = i16_at(sub, 4)? as u16;
            GlyphId(glyphs[pos].gid.0.wrapping_add(delta))
        }
        2 => {
            let count = u16_at(sub, 4)? as usize;
            if cov_idx >= count {
                return None;
            }
            GlyphId(u16_at(sub, 6 + cov_idx * 2)?)
        }
        _ => return None,
    };
    glyphs[pos].gid = replacement;
    Some(SubStep { next_pos: pos + 1, _delta: 0 })
}

fn apply_multiple(
    sub: &[u8],
    glyphs: &mut Vec<GlyphInfo>,
    pos: usize,
    max_len: usize,
) -> Result<Option<SubStep>, FontError> {
    if u16_at(sub, 0) != Some(1) {
        return Ok(None);
    }
    let Some(cov) = u16_at(sub, 2).and_then(|o| tail_at(sub, o as usize)) else {
        return Ok(None);
    };
    let Some(cov_idx) = coverage_index(cov, glyphs[pos].gid) else {
        return Ok(None);
    };
    let Some(seq_count) = u16_at(sub, 4).map(|c| c as usize) else {
        return Ok(None);
    };
    if cov_idx >= seq_count {
        return Ok(None);
    }
    let Some(seq) = u16_at(sub, 6 + cov_idx * 2).and_then(|o| tail_at(sub, o as usize)) else {
        return Ok(None);
    };
    let Some(count) = u16_at(seq, 0).map(|c| c as usize) else {
        return Ok(None);
    };
    let Some(gids_bytes) = count.checked_mul(2).and_then(|n| slice_at(seq, 2, n)) else {
        return Ok(None);
    };
    if count == 0 {
        glyphs.remove(pos);
        return Ok(Some(SubStep { next_pos: pos, _delta: -1 }));
    }
    let extra = count - 1;
    let new_len = glyphs.len().checked_add(extra).ok_or(FontError::ExpansionLimitExceeded)?;
    if new_len > max_len {
        return Err(FontError::ExpansionLimitExceeded);
    }
    let template = glyphs[pos];
    if extra > 0 {
        try_reserve(glyphs, extra)?;
        glyphs.splice(
            pos + 1..pos + 1,
            core::iter::repeat_n(template, extra),
        );
    }
    for i in 0..count {
        if let Some(raw) = u16_at(gids_bytes, i * 2) {
            glyphs[pos + i].gid = GlyphId(raw);
            glyphs[pos + i].cluster = template.cluster;
        }
    }
    Ok(Some(SubStep {
        next_pos: pos + count,
        _delta: extra as isize,
    }))
}

fn apply_alternate(
    sub: &[u8],
    glyphs: &mut [GlyphInfo],
    pos: usize,
    alt_value: u32,
) -> Option<SubStep> {
    if u16_at(sub, 0) != Some(1) || alt_value == 0 {
        return None;
    }
    let cov = tail_at(sub, u16_at(sub, 2)? as usize)?;
    let cov_idx = coverage_index(cov, glyphs[pos].gid)?;
    let set_count = u16_at(sub, 4)? as usize;
    if cov_idx >= set_count {
        return None;
    }
    let alt_set = tail_at(sub, u16_at(sub, 6 + cov_idx * 2)? as usize)?;
    let count = u16_at(alt_set, 0)? as usize;
    let pick = (alt_value - 1) as usize;
    if pick >= count {
        return None;
    }
    glyphs[pos].gid = GlyphId(u16_at(alt_set, 2 + pick * 2)?);
    Some(SubStep { next_pos: pos + 1, _delta: 0 })
}

fn apply_ligature(
    sub: &[u8],
    glyphs: &mut Vec<GlyphInfo>,
    pos: usize,
    limit: usize,
    lookup_mask: u32,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
    next_lig_id: &mut u16,
) -> Option<SubStep> {
    if u16_at(sub, 0) != Some(1) {
        return None;
    }
    let cov = tail_at(sub, u16_at(sub, 2)? as usize)?;
    let cov_idx = coverage_index(cov, glyphs[pos].gid)?;
    let set_count = u16_at(sub, 4)? as usize;
    if cov_idx >= set_count {
        return None;
    }
    let set = tail_at(sub, u16_at(sub, 6 + cov_idx * 2)? as usize)?;
    let lig_count = u16_at(set, 0)? as usize;

    let mut matched_indices = [0usize; 64];
    for i in 0..lig_count {
        let Some(lig) = u16_at(set, 2 + i * 2).and_then(|o| tail_at(set, o as usize)) else {
            continue;
        };
        let (Some(lig_gid), Some(comp_count)) = (u16_at(lig, 0), u16_at(lig, 2).map(|c| c as usize)) else {
            continue;
        };
        if comp_count < 2 || comp_count > matched_indices.len() {
            continue;
        }
        let Some(comps) = (comp_count - 1).checked_mul(2).and_then(|n| slice_at(lig, 4, n)) else {
            continue;
        };
        matched_indices[0] = pos;
        let mut cur = pos;
        let mut ok = true;
        for c in 1..comp_count {
            let Some(next) = next_glyph(glyphs, cur, limit, gdef, header) else {
                ok = false;
                break;
            };
            if u16_at(comps, (c - 1) * 2) != Some(glyphs[next].gid.0)
                || (lookup_mask != 0 && (glyphs[next].mask & lookup_mask) == 0)
                || (glyphs[pos].syllable != 0 && glyphs[next].syllable != glyphs[pos].syllable)
            {
                ok = false;
                break;
            }
            matched_indices[c] = next;
            cur = next;
        }
        if !ok {
            continue;
        }

        let lig_id = *next_lig_id;
        *next_lig_id = next_lig_id.wrapping_add(1).max(1);
        let span_last = matched_indices[comp_count - 1];
        let mut min_cluster = glyphs[pos].cluster;
        for g in &glyphs[pos..=span_last] {
            min_cluster = min_cluster.min(g.cluster);
        }
        // Track cumulative leaf-component offsets and any consumed existing ligatures.
        let mut comp_ends = [0usize; 64];
        let mut consumed = [(0u16, 0usize); 64];
        let mut num_consumed = 0usize;
        let mut total_comps = 0usize;
        for c in 0..comp_count {
            let g = glyphs[matched_indices[c]];
            let is_lig = g.lig_id != 0 && g.lig_comp == 0;
            if is_lig {
                consumed[num_consumed] = (g.lig_id, total_comps);
                num_consumed += 1;
            }
            let count = if is_lig { g.lig_num_comps.max(1) as usize } else { 1 };
            total_comps = total_comps.saturating_add(count);
            comp_ends[c] = total_comps;
        }
        let consumed_slice = &consumed[..num_consumed];
        // Tag intervening skipped glyphs (marks) and remap marks belonging to consumed ligatures.
        for c in 0..comp_count - 1 {
            let comp_tag = comp_ends[c].min(u8::MAX as usize) as u8;
            for g in &mut glyphs[matched_indices[c] + 1..matched_indices[c + 1]] {
                if let Some(&(_, offset)) = consumed_slice.iter().find(|&&(id, _)| id == g.lig_id) {
                    g.lig_id = lig_id;
                    if g.lig_comp > 0 {
                        g.lig_comp = offset.saturating_add(g.lig_comp as usize).min(u8::MAX as usize) as u8;
                    }
                } else if g.lig_id == 0 {
                    g.lig_id = lig_id;
                    g.lig_comp = comp_tag;
                }
                g.cluster = min_cluster;
            }
        }
        // Remap trailing marks immediately following `span_last` that belonged to a consumed ligature.
        if !consumed_slice.is_empty() {
            for g in &mut glyphs[span_last + 1..] {
                if let Some(&(_, offset)) = consumed_slice.iter().find(|&&(id, _)| id == g.lig_id) {
                    g.lig_id = lig_id;
                    if g.lig_comp > 0 {
                        g.lig_comp = offset.saturating_add(g.lig_comp as usize).min(u8::MAX as usize) as u8;
                    }
                } else if gdef.is_none_or(|gd| !gd.is_mark(g.gid)) {
                    break;
                }
            }
        }
        glyphs[pos].gid = GlyphId(lig_gid);
        glyphs[pos].cluster = min_cluster;
        glyphs[pos].lig_id = lig_id;
        glyphs[pos].lig_comp = 0;
        glyphs[pos].lig_num_comps = total_comps.min(u8::MAX as usize) as u8;

        for &idx in matched_indices[1..comp_count].iter().rev() {
            glyphs.remove(idx);
        }
        return Some(SubStep {
            next_pos: pos + 1,
            _delta: -((comp_count - 1) as isize),
        });
    }
    None
}

fn apply_reverse_chain(
    sub: &[u8],
    glyphs: &mut [GlyphInfo],
    pos: usize,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> Option<SubStep> {
    if u16_at(sub, 0) != Some(1) {
        return None;
    }
    let cov = tail_at(sub, u16_at(sub, 2)? as usize)?;
    let cov_idx = coverage_index(cov, glyphs[pos].gid)?;
    let back_count = u16_at(sub, 4)? as usize;
    let back_offs = slice_at(sub, 6, back_count.checked_mul(2)?)?;
    let look_pos = 6 + back_count * 2;
    let look_count = u16_at(sub, look_pos)? as usize;
    let look_offs = slice_at(sub, look_pos + 2, look_count.checked_mul(2)?)?;
    let subst_pos = look_pos + 2 + look_count * 2;
    let subst_count = u16_at(sub, subst_pos)? as usize;
    if cov_idx >= subst_count {
        return None;
    }
    let replacement = GlyphId(u16_at(sub, subst_pos + 2 + cov_idx * 2)?);
    if !match_cov_backward(sub, back_offs, back_count, glyphs, pos, gdef, header) {
        return None;
    }
    match_cov_forward(sub, look_offs, look_count, false, glyphs, pos, glyphs.len(), gdef, header)?;
    glyphs[pos].gid = replacement;
    Some(SubStep { next_pos: pos, _delta: 0 })
}