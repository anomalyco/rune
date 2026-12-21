//! Fail-closed per-byte font-unit advance upper bounds for printable ASCII under active
//! `GSUB`/`GPOS` shaping, guaranteeing deferred single-line rows that miss `can_shape` cannot
//! silently expand past `max_width` and wrap.

#![forbid(unsafe_code)]

use std::sync::OnceLock;

use rune_core::HashMap as FxHashMap;
use rune_font::audit::{Gpos, Gsub, LookupFlag, PairPos, PositionSubtables, SubstitutionSubtables};
use rune_font::{FontRef, GlyphId};

use super::audit::AuditState;
use super::bounds_exact::ExactMasks;
use super::{ASCII_COUNT, ASCII_START, has_byte};

/// Sentinel in `AsciiShapeTable::max_x_advance` indicating no verified bound for that byte.
pub(crate) const UNBOUNDED_ADVANCE: i32 = i32::MAX;

/// Sound static per-byte font-unit advance bounds for printable ASCII under active `GSUB`/`GPOS`
/// shaping.
///
/// `single_min`/`single_max` hold when a byte cannot participate in a ligature (run length 1),
/// `lig2_min`/`lig2_max` hold inside a maximal ligature-eligible run of length 2 (only ligatures
/// consuming `<= 2` source bytes can apply), and `min`/`max` hold for arbitrary run lengths.
/// Entries equal to [`UNBOUNDED_ADVANCE`] mark an unverified byte (fail closed).
pub(crate) struct AdvanceBounds {
    pub(crate) single_min: [i32; ASCII_COUNT],
    pub(crate) single_max: [i32; ASCII_COUNT],
    pub(crate) lig2_min: [i32; ASCII_COUNT],
    pub(crate) lig2_max: [i32; ASCII_COUNT],
    pub(crate) min: [i32; ASCII_COUNT],
    pub(crate) max: [i32; ASCII_COUNT],
    /// Printable ASCII bytes whose `cmap` glyph may be substituted by GSUB (`Single` or `Ligature`),
    /// differs from `slot_gid`, or is ineligible.
    pub(crate) gsub_mutable_mask: u128,
    /// Printable ASCII bytes whose reachable glyph set contains a component of any active ligature,
    /// or that are ineligible.
    pub(crate) ligature_mask: u128,
    /// Lazily computed isolated-glyph and pair advance-invariance masks (zero cost until needed).
    pub(super) exact_masks: OnceLock<ExactMasks>,
    /// `true` when any active GPOS `PairPos` subtable covering a reachable glyph has a non-empty
    /// `value_format2` (so shaping could advance by two glyphs and affect a following clean byte).
    pub(crate) has_pair_value2: bool,
}

impl AdvanceBounds {
    #[inline]
    pub(crate) fn exact_masks_if_init(&self) -> Option<&ExactMasks> {
        self.exact_masks.get()
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        std::mem::size_of_val(self) + self.exact_masks.get().map_or(0, ExactMasks::heap_bytes)
    }
}

pub(super) const MAX_REACHABLE_GLYPHS: usize = 512;
const MAX_CLOSURE_ITERS: usize = 64;
const MAX_RELAX_ITERS: usize = 64;
const MIRROR_PAIRS: [(u8, u8); 4] = [(b'(', b')'), (b'<', b'>'), (b'[', b']'), (b'{', b'}')];

pub(super) struct BoundsInput<'a, 'f> {
    pub font: &'a FontRef<'f>,
    pub gsub: Option<&'a Gsub<'f>>,
    pub gpos: Option<&'a Gpos<'f>>,
    pub cmap_gids: &'a [GlyphId; ASCII_COUNT],
    pub slot_gids: &'a [GlyphId],
    pub base_x_advance: &'a [i32; ASCII_COUNT],
    pub eligible: u128,
    pub has_nonzero_coords: bool,
    pub has_language: bool,
    pub has_legacy_kern_active: bool,
    pub state: &'a AuditState,
}

