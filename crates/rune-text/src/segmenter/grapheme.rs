//! Zero-allocation UAX #29 extended grapheme cluster and pure rule-based word segmentation backed
//! by ICU4X's compiled-data segmenter and property maps (already linked by `parley_engine` and
//! `rune-text`).

use icu_properties::props::{ExtendedPictographic, GraphemeClusterBreak, WordBreak};
use icu_properties::{
    CodePointMapData, CodePointMapDataBorrowed, CodePointSetData, CodePointSetDataBorrowed,
};
use icu_segmenter::iterators::GraphemeClusterBreakIterator;
use icu_segmenter::scaffold::Utf8;
use icu_segmenter::{GraphemeClusterSegmenter, GraphemeClusterSegmenterBorrowed};

const GRAPHEME_SEGMENTER: GraphemeClusterSegmenterBorrowed<'static> =
    GraphemeClusterSegmenter::new();

const GCB_MAP: CodePointMapDataBorrowed<'static, GraphemeClusterBreak> =
    CodePointMapData::<GraphemeClusterBreak>::new();

const WB_MAP: CodePointMapDataBorrowed<'static, WordBreak> = CodePointMapData::<WordBreak>::new();

const EXTENDED_PICTOGRAPHIC: CodePointSetDataBorrowed<'static> =
    CodePointSetData::new::<ExtendedPictographic>();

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

/// Conservative check for Brahmic/Indic blocks that may carry `Indic_Conjunct_Break=Consonant`
/// (UAX #29 GB9c), avoiding an extra `PropertyEnumIndicConjunctBreakV1` data table while keeping
/// non-Indic scripts (Latin, Cyrillic, Greek, Arabic, Hebrew, CJK, Hangul, emoji) O(1).
#[inline]
const fn is_possible_indic_conjunct(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0900..=0x1C7F | 0xA800..=0xABFF | 0x10A00..=0x11FFF
    )
}

/// Returns `true` when UAX #29 guarantees a zero-lookbehind extended grapheme cluster boundary
/// strictly between adjacent characters `left` and `right` regardless of any surrounding context.
///
/// Any such pair forms an O(1) anchor so boundary stepping on long CJK, Hangul, Cyrillic, emoji,
/// or combining-mark documents never scans linearly back to byte `0` or forward to `text.len()`.
#[inline]
fn is_safe_grapheme_break_between(left: char, right: char) -> bool {
    if left.is_ascii() && right.is_ascii() {
        return !(left == '\r' && right == '\n');
    }
    let gcb_left = GCB_MAP.get(left);
    let gcb_right = GCB_MAP.get(right);

    // GB4: (Control | CR | LF) ÷ Any (except GB3: CR × LF).
    if matches!(
        gcb_left,
        GraphemeClusterBreak::Control | GraphemeClusterBreak::LF
    ) || (gcb_left == GraphemeClusterBreak::CR && gcb_right != GraphemeClusterBreak::LF)
    {
        return true;
    }
    // GB5: Any ÷ (Control | CR | LF) (except GB3: CR × LF).
    if matches!(
        gcb_right,
        GraphemeClusterBreak::Control | GraphemeClusterBreak::CR
    ) || (gcb_right == GraphemeClusterBreak::LF && gcb_left != GraphemeClusterBreak::CR)
    {
        return true;
    }

    // Check unconditional zero-lookbehind cluster boundaries:
    // - Hangul `L` / `LV` / `LVT` only join after `L` (GB6) or `Prepend` (GB9b), so
    //   `(Other | Extend | SpacingMark | LV | LVT | V | T, L | LV | LVT)` always breaks cleanly
    //   (keeping both precomposed and decomposed Hangul strictly O(1)).
    // - `Other` never joins after `Other | LV | LVT | V | T` (none of which can be `Prepend`,
    //   `ZWJ`, `RI`, or `InCB=Extend|Linker`), keeping ordinary CJK, Cyrillic, Greek, emoji, and
    //   Devanagari/Indic letters strictly O(1) while preserving GB9c conjuncts across viramas.
    // - Non-Indic `Other` also never joins after `Extend | SpacingMark`, keeping combining-mark
    //   and skin-tone emoji runs strictly O(1).
    match gcb_right {
        GraphemeClusterBreak::L | GraphemeClusterBreak::LV | GraphemeClusterBreak::LVT => matches!(
            gcb_left,
            GraphemeClusterBreak::Other
                | GraphemeClusterBreak::Extend
                | GraphemeClusterBreak::SpacingMark
                | GraphemeClusterBreak::LV
                | GraphemeClusterBreak::LVT
                | GraphemeClusterBreak::V
                | GraphemeClusterBreak::T
        ),
        GraphemeClusterBreak::Other => match gcb_left {
            GraphemeClusterBreak::Other
            | GraphemeClusterBreak::LV
            | GraphemeClusterBreak::LVT
            | GraphemeClusterBreak::V
            | GraphemeClusterBreak::T => true,
            GraphemeClusterBreak::Extend | GraphemeClusterBreak::SpacingMark => {
                !is_possible_indic_conjunct(right)
            }
            _ => false,
        },
        _ => false,
    }
}

