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

#[inline]
fn is_word_char(c: char) -> bool {
    if c == '\u{20E3}' {
        return true;
    }
    let props = rune_unicode::lookup(c);
    let gc = props.general_category();
    matches!(
        gc,
        GeneralCategory::UppercaseLetter
            | GeneralCategory::LowercaseLetter
            | GeneralCategory::TitlecaseLetter
            | GeneralCategory::ModifierLetter
            | GeneralCategory::OtherLetter
            | GeneralCategory::DecimalNumber
            | GeneralCategory::LetterNumber
            | GeneralCategory::OtherNumber
    ) || matches!(
        props.word_break(),
        rune_unicode::WordBreak::ALetter
            | rune_unicode::WordBreak::HebrewLetter
            | rune_unicode::WordBreak::Numeric
            | rune_unicode::WordBreak::Katakana
            | rune_unicode::WordBreak::RegionalIndicator
            | rune_unicode::WordBreak::EBase
            | rune_unicode::WordBreak::EBaseGAZ
            | rune_unicode::WordBreak::EModifier
    ) || props.is_regional_indicator()
        || props.is_emoji_presentation()
        || (props.is_extended_pictographic() && gc == GeneralCategory::OtherSymbol)
}

/// Whether UAX #29 word-bound segment `seg` contains at least one spoken word-bearing character
/// (Unicode Letter `L*`, Number `N*`, word-bearing `Word_Break` class such as `ALetter`/`Katakana`
/// symbols, Regional Indicator, `Emoji_Presentation`, `OtherSymbol` `Extended_Pictographic` emoji,
/// or keycap mark `U+20E3`), matching ICU `UBRK_WORD_NONE` / `unicode-segmentation` `unicode_words`
/// while preserving emoji stops and keeping `Extended_Pictographic` punctuation (`‼`, `⁉`, `〰`,
/// `〽`) excluded.
#[doc(hidden)]
#[inline]
pub fn is_word_segment(seg: &str) -> bool {
    let mut ascii_only = true;
    for &b in seg.as_bytes() {
        if b >= 0x80 {
            ascii_only = false;
        } else if b.is_ascii_alphanumeric() {
            return true;
        }
    }
    if ascii_only {
        return false;
    }
    seg.chars().any(is_word_char)
}

/// Whether `s`'s first UAX #29 word-bound segment satisfies [`is_word_segment`] (with an `O(1)`
/// ASCII alphanumeric fast path).
#[doc(hidden)]
#[inline]
pub fn first_segment_is_word(s: &str) -> bool {
    if let Some(&b) = s.as_bytes().first()
        && b.is_ascii_alphanumeric()
    {
        return true;
    }
    rune_unicode::split_word_bound_indices(s)
        .next()
        .is_some_and(|(_, seg)| is_word_segment(seg))
}

/// Non-complex-script word starts strictly inside `words` below `256` bytes, for waiting ASCII
/// accessibility text runs (`a11y::text`), skipping non-word segments.
#[doc(hidden)]
pub fn non_complex_word_starts(words: &str, max_byte: usize) -> Vec<u8> {
    rune_unicode::split_word_bound_indices(words)
        .filter(|&(w, seg)| w > 0 && w < max_byte && w < 256 && is_word_segment(seg))
        .map(|(w, _)| w as u8)
        .collect()
}

/// Byte length of leading ASCII whitespace or UAX #29 `WSegSpace` in `seg` (excluding
/// `ExtendNumLet` spaces such as `U+202F` so `\u{202F}ls` stays anchored at the segment start).
#[inline]
fn leading_word_space_len(seg: &str) -> usize {
    if let Some(&b) = seg.as_bytes().first()
        && b < 0x80
        && !b.is_ascii_whitespace()
    {
        return 0;
    }
    let mut off = 0usize;
    for c in seg.chars() {
        let is_space = if c.is_ascii() {
            c.is_ascii_whitespace()
        } else {
            rune_unicode::lookup(c).word_break() == rune_unicode::WordBreak::WSegSpace
        };
        if !is_space {
            break;
        }
        off += c.len_utf8();
    }
    off
}

