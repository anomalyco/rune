//! Hunspell word validation: `ICONV`, capitalization folding, 1- & 2-fold affix stripping
//! (with `CIRCUMFIX`, `NEEDAFFIX`, `FORBIDDENWORD`, `KEEPCASE`, `NOSUGGEST`), `BREAK` splitting,
//! and bounded `COMPOUND` / `COMPOUNDRULE` checking.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::Dictionary;
use crate::aff::AffixRule;
use crate::aff::BreakAnchor;
use crate::aff::CompoundAtom;
use crate::aff::CompoundPos;
use crate::aff::CompoundQuant;
use crate::aff::strip_ignored;
use crate::error::MAX_WORD_BYTES;
use crate::flags::Flag;
use crate::flags::contains_flag;

/// Maximum recursion depth when splitting a word on `BREAK` patterns.
const MAX_BREAK_DEPTH: usize = 10;
/// Maximum total `BREAK` split probes per `check` call.
const MAX_BREAK_STEPS: usize = 64;
/// Maximum number of parts in a compound word (`Begin` + up to 2 `Middle` + `End`).
const MAX_COMPOUND_PARTS: usize = 4;
/// Maximum total compound split probes per single-word check.
const MAX_COMPOUND_STEPS: usize = 256;
/// Maximum Unicode scalar count for `COMPOUNDRULE` NFA matching.
const MAX_COMPOUND_RULE_CHARS: usize = 64;
/// Maximum total `check_single` probes per `COMPOUNDRULE` check.
const MAX_COMPOUND_RULE_STEPS: usize = 2_048;
/// Maximum total NFA state inspections and closure insertions per `COMPOUNDRULE` check.
const MAX_COMPOUND_RULE_TRANSITIONS: usize = 65_536;
/// Maximum total 2-fold affix pair probes per single-word check.
const MAX_AFFIX_STEPS: usize = 4_096;

/// Capitalization pattern of a checked word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaseKind {
    /// All cased characters are lowercase (or the word has no cased characters).
    Lower,
    /// First character is uppercase; all later cased characters are lowercase.
    InitCap,
    /// At least one uppercase character and no lowercase characters.
    AllCap,
    /// Any other mix (such as `iPhone` or `camelCase`).
    Mixed,
}

/// Classifies the capitalization shape of `word`.
pub(crate) fn classify_case(word: &str) -> CaseKind {
    let mut has_upper = false;
    let mut has_lower = false;
    let mut first_upper = false;
    let mut later_upper = false;
    for (idx, ch) in word.chars().enumerate() {
        if ch.is_uppercase() {
            has_upper = true;
            if idx == 0 {
                first_upper = true;
            } else {
                later_upper = true;
            }
        } else if ch.is_lowercase() {
            has_lower = true;
        }
    }
    if !has_upper {
        CaseKind::Lower
    } else if !has_lower {
        CaseKind::AllCap
    } else if first_upper && !later_upper {
        CaseKind::InitCap
    } else {
        CaseKind::Mixed
    }
}

/// Converts `word` to title case (first scalar uppercased, remainder lowercased).
pub(crate) fn to_title_case(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    to_title_case_into(word, &mut out);
    out
}

/// Writes `word` in title case (first scalar uppercased, remainder lowercased) into `out`.
pub(crate) fn to_title_case_into(word: &str, out: &mut String) {
    out.clear();
    let mut chars = word.chars();
    if let Some(first) = chars.next() {
        out.extend(first.to_uppercase());
        out.extend(chars.flat_map(char::to_lowercase));
    }
}

/// Writes `word` in lowercase into `out`, matching `str::to_lowercase` (including final `'Σ'`).
fn to_lowercase_into(word: &str, out: &mut String) {
    out.clear();
    if word.is_ascii() {
        out.push_str(word);
        out.make_ascii_lowercase();
    } else if word.contains('Σ') {
        out.push_str(&word.to_lowercase());
    } else {
        out.extend(word.chars().flat_map(char::to_lowercase));
    }
}

/// Returns the canonical uppercase fold of `word` (`to_lowercase` then `to_uppercase`).
pub(crate) fn to_upper_key(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    push_upper_key(word, &mut out);
    out
}

