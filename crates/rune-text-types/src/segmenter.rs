//! UAX #29 extended grapheme cluster and word segmentation helpers with an optional hook
//! for OS/browser complex-script dictionary word boundaries.

use std::sync::OnceLock;

#[doc(hidden)]
pub use rune_unicode::{
    GeneralCategory, GraphemeIndices, Graphemes, WordBoundIndices, ceil_grapheme_boundary,
    floor_grapheme_boundary, general_category, grapheme_indices, graphemes, next_grapheme_boundary,
    prev_grapheme_boundary, split_word_bound_indices,
};

static WORDS_HOOK: OnceLock<fn(&str) -> Vec<usize>> = OnceLock::new();

/// Registers the platform dictionary-backed [`words`] implementation.
#[doc(hidden)]
pub fn register_words_hook(hook: fn(&str) -> Vec<usize>) {
    WORDS_HOOK.set(hook).ok();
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

/// Whether UAX #29 word-bound segment `seg` contains at least one character other than whitespace
/// and Unicode `Word_Break=Format` characters (such as BiDi isolates).
#[doc(hidden)]
#[inline]
pub fn is_word_segment(seg: &str) -> bool {
    let mut ascii_only = true;
    for &b in seg.as_bytes() {
        if b >= 0x80 {
            ascii_only = false;
        } else if !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
            return true;
        }
    }
    if ascii_only {
        return false;
    }
    seg.chars()
        .any(|c| !c.is_whitespace() && rune_unicode::word_break(c) != rune_unicode::WordBreak::Format)
}

/// Non-complex-script word starts strictly inside `words` below `256` bytes, for waiting ASCII
/// accessibility text runs (`a11y::text`), skipping whitespace-only segments.
#[doc(hidden)]
pub fn non_complex_word_starts(words: &str, max_byte: usize) -> Vec<u8> {
    rune_unicode::split_word_bound_indices(words)
        .filter(|&(w, seg)| w > 0 && w < max_byte && w < 256 && is_word_segment(seg))
        .map(|(w, _)| w as u8)
        .collect()
}

