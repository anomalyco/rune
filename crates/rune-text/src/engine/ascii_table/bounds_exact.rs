//! Single-glyph and pair advance-invariance audit for [`super::bounds::AdvanceBounds`].
//!
//! A printable ASCII byte `b` (when guaranteed not to participate in a multi-byte ligature, i.e.
//! run length `1`) is tail advance-invariant if every glyph reachable from its nominal `cmap`
//! glyph via `Single` substitutions has the exact same `hmtx` + active `SinglePos` `x_advance` as
//! the singleton-shaped `slot_gid` (with zero placement/`y_advance` shifts and no 1-component
//! ligature). A pair `(b1, b2)` of isolated tail-invariant bytes is pair advance-invariant if
//! every `(g1, g2)` in `S(b1) x S(b2)` produces the exact same active `GPOS` `PairPos` `x_advance`
//! delta as `(slot1, slot2)` (with zero placement/`y_advance` shifts and empty `value_format2`).

#![forbid(unsafe_code)]

use std::cmp::Ordering;

use rune_core::SmallVec;
use rune_font::audit::{
    Gdef, Gpos, Gsub, PairPos, PairPosFormat1, PairPosFormat2, PositionSubtables, SinglePos,
    ValueFormat,
};
use rune_font::{Feature, FontRef, GlyphId};

use super::bounds::{
    BoundsInput, LigEdges, MAX_REACHABLE_GLYPHS, PairLookupBounds, Reachable, collect_gsub_closure,
};
use super::index::SlotReach;
use super::{ASCII_COUNT, ASCII_START, AsciiShapeTable, SLOT_CR, SLOT_LF, TOTAL_SLOTS, audit, has_byte};

/// Lazily computed isolated-glyph and pair advance-invariance masks for
/// [`super::bounds::AdvanceBounds`].
pub(crate) struct ExactMasks {
    /// Printable ASCII bytes whose isolated (`rl == 1`) `Single` substitution closure preserves
    /// exact singleton `hmtx` + `SinglePos` `x_advance` (with zero placement/`y_advance` shifts).
    pub(crate) single_tail: u128,
    /// Per-first-byte bitmask of isolated second bytes `b2` where every pair in `S(b1) x S(b2)`
    /// produces the exact same active `GPOS` `PairPos` `x_advance` delta as `(slot1, slot2)`.
    pair: Option<Box<[u128; ASCII_COUNT]>>,
}

impl ExactMasks {
    pub(crate) const EMPTY: Self = Self { single_tail: 0, pair: None };

    #[inline]
    pub(crate) fn is_exact_single_pair(&self, b1: u8, b2: u8) -> bool {
        (ASCII_START..0x7f).contains(&b1)
            && self.pair.as_deref().is_some_and(|m| has_byte(m[usize::from(b1 - ASCII_START)], b2))
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        self.pair.as_deref().map_or(0, std::mem::size_of_val)
    }
}

const REACH_WORDS: usize = MAX_REACHABLE_GLYPHS / 64;
const _: () = assert!(REACH_WORDS * 64 == MAX_REACHABLE_GLYPHS);
const _: () = assert!(MAX_REACHABLE_GLYPHS <= u16::MAX as usize);
/// Sentinel for an uncovered reachable glyph; valid `u16` coverage/class indices are `0..=65535`.
const NOT_COVERED: u32 = u32::MAX;
/// Per-slot reachable alternative indices into `Reachable::glyphs` (inline up to 4).
type ReachAlts = SmallVec<u16, 4>;

#[inline]
fn bit_set(bits: &mut [u64; REACH_WORDS], idx: usize) -> bool {
    let mask = 1_u64 << (idx & 63);
    let word = &mut bits[idx >> 6];
    let added = (*word & mask) == 0;
    *word |= mask;
    added
}

/// Active `GPOS` `PairPos` subtable pre-indexed once over `Reachable::glyphs`.
pub(super) enum IndexedPairSub<'f> {
    Format1 { f1: PairPosFormat1<'f>, cov_idx: Vec<u32> },
    Format2 { f2: PairPosFormat2<'f>, c1_covered: Vec<u32>, c2: Vec<u16> },
}

/// Flat CSR storage for pre-indexed `GPOS` `PairPos` subtables (zero heap allocation when empty).
pub(super) struct PairLookups<'f> {
    pub(super) subs: Vec<IndexedPairSub<'f>>,
    pub(super) offs: Vec<u32>,
}

impl<'f> PairLookups<'f> {
    const fn new() -> Self {
        Self { subs: Vec::new(), offs: Vec::new() }
    }

    #[inline]
    pub(super) fn iter(&self) -> impl Iterator<Item = &[IndexedPairSub<'f>]> {
        self.offs.windows(2).map(|w| &self.subs[w[0] as usize..w[1] as usize])
    }
}

