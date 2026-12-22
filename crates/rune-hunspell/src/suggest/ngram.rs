//! Bounded, `#![no_std]` n-gram suggestion fallback with 1-fold and cross-product/`CIRCUMFIX`
//! affix expansion.
//!
//! Runs at most once at the end of [`Dictionary::suggest_word`] when Stage-1 edits produced no
//! single-word suggestion, `MAXNGRAMSUGS > 0`, and the input fits within [`MAX_SUGGEST_CHARS`].
//! Ranking uses fixed-capacity sorted insertion rather than `core::slice::sort`.

mod score;

use alloc::string::String;
use alloc::vec::Vec;

use score::FlagSet;
use score::NeedleNgrams;
use score::NgramScorer;
use score::ascii_bits_to_mask64;
#[cfg(test)]
use score::ascii_char_mask;
use score::ascii_lower_bits;
use score::char_bit;
use score::fold_lowercase;
use score::insert_top;
use score::ngram_3;
use score::ngram_3_ascii_above;
use score::ngram_3_chars_ascii_hay;
use score::ngram_3_chars_bounded;
use score::ngram_len_upper_bound;

use super::MAX_SUGGEST_CHARS;
use super::MAX_SUGGESTIONS;
use super::SuggestCtx;
use crate::Dictionary;
use crate::aff::AffixRule;
use crate::check::CaseKind;
use crate::check::to_title_case;
use crate::error::MAX_WORD_BYTES;
use crate::flags::EMPTY_FLAG_SET;
use crate::flags::Flag;
use crate::flags::contains_flag;

/// Number of top-scoring base roots retained after Phase 2A.
const MAX_NGRAM_ROOTS: usize = 64;
/// Maximum expanded surface candidates scored in Phase 2B (independent of `SuggestCtx::probes`).
const MAX_NGRAM_CANDIDATES: usize = 2_048;
/// Maximum affix-pair iterations inspected during Phase 2B expansion.
const MAX_NGRAM_WORK: usize = MAX_NGRAM_CANDIDATES * 8;
/// Number of top-scoring expanded candidates retained before full dictionary validation.
const MAX_NGRAM_SCORED: usize = 64;
/// Maximum UTF-8 byte length of a string containing at most [`MAX_SUGGEST_CHARS`] scalars.
const MAX_NGRAM_BYTES: usize = MAX_SUGGEST_CHARS * 4;

struct RootEntry<'a> {
    score: i32,
    stem: &'a str,
    flags: &'a [Flag],
}

#[derive(Clone, Copy)]
struct ActiveAffix {
    rule: AffixRule,
    is_circumfix: bool,
    is_needaffix: bool,
}

impl Dictionary {
    /// Runs bounded Phase-2A root selection and Phase-2B affix expansion + scoring.
    pub(super) fn ngram_suggest(&self, conv: &str, kind: CaseKind, ctx: &mut SuggestCtx<'_>) {
        if conv.len() > MAX_NGRAM_BYTES {
            return;
        }
        let mut input_lc_vec = Vec::new();
        let mut input_ascii_buf = [0u8; MAX_SUGGEST_CHARS];
        let mut input_char_buf = ['\0'; MAX_SUGGEST_CHARS];
        let (input_lc, input_ascii, input_mask): (&[char], Option<&[u8]>, u64) =
            if conv.is_ascii() {
                let l1 = conv.len();
                if l1 == 0 || l1 > MAX_SUGGEST_CHARS {
                    return;
                }
                let mut mask = 0u64;
                for (idx, &b) in conv.as_bytes().iter().enumerate() {
                    let lb = b.to_ascii_lowercase();
                    let ch = char::from(lb);
                    input_ascii_buf[idx] = lb;
                    input_char_buf[idx] = ch;
                    mask |= char_bit(ch);
                }
                (&input_char_buf[..l1], Some(&input_ascii_buf[..l1]), mask)
            } else {
                input_lc_vec.reserve(MAX_SUGGEST_CHARS + 1);
                let mask = fold_lowercase(conv, &mut input_lc_vec);
                if input_lc_vec.is_empty() || input_lc_vec.len() > MAX_SUGGEST_CHARS {
                    return;
                }
                (&input_lc_vec, None, mask)
            };

        let needle_ngrams = NeedleNgrams::new(input_lc);
        let roots =
            self.select_ngram_roots(input_lc, input_ascii, input_mask, needle_ngrams.as_ref());
        if roots.is_empty() {
            return;
        }

        // Phase 2B: filter affix tables for the union of flags on the top roots, then expand
        // bare stems, 1-fold PFX/SFX, and cross-product PFX+SFX/`CIRCUMFIX` breadth-first.
        let (active_pfx, active_sfx) = self.collect_ngram_affixes(&roots);
        let mut scorer = NgramScorer::new(input_lc, input_ascii, needle_ngrams.as_ref());
        self.expand_ngram_roots(&roots, &active_pfx, &active_sfx, &mut scorer);
        if scorer.scored.is_empty() {
            return;
        }

        let self_ng = ngram_3(input_lc, needle_ngrams.as_ref(), input_lc, input_mask, true);
        let self_edge = input_lc.len().min(2) as i32;
        let self_score = 2 * self_ng + 2 * (input_lc.len() as i32) + self_edge + self_edge;
        let min_score = (self_score * (10 - i32::from(self.aff.max_diff.min(10)))) / 10;

        let limit = self.aff.max_ngram_sugs.min(MAX_SUGGESTIONS - ctx.out.len());
        let mut emitted = 0usize;
        for entry in &scorer.scored {
            if emitted >= limit {
                break;
            }
            if entry.score < min_score {
                if emitted == 0 && !self.aff.only_max_diff {
                    if self.emit_ngram_adapted(&entry.word, kind, ctx) {
                        break;
                    }
                    continue;
                }
                break;
            }
            if self.emit_ngram_adapted(&entry.word, kind, ctx) {
                emitted += 1;
            }
        }
    }

