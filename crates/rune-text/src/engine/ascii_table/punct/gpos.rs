//! OpenType `GPOS` and legacy `kern` static audit passes for [`super`].

#![forbid(unsafe_code)]

use rune_font::audit::{
    Gpos, KernSubtableKind, PairPos, PairPosFormat1, PairPosFormat2, PositionSubtables, SinglePos,
    Subtables, ValueFormat, ValueRecord,
};
use rune_font::{FontRef, GlyphId};

use super::super::audit::{GposVar, pair_vf_mode, resolve_var_x_advance_idx};
use super::super::face_cache::PairRecorder;
use super::super::index::{GlyphIndex, SlotByGid};
use super::super::{ASCII_COUNT, ASCII_START, SLOT_CR, SLOT_LF, TOTAL_SLOTS, has_byte, slot_to_byte};
use super::audit::{ALL_SLOTS, PunctAudit, audit_punct_chained, audit_punct_seq, skips_non_marks};
use super::{PUNCT_COUNT, all_slot_tok, scan_punct_bits};

const _: () = assert!(SLOT_CR == ASCII_COUNT && SLOT_LF == ASCII_COUNT + 1 && TOTAL_SLOTS == ASCII_COUNT + 2);

pub(super) struct PairState {
    pub adv_ap: Vec<f32>,
    pub adv_pa: Vec<f32>,
    pub adv_pp: Vec<f32>,
    pub(super) had_pair_ap: [u16; ASCII_COUNT],
    pub(super) var_ctrl_punct: [u8; PUNCT_COUNT],
    pub(super) pair_first_punct: u16,
}

impl PairState {
    pub(super) fn new(ascii_base: &[i32; ASCII_COUNT], punct_base: &[i32; PUNCT_COUNT]) -> Self {
        let fill = |bases: &[i32], cols: usize| {
            let mut v = Vec::with_capacity(bases.len() * cols);
            for &base in bases {
                v.resize(v.len() + cols, base as f32);
            }
            v
        };
        Self {
            adv_ap: fill(ascii_base, PUNCT_COUNT),
            adv_pa: fill(punct_base, ASCII_COUNT),
            adv_pp: fill(punct_base, PUNCT_COUNT),
            had_pair_ap: [0; ASCII_COUNT],
            var_ctrl_punct: [0; PUNCT_COUNT],
            pair_first_punct: 0,
        }
    }
}

pub(super) struct PunctGposResult {
    pub pair_state: Option<PairState>,
    pub eligible_after_loop: u16,
    pub fallback_ascii_after_loop: [u16; ASCII_COUNT],
    pub fallback_punct_after_loop: [u128; PUNCT_COUNT],
    pub var_single_mask: u128,
}

#[inline]
pub(super) const fn ctrl_pair_bits(mask: u8) -> u128 {
    let mut out = 0_u128;
    if (mask & 1) != 0 {
        out |= 1_u128 << b'\r';
    }
    if (mask & 2) != 0 {
        out |= 1_u128 << b'\n';
    }
    out
}


#[derive(Clone, Copy)]
struct PairVar {
    vd: Option<f32>,
    vidx: Option<(u16, u16)>,
}

struct PunctPairEnv<'a, 'b> {
    var: GposVar<'a>,
    all_gids: &'b [GlyphId; ALL_SLOTS],
    gidx: &'b GlyphIndex,
}

struct PunctPairMut<'a> {
    matched: &'a mut [u128; ALL_SLOTS],
    st: &'a mut PunctAudit,
    ps: &'a mut PairState,
    recorder: Option<&'a mut PairRecorder>,
}

#[cold]
#[inline(never)]
fn resolve_punct_var(
    parent: &[u8],
    offset: u16,
    var: GposVar<'_>,
) -> Result<(f32, Option<(u16, u16)>), bool> {
    let mut nf = None;
    resolve_var_x_advance_idx(parent, offset, var, &mut nf).ok_or(nf.is_some())
}

#[inline]
fn unpack_punct_var(
    resolved: Result<(f32, Option<(u16, u16)>), bool>,
    recorder: Option<&mut PairRecorder>,
) -> PairVar {
    match resolved {
        Ok((d, vi)) => PairVar { vd: Some(d), vidx: vi },
        Err(non_finite) => {
            if non_finite && let Some(r) = recorder {
                r.cacheable = false;
            }
            PairVar { vd: None, vidx: None }
        }
    }
}