pub(super) struct Reachable {
    pub(super) glyphs: Vec<GlyphId>,
    pub(super) raw_adv: Vec<i32>,
    pub(super) index_of: FxHashMap<GlyphId, usize>,
}

impl Reachable {
    pub(super) fn new() -> Self {
        Self {
            glyphs: Vec::with_capacity(ASCII_COUNT + 32),
            raw_adv: Vec::with_capacity(ASCII_COUNT + 32),
            index_of: FxHashMap::default(),
        }
    }

    #[inline]
    pub(super) fn insert(&mut self, gid: GlyphId, adv_of: &impl Fn(GlyphId) -> Option<u16>, is_mark: &impl Fn(GlyphId) -> bool) -> Option<usize> {
        self.insert_dyn(gid, adv_of, is_mark)
    }

    #[inline(never)]
    fn insert_dyn(&mut self, gid: GlyphId, adv_of: &dyn Fn(GlyphId) -> Option<u16>, is_mark: &dyn Fn(GlyphId) -> bool) -> Option<usize> {
        if let Some(&idx) = self.index_of.get(&gid) {
            return Some(idx);
        }
        if self.glyphs.len() >= MAX_REACHABLE_GLYPHS || is_mark(gid) {
            return None;
        }
        let adv = i32::from(adv_of(gid)?);
        let idx = self.glyphs.len();
        self.glyphs.push(gid);
        self.raw_adv.push(adv);
        self.index_of.insert(gid, idx);
        Some(idx)
    }
}

/// Flat CSR ligature edges (`components -> target` index); zero heap allocation when empty.
pub(super) struct LigEdges { comps: Vec<u16>, edges: Vec<(u32, u16, u16)> }

impl LigEdges {
    #[inline] pub(super) const fn new() -> Self { Self { comps: Vec::new(), edges: Vec::new() } }
    #[inline] pub(super) fn iter(&self) -> impl Iterator<Item = (&[u16], usize)> {
        self.edges.iter().map(|&(s, n, t)| (&self.comps[s as usize..s as usize + usize::from(n)], usize::from(t)))
    }
}

struct RelaxGraph<'a, 'b, 'f> {
    reach: &'a Reachable,
    single_edges: &'a [(usize, usize)],
    lig_edges: &'a LigEdges,
    inp: &'a BoundsInput<'b, 'f>,
}

fn lig_fits(comps: &[u16], src_len: Option<&[usize]>, max_lig: usize) -> bool {
    src_len.is_none_or(|sl| comps.iter().fold(0_usize, |a, &c| a.saturating_add(sl[usize::from(c)])) <= max_lig)
}

/// Computes sound lower and upper bounds in font units on the advance contributed by each printable
/// ASCII byte under the audited `GSUB`/`GPOS` lookups, or returns `None` to fail closed.
pub(super) fn compute_advance_bounds(
    inp: &BoundsInput<'_, '_>,
    is_mark: &impl Fn(GlyphId) -> bool,
) -> Option<AdvanceBounds> {
    if inp.has_nonzero_coords
        || inp.has_language
        || inp.has_legacy_kern_active
        || inp.state.any_skip_non_marks
        || inp.state.nested_unsafe
    {
        return None;
    }
    let hmtx = inp.font.hmtx().ok()?;
    let adv_of = |g: GlyphId| hmtx.advance(g);
    let mut reach = Reachable::new();
    let (mut single_edges, mut lig_edges) = (Vec::new(), LigEdges::new());
    for s in 0..ASCII_COUNT {
        let b = ASCII_START + s as u8;
        if !has_byte(inp.eligible, b) || inp.cmap_gids[s] == GlyphId::NOTDEF {
            continue;
        }
        let ci = reach.insert(inp.cmap_gids[s], &adv_of, is_mark)?;
        if inp.slot_gids[s] != inp.cmap_gids[s] {
            single_edges.push((ci, reach.insert(inp.slot_gids[s], &adv_of, is_mark)?));
        }
    }
    if let Some(gsub) = inp.gsub {
        collect_gsub_closure(
            gsub,
            &inp.state.gsub_active,
            &inp.state.gsub_nested,
            &adv_of,
            is_mark,
            &mut reach,
            &mut single_edges,
            &mut lig_edges,
        )?;
    }
    let (gpos_min, gpos_max, has_pair_value2) =
        accumulate_gpos_bounds(inp.gpos, &inp.state.gpos_active, &reach)?;
    let g = RelaxGraph {
        reach: &reach,
        single_edges: &single_edges,
        lig_edges: &lig_edges,
        inp,
    };
    let max = relax_max(&g, &gpos_max, None, usize::MAX)?;
    let sl = compute_min_source_len(&g);
    let single_max = sl
        .as_deref()
        .and_then(|s| relax_max(&g, &gpos_max, Some(s), 1))
        .unwrap_or(max);
    let lig2_max = sl
        .as_deref()
        .and_then(|s| relax_max(&g, &gpos_max, Some(s), 2))
        .unwrap_or(max);
    let min = relax_min(&g, &gpos_min, None, usize::MAX);
    let tighten = |k| {
        sl.as_deref().map_or(min, |s| {
            fallback_min(relax_min(&g, &gpos_min, Some(s), k), &min)
        })
    };
    let (gsub_mutable_mask, ligature_mask) = compute_gsub_masks(&g);
    Some(AdvanceBounds {
        single_min: tighten(1), single_max, lig2_min: tighten(2), lig2_max, min, max,
        gsub_mutable_mask, ligature_mask, exact_masks: OnceLock::new(), has_pair_value2,
    })
}