/// Appends the canonical uppercase fold of `word` (`to_lowercase` then `to_uppercase`) to `out`,
/// so expanding Unicode scalars (such as `ß`/`ẞ` -> `SS`, `ς`/`σ` -> `Σ`, and `İ` -> `I\u{0307}`)
/// match consistently after `to_title_case` or `to_lowercase`.
pub(crate) fn push_upper_key(word: &str, out: &mut String) {
    if word.is_ascii() {
        for b in word.bytes() {
            out.push(char::from(b.to_ascii_uppercase()));
        }
        return;
    }
    for ch in word.chars() {
        for lc in ch.to_lowercase() {
            for uc in lc.to_uppercase() {
                out.push(uc);
            }
        }
    }
}

/// Reusable scratch buffers threaded across checks to avoid per-probe `String` allocations.
#[derive(Default)]
pub(crate) struct CheckScratch {
    pub(crate) stem: String,
    pub(crate) mid: String,
    pub(crate) case_a: String,
    pub(crate) case_b: String,
}

/// Result of probing a single word without `BREAK` splitting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckHit {
    Miss,
    Valid,
    Forbidden,
}

/// Controls flag restrictions during a single-word check.
#[derive(Clone, Copy, Debug)]
struct CheckOpts {
    reject_keepcase: bool,
    allow_onlyupcase: bool,
    for_suggest: bool,
    compound: CompoundPos,
    allow_compound: bool,
}

impl CheckOpts {
    const fn standalone(reject_keepcase: bool, for_suggest: bool) -> Self {
        Self {
            reject_keepcase,
            allow_onlyupcase: false,
            for_suggest,
            compound: CompoundPos::Standalone,
            allow_compound: true,
        }
    }

    const fn compound_part(self, compound: CompoundPos) -> Self {
        Self {
            compound,
            allow_compound: false,
            ..self
        }
    }
}

impl Dictionary {
    /// Validates `word` after applying `ICONV`, case folding, affixes, compounds, and `BREAK`.
    pub(crate) fn check_word(&self, word: &str) -> bool {
        if word.is_empty() || word.len() > MAX_WORD_BYTES {
            return false;
        }
        let Some(conv) = self.aff.iconv.apply(word) else {
            return false;
        };
        let cleaned = strip_ignored(&conv, &self.aff.ignore_chars);
        if cleaned.is_empty() || cleaned.len() > MAX_WORD_BYTES {
            return false;
        }
        self.check_converted(&cleaned, false, &mut CheckScratch::default())
    }

    /// Validates an already-`ICONV`-converted word for suggestion emission (honors `NOSUGGEST` and
    /// `FORBIDDENWORD`).
    pub(crate) fn check_for_suggest(&self, word: &str, scratch: &mut CheckScratch) -> bool {
        !word.is_empty() && word.len() <= MAX_WORD_BYTES && self.check_converted(word, true, scratch)
    }

    /// Checks a space-containing candidate phrase as a whole dictionary entry before
    /// `suggest` falls back to validating whitespace-separated words independently.
    ///
    /// Returns `Some(true)` if the phrase is directly valid for suggestions, `Some(false)` if the
    /// phrase is invalid/oversized, `FORBIDDENWORD`, or suppressed by `NOSUGGEST`, and `None` when
    /// it does not match a dictionary phrase as a whole.
    pub(crate) fn check_phrase_for_suggest(
        &self,
        word: &str,
        scratch: &mut CheckScratch,
    ) -> Option<bool> {
        if word.is_empty() || word.len() > MAX_WORD_BYTES { return Some(false); }
        match self.eval_converted(word, true, scratch) {
            CheckHit::Valid => Some(true),
            CheckHit::Forbidden => Some(false),
            CheckHit::Miss => {
                (self.eval_converted(word, false, scratch) == CheckHit::Valid).then_some(false)
            }
        }
    }

    fn check_converted(&self, word: &str, for_suggest: bool, scratch: &mut CheckScratch) -> bool {
        self.eval_converted(word, for_suggest, scratch) == CheckHit::Valid
    }