/// Finds a guaranteed zero-lookbehind grapheme boundary strictly before `pos` (or `0` when none
/// precedes `pos`) so local segmentation around `pos` stays bounded on multi-MB non-ASCII text.
pub(super) fn local_grapheme_context_start(text: &str, pos: usize) -> usize {
    let mut rev = text[..pos].char_indices().rev();
    let Some((mut right_idx, mut right_ch)) = rev.next() else {
        return 0;
    };
    for (left_idx, left_ch) in rev {
        if is_safe_grapheme_break_between(left_ch, right_ch) {
            return right_idx;
        }
        right_idx = left_idx;
        right_ch = left_ch;
    }
    0
}

/// Finds a guaranteed zero-lookbehind grapheme boundary strictly after `pos` (or `text.len()`
/// when none follows `pos`) so local segmentation around `pos` stays bounded on multi-MB text.
pub(super) fn local_grapheme_context_end(text: &str, pos: usize) -> usize {
    let mut iter = text[pos..].char_indices();
    let Some((_, mut left_ch)) = iter.next() else {
        return text.len();
    };
    for (rel, right_ch) in iter {
        if is_safe_grapheme_break_between(left_ch, right_ch) {
            return pos + rel;
        }
        left_ch = right_ch;
    }
    text.len()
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
    let ctx_end = if at < text.len() {
        local_grapheme_context_end(text, at)
    } else {
        text.len()
    };
    let mut prev = ctx_start;
    for b in GRAPHEME_SEGMENTER.segment_str(&text[ctx_start..ctx_end]) {
        let abs = ctx_start + b;
        if abs >= at {
            break;
        }
        prev = abs;
    }
    prev
}

/// Returns the first extended grapheme cluster boundary in `text` strictly greater than `at`, or
/// `text.len()` when `at >= text.len()`.
///
/// Anchors from the preceding safe UAX #29 boundary so mid-cluster offsets (such as between the
/// two regional indicators of a flag pair or inside a ZWJ/Indic sequence) advance to the exact
/// whole-string cluster boundary rather than re-pairing from `at`.
#[doc(hidden)]
pub fn next_grapheme_boundary(text: &str, at: usize) -> usize {
    let raw_at = at.min(text.len());
    if raw_at >= text.len() {
        return text.len();
    }
    let at_floor = text.floor_char_boundary(raw_at);
    let bytes = text.as_bytes();
    if bytes[at_floor] < 0x80 {
        if bytes[at_floor] == b'\r' && bytes.get(at_floor + 1) == Some(&b'\n') {
            return at_floor + 2;
        }
        if bytes.get(at_floor + 1).is_none_or(|&b| b < 0x80) {
            return at_floor + 1;
        }
    }
    let ctx_start = local_grapheme_context_start(text, at_floor);
    let ctx_end = local_grapheme_context_end(text, at_floor);
    for b in GRAPHEME_SEGMENTER.segment_str(&text[ctx_start..ctx_end]) {
        let abs = ctx_start + b;
        if abs > raw_at {
            return abs;
        }
    }
    ctx_end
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

/// Explicit UAX #29 rule-based word segmentation state machine (WB1–WB999).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WordState {
    Start,
    Letter,
    HLetter,
    Numeric,
    Katakana,
    ExtendNumLet,
    RegionalHalf,
    RegionalFull,
    FormatExtend(FormatExtendKind),
    Zwj,
    Emoji,
    WSegSpace,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FormatExtendKind {
    AcceptNone,
    RequireLetter,
    RequireHLetter,
    AcceptQLetter,
    RequireNumeric,
}

#[inline]
fn word_break_prop(ch: char) -> WordBreak {
    if ch.is_ascii() {
        return match ch as u8 {
            b'A'..=b'Z' | b'a'..=b'z' => WordBreak::ALetter,
            b'0'..=b'9' => WordBreak::Numeric,
            b'_' => WordBreak::ExtendNumLet,
            b' ' => WordBreak::WSegSpace,
            b'\r' => WordBreak::CR,
            b'\n' => WordBreak::LF,
            0x0B | 0x0C => WordBreak::Newline,
            b'\'' => WordBreak::SingleQuote,
            b'"' => WordBreak::DoubleQuote,
            b'.' => WordBreak::MidNumLet,
            b':' => WordBreak::MidLetter,
            b',' | b';' => WordBreak::MidNum,
            _ => WordBreak::Other,
        };
    }
    WB_MAP.get(ch)
}

/// Zero-allocation iterator over pure UAX #29 rule-based word-bound slices `(start, slice)` in a
/// UTF-8 string, matching `unicode_segmentation::UnicodeSegmentation::split_word_bound_indices`
/// (including per-ideograph CJK breaks under WB999, without linking duplicate tables or allocating
/// on complex scripts).
#[derive(Debug)]
pub struct WordBoundIndices<'a> {
    rest: &'a str,
    offset: usize,
    cached: Option<WordBreak>,
}

