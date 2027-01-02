//! Precomputed `GSUB` `LigatureSubst` low-GID bitsets, exact miss-budget LUTs, and per-run glyph
//! classification/digest state.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::mem::size_of;

use crate::be::{GlyphId, slice_at, tags, tail_at, try_reserve, try_resize_fill, u16_at};
use crate::error::FontError;
use crate::ot::context::MAX_CONTEXT_LENGTH;
use crate::ot::digest::{FirstGlyphDigest, TableSig, table_sig};
use crate::ot::gdef::{Gdef, GlyphClass};
use crate::ot::gsub::{GSUB_EXTENSION, GSUB_LIGATURE, Gsub};
use crate::ot::layout::{GlyphInfo, LookupEntry, LookupHeader};
use crate::ot::shaper::TableView;

const MAX_LIG_LUT_GID: usize = 2048;
/// Number of 64-bit words covering exact glyph IDs `0..2048` (`256 B`).
pub(super) const MAX_LIG_LUT_WORDS: usize = MAX_LIG_LUT_GID / 64;
const MAX_LIG_SUBTABLES: usize = 8;
const MAX_LIG_COV_GLYPHS: usize = 4096;
const MAX_LIG_TOTAL_ENTRIES: usize = 4096;
/// Maximum total retained LUT byte budget per [`crate::ShapePlan`].
pub(super) const MAX_LIG_LUT_BYTES: usize = 16 * 1024;
const COST_FALLBACK: u8 = u8::MAX;

/// Per-`ShapePlan` `LigatureSubst` coverage and `component[1]` LUTs for low glyph IDs, guarded by
/// the full-table 128-bit `GSUB` content fingerprint [`TableSig`].
#[derive(Clone, Debug, Default)]
pub(crate) struct GsubLigLuts {
    sig: Option<TableSig>,
    entries: Vec<(u16, LigLookupLut)>,
}

/// Precomputed union of `Coverage` and `component[1]` glyphs plus exact miss-budget cost for one
/// uniform `GSUB` `LigatureSubst` (format 1) lookup (including `Extension` wrappers).
#[derive(Clone, Debug)]
pub(super) struct LigLookupLut {
    subtable_count: u8,
    lut_len: u16,
    cov_has_high: bool,
    cov_lo: Box<[u64]>,
    comp1_lo: Box<[u64]>,
    comp1_hi: Option<FirstGlyphDigest>,
    budget: LigBudgetCost,
}

#[derive(Clone, Debug)]
enum LigBudgetCost {
    /// Every covered glyph `< lut_len` shares the exact same miss cost `subtables + sum lig_count`
    /// (`COST_FALLBACK` means saturated overflow).
    Uniform(u8),
    /// Exact miss cost per `gid < lut_len` (`subtable_count` when uncovered, `COST_FALLBACK` when
    /// `subtables + sum lig_count >= 255`).
    PerGlyph(Box<[u8]>),
}

impl LigLookupLut {
    /// Returns `true` if `gid` may appear in any subtable's first-glyph `Coverage`.
    #[inline]
    pub(super) fn cov_may_contain(&self, gid: GlyphId) -> bool {
        let g = usize::from(gid.0);
        if g < usize::from(self.lut_len) {
            (self.cov_lo[g >> 6] & (1u64 << (g & 63))) != 0
        } else {
            self.cov_has_high
        }
    }

    /// Returns `true` if `gid` may appear as `component[1]` of any matchable ligature entry.
    #[inline]
    pub(super) fn comp1_may_contain(&self, gid: GlyphId) -> bool {
        let g = usize::from(gid.0);
        if g < MAX_LIG_LUT_GID {
            g < usize::from(self.lut_len) && (self.comp1_lo[g >> 6] & (1u64 << (g & 63))) != 0
        } else {
            self.comp1_hi.is_some_and(|d| d.may_contain(gid))
        }
    }

