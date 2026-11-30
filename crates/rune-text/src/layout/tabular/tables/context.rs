//! Contextual and chained contextual OpenType rule verification (`SequenceContext` / `ChainedSequenceContext`).

use skrifa::raw::tables::layout::{
    ChainedSequenceContext, CoverageTable, LookupFlag, SequenceContext, SequenceLookupRecord,
};
use skrifa::GlyphId16;

use super::flag_skips_bases_or_ligs;
use super::run::{ClassMatcher, CoveredClassMatcher, GlyphMatcher, RunState};

/// Checks one matched contextual window: if the window overlaps any digit slot, every digit slot
/// in the window must match all 10 digits symmetrically and no nested lookup may target a digit
/// slot. Records every nested lookup targeting a non-digit position into `nested_out`.
#[allow(clippy::too_many_arguments)]
fn check_matched_window<B: GlyphMatcher, I: GlyphMatcher, L: GlyphMatcher>(
    state: &RunState,
    pos: usize,
    backtrack: &[B],
    first_input: &impl GlyphMatcher,
    rest_input: &[I],
    lookahead: &[L],
    records: &[SequenceLookupRecord],
    nested_out: &mut Vec<(usize, u16)>,
) -> bool {
    let input_len = 1 + rest_input.len();
    let win_start = pos - backtrack.len();
    let win_end = pos + input_len + lookahead.len();
    let overlaps_digit = state.has_digit_in(win_start..win_end);

    if overlaps_digit {
        let b_sym = backtrack.iter().enumerate().all(|(k, m)| state.digit_symmetric_match(pos - 1 - k, m));
        let i0_sym = state.digit_symmetric_match(pos, first_input);
        let ir_sym = rest_input.iter().enumerate().all(|(k, m)| state.digit_symmetric_match(pos + 1 + k, m));
        let l_sym = lookahead.iter().enumerate().all(|(k, m)| state.digit_symmetric_match(pos + input_len + k, m));
        if !(b_sym && i0_sym && ir_sym && l_sym) {
            return false;
        }
    }
    for rec in records {
        let target = pos + rec.sequence_index() as usize;
        if target >= state.len() || state.digit_slot[target].is_some() {
            return false;
        }
        nested_out.push((target, rec.lookup_list_index()));
    }
    true
}

