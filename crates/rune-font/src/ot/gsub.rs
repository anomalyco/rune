use alloc::vec::Vec;
use core::ops::RangeInclusive;

use crate::be::{GlyphId, i16_at, slice_at, tags, tail_at, try_reserve, u16_at};
use crate::error::FontError;
use crate::ot::complex::{indic, merge_cluster_range};
use crate::ot::context::{
    BufEdit, ContextFilter, ContextMatch, MAX_CONTEXT_LENGTH, OuterContext, adjust_span_end,
    match_chain_context_budgeted, match_context_budgeted, match_cov_backward, match_cov_lookahead,
};
use crate::ot::digest::{DigestKind, FirstGlyphDigest, NO_DIGEST};
use crate::ot::features::MASK_FRAC_ALL;
use crate::ot::gdef::Gdef;
use crate::ot::gpos::{next_glyph_opt, should_skip_opt};
use crate::ot::gsub_lig::{GsubLigLuts, GsubRunState, LigLookupLut};
use crate::ot::layout::{GlyphInfo, LayoutTable, LookupEntry, LookupHeader, coverage_index};

/// Maximum nesting depth for contextual `GSUB`/`GPOS` lookup invocations.
pub const MAX_NESTING_DEPTH: usize = 64;
/// Base additive operation budget per `GSUB`/`GPOS` pass to cap hostile/cyclic lookups.
pub const MAX_LOOKUP_OPS: usize = 65_536;
/// Multiplier cap for `GSUB` buffer expansion (`input_len * 64 + 4096`).
pub const MAX_GSUB_EXPANSION_FACTOR: usize = 64;
/// Base additive cap for `GSUB` buffer expansion (`input_len * 64 + 4096`).
pub const MAX_GSUB_EXPANSION_BASE: usize = 4096;