fn fallback_min(mut tight: [i32; ASCII_COUNT], wide: &[i32; ASCII_COUNT]) -> [i32; ASCII_COUNT] {
    for (t, &w) in tight.iter_mut().zip(wide) {
        if *t == UNBOUNDED_ADVANCE {
            *t = w;
        }
    }
    tight
}

fn compute_min_source_len(g: &RelaxGraph<'_, '_, '_>) -> Option<Vec<usize>> {
    let mut len = vec![usize::MAX / 4; g.reach.glyphs.len()];
    for s in 0..ASCII_COUNT {
        if has_byte(g.inp.eligible, ASCII_START + s as u8) && g.inp.cmap_gids[s] != GlyphId::NOTDEF
        {
            len[g.reach.index_of[&g.inp.cmap_gids[s]]] = 1;
        }
    }
    for _ in 0..MAX_RELAX_ITERS {
        let mut changed = false;
        for &(a, b) in g.single_edges {
            if len[a] < len[b] {
                len[b] = len[a];
                changed = true;
            }
        }
        for (comps, lg) in g.lig_edges.iter() {
            let sum = comps.iter().fold(0_usize, |acc, &c| acc.saturating_add(len[usize::from(c)]));
            if sum < len[lg] {
                len[lg] = sum;
                changed = true;
            }
        }
        if !changed {
            return Some(len);
        }
    }
    None
}

fn relax_max(
    g: &RelaxGraph<'_, '_, '_>,
    gpos_max: &[i32],
    sl: Option<&[usize]>,
    max_lig: usize,
) -> Option<[i32; ASCII_COUNT]> {
    let mut pot = Vec::with_capacity(g.reach.glyphs.len());
    for (&raw, &ex) in g.reach.raw_adv.iter().zip(gpos_max) {
        pot.push(raw.checked_add(ex)?);
    }
    let mut converged = false;
    for _ in 0..MAX_RELAX_ITERS {
        let mut changed = false;
        for &(a, b) in g.single_edges {
            if pot[a] < pot[b] {
                pot[a] = pot[b];
                changed = true;
            }
        }
        for (comps, lg) in g.lig_edges.iter() {
            if !lig_fits(comps, sl, max_lig) {
                continue;
            }
            let first = usize::from(*comps.first()?);
            let sum: i64 = comps.iter().map(|&c| i64::from(pot[usize::from(c)])).sum();
            let target = i64::from(pot[lg]);
            if sum < target {
                pot[first] =
                    i32::try_from(i64::from(pot[first]).checked_add(target - sum)?).ok()?;
                changed = true;
            }
        }
        if !changed {
            converged = true;
            break;
        }
    }
    if !converged {
        return None;
    }
    let mut out = [UNBOUNDED_ADVANCE; ASCII_COUNT];
    for s in 0..ASCII_COUNT {
        if !has_byte(g.inp.eligible, ASCII_START + s as u8) || g.inp.cmap_gids[s] == GlyphId::NOTDEF
        {
            continue;
        }
        let v = pot[g.reach.index_of[&g.inp.cmap_gids[s]]];
        if v < g.inp.base_x_advance[s] {
            return None;
        }
        if (0..UNBOUNDED_ADVANCE).contains(&v) {
            out[s] = v;
        }
    }
    for (a, b) in MIRROR_PAIRS {
        let (sa, sb) = (usize::from(a - ASCII_START), usize::from(b - ASCII_START));
        let m = out[sa].max(out[sb]);
        out[sa] = m;
        out[sb] = m;
    }
    Some(out)
}

