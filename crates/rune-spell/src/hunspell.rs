//! Shared Hunspell dictionary decoding, word filtering, checking and suggestions used by the
//! Linux (`linux.rs`, direct `spellbook`) and browser web (`web.rs`, lazy `spell.wasm`) backends.

#![forbid(unsafe_code)]

#[cfg(any(test, all(target_os = "linux", feature = "hunspell")))]
use std::borrow::Cow;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    Utf8,
    Iso8859_1,
    Iso8859_15,
    Other,
}

/// Misspelled word byte ranges in `text` using a caller-supplied word predicate (`is_correct`
/// returns `true` when any active dictionary accepts the word), matching Chromium's multilingual
/// spell checking.
pub(crate) fn misspelled_with(
    text: &str,
    mut is_correct: impl FnMut(&str) -> bool,
) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (chunk_at, chunk) in text
        .split_whitespace()
        .map(|c| (c.as_ptr().addr() - text.as_ptr().addr(), c))
    {
        // Paths, URLs, addresses and code are not prose.
        if chunk.contains(['/', '@', '`', '_', '\\', '=', '<', '>', '{', '}'])
            || chunk.contains("::")
        {
            continue;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let words = chunk.split_word_bound_indices();
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let words = web_word_bound_indices(chunk);
        for (at, word) in words {
            if !checked(word) {
                continue;
            }
            if !is_correct(word) {
                out.push((chunk_at + at, chunk_at + at + word.len()));
            }
        }
    }
    out
}

/// Misspelled word byte ranges in `text`: a word is misspelled when every active dictionary
/// rejects it, matching Chromium's multilingual spell checking.
#[cfg(any(test, all(target_os = "linux", feature = "hunspell")))]
pub(crate) fn misspelled(dicts: &[&spellbook::Dictionary], text: &str) -> Vec<(usize, usize)> {
    if dicts.is_empty() {
        return Vec::new();
    }
    misspelled_with(text, |word| dicts.iter().any(|d| d.check(word)))
}

/// Zero-allocation word-token scanner for browser `wasm32` that avoids linking
/// `unicode-segmentation` while preserving UAX #29 WB5–WB10 boundaries for words filtered by
/// [`checked`]: alphanumeric runs stay glued (so `abc123` is rejected as one token) and a single
/// internal apostrophe/dot/colon/middle-dot joins adjacent alphanumeric runs (so `don't` stays
/// intact while `'hello'` strips outer quotes and `foo.bar` / `foo:bar` stay glued and rejected).
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn web_word_bound_indices(chunk: &str) -> WebWords<'_> {
    WebWords { text: chunk, offset: 0 }
}

#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) struct WebWords<'a> {
    text: &'a str,
    offset: usize,
}

