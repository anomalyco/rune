//! Cold OpenType contextual, chained-contextual, variable-`GPOS`, budget-key, and legacy `kern`
//! static audit helpers outlined from [`super`].

#![forbid(unsafe_code)]

use rune_font::audit::{
    ChainedSequenceContext, ChainedSequenceContextFormat3, Coverage, Gpos, GposLookupList, Gsub,
    GsubLookupList, KernSubtableKind, LookupFlag, PairPosFormat1, PositionSubtables,
    SeqLookupArray, SequenceContext, SinglePos, SubstitutionSubtables, Subtables, ValueFormat,
};
use rune_font::{FontError, FontRef, GlyphId};

use super::super::context::{
    ContextRule, MAX_CTX_BACK, MAX_CTX_LOOK, MAX_CTX_REST, push_ignore_rule,
};
use super::super::index::{ClassMasks, GlyphIndex, SlotByGid, SlotReach};
use super::super::{ALL_AUDITED_MASK, ASCII_COUNT, PRINTABLE_MASK, TOTAL_SLOTS, has_byte, slot_to_byte};
use super::{
    AuditState, GlyphSets, GposVar, PairEnv, PairMut, audit_rule_masks, audit_rule_masks_inner,
    bump_u8, pair_vf_mode, record_pair, resolve_var_x_advance_idx,
};

#[cold]
#[inline(never)]
pub(in super::super) fn check_legacy_kern(font: &FontRef<'_>) -> Option<bool> {
    let mut has_horiz = false;
    if let Some(kern) = font.kern().ok()? {
        for sub in kern.subtables() {
            let sub = sub.ok()?;
            if sub.is_state_machine() || sub.is_cross_stream() || sub.is_variable() { return None; }
            if sub.is_horizontal() {
                if !matches!(sub.kind(), Ok(KernSubtableKind::Format0(_))) { return None; }
                has_horiz = true;
            }
        }
    }
    Some(has_horiz)
}

#[cold]
#[inline(never)]
pub(in super::super) fn audit_legacy_kern_pairs(font: &FontRef<'_>, slot_gid: &[GlyphId; TOTAL_SLOTS], st: &mut AuditState) -> Option<()> {
    let kern = font.kern().ok()??;
    for sub in kern.subtables() {
        let sub = sub.ok()?;
        if !sub.is_horizontal() { continue; }
        let KernSubtableKind::Format0(f0) = sub.kind().ok()? else { return None };
        for (s1, &g1) in slot_gid.iter().enumerate() {
            let b1 = slot_to_byte(s1);
            if !has_byte(st.eligible, b1) { continue; }
            for (s2, &g2) in slot_gid.iter().enumerate() {
                let b2 = slot_to_byte(s2);
                if has_byte(st.eligible, b2) && f0.kerning(g1, g2).is_some_and(|d| d != 0) {
                    if s2 >= ASCII_COUNT { st.eligible &= !(1_u128 << b2); }
                    else if s1 >= ASCII_COUNT { st.eligible &= !(1_u128 << b1); }
                    else { st.fallback_next_mask[s1] |= 1_u128 << b2; }
                }
            }
        }
    }
    Some(())
}

