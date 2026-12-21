//! Bounded Hunspell suggestion generation (`REP`, `MAP`, `KEY`, `TRY` 1-edits, extended edits,
//! space splits, and n-gram fallback)
//! with `ICONV`/`OCONV`, deduplication, and `NOSUGGEST`/`FORBIDDENWORD`/`KEEPCASE` filtering.

mod ngram;

use alloc::string::String;
use alloc::vec::Vec;

use crate::Dictionary;
use crate::aff::byte_mask_64;
use crate::aff::has_byte_bit;
use crate::check::CaseKind;
use crate::check::CheckScratch;
use crate::check::classify_case;
use crate::check::to_title_case;
use crate::check::to_title_case_into;
use crate::check::to_upper_key;
use crate::error::MAX_WORD_BYTES;

/// Maximum number of suggestions emitted by [`Dictionary::suggest`] (matches Hunspell's default).
pub const MAX_SUGGESTIONS: usize = 15;
/// Maximum Unicode scalar count for exhaustive 1-edit suggestion expansion.
const MAX_SUGGEST_CHARS: usize = 64;
/// Maximum total candidate dictionary probes per [`Dictionary::suggest`] call.
const MAX_SUGGEST_PROBES: usize = 4_096;
/// Maximum simultaneous `MAP` substitutions explored in one candidate.
const MAX_MAP_DEPTH: usize = 4;
/// Maximum `MAP` leaf candidates evaluated per pass.
const MAX_MAP_STEPS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaseAdapt {
    None,
    InitCap,
    AllCap,
}

struct SuggestCtx<'a> {
    raw_input: &'a str,
    adapt: CaseAdapt,
    probes: usize,
    map_steps: usize,
    has_single_word: bool,
    scratch: CheckScratch,
    adapt_a: String,
    adapt_b: String,
    out: &'a mut Vec<String>,
}

impl SuggestCtx<'_> {
    #[inline]
    fn is_done(&self) -> bool {
        self.out.len() >= MAX_SUGGESTIONS || self.probes == 0
    }
}

impl Dictionary {
    /// Clears `out` and appends up to [`MAX_SUGGESTIONS`] deduplicated replacement suggestions for
    /// `word`, applying `ICONV` on input and `OCONV` on emitted candidates.
    pub(crate) fn suggest_word(&self, word: &str, out: &mut Vec<String>) {
        out.clear();
        if word.is_empty() || word.len() > MAX_WORD_BYTES {
            return;
        }
        let Some(conv) = self.aff.iconv.apply(word) else {
            return;
        };
        let conv = crate::aff::strip_ignored(&conv, &self.aff.ignore_chars);
        if conv.is_empty() || conv.len() > MAX_WORD_BYTES {
            return;
        }

        let kind = classify_case(&conv);
        let mut ctx = SuggestCtx {
            raw_input: word,
            adapt: CaseAdapt::None,
            probes: MAX_SUGGEST_PROBES,
            map_steps: MAX_MAP_STEPS,
            has_single_word: false,
            scratch: CheckScratch::default(),
            adapt_a: String::new(),
            adapt_b: String::new(),
            out,
        };

        // Direct case-only fix first (e.g. "paris" -> "Paris", "usa" -> "USA", or KEEPCASE
        // entries such as "Hello" -> "hello") when the input itself is not already accepted.
        if !self.check_for_suggest(&conv, &mut ctx.scratch) {
            if kind != CaseKind::InitCap {
                let title = to_title_case(&conv);
                if title.as_str() != conv.as_ref() {
                    self.try_candidate(&title, &mut ctx);
                }
            }
            if self.words.has_onlyupcase_stems() && !ctx.is_done() {
                let upper_key = to_upper_key(&conv);
                self.words.for_each_onlyupcase_stem(&upper_key, |stem| {
                    if ctx.is_done() {
                        return true;
                    }
                    if stem != conv.as_ref() {
                        self.try_candidate(stem, &mut ctx);
                    }
                    false
                });
            }
            if kind != CaseKind::AllCap && !ctx.is_done() {
                let upper = conv.to_uppercase();
                if upper.as_str() != conv.as_ref() {
                    self.try_candidate(&upper, &mut ctx);
                }
            }
            if kind != CaseKind::Lower && !ctx.is_done() {
                let lower = conv.to_lowercase();
                if lower.as_str() != conv.as_ref() {
                    self.try_candidate(&lower, &mut ctx);
                }
            }
        }

        match kind {
            CaseKind::Lower | CaseKind::Mixed => {
                self.suggest_pass(&conv, &mut ctx);
            }
            CaseKind::InitCap | CaseKind::AllCap => {
                // Run edits on the lowercased form with case adaptation so uppercase inputs match
                // lowercase `TRY`/`KEY`/`REP` tables, then also probe exact-case forms (e.g. for
                // proper nouns or mixed-case `KEEPCASE` entries).
                let lower = conv.to_lowercase();
                if lower.as_str() != conv.as_ref() && !ctx.is_done() {
                    ctx.adapt = if kind == CaseKind::AllCap {
                        CaseAdapt::AllCap
                    } else {
                        CaseAdapt::InitCap
                    };
                    self.suggest_pass(&lower, &mut ctx);
                }
                if !ctx.is_done() {
                    ctx.adapt = CaseAdapt::None;
                    ctx.map_steps = MAX_MAP_STEPS;
                    self.suggest_pass(&conv, &mut ctx);
                }
            }
        }

        if !ctx.has_single_word
            && self.aff.max_ngram_sugs > 0
            && ctx.out.len() < MAX_SUGGESTIONS
            && conv.chars().nth(MAX_SUGGEST_CHARS).is_none()
        {
            self.ngram_suggest(&conv, kind, &mut ctx);
        }
    }