pub(super) struct GposExactTables<'f> {
    pub(super) sp_adv: Vec<i32>,
    pub(super) sp_bad: Vec<bool>,
    pub(super) pair_lookups: PairLookups<'f>,
    pub(super) all_pair_x_advance_only: bool,
}

/// Pre-indexes `f1`'s coverage over `reach.glyphs` while validating that every covered `PairSet`
/// has strictly ascending `second_glyph` IDs and an empty `value_format2`.
fn index_pair_format1(f1: PairPosFormat1<'_>, reach: &Reachable) -> Option<Vec<u32>> {
    let (cov, has_vf2) = (f1.coverage(), !f1.value_format2().is_empty());
    let mut cov_idx = Vec::with_capacity(reach.glyphs.len());
    for &g in &reach.glyphs {
        let Some(ci) = cov.get(g) else {
            cov_idx.push(NOT_COVERED);
            continue;
        };
        if has_vf2 {
            return None;
        }
        let mut prev: Option<u16> = None;
        for rec in f1.pair_set(usize::from(ci)).ok()?.iter() {
            let cur = rec.second_glyph.0;
            if prev.is_some_and(|p| cur <= p) {
                return None;
            }
            prev = Some(cur);
        }
        cov_idx.push(u32::from(ci));
    }
    Some(cov_idx)
}

/// Pre-indexes `f2`'s `Coverage` + `ClassDef1` (sentinel [`NOT_COVERED`] when uncovered) and
/// `ClassDef2` (uncovered second glyphs map to class `0` in OpenType), reporting whether all
/// resolved classes are strictly within `class1_count` / `class2_count`.
fn index_pair_format2(f2: PairPosFormat2<'_>, reach: &Reachable) -> (Vec<u32>, Vec<u16>, bool) {
    let (cov, cd1, cd2) = (f2.coverage(), f2.class_def1(), f2.class_def2());
    let (c1_count, c2_count, n) = (f2.class1_count(), f2.class2_count(), reach.glyphs.len());
    let (mut c1_covered, mut c2, mut valid) = (Vec::with_capacity(n), Vec::with_capacity(n), true);
    for &g in &reach.glyphs {
        if cov.get(g).is_some() {
            let c1 = cd1.get(g);
            if c1 >= c1_count {
                valid = false;
            }
            c1_covered.push(u32::from(c1));
        } else {
            c1_covered.push(NOT_COVERED);
        }
        let cls2 = cd2.get(g);
        if cls2 >= c2_count {
            valid = false;
        }
        c2.push(cls2);
    }
    (c1_covered, c2, valid)
}

/// Evaluates one `PairPos` lookup (first matching subtable, OpenType order) on reachable indices
/// `(i1, i2)` (with `g2 == reach.glyphs[i2]`). Format 1 pair sets were validated strictly
/// ascending by [`index_pair_format1`], matching `rune-font`'s binary search identically.
pub(super) fn lookup_pair_x(
    subs: &[IndexedPairSub<'_>],
    i1: usize,
    i2: usize,
    g2: GlyphId,
) -> Option<i32> {
    for sub in subs {
        match sub {
            IndexedPairSub::Format1 { f1, cov_idx } => {
                let ci = cov_idx[i1];
                if ci == NOT_COVERED {
                    continue;
                }
                if !f1.value_format2().is_empty() {
                    return None;
                }
                let set = f1.pair_set(ci as usize).ok()?;
                let (mut lo, mut hi) = (0_usize, set.len());
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let rec = set.get(mid)?;
                    match rec.second_glyph.0.cmp(&g2.0) {
                        Ordering::Less => lo = mid + 1,
                        Ordering::Equal => {
                            let v = rec.value1;
                            if v.x_placement != 0 || v.y_placement != 0 || v.y_advance != 0 {
                                return None;
                            }
                            return Some(i32::from(v.x_advance));
                        }
                        Ordering::Greater => hi = mid,
                    }
                }
            }
            IndexedPairSub::Format2 { f2, c1_covered, c2 } => {
                let c1 = c1_covered[i1];
                if c1 == NOT_COVERED {
                    continue;
                }
                if !f2.value_format2().is_empty() {
                    return None;
                }
                let (c1, c2) = (c1 as u16, c2[i2]);
                if c1 >= f2.class1_count() || c2 >= f2.class2_count() {
                    return None;
                }
                let [v, _] = f2.values(c1, c2).ok()?;
                if v.x_placement != 0 || v.y_placement != 0 || v.y_advance != 0 {
                    return None;
                }
                return Some(i32::from(v.x_advance));
            }
        }
    }
    Some(0)
}

