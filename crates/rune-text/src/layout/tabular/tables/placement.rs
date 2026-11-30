//! OpenType `GPOS` lookup verification for tabular-digit substitution.

use skrifa::raw::tables::gpos::{self, PositionLookup, PositionSubtables};
use skrifa::Tag;

use super::context::{check_chained_context, check_sequence_context};
use super::run::RunState;
use super::{collect_active_lookups, flag_skips_bases_or_ligs};

pub(super) fn verify_gpos(gpos: &gpos::Gpos<'_>, active_tags: &[Tag], state: &RunState) -> bool {
    let Ok(fl) = gpos.feature_list() else { return false };
    let Ok(ll) = gpos.lookup_list() else { return false };
    let Some(active) = collect_active_lookups(&fl, gpos.feature_variations(), active_tags) else {
        return false;
    };
    let lookups = ll.lookups();

    for idx in active {
        let Ok(lookup) = lookups.get(idx as usize) else { return false };
        let flag = lookup.lookup_flag();
        let Ok(subtables) = lookup.subtables() else { return false };
        match subtables {
            PositionSubtables::EmptyExtension | PositionSubtables::Single(_) => {}
            PositionSubtables::Pair(_) => {
                // PairPos is exhaustively tested across all adjacent pairs by the 10 uniform
                // fills and the 102-byte De Bruijn probe, provided it does not skip base glyphs
                // or ligatures to kern non-adjacent slots.
                if flag_skips_bases_or_ligs(flag) {
                    return false;
                }
            }
            PositionSubtables::Cursive(subs) => {
                for sub in subs.iter() {
                    let Ok(sub) = sub else { return false };
                    let Ok(cov) = sub.coverage() else { return false };
                    if (0..state.len()).any(|p| state.pos_matches(p, &cov)) {
                        return false;
                    }
                }
            }
            PositionSubtables::MarkToBase(subs) => {
                for sub in subs.iter() {
                    let Ok(sub) = sub else { return false };
                    let Ok(cov) = sub.mark_coverage() else { return false };
                    if (0..state.len()).any(|p| state.pos_matches(p, &cov)) {
                        return false;
                    }
                }
            }
            PositionSubtables::MarkToLig(subs) => {
                for sub in subs.iter() {
                    let Ok(sub) = sub else { return false };
                    let Ok(cov) = sub.mark_coverage() else { return false };
                    if (0..state.len()).any(|p| state.pos_matches(p, &cov)) {
                        return false;
                    }
                }
            }
            PositionSubtables::MarkToMark(subs) => {
                for sub in subs.iter() {
                    let Ok(sub) = sub else { return false };
                    let Ok(cov1) = sub.mark1_coverage() else { return false };
                    if (0..state.len()).any(|p| state.pos_matches(p, &cov1)) {
                        return false;
                    }
                }
            }
            PositionSubtables::Contextual(subs) => {
                let mut nested: Vec<(usize, u16)> = Vec::new();
                for sub in subs.iter() {
                    let Ok(sub) = sub else { return false };
                    if !check_sequence_context(&sub, flag, state, &mut nested) {
                        return false;
                    }
                }
                if !check_nested_gpos_single(&lookups, &nested) {
                    return false;
                }
            }
            PositionSubtables::ChainContextual(subs) => {
                let mut nested: Vec<(usize, u16)> = Vec::new();
                for sub in subs.iter() {
                    let Ok(sub) = sub else { return false };
                    if !check_chained_context(&sub, flag, state, &mut nested) {
                        return false;
                    }
                }
                if !check_nested_gpos_single(&lookups, &nested) {
                    return false;
                }
            }
        }
    }
    true
}

fn check_nested_gpos_single<'a>(
    lookups: &skrifa::raw::ArrayOfOffsets<'a, PositionLookup<'a>, skrifa::raw::types::Offset16>,
    nested: &[(usize, u16)],
) -> bool {
    for &(_, idx) in nested {
        let Ok(l) = lookups.get(idx as usize) else { return false };
        if !matches!(l.subtables(), Ok(PositionSubtables::Single(_) | PositionSubtables::EmptyExtension)) {
            return false;
        }
    }
    true
}
