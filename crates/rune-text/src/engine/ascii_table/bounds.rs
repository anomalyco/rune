//! Fail-closed per-byte font-unit advance upper bounds for printable ASCII under active
//! `GSUB`/`GPOS` shaping, guaranteeing deferred single-line rows that miss `can_shape` cannot
//! silently expand past `max_width` and wrap.

#![forbid(unsafe_code)]

use rune_core::HashMap as FxHashMap;
use rune_font::audit::{Gpos, Gsub, LookupFlag, PairPos, PositionSubtables, SubstitutionSubtables};
use rune_font::{FontRef, GlyphId};

use super::audit::AuditState;
use super::{ASCII_COUNT, ASCII_START, has_byte};

/// Sentinel in `AsciiShapeTable::max_x_advance` indicating no verified bound for that byte.
pub(crate) const UNBOUNDED_ADVANCE: i32 = i32::MAX;

const MAX_REACHABLE_GLYPHS: usize = 512;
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

struct Reachable {
    glyphs: Vec<GlyphId>,
    raw_adv: Vec<i32>,
    index_of: FxHashMap<GlyphId, usize>,
}

impl Reachable {
    fn new() -> Self {
        Self {
            glyphs: Vec::with_capacity(ASCII_COUNT + 32),
            raw_adv: Vec::with_capacity(ASCII_COUNT + 32),
            index_of: FxHashMap::default(),
        }
    }

