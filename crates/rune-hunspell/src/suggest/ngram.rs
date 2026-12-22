//! Bounded, `#![no_std]` n-gram suggestion fallback with 1-fold and cross-product/`CIRCUMFIX`
//! affix expansion.
//!
//! Runs at most once at the end of [`Dictionary::suggest_word`] when Stage-1 edits produced no
//! single-word suggestion, `MAXNGRAMSUGS > 0`, and the input fits within [`MAX_SUGGEST_CHARS`].
//! Ranking uses fixed-capacity sorted insertion rather than `core::slice::sort`.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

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

struct ScoredCand {
    score: i32,
    word: String,
}

struct NgramScorer<'a> {
    input_lc: &'a [char],
    needle_ngrams: Option<&'a NeedleNgrams>,
    cand_lc: Vec<char>,
    lcs_prev: Vec<u16>,
    lcs_curr: Vec<u16>,
    scored: Vec<ScoredCand>,
    candidates: usize,
}

impl<'a> NgramScorer<'a> {
    fn new(input_lc: &'a [char], needle_ngrams: Option<&'a NeedleNgrams>) -> Self {
        let row_len = input_lc.len() + 1;
        Self {
            input_lc,
            needle_ngrams,
            cand_lc: Vec::with_capacity(MAX_SUGGEST_CHARS + 1),
            lcs_prev: vec![0u16; row_len],
            lcs_curr: vec![0u16; row_len],
            scored: Vec::with_capacity(MAX_NGRAM_SCORED),
            candidates: 0,
        }
    }

    #[inline]
    fn is_full(&self) -> bool {
        self.candidates >= MAX_NGRAM_CANDIDATES
    }

    fn consider(&mut self, word: &str) {
        if self.is_full() || word.is_empty() || word.len() > MAX_NGRAM_BYTES {
            return;
        }
        self.candidates += 1;
        let cand_mask = fold_lowercase(word, &mut self.cand_lc);
        if self.cand_lc.is_empty() || self.cand_lc.len() > MAX_SUGGEST_CHARS {
            return;
        }
        let ng = ngram_3(self.input_lc, self.needle_ngrams, &self.cand_lc, cand_mask, true);
        if ng < 2 {
            return;
        }
        let lcs = lcs_len(&self.cand_lc, self.input_lc, &mut self.lcs_prev, &mut self.lcs_curr)
            as i32;
        let len_diff = self.input_lc.len().abs_diff(self.cand_lc.len()) as i32;
        let lcp = common_prefix_len(self.input_lc, &self.cand_lc).min(2) as i32;
        let rcp = common_suffix_len(self.input_lc, &self.cand_lc).min(2) as i32;
        let score = 2 * ng + 2 * lcs - len_diff + lcp + rcp;
        if self.scored.len() >= MAX_NGRAM_SCORED
            && score <= self.scored[MAX_NGRAM_SCORED - 1].score
        {
            return;
        }
        if self.scored.iter().any(|entry| entry.word.as_str() == word) {
            return;
        }
        insert_top(
            &mut self.scored,
            MAX_NGRAM_SCORED,
            ScoredCand {
                score,
                word: String::from(word),
            },
            |a, b| a.score > b.score,
        );
    }
}