    /// Selects up to [`MAX_NGRAM_ROOTS`] highest-scoring eligible stems in deterministic first-seen
    /// tie order (runtime additions before base `.dic` entries), pruning stems whose upper bound
    /// cannot beat the current top-64 floor.
    fn select_ngram_roots(
        &self,
        input_lc: &[char],
        input_ascii: Option<&[u8]>,
        input_mask: u64,
        needle_ngrams: Option<&NeedleNgrams>,
    ) -> Vec<RootEntry<'_>> {
        let l1 = input_lc.len();
        let min_shared = if l1 >= 3 { 2u32 } else { 1u32 };
        let mut roots: Vec<RootEntry<'_>> = Vec::with_capacity(MAX_NGRAM_ROOTS);
        let mut stem_lc: Vec<char> = Vec::new();
        let mut floor = 0i32;
        self.words.for_each_entry(|stem, flags| {
            if stem.is_empty()
                || stem.len() > MAX_NGRAM_BYTES
                || self.aff.is_forbidden(flags)
                || self.aff.is_nosuggest(flags)
                || self.aff.is_onlyincompound(flags)
            {
                return false;
            }
            let score = if stem.is_ascii() {
                let l2 = stem.len();
                if l2 > MAX_SUGGEST_CHARS || ngram_len_upper_bound(l1, l2, false) <= floor {
                    return false;
                }
                let hay_bits = ascii_lower_bits(stem.as_bytes());
                if (input_mask & ascii_bits_to_mask64(hay_bits)).count_ones() < min_shared {
                    return false;
                }
                let found = match input_ascii {
                    Some(needle_ascii) => ngram_3_ascii_above(
                        needle_ascii, needle_ngrams, stem.as_bytes(), hay_bits, false, Some(floor),
                        None,
                    ),
                    None => ngram_3_chars_ascii_hay(
                        input_lc, needle_ngrams, stem.as_bytes(), hay_bits, false, Some(floor),
                        &mut stem_lc, false,
                    ),
                };
                let Some(s) = found else { return false };
                s
            } else {
                let stem_mask = fold_lowercase(stem, &mut stem_lc);
                if stem_lc.is_empty()
                    || stem_lc.len() > MAX_SUGGEST_CHARS
                    || (input_mask & stem_mask).count_ones() < min_shared
                {
                    return false;
                }
                let Some(s) = ngram_3_chars_bounded(
                    input_lc, needle_ngrams, &stem_lc, stem_mask, false, Some(floor),
                ) else {
                    return false;
                };
                s
            };
            insert_top(
                &mut roots,
                MAX_NGRAM_ROOTS,
                RootEntry { score, stem, flags },
                |a, b| a.score > b.score,
            );
            if roots.len() == MAX_NGRAM_ROOTS {
                floor = roots[MAX_NGRAM_ROOTS - 1].score;
            }
            false
        });
        roots
    }

    #[inline]
    fn to_active_affix(&self, rule: AffixRule, cont: &[Flag]) -> Option<ActiveAffix> {
        if self.aff.is_forbidden(cont)
            || self.aff.is_nosuggest(cont)
            || self.aff.is_onlyincompound(cont)
        {
            return None;
        }
        Some(ActiveAffix {
            rule,
            is_circumfix: self.aff.is_circumfix(cont),
            is_needaffix: self.aff.is_needaffix(cont),
        })
    }

    fn collect_ngram_affixes(
        &self,
        roots: &[RootEntry<'_>],
    ) -> (Vec<ActiveAffix>, Vec<ActiveAffix>) {
        let mut flag_union = FlagSet::new();
        for root in roots {
            for &flag in root.flags {
                flag_union.insert(flag);
            }
        }
        let mut active_pfx = Vec::new();
        let mut active_sfx = Vec::new();
        if flag_union.is_empty() {
            return (active_pfx, active_sfx);
        }

        let pool = self.words.flags();
        let mut pfx_flags = flag_union.clone();
        for &rule in self.aff.suffixes.all_rules() {
            if !flag_union.contains(rule.flag) {
                continue;
            }
            let cont = pool.get(rule.cont_flags);
            let Some(active) = self.to_active_affix(rule, cont) else { continue };
            active_sfx.push(active);
            if rule.cross && rule.cont_flags != EMPTY_FLAG_SET {
                for &cf in cont {
                    pfx_flags.insert(cf);
                }
            }
        }

        let mut extra_sfx_flags = FlagSet::new();
        for &rule in self.aff.prefixes.all_rules() {
            if !pfx_flags.contains(rule.flag) {
                continue;
            }
            let cont = pool.get(rule.cont_flags);
            let Some(active) = self.to_active_affix(rule, cont) else { continue };
            active_pfx.push(active);
            if rule.cross && rule.cont_flags != EMPTY_FLAG_SET && flag_union.contains(rule.flag) {
                for &cf in cont {
                    if !flag_union.contains(cf) {
                        extra_sfx_flags.insert(cf);
                    }
                }
            }
        }

        if !extra_sfx_flags.is_empty() {
            for &rule in self.aff.suffixes.all_rules() {
                if !extra_sfx_flags.contains(rule.flag) {
                    continue;
                }
                if let Some(active) = self.to_active_affix(rule, pool.get(rule.cont_flags)) {
                    active_sfx.push(active);
                }
            }
        }

        (active_pfx, active_sfx)
    }

    fn expand_ngram_roots(
        &self,
        roots: &[RootEntry<'_>],
        active_pfx: &[ActiveAffix],
        active_sfx: &[ActiveAffix],
        scorer: &mut NgramScorer<'_>,
    ) {
        for root in roots {
            if scorer.is_full() {
                return;
            }
            if !self.aff.is_needaffix(root.flags) {
                scorer.consider(root.stem);
            }
        }
        if active_pfx.is_empty() && active_sfx.is_empty() {
            return;
        }

        let pool = self.words.flags();
        let mut buf = String::with_capacity(64);
        let mut mid = String::with_capacity(64);
        let mut work = MAX_NGRAM_WORK;

        // 1-fold PFX and SFX across all top roots before any cross-product expansion.
        for root in roots {
            if scorer.is_full() || work == 0 {
                return;
            }
            if root.flags.is_empty() {
                continue;
            }
            for &pfx in active_pfx {
                if scorer.is_full() || work == 0 {
                    return;
                }
                work -= 1;
                if contains_flag(root.flags, pfx.rule.flag)
                    && !pfx.is_circumfix
                    && !pfx.is_needaffix
                    && self.apply_prefix(root.stem, pfx.rule, &mut buf)
                {
                    scorer.consider(&buf);
                }
            }
            for &sfx in active_sfx {
                if scorer.is_full() || work == 0 {
                    return;
                }
                work -= 1;
                if contains_flag(root.flags, sfx.rule.flag)
                    && !sfx.is_circumfix
                    && !sfx.is_needaffix
                    && self.apply_suffix(root.stem, sfx.rule, &mut buf)
                {
                    scorer.consider(&buf);
                }
            }
        }

        if active_pfx.is_empty() || active_sfx.is_empty() {
            return;
        }

        // Cross-product PFX+SFX (including paired `CIRCUMFIX` and continuation-linked pairs).
        for root in roots {
            if scorer.is_full() || work == 0 {
                return;
            }
            if root.flags.is_empty() {
                continue;
            }
            for &pfx in active_pfx {
                if scorer.is_full() || work == 0 {
                    return;
                }
                work -= 1;
                if !pfx.rule.cross {
                    continue;
                }
                let has_p = contains_flag(root.flags, pfx.rule.flag);
                let p_cont = if has_p && pfx.rule.cont_flags != EMPTY_FLAG_SET {
                    pool.get(pfx.rule.cont_flags)
                } else {
                    &[]
                };
                for &sfx in active_sfx {
                    if scorer.is_full() || work == 0 {
                        return;
                    }
                    work -= 1;
                    if !sfx.rule.cross || sfx.is_circumfix != pfx.is_circumfix {
                        continue;
                    }
                    let has_s = contains_flag(root.flags, sfx.rule.flag);
                    if (!has_p && !has_s) || (pfx.is_needaffix && sfx.is_needaffix) {
                        continue;
                    }
                    let p_outer = !pfx.is_needaffix
                        && has_s
                        && (has_p
                            || (sfx.rule.cont_flags != EMPTY_FLAG_SET
                                && contains_flag(pool.get(sfx.rule.cont_flags), pfx.rule.flag)));
                    let s_outer = !sfx.is_needaffix
                        && has_p
                        && (has_s || contains_flag(p_cont, sfx.rule.flag));
                    if p_outer
                        && self.apply_suffix(root.stem, sfx.rule, &mut mid)
                        && self.apply_prefix(&mid, pfx.rule, &mut buf)
                    {
                        scorer.consider(&buf);
                    } else if s_outer
                        && self.apply_prefix(root.stem, pfx.rule, &mut mid)
                        && self.apply_suffix(&mid, sfx.rule, &mut buf)
                    {
                        scorer.consider(&buf);
                    }
                }
            }
        }
    }

    fn apply_prefix(&self, stem: &str, rule: AffixRule, out: &mut String) -> bool {
        let strip = self.aff.rule_strip(rule);
        let add = self.aff.rule_add(rule);
        let Some(rest) = stem.strip_prefix(strip) else { return false };
        if (rest.is_empty() && !strip.is_empty() && !self.aff.fullstrip)
            || !self.aff.conditions.matches_prefix(rule.cond, stem)
            || add.len().saturating_add(rest.len()) > MAX_WORD_BYTES
        {
            return false;
        }
        out.clear();
        out.push_str(add);
        out.push_str(rest);
        true
    }

    fn apply_suffix(&self, stem: &str, rule: AffixRule, out: &mut String) -> bool {
        let strip = self.aff.rule_strip(rule);
        let add = self.aff.rule_add(rule);
        let Some(rest) = stem.strip_suffix(strip) else { return false };
        if (rest.is_empty() && !strip.is_empty() && !self.aff.fullstrip)
            || !self.aff.conditions.matches_suffix_parts(rule.cond, stem, "")
            || rest.len().saturating_add(add.len()) > MAX_WORD_BYTES
        {
            return false;
        }
        out.clear();
        out.push_str(rest);
        out.push_str(add);
        true
    }

    fn emit_ngram_adapted(&self, word: &str, kind: CaseKind, ctx: &mut SuggestCtx<'_>) -> bool {
        match kind {
            CaseKind::InitCap => {
                let titled = to_title_case(word);
                if self.is_valid_suggestion(&titled) {
                    return self.emit_suggestion(&titled, ctx);
                }
                titled != word
                    && self.is_valid_suggestion(word)
                    && self.emit_suggestion(word, ctx)
            }
            CaseKind::AllCap => {
                let upper = word.to_uppercase();
                if self.is_valid_suggestion(&upper) {
                    return self.emit_suggestion(&upper, ctx);
                }
                let titled = to_title_case(word);
                if titled != upper && self.is_valid_suggestion(&titled) {
                    return self.emit_suggestion(&titled, ctx);
                }
                word != upper
                    && word != titled
                    && self.is_valid_suggestion(word)
                    && self.emit_suggestion(word, ctx)
            }
            CaseKind::Lower | CaseKind::Mixed => {
                self.is_valid_suggestion(word) && self.emit_suggestion(word, ctx)
            }
        }
    }
}

#[cfg(test)]
#[path = "ngram_tests.rs"]
mod ngram_tests;

#[cfg(test)]
#[path = "ngram_fast_tests.rs"]
mod ngram_fast_tests;
