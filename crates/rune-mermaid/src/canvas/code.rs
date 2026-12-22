//! Code in diagram labels, set in the app's monospace face: `backtick` spans, labels that read
//! as code as a whole (`past = tokens.slice(0, i + 1)`, `unavailableLayer`), and file paths
//! and identifiers inside prose (`environment.ts (available)`). Prose stays prose: a label
//! is code as a whole only when it has a code mark (a call, an arrow, an assignment, brackets)
//! and most of its words are code.

use std::ops::Range;

pub(crate) use super::model::{Code, mono_size};

const PUNCT: u8 = 1 << 0;
const IDENT: u8 = 1 << 1;
const PATH: u8 = 1 << 2;

/// ASCII byte classification table in `.rodata` (all bytes `>= 0x80` are `0`).
static CODE_LUT: [u8; 256] = {
    let mut lut = [0u8; 256];
    let mut b = 0usize;
    while b < 128 {
        let byte = b as u8;
        let mut flags = 0u8;
        if matches!(
            byte,
            b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'=' | b'<' | b'>'
                | b'.' | b':' | b'_' | b'$' | b'*' | b'+' | b'/' | b'&' | b'|' | b'!'
        ) {
            flags |= PUNCT;
        }
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') {
            flags |= IDENT;
        }
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'.' | b'_' | b'-' | b'/' | b'@' | b'~' | b'$' | b'*')
        {
            flags |= PATH;
        }
        lut[b] = flags;
        b += 1;
    }
    lut
};

#[inline]
fn first_two_ticks(s: &str) -> Option<(usize, usize)> {
    let first = s.find('`')?;
    let len = s[first + 1..].find('`')?;
    Some((first, len))
}

/// `s` without the backticks that mark its code spans, and where its code is.
pub(crate) fn split(s: &str) -> (String, Code) {
    // Locate the first two backticks in one pass instead of rescanning from zero in `ticked`.
    if let Some((first_tick, first_len)) = first_two_ticks(s) {
        let (text, ranges) = ticked(s, first_tick, first_len);
        if !ranges.is_empty() {
            let whole = ranges.len() == 1 && ranges[0] == (0..text.len());
            return (text, Code { ranges, whole });
        }
    }
    if reads_as_code(s) {
        return (
            s.to_owned(),
            Code {
                ranges: vec![0..s.len()],
                whole: !s.is_empty(),
            },
        );
    }
    let ranges = code_words(s);
    let whole = ranges.len() == 1 && ranges[0] == (0..s.len());
    (s.to_owned(), Code { ranges, whole })
}

/// Backtick pairs taken out, and the ranges between them; an unpaired one stays as written.
fn ticked(s: &str, mut open: usize, mut len: usize) -> (String, Vec<Range<usize>>) {
    let mut out = String::with_capacity(s.len());
    let mut ranges = Vec::new();
    let mut rest = s;
    loop {
        out.push_str(&rest[..open]);
        let start = out.len();
        out.push_str(&rest[open + 1..open + 1 + len]);
        if out.len() > start {
            ranges.push(start..out.len());
        }
        rest = &rest[open + len + 2..];
        let Some((next_open, next_len)) = first_two_ticks(rest) else {
            break;
        };
        open = next_open;
        len = next_len;
    }
    out.push_str(rest);
    (out, ranges)
}

/// Whether the whole of `s` reads as code: it has a mark only code has, and more than half
/// its words carry code punctuation.
pub(crate) fn reads_as_code(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    // Words counted in one pass, not collected into a list per label. The marks are all ASCII,
    // so a byte scan matches the char scan (UTF-8 continuation bytes are never ASCII).
    let (mut words, mut codeish) = (0usize, 0usize);
    for w in t.split_whitespace() {
        words += 1;
        codeish += usize::from(w.bytes().any(|b| CODE_LUT[usize::from(b)] & PUNCT != 0));
    }
    if words == 1 {
        // `t` is trimmed with the same whitespace `split_whitespace` uses, so its one word is `t`.
        return code_word(trim_word(t)) || has_mark(t) && t.chars().any(|c| c.is_alphabetic());
    }
    has_mark(t) && codeish * 2 > words
}