/// Applies one resolved `(s1, s2)` `PairPos` record where at least one slot is punctuation.
/// Returns `true` when `s1` is a punctuation slot that must be evicted.
#[inline(never)]
fn apply_pair(
    s1: usize,
    s2: usize,
    val1: ValueRecord,
    pv: PairVar,
    out: &mut PunctPairMut<'_>,
) -> bool {
    let (vd, vidx) = (pv.vd, pv.vidx);
    let (st, ps, mut recorder) = (&mut *out.st, &mut *out.ps, out.recorder.as_deref_mut());
    let step = vd.and_then(|d| {
        if val1.x_placement != 0 || val1.y_placement != 0 || val1.y_advance != 0 {
            return None;
        }
        let s = f32::from(val1.x_advance) + d;
        if s.is_finite() {
            Some(s)
        } else {
            if let Some(r) = recorder.as_deref_mut() {
                r.cacheable = false;
            }
            None
        }
    });
    if s1 < TOTAL_SLOTS {
        let p2 = s2 - TOTAL_SLOTS;
        let Some(step) = step else {
            if s1 < ASCII_COUNT {
                st.fallback_next_ascii[s1] |= 1_u16 << p2;
            } else {
                st.punct_eligible &= !(1_u16 << p2);
            }
            return false;
        };
        if s1 >= ASCII_COUNT {
            if vidx.is_some() && let Some(r) = recorder {
                r.cacheable = false;
            }
            if step != 0.0 {
                st.punct_eligible &= !(1_u16 << p2);
            }
            return false;
        }
        if step != 0.0 {
            let next = ps.adv_ap[s1 * PUNCT_COUNT + p2] + step;
            if next.is_finite() {
                ps.adv_ap[s1 * PUNCT_COUNT + p2] = next;
                ps.had_pair_ap[s1] |= 1_u16 << p2;
            } else {
                st.fallback_next_ascii[s1] |= 1_u16 << p2;
                if let Some(r) = recorder {
                    r.cacheable = false;
                }
                return false;
            }
        }
        if let Some(r) = recorder {
            r.record_bounded(s1, s2, ALL_SLOTS, val1.x_advance, vidx);
        }
        return false;
    }
    let p1 = s1 - TOTAL_SLOTS;
    let Some(step) = step else {
        return true;
    };
    if (ASCII_COUNT..TOTAL_SLOTS).contains(&s2) {
        if vidx.is_some() {
            if step != 0.0 {
                ps.var_ctrl_punct[p1] |= 1_u8 << (s2 - ASCII_COUNT);
            }
            if let Some(r) = recorder {
                r.record_bounded(s1, s2, ALL_SLOTS, val1.x_advance, vidx);
            }
        } else if step != 0.0 {
            st.fallback_next_punct[p1] |= 1_u128 << slot_to_byte(s2);
        }
        return false;
    }
    if step != 0.0 {
        let slot = if s2 < ASCII_COUNT {
            &mut ps.adv_pa[p1 * ASCII_COUNT + s2]
        } else {
            &mut ps.adv_pp[p1 * PUNCT_COUNT + (s2 - TOTAL_SLOTS)]
        };
        let next = *slot + step;
        if !next.is_finite() {
            if let Some(r) = recorder {
                r.cacheable = false;
            }
            return true;
        }
        *slot = next;
        ps.pair_first_punct |= 1_u16 << p1;
    }
    if let Some(r) = recorder {
        r.record_bounded(s1, s2, ALL_SLOTS, val1.x_advance, vidx);
    }
    false
}

#[inline]
fn reject_bad_first(s1: usize, st: &mut PunctAudit) {
    if s1 < ASCII_COUNT {
        st.fallback_next_ascii[s1] |= st.punct_eligible;
    } else if s1 < TOTAL_SLOTS {
        st.punct_eligible = 0;
    } else {
        st.punct_eligible &= !(1_u16 << (s1 - TOTAL_SLOTS));
    }
}