    /// Returns `true` if any glyph in `(run_lo, run_has_high, run_hi_digest)` may match a
    /// `component[1]` entry in this lookup.
    #[inline]
    pub(super) fn comp1_may_intersect(
        &self,
        run_lo: &[u64; MAX_LIG_LUT_WORDS],
        run_has_high: bool,
        run_hi_digest: &FirstGlyphDigest,
    ) -> bool {
        let mut acc = 0u64;
        for (a, b) in self.comp1_lo.iter().zip(run_lo.iter()) {
            acc |= *a & *b;
        }
        if acc != 0 {
            return true;
        }
        run_has_high && self.comp1_hi.is_some_and(|d| d.intersects(run_hi_digest))
    }

    /// Returns the exact budget units spent across all subtables when `gid` fails to ligate, or
    /// `None` when the lookup must fall back to scanning `GSUB` directly (high covered glyph or
    /// `>= 255` ligature-entry cost).
    #[inline]
    pub(super) fn exact_miss_cost(&self, gid: GlyphId) -> Option<usize> {
        let g = usize::from(gid.0);
        if g >= usize::from(self.lut_len) {
            return (!self.cov_has_high).then_some(usize::from(self.subtable_count));
        }
        let c = match &self.budget {
            LigBudgetCost::Uniform(c) => {
                if (self.cov_lo[g >> 6] & (1u64 << (g & 63))) != 0 {
                    *c
                } else {
                    self.subtable_count
                }
            }
            LigBudgetCost::PerGlyph(costs) => costs[g],
        };
        (c != COST_FALLBACK).then_some(usize::from(c))
    }

    #[cfg(test)]
    pub(super) fn is_uniform(&self) -> bool {
        matches!(self.budget, LigBudgetCost::Uniform(_))
    }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        let budget_bytes = match &self.budget {
            LigBudgetCost::Uniform(_) => 0,
            LigBudgetCost::PerGlyph(costs) => costs.len(),
        };
        let hi_bytes = if self.comp1_hi.is_some() {
            size_of::<FirstGlyphDigest>()
        } else {
            0
        };
        self.cov_lo.len() * 8 + self.comp1_lo.len() * 8 + hi_bytes + budget_bytes
    }
}

impl GsubLigLuts {
    pub(crate) fn build(
        gsub: Option<Gsub<'_>>,
        tv: TableView<'_>,
        cached_sig: Option<TableSig>,
        lookups: &[LookupEntry],
    ) -> Result<Self, FontError> {
        let Some(gsub) = gsub else {
            return Ok(Self::default());
        };
        let num_glyphs = tv.data.map_or_else(
            || tv.font.maxp().map_or(0, |m| m.num_glyphs),
            |d| d.num_glyphs,
        );
        let lut_len = usize::from(num_glyphs).min(MAX_LIG_LUT_GID);
        if lut_len == 0
            || lookups.is_empty()
            || (cached_sig.is_none() && tv.data.is_some_and(|d| d.gsub_sig.is_none()))
        {
            return Ok(Self::default());
        }
        let mut entries: Vec<(u16, LigLookupLut)> = Vec::new();
        let mut seen: Vec<u16> = Vec::new();
        let mut last_idx: Option<u16> = None;
        let mut used_bytes = 0usize;
        for entry in lookups {
            let idx = entry.index;
            if last_idx == Some(idx) {
                continue;
            }
            last_idx = Some(idx);
            let Some(header) = gsub.layout.lookup(idx) else {
                continue;
            };
            if header.lookup_type != GSUB_LIGATURE && header.lookup_type != GSUB_EXTENSION {
                continue;
            }
            match seen.binary_search(&idx) {
                Ok(_) => continue,
                Err(pos) => {
                    try_reserve(&mut seen, 1)?;
                    seen.insert(pos, idx);
                }
            }
            if let Some(lut) = build_lookup_lut(&header, lut_len, &mut used_bytes)? {
                try_reserve(&mut entries, 1)?;
                entries.push((idx, lut));
            }
        }
        if entries.is_empty() {
            return Ok(Self::default());
        }
        let Some(sig) = cached_sig.or_else(|| table_sig(tv, tags::GSUB, |d| d.gsub_sig)) else {
            return Ok(Self::default());
        };
        entries.sort_unstable_by_key(|e| e.0);
        Ok(Self {
            sig: Some(sig),
            entries,
        })
    }