#[cold]
#[inline(never)]
pub(super) fn audit_seq(
    ctx: &SequenceContext<'_>, sets: GlyphSets<'_>, idx: &GlyphIndex, skips: bool,
    audit_nested: &mut dyn FnMut(SeqLookupArray<'_>, &mut AuditState) -> Option<()>, st: &mut AuditState,
) -> Option<()> {
    match ctx {
        SequenceContext::Format1(f1) => {
            let rsets = f1.seq_rule_sets();
            for rs in rsets.iter() {
                let Some(rs) = rs.ok()? else { continue };
                for rule in rs.seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f1.coverage();
            let cov_m = idx.covered_mask(&cov, st.eligible);
            if cov_m == 0 { return Some(()); }
            for slot in 0..sets.len() {
                let b = slot_to_byte(slot);
                if !has_byte(cov_m, b) { continue; }
                for &g in sets.get(slot) {
                    if !has_byte(st.eligible, b) { break; }
                    let Some(ci) = cov.get(g) else { continue };
                    let Some(rs) = rsets.get(usize::from(ci)).ok()? else { continue };
                    for rule in rs.seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() { continue; }
                        let elig = st.eligible;
                        audit_rule_masks(1_u128 << b, std::iter::empty(), rule.input_sequence().iter().map(|gid| Ok(idx.glyph_mask(gid, elig))), std::iter::empty(), skips, st)?;
                    }
                }
            }
        }
        SequenceContext::Format2(f2) => {
            let rsets = f2.class_seq_rule_sets();
            for rs in rsets.iter() {
                let Some(rs) = rs.ok()? else { continue };
                for rule in rs.class_seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f2.coverage();
            let cov_m = idx.covered_mask(&cov, st.eligible);
            if cov_m == 0 { return Some(()); }
            let cd = f2.class_def();
            let cm = ClassMasks::build(idx, &cd, st.eligible);
            for slot in 0..sets.len() {
                let b = slot_to_byte(slot);
                if !has_byte(cov_m, b) { continue; }
                let slice = sets.get(slot);
                for &g in slice {
                    if !has_byte(st.eligible, b) { break; }
                    if slice.len() > 1 && cov.get(g).is_none() { continue; }
                    let Some(rs) = rsets.get(usize::from(cd.get(g))).ok()? else { continue };
                    for rule in rs.class_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() { continue; }
                        let elig = st.eligible;
                        audit_rule_masks(1_u128 << b, std::iter::empty(), rule.input_sequence().iter().map(|c| Ok(cm.mask(c, elig))), std::iter::empty(), skips, st)?;
                    }
                }
            }
        }
        SequenceContext::Format3(f3) => {
            bump_u8(&mut st.max_input_tail, f3.coverages().len().saturating_sub(1));
            audit_nested(f3.seq_lookup_records(), st)?;
            if f3.seq_lookup_records().is_empty() { return Some(()); }
            let mut it = f3.coverages().iter();
            let in0 = idx.covered_mask(&it.next()?.ok()?, st.eligible);
            if in0 == 0 { return Some(()); }
            let elig = st.eligible;
            audit_rule_masks(in0, std::iter::empty(), it.map(|c| c.map(|cov| idx.covered_mask(&cov, elig))), std::iter::empty(), skips, st)?;
        }
    }
    Some(())
}

/// Forward/backtrack reachability for `ignore sub` recording within one `ChainContextual` lookup.
pub(super) struct IgnoreCtx<'a> { pub orig: &'a [SlotReach], pub fwd: &'a [SlotReach], pub back: &'a [SlotReach], pub in_excl: u128, pub excl: u128, pub raw_ign: &'a mut Vec<ContextRule>, pub bits: u32, pub seen: bool }
fn exact_printable_mask(cov: &Coverage<'_>, sets: &[SlotReach], elig: u128) -> u128 {
    if cov.is_empty() || elig == 0 { return 0; }
    let mut mask = 0_u128;
    for (slot, slice) in sets.iter().enumerate().take(ASCII_COUNT) {
        let b = slot_to_byte(slot);
        if has_byte(elig, b) && !slice.is_empty() && slice.iter().all(|&g| cov.contains(g)) { mask |= 1_u128 << b; }
    }
    mask
}
fn fill_exact_masks<'a>(dst: &mut [u128], raw_dst: &mut [u128], covs: impl Iterator<Item = Result<Coverage<'a>, FontError>>, ign: &IgnoreCtx<'_>, is_back: bool, base: u128, dropped: &mut u128) -> Option<bool> {
    let (sets, elig, mut ok) = (if is_back { ign.back } else { ign.fwd }, base & !ign.excl, true);
    for ((d, rd), c) in dst.iter_mut().zip(raw_dst.iter_mut()).zip(covs) {
        let cov = c.ok()?; *rd = exact_printable_mask(&cov, ign.orig, base); if *rd == 0 { return None; }
        *d = exact_printable_mask(&cov, sets, elig); *dropped |= *rd & !*d; ok &= *d != 0;
    }
    Some(ok)
}
fn record_chained_ignore(f3: &ChainedSequenceContextFormat3<'_>, ign: &mut IgnoreCtx<'_>, st: &mut AuditState) {
    let (backs, inputs, looks) = (f3.backtrack_coverages(), f3.input_coverages(), f3.lookahead_coverages());
    if inputs.len() != 1 || backs.len() > MAX_CTX_BACK || looks.len() > MAX_CTX_LOOK { return; }
    let (base, Some(Ok(in_cov))) = (st.eligible & PRINTABLE_MASK, inputs.iter().next()) else { return };
    let raw_in = exact_printable_mask(&in_cov, ign.orig, base); if raw_in == 0 { return; }
    let (mut back, mut look, mut raw_b, mut raw_l, mut drop_nb) = ([0_u128; MAX_CTX_BACK], [0_u128; MAX_CTX_LOOK], [0_u128; MAX_CTX_BACK], [0_u128; MAX_CTX_LOOK], 0_u128);
    let (Some(b_ok), Some(l_ok)) = (fill_exact_masks(&mut back, &mut raw_b, backs.iter(), ign, true, base, &mut drop_nb), fill_exact_masks(&mut look, &mut raw_l, looks.iter(), ign, false, base, &mut drop_nb)) else { return };
    let raw_rule = ContextRule { in0: raw_in, adj_mask: 0, back_len: backs.len() as u8, rest_len: 0, look_len: looks.len() as u8, ignore_mask: 0, back: raw_b, rest: [0; MAX_CTX_REST], look: raw_l };
    let (raw_ok, in0) = (push_ignore_rule(ign.raw_ign, raw_rule).is_some(), exact_printable_mask(&in_cov, ign.fwd, base & !ign.in_excl));
    ign.seen |= raw_ok;
    if !raw_ok || in0 == 0 { st.ignore_anchor_unsafe |= raw_in; return; }
    st.ignore_anchor_unsafe |= raw_in & !in0; st.ignore_neighbor_unsafe |= drop_nb;
    if b_ok && l_ok && let Some(bit) = push_ignore_rule(&mut st.ignore_rules, ContextRule { in0, back, look, ..raw_rule }) { ign.bits |= bit; }
}