fn drain_min_excess(pot: &mut [i32], comps: &[u16], mut excess: i64) -> Option<()> {
    if comps.is_empty() {
        return None;
    }
    let cap = (excess as u64).div_ceil(comps.len() as u64) as i64;
    for pass in 0..2 {
        for &c in comps {
            if excess <= 0 {
                return Some(());
            }
            let ci = usize::from(c);
            let cur = i64::from(pot[ci]);
            if cur <= 0 {
                continue;
            }
            let mult = comps.iter().filter(|&&x| x == c).count() as u64;
            let drop = if pass == 0 {
                cur.min(cap)
            } else {
                cur.min((excess as u64).div_ceil(mult) as i64)
            };
            pot[ci] = i32::try_from(cur - drop).ok()?;
            excess -= drop * (mult as i64);
        }
    }
    if excess > 0 {
        let first = *comps.first()?;
        let fi = usize::from(first);
        let mult = comps.iter().filter(|&&x| x == first).count() as u64;
        let drop = (excess as u64).div_ceil(mult) as i64;
        pot[fi] = i32::try_from(i64::from(pot[fi]).checked_sub(drop)?).ok()?;
    }
    Some(())
}

fn relax_min(
    g: &RelaxGraph<'_, '_, '_>,
    gpos_min: &[i32],
    sl: Option<&[usize]>,
    max_lig: usize,
) -> [i32; ASCII_COUNT] {
    let fail = [UNBOUNDED_ADVANCE; ASCII_COUNT];
    let mut pot = Vec::with_capacity(g.reach.glyphs.len());
    for (&raw, &ex) in g.reach.raw_adv.iter().zip(gpos_min) {
        let Some(v) = raw.checked_add(ex) else {
            return fail;
        };
        pot.push(v);
    }
    let mut converged = false;
    for _ in 0..MAX_RELAX_ITERS {
        let mut changed = false;
        for &(a, b) in g.single_edges {
            if pot[a] > pot[b] {
                pot[a] = pot[b];
                changed = true;
            }
        }
        for (comps, lg) in g.lig_edges.iter() {
            if !lig_fits(comps, sl, max_lig) {
                continue;
            }
            let sum: i64 = comps.iter().map(|&c| i64::from(pot[usize::from(c)])).sum();
            let target = i64::from(pot[lg]);
            if sum > target {
                if drain_min_excess(&mut pot, comps, sum - target).is_none() {
                    return fail;
                }
                changed = true;
            }
        }
        if !changed {
            converged = true;
            break;
        }
    }
    if !converged {
        return fail;
    }
    let mut out = fail;
    for s in 0..ASCII_COUNT {
        if !has_byte(g.inp.eligible, ASCII_START + s as u8) || g.inp.cmap_gids[s] == GlyphId::NOTDEF
        {
            continue;
        }
        let v = pot[g.reach.index_of[&g.inp.cmap_gids[s]]];
        if (0..UNBOUNDED_ADVANCE).contains(&v) && v <= g.inp.base_x_advance[s] {
            out[s] = v;
        }
    }
    for (a, b) in MIRROR_PAIRS {
        let (sa, sb) = (usize::from(a - ASCII_START), usize::from(b - ASCII_START));
        let m = if out[sa] == UNBOUNDED_ADVANCE || out[sb] == UNBOUNDED_ADVANCE {
            UNBOUNDED_ADVANCE
        } else {
            out[sa].min(out[sb])
        };
        out[sa] = m;
        out[sb] = m;
    }
    out
}