    fn eval_converted(&self, word: &str, for_suggest: bool, scratch: &mut CheckScratch) -> CheckHit {
        let mut steps = MAX_BREAK_STEPS;
        self.eval_break_piece(word, for_suggest, true, true, 0, &mut steps, scratch)
    }

    /// Applies Hunspell capitalization folding: exact -> Title -> lower -> `ALLCAPS`-only
    /// uppercase-folded index (probed on Title then lower so mixed-case and flagged all-caps stems
    /// match across affixes and compounds while independent lowercase entries still win) for
    /// `ALLCAPS`, exact -> lower for `InitCap`, and exact only for `Lower`/`Mixed`.
    fn check_with_case(&self, word: &str, for_suggest: bool, scratch: &mut CheckScratch) -> CheckHit {
        let opts = CheckOpts::standalone(false, for_suggest);
        let exact = self.check_single(word, opts, &mut scratch.stem, &mut scratch.mid);
        if exact != CheckHit::Miss { return exact; }
        let folded = CheckOpts::standalone(true, for_suggest);
        match classify_case(word) {
            CaseKind::Lower | CaseKind::Mixed => CheckHit::Miss,
            CaseKind::InitCap => {
                to_lowercase_into(word, &mut scratch.case_a);
                let lower = scratch.case_a.as_str();
                if lower == word {
                    CheckHit::Miss
                } else {
                    self.check_single(lower, folded, &mut scratch.stem, &mut scratch.mid)
                }
            }
            CaseKind::AllCap => {
                to_title_case_into(word, &mut scratch.case_a);
                let title = scratch.case_a.as_str();
                if title != word {
                    let hit = self.check_single(title, folded, &mut scratch.stem, &mut scratch.mid);
                    if hit != CheckHit::Miss { return hit; }
                }
                to_lowercase_into(word, &mut scratch.case_b);
                let lower = scratch.case_b.as_str();
                let lower_diff = lower != word && lower != title;
                let lower_hit = if lower_diff {
                    self.check_single(lower, folded, &mut scratch.stem, &mut scratch.mid)
                } else {
                    CheckHit::Miss
                };
                if lower_hit == CheckHit::Valid || !self.words.has_onlyupcase() { return lower_hit; }
                let up = CheckOpts { allow_onlyupcase: true, ..folded };
                for (try_it, cand) in [(title != word, title), (lower_diff, lower)] {
                    if try_it {
                        let hit = self.check_single(cand, up, &mut scratch.stem, &mut scratch.mid);
                        if hit != CheckHit::Miss { return hit; }
                    }
                }
                lower_hit
            }
        }
    }

    fn check_break(
        &self,
        word: &str,
        for_suggest: bool,
        allow_start: bool,
        allow_end: bool,
        depth: usize,
        steps: &mut usize,
        scratch: &mut CheckScratch,
    ) -> CheckHit {
        if self.aff.breaks.is_empty() || depth >= MAX_BREAK_DEPTH || *steps == 0 || word.is_empty() {
            return CheckHit::Miss;
        }
        // Check Start, then End, then Anywhere so outer breaks uncover FORBIDDENWORD stems first.
        for (enabled, anchor) in [(allow_start, BreakAnchor::Start), (allow_end, BreakAnchor::End)] {
            if !enabled { continue; }
            for rule in self.aff.breaks.iter().filter(|r| r.anchor == anchor) {
                let rest = if anchor == BreakAnchor::Start {
                    word.strip_prefix(&*rule.pattern)
                } else {
                    word.strip_suffix(&*rule.pattern)
                };
                if let Some(rest) = rest {
                    if !rest.is_empty() && *steps > 0 {
                        *steps -= 1;
                        let hit = self.eval_break_piece(
                            rest, for_suggest, allow_start, allow_end, depth + 1, steps, scratch,
                        );
                        if hit != CheckHit::Miss { return hit; }
                    }
                }
            }
        }
        for rule in self.aff.breaks.iter().filter(|r| r.anchor == BreakAnchor::Anywhere) {
            let pat = &*rule.pattern;
            for (idx, _) in word.match_indices(pat) {
                let (left, right) = (&word[..idx], &word[idx + pat.len()..]);
                if left.is_empty() || right.is_empty() { continue; }
                if *steps == 0 { return CheckHit::Miss; }
                *steps -= 1;
                let left_hit = match self.check_with_case(left, for_suggest, scratch) {
                    CheckHit::Miss if allow_start => {
                        self.check_break(left, for_suggest, true, false, depth + 1, steps, scratch)
                    }
                    hit => hit,
                };
                match left_hit {
                    CheckHit::Valid => {}
                    CheckHit::Forbidden => return CheckHit::Forbidden,
                    CheckHit::Miss => continue,
                }
                let hit = self.eval_break_piece(
                    right, for_suggest, false, allow_end, depth + 1, steps, scratch,
                );
                if hit != CheckHit::Miss { return hit; }
            }
        }
        CheckHit::Miss
    }

