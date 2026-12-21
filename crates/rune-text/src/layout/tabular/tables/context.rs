//! Contextual and chained contextual OpenType rule verification (`SequenceContext` / `ChainedSequenceContext`).

use rune_core::SmallVec;
use rune_font::audit::{
    ChainedSequenceContext, ClassDef, GlyphArray, LookupFlag, SeqLookupArray, SequenceContext,
    U16Array,
};

use super::flag_skips_bases_or_ligs;
use super::run::{ClassMatcher, CoveredClassMatcher, GlyphMatcher, RunState};

/// Matches `INLINE_POS_GLYPHS_CAP` in `run.rs` (1 fixed glyph or 10 digits plus headroom).
const INLINE_SEEN_CLASSES_CAP: usize = 12;

/// Zero-copy sequence of glyph matchers evaluated position-by-position without heap allocation.
trait MatcherSeq {
    fn len(&self) -> usize;
    fn all_pos_match(&self, state: &RunState, pos_at: impl Fn(usize) -> usize) -> bool;
    fn all_digit_symmetric(&self, state: &RunState, pos_at: impl Fn(usize) -> usize) -> bool;
}

impl MatcherSeq for () {
    fn len(&self) -> usize {
        0
    }
    fn all_pos_match(&self, _: &RunState, _: impl Fn(usize) -> usize) -> bool {
        true
    }
    fn all_digit_symmetric(&self, _: &RunState, _: impl Fn(usize) -> usize) -> bool {
        true
    }
}

impl<M: GlyphMatcher> MatcherSeq for &[M] {
    fn len(&self) -> usize {
        <[M]>::len(self)
    }
    fn all_pos_match(&self, state: &RunState, pos_at: impl Fn(usize) -> usize) -> bool {
        self.iter().enumerate().all(|(k, m)| state.pos_matches(pos_at(k), m))
    }
    fn all_digit_symmetric(&self, state: &RunState, pos_at: impl Fn(usize) -> usize) -> bool {
        self.iter().enumerate().all(|(k, m)| state.digit_symmetric_match(pos_at(k), m))
    }
}

impl MatcherSeq for GlyphArray<'_> {
    fn len(&self) -> usize {
        GlyphArray::len(self)
    }
    fn all_pos_match(&self, state: &RunState, pos_at: impl Fn(usize) -> usize) -> bool {
        self.iter().enumerate().all(|(k, g)| state.pos_matches(pos_at(k), &g))
    }
    fn all_digit_symmetric(&self, state: &RunState, pos_at: impl Fn(usize) -> usize) -> bool {
        self.iter().enumerate().all(|(k, g)| state.digit_symmetric_match(pos_at(k), &g))
    }
}

impl MatcherSeq for (U16Array<'_>, &ClassDef<'_>) {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn all_pos_match(&self, state: &RunState, pos_at: impl Fn(usize) -> usize) -> bool {
        self.0.iter().enumerate().all(|(k, class)| {
            state.pos_matches(pos_at(k), &ClassMatcher { class_def: self.1, class })
        })
    }
    fn all_digit_symmetric(&self, state: &RunState, pos_at: impl Fn(usize) -> usize) -> bool {
        self.0.iter().enumerate().all(|(k, class)| {
            state.digit_symmetric_match(pos_at(k), &ClassMatcher { class_def: self.1, class })
        })
    }
}

/// Zero-copy view of one contextual rule's backtrack, trailing input, lookahead, and lookups.
struct ContextRule<'a, B, I, L> {
    backtrack: B,
    rest_input: I,
    lookahead: L,
    records: SeqLookupArray<'a>,
}