    fn suggest_pass(&self, word: &str, ctx: &mut SuggestCtx<'_>) {
        if ctx.is_done() {
            return;
        }
        let mut buf = String::with_capacity(word.len() + 8);

        // 1. Dictionary-authored `REP` replacements (including multi-word `_` expansions).
        self.rep_suggest(word, &mut buf, ctx);
        if ctx.is_done() {
            return;
        }

        // Skip MAP and exhaustive 1-edit expansion on words longer than `MAX_SUGGEST_CHARS`.
        if word.chars().nth(MAX_SUGGEST_CHARS).is_some() {
            return;
        }

        // 2. Bounded `MAP` equivalence swaps (accents, ligatures, umlauts).
        if ctx.map_steps > 0 && self.aff.map_groups.may_match(word) {
            buf.clear();
            self.map_dfs(word, 0, 0, &mut buf, ctx);
            if ctx.is_done() {
                return;
            }
        }

        let mut chars_buf = [(0usize, '\0'); MAX_SUGGEST_CHARS];
        let mut chars_len = 0usize;
        for (slot, item) in chars_buf.iter_mut().zip(word.char_indices()) {
            *slot = item;
            chars_len += 1;
        }
        let chars = &chars_buf[..chars_len];

        // 3. Adjacent keyboard-neighbor substitutions from `KEY`.
        if !self.aff.key_neighbors.is_empty() {
            self.key_suggest(word, chars, &mut buf, ctx);
            if ctx.is_done() {
                return;
            }
        }

        // 4. Single-character deletions and adjacent transpositions (independent of `TRY`).
        self.delete_suggest(word, chars, &mut buf, ctx);
        if ctx.is_done() {
            return;
        }
        self.transpose_suggest(word, chars, &mut buf, ctx);
        if ctx.is_done() {
            return;
        }

        // 5. `TRY` single-character replacements and insertions.
        if !self.aff.try_chars.is_empty() {
            self.replace_suggest(word, chars, &mut buf, ctx);
            if ctx.is_done() {
                return;
            }
            self.insert_suggest(word, chars, &mut buf, ctx);
            if ctx.is_done() {
                return;
            }
        }

        // 6. Bounded non-adjacent transpositions, character moves, and doubled-pair collapses.
        self.long_transpose_suggest(word, chars, &mut buf, ctx);
        if ctx.is_done() {
            return;
        }
        self.move_char_suggest(word, chars, &mut buf, ctx);
        if ctx.is_done() {
            return;
        }
        self.double_two_chars_suggest(word, chars, &mut buf, ctx);
        if ctx.is_done() {
            return;
        }

        // 7. Two-word space splits (when allowed).
        if !self.aff.no_split_sugs {
            self.split_suggest(word, chars, &mut buf, ctx);
        }
    }