#[cold]
#[inline(never)]
fn audit_pair_punct_format1(
    f1: PairPosFormat1<'_>,
    env: &PunctPairEnv<'_, '_>,
    by_gid: &mut Option<SlotByGid>,
    out: &mut PunctPairMut<'_>,
) -> Option<()> {
    let cov = f1.coverage();
    let cov_m = env.gidx.covered_mask(&cov, out.st.eligible_ap());
    if cov_m == 0 {
        return Some(());
    }
    let (bad, has_var) = pair_vf_mode(f1.value_format1(), f1.value_format2(), env.var);
    if bad {
        for s1 in 0..ALL_SLOTS {
            if out.st.punct_eligible == 0 {
                break;
            }
            let tok1 = all_slot_tok(s1);
            if has_byte(cov_m, tok1) && has_byte(out.st.eligible_ap(), tok1) {
                reject_bad_first(s1, out.st);
            }
        }
        return Some(());
    }
    let lookup: &SlotByGid = by_gid.get_or_insert_with(|| SlotByGid::from_slice(env.all_gids));
    for (s1, &g1) in env.all_gids.iter().enumerate() {
        if out.st.punct_eligible == 0 {
            break;
        }
        let tok1 = all_slot_tok(s1);
        if !has_byte(cov_m, tok1) || !has_byte(out.st.eligible_ap(), tok1) {
            continue;
        }
        let Some(ci) = cov.get(g1) else {
            continue;
        };
        let s2_start = if s1 < TOTAL_SLOTS { TOTAL_SLOTS } else { 0 };
        let pair_set = f1.pair_set(usize::from(ci)).ok()?;
        let parent = pair_set.data();
        'records: for rec in pair_set.iter() {
            let hits = lookup.slots(rec.second_glyph);
            if hits.is_empty() {
                continue;
            }
            let mut vd_cache: Option<Result<(f32, Option<(u16, u16)>), bool>> =
                (!has_var).then_some(Ok((0.0, None)));
            for &(_, s2_u8) in hits {
                let s2 = usize::from(s2_u8);
                if s2 < s2_start {
                    continue;
                }
                let tok2 = all_slot_tok(s2);
                if !has_byte(out.st.eligible_ap(), tok2) || has_byte(out.matched[s1], tok2) {
                    continue;
                }
                let resolved = *vd_cache.get_or_insert_with(|| {
                    resolve_punct_var(parent, rec.value1.x_advance_device, env.var)
                });
                let pv = unpack_punct_var(resolved, out.recorder.as_deref_mut());
                out.matched[s1] |= 1_u128 << tok2;
                if apply_pair(s1, s2, rec.value1, pv, out) {
                    out.st.punct_eligible &= !(1_u16 << (s1 - TOTAL_SLOTS));
                    break 'records;
                }
            }
        }
    }
    Some(())
}

#[cold]
#[inline(never)]
fn audit_pair_punct_format2(
    f2: PairPosFormat2<'_>,
    env: &PunctPairEnv<'_, '_>,
    out: &mut PunctPairMut<'_>,
) -> Option<()> {
    let cov = f2.coverage();
    let cov_m = env.gidx.covered_mask(&cov, out.st.eligible_ap());
    if cov_m == 0 {
        return Some(());
    }
    let (bad, has_var) = pair_vf_mode(f2.value_format1(), f2.value_format2(), env.var);
    let (parent, cd1, cd2) = (f2.data(), f2.class_def1(), f2.class_def2());
    let (c1_count, c2_count) = (f2.class1_count(), f2.class2_count());
    let mut slot_c2 = [0_u16; ALL_SLOTS];
    for (s, &g) in env.all_gids.iter().enumerate() {
        slot_c2[s] = cd2.get(g);
    }
    for (s1, &g1) in env.all_gids.iter().enumerate() {
        if out.st.punct_eligible == 0 {
            break;
        }
        let tok1 = all_slot_tok(s1);
        if !has_byte(cov_m, tok1) || !has_byte(out.st.eligible_ap(), tok1) {
            continue;
        }
        if bad {
            reject_bad_first(s1, out.st);
            continue;
        }
        let c1 = cd1.get(g1);
        if c1 >= c1_count {
            return None;
        }
        let s2_start = if s1 < TOTAL_SLOTS { TOTAL_SLOTS } else { 0 };
        for s2 in s2_start..ALL_SLOTS {
            let tok2 = all_slot_tok(s2);
            if !has_byte(out.st.eligible_ap(), tok2) || has_byte(out.matched[s1], tok2) {
                continue;
            }
            let c2 = slot_c2[s2];
            if c2 >= c2_count {
                return None;
            }
            let [val1, _] = f2.values(c1, c2).ok()?;
            let resolved = if has_var {
                resolve_punct_var(parent, val1.x_advance_device, env.var)
            } else {
                Ok((0.0, None))
            };
            let pv = unpack_punct_var(resolved, out.recorder.as_deref_mut());
            out.matched[s1] |= 1_u128 << tok2;
            if apply_pair(s1, s2, val1, pv, out) {
                out.st.punct_eligible &= !(1_u16 << (s1 - TOTAL_SLOTS));
                break;
            }
        }
    }
    Some(())
}