#[cold]
#[inline(never)]
pub(super) fn audit_chained(
    ctx: &ChainedSequenceContext<'_>, sets: GlyphSets<'_>, idx: &GlyphIndex, skips: bool,
    ignore: Option<&mut IgnoreCtx<'_>>,
    audit_nested: &mut dyn FnMut(SeqLookupArray<'_>, &mut AuditState) -> Option<()>, st: &mut AuditState,
) -> Option<()> {
    match ctx {
        ChainedSequenceContext::Format1(f1) => {
            let rsets = f1.chained_seq_rule_sets();
            for rs in rsets.iter() {
                let Some(rs) = rs.ok()? else { continue };
                for rule in rs.chained_seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_back, rule.backtrack_sequence().len());
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    bump_u8(&mut st.max_look, rule.lookahead_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f1.coverage();
            let cov_m = idx.covered_mask(&cov, st.eligible);
            if cov_m == 0 { return Some(()); }
            for slot in 0..sets.len() {
                let b = slot_to_byte(slot);
                if !has_byte(cov_m, b) { continue; }
                for &g in sets.get(slot) {
                    if !has_byte(st.eligible, b) { break; }
                    let Some(ci) = cov.get(g) else { continue };
                    let Some(rs) = rsets.get(usize::from(ci)).ok()? else { continue };
                    for rule in rs.chained_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() { continue; }
                        let elig = st.eligible;
                        audit_rule_masks(
                            1_u128 << b,
                            rule.backtrack_sequence().iter().map(|gid| Ok(idx.glyph_mask(gid, ALL_AUDITED_MASK))),
                            rule.input_sequence().iter().map(|gid| Ok(idx.glyph_mask(gid, elig))),
                            rule.lookahead_sequence().iter().map(|gid| Ok(idx.glyph_mask(gid, ALL_AUDITED_MASK))),
                            skips, st,
                        )?;
                    }
                }
            }
        }
        ChainedSequenceContext::Format2(f2) => {
            let rsets = f2.chained_class_seq_rule_sets();
            for rs in rsets.iter() {
                let Some(rs) = rs.ok()? else { continue };
                for rule in rs.chained_class_seq_rules().iter() {
                    let rule = rule.ok()?;
                    bump_u8(&mut st.max_back, rule.backtrack_sequence().len());
                    bump_u8(&mut st.max_input_tail, rule.input_sequence().len());
                    bump_u8(&mut st.max_look, rule.lookahead_sequence().len());
                    audit_nested(rule.seq_lookup_records(), st)?;
                }
            }
            let cov = f2.coverage();
            let cov_m = idx.covered_mask(&cov, st.eligible);
            if cov_m == 0 { return Some(()); }
            let (bcd, icd, lcd) = (f2.backtrack_class_def(), f2.input_class_def(), f2.lookahead_class_def());
            let bcm = ClassMasks::build(idx, &bcd, ALL_AUDITED_MASK);
            let icm = ClassMasks::build(idx, &icd, st.eligible);
            let lcm = ClassMasks::build(idx, &lcd, ALL_AUDITED_MASK);
            for slot in 0..sets.len() {
                let b = slot_to_byte(slot);
                if !has_byte(cov_m, b) { continue; }
                let slice = sets.get(slot);
                for &g in slice {
                    if !has_byte(st.eligible, b) { break; }
                    if slice.len() > 1 && cov.get(g).is_none() { continue; }
                    let Some(rs) = rsets.get(usize::from(icd.get(g))).ok()? else { continue };
                    for rule in rs.chained_class_seq_rules().iter() {
                        let rule = rule.ok()?;
                        if rule.seq_lookup_records().is_empty() { continue; }
                        let elig = st.eligible;
                        audit_rule_masks(
                            1_u128 << b,
                            rule.backtrack_sequence().iter().map(|c| Ok(bcm.mask(c, ALL_AUDITED_MASK))),
                            rule.input_sequence().iter().map(|c| Ok(icm.mask(c, elig))),
                            rule.lookahead_sequence().iter().map(|c| Ok(lcm.mask(c, ALL_AUDITED_MASK))),
                            skips, st,
                        )?;
                    }
                }
            }
        }
        ChainedSequenceContext::Format3(f3) => {
            bump_u8(&mut st.max_back, f3.backtrack_coverages().len());
            bump_u8(&mut st.max_input_tail, f3.input_coverages().len().saturating_sub(1));
            bump_u8(&mut st.max_look, f3.lookahead_coverages().len());
            audit_nested(f3.seq_lookup_records(), st)?;
            if f3.seq_lookup_records().is_empty() {
                if let Some(ign) = ignore { record_chained_ignore(f3, ign, st); }
                return Some(());
            }
            let mut it = f3.input_coverages().iter();
            let in0 = idx.covered_mask(&it.next()?.ok()?, st.eligible);
            if in0 == 0 { return Some(()); }
            let elig = st.eligible;
            audit_rule_masks_inner(in0, &mut f3.backtrack_coverages().iter().map(|c| c.map(|cov| idx.covered_mask(&cov, ALL_AUDITED_MASK))), &mut it.map(|c| c.map(|cov| idx.covered_mask(&cov, elig))), &mut f3.lookahead_coverages().iter().map(|c| c.map(|cov| idx.covered_mask(&cov, ALL_AUDITED_MASK))), skips, ignore.and_then(|ign| ign.seen.then_some(ign.bits)), st)?;
        }
    }
    Some(())
}

/// Single-glyph `GSUB` initial operation budget (`input_len * 1024 + MAX_LOOKUP_OPS` at
/// `input_len == 1`, matching `rune_font::ot::shape::ShapePlan::shape_slots`).
const SINGLE_GLYPH_GSUB_BUDGET: u32 = 1024 + 65_536;
const MAX_GSUB_NESTING_DEPTH: usize = 64;
const MAX_GSUB_BUDGET_MEMO: usize = 1024;

fn ctx_nested_ops(lookups: &GsubLookupList<'_>, records: SeqLookupArray<'_>, depth: usize, memo: &mut Vec<(u16, u32)>) -> Option<u32> {
    let mut total = 0_u32;
    for rec in records.iter() {
        total = total.checked_add(1)?.checked_add(gsub_lookup_max_ops(lookups, rec.lookup_list_index(), depth + 1, memo)?)?;
        if total >= SINGLE_GLYPH_GSUB_BUDGET { return None; }
    }
    Some(total)
}

fn rule_set_max_ops<'a>(
    lookups: &GsubLookupList<'_>, depth: usize, memo: &mut Vec<(u16, u32)>,
    rules: &mut dyn Iterator<Item = Result<Option<SeqLookupArray<'a>>, FontError>>,
) -> Option<u32> {
    let mut set_cost = 0_u32;
    for rule in rules {
        let recs = rule.ok()?;
        set_cost = set_cost.checked_add(1)?;
        if let Some(recs) = recs { set_cost = set_cost.checked_add(ctx_nested_ops(lookups, recs, depth, memo)?)?; }
        if set_cost >= SINGLE_GLYPH_GSUB_BUDGET { return None; }
    }
    Some(set_cost)
}