#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
impl<'a> Iterator for WebWords<'a> {
    type Item = (usize, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        let rest = &self.text[self.offset..];
        let mut chars = rest.char_indices().peekable();
        let start = loop {
            let (i, ch) = chars.next()?;
            if ch.is_alphanumeric() {
                break i;
            }
        };
        let mut end = start + rest[start..].chars().next().map_or(0, char::len_utf8);
        while let Some(&(i, ch)) = chars.peek() {
            if ch.is_alphanumeric() {
                chars.next();
                end = i + ch.len_utf8();
            } else if matches!(ch, '\'' | '\u{2019}' | '.' | ':' | '\u{00B7}' | '\u{2027}') {
                chars.next();
                if let Some(&(_, next_ch)) = chars.peek()
                    && next_ch.is_alphanumeric()
                {
                    end = i + ch.len_utf8();
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        let abs_start = self.offset + start;
        let abs_end = self.offset + end;
        self.offset = abs_end;
        Some((abs_start, &self.text[abs_start..abs_end]))
    }
}

/// A word worth checking: letters (an apostrophe inside), at least two, no digits, and no
/// capital after its first letter (an acronym or an identifier).
pub(crate) fn checked(word: &str) -> bool {
    // One pass over the word, not three: every word of every checked text comes through here.
    let mut letters = 0usize;
    for (i, c) in word.chars().enumerate() {
        if c.is_alphabetic() {
            letters += 1;
        } else if c != '\'' && c != '\u{2019}' {
            return false;
        }
        if i > 0 && c.is_uppercase() {
            return false;
        }
    }
    letters >= 2
}

/// Suggestions for `word` across `dicts`, deduplicated in dictionary order.
#[cfg(any(test, all(target_os = "linux", feature = "hunspell")))]
pub(crate) fn suggest(dicts: &[&spellbook::Dictionary], word: &str) -> Vec<String> {
    let mut out = Vec::new();
    // One scratch list, drained after each dictionary, rather than a new one per dictionary.
    let mut found = Vec::new();
    for d in dicts {
        d.suggest(word, &mut found);
        for s in found.drain(..) {
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out
}

/// Escapes a plain word for `spellbook::Dictionary::add`, which parses `.dic` lines where `/`
/// starts flags and `\\` escapes.
#[cfg(any(test, all(target_os = "linux", feature = "hunspell")))]
pub(crate) fn escape_dic_word(word: &str) -> Cow<'_, str> {
    if !word.contains(['/', '\\']) {
        return Cow::Borrowed(word);
    }
    // Exact size: one extra `\` byte per `/` or `\`, so a word with three never regrows.
    let mut escaped = String::with_capacity(
        word.len() + word.bytes().filter(|&b| b == b'/' || b == b'\\').count(),
    );
    for ch in word.chars() {
        if ch == '/' || ch == '\\' {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    Cow::Owned(escaped)
}

/// Decodes a Hunspell `.aff` / `.dic` byte pair honoring the `.aff` `SET` directive
/// (UTF-8 with optional BOM, ISO-8859-1, and ISO-8859-15).
pub(crate) fn decode_pair(aff: &[u8], dic: &[u8]) -> Option<(String, String)> {
    let enc = detect_encoding(aff);
    Some((decode_bytes(aff, enc)?, decode_bytes(dic, enc)?))
}

/// Decodes and parses a Hunspell `.aff` / `.dic` byte pair into a `spellbook::Dictionary`.
#[cfg(any(test, all(target_os = "linux", feature = "hunspell")))]
pub(crate) fn parse(aff: &[u8], dic: &[u8]) -> Option<spellbook::Dictionary> {
    let (aff_str, dic_str) = decode_pair(aff, dic)?;
    spellbook::Dictionary::new(&aff_str, &dic_str).ok()
}

fn detect_encoding(aff: &[u8]) -> Encoding {
    let aff = aff.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(aff);
    for line in aff.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let start = line
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .unwrap_or(line.len());
        let trimmed = &line[start..];
        if trimmed.is_empty() || trimmed[0] == b'#' {
            continue;
        }
        let mut parts = trimmed
            .split(|b| b.is_ascii_whitespace())
            .filter(|s| !s.is_empty());
        let Some(keyword) = parts.next() else {
            continue;
        };
        if keyword.eq_ignore_ascii_case(b"SET") {
            let Some(enc) = parts.next() else {
                return Encoding::Utf8;
            };
            let enc = std::str::from_utf8(enc).unwrap_or("");
            if enc.eq_ignore_ascii_case("UTF-8") || enc.eq_ignore_ascii_case("UTF8") {
                return Encoding::Utf8;
            }
            if enc.eq_ignore_ascii_case("ISO8859-1")
                || enc.eq_ignore_ascii_case("ISO-8859-1")
                || enc.eq_ignore_ascii_case("ISO_8859-1")
                || enc.eq_ignore_ascii_case("LATIN1")
            {
                return Encoding::Iso8859_1;
            }
            if enc.eq_ignore_ascii_case("ISO8859-15")
                || enc.eq_ignore_ascii_case("ISO-8859-15")
                || enc.eq_ignore_ascii_case("ISO_8859-15")
                || enc.eq_ignore_ascii_case("LATIN9")
            {
                return Encoding::Iso8859_15;
            }
            return Encoding::Other;
        }
    }
    Encoding::Utf8
}

fn decode_bytes(bytes: &[u8], enc: Encoding) -> Option<String> {
    match enc {
        Encoding::Utf8 | Encoding::Other => {
            let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
            std::str::from_utf8(bytes).ok().map(str::to_owned)
        }
        Encoding::Iso8859_1 => Some(decode_single_byte(bytes, |b| b as char)),
        Encoding::Iso8859_15 => Some(decode_single_byte(bytes, |b| match b {
            0xA4 => '\u{20AC}',
            0xA6 => '\u{0160}',
            0xA8 => '\u{0161}',
            0xB4 => '\u{017D}',
            0xB8 => '\u{017E}',
            0xBC => '\u{0152}',
            0xBD => '\u{0153}',
            0xBE => '\u{0178}',
            _ => b as char,
        })),
    }
}

/// Each byte as `map`'s character, into a `String` sized exactly up front: a multi-megabyte
/// `.dic` with non-ASCII letters never regrows (and copies) itself on the way.
fn decode_single_byte(bytes: &[u8], map: impl Fn(u8) -> char) -> String {
    let mut out = String::with_capacity(bytes.iter().map(|&b| map(b).len_utf8()).sum());
    out.extend(bytes.iter().map(|&b| map(b)));
    out
}