/// Checks one matched contextual window: if the window overlaps any digit slot, every digit slot
/// in the window must match all 10 digits symmetrically and no nested lookup may target a digit
/// slot. Records every nested lookup targeting a non-digit position into `nested_out`.
fn check_matched_window<B: MatcherSeq, I: MatcherSeq, L: MatcherSeq>(
    state: &RunState,
    pos: usize,
    first_input: &impl GlyphMatcher,
    rule: &ContextRule<'_, B, I, L>,
    nested_out: &mut Vec<(usize, u16)>,
) -> bool {
    let input_len = 1 + rule.rest_input.len();
    let win_start = pos - rule.backtrack.len();
    let win_end = pos + input_len + rule.lookahead.len();
    let overlaps_digit = state.has_digit_in(win_start..win_end);

    if overlaps_digit {
        // OpenType stores `backtrack` in reverse order: index `k` sits at `pos - 1 - k`.
        let b_sym = rule.backtrack.all_digit_symmetric(state, |k| pos - 1 - k);
        let i0_sym = state.digit_symmetric_match(pos, first_input);
        let ir_sym = rule.rest_input.all_digit_symmetric(state, |k| pos + 1 + k);
        let l_sym = rule.lookahead.all_digit_symmetric(state, |k| pos + input_len + k);
        if !(b_sym && i0_sym && ir_sym && l_sym) {
            return false;
        }
    }
    for rec in rule.records.iter() {
        let target = pos + rec.sequence_index() as usize;
        if target >= state.len() || state.digit_slot[target].is_some() {
            return false;
        }
        nested_out.push((target, rec.lookup_list_index()));
    }
    true
}

/// Bounds-checks and matches one contextual rule anchored at `pos` (where `first_input` already
/// matches at least one reachable glyph at `pos`).
fn check_context_rule<B: MatcherSeq, I: MatcherSeq, L: MatcherSeq>(
    state: &RunState,
    pos: usize,
    first_input: &impl GlyphMatcher,
    rule: &ContextRule<'_, B, I, L>,
    nested_out: &mut Vec<(usize, u16)>,
) -> bool {
    let Some(win_end) = pos
        .checked_add(1)
        .and_then(|n| n.checked_add(rule.rest_input.len()))
        .and_then(|n| n.checked_add(rule.lookahead.len()))
    else {
        return true;
    };
    if pos < rule.backtrack.len() || win_end > state.len() {
        return true;
    }
    let input_len = 1 + rule.rest_input.len();
    // OpenType stores `backtrack` in reverse order: index `k` sits at `pos - 1 - k`.
    let matched = rule.backtrack.all_pos_match(state, |k| pos - 1 - k)
        && rule.rest_input.all_pos_match(state, |k| pos + 1 + k)
        && rule.lookahead.all_pos_match(state, |k| pos + input_len + k);
    if !matched {
        return true;
    }
    check_matched_window(state, pos, first_input, rule, nested_out)
}