    #[inline]
    fn eval_break_piece(
        &self,
        piece: &str,
        for_suggest: bool,
        allow_start: bool,
        allow_end: bool,
        depth: usize,
        steps: &mut usize,
        scratch: &mut CheckScratch,
    ) -> CheckHit {
        match self.check_with_case(piece, for_suggest, scratch) {
            CheckHit::Miss => {
                self.check_break(piece, for_suggest, allow_start, allow_end, depth, steps, scratch)
            }
            hit => hit,
        }
    }

    fn check_single(
        &self,
        word: &str,
        opts: CheckOpts,
        stem: &mut String,
        mid: &mut String,
    ) -> CheckHit {
        // 1. Direct stem lookup (`FORBIDDENWORD` on exact stem overrides any affix derivation).
        let direct = self.check_bare_stem(word, opts);
        if direct != CheckHit::Miss { return direct; }

        // 2. 1-fold prefix and suffix stripping.
        for is_prefix in [true, false] {
            let hit = self.check_one_affix(word, is_prefix, opts, stem);
            if hit != CheckHit::Miss { return hit; }
        }

        // 3. 2-fold affix stripping: PFX+SFX (cross-product/circumfix), SFX+SFX, PFX+PFX.
        let mut budget = MAX_AFFIX_STEPS;
        let ps_hit = self.check_pfx_sfx(word, opts, mid, stem, &mut budget);
        if ps_hit != CheckHit::Miss { return ps_hit; }
        for (enabled, is_prefix) in [(self.aff.has_sfx_cont, false), (self.aff.has_pfx_cont, true)] {
            if enabled {
                let hit = self.check_same_twofold(word, is_prefix, opts, mid, stem, &mut budget);
                if hit != CheckHit::Miss { return hit; }
            }
        }

        // 4. Bounded compound decomposition (exact/affixed `FORBIDDENWORD` returned above).
        if opts.allow_compound {
            if self.aff.has_compound() {
                let mut cpd_steps = MAX_COMPOUND_STEPS;
                if self.check_compound(word, 0, opts, &mut cpd_steps, stem, mid) {
                    return CheckHit::Valid;
                }
            }
            if !self.aff.compound_rules.is_empty() && self.check_compound_rules(word, opts, stem, mid) {
                return CheckHit::Valid;
            }
        }

        CheckHit::Miss
    }

    /// Probes uppercase-folded stems matching `key` during `ALLCAPS` fallback: when
    /// `allow_direct_upper` is set (affixed stems and compound parts, which require a matching
    /// flag), first probes the direct folded uppercase form (for flagged all-caps stems such as
    /// `OD/S`), then scans indexed mixed-case and flagged fold-expanding stems. Any valid sibling
    /// wins; otherwise a forbidden hit is preserved so a forbidden entry blocks affix stripping,
    /// compounds, and `BREAK` splitting while an independently valid lowercase form (already
    /// checked earlier) still passes.
    fn check_onlyupcase(
        &self,
        key: &str,
        allow_direct_upper: bool,
        mut probe: impl FnMut(&str) -> CheckHit,
    ) -> CheckHit {
        if !allow_direct_upper && !self.words.has_onlyupcase_stems() {
            return CheckHit::Miss;
        }
        let upper = to_upper_key(key);
        let mut forbidden = false;
        if allow_direct_upper && upper.as_str() != key {
            match probe(&upper) {
                CheckHit::Valid => return CheckHit::Valid,
                CheckHit::Forbidden => forbidden = true,
                CheckHit::Miss => {}
            }
        }
        let mut matched = false;
        self.words.for_each_onlyupcase_stem(&upper, |stem| match probe(stem) {
            CheckHit::Valid => {
                matched = true;
                true
            }
            CheckHit::Forbidden => {
                forbidden = true;
                false
            }
            CheckHit::Miss => false,
        });
        if matched {
            CheckHit::Valid
        } else if forbidden {
            CheckHit::Forbidden
        } else {
            CheckHit::Miss
        }
    }

