//! `El::text_case`, `El::text_case_range`, and static-text `El::conceal` / `El::replace_range`:
//! draw a projected copy of a string while byte ranges (spans, links, highlights) and tools
//! keep the authored UTF-8 one.

/// How `El::text_case` and `El::text_case_range` draw a text's letters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextCase {
    /// Capitals, by `str::to_uppercase`: "Straße" draws "STRASSE".
    Uppercase,
    /// Lower case, by `str::to_lowercase` (a word-final "Σ" draws "ς").
    Lowercase,
}

/// The authored string behind a display-projected one, and where each of its pieces landed.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Source {
    pub text: String,
    /// `(source byte, shown byte)` at each source character's or atomic transform's start, then
    /// both lengths.
    ///
    /// Source bytes are strictly increasing. Shown bytes are monotonically non-decreasing; a
    /// concealed span `[s_lo, s_hi)` collapsed at shown byte `d` appears as two consecutive
    /// entries `(s_lo, d), (s_hi, d)`. Adjacent concealed spans are merged so no three entries
    /// share a shown byte.
    bounds: Vec<(u32, u32)>,
    /// True when at least one non-empty authored byte range collapsed to zero shown bytes.
    has_concealed: bool,
}

struct ProjectionOut {
    shown: String,
    bounds: Vec<(u32, u32)>,
    at: u32,
}

#[inline]
fn char_cased_len(c: char, case: TextCase) -> usize {
    if c.is_ascii() {
        return 1;
    }
    match case {
        TextCase::Uppercase => c.to_uppercase().map(char::len_utf8).sum(),
        TextCase::Lowercase => c.to_lowercase().map(char::len_utf8).sum(),
    }
}

fn push_cased_run(text: &str, a: usize, b: usize, case: Option<TextCase>, out: &mut ProjectionOut) {
    let slice = &text[a..b];
    if slice.is_ascii() {
        let start = out.shown.len();
        out.shown.push_str(slice);
        if let Some(case) = case {
            match case {
                TextCase::Uppercase => out.shown[start..].make_ascii_uppercase(),
                TextCase::Lowercase => out.shown[start..].make_ascii_lowercase(),
            }
        }
        let base_src = a as u32;
        let base_shown = out.at;
        out.bounds.extend((0..slice.len() as u32).map(|i| (base_src + i, base_shown + i)));
        out.at += slice.len() as u32;
        return;
    }
    match case {
        None => {
            for (rel, c) in slice.char_indices() {
                out.bounds.push(((a + rel) as u32, out.at));
                out.at += c.len_utf8() as u32;
            }
            out.shown.push_str(slice);
        }
        Some(TextCase::Uppercase) => {
            for (rel, c) in slice.char_indices() {
                out.bounds.push(((a + rel) as u32, out.at));
                if c.is_ascii() {
                    out.shown.push(c.to_ascii_uppercase());
                    out.at += 1;
                } else {
                    let before = out.shown.len();
                    for uc in c.to_uppercase() {
                        out.shown.push(uc);
                    }
                    out.at += (out.shown.len() - before) as u32;
                }
            }
        }
        Some(TextCase::Lowercase) => {
            let cased = slice.to_lowercase();
            let start_at = out.at;
            for (rel, c) in slice.char_indices() {
                out.bounds.push(((a + rel) as u32, out.at));
                // Per-character lengths add up to the whole slice's: the one contextual mapping,
                // final sigma, swaps σ for ς, both two bytes.
                out.at += char_cased_len(c, TextCase::Lowercase) as u32;
            }
            debug_assert_eq!((out.at - start_at) as usize, cased.len());
            out.shown.push_str(&cased);
        }
    }
}