/// Word start character indices (indices into `lengths`, `< 256`) for `text`, where `lengths`
/// partitions `text` into UTF-8 chunks summing to `text.len()`, skipping non-word segments.
#[doc(hidden)]
pub fn word_starts_for_lengths(text: &str, lengths: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut byte_pos = 0usize;
    let mut char_idx = 0usize;
    for (w, seg) in rune_unicode::split_word_bound_indices(text) {
        if w >= text.len() || !is_word_segment(seg) {
            continue;
        }
        // UAX #29 WB4 attaches trailing Extend/ZWJ scalars (such as a standalone skin-tone
        // modifier) onto a preceding space; skip that leading space when `lengths` splits it.
        let start = w + leading_word_space_len(seg);
        if start == 0 || start >= text.len() {
            continue;
        }
        while char_idx < lengths.len() && byte_pos < w {
            byte_pos += usize::from(lengths[char_idx]);
            char_idx += 1;
        }
        let seg_aligned = byte_pos == w;
        if start > w {
            while char_idx < lengths.len()
                && byte_pos < start
                && byte_pos + usize::from(lengths[char_idx]) <= start
            {
                byte_pos += usize::from(lengths[char_idx]);
                char_idx += 1;
            }
        }
        if char_idx >= 256 {
            break;
        }
        if char_idx > 0
            && char_idx < lengths.len()
            && (byte_pos == start || (start > w && seg_aligned))
        {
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
    fn word_starts_skip_non_word_segments() {
        // ASCII fast path matches the full Unicode predicate on every ASCII byte.
        for b in 0u8..=0x7Fu8 {
            assert_eq!(
                b.is_ascii_alphanumeric(),
                is_word_char(b as char),
                "ASCII parity mismatch for byte 0x{b:02x} ({:?})",
                b as char,
            );
        }

        // Whitespace, Format, standalone Extend/ZWJ, punctuation, and non-pictographic symbols are non-words.
        for non_word in [
            "", " ", "   ", "\t", "\n", "\r\n", "\x0b", "\x0c", "\u{00A0}", "\u{202F}", "\u{3000}",
            " \u{2066}", "\u{2066}", "\u{0300}", " \u{0300}", "\u{200D}",
            ",", ".", ";", ":", "!", "?", "-", "–", "—", "/", "\\", "|", "(", ")", "[", "]", "{", "}",
            "\"", "'", "…", "$", "+", "=", "<", ">", "~", "^", "*", "@", "#", "%", "&", "_", "___",
            "。", "、", "！", "？", "「", "」", "『", "』", "，", "；", "：", "・",
            "،", "؛", "؟", "‼", "⁉", "〰", "〽", "§", "•", "─",
        ] {
            assert!(!is_word_segment(non_word), "expected non-word segment for {non_word:?}");
        }

        // Letters, numbers, compounds/contractions, CJK/Kana/Thai, and emoji/flag sequences are words.
        for word in [
            "a", "0", "1,000.50", "3.14", "can't", "l'homme", "foo_bar", "\u{202f}ls",
            "e\u{0301}", "你", "あ", "カタカナ", "ロック・ロール", "ภ", "п", "مرحبا", "שלום",
            "👋", "🦀", "🇺🇸", "👍🏽", "❤️", "👨‍👩‍👧", ",\u{200D}👩",
            "_foo", "#\u{FE0F}\u{20E3}", "*\u{FE0F}\u{20E3}", "0\u{FE0F}\u{20E3}", "Ⓐ", "㋐", "🏽",
        ] {
            assert!(is_word_segment(word), "expected word segment for {word:?}");
        }

        // first_segment_is_word rejects leading whitespace, Format, and punctuation while accepting words/emoji.
        for non_word_start in ["", " ab", ", мир", "(hello)", "---", "「東京」", "\u{2066}cd", " \u{0300}a", "___", "# a", "* a", "_ a"] {
            assert!(!first_segment_is_word(non_word_start), "expected non-word start for {non_word_start:?}");
        }
        for word_start in ["hello", "Привет, мир", "1,000.50", "\u{202F}ls", "👋 hi", "🇺🇸", "你好", ",\u{200D}👩", "_foo", "#\u{FE0F}\u{20E3} hi", "*\u{FE0F}\u{20E3}", "Ⓐ", "㋐", "🏽"] {
            assert!(first_segment_is_word(word_start), "expected word start for {word_start:?}");
        }

        let starts = |s: &str| {
            let lens: Vec<u8> = s.chars().map(|c| c.len_utf8() as u8).collect();
            let got = word_starts_for_lengths(s, &lens);
            if s.is_ascii() {
                assert_eq!(non_complex_word_starts(s, s.len()), got, "ASCII parity for {s:?}");
            }
            got
        };

        let cases: &[(&str, &[u8])] = &[
            // Whitespace & Format
            ("ab cd", &[3]),
            ("ab   cd", &[5]),
            ("  ab  ", &[2]),
            ("ab\tcd", &[3]),
            ("ab\u{00A0}cd", &[3]),
            (" \u{2066}", &[]),
            ("a \u{2066}b", &[3]),
            (" \u{0300}", &[]),
            ("a \u{0300}b", &[3]),
            ("   ", &[]),
            // ASCII/Latin punctuation
            ("Привет, мир", &[8]),
            ("hello, world!", &[7]),
            ("a; b: c? d!", &[3, 6, 9]),
            ("a - b – c — d", &[4, 8, 12]),
            ("a(b)", &[2]),
            ("(a) [b] {c}", &[1, 5, 9]),
            ("\"hi\" 'yo' …", &[1, 6]),
            ("a/b\\c|d", &[2, 4, 6]),
            ("---", &[]),
            ("...", &[]),
            ("___", &[]),
            // Numbers, decimals, grouping, contractions, identifiers
            ("1,000.50", &[]),
            ("3.14", &[]),
            ("can't", &[]),
            ("l'homme", &[]),
            ("foo.bar", &[]),
            ("foo_bar", &[]),
            // Hyphenated / slashed compounds
            ("well-known", &[5]),
            ("src/main.rs", &[4]),
            // CJK, Katakana, Arabic/Persian, Hebrew, Thai, combining marks, mixed scripts
            ("你好世界", &[1, 2, 3]),
            ("你好，世界。", &[1, 3, 4]),
            ("「東京」、大阪！？『日本』", &[1, 2, 5, 6, 10, 11]),
            ("カタカナ、テスト", &[5]),
            ("ロック・ロール", &[4]),
            ("مرحبا، عالم؛ كيف؟", &[7, 13]),
            ("שלום, עולם", &[6]),
            ("cafe\u{0301}, resume\u{0301}!", &[7]),
            ("Hello, мир! 你好 123", &[7, 12, 13, 15]),
            // Emoji sequences
            ("hi 👋 bye", &[3, 5]),
            ("a 🇺🇸 b", &[2, 5]),
            ("a 👍🏽 b", &[2, 5]),
            ("a ❤️ b", &[2, 5]),
            ("a 👨‍👩‍👧 b", &[2, 8]),
            ("a #\u{FE0F}\u{20E3} b", &[2, 6]),
            ("a *\u{FE0F}\u{20E3} b", &[2, 6]),
            ("a Ⓐ ㋐ 🏽 b", &[2, 4, 6, 8]),
            ("_foo", &[]),
            ("a _foo b", &[2, 7]),
            ("a # * _ b", &[8]),
        ];
        for &(input, want) in cases {
            assert_eq!(starts(input), want, "word_starts mismatch for {input:?}");
        }

        // Editor word_ends (used by double-click & Ctrl+Arrow in TextEdit) stays unchanged.
        assert_eq!(word_ends("hello, world!"), vec![5, 6, 7, 12, 13]);
        assert_eq!(word_ends("foo.bar"), vec![3, 4, 7]);
        assert_eq!(word_ends("1,000.50"), vec![8]);
        assert_eq!(word_ends("can't"), vec![5]);
    }
}
