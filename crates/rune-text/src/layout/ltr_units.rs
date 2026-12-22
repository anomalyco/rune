//! The runs of a prose text that read as one left-to-right unit whatever language is around
//! them: a path, a URL, a file name, `renderView()`, `--no-verify`, `#693`, `+12`, `v2.14.0`,
//! `C++`. Isolating each (`El::isolate(range, Direction::Ltr)`) keeps its characters in the
//! order they were typed in an Arabic or Hebrew sentence, where its leading or trailing
//! punctuation would otherwise take the sentence's direction (`.gitignore` drawn as
//! `gitignore.`, `--no-verify` as `no-verify--`), and keeps it out of the paragraph's
//! direction, so a paragraph that starts with a path still reads the way its words do.

use std::ops::Range;

const HI_BITS: u64 = 0x8080_8080_8080_8080;
const SPACES_X8: u64 = u64::from_le_bytes([b' '; 8]);

/// The left-to-right units of `text`, in order: each word (a run between spaces), less the
/// sentence punctuation around it, that is ASCII letters or digits joined by symbols, a signed
/// number, or a path (which may hold other scripts' folder names). A plain word, a word in
/// another script and punctuation alone are not units, nor is a pair like `و/أو`.
pub fn ltr_units(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = skip_ws(bytes, 0);
    while i < len {
        let start = i;
        i = scan_ascii_alnum(bytes, i);
        let mut has_non_alnum = false;
        let mut has_non_ascii = false;
        let mut ws_len = 0;
        while i < len {
            let b = bytes[i];
            if b < 0x80 {
                if is_ascii_ws(b) {
                    ws_len = 1;
                    break;
                }
                has_non_alnum = true;
                i = scan_ascii_non_ws(bytes, i + 1);
            } else {
                ws_len = non_ascii_ws_len(bytes, i);
                if ws_len != 0 {
                    break;
                }
                has_non_ascii = true;
                i += utf8_lead_len(b);
            }
        }
        let found = if has_non_ascii {
            unit(&text[start..i])
        } else if has_non_alnum {
            unit_ascii(&bytes[start..i])
        } else {
            None
        };
        if let Some(r) = found {
            out.push(start + r.start..start + r.end);
        }
        i = skip_ws(bytes, i + ws_len);
    }
    out
}

/// Matches `char::is_whitespace` for ASCII bytes (including `0x0B` vertical tab, which
/// `u8::is_ascii_whitespace` omits).
#[inline]
const fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | 0x09..=0x0D)
}

/// UTF-8 byte length of a valid non-ASCII leading byte (`0xC2..=0xF4`).
#[inline]
const fn utf8_lead_len(b: u8) -> usize {
    if b < 0xE0 {
        2
    } else if b < 0xF0 {
        3
    } else {
        4
    }
}

/// Returns the UTF-8 byte length (`2` or `3`) when `bytes[i..]` starts with one of the 19
/// non-ASCII Unicode `White_Space` code points (`char::is_whitespace`), or `0` otherwise.
///
/// Only lead bytes `0xC2`, `0xE1`, `0xE2`, and `0xE3` can start a non-ASCII `White_Space`
/// character; every other byte exits on the lead-byte branch without UTF-8 decoding.
#[inline]
const fn non_ascii_ws_len(bytes: &[u8], i: usize) -> usize {
    let len = bytes.len();
    match bytes[i] {
        0xC2 if i + 1 < len && matches!(bytes[i + 1], 0x85 | 0xA0) => 2,
        0xE1 if i + 2 < len && bytes[i + 1] == 0x9A && bytes[i + 2] == 0x80 => 3,
        0xE2 if i + 2 < len
            && ((bytes[i + 1] == 0x80
                && matches!(bytes[i + 2], 0x80..=0x8A | 0xA8 | 0xA9 | 0xAF))
                || (bytes[i + 1] == 0x81 && bytes[i + 2] == 0x9F)) =>
        {
            3
        }
        0xE3 if i + 2 < len && bytes[i + 1] == 0x80 && bytes[i + 2] == 0x80 => 3,
        _ => 0,
    }
}

