use alloc::vec::Vec;

use crate::be::{F2Dot14, tags, tail_at, try_reserve, u16_at};
use crate::error::FontError;
use crate::hvar::ItemVariationStore;
use crate::ot::context::{
    ContextFilter, ContextMatch, OuterContext, match_chain_context_budgeted, match_context_budgeted,
};
use crate::ot::digest::{DigestKind, FirstGlyphDigest, NO_DIGEST};
use crate::ot::gdef::{Gdef, GlyphClass};
use crate::ot::gpos_pair::{
    GposPairLuts, MAX_PAIR_SUBTABLES, PAIR_CACHE_MIN_GLYPHS, PAIR_LUT_MIN_GLYPHS, PairLookupLut,
    ParsedPairSubtable, apply_pair_lookup_cached,
};
use crate::ot::gsub::MAX_NESTING_DEPTH;
use crate::ot::gsub_lig::classify_glyph;
use crate::ot::layout::{
    ATTACH_CURSIVE, ATTACH_MARK, ATTACH_NONE, GlyphInfo, LayoutTable, LookupEntry, LookupHeader,
    coverage_index, lookup_flag, next_glyph, prev_glyph,
};
use crate::ot::shape::Direction;
use crate::ot::value::{
    read_anchor, read_mark_record, read_value_record, reverse_cursive_minor_offset,
    value_record_size,
};

const GPOS_SINGLE: u16 = 1;
pub(super) const GPOS_PAIR: u16 = 2;
const GPOS_CURSIVE: u16 = 3;
const GPOS_MARK_TO_BASE: u16 = 4;
const GPOS_MARK_TO_LIG: u16 = 5;
const GPOS_MARK_TO_MARK: u16 = 6;
const GPOS_CONTEXT: u16 = 7;
const GPOS_CHAIN_CONTEXT: u16 = 8;
pub(super) const GPOS_EXTENSION: u16 = 9;

/// Zero-copy `GPOS` (glyph positioning) table reader supporting lookup types 1 through 9.
#[derive(Clone, Copy, Debug)]
pub struct Gpos<'a> {
    pub(crate) layout: LayoutTable<'a>,
}

