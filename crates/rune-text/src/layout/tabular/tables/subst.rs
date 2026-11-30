//! OpenType `GSUB` lookup verification for tabular-digit substitution.

use skrifa::raw::tables::gsub::{self, SingleSubst, SubstitutionLookup, SubstitutionSubtables};
use skrifa::raw::tables::layout::CoverageTable;
use skrifa::{GlyphId16, Tag};

use super::context::{check_chained_context, check_sequence_context};
use super::run::RunState;
use super::{collect_active_lookups, flag_skips_bases_or_ligs};

fn apply_single_subst_to_gid(sub: &SingleSubst<'_>, g: GlyphId16) -> Option<Option<GlyphId16>> {
    match sub {
        SingleSubst::Format1(f1) => {
            let cov = f1.coverage().ok()?;
            if cov.get(g).is_some() {
                let next = (g.to_u16() as i32 + f1.delta_glyph_id() as i32) & 0xffff;
                Some(Some(GlyphId16::new(next as u16)))
            } else {
                Some(None)
            }
        }
        SingleSubst::Format2(f2) => {
            let cov = f2.coverage().ok()?;
            if let Some(idx) = cov.get(g) {
                let next = f2.substitute_glyph_ids().get(idx as usize)?.get();
                Some(Some(next))
            } else {
                Some(None)
            }
        }
    }
}

fn apply_single_lookup_at(
    lookup: &SubstitutionLookup<'_>,
    state: &mut RunState,
    pos: usize,
) -> bool {
    let Ok(SubstitutionSubtables::Single(subs)) = lookup.subtables() else {
        return false;
    };
    let existing = state.pos_glyphs[pos].clone();
    for sub in subs.iter() {
        let Ok(sub) = sub else { return false };
        for g in &existing {
            let Some(mapped) = apply_single_subst_to_gid(&sub, *g) else { return false };
            if let Some(next) = mapped {
                state.add_glyph_at(pos, next);
            }
        }
    }
    true
}

