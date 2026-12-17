//! UTF-8 scalar-safe grapheme and word boundary iterators (no `rune-unicode` or ICU deps).

use std::str::CharIndices;

#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct GraphemeIndices<'a> {
    text: &'a str,
    iter: CharIndices<'a>,
}

impl<'a> Iterator for GraphemeIndices<'a> {
    type Item = (usize, &'a str);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let (idx, ch) = self.iter.next()?;
        Some((idx, &self.text[idx..idx + ch.len_utf8()]))
    }
}

#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct Graphemes<'a>(GraphemeIndices<'a>);

impl<'a> Iterator for Graphemes<'a> {
    type Item = &'a str;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(_, g)| g)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WordKind {
    Word,
    Space,
    Other,
}

#[inline]
fn word_kind(c: char) -> WordKind {
    if c.is_alphanumeric() || c == '_' {
        WordKind::Word
    } else if c.is_whitespace() {
        WordKind::Space
    } else {
        WordKind::Other
    }
}

#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct WordBoundIndices<'a> {
    rest: &'a str,
    offset: usize,
}

impl<'a> Iterator for WordBoundIndices<'a> {
    type Item = (usize, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        let mut chars = self.rest.char_indices();
        let (_, first) = chars.next()?;
        let kind = word_kind(first);
        let mut end = first.len_utf8();
        if kind != WordKind::Other {
            for (idx, ch) in chars {
                if word_kind(ch) != kind {
                    break;
                }
                end = idx + ch.len_utf8();
            }
        }
        let start = self.offset;
        let seg = &self.rest[..end];
        self.rest = &self.rest[end..];
        self.offset += end;
        Some((start, seg))
    }
}

#[doc(hidden)]
#[inline]
pub fn floor_grapheme_boundary(text: &str, at: usize) -> usize {
    let mut i = at.min(text.len());
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[doc(hidden)]
#[inline]
pub fn ceil_grapheme_boundary(text: &str, at: usize) -> usize {
    let mut i = at.min(text.len());
    while i < text.len() && !text.is_char_boundary(i) {
        i += 1;
    }
    i
}

#[doc(hidden)]
#[inline]
pub fn prev_grapheme_boundary(text: &str, at: usize) -> usize {
    let i = floor_grapheme_boundary(text, at);
    if i == 0 {
        return 0;
    }
    let mut p = i - 1;
    while p > 0 && !text.is_char_boundary(p) {
        p -= 1;
    }
    p
}

#[doc(hidden)]
#[inline]
pub fn next_grapheme_boundary(text: &str, at: usize) -> usize {
    let i = floor_grapheme_boundary(text, at);
    if i >= text.len() {
        return text.len();
    }
    text[i..].chars().next().map_or(text.len(), |c| i + c.len_utf8())
}

#[doc(hidden)]
#[inline]
pub fn grapheme_indices(text: &str) -> GraphemeIndices<'_> {
    GraphemeIndices { text, iter: text.char_indices() }
}

#[doc(hidden)]
#[inline]
pub fn graphemes(text: &str) -> Graphemes<'_> {
    Graphemes(grapheme_indices(text))
}

#[doc(hidden)]
#[inline]
pub fn split_word_bound_indices(text: &str) -> WordBoundIndices<'_> {
    WordBoundIndices { rest: text, offset: 0 }
}

#[doc(hidden)]
pub fn install() {}

#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn first_frame_presented() {}

#[doc(hidden)]
pub fn words(text: &str) -> Vec<usize> {
    split_word_bound_indices(text).map(|(i, s)| i + s.len()).collect()
}

pub fn word_ends(text: &str) -> Vec<usize> {
    words(text)
}

#[doc(hidden)]
pub fn non_complex_word_starts(words: &str, max_byte: usize) -> Vec<u8> {
    let limit = max_byte.min(words.len());
    let mut out = vec![0u8; max_byte];
    for (start, _) in split_word_bound_indices(&words[..floor_grapheme_boundary(words, limit)]) {
        if start < out.len() {
            out[start] = 1;
        }
    }
    out
}

#[doc(hidden)]
pub fn word_starts_for_lengths(text: &str, lengths: &[u8]) -> Vec<u8> {
    let starts = non_complex_word_starts(text, text.len());
    let mut out = Vec::with_capacity(lengths.len());
    let mut off = 0usize;
    for &len in lengths {
        out.push(starts.get(off).copied().unwrap_or(0));
        off = off.saturating_add(usize::from(len));
    }
    out
}