/// Conservative upper bound on `GSUB` budget operations consumed by lookup `idx` on a 1-glyph
/// buffer with empty `OuterContext`. Returns `None` if a `Multiple` substitution could expand the
/// buffer past 1 glyph, recursion hits `MAX_GSUB_NESTING_DEPTH`, a subtable is malformed, or the
/// bound reaches `SINGLE_GLYPH_GSUB_BUDGET`.
#[cold]
#[inline(never)]
fn gsub_lookup_max_ops(lookups: &GsubLookupList<'_>, idx: u16, depth: usize, memo: &mut Vec<(u16, u32)>) -> Option<u32> {
    if depth >= MAX_GSUB_NESTING_DEPTH { return None; }
    // Safe across depths: a shallower call's bound is an upper bound at any deeper depth (which
    // can only stop earlier at `MAX_GSUB_NESTING_DEPTH`), and `None` results are never cached.
    if let Some(&(_, cached)) = memo.iter().find(|&&(k, _)| k == idx) { return Some(cached); }
    let lookup = lookups.get(usize::from(idx)).ok()?;
    let mut total = 0_u32;
    match lookup.subtables().ok()? {
        // Conservative: an `EmptyExtension` lookup can carry multiple empty subtable entries.
        SubstitutionSubtables::EmptyExtension | SubstitutionSubtables::Multiple(_) => return None,
        SubstitutionSubtables::Single(subs) => total = u32::try_from(subs.iter().count()).ok()?,
        SubstitutionSubtables::Alternate(subs) => total = u32::try_from(subs.iter().count()).ok()?,
        SubstitutionSubtables::Reverse(subs) => total = u32::try_from(subs.iter().count()).ok()?,
        SubstitutionSubtables::Ligature(subs) => for sub in subs.iter() {
            let mut max_ligs = 0_u32;
            for lset in sub.ok()?.ligature_sets().iter() {
                max_ligs = max_ligs.max(u32::try_from(lset.ok()?.ligatures().len()).ok()?);
            }
            total = total.checked_add(1)?.checked_add(max_ligs)?;
            if total >= SINGLE_GLYPH_GSUB_BUDGET { return None; }
        },
        SubstitutionSubtables::Contextual(subs) => for sub in subs.iter() {
            total = total.checked_add(1)?;
            let mut sub_max = 0_u32;
            match sub.ok()? {
                SequenceContext::Format1(f1) => for rs in f1.seq_rule_sets().iter() {
                    let Some(rs) = rs.ok()? else { continue };
                    let mut it = rs.seq_rules().iter().map(|r| r.map(|r| if r.input_sequence().is_empty() { Some(r.seq_lookup_records()) } else { None }));
                    sub_max = sub_max.max(rule_set_max_ops(lookups, depth, memo, &mut it)?);
                },
                SequenceContext::Format2(f2) => for rs in f2.class_seq_rule_sets().iter() {
                    let Some(rs) = rs.ok()? else { continue };
                    let mut it = rs.class_seq_rules().iter().map(|r| r.map(|r| if r.input_sequence().is_empty() { Some(r.seq_lookup_records()) } else { None }));
                    sub_max = sub_max.max(rule_set_max_ops(lookups, depth, memo, &mut it)?);
                },
                SequenceContext::Format3(f3) => {
                    sub_max = 1;
                    if f3.coverages().len() <= 1 { sub_max = sub_max.checked_add(ctx_nested_ops(lookups, f3.seq_lookup_records(), depth, memo)?)?; }
                }
            }
            total = total.checked_add(sub_max)?;
            if total >= SINGLE_GLYPH_GSUB_BUDGET { return None; }
        },
        SubstitutionSubtables::ChainContextual(subs) => for sub in subs.iter() {
            total = total.checked_add(1)?;
            let mut sub_max = 0_u32;
            match sub.ok()? {
                ChainedSequenceContext::Format1(f1) => for rs in f1.chained_seq_rule_sets().iter() {
                    let Some(rs) = rs.ok()? else { continue };
                    let mut it = rs.chained_seq_rules().iter().map(|r| r.map(|r| if r.backtrack_sequence().is_empty() && r.input_sequence().is_empty() && r.lookahead_sequence().is_empty() { Some(r.seq_lookup_records()) } else { None }));
                    sub_max = sub_max.max(rule_set_max_ops(lookups, depth, memo, &mut it)?);
                },
                ChainedSequenceContext::Format2(f2) => for rs in f2.chained_class_seq_rule_sets().iter() {
                    let Some(rs) = rs.ok()? else { continue };
                    let mut it = rs.chained_class_seq_rules().iter().map(|r| r.map(|r| if r.backtrack_sequence().is_empty() && r.input_sequence().is_empty() && r.lookahead_sequence().is_empty() { Some(r.seq_lookup_records()) } else { None }));
                    sub_max = sub_max.max(rule_set_max_ops(lookups, depth, memo, &mut it)?);
                },
                ChainedSequenceContext::Format3(f3) => {
                    sub_max = 1;
                    if f3.backtrack_coverages().is_empty() && f3.input_coverages().len() <= 1 && f3.lookahead_coverages().is_empty() {
                        sub_max = sub_max.checked_add(ctx_nested_ops(lookups, f3.seq_lookup_records(), depth, memo)?)?;
                    }
                }
            }
            total = total.checked_add(sub_max)?;
            if total >= SINGLE_GLYPH_GSUB_BUDGET { return None; }
        },
    }
    if memo.len() >= MAX_GSUB_BUDGET_MEMO { return None; }
    memo.push((idx, total));
    Some(total)
}