fn compute_gsub_masks(g: &RelaxGraph<'_, '_, '_>) -> (u128, u128) {
    let n = g.reach.glyphs.len();
    let (mut is_single, mut is_lig) = (vec![false; n], vec![false; n]);
    for &(a, _) in g.single_edges {
        is_single[a] = true;
    }
    for (comps, _) in g.lig_edges.iter() {
        for &c in comps {
            is_lig[usize::from(c)] = true;
        }
    }
    let mut converged = false;
    for _ in 0..MAX_RELAX_ITERS {
        let mut changed = false;
        for &(a, b) in g.single_edges {
            if is_lig[b] && !is_lig[a] {
                is_lig[a] = true;
                changed = true;
            }
        }
        if !changed {
            converged = true;
            break;
        }
    }
    if !converged {
        return (u128::MAX, u128::MAX);
    }
    let (mut mut_mask, mut lig_mask) = (0_u128, 0_u128);
    for s in 0..ASCII_COUNT {
        let (b, bit) = (ASCII_START + s as u8, 1_u128 << (ASCII_START + s as u8));
        if !has_byte(g.inp.eligible, b) || g.inp.cmap_gids[s] == GlyphId::NOTDEF {
            mut_mask |= bit;
            lig_mask |= bit;
            continue;
        }
        let ci = g.reach.index_of[&g.inp.cmap_gids[s]];
        if is_single[ci] || is_lig[ci] || g.inp.slot_gids[s] != g.inp.cmap_gids[s] {
            mut_mask |= bit;
        }
        if is_lig[ci] {
            lig_mask |= bit;
        }
    }
    for (a, b) in MIRROR_PAIRS {
        let pair = (1_u128 << a) | (1_u128 << b);
        if (mut_mask & pair) != 0 {
            mut_mask |= pair;
        }
        if (lig_mask & pair) != 0 {
            lig_mask |= pair;
        }
    }
    (mut_mask, lig_mask)
}

#[derive(Clone, Copy)]
struct GlyphQueries<'a> { adv_of: &'a dyn Fn(GlyphId) -> Option<u16>, is_mark: &'a dyn Fn(GlyphId) -> bool }

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn collect_gsub_closure(gsub: &Gsub<'_>, gsub_active: &[u16], gsub_nested: &[u16], adv_of: &impl Fn(GlyphId) -> Option<u16>, is_mark: &impl Fn(GlyphId) -> bool, reach: &mut Reachable, single_edges: &mut Vec<(usize, usize)>, lig_edges: &mut LigEdges) -> Option<()> {
    collect_gsub_closure_dyn(gsub, gsub_active, gsub_nested, GlyphQueries { adv_of, is_mark }, reach, single_edges, lig_edges)
}