    fn rep_suggest(&self, word: &str, buf: &mut String, ctx: &mut SuggestCtx<'_>) {
        if self.aff.rep.is_empty() || ctx.is_done() {
            return;
        }
        let word_mask = byte_mask_64(word.as_bytes());
        for (&mask, rule) in self.aff.rep.masks().iter().zip(self.aff.rep.rules().iter()) {
            if (word_mask & mask) != mask {
                continue;
            }
            let from = &*rule.from;
            if from.len() > word.len()
                || (rule.anchor_start && !word.starts_with(from))
                || (rule.anchor_end && !word.ends_with(from))
            {
                continue;
            }
            let to = &*rule.to;
            for (idx, _) in word.match_indices(from) {
                if rule.anchor_start && idx != 0 {
                    break;
                }
                if rule.anchor_end && idx + from.len() != word.len() {
                    continue;
                }
                let next_len = (word.len() - from.len()).saturating_add(to.len());
                if next_len > MAX_WORD_BYTES {
                    continue;
                }
                buf.clear();
                buf.push_str(&word[..idx]);
                buf.push_str(to);
                buf.push_str(&word[idx + from.len()..]);
                self.try_candidate(buf, ctx);
                if ctx.is_done() {
                    return;
                }
            }
        }
    }

    /// Explores up to `MAX_MAP_DEPTH` simultaneous `MAP` substitutions.
    ///
    /// Unchanged characters advance iteratively so call-stack depth stays strictly
    /// `<= MAX_MAP_DEPTH`, and `ctx.map_steps` is decremented on every substitution branch
    /// (including oversized expansions) to bound adversarial inputs.
    fn map_dfs(
        &self,
        word: &str,
        mut pos: usize,
        depth: usize,
        buf: &mut String,
        ctx: &mut SuggestCtx<'_>,
    ) {
        let entry_len = buf.len();
        if depth == MAX_MAP_DEPTH {
            let rest = &word[pos..];
            if !ctx.is_done() && buf.len().saturating_add(rest.len()) <= MAX_WORD_BYTES {
                buf.push_str(rest);
                self.try_candidate(buf, ctx);
                buf.truncate(entry_len);
            }
            return;
        }
        while pos < word.len() {
            if ctx.is_done() {
                buf.truncate(entry_len);
                return;
            }
            let tail = &word[pos..];
            let first = tail.as_bytes()[0];
            if ctx.map_steps > 0 && self.aff.map_groups.has_first_byte(first) {
                for (mask, group) in self
                    .aff
                    .map_groups
                    .group_first_byte()
                    .iter()
                    .zip(self.aff.map_groups.groups().iter())
                {
                    if !has_byte_bit(mask, first) {
                        continue;
                    }
                    for (idx, member) in group.iter().enumerate() {
                        let m = &**member;
                        if !tail.starts_with(m) {
                            continue;
                        }
                        for (alt_idx, alt) in group.iter().enumerate() {
                            if alt_idx == idx {
                                continue;
                            }
                            if ctx.is_done() || ctx.map_steps == 0 {
                                break;
                            }
                            ctx.map_steps -= 1;
                            let a = &**alt;
                            if buf.len().saturating_add(a.len()) <= MAX_WORD_BYTES {
                                let saved = buf.len();
                                buf.push_str(a);
                                self.map_dfs(word, pos + m.len(), depth + 1, buf, ctx);
                                buf.truncate(saved);
                            }
                        }
                        if ctx.is_done() || ctx.map_steps == 0 {
                            break;
                        }
                    }
                    if ctx.is_done() || ctx.map_steps == 0 {
                        break;
                    }
                }
            }
            let Some(ch) = tail.chars().next() else {
                break;
            };
            if buf.len().saturating_add(ch.len_utf8()) > MAX_WORD_BYTES {
                buf.truncate(entry_len);
                return;
            }
            buf.push(ch);
            pos += ch.len_utf8();
        }
        if depth > 0 && !ctx.is_done() {
            self.try_candidate(buf, ctx);
        }
        buf.truncate(entry_len);
    }

    fn key_suggest(
        &self,
        word: &str,
        chars: &[(usize, char)],
        buf: &mut String,
        ctx: &mut SuggestCtx<'_>,
    ) {
        for &(byte_idx, ch) in chars {
            let neighbors = self.aff.key_neighbors.neighbors(ch);
            if neighbors.is_empty() {
                continue;
            }
            let end = byte_idx + ch.len_utf8();
            for &neighbor in neighbors {
                buf.clear();
                buf.push_str(&word[..byte_idx]);
                buf.push(neighbor);
                buf.push_str(&word[end..]);
                self.try_candidate(buf, ctx);
                if ctx.is_done() {
                    return;
                }
            }
        }
    }

    fn delete_suggest(
        &self,
        word: &str,
        chars: &[(usize, char)],
        buf: &mut String,
        ctx: &mut SuggestCtx<'_>,
    ) {
        if chars.len() < 2 {
            return;
        }
        for &(byte_idx, ch) in chars {
            buf.clear();
            buf.push_str(&word[..byte_idx]);
            buf.push_str(&word[byte_idx + ch.len_utf8()..]);
            self.try_candidate(buf, ctx);
            if ctx.is_done() {
                return;
            }
        }
    }