#[inline(never)]
fn audit_pair_punct_lookup(
    subs: Subtables<'_, PairPos<'_>>,
    env: &PunctPairEnv<'_, '_>,
    by_gid: &mut Option<SlotByGid>,
    st: &mut PunctAudit,
    ps: &mut PairState,
    mut recorder: Option<&mut PairRecorder>,
) -> Option<()> {
    let mut matched = [0_u128; ALL_SLOTS];
    for sub in subs.iter() {
        let mut out = PunctPairMut {
            matched: &mut matched,
            st,
            ps,
            recorder: recorder.as_deref_mut(),
        };
        match sub.ok()? {
            PairPos::Format1(f1) => audit_pair_punct_format1(f1, env, by_gid, &mut out)?,
            PairPos::Format2(f2) => audit_pair_punct_format2(f2, env, &mut out)?,
        }
    }
    Some(())
}

#[cold]
#[inline(never)]
fn audit_single_var_punct(
    subs: Subtables<'_, SinglePos<'_>>,
    env: &PunctPairEnv<'_, '_>,
    has_pairs: bool,
    st: &PunctAudit,
    var_single_mask: &mut u128,
) -> Option<()> {
    let check_adv = env.var.ivs.is_some() && has_pairs;
    let need = if check_adv {
        ValueFormat::X_ADVANCE.bits() | ValueFormat::X_ADVANCE_DEVICE.bits()
    } else {
        ValueFormat::X_ADVANCE_DEVICE.bits()
    };
    for sub in subs.iter() {
        let sub = sub.ok()?;
        if (sub.value_format().bits() & need) == 0 {
            continue;
        }
        for (s, &g) in env.all_gids.iter().enumerate() {
            let tok = all_slot_tok(s);
            if has_byte(st.eligible_ap(), tok)
                && sub.get(g).ok()?.is_some_and(|v| {
                    v.x_advance_device != 0 || (check_adv && v.x_advance != 0)
                })
            {
                *var_single_mask |= 1_u128 << tok;
            }
        }
    }
    Some(())
}

#[cold]
#[inline(never)]
fn audit_non_pair_punct(
    subs: PositionSubtables<'_>,
    sets: &[[GlyphId; 1]; ALL_SLOTS],
    gidx: &GlyphIndex,
    skips: bool,
    st: &mut PunctAudit,
) -> Option<()> {
    match subs {
        PositionSubtables::Pair(subs) => {
            for sub in subs.iter() {
                st.drop_cov(gidx, &sub.ok()?.coverage());
            }
        }
        PositionSubtables::Cursive(subs) => {
            for sub in subs.iter() {
                st.drop_cov(gidx, &sub.ok()?.coverage());
            }
        }
        PositionSubtables::MarkToBase(subs) => {
            for sub in subs.iter() {
                st.drop_cov(gidx, &sub.ok()?.mark_coverage());
            }
        }
        PositionSubtables::MarkToLig(subs) => {
            for sub in subs.iter() {
                st.drop_cov(gidx, &sub.ok()?.mark_coverage());
            }
        }
        PositionSubtables::MarkToMark(subs) => {
            for sub in subs.iter() {
                st.drop_cov(gidx, &sub.ok()?.mark1_coverage());
            }
        }
        PositionSubtables::Contextual(subs) => {
            for sub in subs.iter() {
                audit_punct_seq(&sub.ok()?, sets, gidx, skips, st)?;
            }
        }
        PositionSubtables::ChainContextual(subs) => {
            for sub in subs.iter() {
                audit_punct_chained(&sub.ok()?, sets, gidx, skips, st)?;
            }
        }
        PositionSubtables::EmptyExtension | PositionSubtables::Single(_) => {}
    }
    Some(())
}