#[inline(never)]
fn collect_gsub_closure_dyn(gsub: &Gsub<'_>, gsub_active: &[u16], gsub_nested: &[u16], q: GlyphQueries<'_>, reach: &mut Reachable, single_edges: &mut Vec<(usize, usize)>, lig_edges: &mut LigEdges) -> Option<()> {
    let lookups = gsub.lookup_list().ok()?;
    let mut all = Vec::with_capacity(gsub_active.len() + gsub_nested.len());
    all.extend_from_slice(gsub_active);
    all.extend_from_slice(gsub_nested);
    rune_core::sort::small_sort_unstable_by(&mut all, |a, b| a < b);
    all.dedup();

    let mut single_lookups = Vec::new();
    let mut lig_lookups = Vec::new();
    let mut forbid_lookups = Vec::new();
    for li in all {
        let lookup = lookups.get(usize::from(li)).ok()?;
        let flag = lookup.lookup_flag();
        if flag.contains(LookupFlag::IGNORE_BASE_GLYPHS)
            || flag.contains(LookupFlag::IGNORE_LIGATURES)
        {
            return None;
        }
        match lookup.subtables().ok()? {
            SubstitutionSubtables::EmptyExtension => {}
            SubstitutionSubtables::Single(_) => single_lookups.push(li),
            SubstitutionSubtables::Ligature(_) => lig_lookups.push(li),
            SubstitutionSubtables::Multiple(_)
            | SubstitutionSubtables::Alternate(_)
            | SubstitutionSubtables::Reverse(_) => forbid_lookups.push(li),
            SubstitutionSubtables::Contextual(_) | SubstitutionSubtables::ChainContextual(_) => {
                if gsub_active.binary_search(&li).is_err() {
                    return None;
                }
            }
        }
    }

    let mut scan_start = 0_usize;
    let mut closed = false;
    for _ in 0..MAX_CLOSURE_ITERS {
        let prev_len = reach.glyphs.len();
        for &li in &single_lookups {
            let SubstitutionSubtables::Single(subs) =
                lookups.get(usize::from(li)).ok()?.subtables().ok()?
            else {
                return None;
            };
            for sub in subs.iter() {
                let sub = sub.ok()?;
                for idx in scan_start..prev_len {
                    let g = reach.glyphs[idx];
                    if let Some(next) = sub.apply(g).ok()? {
                        let next_idx = reach.insert_dyn(next, q.adv_of, q.is_mark)?;
                        if next_idx != idx {
                            single_edges.push((idx, next_idx));
                        }
                    }
                }
            }
        }
        for &li in &lig_lookups {
            let SubstitutionSubtables::Ligature(subs) =
                lookups.get(usize::from(li)).ok()?.subtables().ok()?
            else {
                return None;
            };
            for sub in subs.iter() {
                let sub = sub.ok()?;
                let cov = sub.coverage();
                let lsets = sub.ligature_sets();
                for idx in 0..prev_len {
                    let g0 = reach.glyphs[idx];
                    let Some(ci) = cov.get(g0) else { continue };
                    let lset = lsets.get(usize::from(ci)).ok()?;
                    for lig in lset.ligatures().iter() {
                        let lig = lig.ok()?;
                        let trailing = lig.component_glyph_ids();
                        let mut has_new = idx >= scan_start;
                        let mut all_in = true;
                        for c in trailing.iter() {
                            match reach.index_of.get(&c).copied() {
                                Some(c_idx) if c_idx < prev_len => has_new |= c_idx >= scan_start,
                                _ => {
                                    all_in = false;
                                    break;
                                }
                            }
                        }
                        if !all_in || !has_new {
                            continue;
                        }
                        let start = u32::try_from(lig_edges.comps.len()).ok()?;
                        let len = trailing.len().checked_add(1).and_then(|k| u16::try_from(k).ok())?;
                        let first = u16::try_from(idx).ok()?;
                        let target = u16::try_from(reach.insert_dyn(lig.ligature_glyph(), q.adv_of, q.is_mark)?).ok()?;
                        lig_edges.comps.reserve(usize::from(len));
                        lig_edges.comps.push(first);
                        for c in trailing.iter() { lig_edges.comps.push(u16::try_from(reach.index_of[&c]).ok()?); }
                        lig_edges.edges.push((start, len, target));
                    }
                }
            }
        }
        if reach.glyphs.len() == prev_len {
            closed = true;
            break;
        }
        scan_start = prev_len;
    }
    if !closed {
        return None;
    }

    for li in forbid_lookups {
        let covered = match lookups.get(usize::from(li)).ok()?.subtables().ok()? {
            SubstitutionSubtables::Multiple(subs) => {
                any_coverage_hits(&mut subs.iter().map(|r| r.map(|s| s.coverage())), &reach.glyphs)?
            }
            SubstitutionSubtables::Alternate(subs) => {
                any_coverage_hits(&mut subs.iter().map(|r| r.map(|s| s.coverage())), &reach.glyphs)?
            }
            SubstitutionSubtables::Reverse(subs) => {
                any_coverage_hits(&mut subs.iter().map(|r| r.map(|s| s.coverage())), &reach.glyphs)?
            }
            _ => return None,
        };
        if covered {
            return None;
        }
    }
    Some(())
}