    fn transpose_suggest(
        &self,
        word: &str,
        chars: &[(usize, char)],
        buf: &mut String,
        ctx: &mut SuggestCtx<'_>,
    ) {
        for pair in chars.windows(2) {
            let (i0, c0) = pair[0];
            let (i1, c1) = pair[1];
            if c0 == c1 {
                continue;
            }
            buf.clear();
            buf.push_str(&word[..i0]);
            buf.push(c1);
            buf.push(c0);
            buf.push_str(&word[i1 + c1.len_utf8()..]);
            self.try_candidate(buf, ctx);
            if ctx.is_done() {
                return;
            }
        }
    }

    fn replace_suggest(
        &self,
        word: &str,
        chars: &[(usize, char)],
        buf: &mut String,
        ctx: &mut SuggestCtx<'_>,
    ) {
        for &(byte_idx, ch) in chars {
            let end = byte_idx + ch.len_utf8();
            for rep in self.aff.try_chars.chars() {
                if rep == ch {
                    continue;
                }
                buf.clear();
                buf.push_str(&word[..byte_idx]);
                buf.push(rep);
                buf.push_str(&word[end..]);
                self.try_candidate(buf, ctx);
                if ctx.is_done() {
                    return;
                }
            }
        }
    }

    fn insert_suggest(
        &self,
        word: &str,
        chars: &[(usize, char)],
        buf: &mut String,
        ctx: &mut SuggestCtx<'_>,
    ) {
        for pos in chars.iter().map(|&(i, _)| i).chain(core::iter::once(word.len())) {
            for ins in self.aff.try_chars.chars() {
                buf.clear();
                buf.push_str(&word[..pos]);
                buf.push(ins);
                buf.push_str(&word[pos..]);
                self.try_candidate(buf, ctx);
                if ctx.is_done() {
                    return;
                }
            }
        }
    }

    fn long_transpose_suggest(
        &self,
        word: &str,
        chars: &[(usize, char)],
        buf: &mut String,
        ctx: &mut SuggestCtx<'_>,
    ) {
        let n = chars.len();
        for i in 0..n {
            let (bi, ci) = chars[i];
            let ei = bi + ci.len_utf8();
            let max_j = (i + 4).min(n.saturating_sub(1));
            for j in (i + 2)..=max_j {
                let (bj, cj) = chars[j];
                if ci == cj {
                    continue;
                }
                buf.clear();
                buf.push_str(&word[..bi]);
                buf.push(cj);
                buf.push_str(&word[ei..bj]);
                buf.push(ci);
                buf.push_str(&word[bj + cj.len_utf8()..]);
                self.try_candidate(buf, ctx);
                if ctx.is_done() {
                    return;
                }
            }
        }
    }

    fn move_char_suggest(
        &self,
        word: &str,
        chars: &[(usize, char)],
        buf: &mut String,
        ctx: &mut SuggestCtx<'_>,
    ) {
        let n = chars.len();
        for i in 0..n {
            let (bi, ci) = chars[i];
            let ei = bi + ci.len_utf8();
            if i >= 2 {
                let min_t = i.saturating_sub(4);
                for t in (min_t..=(i - 2)).rev() {
                    let (bt, _) = chars[t];
                    buf.clear();
                    buf.push_str(&word[..bt]);
                    buf.push(ci);
                    buf.push_str(&word[bt..bi]);
                    buf.push_str(&word[ei..]);
                    if buf.as_str() != word {
                        self.try_candidate(buf, ctx);
                        if ctx.is_done() {
                            return;
                        }
                    }
                }
            }
            let max_t = (i + 4).min(n.saturating_sub(1));
            for t in (i + 2)..=max_t {
                let (bt, ct) = chars[t];
                let et = bt + ct.len_utf8();
                buf.clear();
                buf.push_str(&word[..bi]);
                buf.push_str(&word[ei..et]);
                buf.push(ci);
                buf.push_str(&word[et..]);
                if buf.as_str() != word {
                    self.try_candidate(buf, ctx);
                    if ctx.is_done() {
                        return;
                    }
                }
            }
        }
    }

