//! Zero-allocation UAX #29 extended grapheme cluster and rule-based word segmentation backed by
//! ICU4X's compiled-data segmenters (already linked by `parley_engine` and `rune-text`).

use icu_segmenter::iterators::{GraphemeClusterBreakIterator, WordBreakIterator};
use icu_segmenter::options::WordBreakInvariantOptions;
use icu_segmenter::scaffold::Utf8;
use icu_segmenter::{
    GraphemeClusterSegmenter, GraphemeClusterSegmenterBorrowed, WordSegmenter,
    WordSegmenterBorrowed,
};

const GRAPHEME_SEGMENTER: GraphemeClusterSegmenterBorrowed<'static> =
    GraphemeClusterSegmenter::new();

const NON_COMPLEX_WORD_SEGMENTER: WordSegmenterBorrowed<'static> =
    WordSegmenter::new_for_non_complex_scripts(WordBreakInvariantOptions::default());

/// Iterator over extended grapheme cluster byte ranges `(start, cluster)` in a UTF-8 string.
#[derive(Debug)]
pub struct GraphemeIndices<'a> {
    text: &'a str,
    iter: GraphemeClusterBreakIterator<'static, 'a, Utf8>,
    prev: usize,
}

impl<'a> Iterator for GraphemeIndices<'a> {
    type Item = (usize, &'a str);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let end = self.iter.next()?;
        let start = self.prev;
        self.prev = end;
        Some((start, &self.text[start..end]))
    }
}

/// Iterator over extended grapheme cluster slices `&str` in a UTF-8 string.
#[derive(Debug)]
pub struct Graphemes<'a>(GraphemeIndices<'a>);

impl<'a> Iterator for Graphemes<'a> {
    type Item = &'a str;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(_, g)| g)
    }
}

/// Iterator over UAX #29 rule-based word-bound slices `(start, slice)` in a UTF-8 string, matching
/// `unicode_segmentation::UnicodeSegmentation::split_word_bound_indices` without linking a
/// duplicate segmentation table.
#[derive(Debug)]
pub struct WordBoundIndices<'a> {
    text: &'a str,
    iter: WordBreakIterator<'static, 'a, Utf8>,
    prev: usize,
}

impl<'a> Iterator for WordBoundIndices<'a> {
    type Item = (usize, &'a str);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let end = self.iter.next()?;
        let start = self.prev;
        self.prev = end;
        Some((start, &self.text[start..end]))
    }
}

/// Returns an iterator over `(byte_offset, grapheme)` pairs for every UAX #29 extended grapheme
/// cluster in `text`.
#[doc(hidden)]
#[inline]
pub fn grapheme_indices(text: &str) -> GraphemeIndices<'_> {
    let mut iter = GRAPHEME_SEGMENTER.segment_str(text);
    // ICU4X always yields `0` as the first breakpoint (and only `0` for an empty string); consume
    // it once so subsequent `.next()` calls yield each cluster's exclusive end offset.
    let _ = iter.next();
    GraphemeIndices {
        text,
        iter,
        prev: 0,
    }
}

/// Returns an iterator over every UAX #29 extended grapheme cluster slice in `text`.
#[doc(hidden)]
#[inline]
pub fn graphemes(text: &str) -> Graphemes<'_> {
    Graphemes(grapheme_indices(text))
}

/// Returns an iterator over `(byte_offset, slice)` pairs separated by UAX #29 rule-based word
/// boundaries in `text` (using ICU4X's compiled non-complex-script rule tables, with zero heap
/// allocation).
#[doc(hidden)]
#[inline]
pub fn split_word_bound_indices(text: &str) -> WordBoundIndices<'_> {
    let mut iter = NON_COMPLEX_WORD_SEGMENTER.segment_str(text);
    let _ = iter.next();
    WordBoundIndices {
        text,
        iter,
        prev: 0,
    }
}

/// Finds a safe ASCII-pair reset point at or before `pos` so grapheme segmentation around `pos`
/// runs in bounded local work on long strings instead of scanning from byte `0`.
///
/// Any two adjacent ASCII bytes reset every UAX #29 lookbehind state (`Prepend`, `RI`, `ZWJ`,
/// `InCB`, `Hangul`), and the boundary between them is always a grapheme boundary except between
/// `\r` and `\n` (GB3), where the byte immediately before `\r` or after `\n` resets cleanly.
fn local_grapheme_context_start(text: &str, pos: usize) -> usize {
    let bytes = text.as_bytes();
    let mut i = pos.min(bytes.len());
    while i >= 2 {
        let prev = bytes[i - 2];
        let curr = bytes[i - 1];
        if prev < 0x80 && curr < 0x80 {
            if prev == b'\r' && curr == b'\n' {
                // GB5 (`Any ÷ CR`) guarantees a grapheme boundary right before `\r`.
                return i - 2;
            }
            return i - 1;
        }
        i -= 1;
    }
    0
}