#[cold]
#[inline(never)]
fn apply_var_single_and_ctrl_evictions(
    ps: &PairState,
    var_single_mask: u128,
    st: &mut PunctAudit,
) {
    st.punct_eligible &= !(ps.pair_first_punct & scan_punct_bits(var_single_mask));
    for a in 0..ASCII_COUNT {
        if has_byte(var_single_mask, ASCII_START + a as u8) && ps.had_pair_ap[a] != 0 {
            st.fallback_next_ascii[a] |= ps.had_pair_ap[a];
        }
    }
    for p in 0..PUNCT_COUNT {
        if ps.var_ctrl_punct[p] != 0 {
            st.fallback_next_punct[p] |= ctrl_pair_bits(ps.var_ctrl_punct[p]);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn audit_gpos_punct(
    gpos: &Gpos<'_>,
    active: &[u16],
    var: GposVar<'_>,
    all_gids: &[GlyphId; ALL_SLOTS],
    ascii_base: &[i32; ASCII_COUNT],
    punct_base: &[i32; PUNCT_COUNT],
    st: &mut PunctAudit,
    mut recorder: Option<&mut PairRecorder>,
) -> Option<PunctGposResult> {
    let lookups = gpos.lookup_list().ok()?;
    let sets: [[GlyphId; 1]; ALL_SLOTS] = std::array::from_fn(|s| [all_gids[s]]);
    let gidx = GlyphIndex::from_sets(&sets, all_slot_tok);
    let env = PunctPairEnv { var, all_gids, gidx: &gidx };
    let mut by_gid: Option<SlotByGid> = None;
    let (mut pair_state, mut var_single_mask) = (None::<PairState>, 0_u128);
    for &idx in active {
        if st.punct_eligible == 0 {
            return Some(PunctGposResult {
                pair_state: None,
                eligible_after_loop: 0,
                fallback_ascii_after_loop: st.fallback_next_ascii,
                fallback_punct_after_loop: st.fallback_next_punct,
                var_single_mask: 0,
            });
        }
        let lookup = lookups.get(usize::from(idx)).ok()?;
        let skips = skips_non_marks(lookup.lookup_flag());
        match lookup.subtables().ok()? {
            PositionSubtables::Single(subs) if var.has_nonzero_coords => {
                audit_single_var_punct(subs, &env, pair_state.is_some(), st, &mut var_single_mask)?;
            }
            PositionSubtables::EmptyExtension | PositionSubtables::Single(_) => {}
            PositionSubtables::Pair(subs) if !skips => {
                let ps = pair_state.get_or_insert_with(|| PairState::new(ascii_base, punct_base));
                audit_pair_punct_lookup(subs, &env, &mut by_gid, st, ps, recorder.as_deref_mut())?;
            }
            other => {
                audit_non_pair_punct(other, &sets, &gidx, skips, st)?;
            }
        }
    }
    let eligible_after_loop = st.punct_eligible;
    let fallback_ascii_after_loop = st.fallback_next_ascii;
    let fallback_punct_after_loop = st.fallback_next_punct;
    if let Some(ps) = pair_state.as_ref() {
        apply_var_single_and_ctrl_evictions(ps, var_single_mask, st);
    }
    Some(PunctGposResult {
        pair_state,
        eligible_after_loop,
        fallback_ascii_after_loop,
        fallback_punct_after_loop,
        var_single_mask,
    })
}

#[cold]
#[inline(never)]
pub(super) fn audit_legacy_kern_punct(
    font: &FontRef<'_>,
    all_gids: &[GlyphId; ALL_SLOTS],
    st: &mut PunctAudit,
) -> Option<()> {
    let kern = font.kern().ok()??;
    for sub in kern.subtables() {
        let sub = sub.ok()?;
        if !sub.is_horizontal() {
            continue;
        }
        let KernSubtableKind::Format0(f0) = sub.kind().ok()? else {
            return None;
        };
        for p in 0..PUNCT_COUNT {
            if !st.has_punct(p) {
                continue;
            }
            let gp = all_gids[TOTAL_SLOTS + p];
            let has_kern = all_gids.iter().enumerate().any(|(s, &g)| {
                has_byte(st.eligible_ap(), all_slot_tok(s))
                    && (f0.kerning(gp, g).is_some_and(|d| d != 0)
                        || f0.kerning(g, gp).is_some_and(|d| d != 0))
            });
            if has_kern {
                st.punct_eligible &= !(1_u16 << p);
            }
        }
    }
    Some(())
}