    #[inline]
    pub(crate) fn for_view(&self, tv: TableView<'_>) -> Option<&Self> {
        match (self.sig, tv.data) {
            (Some(expected), Some(data)) if data.gsub_sig == Some(expected) => Some(self),
            _ => None,
        }
    }

    #[inline]
    pub(super) fn get(&self, lookup_idx: u16) -> Option<&LigLookupLut> {
        let pos = self
            .entries
            .binary_search_by_key(&lookup_idx, |e| e.0)
            .ok()?;
        Some(&self.entries[pos].1)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.sig = None;
        self.entries.clear();
    }

    #[cfg(test)]
    pub(super) fn heap_bytes(&self) -> usize {
        self.entries.iter().map(|(_, lut)| lut.heap_bytes()).sum()
    }
}

struct LigLutAccum<'a> {
    lut_len: usize,
    cov_has_high: bool,
    cov_lo: &'a mut [u64],
    comp1_lo: &'a mut [u64],
    comp1_hi: Option<FirstGlyphDigest>,
    cost: &'a mut [u8],
    total_cov: usize,
    total_ligs: usize,
}

fn build_lookup_lut(
    header: &LookupHeader<'_>,
    lut_len: usize,
    used_bytes: &mut usize,
) -> Result<Option<LigLookupLut>, FontError> {
    let sub_count = usize::from(header.subtable_count);
    if sub_count == 0 || sub_count > MAX_LIG_SUBTABLES {
        return Ok(None);
    }
    let words = lut_len.div_ceil(64);
    let base_bytes = words.saturating_mul(16);
    if used_bytes.saturating_add(base_bytes) > MAX_LIG_LUT_BYTES {
        return Ok(None);
    }
    let mut cov_lo = Vec::new();
    let mut comp1_lo = Vec::new();
    let mut cost = Vec::new();
    try_resize_fill(&mut cov_lo, words, 0u64)?;
    try_resize_fill(&mut comp1_lo, words, 0u64)?;
    try_resize_fill(&mut cost, lut_len, sub_count as u8)?;

    let mut acc = LigLutAccum {
        lut_len,
        cov_has_high: false,
        cov_lo: &mut cov_lo,
        comp1_lo: &mut comp1_lo,
        comp1_hi: None,
        cost: &mut cost,
        total_cov: 0,
        total_ligs: 0,
    };
    for s in 0..sub_count {
        let Some((kind, sub)) = header.subtable(s, GSUB_EXTENSION) else {
            return Ok(None);
        };
        if kind != GSUB_LIGATURE || scan_lig_subtable(&mut acc, sub).is_none() {
            return Ok(None);
        }
    }
    let cov_has_high = acc.cov_has_high;
    let comp1_hi = acc.comp1_hi;

    let mut uniform: Option<u8> = None;
    let mut is_uniform = true;
    for (g, &c) in cost.iter().enumerate() {
        if (cov_lo[g >> 6] & (1u64 << (g & 63))) == 0 {
            continue;
        }
        match uniform {
            None => uniform = Some(c),
            Some(prev) if prev == c => {}
            Some(_) => {
                is_uniform = false;
                break;
            }
        }
    }
    let hi_bytes = if comp1_hi.is_some() {
        size_of::<FirstGlyphDigest>()
    } else {
        0
    };
    let fixed_bytes = base_bytes.saturating_add(hi_bytes);
    let (budget, need) = if is_uniform {
        (
            LigBudgetCost::Uniform(uniform.unwrap_or(sub_count as u8)),
            fixed_bytes,
        )
    } else {
        let need = fixed_bytes.saturating_add(lut_len);
        if used_bytes.saturating_add(need) > MAX_LIG_LUT_BYTES {
            return Ok(None);
        }
        (LigBudgetCost::PerGlyph(cost.into_boxed_slice()), need)
    };
    if used_bytes.saturating_add(need) > MAX_LIG_LUT_BYTES {
        return Ok(None);
    }
    *used_bytes += need;
    Ok(Some(LigLookupLut {
        subtable_count: sub_count as u8,
        lut_len: lut_len as u16,
        cov_has_high,
        cov_lo: cov_lo.into_boxed_slice(),
        comp1_lo: comp1_lo.into_boxed_slice(),
        comp1_hi,
        budget,
    }))
}