    fn check_bare_stem(&self, word: &str, opts: CheckOpts) -> CheckHit {
        match self.check_bare_stem_exact(word, opts) {
            CheckHit::Miss if opts.allow_onlyupcase => {
                // Standalone exact `ALLCAPS` stems were already checked before folding; keep the
                // direct folded-uppercase probe limited to compound parts (and affixed stems in
                // `match_stem`), which require a flag so unflagged stems like `STRASSE` never
                // change eligibility when an unrelated entry enables the `onlyupcase` pass.
                let allow_direct_upper = opts.compound != CompoundPos::Standalone;
                self.check_onlyupcase(word, allow_direct_upper, |stem| {
                    self.check_bare_stem_exact(stem, opts)
                })
            }
            hit => hit,
        }
    }

    fn check_bare_stem_exact(&self, word: &str, opts: CheckOpts) -> CheckHit {
        let eval = |flags: &[Flag], hit: &mut CheckHit| {
            if self.aff.is_forbidden(flags) {
                *hit = CheckHit::Forbidden;
                return true;
            }
            if !self.aff.is_needaffix(flags) && self.stem_flags_allowed(flags, &[], &[], opts) {
                *hit = CheckHit::Valid;
            }
            false
        };
        let mut hit = CheckHit::Miss;
        self.words.for_each_added_flags(word, |f| eval(f, &mut hit));
        if hit == CheckHit::Miss {
            self.words.for_each_flags(word, |f| eval(f, &mut hit));
        }
        hit
    }

    #[inline]
    fn edge_byte(word: &str, is_prefix: bool) -> Option<u8> {
        let bytes = word.as_bytes();
        if is_prefix {
            bytes.first().copied()
        } else {
            bytes.last().copied()
        }
    }

    /// Strips `rule` from `word` (checking `FULLSTRIP` and optionally `rule.cond`) and writes the
    /// reconstructed stem into `out`.
    fn strip_rule(
        &self,
        word: &str,
        rule: AffixRule,
        is_prefix: bool,
        check_cond: bool,
        out: &mut String,
    ) -> bool {
        let add = self.aff.rule_add(rule);
        let strip = self.aff.rule_strip(rule);
        let rest = if is_prefix { word.strip_prefix(add) } else { word.strip_suffix(add) };
        let Some(rest) = rest else { return false; };
        if rest.is_empty() && !strip.is_empty() && !self.aff.fullstrip { return false; }
        if check_cond {
            let ok = if is_prefix {
                self.aff.conditions.matches_prefix_parts(rule.cond, strip, rest)
            } else {
                self.aff.conditions.matches_suffix_parts(rule.cond, rest, strip)
            };
            if !ok { return false; }
        }
        out.clear();
        let (first, second) = if is_prefix { (strip, rest) } else { (rest, strip) };
        out.push_str(first);
        out.push_str(second);
        true
    }

    fn check_one_affix(
        &self,
        word: &str,
        is_prefix: bool,
        opts: CheckOpts,
        stem: &mut String,
    ) -> CheckHit {
        let (primary, empty) = self.aff.table(is_prefix).candidates(Self::edge_byte(word, is_prefix));
        for &rule in primary.iter().chain(empty.iter()) {
            let cont = self.words.flags().get(rule.cont_flags);
            if self.aff.is_circumfix(cont) || self.aff.is_needaffix(cont) {
                continue;
            }
            if opts.for_suggest && self.aff.is_nosuggest(cont) {
                continue;
            }
            if !self.strip_rule(word, rule, is_prefix, true, stem) {
                continue;
            }
            let hit = self.match_stem(stem, cont, &[], opts, |sf| contains_flag(sf, rule.flag));
            if hit != CheckHit::Miss {
                return hit;
            }
        }
        CheckHit::Miss
    }