impl<'a> WordBoundIndices<'a> {
    #[inline]
    fn next_prop(&self, idx: usize) -> Option<WordBreak> {
        let ch = self.rest[idx..].chars().next()?;
        let next_idx = idx + ch.len_utf8();
        self.rest[next_idx..].chars().next().map(word_break_prop)
    }
}

impl<'a> Iterator for WordBoundIndices<'a> {
    type Item = (usize, &'a str);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }

        let mut take_curr = true;
        let mut take_cat = true;
        let mut idx = 0usize;
        let mut save_idx = 0usize;
        let mut state = WordState::Start;
        let mut cat = WordBreak::Other;
        let mut save_cat = WordBreak::Other;
        let mut skipped_format_extend = false;

        for (curr, ch) in self.rest.char_indices() {
            idx = curr;
            let prev_zwj = cat == WordBreak::ZWJ;
            cat = match self.cached.take() {
                Some(c) => c,
                None => word_break_prop(ch),
            };
            take_cat = true;

            // WB4: ignore Extend, Format, and ZWJ after any character except SOT/CR/LF/Newline.
            if state != WordState::Start
                && matches!(cat, WordBreak::Extend | WordBreak::Format | WordBreak::ZWJ)
            {
                skipped_format_extend = true;
                continue;
            }

            // WB3c: ZWJ × Extended_Pictographic.
            if prev_zwj && EXTENDED_PICTOGRAPHIC.contains(ch) {
                state = WordState::Emoji;
                continue;
            }

            state = match state {
                WordState::Start if cat == WordBreak::CR => {
                    if self.next_prop(idx) == Some(WordBreak::LF) {
                        idx += 1; // WB3: CR × LF
                    }
                    break; // WB3a
                }
                WordState::Start => match cat {
                    WordBreak::ALetter => WordState::Letter,
                    WordBreak::HebrewLetter => WordState::HLetter,
                    WordBreak::Numeric => WordState::Numeric,
                    WordBreak::Katakana => WordState::Katakana,
                    WordBreak::ExtendNumLet => WordState::ExtendNumLet,
                    WordBreak::RegionalIndicator => WordState::RegionalHalf,
                    WordBreak::LF | WordBreak::Newline => break, // WB3a
                    WordBreak::ZWJ => WordState::Zwj,            // WB3c
                    WordBreak::WSegSpace => WordState::WSegSpace,
                    _ => {
                        if let Some(ncat) = self.next_prop(idx)
                            && matches!(
                                ncat,
                                WordBreak::Format | WordBreak::Extend | WordBreak::ZWJ
                            )
                        {
                            state = WordState::FormatExtend(FormatExtendKind::AcceptNone);
                            self.cached = Some(ncat);
                            continue;
                        }
                        break; // WB999 (splits each CJK ideograph / punctuation / symbol)
                    }
                },
                WordState::WSegSpace => match cat {
                    WordBreak::WSegSpace if !skipped_format_extend => WordState::WSegSpace,
                    _ => {
                        take_curr = false;
                        break;
                    }
                },
                WordState::Zwj | WordState::Emoji | WordState::RegionalFull => {
                    take_curr = false;
                    break;
                }
                WordState::RegionalHalf => match cat {
                    WordBreak::RegionalIndicator => WordState::RegionalFull, // WB15/WB16
                    _ => {
                        take_curr = false;
                        break;
                    }
                },
                WordState::Letter | WordState::HLetter => match cat {
                    WordBreak::ALetter => WordState::Letter,
                    WordBreak::HebrewLetter => WordState::HLetter,
                    WordBreak::Numeric => WordState::Numeric,
                    WordBreak::ExtendNumLet => WordState::ExtendNumLet,
                    WordBreak::DoubleQuote if state == WordState::HLetter => {
                        save_cat = cat;
                        save_idx = idx;
                        WordState::FormatExtend(FormatExtendKind::RequireHLetter) // WB7b
                    }
                    WordBreak::SingleQuote if state == WordState::HLetter => {
                        WordState::FormatExtend(FormatExtendKind::AcceptQLetter) // WB7a
                    }
                    WordBreak::MidLetter | WordBreak::MidNumLet | WordBreak::SingleQuote => {
                        save_cat = cat;
                        save_idx = idx;
                        WordState::FormatExtend(FormatExtendKind::RequireLetter) // WB6
                    }
                    _ => {
                        take_curr = false;
                        break;
                    }
                },
                WordState::Numeric => match cat {
                    WordBreak::Numeric => WordState::Numeric,
                    WordBreak::ALetter => WordState::Letter,
                    WordBreak::HebrewLetter => WordState::HLetter,
                    WordBreak::ExtendNumLet => WordState::ExtendNumLet,
                    WordBreak::MidNum | WordBreak::MidNumLet | WordBreak::SingleQuote => {
                        save_cat = cat;
                        save_idx = idx;
                        WordState::FormatExtend(FormatExtendKind::RequireNumeric) // WB12
                    }
                    _ => {
                        take_curr = false;
                        break;
                    }
                },
                WordState::Katakana => match cat {
                    WordBreak::Katakana => WordState::Katakana,
                    WordBreak::ExtendNumLet => WordState::ExtendNumLet,
                    _ => {
                        take_curr = false;
                        break;
                    }
                },
                WordState::ExtendNumLet => match cat {
                    WordBreak::ExtendNumLet => WordState::ExtendNumLet,
                    WordBreak::ALetter => WordState::Letter,
                    WordBreak::HebrewLetter => WordState::HLetter,
                    WordBreak::Numeric => WordState::Numeric,
                    WordBreak::Katakana => WordState::Katakana,
                    _ => {
                        take_curr = false;
                        break;
                    }
                },
                WordState::FormatExtend(kind) => match kind {
                    FormatExtendKind::RequireNumeric if cat == WordBreak::Numeric => {
                        WordState::Numeric // WB11
                    }
                    FormatExtendKind::RequireLetter | FormatExtendKind::AcceptQLetter
                        if cat == WordBreak::ALetter =>
                    {
                        WordState::Letter // WB7
                    }
                    FormatExtendKind::RequireLetter | FormatExtendKind::AcceptQLetter
                        if cat == WordBreak::HebrewLetter =>
                    {
                        WordState::HLetter // WB7 / WB7a
                    }
                    FormatExtendKind::RequireHLetter if cat == WordBreak::HebrewLetter => {
                        WordState::HLetter // WB7b
                    }
                    FormatExtendKind::AcceptNone | FormatExtendKind::AcceptQLetter => {
                        take_curr = false;
                        take_cat = false;
                        break;
                    }
                    _ => break, // rewind to `save_idx` below
                },
            };
        }

        if let WordState::FormatExtend(kind) = state
            && matches!(
                kind,
                FormatExtendKind::RequireLetter
                    | FormatExtendKind::RequireHLetter
                    | FormatExtendKind::RequireNumeric
            )
        {
            idx = save_idx;
            cat = save_cat;
            take_curr = false;
        }

        self.cached = if take_curr {
            if let Some(ch) = self.rest[idx..].chars().next() {
                idx += ch.len_utf8();
            }
            None
        } else if take_cat {
            Some(cat)
        } else {
            None
        };

        let start = self.offset;
        let slice = &self.rest[..idx];
        self.rest = &self.rest[idx..];
        self.offset += idx;
        Some((start, slice))
    }
}

/// Returns a zero-allocation iterator over `(byte_offset, slice)` pairs separated by pure UAX #29
/// rule-based word boundaries in `text` (matching `unicode-segmentation`'s
/// `split_word_bound_indices`, including per-ideograph CJK segmentation under WB999).
#[doc(hidden)]
#[inline]
pub fn split_word_bound_indices(text: &str) -> WordBoundIndices<'_> {
    WordBoundIndices {
        rest: text,
        offset: 0,
        cached: None,
    }
}