    fn double_two_chars_suggest(
        &self,
        word: &str,
        chars: &[(usize, char)],
        buf: &mut String,
        ctx: &mut SuggestCtx<'_>,
    ) {
        let n = chars.len();
        for span in [2usize, 3] {
            if n < span * 2 {
                continue;
            }
            for i in 0..=(n - span * 2) {
                let b0 = chars[i].0;
                let b1 = chars[i + span].0;
                let b2 = if i + span * 2 < n {
                    chars[i + span * 2].0
                } else {
                    word.len()
                };
                if word[b0..b1] == word[b1..b2] {
                    buf.clear();
                    buf.push_str(&word[..b1]);
                    buf.push_str(&word[b2..]);
                    self.try_candidate(buf, ctx);
                    if ctx.is_done() {
                        return;
                    }
                }
            }
        }
    }

    fn split_suggest(
        &self,
        word: &str,
        chars: &[(usize, char)],
        buf: &mut String,
        ctx: &mut SuggestCtx<'_>,
    ) {
        if chars.len() < 2 {
            return;
        }
        for &(byte_idx, _) in &chars[1..] {
            buf.clear();
            buf.push_str(&word[..byte_idx]);
            buf.push(' ');
            buf.push_str(&word[byte_idx..]);
            self.try_candidate(buf, ctx);
            if ctx.is_done() {
                return;
            }
        }
    }

    fn try_candidate(&self, raw: &str, ctx: &mut SuggestCtx<'_>) {
        if raw.is_empty() || ctx.is_done() {
            return;
        }
        ctx.probes -= 1;
        match ctx.adapt {
            CaseAdapt::None => {
                if self.is_valid_suggestion_with(raw, &mut ctx.scratch) {
                    self.emit_suggestion(raw, ctx);
                }
            }
            CaseAdapt::InitCap => {
                let mut titled = core::mem::take(&mut ctx.adapt_a);
                to_title_case_into(raw, &mut titled);
                if self.is_valid_suggestion_with(&titled, &mut ctx.scratch) {
                    self.emit_suggestion(&titled, ctx);
                } else if titled.as_str() != raw
                    && self.is_valid_suggestion_with(raw, &mut ctx.scratch)
                {
                    self.emit_suggestion(raw, ctx);
                }
                ctx.adapt_a = titled;
            }
            CaseAdapt::AllCap => {
                let mut upper = core::mem::take(&mut ctx.adapt_a);
                let mut titled = core::mem::take(&mut ctx.adapt_b);
                to_uppercase_into(raw, &mut upper);
                if self.is_valid_suggestion_with(&upper, &mut ctx.scratch) {
                    self.emit_suggestion(&upper, ctx);
                } else {
                    to_title_case_into(raw, &mut titled);
                    if titled != upper && self.is_valid_suggestion_with(&titled, &mut ctx.scratch) {
                        self.emit_suggestion(&titled, ctx);
                    } else if raw != upper.as_str()
                        && raw != titled.as_str()
                        && self.is_valid_suggestion_with(raw, &mut ctx.scratch)
                    {
                        self.emit_suggestion(raw, ctx);
                    }
                }
                ctx.adapt_a = upper;
                ctx.adapt_b = titled;
            }
        }
    }

    fn is_valid_suggestion(&self, cand: &str) -> bool {
        self.is_valid_suggestion_with(cand, &mut CheckScratch::default())
    }

    fn is_valid_suggestion_with(&self, cand: &str, scratch: &mut CheckScratch) -> bool {
        if !cand.contains(' ') {
            return self.check_for_suggest(cand, scratch);
        }
        if let Some(valid) = self.check_phrase_for_suggest(cand, scratch) {
            return valid;
        }
        let mut any = false;
        for part in cand.split(' ') {
            if part.is_empty() {
                return false;
            }
            any = true;
            if !self.check_for_suggest(part, scratch) {
                return false;
            }
        }
        any
    }

    fn emit_suggestion(&self, cand: &str, ctx: &mut SuggestCtx<'_>) -> bool {
        let Some(converted) = self.aff.oconv.apply(cand) else {
            return false;
        };
        if converted.as_ref() == ctx.raw_input {
            return false;
        }
        if !ctx.out.iter().any(|existing| existing.as_str() == converted.as_ref()) {
            if !converted.contains(' ') {
                ctx.has_single_word = true;
            }
            ctx.out.push(converted.into_owned());
            return true;
        }
        false
    }
}

/// Writes `word` in uppercase into `out`, matching `str::to_uppercase`.
fn to_uppercase_into(word: &str, out: &mut String) {
    out.clear();
    if word.is_ascii() {
        out.push_str(word);
        out.make_ascii_uppercase();
        return;
    }
    out.extend(word.chars().flat_map(char::to_uppercase));
}