fn scan_lig_subtable(acc: &mut LigLutAccum<'_>, sub: &[u8]) -> Option<()> {
    if u16_at(sub, 0)? != 1 {
        return None;
    }
    let cov_off = usize::from(u16_at(sub, 2)?);
    if cov_off == 0 {
        return None;
    }
    let cov = tail_at(sub, cov_off)?;
    let set_count = usize::from(u16_at(sub, 4)?);
    let set_offs = slice_at(sub, 6, set_count.checked_mul(2)?)?;
    let cov_fmt = u16_at(cov, 0)?;
    let count = usize::from(u16_at(cov, 2)?);
    match cov_fmt {
        1 => {
            let glyphs = slice_at(cov, 4, count.checked_mul(2)?)?;
            acc.total_cov = acc.total_cov.checked_add(count)?;
            if acc.total_cov > MAX_LIG_COV_GLYPHS {
                return None;
            }
            let mut prev: Option<u16> = None;
            for i in 0..count {
                let gid = u16_at(glyphs, i * 2)?;
                if prev.is_some_and(|p| gid <= p) {
                    return None;
                }
                prev = Some(gid);
                visit_lig_set(acc, sub, set_offs, gid, i)?;
            }
            Some(())
        }
        2 => {
            let ranges = slice_at(cov, 4, count.checked_mul(6)?)?;
            let mut prev_end: Option<u16> = None;
            for i in 0..count {
                let base = i * 6;
                let start = u16_at(ranges, base)?;
                let end = u16_at(ranges, base + 2)?;
                let start_idx = usize::from(u16_at(ranges, base + 4)?);
                if start > end || prev_end.is_some_and(|p| start <= p) {
                    return None;
                }
                let span = usize::from(end - start) + 1;
                acc.total_cov = acc.total_cov.checked_add(span)?;
                if acc.total_cov > MAX_LIG_COV_GLYPHS {
                    return None;
                }
                for gid in start..=end {
                    visit_lig_set(
                        acc,
                        sub,
                        set_offs,
                        gid,
                        start_idx + usize::from(gid - start),
                    )?;
                }
                prev_end = Some(end);
            }
            Some(())
        }
        _ => None,
    }
}

fn visit_lig_set(
    acc: &mut LigLutAccum<'_>,
    sub: &[u8],
    set_offs: &[u8],
    gid: u16,
    cov_idx: usize,
) -> Option<()> {
    let set_off = usize::from(u16_at(set_offs, cov_idx.checked_mul(2)?)?);
    if set_off == 0 {
        return None;
    }
    let set = tail_at(sub, set_off)?;
    let lig_count = usize::from(u16_at(set, 0)?);
    let lig_offs = slice_at(set, 2, lig_count.checked_mul(2)?)?;
    acc.total_ligs = acc.total_ligs.checked_add(lig_count)?;
    if acc.total_ligs > MAX_LIG_TOTAL_ENTRIES {
        return None;
    }
    let g = usize::from(gid);
    if g < acc.lut_len {
        acc.cov_lo[g >> 6] |= 1u64 << (g & 63);
        acc.cost[g] = acc.cost[g].saturating_add(lig_count.min(usize::from(COST_FALLBACK)) as u8);
    } else {
        acc.cov_has_high = true;
    }
    for i in 0..lig_count {
        let lig_off = usize::from(u16_at(lig_offs, i * 2)?);
        if lig_off == 0 {
            return None;
        }
        let lig = tail_at(set, lig_off)?;
        let _lig_gid = u16_at(lig, 0)?;
        let comp_count = usize::from(u16_at(lig, 2)?);
        if comp_count < 2 || comp_count > MAX_CONTEXT_LENGTH {
            continue;
        }
        let comps = slice_at(lig, 4, (comp_count - 1) * 2)?;
        let comp1 = u16_at(comps, 0)?;
        let c1 = usize::from(comp1);
        if c1 < acc.lut_len {
            acc.comp1_lo[c1 >> 6] |= 1u64 << (c1 & 63);
        } else if c1 < MAX_LIG_LUT_GID {
            // Fail open when `comp[1]` exceeds `maxp.num_glyphs` while staying below `2048`, so
            // `comp1_lo` and `GsubRunState::lo` never partition a glyph ID into different buckets.
            return None;
        } else {
            acc.comp1_hi
                .get_or_insert(FirstGlyphDigest::EMPTY)
                .insert_gid(GlyphId(comp1));
        }
    }
    Some(())
}