/// Finds a safe ASCII-pair stop point strictly after `pos` so forward grapheme scans around `pos`
/// stay bounded on multi-megabyte strings.
fn local_grapheme_context_end(text: &str, pos: usize) -> usize {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = pos.min(len);
    while i + 1 < len {
        let curr = bytes[i];
        let next = bytes[i + 1];
        if curr < 0x80 && next < 0x80 {
            if curr == b'\r' && next == b'\n' {
                i += 2;
                return i.min(len);
            }
            return i + 1;
        }
        i += 1;
    }
    len
}

/// Returns the start byte offset of the last extended grapheme cluster strictly before `at` in
/// `text`, or `0` when `at == 0`.
///
/// `at` is clamped to `text.len()` and floored to a UTF-8 char boundary if needed.
#[doc(hidden)]
pub fn prev_grapheme_boundary(text: &str, at: usize) -> usize {
    let at = text.floor_char_boundary(at.min(text.len()));
    if at == 0 {
        return 0;
    }
    let bytes = text.as_bytes();
    if at >= 2 && bytes[at - 2] < 0x80 && bytes[at - 1] < 0x80 {
        return if bytes[at - 2] == b'\r' && bytes[at - 1] == b'\n' {
            at - 2
        } else {
            at - 1
        };
    }
    if at == 1 && bytes[0] < 0x80 {
        return 0;
    }
    let ctx_start = local_grapheme_context_start(text, at);
    let mut prev = ctx_start;
    for b in GRAPHEME_SEGMENTER.segment_str(&text[ctx_start..at]) {
        let abs = ctx_start + b;
        if abs >= at {
            break;
        }
        prev = abs;
    }
    prev
}

/// Returns the end byte offset of the extended grapheme cluster starting at `at` in `text`, or
/// `text.len()` when `at >= text.len()`.
///
/// `at` is clamped to `text.len()` and ceiled to a UTF-8 char boundary if needed.
#[doc(hidden)]
pub fn next_grapheme_boundary(text: &str, at: usize) -> usize {
    let at = text.ceil_char_boundary(at.min(text.len()));
    if at >= text.len() {
        return text.len();
    }
    let bytes = text.as_bytes();
    if bytes[at] < 0x80 {
        if bytes[at] == b'\r' && bytes.get(at + 1) == Some(&b'\n') {
            return at + 2;
        }
        if bytes.get(at + 1).is_none_or(|&b| b < 0x80) {
            return at + 1;
        }
    }
    let ctx_end = local_grapheme_context_end(text, at);
    let mut iter = GRAPHEME_SEGMENTER.segment_str(&text[at..ctx_end]);
    let _ = iter.next(); // consume 0
    iter.next().map_or(ctx_end, |rel| at + rel)
}

/// First extended grapheme cluster boundary in `text` at or after `at`.
#[doc(hidden)]
pub fn ceil_grapheme_boundary(text: &str, at: usize) -> usize {
    let at = text.ceil_char_boundary(at.min(text.len()));
    if at == 0 || at >= text.len() {
        return at;
    }
    let bytes = text.as_bytes();
    if bytes[at - 1] < 0x80 && bytes[at] < 0x80 {
        return if bytes[at - 1] == b'\r' && bytes[at] == b'\n' {
            at + 1
        } else {
            at
        };
    }
    let ctx_start = local_grapheme_context_start(text, at);
    let ctx_end = local_grapheme_context_end(text, at);
    for b in GRAPHEME_SEGMENTER.segment_str(&text[ctx_start..ctx_end]) {
        let abs = ctx_start + b;
        if abs >= at {
            return abs;
        }
    }
    ctx_end
}

/// Last extended grapheme cluster boundary in `text` at or before `at`.
#[doc(hidden)]
pub fn floor_grapheme_boundary(text: &str, at: usize) -> usize {
    let at = text.floor_char_boundary(at.min(text.len()));
    if at == 0 || at >= text.len() {
        return at;
    }
    let bytes = text.as_bytes();
    if bytes[at - 1] < 0x80 && bytes[at] < 0x80 {
        return if bytes[at - 1] == b'\r' && bytes[at] == b'\n' {
            at - 1
        } else {
            at
        };
    }
    let ctx_start = local_grapheme_context_start(text, at);
    let ctx_end = local_grapheme_context_end(text, at);
    let mut prev = ctx_start;
    for b in GRAPHEME_SEGMENTER.segment_str(&text[ctx_start..ctx_end]) {
        let abs = ctx_start + b;
        if abs > at {
            break;
        }
        prev = abs;
    }
    prev
}