    fn check_pfx_sfx(
        &self,
        word: &str,
        opts: CheckOpts,
        mid: &mut String,
        stem: &mut String,
        budget: &mut usize,
    ) -> CheckHit {
        for outer_is_prefix in [true, false] {
            let inner_is_prefix = !outer_is_prefix;
            let outer_table = self.aff.table(outer_is_prefix);
            let inner_table = self.aff.table(inner_is_prefix);
            let (o_pri, o_emp) = outer_table.candidates(Self::edge_byte(word, outer_is_prefix));
            for &outer in o_pri.iter().chain(o_emp.iter()) {
                if !outer.cross {
                    continue;
                }
                let o_cont = self.words.flags().get(outer.cont_flags);
                if self.aff.is_needaffix(o_cont)
                    || (opts.for_suggest && self.aff.is_nosuggest(o_cont))
                {
                    continue;
                }
                if !self.strip_rule(word, outer, outer_is_prefix, true, mid) {
                    continue;
                }
                let o_cf = self.aff.is_circumfix(o_cont);
                let (i_pri, i_emp) = inner_table.candidates(Self::edge_byte(mid, inner_is_prefix));
                for &inner in i_pri.iter().chain(i_emp.iter()) {
                    if !inner.cross {
                        continue;
                    }
                    if *budget == 0 {
                        return CheckHit::Miss;
                    }
                    *budget -= 1;
                    let i_cont = self.words.flags().get(inner.cont_flags);
                    if o_cf != self.aff.is_circumfix(i_cont)
                        || (opts.for_suggest && self.aff.is_nosuggest(i_cont))
                    {
                        continue;
                    }
                    if !self.strip_rule(mid, inner, inner_is_prefix, true, stem) {
                        continue;
                    }
                    let i_has_o = contains_flag(i_cont, outer.flag);
                    let hit = self.match_stem(stem, i_cont, o_cont, opts, |sf| {
                        contains_flag(sf, inner.flag) && (i_has_o || contains_flag(sf, outer.flag))
                    });
                    if hit != CheckHit::Miss {
                        return hit;
                    }
                }
            }
        }
        CheckHit::Miss
    }

    fn check_same_twofold(
        &self,
        word: &str,
        is_prefix: bool,
        opts: CheckOpts,
        mid: &mut String,
        stem: &mut String,
        budget: &mut usize,
    ) -> CheckHit {
        let table = self.aff.table(is_prefix);
        let (o_pri, o_emp) = table.candidates(Self::edge_byte(word, is_prefix));
        for &outer in o_pri.iter().chain(o_emp.iter()) {
            let o_cont = self.words.flags().get(outer.cont_flags);
            if self.aff.is_circumfix(o_cont) || self.aff.is_needaffix(o_cont) {
                continue;
            }
            if opts.for_suggest && self.aff.is_nosuggest(o_cont) {
                continue;
            }
            if !self.strip_rule(word, outer, is_prefix, true, mid) {
                continue;
            }
            let (i_pri, i_emp) = table.candidates(Self::edge_byte(mid, is_prefix));
            for &inner in i_pri.iter().chain(i_emp.iter()) {
                if *budget == 0 {
                    return CheckHit::Miss;
                }
                *budget -= 1;
                let i_cont = self.words.flags().get(inner.cont_flags);
                if !contains_flag(i_cont, outer.flag) || self.aff.is_circumfix(i_cont) {
                    continue;
                }
                if opts.for_suggest && self.aff.is_nosuggest(i_cont) {
                    continue;
                }
                if !self.strip_rule(mid, inner, is_prefix, true, stem) {
                    continue;
                }
                let hit =
                    self.match_stem(stem, i_cont, o_cont, opts, |sf| contains_flag(sf, inner.flag));
                if hit != CheckHit::Miss {
                    return hit;
                }
            }
        }
        CheckHit::Miss
    }

