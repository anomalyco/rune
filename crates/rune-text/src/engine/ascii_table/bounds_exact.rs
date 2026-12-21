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

use rune_font::audit::{Gdef, Gpos, Gsub, PairPos, PairPosFormat1, PositionSubtables, SinglePos, ValueFormat};
use rune_font::{Feature, FontRef, GlyphId};

use super::bounds::{BoundsInput, LigEdges, MAX_REACHABLE_GLYPHS, Reachable, collect_gsub_closure};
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

#[inline]
fn bit_set(bits: &mut [u64; REACH_WORDS], idx: usize) -> bool {
    let mask = 1_u64 << (idx & 63);
    let word = &mut bits[idx >> 6];
    let added = (*word & mask) == 0;
    *word |= mask;
    added
}

/// Flat CSR storage for active `GPOS` `PairPos` lookup subtables (zero heap allocation when empty).
struct PairLookups<'f> {
    subs: Vec<PairPos<'f>>,
    offs: Vec<u32>,
}

impl<'f> PairLookups<'f> {
    const fn new() -> Self {
        Self { subs: Vec::new(), offs: Vec::new() }
    }

    #[inline]
    fn iter(&self) -> impl Iterator<Item = &[PairPos<'f>]> {
        self.offs.windows(2).map(|w| &self.subs[w[0] as usize..w[1] as usize])
    }
}

struct GposExactTables<'f> {
    sp_adv: Vec<i32>,
    sp_bad: Vec<bool>,
    pair_lookups: PairLookups<'f>,
    all_pair_x_advance_only: bool,
}

/// Validates that every `PairPos` Format 1 `PairSet` reachable from `reach.glyphs` has strictly
/// ascending `second_glyph` IDs (the precondition of `rune-font`'s binary search in `gpos_pair.rs`)
/// and an empty `value_format2`.
fn validate_pair_format1(f1: &PairPosFormat1<'_>, reach: &Reachable) -> Option<()> {
    let cov = f1.coverage();
    for &g in &reach.glyphs {
        let Some(ci) = cov.get(g) else {
            continue;
        };
        if !f1.value_format2().is_empty() {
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
    }
    Some(())
}

/// Evaluates one `PairPos` lookup (first matching subtable, OpenType order) on `(g1, g2)`.
/// Assumes Format 1 pair sets covered by `reach.glyphs` were already validated strictly ascending
/// by [`validate_pair_format1`], so early exit on `Ordering::Greater` matches `rune-font`'s
/// binary search identically.
fn lookup_pair_x(subs: &[PairPos<'_>], g1: GlyphId, g2: GlyphId) -> Option<i32> {
    for sub in subs {
        match sub {
            PairPos::Format1(f1) => {
                let Some(ci) = f1.coverage().get(g1) else {
                    continue;
                };
                if !f1.value_format2().is_empty() {
                    return None;
                }
                let set = f1.pair_set(usize::from(ci)).ok()?;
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
            PairPos::Format2(f2) => {
                if f2.coverage().get(g1).is_none() {
                    continue;
                }
                if !f2.value_format2().is_empty() {
                    return None;
                }
                let (c1, c2) = (f2.class_def1().get(g1), f2.class_def2().get(g2));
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

fn total_pair_x(lookups: &PairLookups<'_>, g1: GlyphId, g2: GlyphId) -> Option<i32> {
    let mut sum = 0_i32;
    for subs in lookups.iter() {
        sum = sum.checked_add(lookup_pair_x(subs, g1, g2)?)?;
    }
    Some(sum)
}

fn collect_gpos_tables<'f>(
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
                    let sub = sub.ok()?;
                    match &sub {
                        PairPos::Format1(f1) => {
                            validate_pair_format1(f1, reach)?;
                            if !f1.value_format2().is_empty()
                                || (f1.value_format1().bits() & !ValueFormat::X_ADVANCE.bits()) != 0
                            {
                                all_pair_x_advance_only = false;
                            }
                        }
                        PairPos::Format2(f2) => {
                            if !f2.value_format2().is_empty()
                                || (f2.value_format1().bits() & !ValueFormat::X_ADVANCE.bits()) != 0
                                || !reach.glyphs.iter().all(|&g| {
                                    f2.class_def2().get(g) < f2.class2_count()
                                        && (f2.coverage().get(g).is_none()
                                            || f2.class_def1().get(g) < f2.class1_count())
                                })
                            {
                                all_pair_x_advance_only = false;
                            }
                        }
                    }
                    pair_lookups.subs.push(sub);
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

fn pair_closure_exact(
    lookups: &PairLookups<'_>,
    slot1: GlyphId,
    alt1: &[GlyphId],
    slot2: GlyphId,
    alt2: &[GlyphId],
) -> bool {
    let Some(base_k) = total_pair_x(lookups, slot1, slot2) else {
        return false;
    };
    for &g1 in alt1 {
        if total_pair_x(lookups, g1, slot2) != Some(base_k) {
            return false;
        }
    }
    for &g2 in alt2 {
        if total_pair_x(lookups, slot1, g2) != Some(base_k) {
            return false;
        }
    }
    for &g1 in alt1 {
        for &g2 in alt2 {
            if total_pair_x(lookups, g1, g2) != Some(base_k) {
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
    let mut alts: Vec<(GlyphId, SlotReach)> = vec![(GlyphId::NOTDEF, SlotReach::new()); ASCII_COUNT];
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
        let mut slot_alts = SlotReach::new();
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
            slot_alts.push(reach.glyphs[gi]);
        }
        if ok {
            tail_mask |= 1_u128 << b;
            alts[s] = (slot_g, slot_alts);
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
                || pair_closure_exact(&pair_lookups, slot1, alt1, slot2, alt2)
            {
                row |= 1_u128 << b2;
            }
        }
        pairs[s1] = row;
    }
    ExactMasks { single_tail: tail_mask, pair: Some(pairs) }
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
        assert!(pair_closure_exact(&tbl.pair_lookups, GlyphId::new(5), &[], GlyphId::new(10), &[]));
        assert!(!pair_closure_exact(&tbl.pair_lookups, GlyphId::new(5), &[], GlyphId::new(20), &[]));

        // Strictly `X_ADVANCE`-only PairSet sets `all_pair_x_advance_only` and binary-searches hits/misses.
        let x_bytes = build_gpos_pair_fmt1(5, 0x0004, &[(8, -5, None), (10, -10, None), (20, 7, None)]);
        let x_gpos = Gpos::parse(&x_bytes).expect("parse x-only gpos");
        let x_tbl = collect_gpos_tables(Some(&x_gpos), &[0], &reach).expect("x-only sorted");
        assert!(x_tbl.all_pair_x_advance_only);
        assert_eq!(x_tbl.pair_lookups.iter().count(), 1);
        let first_lookup = x_tbl.pair_lookups.iter().next().expect("one pair lookup");
        for (g2, want) in [(4, 0), (8, -5), (9, 0), (10, -10), (15, 0), (20, 7), (25, 0)] {
            assert_eq!(lookup_pair_x(first_lookup, GlyphId::new(5), GlyphId::new(g2)), Some(want));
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