#[inline]
fn push_plan_entry(out: &mut Vec<u64>, (idx, value, mask, feat_mask, flags): (u16, u32, u32, u64, u16)) {
    out.push(u64::from(idx) | (u64::from(flags) << 16) | (u64::from(value) << 32));
    out.push(u64::from(mask));
    out.push(feat_mask);
}

/// Encodes `plan`'s exact resolved `GSUB` and `GPOS` lookup schedules into `out` for probe-cache
/// lookup, returning `Some(has_single_gpos)`. `GSUB` `Ligature` lookups (which cannot match on a
/// 1-glyph buffer because `apply_ligature` requires `comp_count >= 2`) are omitted only when the
/// conservative worst-case 1-glyph `GSUB` budget stays strictly below `SINGLE_GLYPH_GSUB_BUDGET`
/// (and no `Multiple` or `EmptyExtension` lookup is present). Multi-glyph `GPOS` entries are
/// omitted only when the plan schedules zero `Single`/`Contextual`/`ChainContextual` `GPOS` lookups
/// (so skipping them cannot affect any subsequent `GPOS` lookup's budget).
#[cold]
#[inline(never)]
pub(in super::super) fn collect_plan_probe_key(
    plan: &rune_font::ShapePlan, gsub: Option<&Gsub<'_>>, gpos: Option<&Gpos<'_>>, out: &mut Vec<u64>,
) -> Option<bool> {
    out.clear();
    let gs_lookups = gsub.map(Gsub::lookup_list).transpose().ok()?;
    let mut gsub_budget_safe = true;
    if let Some(lookups) = gs_lookups.as_ref() {
        let (mut memo, mut total) = (Vec::new(), 0_u32);
        for (idx, _, _, _, _) in plan.gsub_plan_entries() {
            let Some(cost) = gsub_lookup_max_ops(lookups, idx, 0, &mut memo) else { gsub_budget_safe = false; break; };
            match total.checked_add(cost) {
                Some(next) if next < SINGLE_GLYPH_GSUB_BUDGET => total = next,
                _ => { gsub_budget_safe = false; break; }
            }
        }
    }
    out.push(u64::from(plan.has_rphf()));
    let gsub_count_pos = out.len();
    out.push(0);
    let mut kept_gsub = 0_u64;
    for entry in plan.gsub_plan_entries() {
        if gsub_budget_safe && let Some(lookups) = gs_lookups.as_ref()
            && matches!(lookups.get(usize::from(entry.0)).ok()?.subtables().ok()?, SubstitutionSubtables::Ligature(_))
        {
            continue;
        }
        push_plan_entry(out, entry);
        kept_gsub += 1;
    }
    out[gsub_count_pos] = kept_gsub;

    let gp_lookups = gpos.map(Gpos::lookup_list).transpose().ok()?;
    let mut has_single_gpos = false;
    if let Some(lookups) = gp_lookups.as_ref() {
        for (idx, _, _, _, _) in plan.gpos_plan_entries() {
            if matches!(lookups.get(usize::from(idx)).ok()?.subtables().ok()?, PositionSubtables::Single(_) | PositionSubtables::Contextual(_) | PositionSubtables::ChainContextual(_)) {
                has_single_gpos = true;
                break;
            }
        }
    }
    let gpos_count_pos = out.len();
    out.push(0);
    if has_single_gpos {
        let mut kept_gpos = 0_u64;
        for entry in plan.gpos_plan_entries() { push_plan_entry(out, entry); kept_gpos += 1; }
        out[gpos_count_pos] = kept_gpos;
    }
    Some(has_single_gpos)
}

