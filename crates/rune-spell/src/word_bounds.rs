//! Zero-allocation pure UAX #29 rule-based word segmentation backed by ICU4X's compiled-data
//! `icu_properties` maps (already linked unconditionally by `rune-text`).
//!
//! Mirrors `crates/rune-text/src/segmenter/grapheme.rs` (`split_word_bound_indices`) so
//! `rune-spell` stays at the `rune-core` crate layer without depending on `rune-text`, while
//! preserving exact `unicode-segmentation` WB999 boundaries (splitting CJK ideographs and
//! complex-script characters individually rather than grouping them into multi-character words).

#![forbid(unsafe_code)]

use icu_properties::props::{ExtendedPictographic, WordBreak};
use icu_properties::{
    CodePointMapData, CodePointMapDataBorrowed, CodePointSetData, CodePointSetDataBorrowed,
};

const WB_MAP: CodePointMapDataBorrowed<'static, WordBreak> = CodePointMapData::<WordBreak>::new();

const EXTENDED_PICTOGRAPHIC: CodePointSetDataBorrowed<'static> =
    CodePointSetData::new::<ExtendedPictographic>();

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
/// UTF-8 string (including per-ideograph CJK breaks under WB999).
#[derive(Debug)]
pub(crate) struct WordBoundIndices<'a> {
    rest: &'a str,
    offset: usize,
    cached: Option<WordBreak>,
}

impl WordBoundIndices<'_> {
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
/// rule-based word boundaries in `text` (including per-ideograph CJK segmentation under WB999).
#[inline]
pub(crate) fn split_word_bound_indices(text: &str) -> WordBoundIndices<'_> {
    WordBoundIndices {
        rest: text,
        offset: 0,
        cached: None,
    }
}