pub(super) fn verify_gsub(gsub: &gsub::Gsub<'_>, active_tags: &[Tag], state: &mut RunState) -> bool {
    let Ok(fl) = gsub.feature_list() else { return false };
    let Ok(ll) = gsub.lookup_list() else { return false };
    let Some(active) = collect_active_lookups(&fl, gsub.feature_variations(), active_tags) else {
        return false;
    };
    let lookups = ll.lookups();

    for idx in active {
        let Ok(lookup) = lookups.get(idx as usize) else { return false };
        let flag = lookup.lookup_flag();
        let Ok(subtables) = lookup.subtables() else { return false };
        match subtables {
            SubstitutionSubtables::EmptyExtension => {}
            SubstitutionSubtables::Single(subs) => {
                for sub in subs.iter() {
                    let Ok(sub) = sub else { return false };
                    for pos in 0..state.len() {
                        if let Some(ds) = state.digit_slot[pos] {
                            let mut next_cur = state.cur_digit[ds];
                            let mut any_mapped = false;
                            let mut all_mapped = true;
                            for (d, slot) in next_cur.iter_mut().enumerate() {
                                let g = state.cur_digit[ds][d];
                                let Some(mapped) = apply_single_subst_to_gid(&sub, g) else { return false };
                                if let Some(next) = mapped {
                                    any_mapped = true;
                                    state.add_glyph_at(pos, next);
                                    *slot = next;
                                } else {
                                    all_mapped = false;
                                }
                            }
                            // Update `cur_digit` when this SingleSubst either applies uniformly
                            // to all 10 digits or produces an observed final digit glyph (e.g.
                            // `zero` feature replacing only `'0'`).
                            if any_mapped {
                                for (d, &next) in next_cur.iter().enumerate() {
                                    if all_mapped || next == state.observed_digits[ds][d] {
                                        state.cur_digit[ds][d] = next;
                                    }
                                }
                            }
                        } else {
                            let cur = state.pos_glyphs[pos].clone();
                            for g in cur {
                                let Some(mapped) = apply_single_subst_to_gid(&sub, g) else { return false };
                                if let Some(next) = mapped {
                                    state.add_glyph_at(pos, next);
                                }
                            }
                        }
                    }
                }
            }
            SubstitutionSubtables::Multiple(subs) => {
                for sub in subs.iter() {
                    let Ok(sub) = sub else { return false };
                    let Ok(cov) = sub.coverage() else { return false };
                    if (0..state.len()).any(|p| state.pos_matches(p, &cov)) {
                        return false;
                    }
                }
            }
            SubstitutionSubtables::Alternate(subs) => {
                for sub in subs.iter() {
                    let Ok(sub) = sub else { return false };
                    let Ok(cov) = sub.coverage() else { return false };
                    let sets = sub.alternate_sets();
                    for pos in 0..state.len() {
                        if let Some(ds) = state.digit_slot[pos] {
                            for d in 0..10 {
                                let g = state.cur_digit[ds][d];
                                if let Some(ci) = cov.get(g) {
                                    let Ok(aset) = sets.get(ci as usize) else { return false };
                                    for alt in aset.alternate_glyph_ids() {
                                        let a = alt.get();
                                        state.add_glyph_at(pos, a);
                                        if a == state.observed_digits[ds][d] {
                                            state.cur_digit[ds][d] = a;
                                        }
                                    }
                                }
                            }
                        } else {
                            let cur = state.pos_glyphs[pos].clone();
                            for g in cur {
                                if let Some(ci) = cov.get(g) {
                                    let Ok(aset) = sets.get(ci as usize) else { return false };
                                    for alt in aset.alternate_glyph_ids() {
                                        state.add_glyph_at(pos, alt.get());
                                    }
                                }
                            }
                        }
                    }
                }
            }
            SubstitutionSubtables::Ligature(subs) => {
                for sub in subs.iter() {
                    let Ok(sub) = sub else { return false };
                    let Ok(cov) = sub.coverage() else { return false };
                    let lsets = sub.ligature_sets();
                    for pos in 0..state.len() {
                        for &g in &state.pos_glyphs[pos] {
                            let Some(ci) = cov.get(g) else { continue };
                            if flag_skips_bases_or_ligs(flag) {
                                return false;
                            }
                            let Ok(lset) = lsets.get(ci as usize) else { return false };
                            for lig in lset.ligatures().iter() {
                                let Ok(lig) = lig else { return false };
                                let comps = lig.component_glyph_ids();
                                let end = pos + 1 + comps.len();
                                if end > state.len() || !state.has_digit_in(pos..end) {
                                    continue;
                                }
                                let matched = comps.iter().enumerate().all(|(k, c)| {
                                    state.pos_glyphs[pos + 1 + k].contains(&c.get())
                                });
                                if matched {
                                    return false;
                                }
                            }
                        }
                    }
                }
            }
            SubstitutionSubtables::Contextual(subs) => {
                let mut nested_single: Vec<(usize, u16)> = Vec::new();
                for sub in subs.iter() {
                    let Ok(sub) = sub else { return false };
                    if !check_sequence_context(&sub, flag, state, &mut nested_single) {
                        return false;
                    }
                }
                for (pos, nested_idx) in nested_single {
                    let Ok(nested) = lookups.get(nested_idx as usize) else { return false };
                    if !apply_single_lookup_at(&nested, state, pos) {
                        return false;
                    }
                }
            }
            SubstitutionSubtables::ChainContextual(subs) => {
                let mut nested_single: Vec<(usize, u16)> = Vec::new();
                for sub in subs.iter() {
                    let Ok(sub) = sub else { return false };
                    if !check_chained_context(&sub, flag, state, &mut nested_single) {
                        return false;
                    }
                }
                for (pos, nested_idx) in nested_single {
                    let Ok(nested) = lookups.get(nested_idx as usize) else { return false };
                    if !apply_single_lookup_at(&nested, state, pos) {
                        return false;
                    }
                }
            }
            SubstitutionSubtables::Reverse(subs) => {
                for sub in subs.iter() {
                    let Ok(sub) = sub else { return false };
                    let Ok(cov) = sub.coverage() else { return false };
                    let b_covs: Vec<CoverageTable<'_>> = match sub.backtrack_coverages().iter().collect::<Result<_, _>>() {
                        Ok(v) => v,
                        Err(_) => return false,
                    };
                    let l_covs: Vec<CoverageTable<'_>> = match sub.lookahead_coverages().iter().collect::<Result<_, _>>() {
                        Ok(v) => v,
                        Err(_) => return false,
                    };
                    let subst_gids = sub.substitute_glyph_ids();
                    for pos in 0..state.len() {
                        if !state.pos_matches(pos, &cov) {
                            continue;
                        }
                        if flag_skips_bases_or_ligs(flag) {
                            return false;
                        }
                        if pos < b_covs.len() || pos + 1 + l_covs.len() > state.len() {
                            continue;
                        }
                        let b_ok = b_covs.iter().enumerate().all(|(k, c)| state.pos_matches(pos - 1 - k, c));
                        let l_ok = l_covs.iter().enumerate().all(|(k, c)| state.pos_matches(pos + 1 + k, c));
                        if !(b_ok && l_ok) {
                            continue;
                        }
                        let win = (pos - b_covs.len())..(pos + 1 + l_covs.len());
                        if state.has_digit_in(win) {
                            if state.digit_slot[pos].is_some() {
                                return false;
                            }
                            let b_sym = b_covs.iter().enumerate().all(|(k, c)| state.digit_symmetric_match(pos - 1 - k, c));
                            let l_sym = l_covs.iter().enumerate().all(|(k, c)| state.digit_symmetric_match(pos + 1 + k, c));
                            if !(b_sym && l_sym) {
                                return false;
                            }
                        }
                        let cur = state.pos_glyphs[pos].clone();
                        for g in cur {
                            if let Some(ci) = cov.get(g) {
                                let Some(rep) = subst_gids.get(ci as usize) else { return false };
                                state.add_glyph_at(pos, rep.get());
                            }
                        }
                    }
                }
            }
        }
    }
    true
}
