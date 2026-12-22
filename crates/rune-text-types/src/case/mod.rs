//! `El::text_case`, `El::text_case_range`, and static-text `El::conceal` / `El::replace_range`:
//! draw a projected copy of a string while byte ranges (spans, links, highlights) and tools
//! keep the authored UTF-8 one.

mod project;

use project::{ProjectionOut, char_cased_len, fold_hard_line_breaks, merge_active_transforms, push_cased_gap};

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
        Self::project_with(text, default_case, case_ranges, concealed, replacements, false)
    }

    /// Whether `c` is a Unicode mandatory line break scalar.
    #[inline]
    pub const fn is_hard_line_break(c: char) -> bool {
        matches!(c, '\n' | '\x0B' | '\x0C' | '\r' | '\u{0085}' | '\u{2028}' | '\u{2029}')
    }

    /// Whether `s` contains any Unicode mandatory line break scalar, using a SWAR printable-ASCII
    /// fast path backed by an outlined exact UTF-8 byte scan.
    #[cfg_attr(not(target_arch = "wasm32"), inline)]
    pub fn contains_hard_line_break(s: &str) -> bool {
        Self::contains_hard_line_break_bytes(s.as_bytes())
    }

    /// Whether UTF-8 `bytes` contain any Unicode mandatory line break scalar, without requiring
    /// callers holding validated inline byte buffers to re-run `str::from_utf8`.
    #[cfg_attr(not(target_arch = "wasm32"), inline)]
    #[doc(hidden)]
    pub fn contains_hard_line_break_bytes(bytes: &[u8]) -> bool {
        // For every lane `b`: `(b | (b - 0x20)) & 0x80 == 0` iff `0x20 <= b <= 0x7F`.
        // The lowest offending lane never receives a borrow from lower printable-ASCII lanes,
        // so `(w | w.wrapping_sub(LO)) & HI != 0` iff at least one byte is `< 0x20` or `>= 0x80`.
        const LO64: u64 = 0x2020_2020_2020_2020;
        const HI64: u64 = 0x8080_8080_8080_8080;
        const LO32: u32 = 0x2020_2020;
        const HI32: u32 = 0x8080_8080;
        if bytes.len() >= 8 {
            let mut chunks = bytes.chunks_exact(8);
            let mut offset = 0usize;
            for chunk in &mut chunks {
                let w = u64::from_ne_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                ]);
                if (w | w.wrapping_sub(LO64)) & HI64 != 0 {
                    return contains_hard_line_break_slow(bytes, offset);
                }
                offset += 8;
            }
            if !chunks.remainder().is_empty()
                && let Some(tail) = bytes.last_chunk::<8>()
            {
                let w = u64::from_ne_bytes(*tail);
                if (w | w.wrapping_sub(LO64)) & HI64 != 0 {
                    return contains_hard_line_break_slow(bytes, offset);
                }
            }
            return false;
        }
        if let (Some(head), Some(tail)) = (bytes.first_chunk::<4>(), bytes.last_chunk::<4>()) {
            let w0 = u32::from_ne_bytes(*head);
            let w1 = u32::from_ne_bytes(*tail);
            if ((w0 | w0.wrapping_sub(LO32)) | (w1 | w1.wrapping_sub(LO32))) & HI32 != 0 {
                return contains_hard_line_break_slow(bytes, 0);
            }
            return false;
        }
        for (i, &b) in bytes.iter().enumerate() {
            if b.wrapping_sub(0x20) >= 0x60 {
                return contains_hard_line_break_slow(bytes, i);
            }
        }
        false
    }

    /// Like [`Self::project`], also collapsing maximal hard line break runs in untransformed gaps
    /// when `collapse_hard_breaks` is `true` (`" "` between visible content; `""` at leading or
    /// trailing edges and in all-break strings).
    pub fn project_with(
        text: String,
        default_case: Option<TextCase>,
        case_ranges: &[(u32, u32, TextCase)],
        concealed: &[(u32, u32)],
        replacements: &[(u32, u32, String)],
        collapse_hard_breaks: bool,
    ) -> (String, Source) {
        let fold_breaks = collapse_hard_breaks && Self::contains_hard_line_break(&text);
        if !fold_breaks
            && case_ranges.is_empty()
            && concealed.is_empty()
            && replacements.is_empty()
            && let Some(case) = default_case
        {
            return Self::new(case, text);
        }
        let len = text.len();
        let mut active = merge_active_transforms(&text, concealed, replacements);
        if fold_breaks {
            active = fold_hard_line_breaks(&text, active);
        }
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
        rune_core::sort::sort_u32_pairs(&mut out);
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
            rune_core::sort::sort_by_u64_key_stable(reps, |&(s, e, _)| (u64::from(s) << 32) | u64::from(e));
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

#[cold]
#[inline(never)]
fn contains_hard_line_break_slow(bytes: &[u8], mut i: usize) -> bool {
    while i < bytes.len() {
        match bytes[i] {
            b'\n'..=b'\r' => return true,
            0xC2 if i + 1 < bytes.len() && bytes[i + 1] == 0x85 => return true,
            0xE2 if i + 2 < bytes.len()
                && bytes[i + 1] == 0x80
                && matches!(bytes[i + 2], 0xA8 | 0xA9) =>
            {
                return true;
            }
            _ => i += 1,
        }
    }
    false
}

#[cfg(test)]
mod tests;