fn push_cased_gap(
    text: &str,
    gap_start: usize,
    gap_end: usize,
    default_case: Option<TextCase>,
    case_ranges: &[(usize, usize, TextCase)],
    out: &mut ProjectionOut,
) {
    if case_ranges.is_empty() {
        push_cased_run(text, gap_start, gap_end, default_case, out);
        return;
    }
    let has_interior_cut = case_ranges
        .iter()
        .any(|&(s, e, _)| (s > gap_start && s < gap_end) || (e > gap_start && e < gap_end));
    if !has_interior_cut {
        let eff = case_ranges
            .iter()
            .rev()
            .find(|&&(s, e, _)| s <= gap_start && gap_end <= e)
            .map(|&(_, _, c)| c)
            .or(default_case);
        push_cased_run(text, gap_start, gap_end, eff, out);
        return;
    }
    let mut cuts = vec![gap_start, gap_end];
    for &(s, e, _) in case_ranges {
        if s > gap_start && s < gap_end {
            cuts.push(s);
        }
        if e > gap_start && e < gap_end {
            cuts.push(e);
        }
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut run: Option<(usize, usize, Option<TextCase>)> = None;
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let eff = case_ranges
            .iter()
            .rev()
            .find(|&&(s, e, _)| s <= a && b <= e)
            .map(|&(_, _, c)| c)
            .or(default_case);
        if let Some((_, ref mut re, rc)) = run
            && rc == eff
        {
            *re = b;
        } else {
            if let Some((ra, rb, rc)) = run {
                push_cased_run(text, ra, rb, rc, out);
            }
            run = Some((a, b, eff));
        }
    }
    if let Some((ra, rb, rc)) = run {
        push_cased_run(text, ra, rb, rc, out);
    }
}

fn push_merged_active<'a>(
    out: &mut Vec<(usize, usize, &'a str)>,
    a: usize,
    b: usize,
    rep: &'a str,
) {
    if rep.is_empty()
        && let Some(prev) = out.last_mut()
        && prev.2.is_empty()
        && a <= prev.1
    {
        prev.1 = prev.1.max(b);
    } else {
        out.push((a, b, rep));
    }
}