fn total_pair_x(lookups: &PairLookups<'_>, glyphs: &[GlyphId], i1: u16, i2: u16) -> Option<i32> {
    let (i1, i2) = (usize::from(i1), usize::from(i2));
    let g2 = glyphs[i2];
    let mut sum = 0_i32;
    for subs in lookups.iter() {
        sum = sum.checked_add(lookup_pair_x(subs, i1, i2, g2)?)?;
    }
    Some(sum)
}

pub(super) fn collect_gpos_tables<'f>(
    gpos: Option<&Gpos<'f>>,
    gpos_active: &[u16],
    reach: &Reachable,
) -> Option<GposExactTables<'f>> {
    let n = reach.glyphs.len();
    let mut sp_adv = vec![0_i32; n];
    let mut sp_bad = vec![false; n];
    let mut pair_lookups = PairLookups::new();
    let mut all_pair_x_advance_only = true;
    let Some(gpos) = gpos else {
        return Some(GposExactTables { sp_adv, sp_bad, pair_lookups, all_pair_x_advance_only });
    };
    let lookups = gpos.lookup_list().ok()?;
    for &li in gpos_active {
        let lookup = lookups.get(usize::from(li)).ok()?;
        match lookup.subtables().ok()? {
            PositionSubtables::Single(subs) => {
                let list: Vec<SinglePos<'f>> = subs.iter().collect::<Result<_, _>>().ok()?;
                for (gi, &g) in reach.glyphs.iter().enumerate() {
                    for sub in &list {
                        if let Some(v) = sub.get(g).ok()? {
                            if v.x_placement != 0 || v.y_placement != 0 || v.y_advance != 0 {
                                sp_bad[gi] = true;
                            } else if let Some(sum) = sp_adv[gi].checked_add(i32::from(v.x_advance))
                            {
                                sp_adv[gi] = sum;
                            } else {
                                sp_bad[gi] = true;
                            }
                            break;
                        }
                    }
                }
            }
            PositionSubtables::Pair(subs) => {
                let start = u32::try_from(pair_lookups.subs.len()).ok()?;
                for sub in subs.iter() {
                    let indexed = match sub.ok()? {
                        PairPos::Format1(f1) => {
                            let cov_idx = index_pair_format1(f1, reach)?;
                            if !f1.value_format2().is_empty()
                                || (f1.value_format1().bits() & !ValueFormat::X_ADVANCE.bits()) != 0
                            {
                                all_pair_x_advance_only = false;
                            }
                            IndexedPairSub::Format1 { f1, cov_idx }
                        }
                        PairPos::Format2(f2) => {
                            let (c1_covered, c2, valid) = index_pair_format2(f2, reach);
                            if !f2.value_format2().is_empty()
                                || (f2.value_format1().bits() & !ValueFormat::X_ADVANCE.bits()) != 0
                                || !valid
                            {
                                all_pair_x_advance_only = false;
                            }
                            IndexedPairSub::Format2 { f2, c1_covered, c2 }
                        }
                    };
                    pair_lookups.subs.push(indexed);
                }
                let end = u32::try_from(pair_lookups.subs.len()).ok()?;
                if end > start {
                    if pair_lookups.offs.is_empty() {
                        pair_lookups.offs.push(start);
                    }
                    pair_lookups.offs.push(end);
                }
            }
            PositionSubtables::EmptyExtension
            | PositionSubtables::MarkToBase(_)
            | PositionSubtables::MarkToLig(_)
            | PositionSubtables::MarkToMark(_) => {}
            PositionSubtables::Cursive(_)
            | PositionSubtables::Contextual(_)
            | PositionSubtables::ChainContextual(_) => return None,
        }
    }
    Some(GposExactTables { sp_adv, sp_bad, pair_lookups, all_pair_x_advance_only })
}

pub(super) fn pair_closure_exact(
    lookups: &PairLookups<'_>,
    glyphs: &[GlyphId],
    slot1: u16,
    alt1: &[u16],
    slot2: u16,
    alt2: &[u16],
) -> bool {
    let Some(base_k) = total_pair_x(lookups, glyphs, slot1, slot2) else {
        return false;
    };
    for &g1 in alt1 {
        if total_pair_x(lookups, glyphs, g1, slot2) != Some(base_k) {
            return false;
        }
    }
    for &g2 in alt2 {
        if total_pair_x(lookups, glyphs, slot1, g2) != Some(base_k) {
            return false;
        }
    }
    for &g1 in alt1 {
        for &g2 in alt2 {
            if total_pair_x(lookups, glyphs, g1, g2) != Some(base_k) {
                return false;
            }
        }
    }
    true
}

/// Computes [`ExactMasks`] on demand from the caller-supplied `font` and `features` without
/// retaining a font reference inside `AdvanceBounds`. Returns [`ExactMasks::EMPTY`] fail-closed
/// on `has_pair_value2`, non-global features, or unsupported/malformed OpenType tables.
pub(super) fn build_exact_masks(
    font: &FontRef<'_>,
    table: &AsciiShapeTable,
    features: &[Feature],
    has_pair_value2: bool,
) -> ExactMasks {
    if has_pair_value2 || features.iter().any(|f| !f.is_global()) {
        return ExactMasks::EMPTY;
    }
    build_exact_masks_inner(font, table, features).unwrap_or(ExactMasks::EMPTY)
}