#[inline]
fn seq_rule<I>(rest_input: I, records: SeqLookupArray<'_>) -> ContextRule<'_, (), I, ()> {
    ContextRule { backtrack: (), rest_input, lookahead: (), records }
}

pub(super) fn check_sequence_context(
    ctx: &SequenceContext<'_>,
    flag: LookupFlag,
    state: &RunState,
    nested_out: &mut Vec<(usize, u16)>,
) -> bool {
    match ctx {
        SequenceContext::Format1(f1) => {
            let cov = f1.coverage();
            let sets = f1.seq_rule_sets();
            for pos in 0..state.len() {
                for &g in &state.pos_glyphs[pos] {
                    let Some(ci) = cov.get(g) else { continue };
                    if flag_skips_bases_or_ligs(flag) {
                        return false;
                    }
                    let Ok(rset) = sets.get(ci as usize) else { return false };
                    let Some(rset) = rset else { continue };
                    for rule in rset.seq_rules().iter() {
                        let Ok(rule) = rule else { return false };
                        let ctx_rule = seq_rule(rule.input_sequence(), rule.seq_lookup_records());
                        if !check_context_rule(state, pos, &g, &ctx_rule, nested_out) {
                            return false;
                        }
                    }
                }
            }
            true
        }
        SequenceContext::Format2(f2) => {
            let cov = f2.coverage();
            let cd = f2.class_def();
            let sets = f2.class_seq_rule_sets();
            let mut seen_classes = SmallVec::<u16, INLINE_SEEN_CLASSES_CAP>::new();
            for pos in 0..state.len() {
                seen_classes.clear();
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
                    let Ok(rset) = sets.get(cls as usize) else { return false };
                    let Some(rset) = rset else { continue };
                    let first_m =
                        CoveredClassMatcher { coverage: &cov, class_def: &cd, class: cls };
                    for rule in rset.class_seq_rules().iter() {
                        let Ok(rule) = rule else { return false };
                        let ctx_rule =
                            seq_rule((rule.input_sequence(), &cd), rule.seq_lookup_records());
                        if !check_context_rule(state, pos, &first_m, &ctx_rule, nested_out) {
                            return false;
                        }
                    }
                }
            }
            true
        }
        SequenceContext::Format3(f3) => {
            let Ok(covs) = f3.coverages().iter().collect::<Result<Vec<_>, _>>() else {
                return false;
            };
            let Some((first, rest)) = covs.split_first() else { return true };
            let ctx_rule = seq_rule(rest, f3.seq_lookup_records());
            for pos in 0..state.len() {
                if !state.pos_matches(pos, first) {
                    continue;
                }
                if flag_skips_bases_or_ligs(flag) {
                    return false;
                }
                if !check_context_rule(state, pos, first, &ctx_rule, nested_out) {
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
            let cov = f1.coverage();
            let sets = f1.chained_seq_rule_sets();
            for pos in 0..state.len() {
                for &g in &state.pos_glyphs[pos] {
                    let Some(ci) = cov.get(g) else { continue };
                    if flag_skips_bases_or_ligs(flag) {
                        return false;
                    }
                    let Ok(rset) = sets.get(ci as usize) else { return false };
                    let Some(rset) = rset else { continue };
                    for rule in rset.chained_seq_rules().iter() {
                        let Ok(rule) = rule else { return false };
                        let ctx_rule = ContextRule {
                            backtrack: rule.backtrack_sequence(),
                            rest_input: rule.input_sequence(),
                            lookahead: rule.lookahead_sequence(),
                            records: rule.seq_lookup_records(),
                        };
                        if !check_context_rule(state, pos, &g, &ctx_rule, nested_out) {
                            return false;
                        }
                    }
                }
            }
            true
        }
        ChainedSequenceContext::Format2(f2) => {
            let cov = f2.coverage();
            let b_cd = f2.backtrack_class_def();
            let i_cd = f2.input_class_def();
            let l_cd = f2.lookahead_class_def();
            let sets = f2.chained_class_seq_rule_sets();
            let mut seen_classes = SmallVec::<u16, INLINE_SEEN_CLASSES_CAP>::new();
            for pos in 0..state.len() {
                seen_classes.clear();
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
                    let Ok(rset) = sets.get(cls as usize) else { return false };
                    let Some(rset) = rset else { continue };
                    let first_m =
                        CoveredClassMatcher { coverage: &cov, class_def: &i_cd, class: cls };
                    for rule in rset.chained_class_seq_rules().iter() {
                        let Ok(rule) = rule else { return false };
                        let ctx_rule = ContextRule {
                            backtrack: (rule.backtrack_sequence(), &b_cd),
                            rest_input: (rule.input_sequence(), &i_cd),
                            lookahead: (rule.lookahead_sequence(), &l_cd),
                            records: rule.seq_lookup_records(),
                        };
                        if !check_context_rule(state, pos, &first_m, &ctx_rule, nested_out) {
                            return false;
                        }
                    }
                }
            }
            true
        }
        ChainedSequenceContext::Format3(f3) => {
            let Ok(back) = f3.backtrack_coverages().iter().collect::<Result<Vec<_>, _>>() else {
                return false;
            };
            let Ok(input) = f3.input_coverages().iter().collect::<Result<Vec<_>, _>>() else {
                return false;
            };
            let Ok(look) = f3.lookahead_coverages().iter().collect::<Result<Vec<_>, _>>() else {
                return false;
            };
            let Some((first, rest)) = input.split_first() else { return true };
            let ctx_rule = ContextRule {
                backtrack: back.as_slice(),
                rest_input: rest,
                lookahead: look.as_slice(),
                records: f3.seq_lookup_records(),
            };
            for pos in 0..state.len() {
                if !state.pos_matches(pos, first) {
                    continue;
                }
                if flag_skips_bases_or_ligs(flag) {
                    return false;
                }
                if !check_context_rule(state, pos, first, &ctx_rule, nested_out) {
                    return false;
                }
            }
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use rune_font::{FontRef, GlyphId, tags};

    use super::*;

    const MONO: &[u8] = include_bytes!("../../../../../rune/assets/IBMPlexMono-Regular.ttf");

    fn be(words: &[u16]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_be_bytes()).collect()
    }

    struct PanicSeq(usize);

    impl MatcherSeq for PanicSeq {
        fn len(&self) -> usize { self.0 }
        fn all_pos_match(&self, _: &RunState, _: impl Fn(usize) -> usize) -> bool {
            panic!("bounds check must reject before matching")
        }
        fn all_digit_symmetric(&self, _: &RunState, _: impl Fn(usize) -> usize) -> bool {
            panic!("bounds check must reject before symmetry check")
        }
    }

    #[test]
    fn bounds_check_first_and_format3_validation() {
        let font = FontRef::from_index(MONO, 0).unwrap();
        let state = RunState::new(&font, b"abc", &[], &[]).unwrap();
        let empty = RunState::new(&font, b"", &[], &[]).unwrap();
        let SequenceContext::Format3(f3) =
            SequenceContext::parse(&[0, 3, 0, 0, 0, 0], tags::GSUB).unwrap()
        else {
            panic!("expected Format3");
        };
        let (records, first, mut out) = (f3.seq_lookup_records(), state.pos_glyphs[1][0], vec![]);
        for (b, r, l) in [(2, 0, 0), (0, 2, 0), (0, 0, 2), (0, usize::MAX, 0), (0, 0, usize::MAX)]
        {
            let rule = ContextRule {
                backtrack: PanicSeq(b), rest_input: PanicSeq(r), lookahead: PanicSeq(l), records,
            };
            assert!(check_context_rule(&state, 1, &first, &rule, &mut out));
        }
        let bad_seq = SequenceContext::parse(&[0, 3, 0, 1, 0, 0, 0, 0], tags::GSUB).unwrap();
        let bad_ch_raw = [0, 3, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0];
        let bad_ch = ChainedSequenceContext::parse(&bad_ch_raw, tags::GSUB).unwrap();
        assert!(!check_sequence_context(&bad_seq, LookupFlag(0), &empty, &mut out));
        assert!(!check_chained_context(&bad_ch, LookupFlag(0), &empty, &mut out));
        assert!(out.is_empty());
    }

    #[test]
    fn chained_reverse_backtrack_and_format2_class_spill() {
        let font = FontRef::from_index(MONO, 0).unwrap();
        let mut state = RunState::new(&font, b"abcd", &[], &[]).unwrap();
        let [ga, gb, gc, gd] = [0, 1, 2, 3].map(|i| state.pos_glyphs[i][0].0);
        let chain_f1 = |b0, b1| be(&[1, 8, 1, 14, 1, 1, gc, 1, 4, 2, b0, b1, 1, 0, 1, 0, 7]);
        let (rev_raw, fwd_raw, mut out) = (chain_f1(gb, ga), chain_f1(ga, gb), vec![]);
        let rev = ChainedSequenceContext::parse(&rev_raw, tags::GSUB).unwrap();
        assert!(check_chained_context(&rev, LookupFlag(0), &state, &mut out));
        assert_eq!(out, [(2, 7)]);
        out.clear();
        let fwd = ChainedSequenceContext::parse(&fwd_raw, tags::GSUB).unwrap();
        assert!(check_chained_context(&fwd, LookupFlag(0), &state, &mut out));
        assert!(out.is_empty());
        // Class 1 at pos 0 clears before pos 1; pos 1 pushes 14 distinct classes plus a duplicate.
        state.add_glyph_at(0, GlyphId(10_000));
        (0..15u16).for_each(|i| state.add_glyph_at(1, GlyphId(10_000 + i)));
        let f2_raw = be(&[
            2, 16, 26, 34, 70, 2, 0, 78, 2, 1, 10_000, 10_014, 0, 1, ga, 1, 1, 1, 10_000, 15, 1, 2,
            3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 1, 1, gd, 1, 1, 1, 4, 1, 1, 2, 0, 1, 1, 1, 0,
            9,
        ]);
        let f2 = ChainedSequenceContext::parse(&f2_raw, tags::GSUB).unwrap();
        assert!(check_chained_context(&f2, LookupFlag(0), &state, &mut out));
        assert_eq!(out, [(1, 9)]);
    }
}
