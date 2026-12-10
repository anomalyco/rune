//! Code in diagram labels, set in the app's monospace face: `backtick` spans, labels that read
//! as code as a whole (`past = tokens.slice(0, i + 1)`, `unavailableLayer`), and file paths
//! and identifiers inside prose (`environment.ts (available)`). Prose stays prose: a label
//! is code as a whole only when it has a code mark (a call, an arrow, an assignment, brackets)
//! and most of its words are code.

use std::ops::Range;

use rune::{Color, Span, TextStyle};

/// The byte ranges of a label's shown text that are code. `whole`: all of it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Code {
    pub ranges: Vec<Range<usize>>,
    pub whole: bool,
}

impl Code {
    pub(crate) fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// The spans that set the code in `font`'s size, monospaced; code inside prose sits on a
    /// `pill` when one is given, as inline code does in Markdown.
    pub(crate) fn spans(&self, font: TextStyle, pill: Option<Color>) -> Vec<Span> {
        let size = mono_size(font);
        self.ranges
            .iter()
            .map(|r| {
                let mut s = Span::new(r.start, r.end).mono().size(size);
                if let Some(bg) = pill.filter(|_| !self.whole) {
                    s.bg = Some(bg);
                    s.bg_pad = 2.5;
                }
                s
            })
            .collect()
    }
}

/// Monospace runs a point smaller than the text around them, so they match its x-height.
pub(crate) fn mono_size(font: TextStyle) -> f32 {
    (font.size - 1.0).max(font.size * 0.88)
}

/// `s` without the backticks that mark its code spans, and where its code is.
pub(crate) fn split(s: &str) -> (String, Code) {
    // Stops at the second backtick instead of counting every one.
    if s.bytes().filter(|&b| b == b'`').nth(1).is_some() {
        let (text, ranges) = ticked(s);
        if !ranges.is_empty() {
            let whole = ranges.len() == 1 && ranges[0] == (0..text.len());
            return (text, Code { ranges, whole });
        }
    }
    if reads_as_code(s) {
        return (s.to_owned(), Code { ranges: vec![0..s.len()], whole: !s.is_empty() });
    }
    let ranges = code_words(s);
    let whole = ranges.len() == 1 && ranges[0] == (0..s.len());
    (s.to_owned(), Code { ranges, whole })
}

/// Backtick pairs taken out, and the ranges between them; an unpaired one stays as written.
fn ticked(s: &str) -> (String, Vec<Range<usize>>) {
    let mut out = String::with_capacity(s.len());
    let mut ranges = Vec::new();
    let mut rest = s;
    while let Some(open) = rest.find('`') {
        let Some(len) = rest[open + 1..].find('`') else { break };
        out.push_str(&rest[..open]);
        let start = out.len();
        out.push_str(&rest[open + 1..open + 1 + len]);
        if out.len() > start {
            ranges.push(start..out.len());
        }
        rest = &rest[open + len + 2..];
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
        codeish += usize::from(w.bytes().any(|b| b"()[]{}=<>.:_$*+/&|!".contains(&b)));
    }
    if words == 1 {
        // `t` is trimmed with the same whitespace `split_whitespace` uses, so its one word is `t`.
        return code_word(trim_word(t)) || has_mark(t) && t.chars().any(|c| c.is_alphabetic());
    }
    has_mark(t) && codeish * 2 > words
}

/// A call (`name(`), an arrow, an assignment, a spread, an index or a type's brackets.
fn has_mark(t: &str) -> bool {
    let b = t.as_bytes();
    let call = b.windows(2).any(|w| w[1] == b'(' && (w[0].is_ascii_alphanumeric() || w[0] == b'_' || w[0] == b'$'));
    call || t.contains("=>") || t.contains(" = ") || t.contains("...") || t.contains("[]") || t.contains("::") || t.contains("{ ")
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
    let opens = |w: &str| w.matches(['(', '[', '{']).count();
    let closes = |w: &str| w.matches([')', ']', '}']).count();
    while w.starts_with(['(', '[']) && opens(w) > closes(w) {
        w = &w[1..];
    }
    while w.ends_with([')', ']']) && closes(w) > opens(w) {
        w = &w[..w.len() - 1];
    }
    w.trim_end_matches([',', '.', ':'])
}

/// A file name or path (`host.ts`, `packages/core/src`, `/api/users`), an identifier
/// (`unavailableLayer`, `is_water`, `Self::new`) or a call (`fetch()`).
fn code_word(w: &str) -> bool {
    if w.len() < 2 || !w.chars().any(|c| c.is_ascii_alphabetic()) {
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
    !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$') && !w.starts_with(|c: char| c.is_ascii_digit())
}

/// `lowerCamel`: two lower-case letters, then an upper-case one followed by a lower-case one.
fn camel(w: &str) -> bool {
    let b = w.as_bytes();
    b.len() >= 5 && b[0].is_ascii_lowercase() && b[1].is_ascii_lowercase() && b.windows(2).any(|p| p[0].is_ascii_uppercase() && p[1].is_ascii_lowercase())
}

fn snake(w: &str) -> bool {
    let b = w.as_bytes();
    b.windows(3).any(|p| p[0].is_ascii_alphanumeric() && p[1] == b'_' && p[2].is_ascii_alphanumeric())
}

fn path(w: &str) -> bool {
    if !w.chars().all(|c| c.is_ascii_alphanumeric() || "._-/@~$*".contains(c)) {
        return false;
    }
    let file = w.rsplit('/').next().unwrap_or(w);
    let named = file.rsplit_once('.').is_some_and(|(stem, ext)| {
        let stem = stem.rsplit('.').next().unwrap_or(stem);
        (stem.len() >= 2 || stem.starts_with(['_', '.'])) && (1..=6).contains(&ext.len()) && ext.starts_with(|c: char| c.is_ascii_alphabetic()) && ext.chars().all(|c| c.is_ascii_alphanumeric())
    });
    let slashes = w.matches('/').count();
    let rooted = w.starts_with(['/', '~', '@']) || w.starts_with("./") || w.starts_with("../");
    named || slashes >= 2 && !w.contains("//") || rooted && slashes >= 1 && w.len() > 2
}

#[cfg(test)]
#[path = "code_tests.rs"]
mod tests;