    fn insert(
        &mut self,
        gid: GlyphId,
        adv_of: &impl Fn(GlyphId) -> Option<u16>,
        is_mark: &impl Fn(GlyphId) -> bool,
    ) -> Option<usize> {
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

/// Computes a sound upper bound in font units on the advance contributed by each printable ASCII
/// byte under the audited `GSUB`/`GPOS` lookups, or returns `None` to fail closed.
pub(super) fn compute_max_x_advance(
    inp: &BoundsInput<'_, '_>,
    is_mark: &impl Fn(GlyphId) -> bool,
) -> Option<[i32; ASCII_COUNT]> {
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
    let mut single_edges: Vec<(usize, usize)> = Vec::new();
    let mut lig_edges: Vec<(Vec<usize>, usize)> = Vec::new();

    for s in 0..ASCII_COUNT {
        let b = ASCII_START + s as u8;
        if !has_byte(inp.eligible, b) || inp.cmap_gids[s] == GlyphId::NOTDEF {
            continue;
        }
        let ci = reach.insert(inp.cmap_gids[s], &adv_of, is_mark)?;
        if inp.slot_gids[s] != inp.cmap_gids[s] {
            let si = reach.insert(inp.slot_gids[s], &adv_of, is_mark)?;
            single_edges.push((ci, si));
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

    let gpos_extra = accumulate_gpos_extra(inp.gpos, &inp.state.gpos_active, &reach)?;
    let mut pot = Vec::with_capacity(reach.glyphs.len());
    for (&raw, &ex) in reach.raw_adv.iter().zip(&gpos_extra) {
        pot.push(raw.checked_add(ex)?);
    }

    let mut converged = false;
    for _ in 0..MAX_RELAX_ITERS {
        let mut changed = false;
        for &(a, b) in &single_edges {
            if pot[a] < pot[b] {
                pot[a] = pot[b];
                changed = true;
            }
        }
        for (comps, lg) in &lig_edges {
            let Some(&first) = comps.first() else {
                return None;
            };
            let mut sum = 0_i64;
            for &c in comps {
                sum += i64::from(pot[c]);
            }
            let target = i64::from(pot[*lg]);
            if sum < target {
                let updated = i64::from(pot[first]).checked_add(target - sum)?;
                pot[first] = i32::try_from(updated).ok()?;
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
        let b = ASCII_START + s as u8;
        if !has_byte(inp.eligible, b) || inp.cmap_gids[s] == GlyphId::NOTDEF {
            continue;
        }
        let v = pot[reach.index_of[&inp.cmap_gids[s]]];
        if v < inp.base_x_advance[s] {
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

#[allow(clippy::too_many_arguments)]
fn collect_gsub_closure(
    gsub: &Gsub<'_>,
    gsub_active: &[u16],
    gsub_nested: &[u16],
    adv_of: &impl Fn(GlyphId) -> Option<u16>,
    is_mark: &impl Fn(GlyphId) -> bool,
    reach: &mut Reachable,
    single_edges: &mut Vec<(usize, usize)>,
    lig_edges: &mut Vec<(Vec<usize>, usize)>,
) -> Option<()> {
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
                        let next_idx = reach.insert(next, adv_of, is_mark)?;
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
                        let mut comps = Vec::with_capacity(1 + trailing.len());
                        comps.push(idx);
                        for c in trailing.iter() {
                            comps.push(reach.index_of[&c]);
                        }
                        let lg_idx = reach.insert(lig.ligature_glyph(), adv_of, is_mark)?;
                        lig_edges.push((comps, lg_idx));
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
                any_subtable_covers(subs.iter(), |s| s.coverage(), &reach.glyphs)?
            }
            SubstitutionSubtables::Alternate(subs) => {
                any_subtable_covers(subs.iter(), |s| s.coverage(), &reach.glyphs)?
            }
            SubstitutionSubtables::Reverse(subs) => {
                any_subtable_covers(subs.iter(), |s| s.coverage(), &reach.glyphs)?
            }
            _ => return None,
        };
        if covered {
            return None;
        }
    }
    Some(())
}

fn any_subtable_covers<'a, T>(
    subs: impl Iterator<Item = Result<T, rune_font::FontError>>,
    cov_of: impl Fn(&T) -> rune_font::audit::Coverage<'a>,
    glyphs: &[GlyphId],
) -> Option<bool> {
    for sub in subs {
        let sub = sub.ok()?;
        let cov = cov_of(&sub);
        if glyphs.iter().any(|&g| cov.get(g).is_some()) {
            return Some(true);
        }
    }
    Some(false)
}

fn accumulate_gpos_extra(
    gpos: Option<&Gpos<'_>>,
    gpos_active: &[u16],
    reach: &Reachable,
) -> Option<Vec<i32>> {
    let n = reach.glyphs.len();
    let mut extra = vec![0_i32; n];
    let Some(gpos) = gpos else {
        return Some(extra);
    };
    let lookups = gpos.lookup_list().ok()?;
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
                let mut lm = vec![0_i32; n];
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    for (i, &g) in reach.glyphs.iter().enumerate() {
                        if let Some(v) = sub.get(g).ok()? {
                            let d = i32::from(v.x_advance);
                            if d > lm[i] {
                                lm[i] = d;
                            }
                        }
                    }
                }
                for (e, d) in extra.iter_mut().zip(lm) {
                    *e = e.checked_add(d)?;
                }
            }
            PositionSubtables::Pair(subs) => {
                let mut lm1 = vec![0_i32; n];
                let mut lm2 = vec![0_i32; n];
                for sub in subs.iter() {
                    accumulate_pair_subtable(sub.ok()?, reach, &mut lm1, &mut lm2)?;
                }
                for ((e, d1), d2) in extra.iter_mut().zip(lm1).zip(lm2) {
                    *e = e.checked_add(d1)?.checked_add(d2)?;
                }
            }
            PositionSubtables::Cursive(subs) => {
                if any_subtable_covers(subs.iter(), |s| s.coverage(), &reach.glyphs)? {
                    return None;
                }
            }
            PositionSubtables::Contextual(_) | PositionSubtables::ChainContextual(_) => {
                return None;
            }
        }
    }
    Some(extra)
}

fn accumulate_pair_subtable(
    sub: PairPos<'_>,
    reach: &Reachable,
    lm1: &mut [i32],
    lm2: &mut [i32],
) -> Option<()> {
    match sub {
        PairPos::Format1(f1) => {
            let cov = f1.coverage();
            for (i1, &g1) in reach.glyphs.iter().enumerate() {
                let Some(ci) = cov.get(g1) else { continue };
                for rec in f1.pair_set(usize::from(ci)).ok()?.iter() {
                    let Some(&i2) = reach.index_of.get(&rec.second_glyph) else {
                        continue;
                    };
                    let d1 = i32::from(rec.value1.x_advance);
                    if d1 > lm1[i1] {
                        lm1[i1] = d1;
                    }
                    let d2 = i32::from(rec.value2.x_advance);
                    if d2 > lm2[i2] {
                        lm2[i2] = d2;
                    }
                }
            }
        }
        PairPos::Format2(f2) => {
            let (cov, cd1, cd2) = (f2.coverage(), f2.class_def1(), f2.class_def2());
            let (c1_count, c2_count) = (f2.class1_count(), f2.class2_count());
            let mut c1_of = Vec::with_capacity(reach.glyphs.len());
            let mut c2_of = Vec::with_capacity(reach.glyphs.len());
            let mut used_c1 = Vec::new();
            let mut used_c2 = Vec::new();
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
            rune_core::sort::small_sort_unstable_by(&mut used_c1, |a, b| a < b);
            used_c1.dedup();
            rune_core::sort::small_sort_unstable_by(&mut used_c2, |a, b| a < b);
            used_c2.dedup();
            let mut row_max = vec![0_i32; used_c1.len()];
            let mut col_max = vec![0_i32; used_c2.len()];
            for (r, &c1) in used_c1.iter().enumerate() {
                for (c, &c2) in used_c2.iter().enumerate() {
                    let [v1, v2] = f2.values(c1, c2).ok()?;
                    let d1 = i32::from(v1.x_advance);
                    if d1 > row_max[r] {
                        row_max[r] = d1;
                    }
                    let d2 = i32::from(v2.x_advance);
                    if d2 > col_max[c] {
                        col_max[c] = d2;
                    }
                }
            }
            for ((c1_opt, c2), (dst1, dst2)) in c1_of
                .into_iter()
                .zip(c2_of)
                .zip(lm1.iter_mut().zip(lm2.iter_mut()))
            {
                if let Some(c1) = c1_opt
                    && let Ok(r) = used_c1.binary_search(&c1)
                    && row_max[r] > *dst1
                {
                    *dst1 = row_max[r];
                }
                if let Ok(c) = used_c2.binary_search(&c2)
                    && col_max[c] > *dst2
                {
                    *dst2 = col_max[c];
                }
            }
        }
    }
    Some(())
}
