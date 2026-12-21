//! The runs of a prose text that read as one left-to-right unit whatever language is around
//! them: a path, a URL, a file name, `renderView()`, `--no-verify`, `#693`, `+12`, `v2.14.0`,
//! `C++`. Isolating each (`El::isolate(range, Direction::Ltr)`) keeps its characters in the
//! order they were typed in an Arabic or Hebrew sentence, where its leading or trailing
//! punctuation would otherwise take the sentence's direction (`.gitignore` drawn as
//! `gitignore.`, `--no-verify` as `no-verify--`), and keeps it out of the paragraph's
//! direction, so a paragraph that starts with a path still reads the way its words do.

use std::ops::Range;

/// The left-to-right units of `text`, in order: each word (a run between spaces), less the
/// sentence punctuation around it, that is ASCII letters or digits joined by symbols, a signed
/// number, or a path (which may hold other scripts' folder names). A plain word, a word in
/// another script and punctuation alone are not units, nor is a pair like `و/أو`.
pub fn ltr_units(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        let start = i;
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
                has_non_alnum |= !b.is_ascii_alphanumeric();
                i += 1;
            } else {
                let Some(ch) = text[i..].chars().next() else {
                    ws_len = len - i;
                    break;
                };
                let ch_len = ch.len_utf8();
                if ch.is_whitespace() {
                    ws_len = ch_len;
                    break;
                }
                has_non_ascii = true;
                i += ch_len;
            }
        }
        if i > start {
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
        }
        i += ws_len;
    }
    out
}

/// Matches `char::is_whitespace` for ASCII bytes (including `0x0B` vertical tab, which
/// `u8::is_ascii_whitespace` omits).
#[inline]
const fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | 0x09..=0x0D)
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
const CLOSE_ASCII: u128 = ascii_mask(b")]}>");
const END_ASCII: u128 = ascii_mask(b".,;:!?)]}\"'>");

#[inline]
const fn in_mask(mask: u128, b: u8) -> bool {
    (mask & (1_u128 << b)) != 0
}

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
    while a < b {
        let c = word[a];
        if !in_mask(OPEN_ASCII, c) {
            break;
        }
        let close = pair_byte(c);
        if close != c && word[a + 1..b].contains(&close) {
            break;
        }
        a += 1;
    }
    while a < b {
        let c = word[b - 1];
        if !in_mask(END_ASCII, c) {
            break;
        }
        if in_mask(CLOSE_ASCII, c) && word[a..b - 1].contains(&pair_byte(c)) {
            break;
        }
        b -= 1;
    }
    let (mut alnum, mut symbol) = (false, false);
    for &c in &word[a..b] {
        if c.is_ascii_alphanumeric() {
            alnum = true;
        } else {
            symbol = true;
        }
        if alnum && symbol {
            return Some(a..b);
        }
    }
    None
}

/// The unit in `word`, if it holds one, as a range of `word`.
fn unit(word: &str) -> Option<Range<usize>> {
    let (mut a, mut b) = (0, word.len());
    // Opening brackets and quotes come off the front, and closing ones and sentence
    // punctuation off the end, unless the word opened them itself (`renderView()`, `a[0]`).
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
    if !core.bytes().any(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let ok = if core.is_ascii() {
        core.bytes().any(|c| !c.is_ascii_alphanumeric())
    } else {
        (core.starts_with(['/', '~', '.']) && core.contains(['/', '\\']))
            || drive(core)
            || (core.contains(['/', '\\']) && extension(core))
    };
    ok.then_some(a..b)
}

const OPEN: &[char] = &['(', '[', '{', '"', '\'', '«', '“', '‘', '<'];
const CLOSE: &[char] = &[')', ']', '}', '>'];
const END: &[char] = &[
    '.', ',', ';', ':', '!', '?', ')', ']', '}', '"', '\'', '»', '”', '’', '،', '؛', '؟', '۔', '…',
    '>',
];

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

/// `s` (starting with opening `c`) closes it again after its first character.
fn closes_inside(s: &str, c: char) -> bool {
    let close = pair(c);
    close != c && s[c.len_utf8()..].contains(close)
}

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