#[inline(never)]
pub(super) fn probe_gpos_reprobe_mask_inner(
    gpos: &Gpos<'_>, active: &[u16], slot_gid: &[GlyphId], tok: fn(usize) -> u8, all_mask: u128,
) -> Option<u128> {
    if active.is_empty() { return Some(0); }
    let lookups = gpos.lookup_list().ok()?;
    let gidx = GlyphIndex::from_sets(slot_gid.as_chunks::<1>().0, tok);
    let mut mask = 0_u128;
    for &idx in active {
        let lookup = lookups.get(usize::from(idx)).ok()?;
        match lookup.subtables().ok()? {
            PositionSubtables::Single(subs) => for sub in subs.iter() {
                let sub = sub.ok()?;
                for (s, &g) in slot_gid.iter().enumerate() {
                    if sub.get(g).ok()?.is_some() { mask |= 1_u128 << tok(s); }
                }
            },
            PositionSubtables::Contextual(subs) => for sub in subs.iter() {
                let cov = match sub.ok()? {
                    SequenceContext::Format1(f) => f.coverage(),
                    SequenceContext::Format2(f) => f.coverage(),
                    SequenceContext::Format3(f) => { let Some(c) = f.coverages().iter().next() else { continue }; c.ok()? }
                };
                mask |= gidx.covered_mask(&cov, all_mask);
            },
            PositionSubtables::ChainContextual(subs) => for sub in subs.iter() {
                let cov = match sub.ok()? {
                    ChainedSequenceContext::Format1(f) => f.coverage(),
                    ChainedSequenceContext::Format2(f) => f.coverage(),
                    ChainedSequenceContext::Format3(f) => { let Some(c) = f.input_coverages().iter().next() else { continue }; c.ok()? }
                };
                mask |= gidx.covered_mask(&cov, all_mask);
            },
            _ => {}
        }
    }
    Some(mask)
}

#[cold]
#[inline(never)]
pub(super) fn audit_gpos_var_single(
    subs: Subtables<'_, SinglePos<'_>>, var: GposVar<'_>, slot_gid: &[GlyphId; TOTAL_SLOTS],
    eligible: u128, has_pairs: bool, var_single_mask: &mut u128,
) -> Option<()> {
    let check_adv = var.ivs.is_some() && has_pairs;
    let need = if check_adv { ValueFormat::X_ADVANCE.bits() | ValueFormat::X_ADVANCE_DEVICE.bits() } else { ValueFormat::X_ADVANCE_DEVICE.bits() };
    for sub in subs.iter() {
        let sub = sub.ok()?;
        if (sub.value_format().bits() & need) == 0 { continue; }
        for (s, &g) in slot_gid.iter().enumerate() {
            let b = slot_to_byte(s);
            if has_byte(eligible, b) && sub.get(g).ok()?.is_some_and(|v| v.x_advance_device != 0 || (check_adv && v.x_advance != 0)) { *var_single_mask |= 1_u128 << b; }
        }
    }
    Some(())
}

#[cold]
#[inline(never)]
pub(super) fn drop_gpos_covs(subs: PositionSubtables<'_>, gidx: &GlyphIndex, eligible: &mut u128) -> Option<()> {
    match subs {
        PositionSubtables::Pair(subs) => for sub in subs.iter() { *eligible &= !gidx.covered_mask(&sub.ok()?.coverage(), *eligible); },
        PositionSubtables::Cursive(subs) => for sub in subs.iter() { *eligible &= !gidx.covered_mask(&sub.ok()?.coverage(), *eligible); },
        PositionSubtables::MarkToBase(subs) => for sub in subs.iter() { *eligible &= !gidx.covered_mask(&sub.ok()?.mark_coverage(), *eligible); },
        PositionSubtables::MarkToLig(subs) => for sub in subs.iter() { *eligible &= !gidx.covered_mask(&sub.ok()?.mark_coverage(), *eligible); },
        PositionSubtables::MarkToMark(subs) => for sub in subs.iter() { *eligible &= !gidx.covered_mask(&sub.ok()?.mark1_coverage(), *eligible); },
        PositionSubtables::EmptyExtension | PositionSubtables::Single(_) | PositionSubtables::Contextual(_) | PositionSubtables::ChainContextual(_) => {}
    }
    Some(())
}

fn audit_gpos_nested(lookups: &GposLookupList<'_>, records: SeqLookupArray<'_>, st: &mut AuditState) -> Option<()> {
    for rec in records.iter() {
        let Ok(sub_l) = lookups.get(usize::from(rec.lookup_list_index())) else { st.nested_unsafe = true; continue; };
        if sub_l.lookup_flag().contains(LookupFlag::IGNORE_BASE_GLYPHS) || sub_l.lookup_flag().contains(LookupFlag::IGNORE_LIGATURES) { st.any_skip_non_marks = true; continue; }
        match sub_l.subtables().ok()? {
            PositionSubtables::EmptyExtension | PositionSubtables::Single(_) => {}
            PositionSubtables::Pair(_) => {
                let reach = usize::from(rec.sequence_index()).saturating_add(1);
                bump_u8(&mut st.max_look, reach);
                bump_u8(&mut st.max_input_tail, reach);
            }
            _ => st.nested_unsafe = true,
        }
    }
    Some(())
}

#[cold]
#[inline(never)]
pub(super) fn audit_gpos_contextual(
    subs: Subtables<'_, SequenceContext<'_>>, lookups: &GposLookupList<'_>,
    slot_gid: &[GlyphId; TOTAL_SLOTS], gidx: &GlyphIndex, skips: bool, st: &mut AuditState,
) -> Option<()> {
    let mut nested = |records: SeqLookupArray<'_>, st: &mut AuditState| audit_gpos_nested(lookups, records, st);
    for sub in subs.iter() { audit_seq(&sub.ok()?, GlyphSets::Single(slot_gid), gidx, skips, &mut nested, st)?; }
    Some(())
}