pub(super) fn check_sequence_context(
    ctx: &SequenceContext<'_>,
    flag: LookupFlag,
    state: &RunState,
    nested_out: &mut Vec<(usize, u16)>,
) -> bool {
    const EMPTY: &[GlyphId16] = &[];
    match ctx {
        SequenceContext::Format1(f1) => {
            let Ok(cov) = f1.coverage() else { return false };
            let sets = f1.seq_rule_sets();
            for pos in 0..state.len() {
                for &g in &state.pos_glyphs[pos] {
                    let Some(ci) = cov.get(g) else { continue };
                    if flag_skips_bases_or_ligs(flag) {
                        return false;
                    }
                    let Some(rset) = sets.get(ci as usize) else { continue };
                    let Ok(rset) = rset else { return false };
                    for rule in rset.seq_rules().iter() {
                        let Ok(rule) = rule else { return false };
                        let rest: Vec<GlyphId16> = rule.input_sequence().iter().map(|v| v.get()).collect();
                        if pos + 1 + rest.len() > state.len() {
                            continue;
                        }
                        if rest.iter().enumerate().all(|(k, m)| state.pos_matches(pos + 1 + k, m))
                            && !check_matched_window(state, pos, EMPTY, &g, &rest, EMPTY, rule.seq_lookup_records(), nested_out)
                        {
                            return false;
                        }
                    }
                }
            }
            true
        }
        SequenceContext::Format2(f2) => {
            let Ok(cov) = f2.coverage() else { return false };
            let Ok(cd) = f2.class_def() else { return false };
            let sets = f2.class_seq_rule_sets();
            for pos in 0..state.len() {
                let mut seen_classes = Vec::new();
                for &g in &state.pos_glyphs[pos] {
                    if cov.get(g).is_none() {
                        continue;
                    }
                    if flag_skips_bases_or_ligs(flag) {
                        return false;
                    }
                    let cls = cd.get(g);
                    if seen_classes.contains(&cls) {
                        continue;
                    }
                    seen_classes.push(cls);
                    let Some(rset) = sets.get(cls as usize) else { continue };
                    let Ok(rset) = rset else { return false };
                    let first_m = CoveredClassMatcher { coverage: &cov, class_def: &cd, class: cls };
                    for rule in rset.class_seq_rules().iter() {
                        let Ok(rule) = rule else { return false };
                        let rest: Vec<ClassMatcher<'_>> = rule
                            .input_sequence()
                            .iter()
                            .map(|c| ClassMatcher { class_def: &cd, class: c.get() })
                            .collect();
                        if pos + 1 + rest.len() > state.len() {
                            continue;
                        }
                        if rest.iter().enumerate().all(|(k, m)| state.pos_matches(pos + 1 + k, m))
                            && !check_matched_window(state, pos, EMPTY, &first_m, &rest, EMPTY, rule.seq_lookup_records(), nested_out)
                        {
                            return false;
                        }
                    }
                }
            }
            true
        }
        SequenceContext::Format3(f3) => {
            let covs: Vec<CoverageTable<'_>> = match f3.coverages().iter().collect::<Result<_, _>>() {
                Ok(v) => v,
                Err(_) => return false,
            };
            let Some((first, rest)) = covs.split_first() else { return true };
            for pos in 0..state.len() {
                if !state.pos_matches(pos, first) {
                    continue;
                }
                if flag_skips_bases_or_ligs(flag) {
                    return false;
                }
                if pos + covs.len() > state.len() {
                    continue;
                }
                if rest.iter().enumerate().all(|(k, m)| state.pos_matches(pos + 1 + k, m))
                    && !check_matched_window(state, pos, EMPTY, first, rest, EMPTY, f3.seq_lookup_records(), nested_out)
                {
                    return false;
                }
            }
            true
        }
    }
}