fn build_exact_masks_inner(
    font: &FontRef<'_>,
    table: &AsciiShapeTable,
    features: &[Feature],
) -> Option<ExactMasks> {
    let hmtx = font.hmtx().ok()?;
    let charmap = font.cmap().ok()?;
    let mark_cd = Gdef::from_font(font).ok()?.and_then(|gdef| gdef.glyph_class_def());
    let is_mark = |g: GlyphId| mark_cd.is_some_and(|cd| cd.get(g) == 3);
    let adv_of = |g: GlyphId| hmtx.advance(g);

    let mut cmap_gids = [GlyphId::NOTDEF; ASCII_COUNT];
    let mut slot_gids = [GlyphId::NOTDEF; ASCII_COUNT];
    let mut base_x_advance = [0_i32; ASCII_COUNT];
    let mut reachable_slots: Vec<SlotReach> = vec![SlotReach::new(); TOTAL_SLOTS];
    let mut reach = Reachable::new();
    let (mut single_edges, mut lig_edges) = (Vec::new(), LigEdges::new());
    for s in 0..ASCII_COUNT {
        let b = ASCII_START + s as u8;
        let cmap_gid = charmap.map(char::from(b)).unwrap_or(GlyphId::NOTDEF);
        cmap_gids[s] = cmap_gid;
        reachable_slots[s].push(cmap_gid);
        if !has_byte(table.eligible_mask, b) {
            continue;
        }
        let slot_gid = GlyphId::new(table.glyph_id(b));
        slot_gids[s] = slot_gid;
        base_x_advance[s] = table.base_x_advance(b);
        if slot_gid != cmap_gid {
            reachable_slots[s].push(slot_gid);
        }
        if cmap_gid == GlyphId::NOTDEF {
            continue;
        }
        let ci = reach.insert(cmap_gid, &adv_of, &is_mark)?;
        if slot_gid != cmap_gid {
            single_edges.push((ci, reach.insert(slot_gid, &adv_of, &is_mark)?));
        }
    }
    for (slot, ch) in [(SLOT_CR, '\r'), (SLOT_LF, '\n')] {
        reachable_slots[slot].push(charmap.map(ch).unwrap_or(GlyphId::NOTDEF));
    }

    let active_tags = audit::active_feature_tags(features);
    let mut st = audit::AuditState::new();
    st.eligible = table.eligible_mask;
    let gsub = Gsub::from_font(font).ok()?;
    if let Some(gsub_ref) = gsub.as_ref() {
        audit::audit_gsub(gsub_ref, &active_tags, false, &is_mark, &mut reachable_slots, &mut st)?;
    }
    if st.any_skip_non_marks || st.nested_unsafe {
        return None;
    }
    let gpos = Gpos::from_font(font).ok()?;
    if let Some(gpos_ref) = gpos.as_ref() {
        if gpos_ref.has_feature_variations() {
            return None;
        }
        let (sl, fl) = (gpos_ref.script_list().ok()?, gpos_ref.feature_list().ok()?);
        st.gpos_active = audit::default_latin_lookups(&sl, &fl, &active_tags)?;
    }
    if let Some(gsub_ref) = gsub.as_ref() {
        collect_gsub_closure(
            gsub_ref,
            &st.gsub_active,
            &st.gsub_nested,
            &adv_of,
            &is_mark,
            &mut reach,
            &mut single_edges,
            &mut lig_edges,
        )?;
    }
    let inp = BoundsInput {
        font,
        gsub: gsub.as_ref(),
        gpos: gpos.as_ref(),
        cmap_gids: &cmap_gids,
        slot_gids: &slot_gids,
        base_x_advance: &base_x_advance,
        eligible: table.eligible_mask,
        has_nonzero_coords: false,
        has_language: false,
        has_legacy_kern_active: false,
        state: &st,
    };
    Some(compute_single_exact_masks(&inp, &reach, &single_edges, &lig_edges, false))
}