#[cold]
#[inline(never)]
pub(super) fn audit_gpos_chain_contextual(
    subs: Subtables<'_, ChainedSequenceContext<'_>>, lookups: &GposLookupList<'_>,
    slot_gid: &[GlyphId; TOTAL_SLOTS], gidx: &GlyphIndex, skips: bool, st: &mut AuditState,
) -> Option<()> {
    let mut nested = |records: SeqLookupArray<'_>, st: &mut AuditState| audit_gpos_nested(lookups, records, st);
    for sub in subs.iter() { audit_chained(&sub.ok()?, GlyphSets::Single(slot_gid), gidx, skips, None, &mut nested, st)?; }
    Some(())
}

#[cold]
#[inline(never)]
pub(super) fn audit_pair_format1(f1: PairPosFormat1<'_>, env: &PairEnv<'_, '_>, by_gid: &mut Option<SlotByGid>, out: &mut PairMut<'_>) -> Option<()> {
    let cov = f1.coverage();
    let cov_m = env.gidx.covered_mask(&cov, *out.eligible);
    if cov_m == 0 { return Some(()); }
    let (bad, has_var) = pair_vf_mode(f1.value_format1(), f1.value_format2(), env.var);
    if bad { *out.eligible &= !cov_m; return Some(()); }
    let lookup: &SlotByGid = by_gid.get_or_insert_with(|| SlotByGid::from_slice(env.slot_gid));
    for (s1, &g1) in env.slot_gid.iter().enumerate() {
        let b1 = slot_to_byte(s1);
        if !has_byte(cov_m, b1) || !has_byte(*out.eligible, b1) { continue; }
        let Some(ci) = cov.get(g1) else { continue };
        let pair_set = f1.pair_set(usize::from(ci)).ok()?;
        let parent = pair_set.data();
        for rec in pair_set.iter() {
            let hits = lookup.slots(rec.second_glyph);
            if hits.is_empty() { continue; }
            let (mut drop_b1, mut var_x_adv) = (false, (!has_var).then_some((0.0_f32, None)));
            for &(_, s2_u8) in hits {
                let s2 = usize::from(s2_u8);
                let b2 = slot_to_byte(s2);
                if !has_byte(*out.eligible, b2) || has_byte(out.matched[s1], b2) { continue; }
                let mut nf = None;
                let (vd, vidx) = if let Some(v) = var_x_adv { v }
                else if let Some(v) = resolve_var_x_advance_idx(parent, rec.value1.x_advance_device, env.var, &mut nf) { var_x_adv = Some(v); v }
                else {
                    if nf.is_some() && let Some(r) = out.recorder.as_deref_mut() { r.cacheable = false; }
                    drop_b1 = true; break;
                };
                out.matched[s1] |= 1_u128 << b2;
                if record_pair(s1, s2, rec.value1, vd, out.eligible, out.advances, out.pair_first_mask) {
                    if rec.value1.x_placement == 0 && rec.value1.y_placement == 0 && let Some(r) = out.recorder.as_deref_mut() { r.cacheable = false; }
                    drop_b1 = true; break;
                }
                if let Some(r) = out.recorder.as_deref_mut() { r.record(s1, s2, rec.value1.x_advance, vidx); }
            }
            if drop_b1 { *out.eligible &= !(1_u128 << b1); break; }
        }
    }
    Some(())
}

/// Collects sorted, deduplicated unconditional (`feat_mask == 0`) lookup indices.
/// Callers guarantee global-only features matching the plan and a 1-glyph buffer with empty outer
/// context, so `RangedPlan::apply_masks` leaves `GlyphInfo::feat_mask == 0` (ranged and automatic
/// `U+2044` `numr`/`dnom`/`frac` lookups cannot fire on a single glyph).
fn plan_lookup_indices(iter: &mut dyn Iterator<Item = (u16, u32, u32, u64, u16)>) -> Vec<u16> {
    let mut out: Vec<u16> = iter.filter(|e| e.3 == 0).map(|e| e.0).collect();
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a < b);
    out.dedup();
    out
}

fn any_rule_ok(iter: &mut dyn Iterator<Item = Result<bool, FontError>>) -> Option<bool> {
    for r in iter {
        if r.ok()? { return Some(true); }
    }
    Some(false)
}

#[cold]
#[inline(never)]
fn seq_ctx_single_mask(ctx: &SequenceContext<'_>, gidx: &GlyphIndex, all: u128) -> Option<u128> {
    match ctx {
        SequenceContext::Format1(f1) => {
            let cov = gidx.covered_mask(&f1.coverage(), all);
            if cov == 0 { return Some(0); }
            for rs in f1.seq_rule_sets().iter() {
                let Some(rs) = rs.ok()? else { continue };
                if any_rule_ok(&mut rs.seq_rules().iter().map(|r| r.map(|r| r.input_sequence().is_empty() && !r.seq_lookup_records().is_empty())))? { return Some(cov); }
            }
            Some(0)
        }
        SequenceContext::Format2(f2) => {
            let cov = gidx.covered_mask(&f2.coverage(), all);
            if cov == 0 { return Some(0); }
            for rs in f2.class_seq_rule_sets().iter() {
                let Some(rs) = rs.ok()? else { continue };
                if any_rule_ok(&mut rs.class_seq_rules().iter().map(|r| r.map(|r| r.input_sequence().is_empty() && !r.seq_lookup_records().is_empty())))? { return Some(cov); }
            }
            Some(0)
        }
        SequenceContext::Format3(f3) => {
            let covs = f3.coverages();
            if covs.is_empty() { return None; }
            if covs.len() > 1 || f3.seq_lookup_records().is_empty() { return Some(0); }
            Some(gidx.covered_mask(&covs.iter().next()?.ok()?, all))
        }
    }
}