impl<'a> Gpos<'a> {
    /// Parses a `GPOS` table (version 1.0 or 1.1) from its raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        Ok(Self {
            layout: LayoutTable::parse(data, tags::GPOS)?,
        })
    }

    /// Returns the number of lookups stored in the table's `LookupList`.
    #[inline]
    pub const fn lookup_count(&self) -> u16 {
        self.layout.lookup_count
    }

    /// Precomputes a conservative first-glyph digest for `lookup_idx`, failing open (`None`) for
    /// mixed, malformed, unsupported, or saturated lookups.
    pub(crate) fn build_digest(&self, lookup_idx: u16) -> Option<FirstGlyphDigest> {
        let header = self.layout.lookup(lookup_idx)?;
        let (kind, _) = header.subtable(0, GPOS_EXTENSION)?;
        let digest_kind = match kind {
            GPOS_SINGLE => DigestKind::Single,
            GPOS_PAIR => DigestKind::Pair,
            GPOS_CURSIVE => DigestKind::Cursive,
            GPOS_MARK_TO_BASE | GPOS_MARK_TO_LIG | GPOS_MARK_TO_MARK => DigestKind::Mark,
            GPOS_CONTEXT => DigestKind::Context,
            GPOS_CHAIN_CONTEXT => DigestKind::ChainContext,
            _ => return None,
        };
        FirstGlyphDigest::try_build(&header, GPOS_EXTENSION, kind, digest_kind)
    }

    /// Caches per-glyph `GDEF` classes and the post-`GSUB` run digest once, then executes all
    /// scheduled `GPOS` lookups using optional per-lookup digests and `PairPos` LUTs.
    pub(crate) fn run_lookups(
        &self, lookups: &[LookupEntry], digests: &[FirstGlyphDigest],
        pair_luts: Option<&GposPairLuts>, direction: Direction, gdef: Option<&Gdef<'_>>,
        ascii_luts: Option<(&[u16; 128], &[u8; 128])>, cached_gdef: Option<bool>,
        outer: OuterContext<'_>, ivs: Option<ItemVariationStore<'_>>, coords: &[F2Dot14],
        prev_non_mark: &mut Vec<u32>, glyphs: &mut [GlyphInfo],
        attach_stack: &mut Vec<(u32, u32, i32)>, budget: &mut usize,
    ) -> Result<(), FontError> {
        prev_non_mark.clear();
        try_reserve(prev_non_mark, glyphs.len())?;
        let mut last_non_mark = u32::MAX;
        let mut run_digest = FirstGlyphDigest::EMPTY;
        let has_marks = if let Some(cached) = cached_gdef {
            for (i, g) in glyphs.iter().enumerate() {
                prev_non_mark.push(last_non_mark);
                let cls = GlyphClass::from_raw(u16::from(g.gdef_class));
                debug_assert_eq!(cls, gdef.map_or(GlyphClass::Unclassified, |gd| gd.glyph_class(g.gid)));
                debug_assert!(cached || cls != GlyphClass::Mark);
                if cls != GlyphClass::Mark && !g.hidden_ignorable {
                    last_non_mark = i as u32;
                }
                run_digest.insert_gid(g.gid);
            }
            cached
        } else {
            let mut marks = false;
            for (i, g) in glyphs.iter_mut().enumerate() {
                prev_non_mark.push(last_non_mark);
                let cls = classify_glyph(g, gdef, ascii_luts);
                g.gdef_class = cls as u8;
                if cls == GlyphClass::Mark {
                    marks = true;
                } else if !g.hidden_ignorable {
                    last_non_mark = i as u32;
                }
                run_digest.insert_gid(g.gid);
            }
            marks
        };
        for &entry in lookups {
            if *budget == 0 {
                break;
            }
            let digest = (entry.digest != NO_DIGEST)
                .then(|| digests.get(entry.digest as usize))
                .flatten();
            let pair_lut = pair_luts.and_then(|luts| luts.get(entry.index));
            self.apply_lookup_inner(
                entry.index, entry.mask, entry.feat_mask, direction, gdef, outer, ivs, coords,
                prev_non_mark, glyphs, attach_stack, budget, Some(has_marks), digest,
                Some(&run_digest), pair_lut,
            );
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn apply_lookup(
        &self, lookup_idx: u16, lookup_mask: u32, feat_mask: u64, direction: Direction,
        gdef: Option<&Gdef<'_>>, outer: OuterContext<'_>, ivs: Option<ItemVariationStore<'_>>,
        coords: &[F2Dot14], prev_non_mark: &[u32], glyphs: &mut [GlyphInfo],
        attach_stack: &mut Vec<(u32, u32, i32)>, budget: &mut usize,
    ) {
        self.apply_lookup_inner(
            lookup_idx, lookup_mask, feat_mask, direction, gdef, outer, ivs, coords, prev_non_mark,
            glyphs, attach_stack, budget, None, None, None, None,
        );
    }

    #[cfg(test)]
    pub(super) fn apply_lookup_fast(
        &self, lookup_idx: u16, lookup_mask: u32, feat_mask: u64, direction: Direction,
        gdef: Option<&Gdef<'_>>, outer: OuterContext<'_>, ivs: Option<ItemVariationStore<'_>>,
        coords: &[F2Dot14], prev_non_mark: &[u32], glyphs: &mut [GlyphInfo],
        attach_stack: &mut Vec<(u32, u32, i32)>, budget: &mut usize, cached_marks: Option<bool>,
        digest: Option<&FirstGlyphDigest>, run_digest: Option<&FirstGlyphDigest>,
        pair_lut: Option<&PairLookupLut>,
    ) {
        self.apply_lookup_inner(
            lookup_idx, lookup_mask, feat_mask, direction, gdef, outer, ivs, coords, prev_non_mark,
            glyphs, attach_stack, budget, cached_marks, digest, run_digest, pair_lut,
        );
    }

    fn apply_lookup_inner(
        &self, lookup_idx: u16, lookup_mask: u32, feat_mask: u64, direction: Direction,
        gdef: Option<&Gdef<'_>>, outer: OuterContext<'_>, ivs: Option<ItemVariationStore<'_>>,
        coords: &[F2Dot14], prev_non_mark: &[u32], glyphs: &mut [GlyphInfo],
        attach_stack: &mut Vec<(u32, u32, i32)>, budget: &mut usize, cached_marks: Option<bool>,
        digest: Option<&FirstGlyphDigest>, run_digest: Option<&FirstGlyphDigest>,
        pair_lut: Option<&PairLookupLut>,
    ) {
        let Some(header) = self.layout.lookup(lookup_idx) else { return };
        if header.subtable_count == 0 || glyphs.is_empty() || *budget == 0 {
            return;
        }
        if let (Some(d), Some(rd)) = (digest, run_digest)
            && !rd.intersects(d)
            && glyphs.len().saturating_sub(1) <= u32::MAX as usize
        {
            let per_sub = miss_cost_per_subtable(&header);
            let eligible = if lookup_mask == 0
                && feat_mask == 0
                && header.skips_none(gdef.is_some(), cached_marks.unwrap_or(true))
            {
                glyphs.len()
            } else {
                glyphs.iter().filter(|g| {
                    !should_skip_slot(g, lookup_mask, feat_mask, gdef, &header, cached_marks)
                }).count()
            };
            let cost = usize::from(header.subtable_count)
                .saturating_mul(per_sub)
                .saturating_mul(eligible);
            *budget = budget.saturating_sub(cost);
            return;
        }
        let min_glyphs = if pair_lut.is_some() { PAIR_LUT_MIN_GLYPHS } else { PAIR_CACHE_MIN_GLYPHS };
        if (header.lookup_type == GPOS_PAIR || header.lookup_type == GPOS_EXTENSION)
            && usize::from(header.subtable_count) <= MAX_PAIR_SUBTABLES
            && glyphs.len() >= min_glyphs
            && apply_pair_lookup_cached(
                &header, lookup_mask, feat_mask, gdef, cached_marks, pair_lut, ivs, coords, glyphs,
                budget,
            )
        {
            return;
        }
        self.apply_lookup_generic(
            &header, lookup_mask, feat_mask, direction, gdef, outer, ivs, coords, prev_non_mark,
            glyphs, attach_stack, budget, digest, cached_marks,
        );
    }

    #[cfg(test)]
    pub(super) fn apply_lookup_uncached(
        &self,
        lookup_idx: u16,
        lookup_mask: u32,
        feat_mask: u64,
        direction: Direction,
        gdef: Option<&Gdef<'_>>,
        outer: OuterContext<'_>,
        ivs: Option<ItemVariationStore<'_>>,
        coords: &[F2Dot14],
        prev_non_mark: &[u32],
        glyphs: &mut [GlyphInfo],
        attach_stack: &mut Vec<(u32, u32, i32)>,
        budget: &mut usize,
    ) {
        let Some(header) = self.layout.lookup(lookup_idx) else {
            return;
        };
        if header.subtable_count == 0 || glyphs.is_empty() || *budget == 0 {
            return;
        }
        self.apply_lookup_generic(
            &header,
            lookup_mask,
            feat_mask,
            direction,
            gdef,
            outer,
            ivs,
            coords,
            prev_non_mark,
            glyphs,
            attach_stack,
            budget,
            None,
            None,
        );
    }

    fn apply_lookup_generic(
        &self, header: &LookupHeader<'a>, lookup_mask: u32, feat_mask: u64, direction: Direction,
        gdef: Option<&Gdef<'_>>, outer: OuterContext<'_>, ivs: Option<ItemVariationStore<'_>>,
        coords: &[F2Dot14], prev_non_mark: &[u32], glyphs: &mut [GlyphInfo],
        attach_stack: &mut Vec<(u32, u32, i32)>, budget: &mut usize,
        digest: Option<&FirstGlyphDigest>, cached_marks: Option<bool>,
    ) {
        let per_sub = if digest.is_some() { miss_cost_per_subtable(header) } else { 0 };
        let mut pos = 0usize;
        while pos < glyphs.len() && *budget > 0 {
            if should_skip_slot(&glyphs[pos], lookup_mask, feat_mask, gdef, header, cached_marks) {
                pos += 1;
                continue;
            }
            if pos <= u32::MAX as usize && digest.is_some_and(|d| !d.may_contain(glyphs[pos].gid)) {
                *budget = budget.saturating_sub(usize::from(header.subtable_count).saturating_mul(per_sub));
                pos += 1;
                continue;
            }
            if glyphs.len() < 2
                && matches!(
                    header.lookup_type,
                    GPOS_PAIR | GPOS_CURSIVE | GPOS_MARK_TO_BASE | GPOS_MARK_TO_LIG | GPOS_MARK_TO_MARK
                )
            {
                *budget = budget.saturating_sub(header.subtable_count as usize);
                return;
            }
            // Per-syllable matching applies only to GSUB (matches HarfBuzz); allow cross-syllable GPOS.
            let filter = ContextFilter { mask: lookup_mask, feat_mask, syllable: 0 };
            if let Some(next) = self.apply_at(
                header, filter, pos, glyphs.len(), direction, gdef, cached_marks, outer, ivs,
                coords, prev_non_mark, glyphs, attach_stack, budget, 0,
            ) {
                pos = next.max(pos + 1);
            } else {
                pos += 1;
            }
        }
    }

    fn apply_at(
        &self, header: &LookupHeader<'a>, filter: ContextFilter, pos: usize, limit: usize,
        direction: Direction, gdef: Option<&Gdef<'_>>, cached_marks: Option<bool>,
        outer: OuterContext<'_>, ivs: Option<ItemVariationStore<'_>>, coords: &[F2Dot14],
        prev_non_mark: &[u32], glyphs: &mut [GlyphInfo], attach_stack: &mut Vec<(u32, u32, i32)>,
        budget: &mut usize, depth: usize,
    ) -> Option<usize> {
        if depth >= MAX_NESTING_DEPTH || pos >= glyphs.len() || pos >= limit || *budget == 0 {
            return None;
        }
        if !filter.matches(glyphs[pos]) {
            return None;
        }
        for s in 0..header.subtable_count as usize {
            if *budget == 0 {
                break;
            }
            // Charge every attempted subtable so aliased or non-matching subtable lists stay bounded.
            *budget = budget.saturating_sub(1);
            let Some((kind, sub)) = header.subtable(s, GPOS_EXTENSION) else {
                continue;
            };
            let next = match kind {
                GPOS_SINGLE => apply_single(sub, pos, ivs, coords, glyphs),
                GPOS_PAIR | GPOS_CURSIVE | GPOS_MARK_TO_BASE | GPOS_MARK_TO_LIG | GPOS_MARK_TO_MARK
                    if glyphs.len() < 2 => None,
                GPOS_PAIR => apply_pair(sub, pos, limit, filter.feat_mask, gdef, cached_marks, header, ivs, coords, glyphs),
                GPOS_CURSIVE => apply_cursive(
                    sub,
                    pos,
                    limit,
                    direction,
                    gdef,
                    header,
                    ivs,
                    coords,
                    glyphs,
                    attach_stack,
                    budget,
                ),
                GPOS_MARK_TO_BASE => {
                    apply_mark_to_base(sub, pos, gdef, ivs, coords, prev_non_mark, glyphs)
                }
                GPOS_MARK_TO_LIG => {
                    apply_mark_to_lig(sub, pos, gdef, ivs, coords, prev_non_mark, glyphs)
                }
                GPOS_MARK_TO_MARK => {
                    apply_mark_to_mark(sub, pos, gdef, header, ivs, coords, glyphs)
                }
                GPOS_CONTEXT | GPOS_CHAIN_CONTEXT => {
                    let matched = if kind == GPOS_CONTEXT {
                        match_context_budgeted(
                            sub, glyphs, pos, limit, filter, gdef, header, budget,
                        )
                    } else {
                        match_chain_context_budgeted(
                            sub, glyphs, outer, pos, limit, filter, gdef, header, budget,
                        )
                    };
                    matched.map(|m| {
                        self.apply_context(
                            m, filter, direction, gdef, cached_marks, outer, ivs, coords,
                            prev_non_mark, glyphs, attach_stack, budget, depth,
                        )
                    })
                }
                _ => None,
            };
            if next.is_some() {
                return next;
            }
        }
        None
    }

    fn apply_context(
        &self, matched: ContextMatch<'a>, filter: ContextFilter, direction: Direction,
        gdef: Option<&Gdef<'_>>, cached_marks: Option<bool>, outer: OuterContext<'_>,
        ivs: Option<ItemVariationStore<'_>>, coords: &[F2Dot14], prev_non_mark: &[u32],
        glyphs: &mut [GlyphInfo], attach_stack: &mut Vec<(u32, u32, i32)>, budget: &mut usize,
        depth: usize,
    ) -> usize {
        for i in 0..matched.count {
            if *budget == 0 {
                break;
            }
            // Charge every attempted record before validation so malformed records stay bounded.
            *budget -= 1;
            let Some(seq_idx) = u16_at(matched.records, i * 4).map(|v| v as usize) else {
                break;
            };
            let Some(lookup_idx) = u16_at(matched.records, i * 4 + 2) else {
                break;
            };
            if seq_idx >= matched.match_count {
                continue;
            }
            let target = matched.positions[seq_idx] as usize;
            let Some(inner) = self.layout.lookup(lookup_idx) else {
                continue;
            };
            if target >= glyphs.len()
                || target >= matched.match_end
                || !filter.matches(glyphs[target])
                || should_skip_opt(&inner, gdef, &glyphs[target], cached_marks)
            {
                continue;
            }
            let _ = self.apply_at(
                &inner, filter, target, matched.match_end, direction, gdef, cached_marks, outer,
                ivs, coords, prev_non_mark, glyphs, attach_stack, budget, depth + 1,
            );
        }
        matched.match_end
    }
}

fn apply_single(
    sub: &[u8],
    pos: usize,
    ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
    glyphs: &mut [GlyphInfo],
) -> Option<usize> {
    let format = u16_at(sub, 0)?;
    let cov = tail_at(sub, u16_at(sub, 2)? as usize)?;
    let cov_idx = coverage_index(cov, glyphs[pos].gid)?;
    let vf = u16_at(sub, 4)?;
    let sz = value_record_size(vf);
    let rec_off = match format {
        1 => 6usize,
        2 => {
            if cov_idx >= u16_at(sub, 6)? as usize {
                return None;
            }
            8usize.checked_add(cov_idx.checked_mul(sz)?)?
        }
        _ => return None,
    };
    if rec_off.checked_add(sz)? > sub.len() {
        return None;
    }
    read_value_record(sub, sub, rec_off, vf, ivs, coords).apply(&mut glyphs[pos]);
    Some(pos + 1)
}

fn apply_pair(
    sub: &[u8], pos: usize, limit: usize, feat_mask: u64, gdef: Option<&Gdef<'_>>,
    cached_marks: Option<bool>, header: &LookupHeader<'_>, ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14], glyphs: &mut [GlyphInfo],
) -> Option<usize> {
    let second = next_glyph_opt(glyphs, pos, limit, gdef, header, cached_marks)?;
    if feat_mask != 0 && (glyphs[second].feat_mask & feat_mask) == 0 {
        return None;
    }
    let parsed = ParsedPairSubtable::parse(sub)?;
    let (d1, d2, vf2) = parsed.eval(glyphs[pos].gid, glyphs[second].gid, ivs, coords)?;
    d1.apply(&mut glyphs[pos]);
    d2.apply(&mut glyphs[second]);
    Some(if vf2 != 0 { second + 1 } else { pos + 1 })
}

fn read_cursive_pair(
    sub: &[u8],
    pos: usize,
    limit: usize,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
    ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
    glyphs: &[GlyphInfo],
) -> Option<(usize, (f32, f32), (f32, f32))> {
    if u16_at(sub, 0) != Some(1) {
        return None;
    }
    let second = next_glyph(glyphs, pos, limit, gdef, header)?;
    let cov = tail_at(sub, u16_at(sub, 2)? as usize)?;
    let count = u16_at(sub, 4)? as usize;
    let idx1 = coverage_index(cov, glyphs[pos].gid)?;
    let idx2 = coverage_index(cov, glyphs[second].gid)?;
    if idx1 >= count || idx2 >= count {
        return None;
    }
    let exit = read_anchor(sub, u16_at(sub, 6 + idx1 * 4 + 2)?, ivs, coords)?;
    let entry = read_anchor(sub, u16_at(sub, 6 + idx2 * 4)?, ivs, coords)?;
    Some((second, exit, entry))
}

fn apply_cursive(
    sub: &[u8],
    pos: usize,
    limit: usize,
    direction: Direction,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
    ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
    glyphs: &mut [GlyphInfo],
    attach_stack: &mut Vec<(u32, u32, i32)>,
    budget: &mut usize,
) -> Option<usize> {
    let Some((second, exit, entry)) =
        read_cursive_pair(sub, pos, limit, gdef, header, ivs, coords, glyphs)
    else {
        return None;
    };

    // Horizontal advance/offset adjustment matches HarfBuzz `CursivePosFormat1::apply`.
    match direction {
        Direction::Ltr => {
            glyphs[pos].x_advance = exit.0 + glyphs[pos].x_offset;
            let d = entry.0 + glyphs[second].x_offset;
            glyphs[second].x_advance -= d;
            glyphs[second].x_offset -= d;
        }
        Direction::Rtl => {
            let d = exit.0 + glyphs[pos].x_offset;
            glyphs[pos].x_advance -= d;
            glyphs[pos].x_offset -= d;
            glyphs[second].x_advance = entry.0 + glyphs[second].x_offset;
        }
    }

    // Cross-axis attachment: `RIGHT_TO_LEFT` keeps the later glyph as baseline parent.
    let (mut child, mut parent) = (pos, second);
    let mut y_offset = entry.1 - exit.1;
    if (header.flag & lookup_flag::RIGHT_TO_LEFT) == 0 {
        core::mem::swap(&mut child, &mut parent);
        y_offset = -y_offset;
    }
    if reverse_cursive_minor_offset(glyphs, child, parent, attach_stack, budget) {
        let chain = parent as i32 - child as i32;
        glyphs[child].attach_type = ATTACH_CURSIVE;
        glyphs[child].attach_chain = chain;
        glyphs[child].y_offset = y_offset;
        if glyphs[parent].attach_type == ATTACH_CURSIVE && glyphs[parent].attach_chain == -chain {
            glyphs[parent].attach_type = ATTACH_NONE;
            glyphs[parent].attach_chain = 0;
            glyphs[parent].y_offset = 0.0;
        }
    }
    Some(pos + 1)
}

#[inline]
fn find_preceding_base(
    glyphs: &[GlyphInfo],
    prev_non_mark: &[u32],
    pos: usize,
    gdef: Option<&Gdef<'_>>,
    want: GlyphClass,
) -> Option<usize> {
    let raw = *prev_non_mark.get(pos)?;
    if raw == u32::MAX {
        return None;
    }
    let i = raw as usize;
    let gid = glyphs.get(i)?.gid;
    let cls = gdef.map_or(GlyphClass::Unclassified, |g| g.glyph_class(gid));
    (cls == want || cls == GlyphClass::Unclassified).then_some(i)
}

fn attach_mark(
    glyphs: &mut [GlyphInfo],
    mark_idx: usize,
    base_idx: usize,
    base: (f32, f32),
    mark: (f32, f32),
) {
    glyphs[mark_idx].x_offset = base.0 - mark.0;
    glyphs[mark_idx].y_offset = base.1 - mark.1;
    glyphs[mark_idx].attach_type = ATTACH_MARK;
    glyphs[mark_idx].attach_chain = base_idx as i32 - mark_idx as i32;
}

fn apply_mark_to_base(
    sub: &[u8],
    pos: usize,
    gdef: Option<&Gdef<'_>>,
    ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
    prev_non_mark: &[u32],
    glyphs: &mut [GlyphInfo],
) -> Option<usize> {
    if u16_at(sub, 0) != Some(1) {
        return None;
    }
    let mark_idx = coverage_index(tail_at(sub, u16_at(sub, 2)? as usize)?, glyphs[pos].gid)?;
    let base_pos = find_preceding_base(glyphs, prev_non_mark, pos, gdef, GlyphClass::Base)?;
    let base_idx = coverage_index(
        tail_at(sub, u16_at(sub, 4)? as usize)?,
        glyphs[base_pos].gid,
    )?;
    let class_count = u16_at(sub, 6)? as usize;
    let mark_array = tail_at(sub, u16_at(sub, 8)? as usize)?;
    let base_array = tail_at(sub, u16_at(sub, 10)? as usize)?;
    let (mark_class, mark_anchor) = read_mark_record(mark_array, mark_idx, ivs, coords)?;
    if mark_class >= class_count || base_idx >= u16_at(base_array, 0)? as usize {
        return None;
    }
    let off = 2usize.checked_add(
        base_idx
            .checked_mul(class_count)?
            .checked_add(mark_class)?
            .checked_mul(2)?,
    )?;
    let base_anchor = read_anchor(base_array, u16_at(base_array, off)?, ivs, coords)?;
    attach_mark(glyphs, pos, base_pos, base_anchor, mark_anchor);
    Some(pos + 1)
}

fn apply_mark_to_lig(
    sub: &[u8],
    pos: usize,
    gdef: Option<&Gdef<'_>>,
    ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
    prev_non_mark: &[u32],
    glyphs: &mut [GlyphInfo],
) -> Option<usize> {
    if u16_at(sub, 0) != Some(1) {
        return None;
    }
    let mark_idx = coverage_index(tail_at(sub, u16_at(sub, 2)? as usize)?, glyphs[pos].gid)?;
    let lig_pos = find_preceding_base(glyphs, prev_non_mark, pos, gdef, GlyphClass::Ligature)?;
    let lig_idx = coverage_index(tail_at(sub, u16_at(sub, 4)? as usize)?, glyphs[lig_pos].gid)?;
    let class_count = u16_at(sub, 6)? as usize;
    let mark_array = tail_at(sub, u16_at(sub, 8)? as usize)?;
    let lig_array = tail_at(sub, u16_at(sub, 10)? as usize)?;
    let (mark_class, mark_anchor) = read_mark_record(mark_array, mark_idx, ivs, coords)?;
    if mark_class >= class_count || lig_idx >= u16_at(lig_array, 0)? as usize {
        return None;
    }
    let attach = tail_at(lig_array, u16_at(lig_array, 2 + lig_idx * 2)? as usize)?;
    let comp_count = u16_at(attach, 0)? as usize;
    if comp_count == 0 {
        return None;
    }
    let (mark, lig) = (glyphs[pos], glyphs[lig_pos]);
    let comp = if mark.lig_id != 0 && mark.lig_id == lig.lig_id && mark.lig_comp > 0 {
        (mark.lig_comp as usize - 1).min(comp_count - 1)
    } else {
        comp_count - 1
    };
    let off = 2usize.checked_add(
        comp.checked_mul(class_count)?
            .checked_add(mark_class)?
            .checked_mul(2)?,
    )?;
    let lig_anchor = read_anchor(attach, u16_at(attach, off)?, ivs, coords)?;
    attach_mark(glyphs, pos, lig_pos, lig_anchor, mark_anchor);
    Some(pos + 1)
}

fn apply_mark_to_mark(
    sub: &[u8],
    pos: usize,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
    ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
    glyphs: &mut [GlyphInfo],
) -> Option<usize> {
    if u16_at(sub, 0) != Some(1) {
        return None;
    }
    let mark1_idx = coverage_index(tail_at(sub, u16_at(sub, 2)? as usize)?, glyphs[pos].gid)?;
    let mm_header = LookupHeader {
        flag: header.flag
            & !(lookup_flag::IGNORE_BASE_GLYPHS
                | lookup_flag::IGNORE_LIGATURES
                | lookup_flag::IGNORE_MARKS),
        ..*header
    };
    let prev = prev_glyph(glyphs, pos, gdef, &mm_header)?;
    if let Some(gdef) = gdef
        && gdef.glyph_class(glyphs[prev].gid) != GlyphClass::Mark
    {
        return None;
    }
    // Match HarfBuzz MarkMarkPos1::apply: forbid stacking across distinct ligature components.
    let (id1, comp1) = (glyphs[pos].lig_id, glyphs[pos].lig_comp);
    let (id2, comp2) = (glyphs[prev].lig_id, glyphs[prev].lig_comp);
    let compatible = if id1 == id2 {
        id1 == 0 || comp1 == comp2
    } else {
        (id1 > 0 && comp1 == 0) || (id2 > 0 && comp2 == 0)
    };
    if !compatible {
        return None;
    }
    let mark2_idx = coverage_index(tail_at(sub, u16_at(sub, 4)? as usize)?, glyphs[prev].gid)?;
    let class_count = u16_at(sub, 6)? as usize;
    let mark1_array = tail_at(sub, u16_at(sub, 8)? as usize)?;
    let mark2_array = tail_at(sub, u16_at(sub, 10)? as usize)?;
    let (mark_class, mark1_anchor) = read_mark_record(mark1_array, mark1_idx, ivs, coords)?;
    if mark_class >= class_count || mark2_idx >= u16_at(mark2_array, 0)? as usize {
        return None;
    }
    let off = 2usize.checked_add(
        mark2_idx
            .checked_mul(class_count)?
            .checked_add(mark_class)?
            .checked_mul(2)?,
    )?;
    let mark2_anchor = read_anchor(mark2_array, u16_at(mark2_array, off)?, ivs, coords)?;
    attach_mark(glyphs, pos, prev, mark2_anchor, mark1_anchor);
    Some(pos + 1)
}

#[inline]
fn miss_cost_per_subtable(header: &LookupHeader<'_>) -> usize {
    let is_ctx = matches!(header.lookup_type, GPOS_CONTEXT | GPOS_CHAIN_CONTEXT)
        || (header.lookup_type == GPOS_EXTENSION
            && header
                .subtable(0, GPOS_EXTENSION)
                .is_some_and(|(k, _)| matches!(k, GPOS_CONTEXT | GPOS_CHAIN_CONTEXT)));
    if is_ctx { 2 } else { 1 }
}

#[inline]
pub(super) fn should_skip_opt(
    header: &LookupHeader<'_>,
    gdef: Option<&Gdef<'_>>,
    glyph: &GlyphInfo,
    cached_marks: Option<bool>,
) -> bool {
    match cached_marks {
        Some(has_marks) => header.should_skip_class(
            gdef,
            glyph.gid,
            GlyphClass::from_raw(u16::from(glyph.gdef_class)),
            has_marks,
        ),
        None => header.should_skip(gdef, glyph.gid),
    }
}

#[inline]
fn should_skip_slot(
    glyph: &GlyphInfo,
    lookup_mask: u32,
    feat_mask: u64,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
    cached_marks: Option<bool>,
) -> bool {
    (lookup_mask != 0 && (glyph.mask & lookup_mask) == 0)
        || (feat_mask != 0 && (glyph.feat_mask & feat_mask) == 0)
        || should_skip_opt(header, gdef, glyph, cached_marks)
}

#[inline]
pub(super) fn next_glyph_opt(
    glyphs: &[GlyphInfo],
    index: usize,
    limit: usize,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
    cached_marks: Option<bool>,
) -> Option<usize> {
    let Some(has_marks) = cached_marks else {
        return next_glyph(glyphs, index, limit, gdef, header);
    };
    let end = limit.min(glyphs.len());
    let mut i = index.checked_add(1)?;
    if header.skips_none(gdef.is_some(), has_marks) {
        while i < end {
            if !glyphs[i].hidden_ignorable {
                return Some(i);
            }
            i += 1;
        }
        return None;
    }
    while i < end {
        let g = &glyphs[i];
        if !g.hidden_ignorable
            && !header.should_skip_class(
                gdef,
                g.gid,
                GlyphClass::from_raw(u16::from(g.gdef_class)),
                has_marks,
            )
        {
            return Some(i);
        }
        i += 1;
    }
    None
}