    fn match_stem(
        &self,
        stem: &str,
        cont_a: &[Flag],
        cont_b: &[Flag],
        opts: CheckOpts,
        linked: impl Fn(&[Flag]) -> bool,
    ) -> CheckHit {
        match self.match_stem_exact(stem, cont_a, cont_b, opts, &linked) {
            CheckHit::Miss if opts.allow_onlyupcase => self.check_onlyupcase(stem, true, |orig| {
                self.match_stem_exact(orig, cont_a, cont_b, opts, &linked)
            }),
            hit => hit,
        }
    }

    fn match_stem_exact(
        &self,
        stem: &str,
        cont_a: &[Flag],
        cont_b: &[Flag],
        opts: CheckOpts,
        linked: &impl Fn(&[Flag]) -> bool,
    ) -> CheckHit {
        let eval = |sflags: &[Flag], hit: &mut CheckHit| {
            if !linked(sflags) {
                return false;
            }
            if self.aff.is_forbidden(sflags)
                || self.aff.is_forbidden(cont_a)
                || self.aff.is_forbidden(cont_b)
            {
                *hit = CheckHit::Forbidden;
                return true;
            }
            if self.stem_flags_allowed(sflags, cont_a, cont_b, opts) {
                *hit = CheckHit::Valid;
            }
            false
        };
        let mut hit = CheckHit::Miss;
        self.words.for_each_added_flags(stem, |f| eval(f, &mut hit));
        if hit == CheckHit::Miss {
            self.words.for_each_flags(stem, |f| eval(f, &mut hit));
        }
        hit
    }

    #[inline]
    fn stem_flags_allowed(
        &self,
        sflags: &[Flag],
        cont_a: &[Flag],
        cont_b: &[Flag],
        opts: CheckOpts,
    ) -> bool {
        if opts.for_suggest && self.aff.is_nosuggest(sflags) {
            return false;
        }
        if opts.reject_keepcase
            && (self.aff.is_keepcase(sflags)
                || self.aff.is_keepcase(cont_a)
                || self.aff.is_keepcase(cont_b))
        {
            return false;
        }
        self.aff.compound_ok_multi(sflags, cont_a, cont_b, opts.compound)
    }

    fn check_compound(
        &self,
        word: &str,
        depth: usize,
        opts: CheckOpts,
        steps: &mut usize,
        stem: &mut String,
        mid: &mut String,
    ) -> bool {
        let min_len = self.aff.compound_min;
        let total_chars = word.chars().count();
        if total_chars < min_len.saturating_mul(2) { return false; }
        let left_pos = if depth == 0 { CompoundPos::Begin } else { CompoundPos::Middle };
        let mut char_idx = 0usize;
        for (byte_idx, _) in word.char_indices() {
            if char_idx >= min_len && total_chars - char_idx >= min_len {
                if *steps == 0 { return false; }
                *steps -= 1;
                let left = &word[..byte_idx];
                let right = &word[byte_idx..];
                let mut part_opts = opts.compound_part(left_pos);
                if self.check_single(left, part_opts, stem, mid) == CheckHit::Valid {
                    part_opts.compound = CompoundPos::End;
                    if self.check_single(right, part_opts, stem, mid) == CheckHit::Valid {
                        return true;
                    }
                    if depth + 2 < MAX_COMPOUND_PARTS
                        && total_chars - char_idx >= min_len.saturating_mul(2)
                        && self.check_compound(right, depth + 1, opts, steps, stem, mid)
                    {
                        return true;
                    }
                }
            }
            char_idx += 1;
        }
        false
    }