/// Computes `ExactMasks` over isolated (`rl == 1`) printable ASCII slots. Returns
/// `ExactMasks::EMPTY` (fail closed) on `has_pair_value2` or unsupported/malformed `GPOS`.
fn compute_single_exact_masks(
    inp: &BoundsInput<'_, '_>,
    reach: &Reachable,
    single_edges: &[(usize, usize)],
    lig_edges: &LigEdges,
    has_pair_value2: bool,
) -> ExactMasks {
    if has_pair_value2 {
        return ExactMasks::EMPTY;
    }
    let n = reach.glyphs.len();
    if n > MAX_REACHABLE_GLYPHS {
        return ExactMasks::EMPTY;
    }
    let Some(GposExactTables { sp_adv, sp_bad, pair_lookups, all_pair_x_advance_only }) =
        collect_gpos_tables(inp.gpos, &inp.state.gpos_active, reach)
    else {
        return ExactMasks::EMPTY;
    };
    // 2-pass CSR adjacency; duplicate edges are preserved and skipped in O(1) by `visited`.
    let mut adj_offs = [0_u32; MAX_REACHABLE_GLYPHS + 1];
    for &(a, b) in single_edges {
        if a < n && b < n {
            let Some(next) = adj_offs[a + 1].checked_add(1) else {
                return ExactMasks::EMPTY;
            };
            adj_offs[a + 1] = next;
        }
    }
    for i in 0..n {
        let Some(sum) = adj_offs[i].checked_add(adj_offs[i + 1]) else {
            return ExactMasks::EMPTY;
        };
        adj_offs[i + 1] = sum;
    }
    let mut adj_dst = vec![0_u16; adj_offs[n] as usize];
    if !adj_dst.is_empty() {
        for &(a, b) in single_edges {
            if a < n && b < n {
                let Ok(b16) = u16::try_from(b) else {
                    return ExactMasks::EMPTY;
                };
                let pos = adj_offs[a] as usize;
                adj_offs[a] += 1;
                adj_dst[pos] = b16;
            }
        }
        adj_offs.copy_within(0..n, 1);
        adj_offs[0] = 0;
    }
    let mut has_unit_lig = [0_u64; REACH_WORDS];
    for (comps, _) in lig_edges.iter() {
        if comps.len() == 1 {
            let ci = usize::from(comps[0]);
            if ci < n {
                has_unit_lig[ci >> 6] |= 1_u64 << (ci & 63);
            }
        }
    }
    let mut tail_mask = 0_u128;
    let mut alts: Vec<(u16, ReachAlts)> = vec![(0, ReachAlts::new()); ASCII_COUNT];
    let mut closure = Vec::new();
    for s in 0..ASCII_COUNT {
        let b = ASCII_START + s as u8;
        let cmap_g = inp.cmap_gids[s];
        let slot_g = inp.slot_gids[s];
        if !has_byte(inp.eligible, b) || cmap_g == GlyphId::NOTDEF || slot_g == GlyphId::NOTDEF {
            continue;
        }
        let Some(&cmap_idx) = reach.index_of.get(&cmap_g) else {
            continue;
        };
        let Some(&slot_idx) = reach.index_of.get(&slot_g) else {
            continue;
        };
        if sp_bad[slot_idx]
            || reach.raw_adv[slot_idx].checked_add(sp_adv[slot_idx]) != Some(inp.base_x_advance[s])
        {
            continue;
        }
        let mut visited = [0_u64; REACH_WORDS];
        closure.clear();
        visited[cmap_idx >> 6] |= 1_u64 << (cmap_idx & 63);
        closure.push(cmap_idx);
        if bit_set(&mut visited, slot_idx) {
            closure.push(slot_idx);
        }
        let mut head = 0_usize;
        while head < closure.len() {
            let cur = closure[head];
            head += 1;
            let (lo, hi) = (adj_offs[cur] as usize, adj_offs[cur + 1] as usize);
            for &nxt in &adj_dst[lo..hi] {
                let nxt = usize::from(nxt);
                if bit_set(&mut visited, nxt) {
                    closure.push(nxt);
                }
            }
        }
        if (0..REACH_WORDS).any(|w| (visited[w] & has_unit_lig[w]) != 0) {
            continue;
        }
        let mut slot_alts = ReachAlts::new();
        let mut ok = true;
        for &gi in &closure {
            if gi == slot_idx {
                continue;
            }
            if sp_bad[gi]
                || reach.raw_adv[gi].checked_add(sp_adv[gi]) != Some(inp.base_x_advance[s])
            {
                ok = false;
                break;
            }
            slot_alts.push(gi as u16);
        }
        if ok {
            tail_mask |= 1_u128 << b;
            alts[s] = (slot_idx as u16, slot_alts);
        }
    }
    if tail_mask == 0 {
        return ExactMasks::EMPTY;
    }
    let mut pairs = Box::new([0_u128; ASCII_COUNT]);
    for s1 in 0..ASCII_COUNT {
        let b1 = ASCII_START + s1 as u8;
        if !has_byte(tail_mask, b1) {
            continue;
        }
        let (slot1, ref alt1) = alts[s1];
        let mut row = 0_u128;
        for s2 in 0..ASCII_COUNT {
            let b2 = ASCII_START + s2 as u8;
            if !has_byte(tail_mask, b2) {
                continue;
            }
            let (slot2, ref alt2) = alts[s2];
            // Skip `pair_closure_exact` for empty-alternative pairs only when every active
            // `PairPos` subtable was already verified `X_ADVANCE`-only with empty `value_format2`
            // and valid Format 2 class indices across all reachable glyphs.
            if (all_pair_x_advance_only && alt1.is_empty() && alt2.is_empty())
                || pair_closure_exact(&pair_lookups, &reach.glyphs, slot1, alt1, slot2, alt2)
            {
                row |= 1_u128 << b2;
            }
        }
        pairs[s1] = row;
    }
    ExactMasks { single_tail: tail_mask, pair: Some(pairs) }
}