/// Advances `i` past contiguous ASCII spaces (`b' '`), eight bytes at a time.
#[inline]
fn skip_spaces(bytes: &[u8], mut i: usize) -> usize {
    let (chunks, rem) = bytes[i..].as_chunks::<8>();
    for &chunk in chunks {
        let diff = u64::from_le_bytes(chunk) ^ SPACES_X8;
        if diff != 0 {
            return i + (diff.trailing_zeros() / 8) as usize;
        }
        i += 8;
    }
    for &b in rem {
        if b != b' ' {
            break;
        }
        i += 1;
    }
    i
}

/// Advances `i` past contiguous Unicode `White_Space` starting at a UTF-8 character boundary.
#[inline]
fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    while i < len {
        let b = bytes[i];
        if b > b' ' {
            if b < 0x80 {
                break;
            }
            let ws_len = non_ascii_ws_len(bytes, i);
            if ws_len == 0 {
                break;
            }
            i += ws_len;
        } else if b == b' ' {
            i += 1;
            if i < len && bytes[i] == b' ' {
                i = skip_spaces(bytes, i);
            }
        } else if is_ascii_ws(b) {
            i += 1;
        } else {
            break;
        }
    }
    i
}

/// Sets bit 7 in each lane of `w` whose byte is not ASCII alphanumeric (`0..=9`, `A..=Z`,
/// `a..=z`). Every addition operates on 7-bit lanes so no carry can cross between lanes.
#[inline]
const fn non_ascii_alnum_mask(w: u64) -> u64 {
    let v = w & !HI_BITS;
    let lower = v | 0x2020_2020_2020_2020;
    let is_alpha = lower.wrapping_add(0x1F1F_1F1F_1F1F_1F1F)
        & !lower.wrapping_add(0x0505_0505_0505_0505);
    let is_digit =
        v.wrapping_add(0x5050_5050_5050_5050) & !v.wrapping_add(0x4646_4646_4646_4646);
    (!(is_alpha | is_digit) | w) & HI_BITS
}

/// Sets bit 7 in each lane of `w` whose byte is ASCII `White_Space` (`b' '` or `0x09..=0x0D`) or
/// non-ASCII (`>= 0x80`). Every addition operates on 7-bit lanes so no carry crosses lanes.
#[inline]
const fn ascii_ws_or_non_ascii_mask(w: u64) -> u64 {
    let v = w & !HI_BITS;
    let sp = (v ^ SPACES_X8).wrapping_add(0x7F7F_7F7F_7F7F_7F7F);
    let is_ctrl_ws =
        v.wrapping_add(0x7777_7777_7777_7777) & !v.wrapping_add(0x7272_7272_7272_7272);
    (!sp | is_ctrl_ws | w) & HI_BITS
}

/// Advances `i` past contiguous ASCII alphanumeric bytes, eight bytes at a time.
#[inline]
fn scan_ascii_alnum(bytes: &[u8], mut i: usize) -> usize {
    let (chunks, rem) = bytes[i..].as_chunks::<8>();
    for &chunk in chunks {
        let stop = non_ascii_alnum_mask(u64::from_le_bytes(chunk));
        if stop != 0 {
            return i + (stop.trailing_zeros() / 8) as usize;
        }
        i += 8;
    }
    for &b in rem {
        if !b.is_ascii_alphanumeric() {
            break;
        }
        i += 1;
    }
    i
}

/// Advances `i` past contiguous ASCII non-whitespace bytes, eight bytes at a time.
#[inline]
fn scan_ascii_non_ws(bytes: &[u8], mut i: usize) -> usize {
    let (chunks, rem) = bytes[i..].as_chunks::<8>();
    for &chunk in chunks {
        let stop = ascii_ws_or_non_ascii_mask(u64::from_le_bytes(chunk));
        if stop != 0 {
            return i + (stop.trailing_zeros() / 8) as usize;
        }
        i += 8;
    }
    for &b in rem {
        if b >= 0x80 || is_ascii_ws(b) {
            break;
        }
        i += 1;
    }
    i
}

const fn ascii_mask(bytes: &[u8]) -> u128 {
    let mut mask = 0_u128;
    let mut i = 0;
    while i < bytes.len() {
        mask |= 1_u128 << bytes[i];
        i += 1;
    }
    mask
}