    fn check_compound_rules(
        &self,
        word: &str,
        opts: CheckOpts,
        stem: &mut String,
        mid: &mut String,
    ) -> bool {
        let min_len = self.aff.compound_min.max(1);
        let mut char_starts = [0usize; MAX_COMPOUND_RULE_CHARS + 1];
        let mut total_chars = 0usize;
        for (byte_idx, _) in word.char_indices() {
            if total_chars >= MAX_COMPOUND_RULE_CHARS {
                return false;
            }
            char_starts[total_chars] = byte_idx;
            total_chars += 1;
        }
        if total_chars < min_len.saturating_mul(2) {
            return false;
        }
        char_starts[total_chars] = word.len();

        let rules = &self.aff.compound_rules;
        let mut active: Vec<Vec<(u16, u16)>> = vec![Vec::new(); total_chars + 1];
        let mut transitions = MAX_COMPOUND_RULE_TRANSITIONS;
        for r in 0..rules.len() {
            let atoms = rules.rule(r);
            if !atoms.is_empty() {
                if transitions == 0 {
                    break;
                }
                let _ = push_compound_closure(&mut active[0], r as u16, 0, atoms, &mut transitions);
            }
        }

        let mut needed: Vec<Flag> = Vec::new();
        let mut matched: Vec<Flag> = Vec::new();
        let mut steps = MAX_COMPOUND_RULE_STEPS;
        let last_start = total_chars - min_len;

        for i in 0..=last_start {
            if active[i].is_empty() {
                continue;
            }
            needed.clear();
            for &(r, a) in &active[i] {
                if transitions == 0 {
                    return false;
                }
                transitions -= 1;
                let flag = rules.rule(usize::from(r))[usize::from(a)].flag;
                if let Err(pos) = needed.binary_search(&flag) {
                    needed.insert(pos, flag);
                }
            }
            if needed.is_empty() {
                continue;
            }
            for j in (i + min_len)..=total_chars {
                // Require at least two parts so `n*t` cannot match standalone `ONLYINCOMPOUND`
                // entries such as `1th/tc`, and skip split points whose tail is shorter than
                // `min_len`.
                if (i == 0 && j == total_chars)
                    || (j < total_chars && total_chars - j < min_len)
                {
                    continue;
                }
                let piece = &word[char_starts[i]..char_starts[j]];
                if needed.len() >= 2 {
                    if steps == 0 {
                        return false;
                    }
                    steps -= 1;
                    if self.check_single(piece, opts.compound_part(CompoundPos::Any), stem, mid)
                        != CheckHit::Valid
                    {
                        continue;
                    }
                }
                matched.clear();
                for &flag in &needed {
                    if steps == 0 { return false; }
                    steps -= 1;
                    if self.check_single(piece, opts.compound_part(CompoundPos::Rule(flag)), stem, mid)
                        == CheckHit::Valid
                    {
                        matched.push(flag);
                    }
                }
                if matched.is_empty() {
                    continue;
                }
                let (head, tail) = active.split_at_mut(j);
                let src = &head[i];
                let dst = &mut tail[0];
                for &(r, a) in src {
                    if transitions == 0 {
                        return false;
                    }
                    transitions -= 1;
                    let atoms = rules.rule(usize::from(r));
                    let idx = usize::from(a);
                    if !contains_flag(&matched, atoms[idx].flag) {
                        continue;
                    }
                    let next_a = match atoms[idx].quant {
                        CompoundQuant::One | CompoundQuant::ZeroOrOne => idx + 1,
                        CompoundQuant::ZeroOrMore => idx,
                    };
                    if push_compound_closure(dst, r, next_a, atoms, &mut transitions)
                        && j == total_chars
                    {
                        return true;
                    }
                }
            }
        }
        false
    }
}

/// Inserts `(rule_idx, atom_idx)` and all epsilon-reachable non-terminal successors across
/// `ZeroOrOne` and `ZeroOrMore` atoms into sorted `states`. Returns `true` if the rule's terminal
/// position (`atoms.len()`) is reached.
fn push_compound_closure(
    states: &mut Vec<(u16, u16)>,
    rule_idx: u16,
    mut atom_idx: usize,
    atoms: &[CompoundAtom],
    transitions: &mut usize,
) -> bool {
    loop {
        if atom_idx >= atoms.len() {
            return true;
        }
        if *transitions == 0 {
            return false;
        }
        *transitions -= 1;
        let state = (rule_idx, atom_idx as u16);
        if states.last().is_none_or(|&last| state > last) {
            states.push(state);
        } else {
            match states.binary_search(&state) {
                Ok(_) => return false,
                Err(pos) => states.insert(pos, state),
            }
        }
        match atoms[atom_idx].quant {
            CompoundQuant::One => return false,
            CompoundQuant::ZeroOrOne | CompoundQuant::ZeroOrMore => atom_idx += 1,
        }
    }
}