#[inline(never)]
fn any_coverage_hits(covs: &mut dyn Iterator<Item = Result<rune_font::audit::Coverage<'_>, rune_font::FontError>>, glyphs: &[GlyphId]) -> Option<bool> {
    for cov in covs {
        let cov = cov.ok()?;
        if glyphs.iter().any(|&g| cov.get(g).is_some()) { return Some(true); }
    }
    Some(false)
}

struct PairLookupBounds<'a> {
    min1: &'a mut [i32],
    max1: &'a mut [i32],
    min2: &'a mut [i32],
    max2: &'a mut [i32],
    has_value2: &'a mut bool,
}

fn accumulate_gpos_bounds(
    gpos: Option<&Gpos<'_>>,
    gpos_active: &[u16],
    reach: &Reachable,
) -> Option<(Vec<i32>, Vec<i32>, bool)> {
    let n = reach.glyphs.len();
    let (mut extra_min, mut extra_max, mut has_pair_value2) =
        (vec![0_i32; n], vec![0_i32; n], false);
    let Some(gpos) = gpos else {
        return Some((extra_min, extra_max, false));
    };
    let lookups = gpos.lookup_list().ok()?;
    let mut scratch: Vec<i32> = Vec::new();
    for &li in gpos_active {
        let lookup = lookups.get(usize::from(li)).ok()?;
        let flag = lookup.lookup_flag();
        if flag.contains(LookupFlag::IGNORE_BASE_GLYPHS)
            || flag.contains(LookupFlag::IGNORE_LIGATURES)
        {
            return None;
        }
        match lookup.subtables().ok()? {
            PositionSubtables::EmptyExtension
            | PositionSubtables::MarkToBase(_)
            | PositionSubtables::MarkToLig(_)
            | PositionSubtables::MarkToMark(_) => {}
            PositionSubtables::Single(subs) => {
                if scratch.is_empty() { scratch.resize(n * 4, 0); } else { scratch[..n * 2].fill(0); }
                let (lm_min, lm_max) = scratch[..n * 2].split_at_mut(n);
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    for (i, &g) in reach.glyphs.iter().enumerate() {
                        if let Some(v) = sub.get(g).ok()? {
                            let d = i32::from(v.x_advance);
                            lm_min[i] = lm_min[i].min(d);
                            lm_max[i] = lm_max[i].max(d);
                        }
                    }
                }
                for (e, &d) in extra_min.iter_mut().zip(lm_min.iter()) { *e = e.checked_add(d)?; }
                for (e, &d) in extra_max.iter_mut().zip(lm_max.iter()) { *e = e.checked_add(d)?; }
            }
            PositionSubtables::Pair(subs) => {
                if scratch.is_empty() { scratch.resize(n * 4, 0); } else { scratch.fill(0); }
                let (p1, p2) = scratch.split_at_mut(n * 2);
                let ((min1, max1), (min2, max2)) = (p1.split_at_mut(n), p2.split_at_mut(n));
                let mut out = PairLookupBounds { min1, max1, min2, max2, has_value2: &mut has_pair_value2 };
                for sub in subs.iter() { accumulate_pair_subtable(sub.ok()?, reach, &mut out)?; }
                for ((e, &d1), &d2) in extra_min.iter_mut().zip(out.min1.iter()).zip(out.min2.iter()) {
                    *e = e.checked_add(d1)?.checked_add(d2)?;
                }
                for ((e, &d1), &d2) in extra_max.iter_mut().zip(out.max1.iter()).zip(out.max2.iter()) {
                    *e = e.checked_add(d1)?.checked_add(d2)?;
                }
            }
            PositionSubtables::Cursive(subs) => {
                if any_coverage_hits(&mut subs.iter().map(|r| r.map(|s| s.coverage())), &reach.glyphs)? {
                    return None;
                }
            }
            PositionSubtables::Contextual(_) | PositionSubtables::ChainContextual(_) => {
                return None;
            }
        }
    }
    Some((extra_min, extra_max, has_pair_value2))
}