impl Dictionary {
    /// Runs bounded Phase-2A root selection and Phase-2B affix expansion + scoring.
    pub(super) fn ngram_suggest(&self, conv: &str, kind: CaseKind, ctx: &mut SuggestCtx<'_>) {
        if conv.len() > MAX_NGRAM_BYTES {
            return;
        }
        let mut input_lc = Vec::with_capacity(MAX_SUGGEST_CHARS + 1);
        let input_mask = fold_lowercase(conv, &mut input_lc);
        if input_lc.is_empty() || input_lc.len() > MAX_SUGGEST_CHARS {
            return;
        }

        let needle_ngrams = NeedleNgrams::new(&input_lc);

        // Phase 2A: scan runtime-added and base stems with one reusable lowercase buffer.
        // Runtime-added non-forbidden entries are visited first, so a base `FORBIDDENWORD` stem
        // overridden by `Dictionary::add` is still eligible while forbidden entries are skipped.
        let min_shared = if input_lc.len() >= 3 { 2u32 } else { 1u32 };
        let mut roots: Vec<RootEntry<'_>> = Vec::with_capacity(MAX_NGRAM_ROOTS);
        let mut stem_lc = Vec::with_capacity(MAX_SUGGEST_CHARS + 1);
        self.words.for_each_entry(|stem, flags| {
            if stem.is_empty()
                || stem.len() > MAX_NGRAM_BYTES
                || self.aff.is_forbidden(flags)
                || self.aff.is_nosuggest(flags)
                || self.aff.is_onlyincompound(flags)
            {
                return false;
            }
            let stem_mask = if stem.is_ascii() {
                if stem.len() > MAX_SUGGEST_CHARS {
                    return false;
                }
                let mask = ascii_char_mask(stem.as_bytes());
                if (input_mask & mask).count_ones() < min_shared {
                    return false;
                }
                stem_lc.clear();
                stem_lc.extend(stem.bytes().map(|b| char::from(b.to_ascii_lowercase())));
                mask
            } else {
                let mask = fold_lowercase(stem, &mut stem_lc);
                if stem_lc.is_empty()
                    || stem_lc.len() > MAX_SUGGEST_CHARS
                    || (input_mask & mask).count_ones() < min_shared
                {
                    return false;
                }
                mask
            };
            let score = ngram_3(&input_lc, needle_ngrams.as_ref(), &stem_lc, stem_mask, false);
            if score > 0 {
                insert_top(
                    &mut roots,
                    MAX_NGRAM_ROOTS,
                    RootEntry { score, stem, flags },
                    |a, b| a.score > b.score,
                );
            }
            false
        });
        if roots.is_empty() {
            return;
        }

        // Phase 2B: filter affix tables for the union of flags on the top roots, then expand
        // bare stems, 1-fold PFX/SFX, and cross-product PFX+SFX/`CIRCUMFIX` breadth-first.
        let (active_pfx, active_sfx) = self.collect_ngram_affixes(&roots);
        let mut scorer = NgramScorer::new(&input_lc, needle_ngrams.as_ref());
        self.expand_ngram_roots(&roots, &active_pfx, &active_sfx, &mut scorer);
        if scorer.scored.is_empty() {
            return;
        }

        let self_ng = ngram_3(&input_lc, needle_ngrams.as_ref(), &input_lc, input_mask, true);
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

    fn collect_ngram_affixes(&self, roots: &[RootEntry<'_>]) -> (Vec<AffixRule>, Vec<AffixRule>) {
        let mut flag_union: Vec<Flag> = Vec::new();
        for root in roots {
            for &flag in root.flags {
                insert_sorted_flag(&mut flag_union, flag);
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
            if !contains_flag(&flag_union, rule.flag) {
                continue;
            }
            let cont = pool.get(rule.cont_flags);
            if self.aff.is_forbidden(cont)
                || self.aff.is_nosuggest(cont)
                || self.aff.is_onlyincompound(cont)
            {
                continue;
            }
            active_sfx.push(rule);
            if rule.cross && rule.cont_flags != EMPTY_FLAG_SET {
                for &cf in cont {
                    insert_sorted_flag(&mut pfx_flags, cf);
                }
            }
        }

        let mut extra_sfx_flags: Vec<Flag> = Vec::new();
        for &rule in self.aff.prefixes.all_rules() {
            if !contains_flag(&pfx_flags, rule.flag) {
                continue;
            }
            let cont = pool.get(rule.cont_flags);
            if self.aff.is_forbidden(cont)
                || self.aff.is_nosuggest(cont)
                || self.aff.is_onlyincompound(cont)
            {
                continue;
            }
            active_pfx.push(rule);
            if rule.cross
                && rule.cont_flags != EMPTY_FLAG_SET
                && contains_flag(&flag_union, rule.flag)
            {
                for &cf in cont {
                    if !contains_flag(&flag_union, cf) {
                        insert_sorted_flag(&mut extra_sfx_flags, cf);
                    }
                }
            }
        }

        if !extra_sfx_flags.is_empty() {
            for &rule in self.aff.suffixes.all_rules() {
                if !contains_flag(&extra_sfx_flags, rule.flag) {
                    continue;
                }
                let cont = pool.get(rule.cont_flags);
                if self.aff.is_forbidden(cont)
                    || self.aff.is_nosuggest(cont)
                    || self.aff.is_onlyincompound(cont)
                {
                    continue;
                }
                active_sfx.push(rule);
            }
        }

        (active_pfx, active_sfx)
    }

    fn expand_ngram_roots(
        &self,
        roots: &[RootEntry<'_>],
        active_pfx: &[AffixRule],
        active_sfx: &[AffixRule],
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
                if !contains_flag(root.flags, pfx.flag) {
                    continue;
                }
                let cont = pool.get(pfx.cont_flags);
                if !self.aff.is_circumfix(cont)
                    && !self.aff.is_needaffix(cont)
                    && self.apply_prefix(root.stem, pfx, &mut buf)
                {
                    scorer.consider(&buf);
                }
            }
            for &sfx in active_sfx {
                if scorer.is_full() || work == 0 {
                    return;
                }
                work -= 1;
                if !contains_flag(root.flags, sfx.flag) {
                    continue;
                }
                let cont = pool.get(sfx.cont_flags);
                if !self.aff.is_circumfix(cont)
                    && !self.aff.is_needaffix(cont)
                    && self.apply_suffix(root.stem, sfx, &mut buf)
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
                if !pfx.cross {
                    continue;
                }
                let has_p = contains_flag(root.flags, pfx.flag);
                let p_cont = pool.get(pfx.cont_flags);
                let p_cf = self.aff.is_circumfix(p_cont);
                let p_need = self.aff.is_needaffix(p_cont);
                for &sfx in active_sfx {
                    if scorer.is_full() || work == 0 {
                        return;
                    }
                    work -= 1;
                    if !sfx.cross {
                        continue;
                    }
                    let has_s = contains_flag(root.flags, sfx.flag);
                    if !has_p && !has_s {
                        continue;
                    }
                    let s_cont = pool.get(sfx.cont_flags);
                    if self.aff.is_circumfix(s_cont) != p_cf {
                        continue;
                    }
                    let s_need = self.aff.is_needaffix(s_cont);
                    if p_need && s_need {
                        continue;
                    }
                    let p_outer = !p_need && has_s && (has_p || contains_flag(s_cont, pfx.flag));
                    let s_outer = !s_need && has_p && (has_s || contains_flag(p_cont, sfx.flag));
                    if p_outer
                        && self.apply_suffix(root.stem, sfx, &mut mid)
                        && self.apply_prefix(&mid, pfx, &mut buf)
                    {
                        scorer.consider(&buf);
                    } else if s_outer
                        && self.apply_prefix(root.stem, pfx, &mut mid)
                        && self.apply_suffix(&mid, sfx, &mut buf)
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
        let Some(rest) = stem.strip_prefix(strip) else {
            return false;
        };
        if rest.is_empty() && !strip.is_empty() && !self.aff.fullstrip {
            return false;
        }
        if !self.aff.conditions.matches_prefix(rule.cond, stem) {
            return false;
        }
        if add.len().saturating_add(rest.len()) > MAX_WORD_BYTES {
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
        let Some(rest) = stem.strip_suffix(strip) else {
            return false;
        };
        if rest.is_empty() && !strip.is_empty() && !self.aff.fullstrip {
            return false;
        }
        if !self.aff.conditions.matches_suffix_parts(rule.cond, stem, "") {
            return false;
        }
        if rest.len().saturating_add(add.len()) > MAX_WORD_BYTES {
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
                if titled != word && self.is_valid_suggestion(word) {
                    return self.emit_suggestion(word, ctx);
                }
                false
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
                if word != upper && word != titled && self.is_valid_suggestion(word) {
                    return self.emit_suggestion(word, ctx);
                }
                false
            }
            CaseKind::Lower | CaseKind::Mixed => {
                self.is_valid_suggestion(word) && self.emit_suggestion(word, ctx)
            }
        }
    }
}

#[inline]
fn char_bit(ch: char) -> u64 {
    1u64 << (u32::from(ch) & 63)
}

/// Computes the 64-bit [`char_bit`] mask for lowercased ASCII bytes without widening to `char`.
#[inline]
fn ascii_char_mask(bytes: &[u8]) -> u64 {
    let mut mask = 0u64;
    for &b in bytes {
        mask |= char_bit(char::from(b.to_ascii_lowercase()));
    }
    mask
}

#[inline]
fn bigram_bit(a: char, b: char) -> u64 {
    let h = u64::from(u32::from(a)).wrapping_mul(0x9E37_79B1_85EB_CA87)
        ^ u64::from(u32::from(b)).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    1u64 << (h >> 58)
}

#[inline]
fn trigram_bit(a: char, b: char, c: char) -> u64 {
    let h = u64::from(u32::from(a)).wrapping_mul(0x9E37_79B1_85EB_CA87)
        ^ u64::from(u32::from(b)).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
        ^ u64::from(u32::from(c)).wrapping_mul(0x1656_67B1_9E37_79F9);
    1u64 << (h >> 58)
}

/// Stack-backed per-position 64-bit bloom bits for 2-grams and 3-grams of a lowercase needle
/// up to [`MAX_SUGGEST_CHARS`] scalars long.
struct NeedleNgrams {
    len: usize,
    bi_bits: [u64; MAX_SUGGEST_CHARS],
    tri_bits: [u64; MAX_SUGGEST_CHARS],
}

impl NeedleNgrams {
    fn new(needle: &[char]) -> Option<Self> {
        if needle.len() > MAX_SUGGEST_CHARS {
            return None;
        }
        let mut bi_bits = [0u64; MAX_SUGGEST_CHARS];
        let mut tri_bits = [0u64; MAX_SUGGEST_CHARS];
        for (slot, w) in bi_bits.iter_mut().zip(needle.windows(2)) {
            *slot = bigram_bit(w[0], w[1]);
        }
        for (slot, w) in tri_bits.iter_mut().zip(needle.windows(3)) {
            *slot = trigram_bit(w[0], w[1], w[2]);
        }
        Some(Self {
            len: needle.len(),
            bi_bits,
            tri_bits,
        })
    }
}

/// Returns `(all_ascii, ascii_bits, bi_mask, tri_mask)` for `haystack` in one sequential pass.
fn haystack_masks(haystack: &[char], max_n: usize) -> (bool, u128, u64, u64) {
    if max_n == 0 {
        return (true, 0, 0, 0);
    }
    let mut all_ascii = true;
    let mut ascii_bits = 0u128;
    let mut bi_mask = 0u64;
    let mut tri_mask = 0u64;
    let mut prev2 = '\0';
    let mut prev1 = '\0';
    for (i, &ch) in haystack.iter().enumerate() {
        let cp = u32::from(ch);
        if cp < 128 {
            ascii_bits |= 1u128 << cp;
        } else {
            all_ascii = false;
        }
        if i >= 1 && max_n >= 2 {
            bi_mask |= bigram_bit(prev1, ch);
            if i >= 2 && max_n >= 3 {
                tri_mask |= trigram_bit(prev2, prev1, ch);
            }
        }
        prev2 = prev1;
        prev1 = ch;
    }
    (all_ascii, ascii_bits, bi_mask, tri_mask)
}

/// Writes the Unicode lowercase scalars of `s` into `out` and returns their 64-bit presence mask.
///
/// Stops once `out.len() > MAX_SUGGEST_CHARS` so multi-scalar lowercase expansions stay bounded;
/// callers must reject `out.len() > MAX_SUGGEST_CHARS`.
fn fold_lowercase(s: &str, out: &mut Vec<char>) -> u64 {
    out.clear();
    let mut mask = 0u64;
    for ch in s.chars() {
        for lc in ch.to_lowercase() {
            if out.len() > MAX_SUGGEST_CHARS {
                return 0;
            }
            out.push(lc);
            mask |= char_bit(lc);
        }
    }
    mask
}

/// Inserts `flag` into a sorted, deduplicated slice without invoking `core::slice::sort`.
#[inline]
fn insert_sorted_flag(flags: &mut Vec<Flag>, flag: Flag) {
    if let Err(pos) = flags.binary_search(&flag) {
        flags.insert(pos, flag);
    }
}

/// Inserts `item` into `list` ordered by `better` (strictly preferred first), keeping at most
/// `cap` elements without invoking `core::slice::sort`.
fn insert_top<T>(list: &mut Vec<T>, cap: usize, item: T, better: impl Fn(&T, &T) -> bool) {
    if cap == 0 || (list.len() >= cap && !better(&item, &list[cap - 1])) {
        return;
    }
    if list.len() == cap {
        list.pop();
    }
    let mut pos = list.len();
    while pos > 0 && better(&item, &list[pos - 1]) {
        pos -= 1;
    }
    list.insert(pos, item);
}

/// Computes Hunspell-style cumulative n-gram similarity over `1..=3`-scalar substrings of `needle`
/// occurring in `haystack`, minus the length-mismatch penalty `max(diff - 2, 0)`.
///
/// When `any_mismatch` is `false` (`LONGER_WORSE`), only `haystack.len() > needle.len()` is
/// penalized so shorter uninflected stems survive Phase 2A for affix expansion. When `true`
/// (`ANY_MISMATCH`), `|haystack.len() - needle.len()|` is penalized symmetrically.
///
/// Hand-verified reference values (`any_mismatch = true`, `score = 2*ng + 2*lcs - diff + lcp + rcp`
/// with `lcp`/`rcp` capped at 2, `min_score = self_score * (10 - max_diff) / 10`, default `max_diff = 5`):
/// - `tommorow` -> `tomorrow`: `ng = 17` (8+6+3), `lcs = 7`, `diff = 0`, `lcp = 2`, `rcp = 2`, `score = 52 >= 31` (`self = 62`)
/// - `dissapoint` -> `disappoint`: `ng = 23` (10+8+5), `lcs = 9`, `diff = 0`, `lcp = 2`, `rcp = 2`, `score = 68 >= 39` (`self = 78`)
/// - `restaraunt` -> `restaurant`: `ng = 20` (10+7+3), `lcs = 9`, `diff = 0`, `lcp = 2`, `rcp = 2`, `score = 62 >= 39` (`self = 78`)
/// - `rythym` -> `rhythm`: `ng = 10` (6+3+1), `lcs = 5`, `diff = 0`, `lcp = 1`, `rcp = 1`, `score = 32 >= 23` (`self = 46`)
/// - `brigde` -> `bridge`: `ng = 9` (6+2+1), `lcs = 5`, `diff = 0`, `lcp = 2`, `rcp = 1`, `score = 31 >= 23` (`self = 46`)
/// - `wednsday` -> `wednesday`: `ng = 18` (8+6+4), `lcs = 8`, `diff = 1`, `lcp = 2`, `rcp = 2`, `score = 55 >= 31` (`self = 62`)
/// - `zzzzzz` -> any word: `<= 1` distinct mask bit (`< 2` required for `len >= 3`), skipped (`[]`)
fn ngram_3(
    needle: &[char],
    pre: Option<&NeedleNgrams>,
    haystack: &[char],
    hay_mask: u64,
    any_mismatch: bool,
) -> i32 {
    let l1 = needle.len();
    let l2 = haystack.len();
    let max_n = l1.min(l2).min(3);
    let pre = pre.filter(|p| p.len == l1);
    let (hay_all_ascii, hay_ascii_bits, hay_bi_mask, hay_tri_mask) =
        haystack_masks(haystack, max_n);
    let mut score = 0i32;
    for n in 1..=max_n {
        let mut matches = 0i32;
        if n == 1 {
            for &ch in needle {
                let cp = u32::from(ch);
                let found = if cp < 128 {
                    (hay_ascii_bits & (1u128 << cp)) != 0
                } else {
                    !hay_all_ascii && (hay_mask & char_bit(ch)) != 0 && haystack.contains(&ch)
                };
                if found {
                    matches += 1;
                }
            }
        } else if n == 2 {
            for (idx, sub) in needle.windows(2).enumerate() {
                let bit = match pre {
                    Some(p) => p.bi_bits[idx],
                    None => bigram_bit(sub[0], sub[1]),
                };
                if (hay_bi_mask & bit) != 0
                    && sub.iter().all(|&ch| (hay_mask & char_bit(ch)) != 0)
                    && haystack.windows(2).any(|w| w == sub)
                {
                    matches += 1;
                }
            }
        } else {
            for (idx, sub) in needle.windows(3).enumerate() {
                let bit = match pre {
                    Some(p) => p.tri_bits[idx],
                    None => trigram_bit(sub[0], sub[1], sub[2]),
                };
                if (hay_tri_mask & bit) != 0
                    && sub.iter().all(|&ch| (hay_mask & char_bit(ch)) != 0)
                    && haystack.windows(3).any(|w| w == sub)
                {
                    matches += 1;
                }
            }
        }
        score += matches;
        if matches == 0 {
            break;
        }
    }
    let excess = if any_mismatch {
        l2.abs_diff(l1) as i32 - 2
    } else {
        l2 as i32 - l1 as i32 - 2
    };
    if excess > 0 {
        score -= excess;
    }
    score
}

/// Computes the longest common subsequence length of `a` and `b` using two reused rows of length
/// `b.len() + 1` (`<= MAX_SUGGEST_CHARS + 1`).
fn lcs_len(a: &[char], b: &[char], prev: &mut Vec<u16>, curr: &mut Vec<u16>) -> usize {
    prev.fill(0);
    for &ca in a {
        curr[0] = 0;
        for (j, &cb) in b.iter().enumerate() {
            curr[j + 1] = if ca == cb {
                prev[j] + 1
            } else {
                prev[j + 1].max(curr[j])
            };
        }
        core::mem::swap(prev, curr);
    }
    usize::from(prev[b.len()])
}

#[inline]
fn common_prefix_len(a: &[char], b: &[char]) -> usize {
    a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count()
}

#[inline]
fn common_suffix_len(a: &[char], b: &[char]) -> usize {
    a.iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count()
}

#[cfg(test)]
#[path = "ngram_tests.rs"]
mod ngram_tests;