/// Upper bound on `class1_count` / `class2_count` for epoch-stamped `O(1)` dense class interning.
pub(super) const MAX_DENSE_CLASSES: usize = 4096;

pub(super) struct DenseClassMap {
    epoch: u16,
    /// Packed `(epoch << 16) | compact_slot`; epoch `0` is always stale.
    pub(super) entries: Vec<u32>,
}

impl DenseClassMap {
    const fn new() -> Self { Self { epoch: 0, entries: Vec::new() } }

    fn begin(&mut self, class_count: usize) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.entries.fill(0);
            self.epoch = 1;
        }
        if self.entries.len() < class_count {
            self.entries.resize(class_count, 0);
        }
    }

    #[inline]
    fn intern(&mut self, cls: u16, used: &mut Vec<u16>) -> u16 {
        let tag = u32::from(self.epoch) << 16;
        let entry = &mut self.entries[usize::from(cls)];
        if (*entry & 0xFFFF_0000) == tag {
            return *entry as u16;
        }
        let slot = used.len() as u16;
        used.push(cls);
        *entry = tag | u32::from(slot);
        slot
    }
}

#[inline]
fn reset_zeros(buf: &mut Vec<i32>, len: usize) {
    buf.clear();
    buf.resize(len, 0);
}

/// Reusable scratch for `PairPos` Format 2 bounds accumulation across lookups and subtables.
/// Uses [`DenseClassMap`] when `class_count <= MAX_DENSE_CLASSES` and falls back to sort + dedup +
/// `binary_search` on larger sparse tables so malformed fonts cannot trigger `O(65535)` clears.
pub(super) struct PairFmt2Scratch {
    pub(super) c1_slot: Vec<u32>,
    pub(super) c2_slot: Vec<u16>,
    pub(super) used_c1: Vec<u16>,
    pub(super) used_c2: Vec<u16>,
    pub(super) row_min: Vec<i32>,
    pub(super) row_max: Vec<i32>,
    pub(super) col_min: Vec<i32>,
    pub(super) col_max: Vec<i32>,
    pub(super) map1: DenseClassMap,
    pub(super) map2: DenseClassMap,
}

impl PairFmt2Scratch {
    pub(super) const fn new() -> Self {
        Self {
            c1_slot: Vec::new(), c2_slot: Vec::new(), used_c1: Vec::new(), used_c2: Vec::new(),
            row_min: Vec::new(), row_max: Vec::new(), col_min: Vec::new(), col_max: Vec::new(),
            map1: DenseClassMap::new(), map2: DenseClassMap::new(),
        }
    }