#[cold]
#[inline(never)]
fn chain_ctx_single_mask(ctx: &ChainedSequenceContext<'_>, gidx: &GlyphIndex, all: u128) -> Option<u128> {
    match ctx {
        ChainedSequenceContext::Format1(f1) => {
            let cov = gidx.covered_mask(&f1.coverage(), all);
            if cov == 0 { return Some(0); }
            for rs in f1.chained_seq_rule_sets().iter() {
                let Some(rs) = rs.ok()? else { continue };
                if any_rule_ok(&mut rs.chained_seq_rules().iter().map(|r| r.map(|r| r.backtrack_sequence().is_empty() && r.input_sequence().is_empty() && r.lookahead_sequence().is_empty() && !r.seq_lookup_records().is_empty())))? { return Some(cov); }
            }
            Some(0)
        }
        ChainedSequenceContext::Format2(f2) => {
            let cov = gidx.covered_mask(&f2.coverage(), all);
            if cov == 0 { return Some(0); }
            for rs in f2.chained_class_seq_rule_sets().iter() {
                let Some(rs) = rs.ok()? else { continue };
                if any_rule_ok(&mut rs.chained_class_seq_rules().iter().map(|r| r.map(|r| r.backtrack_sequence().is_empty() && r.input_sequence().is_empty() && r.lookahead_sequence().is_empty() && !r.seq_lookup_records().is_empty())))? { return Some(cov); }
            }
            Some(0)
        }
        ChainedSequenceContext::Format3(f3) => {
            let ins = f3.input_coverages();
            if ins.is_empty() { return None; }
            if !f3.backtrack_coverages().is_empty() || ins.len() > 1 || !f3.lookahead_coverages().is_empty() || f3.seq_lookup_records().is_empty() { return Some(0); }
            Some(gidx.covered_mask(&ins.iter().next()?.ok()?, all))
        }
    }
}

#[inline(never)]
pub(super) fn single_glyph_probe_mask_inner(
    plan: &rune_font::ShapePlan, gsub: Option<&Gsub<'_>>, gpos: Option<&Gpos<'_>>,
    cmap_gids: &[GlyphId], tok: fn(usize) -> u8, all_mask: u128,
) -> Option<u128> {
    let gs_ids = if gsub.is_some() { plan_lookup_indices(&mut plan.gsub_plan_entries()) } else { Vec::new() };
    let gp_ids = if gpos.is_some() { plan_lookup_indices(&mut plan.gpos_plan_entries()) } else { Vec::new() };
    if gs_ids.is_empty() && gp_ids.is_empty() { return Some(0); }
    let gidx = GlyphIndex::from_sets(cmap_gids.as_chunks::<1>().0, tok);
    let mut mask = 0_u128;
    if let Some(gr) = gsub && !gs_ids.is_empty() {
        let lookups = gr.lookup_list().ok()?;
        for idx in gs_ids {
            match lookups.get(usize::from(idx)).ok()?.subtables().ok()? {
                SubstitutionSubtables::EmptyExtension | SubstitutionSubtables::Ligature(_) => {}
                SubstitutionSubtables::Single(s) => for sub in s.iter() { mask |= gidx.covered_mask(&sub.ok()?.coverage(), all_mask); },
                SubstitutionSubtables::Multiple(s) => for sub in s.iter() { mask |= gidx.covered_mask(&sub.ok()?.coverage(), all_mask); },
                SubstitutionSubtables::Alternate(s) => for sub in s.iter() { mask |= gidx.covered_mask(&sub.ok()?.coverage(), all_mask); },
                SubstitutionSubtables::Contextual(s) => for sub in s.iter() { mask |= seq_ctx_single_mask(&sub.ok()?, &gidx, all_mask)?; },
                SubstitutionSubtables::ChainContextual(s) => for sub in s.iter() { mask |= chain_ctx_single_mask(&sub.ok()?, &gidx, all_mask)?; },
                SubstitutionSubtables::Reverse(s) => for sub in s.iter() {
                    let sub = sub.ok()?;
                    if sub.backtrack_coverages().is_empty() && sub.lookahead_coverages().is_empty() { mask |= gidx.covered_mask(&sub.coverage(), all_mask); }
                },
            }
            if mask == all_mask { return Some(all_mask); }
        }
    }
    if let Some(gp) = gpos && !gp_ids.is_empty() {
        let lookups = gp.lookup_list().ok()?;
        for idx in gp_ids {
            match lookups.get(usize::from(idx)).ok()?.subtables().ok()? {
                PositionSubtables::Single(s) => for sub in s.iter() { mask |= gidx.covered_mask(&sub.ok()?.coverage(), all_mask); },
                PositionSubtables::Contextual(s) => for sub in s.iter() { mask |= seq_ctx_single_mask(&sub.ok()?, &gidx, all_mask)?; },
                PositionSubtables::ChainContextual(s) => for sub in s.iter() { mask |= chain_ctx_single_mask(&sub.ok()?, &gidx, all_mask)?; },
                PositionSubtables::EmptyExtension | PositionSubtables::Pair(_) | PositionSubtables::Cursive(_)
                | PositionSubtables::MarkToBase(_) | PositionSubtables::MarkToLig(_) | PositionSubtables::MarkToMark(_) => {}
            }
            if mask == all_mask { return Some(all_mask); }
        }
    }
    Some(mask)
}