const OPEN_ASCII: u128 = ascii_mask(b"([{\"'<");
#[cfg(test)]
const CLOSE_ASCII: u128 = ascii_mask(b")]}>");
const END_ASCII: u128 = ascii_mask(b".,;:!?)]}\"'>");

#[inline]
const fn in_mask(mask: u128, b: u8) -> bool {
    (mask & (1_u128 << b)) != 0
}

#[inline]
const fn open_bracket_bit(b: u8) -> u8 {
    match b {
        b'(' => 1,
        b'[' => 2,
        b'{' => 4,
        b'<' => 8,
        _ => 0,
    }
}

#[inline]
const fn close_bracket_bit(b: u8) -> u8 {
    match b {
        b')' => 1,
        b']' => 2,
        b'}' => 4,
        b'>' => 8,
        _ => 0,
    }
}

/// Returns `true` if `word[from..end]` contains the closing bracket for `bit` (a non-zero bit
/// from `open_bracket_bit`). Reuses `seen` and the monotonic forward `cursor` so repeated peeling
/// calls scan `word` at most once in total. Caller guarantees `word[..from]` holds no closers.
#[inline]
fn has_close_ahead(
    word: &[u8],
    from: usize,
    end: usize,
    bit: u8,
    seen: &mut u8,
    cursor: &mut usize,
) -> bool {
    if (*seen & bit) != 0 {
        return true;
    }
    let mut pos = (*cursor).max(from);
    while pos < end {
        let cb = close_bracket_bit(word[pos]);
        pos += 1;
        if cb != 0 {
            *seen |= cb;
            if (*seen & bit) != 0 {
                *cursor = pos;
                return true;
            }
        }
    }
    *cursor = pos;
    false
}

/// Returns `true` if `word[start..to]` contains the opening bracket for `bit` (a non-zero bit
/// from `close_bracket_bit`). Reuses `seen` and the monotonic backward `cursor` so repeated
/// peeling calls scan `word` at most once in total. Caller guarantees `word[to..]` holds no
/// paired openers.
#[inline]
fn has_open_behind(
    word: &[u8],
    start: usize,
    to: usize,
    bit: u8,
    seen: &mut u8,
    cursor: &mut usize,
) -> bool {
    if (*seen & bit) != 0 {
        return true;
    }
    let mut pos = (*cursor).min(to);
    while pos > start {
        pos -= 1;
        let ob = open_bracket_bit(word[pos]);
        if ob != 0 {
            *seen |= ob;
            if (*seen & bit) != 0 {
                *cursor = pos;
                return true;
            }
        }
    }
    *cursor = pos;
    false
}

#[cfg(test)]
#[inline]
const fn pair_byte(b: u8) -> u8 {
    match b {
        b'(' => b')',
        b'[' => b']',
        b'{' => b'}',
        b'<' => b'>',
        b')' => b'(',
        b']' => b'[',
        b'}' => b'{',
        b'>' => b'<',
        other => other,
    }
}

/// Fast path for a pure-ASCII word containing at least one non-alphanumeric byte.
fn unit_ascii(word: &[u8]) -> Option<Range<usize>> {
    let (mut a, mut b) = (0, word.len());
    let (mut seen_close, mut close_cursor) = (0_u8, 0_usize);
    while a < b {
        let c = word[a];
        if !in_mask(OPEN_ASCII, c) {
            break;
        }
        let bit = open_bracket_bit(c);
        if bit != 0 && has_close_ahead(word, a + 1, b, bit, &mut seen_close, &mut close_cursor) {
            break;
        }
        a += 1;
    }
    let (mut seen_open, mut open_cursor) = (0_u8, b);
    while a < b {
        let c = word[b - 1];
        if !in_mask(END_ASCII, c) {
            break;
        }
        let bit = close_bracket_bit(c);
        if bit != 0 && has_open_behind(word, a, b - 1, bit, &mut seen_open, &mut open_cursor) {
            break;
        }
        b -= 1;
    }
    if b - a < 2 {
        return None;
    }
    let ok = if word[a].is_ascii_alphanumeric() {
        (a == 0 && b == word.len()) || scan_ascii_alnum(&word[..b], a + 1) < b
    } else {
        word[a + 1..b].iter().any(u8::is_ascii_alphanumeric)
    };
    ok.then_some(a..b)
}