    pub(super) fn accumulate(
        &mut self,
        f2: PairPosFormat2<'_>,
        glyphs: &[GlyphId],
        out: &mut PairLookupBounds<'_>,
    ) -> Option<()> {
        if glyphs.is_empty() {
            return Some(());
        }
        let (cov, cd1, cd2) = (f2.coverage(), f2.class_def1(), f2.class_def2());
        let (c1_count, c2_count) = (f2.class1_count(), f2.class2_count());
        let dense1 = usize::from(c1_count) <= MAX_DENSE_CLASSES;
        let dense2 = usize::from(c2_count) <= MAX_DENSE_CLASSES;
        self.c1_slot.clear();
        self.c2_slot.clear();
        self.used_c1.clear();
        self.used_c2.clear();
        self.c1_slot.reserve(glyphs.len());
        self.c2_slot.reserve(glyphs.len());
        if dense1 { self.map1.begin(usize::from(c1_count)); }
        if dense2 { self.map2.begin(usize::from(c2_count)); }
        for &g in glyphs {
            if cov.get(g).is_some() {
                let c1 = cd1.get(g);
                if c1 >= c1_count { return None; }
                let slot = if dense1 { self.map1.intern(c1, &mut self.used_c1) } else { self.used_c1.push(c1); c1 };
                self.c1_slot.push(u32::from(slot));
            } else {
                self.c1_slot.push(NOT_COVERED);
            }
            let c2 = cd2.get(g);
            if c2 >= c2_count { return None; }
            let slot = if dense2 { self.map2.intern(c2, &mut self.used_c2) } else { self.used_c2.push(c2); c2 };
            self.c2_slot.push(slot);
        }
        if !self.used_c1.is_empty() && !f2.value_format2().is_empty() {
            *out.has_value2 = true;
        }
        if !dense1 {
            rune_core::sort::small_sort_unstable_by(&mut self.used_c1, |a, b| a < b);
            self.used_c1.dedup();
        }
        if !dense2 {
            rune_core::sort::small_sort_unstable_by(&mut self.used_c2, |a, b| a < b);
            self.used_c2.dedup();
        }
        reset_zeros(&mut self.row_min, self.used_c1.len());
        reset_zeros(&mut self.row_max, self.used_c1.len());
        reset_zeros(&mut self.col_min, self.used_c2.len());
        reset_zeros(&mut self.col_max, self.used_c2.len());
        for (r, &c1) in self.used_c1.iter().enumerate() {
            for (c, &c2) in self.used_c2.iter().enumerate() {
                let [v1, v2] = f2.values(c1, c2).ok()?;
                let (d1, d2) = (i32::from(v1.x_advance), i32::from(v2.x_advance));
                self.row_min[r] = self.row_min[r].min(d1);
                self.row_max[r] = self.row_max[r].max(d1);
                self.col_min[c] = self.col_min[c].min(d2);
                self.col_max[c] = self.col_max[c].max(d2);
            }
        }
        for (i, (&c1_raw, &c2_raw)) in self.c1_slot.iter().zip(&self.c2_slot).enumerate() {
            if c1_raw != NOT_COVERED {
                let r = if dense1 { c1_raw as usize } else { self.used_c1.binary_search(&(c1_raw as u16)).ok()? };
                out.min1[i] = out.min1[i].min(self.row_min[r]);
                out.max1[i] = out.max1[i].max(self.row_max[r]);
            }
            let c = if dense2 { usize::from(c2_raw) } else { self.used_c2.binary_search(&c2_raw).ok()? };
            out.min2[i] = out.min2[i].min(self.col_min[c]);
            out.max2[i] = out.max2[i].max(self.col_max[c]);
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use rune_core::HashMap as FxHashMap;

    use super::*;
    use crate::engine::ascii_table::AdvanceBounds;

    fn push_u16(out: &mut Vec<u8>, v: u16) {
        out.extend_from_slice(&v.to_be_bytes());
    }

    fn build_gpos_pair_fmt1(g1: u16, vf1: u16, recs: &[(u16, i16, Option<i16>)]) -> Vec<u8> {
        let mut b = Vec::new();
        // GPOS 1.0 header (10 bytes): scriptList=10, featureList=12, lookupList=14.
        for v in [1_u16, 0, 10, 12, 14] {
            push_u16(&mut b, v);
        }
        push_u16(&mut b, 0); // ScriptList count
        push_u16(&mut b, 0); // FeatureList count
        // LookupList at 14: count=1, offset[0]=4 -> Lookup at 18.
        push_u16(&mut b, 1);
        push_u16(&mut b, 4);
        // Lookup at 18: type=2 (Pair), flag=0, subTableCount=1, offset[0]=8 -> Subtable at 26.
        for v in [2_u16, 0, 1, 8] {
            push_u16(&mut b, v);
        }
        // PairPosFormat1 at 26: fmt=1, covOff=12 (at 38), vf1, vf2=0, pairSetCount=1, psOff=18 (at 44).
        for v in [1_u16, 12, vf1, 0, 1, 18] {
            push_u16(&mut b, v);
        }
        // CoverageFormat1 at 38: fmt=1, count=1, glyph=g1.
        for v in [1_u16, 1, g1] {
            push_u16(&mut b, v);
        }
        // PairSet at 44: count, then records.
        push_u16(&mut b, recs.len() as u16);
        for &(g2, xa, ya) in recs {
            push_u16(&mut b, g2);
            push_u16(&mut b, xa as u16);
            if let Some(y) = ya {
                push_u16(&mut b, y as u16);
            }
        }
        b
    }

    fn build_gpos_single_fmt1(g1: u16, vf: u16, xa: i16, ya: i16) -> Vec<u8> {
        let mut b = Vec::new();
        for v in [1_u16, 0, 10, 12, 14, 0, 0, 1, 4, 1, 0, 1, 8] {
            push_u16(&mut b, v);
        }
        // SinglePosFormat1 at 26: fmt=1, covOff=10 (at 36), vf, xAdvance, yAdvance.
        for v in [1_u16, 10, vf, xa as u16, ya as u16, 1, 1, g1] {
            push_u16(&mut b, v);
        }
        b
    }

    fn reach_of(gids: &[u16]) -> Reachable {
        let mut index_of = FxHashMap::default();
        let glyphs: Vec<GlyphId> = gids.iter().copied().map(GlyphId::new).collect();
        for (i, &g) in glyphs.iter().enumerate() {
            index_of.insert(g, i);
        }
        Reachable {
            glyphs,
            raw_adv: vec![500; gids.len()],
            index_of,
        }
    }

    #[test]
    fn rejects_unsorted_or_duplicate_pair_format1_and_checks_y_advance() {
        let reach = reach_of(&[5, 10, 20]);
        // Unsorted and duplicate PairSet records must fail closed (`None`).
        for bad_recs in [
            &[(20, -10, None), (10, -20, None)][..],
            &[(10, -10, None), (10, -20, None)][..],
        ] {
            let bytes = build_gpos_pair_fmt1(5, 0x0004, bad_recs);
            let gpos = Gpos::parse(&bytes).expect("parse gpos");
            assert!(collect_gpos_tables(Some(&gpos), &[0], &reach).is_none());
        }
        // Sorted PairSet with `y_advance != 0` (`vf1 = X_ADVANCE | Y_ADVANCE = 0x000C`) must be
        // rejected even when neither glyph has `GSUB` alternatives.
        let bytes = build_gpos_pair_fmt1(5, 0x000C, &[(10, -10, Some(0)), (20, -10, Some(5))]);
        let gpos = Gpos::parse(&bytes).expect("parse gpos");
        let tbl = collect_gpos_tables(Some(&gpos), &[0], &reach).expect("sorted");
        assert!(!tbl.all_pair_x_advance_only);
        assert!(pair_closure_exact(&tbl.pair_lookups, &reach.glyphs, 0, &[], 1, &[]));
        assert!(!pair_closure_exact(&tbl.pair_lookups, &reach.glyphs, 0, &[], 2, &[]));

        // Strictly `X_ADVANCE`-only PairSet sets `all_pair_x_advance_only` and binary-searches hits/misses.
        let x_reach = reach_of(&[4, 5, 8, 9, 10, 15, 20, 25]);
        let x_bytes = build_gpos_pair_fmt1(5, 0x0004, &[(8, -5, None), (10, -10, None), (20, 7, None)]);
        let x_gpos = Gpos::parse(&x_bytes).expect("parse x-only gpos");
        let x_tbl = collect_gpos_tables(Some(&x_gpos), &[0], &x_reach).expect("x-only sorted");
        assert!(x_tbl.all_pair_x_advance_only);
        assert_eq!(x_tbl.pair_lookups.iter().count(), 1);
        let first_lookup = x_tbl.pair_lookups.iter().next().expect("one pair lookup");
        let i5 = x_reach.index_of[&GlyphId::new(5)];
        for (g2, want) in [(4, 0), (8, -5), (9, 0), (10, -10), (15, 0), (20, 7), (25, 0)] {
            let gid2 = GlyphId::new(g2);
            assert_eq!(lookup_pair_x(first_lookup, i5, x_reach.index_of[&gid2], gid2), Some(want));
        }

        // SinglePos with `y_advance != 0` marks the slot glyph bad (`sp_bad`).
        let sp_bytes = build_gpos_single_fmt1(5, 0x000C, 0, 7);
        let sp_gpos = Gpos::parse(&sp_bytes).expect("parse single");
        let sp_tbl = collect_gpos_tables(Some(&sp_gpos), &[0], &reach).expect("single");
        assert_eq!(sp_tbl.sp_bad, vec![true, false, false]);
        assert_eq!(sp_tbl.pair_lookups.subs.capacity(), 0);
        assert_eq!(sp_tbl.pair_lookups.offs.capacity(), 0);
        assert_eq!(sp_tbl.pair_lookups.iter().count(), 0);

        // `AdvanceBounds::heap_bytes` counts the boxed `exact_pair_mask` (1,520 bytes) only once initialized.
        let ab = AdvanceBounds {
            single_min: [0; ASCII_COUNT],
            single_max: [0; ASCII_COUNT],
            lig2_min: [0; ASCII_COUNT],
            lig2_max: [0; ASCII_COUNT],
            min: [0; ASCII_COUNT],
            max: [0; ASCII_COUNT],
            gsub_mutable_mask: 0,
            ligature_mask: 0,
            exact_masks: std::sync::OnceLock::new(),
            has_pair_value2: false,
        };
        assert_eq!(ab.heap_bytes(), std::mem::size_of::<AdvanceBounds>());
        assert!(ab.exact_masks_if_init().is_none());
        assert!(ab.exact_masks.set(ExactMasks { single_tail: 0, pair: Some(Box::new([0; ASCII_COUNT])) }).is_ok());
        assert!(ab.exact_masks_if_init().is_some());
        assert_eq!(
            ab.heap_bytes(),
            std::mem::size_of::<AdvanceBounds>() + std::mem::size_of::<[u128; ASCII_COUNT]>()
        );
    }
}