/// Word start character indices (indices into `lengths`, `< 256`) for `text`, where `lengths`
/// partitions `text` into UTF-8 chunks summing to `text.len()`, skipping whitespace-only segments.
#[doc(hidden)]
pub fn word_starts_for_lengths(text: &str, lengths: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut byte_pos = 0usize;
    let mut char_idx = 0usize;
    for (w, seg) in rune_unicode::split_word_bound_indices(text) {
        if w == 0 || w >= text.len() || !is_word_segment(seg) {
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

/// Default non-ASCII-space byte radius on each side of a cursor or click for [`word_window`].
#[doc(hidden)]
pub const WORD_WINDOW_HALF: usize = 256;

/// Whether contiguous `b' '` run `bytes[sp_start..sp_end]` sits strictly between two printable
/// non-space ASCII bytes (`0x21..=0x7e`, rejecting VT `0x0b`, all ASCII whitespace, and control
/// bytes / DEL `0x7f`). Cutting at an outer edge of such a run never splits a `WSegSpace` run
/// (UAX #29 WB3d) and cannot be crossed by WB4 combining marks/format/ZWJ, WB6/7/11/12, WB15/16
/// `Regional_Indicator` parity, `tailor_word_ends` digit-`.` joins, whitespace coalescing, or
/// dictionary segmenters.
#[inline]
fn is_safe_space_run(bytes: &[u8], sp_start: usize, sp_end: usize) -> bool {
    sp_start > 0
        && sp_end < bytes.len()
        && bytes[sp_start - 1].is_ascii_graphic()
        && bytes[sp_end].is_ascii_graphic()
}

/// Returns a safe UTF-8 subslice `(start, end)` of `line` covering `at` with at least `half`
/// non-ASCII-space bytes on each side whenever a safe cut exists, falling back directly to `0` /
/// `line.len()` when none does.
///
/// Cuts land only at `0`, `line.len()`, or the outer edge of a `b' '` run strictly between
/// visible ASCII bytes (never inside a `b' '` run). Counting `half` across non-space bytes skips
/// arbitrarily long ASCII space runs in one window so callers segment a line once.
#[doc(hidden)]
pub fn word_window(line: &str, at: usize, half: usize) -> (usize, usize) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    if len == 0 {
        return (0, 0);
    }
    let at = line.floor_char_boundary(at.min(len));

    let mut left = at;
    let mut non_space = 0usize;
    let mut win_start = 0usize;
    while left > 0 {
        if bytes[left - 1] == b' ' {
            let sp_end = left;
            while left > 0 && bytes[left - 1] == b' ' {
                left -= 1;
            }
            if non_space >= half && sp_end < at && is_safe_space_run(bytes, left, sp_end) {
                win_start = sp_end;
                break;
            }
        } else {
            left -= 1;
            non_space += 1;
        }
    }

    let mut right = at;
    let mut non_space = 0usize;
    let mut win_end = len;
    while right < len {
        if bytes[right] == b' ' {
            let sp_start = right;
            while right < len && bytes[right] == b' ' {
                right += 1;
            }
            if non_space >= half && sp_start > at && is_safe_space_run(bytes, sp_start, right) {
                win_end = sp_start;
                break;
            }
        } else {
            right += 1;
            non_space += 1;
        }
    }

    (win_start, win_end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_window_cuts_at_safe_outer_ascii_space_edges() {
        assert_eq!(word_window("", 0, 8), (0, 0));
        assert_eq!(word_window("", 99, 8), (0, 0));
        assert_eq!(word_window("hello world", 5, 256), (0, 11));

        // Outer edges exclude the bordering space runs without splitting them.
        assert_eq!(word_window("aa bb cc dd", 6, 1), (3, 8));
        assert_eq!(word_window("aa   bb   cc", 3, 0), (0, 7));

        // Never cut at spaces adjacent to non-ASCII (e.g. WB4 combining mark, accented letters).
        let wb4 = "aa \u{0301} bb cc";
        assert_eq!(word_window(wb4, 0, 1), (0, wb4.find(" cc").unwrap()));
        let non_ascii = "xx yy é bb cc";
        assert_eq!(
            word_window(non_ascii, non_ascii.len(), 4),
            (non_ascii.find("yy").unwrap(), non_ascii.len()),
        );

        // Never cut adjacent to tabs, VT (`0x0b`, whitespace in `char::is_whitespace` but not
        // `u8::is_ascii_whitespace`), or other control bytes; fall back to full line on spaceless scripts.
        let tabs = "aa \t bb";
        assert_eq!(word_window(tabs, 0, 1), (0, tabs.len()));
        let vt = format!("{} foo", "\x0b".repeat(WORD_WINDOW_HALF));
        assert_eq!(word_window(&vt, 0, WORD_WINDOW_HALF), (0, vt.len()));
        let vt_right = format!("foo {}", "\x0b".repeat(WORD_WINDOW_HALF));
        assert_eq!(word_window(&vt_right, vt_right.len(), WORD_WINDOW_HALF), (0, vt_right.len()));
        let thai = "ภาษาไทยทดสอบ".repeat(40);
        assert_eq!(word_window(&thai, thai.len() / 2, 8), (0, thai.len()));

        // Non-space budget skips arbitrarily long ASCII space runs in one window.
        let wide = format!("alpha{}omega", " ".repeat(10_000));
        assert_eq!(word_window(&wide, 5_000, 16), (0, wide.len()));

        // Non-char-boundary `at` snaps safely without panicking.
        let accented = "aa café bb";
        let (s, e) = word_window(accented, 7, 1);
        assert!(accented.is_char_boundary(s) && accented.is_char_boundary(e));
        assert!(s <= 6 && 6 <= e);
    }

    #[test]
    fn word_starts_skip_whitespace_and_format_only_segments() {
        for ws in ["", " ", "   ", "\t", "\n", "\r\n", "\x0b", "\x0c", "\u{00A0}", " \u{2066}"] {
            assert!(!is_word_segment(ws), "expected non-word segment for {ws:?}");
        }
        for word in ["a", " \u{0300}", "\u{202f}ls", ",", ".", "(", "你", "п", "👋"] {
            assert!(is_word_segment(word), "expected word segment for {word:?}");
        }

        let starts = |s: &str| {
            let lens: Vec<u8> = s.chars().map(|c| c.len_utf8() as u8).collect();
            let got = word_starts_for_lengths(s, &lens);
            if s.is_ascii() {
                assert_eq!(non_complex_word_starts(s, s.len()), got, "ASCII parity for {s:?}");
            }
            got
        };

        assert_eq!(starts("ab cd"), vec![3]);
        assert_eq!(starts("ab   cd"), vec![5]);
        assert_eq!(starts("  ab  "), vec![2]);
        assert_eq!(starts("ab\tcd"), vec![3]);
        assert_eq!(starts("ab\u{00A0}cd"), vec![3]);
        assert_eq!(starts(" \u{2066}"), Vec::<u8>::new());
        assert_eq!(starts("a \u{2066}b"), vec![3]);
        assert_eq!(starts(" \u{0300}"), Vec::<u8>::new());
        assert_eq!(starts("a \u{0300}b"), vec![1, 3]);
        assert_eq!(starts("hello, world!"), vec![5, 7, 12]);
        assert_eq!(starts("foo.bar"), Vec::<u8>::new());
        assert_eq!(starts("a(b)"), vec![1, 2, 3]);
        assert_eq!(starts("你好世界"), vec![1, 2, 3]);
        assert_eq!(starts("привет мир"), vec![7]);
        assert_eq!(starts("hi 👋 bye"), vec![3, 5]);
        assert_eq!(starts("   "), Vec::<u8>::new());
    }
}