/// The unit in `word`, if it holds one, as a range of `word`.
fn unit(word: &str) -> Option<Range<usize>> {
    let bytes = word.as_bytes();
    let (mut a, mut b) = (0, word.len());
    // Opening brackets and quotes come off the front, and closing ones and sentence
    // punctuation off the end, unless the word opened them itself (`renderView()`, `a[0]`).
    let (mut seen_close, mut close_cursor) = (0_u8, 0_usize);
    while a < b {
        let first = bytes[a];
        if first < 0x80 {
            if !in_mask(OPEN_ASCII, first) {
                break;
            }
            let bit = open_bracket_bit(first);
            if bit != 0 && has_close_ahead(bytes, a + 1, b, bit, &mut seen_close, &mut close_cursor)
            {
                break;
            }
            a += 1;
        } else {
            let Some(c) = word[a..b].chars().next() else {
                break;
            };
            if !OPEN.contains(&c) {
                break;
            }
            a += c.len_utf8();
        }
    }
    let (mut seen_open, mut open_cursor) = (0_u8, b);
    while a < b {
        let last = bytes[b - 1];
        if last < 0x80 {
            if !in_mask(END_ASCII, last) {
                break;
            }
            let bit = close_bracket_bit(last);
            if bit != 0 && has_open_behind(bytes, a, b - 1, bit, &mut seen_open, &mut open_cursor) {
                break;
            }
            b -= 1;
        } else {
            let Some(c) = word[a..b].chars().next_back() else {
                break;
            };
            if !END.contains(&c) {
                break;
            }
            b -= c.len_utf8();
        }
    }
    let core = &word[a..b];
    let (mut has_alnum, mut has_non_alnum, mut has_non_ascii, mut has_slash) =
        (false, false, false, false);
    for &c in core.as_bytes() {
        if c >= 0x80 {
            has_non_ascii = true;
        } else if c.is_ascii_alphanumeric() {
            has_alnum = true;
        } else {
            has_non_alnum = true;
            has_slash |= c == b'/' || c == b'\\';
        }
        if has_alnum && has_non_ascii && has_slash {
            break;
        }
    }
    if !has_alnum {
        return None;
    }
    let ok = if !has_non_ascii {
        has_non_alnum
    } else {
        has_slash && (core.starts_with(['/', '~', '.']) || drive(core) || extension(core))
    };
    ok.then_some(a..b)
}

const OPEN: &[char] = &['(', '[', '{', '"', '\'', '«', '“', '‘', '<'];
#[cfg(test)]
const CLOSE: &[char] = &[')', ']', '}', '>'];
const END: &[char] = &[
    '.', ',', ';', ':', '!', '?', ')', ']', '}', '"', '\'', '»', '”', '’', '،', '؛', '؟', '۔', '…',
    '>',
];

#[cfg(test)]
fn pair(c: char) -> char {
    match c {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '<' => '>',
        ')' => '(',
        ']' => '[',
        '}' => '{',
        '>' => '<',
        other => other,
    }
}

#[cfg(test)]
/// `s` (starting with opening `c`) closes it again after its first character.
fn closes_inside(s: &str, c: char) -> bool {
    let close = pair(c);
    close != c && s[c.len_utf8()..].contains(close)
}

#[cfg(test)]
/// `s` (ending with closing `c`) opened it before.
fn opens_inside(s: &str, c: char) -> bool {
    s[..s.len() - c.len_utf8()].contains(pair(c))
}