fn accumulate_pair_subtable(
    sub: PairPos<'_>,
    reach: &Reachable,
    out: &mut PairLookupBounds<'_>,
) -> Option<()> {
    match sub {
        PairPos::Format1(f1) => {
            let (cov, vf2) = (f1.coverage(), !f1.value_format2().is_empty());
            for (i1, &g1) in reach.glyphs.iter().enumerate() {
                let Some(ci) = cov.get(g1) else { continue };
                if vf2 {
                    *out.has_value2 = true;
                }
                for rec in f1.pair_set(usize::from(ci)).ok()?.iter() {
                    let Some(&i2) = reach.index_of.get(&rec.second_glyph) else {
                        continue;
                    };
                    let (d1, d2) = (
                        i32::from(rec.value1.x_advance),
                        i32::from(rec.value2.x_advance),
                    );
                    out.min1[i1] = out.min1[i1].min(d1);
                    out.max1[i1] = out.max1[i1].max(d1);
                    out.min2[i2] = out.min2[i2].min(d2);
                    out.max2[i2] = out.max2[i2].max(d2);
                }
            }
        }
        PairPos::Format2(f2) => {
            let (cov, cd1, cd2) = (f2.coverage(), f2.class_def1(), f2.class_def2());
            let (c1_count, c2_count) = (f2.class1_count(), f2.class2_count());
            let (mut c1_of, mut c2_of) = (
                Vec::with_capacity(reach.glyphs.len()),
                Vec::with_capacity(reach.glyphs.len()),
            );
            let (mut used_c1, mut used_c2) = (Vec::new(), Vec::new());
            for &g in &reach.glyphs {
                if cov.get(g).is_some() {
                    let c1 = cd1.get(g);
                    if c1 >= c1_count {
                        return None;
                    }
                    c1_of.push(Some(c1));
                    used_c1.push(c1);
                } else {
                    c1_of.push(None);
                }
                let c2 = cd2.get(g);
                if c2 >= c2_count {
                    return None;
                }
                c2_of.push(c2);
                used_c2.push(c2);
            }
            if !used_c1.is_empty() && !f2.value_format2().is_empty() {
                *out.has_value2 = true;
            }
            rune_core::sort::small_sort_unstable_by(&mut used_c1, |a, b| a < b);
            used_c1.dedup();
            rune_core::sort::small_sort_unstable_by(&mut used_c2, |a, b| a < b);
            used_c2.dedup();
            let (mut row_min, mut row_max) =
                (vec![0_i32; used_c1.len()], vec![0_i32; used_c1.len()]);
            let (mut col_min, mut col_max) =
                (vec![0_i32; used_c2.len()], vec![0_i32; used_c2.len()]);
            for (r, &c1) in used_c1.iter().enumerate() {
                for (c, &c2) in used_c2.iter().enumerate() {
                    let [v1, v2] = f2.values(c1, c2).ok()?;
                    let (d1, d2) = (i32::from(v1.x_advance), i32::from(v2.x_advance));
                    row_min[r] = row_min[r].min(d1);
                    row_max[r] = row_max[r].max(d1);
                    col_min[c] = col_min[c].min(d2);
                    col_max[c] = col_max[c].max(d2);
                }
            }
            for (i, (c1_opt, c2)) in c1_of.into_iter().zip(c2_of).enumerate() {
                if let Some(c1) = c1_opt
                    && let Ok(r) = used_c1.binary_search(&c1)
                {
                    out.min1[i] = out.min1[i].min(row_min[r]);
                    out.max1[i] = out.max1[i].max(row_max[r]);
                }
                if let Ok(c) = used_c2.binary_search(&c2) {
                    out.min2[i] = out.min2[i].min(col_min[c]);
                    out.max2[i] = out.max2[i].max(col_max[c]);
                }
            }
        }
    }
    Some(())
}