pub(super) fn check_chained_context(
    ctx: &ChainedSequenceContext<'_>,
    flag: LookupFlag,
    state: &RunState,
    nested_out: &mut Vec<(usize, u16)>,
) -> bool {
    match ctx {
        ChainedSequenceContext::Format1(f1) => {
            let Ok(cov) = f1.coverage() else { return false };
            let sets = f1.chained_seq_rule_sets();
            for pos in 0..state.len() {
                for &g in &state.pos_glyphs[pos] {
                    let Some(ci) = cov.get(g) else { continue };
                    if flag_skips_bases_or_ligs(flag) {
                        return false;
                    }
                    let Some(rset) = sets.get(ci as usize) else { continue };
                    let Ok(rset) = rset else { return false };
                    for rule in rset.chained_seq_rules().iter() {
                        let Ok(rule) = rule else { return false };
                        let back: Vec<GlyphId16> = rule.backtrack_sequence().iter().map(|v| v.get()).collect();
                        let rest: Vec<GlyphId16> = rule.input_sequence().iter().map(|v| v.get()).collect();
                        let look: Vec<GlyphId16> = rule.lookahead_sequence().iter().map(|v| v.get()).collect();
                        let input_len = 1 + rest.len();
                        if pos < back.len() || pos + input_len + look.len() > state.len() {
                            continue;
                        }
                        let ok = back.iter().enumerate().all(|(k, m)| state.pos_matches(pos - 1 - k, m))
                            && rest.iter().enumerate().all(|(k, m)| state.pos_matches(pos + 1 + k, m))
                            && look.iter().enumerate().all(|(k, m)| state.pos_matches(pos + input_len + k, m));
                        if ok && !check_matched_window(state, pos, &back, &g, &rest, &look, rule.seq_lookup_records(), nested_out) {
                            return false;
                        }
                    }
                }
            }
            true
        }
        ChainedSequenceContext::Format2(f2) => {
            let Ok(cov) = f2.coverage() else { return false };
            let Ok(b_cd) = f2.backtrack_class_def() else { return false };
            let Ok(i_cd) = f2.input_class_def() else { return false };
            let Ok(l_cd) = f2.lookahead_class_def() else { return false };
            let sets = f2.chained_class_seq_rule_sets();
            for pos in 0..state.len() {
                let mut seen_classes = Vec::new();
                for &g in &state.pos_glyphs[pos] {
                    if cov.get(g).is_none() {
                        continue;
                    }
                    if flag_skips_bases_or_ligs(flag) {
                        return false;
                    }
                    let cls = i_cd.get(g);
                    if seen_classes.contains(&cls) {
                        continue;
                    }
                    seen_classes.push(cls);
                    let Some(rset) = sets.get(cls as usize) else { continue };
                    let Ok(rset) = rset else { return false };
                    let first_m = CoveredClassMatcher { coverage: &cov, class_def: &i_cd, class: cls };
                    for rule in rset.chained_class_seq_rules().iter() {
                        let Ok(rule) = rule else { return false };
                        let back: Vec<ClassMatcher<'_>> = rule
                            .backtrack_sequence()
                            .iter()
                            .map(|c| ClassMatcher { class_def: &b_cd, class: c.get() })
                            .collect();
                        let rest: Vec<ClassMatcher<'_>> = rule
                            .input_sequence()
                            .iter()
                            .map(|c| ClassMatcher { class_def: &i_cd, class: c.get() })
                            .collect();
                        let look: Vec<ClassMatcher<'_>> = rule
                            .lookahead_sequence()
                            .iter()
                            .map(|c| ClassMatcher { class_def: &l_cd, class: c.get() })
                            .collect();
                        let input_len = 1 + rest.len();
                        if pos < back.len() || pos + input_len + look.len() > state.len() {
                            continue;
                        }
                        let ok = back.iter().enumerate().all(|(k, m)| state.pos_matches(pos - 1 - k, m))
                            && rest.iter().enumerate().all(|(k, m)| state.pos_matches(pos + 1 + k, m))
                            && look.iter().enumerate().all(|(k, m)| state.pos_matches(pos + input_len + k, m));
                        if ok && !check_matched_window(state, pos, &back, &first_m, &rest, &look, rule.seq_lookup_records(), nested_out) {
                            return false;
                        }
                    }
                }
            }
            true
        }
        ChainedSequenceContext::Format3(f3) => {
            let back: Vec<CoverageTable<'_>> = match f3.backtrack_coverages().iter().collect::<Result<_, _>>() {
                Ok(v) => v,
                Err(_) => return false,
            };
            let input: Vec<CoverageTable<'_>> = match f3.input_coverages().iter().collect::<Result<_, _>>() {
                Ok(v) => v,
                Err(_) => return false,
            };
            let look: Vec<CoverageTable<'_>> = match f3.lookahead_coverages().iter().collect::<Result<_, _>>() {
                Ok(v) => v,
                Err(_) => return false,
            };
            let Some((first, rest)) = input.split_first() else { return true };
            let input_len = input.len();
            for pos in 0..state.len() {
                if !state.pos_matches(pos, first) {
                    continue;
                }
                if flag_skips_bases_or_ligs(flag) {
                    return false;
                }
                if pos < back.len() || pos + input_len + look.len() > state.len() {
                    continue;
                }
                let ok = back.iter().enumerate().all(|(k, m)| state.pos_matches(pos - 1 - k, m))
                    && rest.iter().enumerate().all(|(k, m)| state.pos_matches(pos + 1 + k, m))
                    && look.iter().enumerate().all(|(k, m)| state.pos_matches(pos + input_len + k, m));
                if ok && !check_matched_window(state, pos, &back, first, rest, &look, f3.seq_lookup_records(), nested_out) {
                    return false;
                }
            }
            true
        }
    }
}