/// A call (`name(`), an arrow, an assignment, a spread, an index or a type's brackets.
fn has_mark(t: &str) -> bool {
    let (mut prev2, mut prev1) = (0u8, 0u8);
    for &cur in t.as_bytes() {
        let hit = match cur {
            b'(' => CODE_LUT[usize::from(prev1)] & IDENT != 0,
            b'>' => prev1 == b'=',
            b' ' => prev1 == b'{' || (prev2 == b' ' && prev1 == b'='),
            b'.' => prev2 == b'.' && prev1 == b'.',
            b']' => prev1 == b'[',
            b':' => prev1 == b':',
            _ => false,
        };
        if hit {
            return true;
        }
        prev2 = prev1;
        prev1 = cur;
    }
    false
}

/// The words of prose `s` that are code on their own: file paths and identifiers.
fn code_words(s: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    for word in s.split(|c: char| c.is_whitespace()) {
        // Strict provenance: compare addresses, never round-trip pointers through `usize` casts.
        let start = word.as_ptr().addr() - s.as_ptr().addr();
        let core = trim_word(word);
        if core.is_empty() || !code_word(core) {
            continue;
        }
        let off = start + word.find(core).unwrap_or(0);
        out.push(off..off + core.len());
    }
    out
}

/// A word without the punctuation prose wraps it in (a parenthesis it doesn't close, a
/// trailing comma or full stop).
fn trim_word(w: &str) -> &str {
    let mut w = w.trim_matches(|c| matches!(c, '"' | '\'' | ',' | ';' | '?' | '!'));
    w = w.trim_end_matches(['.', ':']);
    let b = w.as_bytes();
    if matches!(b.first(), Some(b'(' | b'[')) || matches!(b.last(), Some(b')' | b']')) {
        let (mut opens, mut closes) = (0usize, 0usize);
        for &byte in b {
            match byte {
                b'(' | b'[' | b'{' => opens += 1,
                b')' | b']' | b'}' => closes += 1,
                _ => {}
            }
        }
        while opens > closes && matches!(w.as_bytes().first(), Some(b'(' | b'[')) {
            w = &w[1..];
            opens -= 1;
        }
        while closes > opens && matches!(w.as_bytes().last(), Some(b')' | b']')) {
            w = &w[..w.len() - 1];
            closes -= 1;
        }
    }
    w.trim_end_matches([',', '.', ':'])
}

/// A file name or path (`host.ts`, `packages/core/src`, `/api/users`), an identifier
/// (`unavailableLayer`, `is_water`, `Self::new`) or a call (`fetch()`).
fn code_word(w: &str) -> bool {
    if w.len() < 2 || !w.bytes().any(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    if w.ends_with("()") && w.len() > 2 {
        return ident(&w[..w.len() - 2]);
    }
    if w.contains("::") {
        return w.split("::").all(ident);
    }
    path(w) || ident(w) && (camel(w) || snake(w))
}

fn ident(w: &str) -> bool {
    let b = w.as_bytes();
    b.first().is_some_and(|first| !first.is_ascii_digit())
        && b.iter().all(|&byte| CODE_LUT[usize::from(byte)] & IDENT != 0)
}

/// `lowerCamel`: two lower-case letters, then an upper-case one followed by a lower-case one.
fn camel(w: &str) -> bool {
    let b = w.as_bytes();
    b.len() >= 5
        && b[0].is_ascii_lowercase()
        && b[1].is_ascii_lowercase()
        && b.windows(2)
            .any(|p| p[0].is_ascii_uppercase() && p[1].is_ascii_lowercase())
}

fn snake(w: &str) -> bool {
    let b = w.as_bytes();
    b.windows(3)
        .any(|p| p[0].is_ascii_alphanumeric() && p[1] == b'_' && p[2].is_ascii_alphanumeric())
}

fn path(w: &str) -> bool {
    if !w.bytes().all(|b| CODE_LUT[usize::from(b)] & PATH != 0) {
        return false;
    }
    let file = w.rsplit('/').next().unwrap_or(w);
    let named = file.rsplit_once('.').is_some_and(|(stem, ext)| {
        let stem = stem.rsplit('.').next().unwrap_or(stem);
        (stem.len() >= 2 || stem.starts_with(['_', '.']))
            && (1..=6).contains(&ext.len())
            && ext.starts_with(|c: char| c.is_ascii_alphabetic())
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
    });
    let slashes = w.matches('/').count();
    let rooted = w.starts_with(['/', '~', '@']) || w.starts_with("./") || w.starts_with("../");
    named || slashes >= 2 && !w.contains("//") || rooted && slashes >= 1 && w.len() > 2
}

#[cfg(test)]
#[path = "code_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "canvas_fast_tests.rs"]
mod canvas_fast_tests;