/// Resolves the `GDEF` [`GlyphClass`] for `g`, reusing cached ASCII LUTs when `g.gid` still matches
/// the un-substituted ASCII `cmap` mapping.
#[inline]
pub(super) fn classify_glyph(
    g: &GlyphInfo,
    gdef: Option<&Gdef<'_>>,
    ascii_luts: Option<(&[u16; 128], &[u8; 128])>,
) -> GlyphClass {
    let cls = if let Some((cmap_lut, gdef_lut)) = ascii_luts
        && (g.codepoint as u32) < 128
        && cmap_lut[g.codepoint as usize] == g.gid.0
    {
        GlyphClass::from_raw(u16::from(gdef_lut[g.codepoint as usize]))
    } else {
        gdef.map_or(GlyphClass::Unclassified, |gd| gd.glyph_class(g.gid))
    };
    debug_assert_eq!(
        cls,
        gdef.map_or(GlyphClass::Unclassified, |gd| gd.glyph_class(g.gid))
    );
    cls
}

/// Lazily populated per-run glyph summary shared across `GSUB` lookups and invalidated on every
/// buffer mutation or complex-shaper reorder stage.
#[derive(Clone, Debug)]
pub(crate) struct GsubRunState {
    initialized: bool,
    dirty: bool,
    has_marks: bool,
    has_high: bool,
    has_lig_mask: bool,
    digest: FirstGlyphDigest,
    lo: [u64; MAX_LIG_LUT_WORDS],
    hi_digest: FirstGlyphDigest,
}

impl GsubRunState {
    pub(crate) const fn new() -> Self {
        Self {
            initialized: false,
            dirty: true,
            has_marks: false,
            has_high: false,
            has_lig_mask: false,
            digest: FirstGlyphDigest::EMPTY,
            lo: [0u64; MAX_LIG_LUT_WORDS],
            hi_digest: FirstGlyphDigest::EMPTY,
        }
    }

    #[inline]
    pub(crate) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Returns `Some(has_marks)` when `GlyphInfo::gdef_class` is fresh for every glyph in the run.
    #[inline]
    pub(crate) const fn cached_marks(&self) -> Option<bool> {
        if self.initialized && !self.dirty {
            Some(self.has_marks)
        } else {
            None
        }
    }

    /// Populates `GlyphInfo::gdef_class`, `has_marks`, `digest`, and (when `want_lig_mask` is set and `glyphs.len() >= 2`)
    /// the exact `gid < 2048` bitset and high-GID digest whenever dirty or missing `lig_mask`.
    pub(crate) fn ensure_fresh(
        &mut self,
        glyphs: &mut [GlyphInfo],
        gdef: Option<&Gdef<'_>>,
        ascii_luts: Option<(&[u16; 128], &[u8; 128])>,
        want_lig_mask: bool,
    ) {
        let need_lig_mask = want_lig_mask && glyphs.len() >= 2;
        if !self.dirty && (!need_lig_mask || self.has_lig_mask) {
            return;
        }
        let mut has_marks = false;
        let mut digest = FirstGlyphDigest::EMPTY;
        if need_lig_mask {
            self.lo = [0u64; MAX_LIG_LUT_WORDS];
            let mut has_high = false;
            let mut hi_digest = FirstGlyphDigest::EMPTY;
            for g in glyphs.iter_mut() {
                let cls = classify_glyph(g, gdef, ascii_luts);
                g.gdef_class = cls as u8;
                has_marks |= cls == GlyphClass::Mark;
                digest.insert_gid(g.gid);
                let raw = usize::from(g.gid.0);
                if raw < MAX_LIG_LUT_GID {
                    self.lo[raw >> 6] |= 1u64 << (raw & 63);
                } else {
                    has_high = true;
                    hi_digest.insert_gid(g.gid);
                }
            }
            self.has_high = has_high;
            self.hi_digest = hi_digest;
            self.has_lig_mask = true;
        } else {
            for g in glyphs.iter_mut() {
                let cls = classify_glyph(g, gdef, ascii_luts);
                g.gdef_class = cls as u8;
                has_marks |= cls == GlyphClass::Mark;
                digest.insert_gid(g.gid);
            }
            self.has_high = false;
            self.has_lig_mask = false;
        }
        self.has_marks = has_marks;
        self.digest = digest;
        self.initialized = true;
        self.dirty = false;
    }