/// `C:\…` or `C:/…`.
fn drive(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

/// It ends in a dot and one to eight ASCII letters or digits, as a file name does.
fn extension(s: &str) -> bool {
    s.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && (1..=8).contains(&ext.len())
            && ext.bytes().all(|c| c.is_ascii_alphanumeric())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ref_unit(word: &str) -> Option<Range<usize>> {
        let (mut a, mut b) = (0, word.len());
        while let Some(c) =
            word[a..b].chars().next().filter(|c| OPEN.contains(c) && !closes_inside(&word[a..b], *c))
        {
            a += c.len_utf8();
        }
        while let Some(c) = word[a..b]
            .chars()
            .next_back()
            .filter(|&c| END.contains(&c) && !(CLOSE.contains(&c) && opens_inside(&word[a..b], c)))
        {
            b -= c.len_utf8();
        }
        let core = &word[a..b];
        let ascii = core.is_ascii();
        let alnum = core.bytes().any(|c| c.is_ascii_alphanumeric());
        let symbol = core.bytes().any(|c| !c.is_ascii_alphanumeric());
        let path = core.starts_with(['/', '~', '.']) && core.contains(['/', '\\']) || drive(core);
        let named = core.contains(['/', '\\']) && extension(core);
        let ok = alnum && ((ascii && symbol) || (!ascii && (path || named)));
        ok.then_some(a..b)
    }

    fn ref_ltr_units(text: &str) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        let mut at = 0;
        for word in text.split(char::is_whitespace) {
            let start = at;
            at +=
                word.len() + text[start + word.len()..].chars().next().map_or(0, char::len_utf8);
            if let Some(r) = ref_unit(word) {
                out.push(start + r.start..start + r.end);
            }
        }
        out
    }

    #[test]
    fn ascii_masks_and_whitespace_match_char_tables() {
        for b in 0_u8..128 {
            let ch = char::from(b);
            assert_eq!(is_ascii_ws(b), ch.is_whitespace(), "ws mismatch for {b:#04x}");
            assert_eq!(in_mask(OPEN_ASCII, b), OPEN.contains(&ch), "OPEN mismatch for {b:#04x}");
            assert_eq!(in_mask(CLOSE_ASCII, b), CLOSE.contains(&ch), "CLOSE mismatch for {b:#04x}");
            assert_eq!(in_mask(END_ASCII, b), END.contains(&ch), "END mismatch for {b:#04x}");
            assert_eq!(char::from(pair_byte(b)), pair(ch), "pair mismatch for {b:#04x}");
        }
    }

    #[test]
    fn matches_reference_across_whitespace_punct_paths_urls_and_unicode() {
        let cases = [
            "",
            "   \t\x0b\x0c\r\n  ",
            "plain words only 123 abc",
            "a\x0bb-c\x0cd\te\r\nf",
            "foo\x0bbar",
            "foo-bar\x0bbaz_qux\x0c+12\t#693\n",
            "a\u{0008}b c\u{000E}d e\u{001F}f g\u{007F}h",
            "a\u{0085}b-c\u{00A0}d-e\u{202F}f-g\u{200B}h-i",
            "renderView(), a[0]; (foo)! [bar]? {baz}: <T>.",
            "((a-b)) (foo bar) \"foo\" 'bar' \"foo-bar\" 'a_b'",
            "“foo-bar” ‘baz’ «café» «a-b» foo… a-b، c-d؛ e-f؟ g-h۔",
            "--no-verify #693 +12 -3.14 v2.14.0 C++ .gitignore",
            "C:\\foo\\bar C:/a/b C:\\ D:/x\\y",
            "dir/café.rs ./café/file ~/docs/résumé /tmp/x",
            "dir/café.toolongext dir/café. a/b.c",
            "و/أو مرحبا https://example.com/a?b=1&c=2#frag.",
            "   ... --- () [] {} <> \"\" ''",
            "\u{202F}\u{202F}foo-bar\u{202F}\u{202F} \u{2066}x+1\u{2069}",
            "prefix \u{202F}a.b\u{202F}, suffix.",
        ];
        for text in cases {
            assert_eq!(ltr_units(text), ref_ltr_units(text), "mismatch for {text:?}");
        }
        // `0x0B` (VT) must split `foo` and `bar` (not fuse into one ASCII-with-symbol unit).
        assert_eq!(ltr_units("foo\x0bbar"), Vec::<Range<usize>>::new());
        assert_eq!(ltr_units("a-b\x0bc-d"), vec![0..3, 4..7]);
    }
}

#[cfg(test)]
#[path = "ltr_units_fast_tests.rs"]
mod ltr_units_fast_tests;