const GSUB_SINGLE: u16 = 1;
const GSUB_MULTIPLE: u16 = 2;
const GSUB_ALTERNATE: u16 = 3;
pub(super) const GSUB_LIGATURE: u16 = 4;
const GSUB_CONTEXT: u16 = 5;
const GSUB_CHAIN_CONTEXT: u16 = 6;
pub(super) const GSUB_EXTENSION: u16 = 7;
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

    /// Precomputes a conservative first-glyph digest for `lookup_idx` when it is a bounded,
    /// uniform `SingleSubst` (formats 1/2), `LigatureSubst` (format 1), or format-3 contextual /
    /// chaining-contextual lookup (including uniform `GSUB_EXTENSION` wrappers).
    pub(crate) fn build_context_digest(&self, lookup_idx: u16) -> Option<FirstGlyphDigest> {
        let header = self.layout.lookup(lookup_idx)?;
        let kind = resolve_lookup_kind(&header)?;
        let digest_kind = match kind {
            GSUB_SINGLE => DigestKind::Single,
            GSUB_LIGATURE => DigestKind::Ligature,
            GSUB_CONTEXT => DigestKind::Context,
            GSUB_CHAIN_CONTEXT => DigestKind::ChainContext,
            _ => return None,
        };
        FirstGlyphDigest::try_build(&header, GSUB_EXTENSION, kind, digest_kind)
    }

    /// Runs all lookups in `stages`, lazily refreshing `state` after any mutating lookup.
    pub(crate) fn run_stage(
        &self, lookups: &[LookupEntry], stages: RangeInclusive<u8>, has_fraction: bool,
        digests: &[FirstGlyphDigest], lig_luts: Option<&GsubLigLuts>, state: &mut GsubRunState,
        gdef: Option<&Gdef<'_>>, ascii_luts: Option<(&[u16; 128], &[u8; 128])>,
        outer: OuterContext<'_>, glyphs: &mut Vec<GlyphInfo>, next_lig_id: &mut u16,
        edits: &mut Vec<BufEdit>, max_len: usize, budget: &mut usize,
    ) -> Result<(), FontError> {
        for &e in lookups {
            if !stages.contains(&e.stage)
                || (!has_fraction && e.feat_mask != 0 && (e.feat_mask & !MASK_FRAC_ALL) == 0)
            {
                continue;
            }
            if glyphs.is_empty() || *budget == 0 {
                break;
            }
            state.ensure_fresh(glyphs, gdef, ascii_luts, lig_luts.is_some());
            let digest = (e.digest != NO_DIGEST).then(|| digests.get(e.digest as usize)).flatten();
            let lig_lut = lig_luts.and_then(|luts| luts.get(e.index));
            if self.apply_lookup_inner(
                e.index, e.value, e.only_rtlm, e.mask, e.feat_mask, digest, Some(state), lig_lut,
                gdef, outer, glyphs, next_lig_id, edits, max_len, budget,
            )? {
                state.mark_dirty();
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn apply_lookup(
        &self, lookup_idx: u16, alt_value: u32, only_rtlm: bool, lookup_mask: u32, feat_mask: u64,
        digest: Option<&FirstGlyphDigest>, gdef: Option<&Gdef<'_>>, outer: OuterContext<'_>,
        glyphs: &mut Vec<GlyphInfo>, next_lig_id: &mut u16, edits: &mut Vec<BufEdit>,
        max_len: usize, budget: &mut usize,
    ) -> Result<(), FontError> {
        self.apply_lookup_inner(
            lookup_idx, alt_value, only_rtlm, lookup_mask, feat_mask, digest, None, None, gdef,
            outer, glyphs, next_lig_id, edits, max_len, budget,
        )?;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn apply_lookup_fast(
        &self, lookup_idx: u16, alt_value: u32, only_rtlm: bool, lookup_mask: u32, feat_mask: u64,
        digest: Option<&FirstGlyphDigest>, state: Option<&GsubRunState>,
        lig_lut: Option<&LigLookupLut>, gdef: Option<&Gdef<'_>>, outer: OuterContext<'_>,
        glyphs: &mut Vec<GlyphInfo>, next_lig_id: &mut u16, edits: &mut Vec<BufEdit>,
        max_len: usize, budget: &mut usize,
    ) -> Result<bool, FontError> {
        self.apply_lookup_inner(
            lookup_idx, alt_value, only_rtlm, lookup_mask, feat_mask, digest, state, lig_lut, gdef,
            outer, glyphs, next_lig_id, edits, max_len, budget,
        )
    }

    fn apply_lookup_inner(
        &self, lookup_idx: u16, alt_value: u32, only_rtlm: bool, lookup_mask: u32, feat_mask: u64,
        digest: Option<&FirstGlyphDigest>, state: Option<&GsubRunState>,
        lig_lut: Option<&LigLookupLut>, gdef: Option<&Gdef<'_>>, outer: OuterContext<'_>,
        glyphs: &mut Vec<GlyphInfo>, next_lig_id: &mut u16, edits: &mut Vec<BufEdit>,
        max_len: usize, budget: &mut usize,
    ) -> Result<bool, FontError> {
        let Some(header) = self.layout.lookup(lookup_idx) else { return Ok(false) };
        if header.subtable_count == 0 || glyphs.is_empty() || *budget == 0 {
            return Ok(false);
        }
        let Some(lookup_kind) = resolve_lookup_kind(&header) else { return Ok(false) };
        let cached_marks = state.and_then(GsubRunState::cached_marks);
        let mut env = SubEnv {
            alt_value, gdef, cached_marks, mutated: false, outer, glyphs, next_lig_id, edits,
            max_len, budget,
        };
        if lookup_kind == GSUB_REVERSE_CHAIN {
            let mut pos = env.glyphs.len();
            while pos > 0 && *env.budget > 0 {
                pos -= 1;
                if skip_slot(
                    &env.glyphs[pos], only_rtlm, lookup_mask, feat_mask, env.gdef, &header,
                    env.cached_marks,
                ) {
                    continue;
                }
                let filter = ContextFilter {
                    mask: lookup_mask, feat_mask, syllable: env.glyphs[pos].syllable,
                };
                let limit = env.glyphs.len();
                let _ = self.apply_at(&header, lookup_kind, filter, pos, limit, 0, &mut env)?;
            }
            return Ok(env.mutated);
        }

        let no_slot_skip = !only_rtlm
            && lookup_mask == 0
            && feat_mask == 0
            && header.skips_none(env.gdef.is_some(), cached_marks.unwrap_or(true));
        if let (Some(d), Some(st)) = (digest, state)
            && !st.digest().intersects(d)
            && env.glyphs.len().saturating_sub(1) <= u32::MAX as usize
        {
            let per_sub = if matches!(lookup_kind, GSUB_SINGLE | GSUB_LIGATURE) { 1 } else { 2 };
            let eligible = if no_slot_skip {
                env.glyphs.len()
            } else {
                env.glyphs
                    .iter()
                    .filter(|g| {
                        !skip_slot(
                            g, only_rtlm, lookup_mask, feat_mask, env.gdef, &header, cached_marks,
                        )
                    })
                    .count()
            };
            let cost = usize::from(header.subtable_count)
                .saturating_mul(per_sub)
                .saturating_mul(eligible);
            *env.budget = env.budget.saturating_sub(cost);
            return Ok(false);
        }
        if lookup_kind == GSUB_LIGATURE
            && let Some(lut) = lig_lut
            && (env.glyphs.len() < 2
                || state.and_then(GsubRunState::lig_mask).is_some_and(
                    |(run_lo, has_high, hi_digest)| {
                        !lut.comp1_may_intersect(run_lo, has_high, hi_digest)
                    },
                ))
            && try_charge_lig_run_miss(
                env.glyphs, lut, no_slot_skip, only_rtlm, lookup_mask, feat_mask, env.gdef,
                &header, cached_marks, env.budget,
            )
        {
            return Ok(false);
        }

        let mut pos = 0usize;
        while pos < env.glyphs.len() && *env.budget > 0 {
            if skip_slot(
                &env.glyphs[pos], only_rtlm, lookup_mask, feat_mask, env.gdef, &header,
                env.cached_marks,
            ) {
                pos += 1;
                continue;
            }
            if pos <= u32::MAX as usize
                && digest.is_some_and(|d| !d.may_contain(env.glyphs[pos].gid))
            {
                // `lookup_kind` is already unwrapped through `GSUB_EXTENSION`; direct lookups
                // charge 1 budget unit per subtable in `apply_at` on a coverage miss, while
                // format-3 contextual lookups charge 2 (outer loop + matcher).
                let per_subtable =
                    if matches!(lookup_kind, GSUB_SINGLE | GSUB_LIGATURE) { 1 } else { 2 };
                *env.budget = env
                    .budget
                    .saturating_sub(usize::from(header.subtable_count).saturating_mul(per_subtable));
                pos += 1;
                continue;
            }
            let filter = ContextFilter {
                mask: lookup_mask, feat_mask, syllable: env.glyphs[pos].syllable,
            };
            let prev_len = env.glyphs.len();
            if lookup_kind == GSUB_LIGATURE && let Some(lut) = lig_lut {
                let gid = env.glyphs[pos].gid;
                if !lut.cov_may_contain(gid) {
                    *env.budget = env.budget.saturating_sub(usize::from(header.subtable_count));
                    pos += 1;
                    continue;
                }
                let next_ok = next_glyph_opt(
                    env.glyphs, pos, prev_len, env.gdef, &header, env.cached_marks,
                )
                .is_some_and(|next| {
                    filter.matches(env.glyphs[next])
                        && lut.comp1_may_contain(env.glyphs[next].gid)
                });
                if !next_ok && let Some(cost) = lut.exact_miss_cost(gid) {
                    *env.budget = env.budget.saturating_sub(cost);
                    pos += 1;
                    continue;
                }
            }
            let next = self
                .apply_at(&header, lookup_kind, filter, pos, prev_len, 0, &mut env)?
                .unwrap_or(pos + 1);
            pos = if env.glyphs.len() >= prev_len { next.max(pos + 1) } else { next };
        }
        Ok(env.mutated)
    }

    fn apply_at(
        &self,
        header: &LookupHeader<'a>,
        lookup_kind: u16,
        mut filter: ContextFilter,
        pos: usize,
        limit: usize,
        depth: usize,
        env: &mut SubEnv<'_, '_>,
    ) -> Result<Option<usize>, FontError> {
        if depth >= MAX_NESTING_DEPTH || pos >= env.glyphs.len() || pos >= limit || *env.budget == 0
        {
            return Ok(None);
        }
        if filter.syllable == 0 {
            filter.syllable = env.glyphs[pos].syllable;
        }
        if !filter.matches(env.glyphs[pos]) {
            return Ok(None);
        }
        for s in 0..header.subtable_count as usize {
            if *env.budget == 0 {
                return Ok(None);
            }
            *env.budget = env.budget.saturating_sub(1);
            let Some((kind, sub)) = header.subtable(s, GSUB_EXTENSION) else {
                continue;
            };
            if kind != lookup_kind {
                continue;
            }
            let track = depth > 0;
            let result = match kind {
                GSUB_SINGLE => apply_single(sub, env.glyphs, pos),
                GSUB_MULTIPLE => apply_multiple(
                    sub,
                    env.glyphs,
                    pos,
                    env.max_len,
                    track.then_some(&mut *env.edits),
                )?,
                GSUB_ALTERNATE => apply_alternate(sub, env.glyphs, pos, env.alt_value),
                GSUB_LIGATURE => apply_ligature(
                    sub,
                    env.glyphs,
                    pos,
                    limit,
                    filter,
                    env.gdef,
                    header,
                    env.cached_marks,
                    env.next_lig_id,
                    track.then_some(&mut *env.edits),
                    env.budget,
                )?,
                GSUB_CONTEXT | GSUB_CHAIN_CONTEXT => {
                    let matched = if kind == GSUB_CONTEXT {
                        match_context_budgeted(
                            sub, env.glyphs, pos, limit, filter, env.gdef, header, env.budget,
                        )
                    } else {
                        match_chain_context_budgeted(
                            sub, env.glyphs, env.outer, pos, limit, filter, env.gdef, header,
                            env.budget,
                        )
                    };
                    if let Some(m) = matched {
                        Some(self.apply_context_records(m, filter, depth, env)?)
                    } else {
                        None
                    }
                }
                // Reverse chaining lookups cannot be nested per OpenType spec and HarfBuzz.
                GSUB_REVERSE_CHAIN if depth == 0 => {
                    apply_reverse_chain(
                        sub, env.glyphs, env.outer, pos, filter.syllable, env.gdef, header,
                    )
                }
                _ => None,
            };
            if result.is_some() {
                if !matches!(kind, GSUB_CONTEXT | GSUB_CHAIN_CONTEXT) {
                    env.mutated = true;
                    env.cached_marks = None;
                }
                return Ok(result);
            }
        }
        Ok(None)
    }

    fn apply_context_records(
        &self,
        mut matched: ContextMatch<'a>,
        filter: ContextFilter,
        depth: usize,
        env: &mut SubEnv<'_, '_>,
    ) -> Result<usize, FontError> {
        if depth == 0 {
            env.edits.clear();
        }
        let mut span_end = matched.match_end;
        for i in 0..matched.count {
            if *env.budget == 0 {
                break;
            }
            // Charge every attempted record before validation so malformed records stay bounded.
            *env.budget -= 1;
            let (Some(seq_idx), Some(lookup_idx)) = (
                u16_at(matched.records, i * 4).map(|v| v as usize),
                u16_at(matched.records, i * 4 + 2),
            ) else {
                break;
            };
            if seq_idx >= matched.match_count {
                continue;
            }
            let target = matched.positions[seq_idx] as usize;
            if target >= env.glyphs.len() || target >= span_end {
                continue;
            }
            let Some(inner) = self.layout.lookup(lookup_idx) else {
                continue;
            };
            if !filter.matches(env.glyphs[target])
                || should_skip_opt(&inner, env.gdef, &env.glyphs[target], env.cached_marks)
            {
                continue;
            }
            let Some(inner_kind) = resolve_lookup_kind(&inner) else {
                continue;
            };
            let edit_mark = env.edits.len();
            if self
                .apply_at(&inner, inner_kind, filter, target, span_end, depth + 1, env)?
                .is_none()
            {
                continue;
            }
            let mut overflowed = false;
            for ei in edit_mark..env.edits.len() {
                let edit = env.edits[ei];
                if overflowed {
                    adjust_span_end(&mut span_end, edit);
                } else if !matched.apply_edit(&mut span_end, edit) {
                    overflowed = true;
                }
            }
            if overflowed {
                break;
            }
        }
        if depth == 0 {
            env.edits.clear();
        }
        // When the entire matched span was deleted, stay at `pos` for the shifted glyph.
        Ok(span_end.min(env.glyphs.len()))
    }
}

#[inline]
fn resolve_lookup_kind(header: &LookupHeader<'_>) -> Option<u16> {
    (0..header.subtable_count as usize)
        .take(64)
        .find_map(|s| header.subtable(s, GSUB_EXTENSION).map(|(kind, _)| kind))
}

struct SubEnv<'a, 'b> {
    alt_value: u32,
    gdef: Option<&'a Gdef<'b>>,
    cached_marks: Option<bool>,
    mutated: bool,
    outer: OuterContext<'a>,
    glyphs: &'a mut Vec<GlyphInfo>,
    next_lig_id: &'a mut u16,
    edits: &'a mut Vec<BufEdit>,
    max_len: usize,
    budget: &'a mut usize,
}

fn apply_single(sub: &[u8], glyphs: &mut [GlyphInfo], pos: usize) -> Option<usize> {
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
    glyphs[pos].substituted = true;
    Some(pos + 1)
}

fn apply_multiple(
    sub: &[u8],
    glyphs: &mut Vec<GlyphInfo>,
    pos: usize,
    max_len: usize,
    edits: Option<&mut Vec<BufEdit>>,
) -> Result<Option<usize>, FontError> {
    let Some(seq) = format1_set(sub, glyphs[pos].gid) else {
        return Ok(None);
    };
    let Some(count) = u16_at(seq, 0).map(|c| c as usize) else {
        return Ok(None);
    };
    let Some(gids_bytes) = count.checked_mul(2).and_then(|n| slice_at(seq, 2, n)) else {
        return Ok(None);
    };
    if count == 0 {
        let cluster = glyphs[pos].cluster;
        let survives = (pos > 0 && glyphs[pos - 1].cluster == cluster)
            || (pos + 1 < glyphs.len() && glyphs[pos + 1].cluster == cluster);
        if !survives {
            if pos > 0 {
                merge_cluster_range(glyphs, pos - 1, pos + 1);
            } else if pos + 1 < glyphs.len() {
                merge_cluster_range(glyphs, pos, pos + 2);
            }
        }
        if let Some(edits) = edits {
            let idx = u32::try_from(pos).map_err(|_| FontError::Overflow)?;
            edits.try_reserve(1).map_err(|_| FontError::OutOfMemory)?;
            edits.push(BufEdit::Remove(idx));
        }
        glyphs.remove(pos);
        return Ok(Some(pos));
    }
    let extra = count - 1;
    let new_len = glyphs
        .len()
        .checked_add(extra)
        .ok_or(FontError::ExpansionLimitExceeded)?;
    if new_len > max_len {
        return Err(FontError::ExpansionLimitExceeded);
    }
    let template = glyphs[pos];
    if extra > 0 {
        try_reserve(glyphs, extra)?;
        if let Some(edits) = edits {
            let at = u32::try_from(pos + 1).map_err(|_| FontError::Overflow)?;
            let count_u32 = u32::try_from(extra).map_err(|_| FontError::Overflow)?;
            edits.try_reserve(1).map_err(|_| FontError::OutOfMemory)?;
            edits.push(BufEdit::Insert {
                at,
                count: count_u32,
            });
        }
        glyphs.splice(pos + 1..pos + 1, core::iter::repeat_n(template, extra));
    }
    for i in 0..count {
        if let Some(raw) = u16_at(gids_bytes, i * 2) {
            let slot = &mut glyphs[pos + i];
            (slot.gid, slot.cluster, slot.substituted) = (GlyphId(raw), template.cluster, true);
            if extra > 0 && template.lig_id == 0 {
                slot.lig_comp = i.min(u8::MAX as usize) as u8;
            }
        }
    }
    Ok(Some(pos + count))
}

fn apply_alternate(
    sub: &[u8],
    glyphs: &mut [GlyphInfo],
    pos: usize,
    alt_value: u32,
) -> Option<usize> {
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
    glyphs[pos].substituted = true;
    Some(pos + 1)
}

fn apply_ligature(
    sub: &[u8],
    glyphs: &mut Vec<GlyphInfo>,
    pos: usize,
    limit: usize,
    filter: ContextFilter,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
    cached_marks: Option<bool>,
    next_lig_id: &mut u16,
    edits: Option<&mut Vec<BufEdit>>,
    budget: &mut usize,
) -> Result<Option<usize>, FontError> {
    let Some(set) = format1_set(sub, glyphs[pos].gid) else {
        return Ok(None);
    };
    let Some(lig_count) = u16_at(set, 0).map(|c| c as usize) else {
        return Ok(None);
    };
    if lig_count == 0 {
        return Ok(None);
    }
    let Some(first_next) = next_glyph_opt(glyphs, pos, limit, gdef, header, cached_marks)
        .filter(|&next| filter.matches(glyphs[next]))
    else {
        *budget = budget.saturating_sub(lig_count);
        return Ok(None);
    };
    let first_next_gid = glyphs[first_next].gid.0;

    for i in 0..lig_count {
        if *budget == 0 {
            return Ok(None);
        }
        *budget = budget.saturating_sub(1);
        let Some(lig) = u16_at(set, 2 + i * 2).and_then(|o| tail_at(set, o as usize)) else {
            continue;
        };
        let (Some(lig_gid), Some(comp_count)) =
            (u16_at(lig, 0), u16_at(lig, 2).map(|c| c as usize))
        else {
            continue;
        };
        if comp_count < 2 || comp_count > MAX_CONTEXT_LENGTH {
            continue;
        }
        let Some(comps) = (comp_count - 1)
            .checked_mul(2)
            .and_then(|n| slice_at(lig, 4, n))
        else {
            continue;
        };
        if u16_at(comps, 0) != Some(first_next_gid) {
            continue;
        }
        let mut matched_indices = [0usize; MAX_CONTEXT_LENGTH];
        matched_indices[0] = pos;
        matched_indices[1] = first_next;
        let mut cur = first_next;
        let mut ok = true;
        for c in 2..comp_count {
            let Some(next) = next_glyph_opt(glyphs, cur, limit, gdef, header, cached_marks) else {
                ok = false;
                break;
            };
            if u16_at(comps, (c - 1) * 2) != Some(glyphs[next].gid.0)
                || !filter.matches(glyphs[next])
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
        merge_cluster_range(glyphs, pos, span_last + 1);
        let min_cluster = glyphs[pos].cluster;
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
            let count = if is_lig {
                g.lig_num_comps.max(1) as usize
            } else {
                1
            };
            total_comps = total_comps.saturating_add(count);
            comp_ends[c] = total_comps;
        }
        let consumed_slice = &consumed[..num_consumed];
        // Tag intervening skipped glyphs (marks) and remap marks belonging to consumed ligatures.
        for c in 0..comp_count - 1 {
            let comp_tag = comp_ends[c].min(u8::MAX as usize) as u8;
            for g in &mut glyphs[matched_indices[c] + 1..matched_indices[c + 1]] {
                if !remap_lig_mark(g, consumed_slice, lig_id) && g.lig_id == 0 {
                    (g.lig_id, g.lig_comp) = (lig_id, comp_tag);
                }
                g.cluster = min_cluster;
            }
        }
        // Remap trailing marks immediately following `span_last` that belonged to a consumed ligature.
        if !consumed_slice.is_empty() {
            for g in &mut glyphs[span_last + 1..] {
                if !remap_lig_mark(g, consumed_slice, lig_id)
                    && gdef.is_none_or(|gd| !gd.is_mark(g.gid))
                {
                    break;
                }
            }
        }
        if glyphs[pos].indic_pos == indic::POS_PRE_C
            && let Some(&base_idx) = matched_indices[1..comp_count]
                .iter()
                .find(|&&idx| glyphs[idx].indic_pos == indic::POS_BASE_C)
        {
            glyphs[pos].indic_pos = indic::POS_BASE_C;
            glyphs[pos].indic_cat = glyphs[base_idx].indic_cat;
        }
        glyphs[pos].gid = GlyphId(lig_gid);
        glyphs[pos].cluster = min_cluster;
        glyphs[pos].lig_id = lig_id;
        glyphs[pos].lig_comp = 0;
        glyphs[pos].lig_num_comps = total_comps.min(u8::MAX as usize) as u8;
        glyphs[pos].substituted = true;

        if let Some(edits) = edits {
            edits
                .try_reserve(comp_count - 1)
                .map_err(|_| FontError::OutOfMemory)?;
            for &idx in matched_indices[1..comp_count].iter().rev() {
                let raw = u32::try_from(idx).map_err(|_| FontError::Overflow)?;
                edits.push(BufEdit::Remove(raw));
            }
        }
        for &idx in matched_indices[1..comp_count].iter().rev() {
            glyphs.remove(idx);
        }
        return Ok(Some(pos + 1));
    }
    Ok(None)
}

fn apply_reverse_chain(
    sub: &[u8], glyphs: &mut [GlyphInfo], outer: OuterContext<'_>, pos: usize, syllable: u8,
    gdef: Option<&Gdef<'_>>, header: &LookupHeader<'_>,
) -> Option<usize> {
    if u16_at(sub, 0) != Some(1) {
        return None;
    }
    let cov_off = u16_at(sub, 2)? as usize;
    if cov_off == 0 {
        return None;
    }
    let cov = tail_at(sub, cov_off)?;
    let cov_idx = coverage_index(cov, glyphs[pos].gid)?;
    let back_count = u16_at(sub, 4)? as usize;
    if back_count > MAX_CONTEXT_LENGTH {
        return None;
    }
    let back_offs = slice_at(sub, 6, back_count.checked_mul(2)?)?;
    let look_pos = 6 + back_count * 2;
    let look_count = u16_at(sub, look_pos)? as usize;
    if look_count > MAX_CONTEXT_LENGTH {
        return None;
    }
    let look_offs = slice_at(sub, look_pos + 2, look_count.checked_mul(2)?)?;
    let subst_pos = look_pos + 2 + look_count * 2;
    let subst_count = u16_at(sub, subst_pos)? as usize;
    if cov_idx >= subst_count {
        return None;
    }
    let replacement = GlyphId(u16_at(sub, subst_pos + 2 + cov_idx * 2)?);
    if !match_cov_backward(sub, back_offs, back_count, glyphs, outer, pos, syllable, gdef, header)
        || !match_cov_lookahead(
            sub, look_offs, look_count, glyphs, outer, pos, syllable, gdef, header,
        )
    {
        return None;
    }
    glyphs[pos].gid = replacement;
    glyphs[pos].substituted = true;
    Some(pos)
}

fn remap_lig_mark(g: &mut GlyphInfo, consumed: &[(u16, usize)], lig_id: u16) -> bool {
    let Some(&(_, off)) = consumed.iter().find(|&&(id, _)| id == g.lig_id) else {
        return false;
    };
    g.lig_id = lig_id;
    if g.lig_comp > 0 {
        g.lig_comp = off
            .saturating_add(g.lig_comp as usize)
            .min(u8::MAX as usize) as u8;
    }
    true
}

#[inline]
fn try_charge_lig_run_miss(
    glyphs: &[GlyphInfo], lut: &LigLookupLut, no_slot_skip: bool, only_rtlm: bool, mask: u32,
    feat_mask: u64, gdef: Option<&Gdef<'_>>, h: &LookupHeader<'_>, cached_marks: Option<bool>,
    budget: &mut usize,
) -> bool {
    let mut rem = *budget;
    for g in glyphs {
        if !no_slot_skip && skip_slot(g, only_rtlm, mask, feat_mask, gdef, h, cached_marks) {
            continue;
        }
        let Some(cost) = lut.exact_miss_cost(g.gid) else { return false };
        rem = rem.saturating_sub(cost);
        if rem == 0 {
            break;
        }
    }
    *budget = rem;
    true
}

#[inline]
fn skip_slot(
    g: &GlyphInfo,
    only_rtlm: bool,
    mask: u32,
    feat_mask: u64,
    gdef: Option<&Gdef<'_>>,
    h: &LookupHeader<'_>,
    cached_marks: Option<bool>,
) -> bool {
    (only_rtlm && !g.allow_rtlm)
        || (mask != 0 && (g.mask & mask) == 0)
        || (feat_mask != 0 && (g.feat_mask & feat_mask) == 0)
        || should_skip_opt(h, gdef, g, cached_marks)
}

fn format1_set(sub: &[u8], gid: GlyphId) -> Option<&[u8]> {
    if u16_at(sub, 0) != Some(1) {
        return None;
    }
    let cov = tail_at(sub, u16_at(sub, 2)? as usize)?;
    let idx = coverage_index(cov, gid)?;
    if idx >= u16_at(sub, 4)? as usize {
        return None;
    }
    tail_at(sub, u16_at(sub, 6 + idx * 2)? as usize)
}