    #[inline]
    pub(super) const fn digest(&self) -> &FirstGlyphDigest {
        &self.digest
    }

    #[inline]
    pub(super) fn lig_mask(&self) -> Option<(&[u64; MAX_LIG_LUT_WORDS], bool, &FirstGlyphDigest)> {
        self.has_lig_mask
            .then_some((&self.lo, self.has_high, &self.hi_digest))
    }
}

/// Updates `lig_id`, `lig_comp`, and `lig_num_comps` after a `LigatureSubst` match, matching
/// HarfBuzz `ligate_input`.
///
/// - Mark ligatures (all components `GlyphClass::Mark`) keep the first mark's existing ligature
///   properties and leave skipped intervening and trailing marks untouched, so they stay attached
///   to any enclosing base ligature component and later `MarkMarkPos` lookups (such as Bengali
///   `blwm` for `স্ক্র`) can still attach skipped marks onto the ligated mark.
/// - Base ligatures (`GlyphClass::Base` followed solely by `GlyphClass::Mark` components) stay
///   bases rather than multi-component ligatures: they keep existing ligature properties, leave
///   skipped intervening marks untagged, and detach trailing marks that shared the last
///   component's `lig_id`.
pub(super) fn update_lig_props(
    glyphs: &mut [GlyphInfo],
    matched: &[usize],
    gdef: Option<&Gdef<'_>>,
    next_lig_id: &mut u16,
) {
    let comp_count = matched.len();
    let pos = matched[0];
    let span_last = matched[comp_count - 1];
    let (is_base_lig, is_mark_lig) = match gdef {
        Some(gd) => {
            let first = gd.glyph_class(glyphs[pos].gid);
            let mut base = first == GlyphClass::Base;
            let mut mark = first == GlyphClass::Mark;
            if base || mark {
                for &idx in &matched[1..] {
                    if gd.glyph_class(glyphs[idx].gid) != GlyphClass::Mark {
                        base = false;
                        mark = false;
                        break;
                    }
                }
            }
            (base, mark)
        }
        None => (false, false),
    };
    if is_mark_lig {
        return;
    }
    if is_base_lig {
        let last_lig_id = glyphs[span_last].lig_id;
        if last_lig_id != 0 {
            let new_comp = comp_count.min(u8::MAX as usize) as u8;
            for g in &mut glyphs[span_last + 1..] {
                if g.lig_id != last_lig_id || g.lig_comp == 0 {
                    break;
                }
                g.lig_id = 0;
                g.lig_comp = new_comp;
            }
        }
        return;
    }

    let lig_id = *next_lig_id;
    *next_lig_id = next_lig_id.wrapping_add(1).max(1);
    // Track cumulative leaf-component offsets and any consumed existing ligatures.
    let mut comp_ends = [0usize; MAX_CONTEXT_LENGTH];
    let mut consumed = [(0u16, 0usize); MAX_CONTEXT_LENGTH];
    let mut num_consumed = 0usize;
    let mut total_comps = 0usize;
    for (c, &idx) in matched.iter().enumerate() {
        let g = glyphs[idx];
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
        for g in &mut glyphs[matched[c] + 1..matched[c + 1]] {
            if !remap_lig_mark(g, consumed_slice, lig_id) && g.lig_id == 0 {
                (g.lig_id, g.lig_comp) = (lig_id, comp_tag);
            }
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
    glyphs[pos].lig_id = lig_id;
    glyphs[pos].lig_comp = 0;
    glyphs[pos].lig_num_comps = total_comps.min(u8::MAX as usize) as u8;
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
