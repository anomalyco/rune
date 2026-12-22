//! Shared Hunspell dictionary decoding, word filtering, checking and suggestions used by the
//! Linux (`linux.rs`, direct `rune-hunspell`) and browser web (`web.rs`, lazy `spell.wasm`) backends.

#![forbid(unsafe_code)]

#[cfg(any(test, all(target_os = "linux", feature = "hunspell")))]
use std::borrow::Cow;
use std::collections::HashMap;

use crate::word_bounds::split_word_bound_indices;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    Utf8,
    Iso8859_1,
    Iso8859_15,
    Other,
}

/// Maximum unique checked words cached per [`misspelled_with`] call (backed by
/// `std::collections::HashMap`'s default SipHash-1-3 hasher) so repeated words are checked once
/// without allowing unbounded per-call memory growth on adversarial documents.
const MAX_WORD_CACHE_ENTRIES: usize = 2048;

/// Misspelled word byte ranges in `text` using a caller-supplied deterministic word predicate
/// (`is_correct` returns `true` when any active dictionary accepts the word), matching Chromium's
/// multilingual spell checking.
pub(crate) fn misspelled_with(
    text: &str,
    mut is_correct: impl FnMut(&str) -> bool,
) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut cache: HashMap<&str, bool> = HashMap::new();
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
        for (at, word) in split_word_bound_indices(chunk) {
            if !checked(word) {
                continue;
            }
            let ok = if let Some(&cached) = cache.get(word) {
                cached
            } else {
                let ok = is_correct(word);
                if cache.len() < MAX_WORD_CACHE_ENTRIES {
                    cache.insert(word, ok);
                }
                ok
            };
            if !ok {
                out.push((chunk_at + at, chunk_at + at + word.len()));
            }
        }
    }
    out
}

/// Misspelled word byte ranges in `text`: a word is misspelled when every active dictionary
/// rejects it, matching Chromium's multilingual spell checking.
#[cfg(any(test, all(target_os = "linux", feature = "hunspell")))]
pub(crate) fn misspelled(dicts: &[&rune_hunspell::Dictionary], text: &str) -> Vec<(usize, usize)> {
    if dicts.is_empty() {
        return Vec::new();
    }
    let mut scratch = rune_hunspell::CheckScratch::default();
    misspelled_with(text, |word| {
        dicts.iter().any(|d| d.check_with_scratch(word, &mut scratch))
    })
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
pub(crate) fn suggest(dicts: &[&rune_hunspell::Dictionary], word: &str) -> Vec<String> {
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

/// Escapes a plain word for `rune_hunspell::Dictionary::add`, which parses `.dic` lines where `/`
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

/// Decodes and parses a Hunspell `.aff` / `.dic` byte pair into a `rune_hunspell::Dictionary`.
#[cfg(any(test, all(target_os = "linux", feature = "hunspell")))]
pub(crate) fn parse(aff: &[u8], dic: &[u8]) -> Option<rune_hunspell::Dictionary> {
    let (aff_str, dic_str) = decode_pair(aff, dic)?;
    rune_hunspell::Dictionary::new(&aff_str, &dic_str).ok()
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

#[cfg(test)]
#[path = "hunspell_tests.rs"]
mod hunspell_tests;