/// Merge `concealed` and `replacements` into sorted, disjoint `(start, end, display_str)` spans
/// clamped to UTF-8 char boundaries of `text`. Concealed ranges take precedence over overlapping
/// replacements, adjacent zero-width spans merge, and touching non-empty replacements stay
/// distinct atomic units (matching `TextEdit::active_transforms`).
fn merge_active_transforms<'a>(
    text: &str,
    concealed: &[(u32, u32)],
    replacements: &'a [(u32, u32, String)],
) -> Vec<(usize, usize, &'a str)> {
    if concealed.is_empty() && replacements.is_empty() {
        return Vec::new();
    }
    let len = text.len();
    let mut canon_c: Vec<(usize, usize)> = concealed
        .iter()
        .filter_map(|&(s, e)| {
            let s = text.floor_char_boundary((s as usize).min(len));
            let e = text.floor_char_boundary((e as usize).min(len));
            (s < e).then_some((s, e))
        })
        .collect();
    if canon_c.len() > 1 {
        canon_c.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(canon_c.len());
        for (s, e) in canon_c {
            if let Some(last) = merged.last_mut()
                && s <= last.1
            {
                last.1 = last.1.max(e);
            } else {
                merged.push((s, e));
            }
        }
        canon_c = merged;
    }

    // (start, end, index into `replacements`): the unique index breaks equal-range ties in input
    // order, so the first-wins dedup below stays exact under an unstable sort with no scratch.
    let mut canon_r: Vec<(usize, usize, usize)> = replacements
        .iter()
        .enumerate()
        .filter_map(|(i, (s, e, _))| {
            let s = text.floor_char_boundary((*s as usize).min(len));
            let e = text.floor_char_boundary((*e as usize).min(len));
            (s < e).then_some((s, e, i))
        })
        .collect();
    if canon_r.len() > 1 {
        canon_r.sort_unstable();
        let mut prev_end = 0usize;
        let mut first = true;
        canon_r.retain(|&(s, e, _)| {
            if !first && s < prev_end {
                false
            } else {
                first = false;
                prev_end = e;
                true
            }
        });
    }

    let mut out: Vec<(usize, usize, &'a str)> = Vec::with_capacity(canon_c.len() + canon_r.len());
    let (mut ci, mut ri) = (0usize, 0usize);
    while ci < canon_c.len() && ri < canon_r.len() {
        let (cs, ce) = canon_c[ci];
        let (rs, re, rep) = canon_r[ri];
        if ce <= rs {
            push_merged_active(&mut out, cs, ce, "");
            ci += 1;
        } else if re <= cs {
            push_merged_active(&mut out, rs, re, &replacements[rep].2);
            ri += 1;
        } else {
            // `r` overlaps `c`; concealed takes precedence.
            ri += 1;
        }
    }
    for &(cs, ce) in &canon_c[ci..] {
        push_merged_active(&mut out, cs, ce, "");
    }
    for &(rs, re, rep) in &canon_r[ri..] {
        push_merged_active(&mut out, rs, re, &replacements[rep].2);
    }
    out
}

impl Source {
    /// The cased string to draw, and the source that maps back to `text`.
    pub fn new(case: TextCase, text: String) -> (String, Source) {
        if text.is_ascii() {
            let shown = match case {
                TextCase::Uppercase => text.to_ascii_uppercase(),
                TextCase::Lowercase => text.to_ascii_lowercase(),
            };
            let bounds: Vec<(u32, u32)> = (0..=text.len() as u32).map(|i| (i, i)).collect();
            return (shown, Source { text, bounds, has_concealed: false });
        }
        let shown = match case {
            TextCase::Uppercase => text.to_uppercase(),
            TextCase::Lowercase => text.to_lowercase(),
        };
        let mut bounds = Vec::with_capacity(text.len() + 1);
        let mut at = 0u32;
        for (i, c) in text.char_indices() {
            bounds.push((i as u32, at));
            at += char_cased_len(c, case) as u32;
        }
        debug_assert_eq!(at as usize, shown.len());
        bounds.push((text.len() as u32, shown.len() as u32));
        (shown, Source { text, bounds, has_concealed: false })
    }

    /// Build a display-projected copy of `text` combining optional whole-element casing
    /// (`default_case`), per-range casing overrides (`case_ranges`, later entries win over
    /// earlier ones and override `default_case`), concealed byte ranges (`concealed`, zero shown
    /// width, taking precedence over overlapping replacements), and literal replacement spans
    /// (`replacements`; empty replacements behave as concealed).
    pub fn project(
        text: String,
        default_case: Option<TextCase>,
        case_ranges: &[(u32, u32, TextCase)],
        concealed: &[(u32, u32)],
        replacements: &[(u32, u32, String)],
    ) -> (String, Source) {
        if case_ranges.is_empty()
            && concealed.is_empty()
            && replacements.is_empty()
            && let Some(case) = default_case
        {
            return Self::new(case, text);
        }
        let len = text.len();
        let active = merge_active_transforms(&text, concealed, replacements);
        let has_concealed = active.iter().any(|(_, _, rep)| rep.is_empty());
        let valid_cases: Vec<(usize, usize, TextCase)> = case_ranges
            .iter()
            .filter_map(|&(s, e, c)| {
                let s = (s as usize).min(len);
                let e = (e as usize).min(len);
                (s < e && text.is_char_boundary(s) && text.is_char_boundary(e)).then_some((s, e, c))
            })
            .collect();
        let mut out = ProjectionOut {
            shown: String::with_capacity(len),
            bounds: Vec::with_capacity(len + 1),
            at: 0,
        };
        let mut cursor = 0usize;
        for (a, b, rep) in active {
            if cursor < a {
                push_cased_gap(&text, cursor, a, default_case, &valid_cases, &mut out);
            }
            out.bounds.push((a as u32, out.at));
            if !rep.is_empty() {
                out.shown.push_str(rep);
                out.at += rep.len() as u32;
            }
            cursor = b;
        }
        if cursor < len {
            push_cased_gap(&text, cursor, len, default_case, &valid_cases, &mut out);
        }
        debug_assert_eq!(out.at as usize, out.shown.len());
        out.bounds.push((len as u32, out.shown.len() as u32));
        (out.shown, Source { text, bounds: out.bounds, has_concealed })
    }

    /// Clamp `ranges` to UTF-8 char boundaries of `text`, drop empty/inverted entries, sort, and
    /// merge overlapping or touching ranges.
    pub fn canonicalize_concealed(
        text: &str,
        ranges: impl IntoIterator<Item = std::ops::Range<usize>>,
    ) -> Vec<(u32, u32)> {
        let len = text.len();
        let mut out: Vec<(u32, u32)> = ranges
            .into_iter()
            .filter_map(|r| {
                let s = text.floor_char_boundary(r.start.min(len));
                let e = text.floor_char_boundary(r.end.min(len));
                (s < e).then_some((s as u32, e as u32))
            })
            .collect();
        if out.len() <= 1 {
            return out;
        }
        out.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(out.len());
        for (s, e) in out {
            if let Some(last) = merged.last_mut()
                && s <= last.1
            {
                last.1 = last.1.max(e);
            } else {
                merged.push((s, e));
            }
        }
        merged
    }

    /// Clamp replacement `ranges` to UTF-8 char boundaries of `text`, drop empty/inverted entries,
    /// sort stably by `(start, end)`, and drop overlapping later entries while keeping touching
    /// non-overlapping entries distinct.
    pub fn canonicalize_replacements<S: Into<String>>(
        text: &str,
        replacements: impl IntoIterator<Item = (std::ops::Range<usize>, S)>,
    ) -> Vec<(u32, u32, String)> {
        let len = text.len();
        let mut out: Vec<(u32, u32, String)> = replacements
            .into_iter()
            .filter_map(|(r, rep)| {
                let s = text.floor_char_boundary(r.start.min(len));
                let e = text.floor_char_boundary(r.end.min(len));
                (s < e).then(|| (s as u32, e as u32, rep.into()))
            })
            .collect();
        Self::sort_dedup_replacements(&mut out);
        out
    }

    /// Sort valid replacement entries stably by `(start, end)` and drop overlapping later entries
    /// while keeping touching non-overlapping entries distinct.
    pub fn sort_dedup_replacements(reps: &mut Vec<(u32, u32, String)>) {
        if reps.len() <= 1 {
            return;
        }
        // Stable on purpose: equal ranges keep input order so the first one wins. Already-sorted
        // input skips the sort and its merge scratch.
        if !reps.is_sorted_by_key(|(s, e, _)| (*s, *e)) {
            reps.sort_by_key(|(s, e, _)| (*s, *e));
        }
        let mut prev_end = 0u32;
        let mut first = true;
        reps.retain(|(s, e, _)| {
            if !first && *s < prev_end {
                false
            } else {
                first = false;
                prev_end = *e;
                true
            }
        });
    }

    /// Whether at least one non-empty source range collapsed to zero shown bytes.
    #[inline]
    pub const fn has_concealed(&self) -> bool {
        self.has_concealed
    }

    /// Byte length of the projected shown string.
    #[inline]
    pub fn shown_len(&self) -> u32 {
        self.bounds.last().map_or(0, |b| b.1)
    }

    /// The shown byte where source byte `b` starts. A byte inside a character or atomic
    /// replacement rounds down to its start, or up to its end with `up` (for range ends).
    pub fn shown(&self, b: u32, up: bool) -> u32 {
        let i = if up { self.bounds.partition_point(|&(s, _)| s < b) } else { self.bounds.partition_point(|&(s, _)| s <= b).saturating_sub(1) };
        self.bounds.get(i).map_or(self.shown_len(), |b| b.1)
    }

    /// The source byte of the character drawn at shown byte `b`, or the next one with `up`.
    ///
    /// At `b == 0` with `!up`, returns `0` so ranges starting at the beginning include any
    /// leading concealed bytes. At `b >= shown_len()` with `up`, returns `self.text.len()` so
    /// ranges ending at the end include any trailing concealed bytes (such as a suppressed
    /// trailing `\n`). At an interior concealed boundary (`0 < b < shown_len()`), `!up` starts
    /// after the hidden span and `up` stops before it, so selecting or labelling a single run
    /// beside hidden markers keeps its own words while any range crossing the boundary preserves
    /// the hidden bytes verbatim.
    pub fn source(&self, b: u32, up: bool) -> u32 {
        if !up && b == 0 {
            return 0;
        }
        if up && b >= self.shown_len() {
            return self.text.len() as u32;
        }
        let i = if up { self.bounds.partition_point(|&(_, s)| s < b) } else { self.bounds.partition_point(|&(_, s)| s <= b).saturating_sub(1) };
        self.bounds.get(i).map_or(self.text.len() as u32, |b| b.0)
    }

    /// Map a shown byte range `start..end` to its authored byte range in `self.text`.
    /// Returns `None` when `start > end`.
    #[inline]
    pub fn source_range(&self, start: u32, end: u32) -> Option<(u32, u32)> {
        if start > end {
            return None;
        }
        let a = self.source(start, false);
        let b = self.source(end, true);
        // An empty slice at an interior concealed boundary rounds `start` past the hidden span
        // and `end` before it; collapse to an empty authored range rather than inverting.
        if a > b { Some((b, b)) } else { Some((a, b)) }
    }

    /// Map a shown byte range `start..end` to its authored byte range without expanding
    /// `start == 0` across leading concealed bytes or `end >= shown_len()` across trailing
    /// concealed bytes.
    ///
    /// Interior concealed spans crossed strictly inside `start..end` stay included, while
    /// leading/trailing concealed bytes (such as a suppressed trailing `\n`) stay outside
    /// inline annotation labels like links and highlights. Returns `None` when `start > end`.
    #[inline]
    pub fn inner_source_range(&self, start: u32, end: u32) -> Option<(u32, u32)> {
        if start > end {
            return None;
        }
        let end = end.min(self.shown_len());
        let start = start.min(end);
        let a_idx = self.bounds.partition_point(|&(_, s)| s <= start).saturating_sub(1);
        let b_idx = self.bounds.partition_point(|&(_, s)| s < end);
        let a = self.bounds.get(a_idx).map_or(self.text.len() as u32, |b| b.0);
        let b = self.bounds.get(b_idx).map_or(self.text.len() as u32, |b| b.0);
        if a > b { Some((b, b)) } else { Some((a, b)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expanding_capitals_map_both_ways() {
        let (shown, source) = Source::new(TextCase::Uppercase, "aß b".into());
        assert_eq!(shown, "ASS B");
        assert_eq!(source.shown(1, false), 1, "ß starts where SS starts");
        assert_eq!(source.shown(3, false), 3, "the space follows SS");
        assert_eq!(source.shown(2, false), 1, "inside ß rounds down");
        assert_eq!(source.shown(2, true), 3, "and up for a range end");
        assert_eq!(source.shown(5, false), 5);
        assert_eq!(source.source(2, false), 1, "the second S is still ß");
        assert_eq!(source.source(2, true), 3);
        assert_eq!(source.source(4, false), 4);
        assert_eq!(source.source(5, false), 5);
    }

    #[test]
    fn lower_case_keeps_final_sigma() {
        let (shown, source) = Source::new(TextCase::Lowercase, "ΟΔΟΣ Ω".into());
        assert_eq!(shown, "οδος ω");
        assert_eq!(source.shown(8, false), 8);
    }

    #[test]
    fn per_range_casing_handles_length_changes_overrides_and_final_sigma() {
        let (shown, src) = Source::project(
            "hi İ ﬁle ΟΔΟΣ".into(),
            None,
            &[
                (3, 5, TextCase::Lowercase),   // İ (2 bytes) -> i\u{307} (3 bytes)
                (6, 9, TextCase::Uppercase),   // ﬁ (3 bytes) -> FI (2 bytes)
                (12, 16, TextCase::Lowercase), // ΟΔ (touching ΟΣ below -> merged for final sigma)
                (16, 20, TextCase::Lowercase), // ΟΣ
            ],
            &[],
            &[],
        );
        assert_eq!(shown, "hi i\u{307} FIle οδος");
        assert!(!src.has_concealed());
        assert_eq!(src.shown(5, false), 6);
        assert_eq!(src.shown(6, false), 7);
        assert_eq!(src.shown(9, true), 9);
        assert_eq!(src.source_range(0, shown.len() as u32), Some((0, src.text.len() as u32)));
        assert_eq!(src.source_range(7, 8), Some((6, 9)), "half of FI maps back to whole ligature");

        // Later overlapping range wins and overrides whole-element default_case.
        let (shown2, _) = Source::project(
            "Hello World!".into(),
            Some(TextCase::Uppercase),
            &[(0, 11, TextCase::Lowercase), (6, 11, TextCase::Uppercase)],
            &[],
            &[],
        );
        assert_eq!(shown2, "hello WORLD!");
    }

    #[test]
    fn conceal_leading_interior_trailing_and_whole_string_map_cleanly() {
        // Trailing newline suppression: selecting to the end preserves `\n`.
        let (shown, src) = Source::project("hello\n".into(), None, &[], &[(5, 6)], &[]);
        assert_eq!(shown, "hello");
        assert!(src.has_concealed());
        assert_eq!(src.source_range(0, 5), Some((0, 6)));
        assert_eq!(src.source_range(0, 3), Some((0, 3)));
        assert_eq!(src.source_range(3, 5), Some((3, 6)));
        assert_eq!(src.inner_source_range(3, 5), Some((3, 5)));
        assert_eq!(src.shown(5, false), 5);
        assert_eq!(src.shown(6, true), 5);

        // Leading conceal: selecting from 0 includes leading hidden bytes.
        let (shown, src) = Source::project("**hello".into(), None, &[], &[(0, 2)], &[]);
        assert_eq!(shown, "hello");
        assert_eq!(src.source_range(0, 5), Some((0, 7)));
        assert_eq!(src.inner_source_range(0, 5), Some((2, 7)));
        assert_eq!(src.source_range(2, 5), Some((4, 7)));

        // Interior conceal: adjacent slices stay clean; crossing slice preserves hidden bytes;
        // empty slice at interior boundary never inverts.
        let (shown, src) = Source::project("a**b".into(), None, &[], &[(1, 3)], &[]);
        assert_eq!(shown, "ab");
        assert_eq!(src.source_range(0, 1), Some((0, 1)));
        assert_eq!(src.source_range(1, 2), Some((3, 4)));
        assert_eq!(src.source_range(0, 2), Some((0, 4)));
        assert_eq!(src.source_range(1, 1), Some((1, 1)));

        // Adjacent concealed ranges + empty replacement merge without duplicate bounds.
        let (shown, src) = Source::project(
            "a123b".into(),
            None,
            &[],
            &[(1, 2)],
            &[(2, 4, String::new())],
        );
        assert_eq!(shown, "ab");
        assert!(src.has_concealed());
        assert_eq!(src.source_range(0, 2), Some((0, 5)));
        assert_eq!(src.source_range(0, 1), Some((0, 1)));
        assert_eq!(src.source_range(1, 2), Some((4, 5)));

        // Whole string concealed.
        let (shown, src) = Source::project("\n".into(), None, &[], &[(0, 1)], &[]);
        assert_eq!(shown, "");
        assert_eq!(src.source_range(0, 0), Some((0, 1)));
    }

    #[test]
    fn replacements_stay_literal_atomic_and_yield_to_overlapping_conceal() {
        let (shown, src) = Source::project(
            "hello -> world".into(),
            Some(TextCase::Uppercase),
            &[],
            &[(9, 14)],
            &[(6, 8, "→".into()), (10, 12, "IGNORED".into())],
        );
        assert_eq!(shown, "HELLO → ");
        assert_eq!(src.shown(6, false), 6);
        assert_eq!(src.shown(8, true), 9);
        assert_eq!(src.source_range(6, 9), Some((6, 8)));
        assert_eq!(src.source_range(0, shown.len() as u32), Some((0, 14)));
    }
}
