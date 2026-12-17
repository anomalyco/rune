//! UAX #29 extended grapheme cluster and word segmentation helpers with an optional hook
//! for OS/browser complex-script dictionary word boundaries.

use std::sync::OnceLock;

#[doc(hidden)]
pub use rune_unicode::{
    GraphemeIndices, Graphemes, WordBoundIndices, ceil_grapheme_boundary, floor_grapheme_boundary,
    grapheme_indices, graphemes, next_grapheme_boundary, prev_grapheme_boundary,
    split_word_bound_indices,
};

static WORDS_HOOK: OnceLock<fn(&str) -> Vec<usize>> = OnceLock::new();

/// Registers the platform dictionary-backed [`words`] implementation.
#[doc(hidden)]
pub fn register_words_hook(hook: fn(&str) -> Vec<usize>) {
    let _ = WORDS_HOOK.set(hook);
}

/// Where each of `text`'s words ends, in order, ending at `text.len()` (empty for `""`), using
/// the registered platform dictionary hook or `rune-unicode`'s UAX #29 rule-based fallback.
pub fn words(text: &str) -> Vec<usize> {
    if let Some(hook) = WORDS_HOOK.get() {
        return hook(text);
    }
    rune_unicode::word_break_boundaries(text)
        .filter(|&b| b > 0)
        .collect()
}

/// Applies Chromium's word-end tailoring to precomputed raw word end offsets: `.` and `:` split
/// letters (`foo.bar`, `a:b`), while `.` between digits (`1.5`, `1,000.50`) and apostrophes
/// (`can't`) still join.
#[doc(hidden)]
pub fn tailor_word_ends(text: &str, raw_ends: &[usize]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut start = 0;
    for &end in raw_ends {
        for (i, c) in text[start..end]
            .char_indices()
            .filter(|&(i, c)| i > 0 && splits(c))
        {
            let at = start + i;
            let next = at + c.len_utf8();
            let digits = text[..at].chars().next_back().is_some_and(char::is_numeric)
                && text[next..].chars().next().is_some_and(char::is_numeric);
            if full_stop(c) && digits {
                continue;
            }
            out.push(at);
            out.push(next);
        }
        out.push(end);
        start = end;
    }
    out.dedup();
    out
}

/// Word ends of [`words`] with Chromium's tailoring: `.` and `:` split letters (`foo.bar`, `a:b`),
/// while `.` between digits (`1.5`, `1,000.50`) and apostrophes (`can't`) still join.
pub fn word_ends(text: &str) -> Vec<usize> {
    let raw = words(text);
    tailor_word_ends(text, &raw)
}

/// Full stop or colon (`MidNumLet`/`MidLetter`) split by Chromium; apostrophes and `·` stay joined.
fn splits(c: char) -> bool {
    full_stop(c) || matches!(c, ':' | '\u{FE13}' | '\u{FE55}' | '\u{FF1A}')
}

fn full_stop(c: char) -> bool {
    matches!(c, '.' | '\u{2024}' | '\u{FE52}' | '\u{FF0E}')
}

/// Non-complex-script word starts strictly inside `words` below `256` bytes, for waiting ASCII
/// accessibility text runs (`a11y::text`).
#[doc(hidden)]
pub fn non_complex_word_starts(words: &str, max_byte: usize) -> Vec<u8> {
    rune_unicode::word_break_boundaries(words)
        .filter(|&w| w > 0 && w < max_byte && w < 256)
        .map(|w| w as u8)
        .collect()
}

/// Word start character indices (indices into `lengths`, `< 256`) for `text`, where `lengths`
/// partitions `text` into UTF-8 chunks summing to `text.len()`.
#[doc(hidden)]
pub fn word_starts_for_lengths(text: &str, lengths: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut byte_pos = 0usize;
    let mut char_idx = 0usize;
    for w in rune_unicode::word_break_boundaries(text) {
        if w == 0 || w >= text.len() {
            continue;
        }
        while char_idx < lengths.len() && byte_pos < w {
            byte_pos += usize::from(lengths[char_idx]);
            char_idx += 1;
        }
        if char_idx >= 256 {
            break;
        }
        if byte_pos == w && char_idx < lengths.len() {
            out.push(char_idx as u8);
        }
    }
    out
}
