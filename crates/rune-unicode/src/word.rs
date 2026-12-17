//! Zero-allocation UAX #29 rule-based word segmentation (`WB1..WB999`).

use crate::{WordBreak, lookup};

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
    WSegSpace { clean: bool },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FormatExtendKind {
    AcceptNone,
    RequireLetter,
    RequireHLetter,
    AcceptQLetter,
    RequireNumeric,
}

impl FormatExtendKind {
    #[inline]
    const fn requires_following(self) -> bool {
        matches!(
            self,
            Self::RequireLetter | Self::RequireHLetter | Self::RequireNumeric
        )
    }
}

/// Zero-allocation iterator over pure UAX #29 rule-based `(byte_offset, slice)` word segments.
#[derive(Clone, Debug)]
pub struct WordBoundIndices<'a> {
    rest: &'a str,
    offset: usize,
    cached: Option<WordBreak>,
}

impl WordBoundIndices<'_> {
    #[inline]
    fn next_prop(&self, idx: usize) -> Option<WordBreak> {
        let ch = self.rest[idx..].chars().next()?;
        let next_idx = idx + ch.len_utf8();
        self.rest[next_idx..]
            .chars()
            .next()
            .map(|c| lookup(c).word_break())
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

        for (curr, ch) in self.rest.char_indices() {
            idx = curr;
            let prev_zwj = cat == WordBreak::ZWJ;
            let props = lookup(ch);
            cat = match self.cached.take() {
                Some(c) => c,
                None => props.word_break(),
            };
            take_cat = true;

            // WB4: ignore Extend, Format, and ZWJ after any character except SOT/CR/LF/Newline.
            if state != WordState::Start
                && matches!(cat, WordBreak::Extend | WordBreak::Format | WordBreak::ZWJ)
            {
                if let WordState::WSegSpace { clean } = &mut state {
                    *clean = false;
                }
                continue;
            }

            // WB3c: ZWJ × Extended_Pictographic.
            // If we are speculatively extending a MidLetter/MidNum/MidNumLet/Quote (`WB6`/`WB7b`/
            // `WB12`), rewind to `save_idx` because Extended_Pictographic is neither ALetter nor
            // Numeric; the next call will keep `Mid × ZWJ × ExtPict` together.
            if prev_zwj && props.is_extended_pictographic() {
                let satisfies = match state {
                    WordState::FormatExtend(FormatExtendKind::RequireLetter) => {
                        matches!(cat, WordBreak::ALetter | WordBreak::HebrewLetter)
                    }
                    WordState::FormatExtend(FormatExtendKind::RequireHLetter) => {
                        cat == WordBreak::HebrewLetter
                    }
                    WordState::FormatExtend(FormatExtendKind::RequireNumeric) => {
                        cat == WordBreak::Numeric
                    }
                    _ => true,
                };
                if !satisfies {
                    break;
                }
                // Preserve the character's own Word_Break class for scalars that are both
                // Extended_Pictographic and ALetter (e.g. U+2139, U+24C2, U+1F170..U+1F17F).
                state = match cat {
                    WordBreak::ALetter => WordState::Letter,
                    WordBreak::HebrewLetter => WordState::HLetter,
                    WordBreak::Numeric => WordState::Numeric,
                    WordBreak::Katakana => WordState::Katakana,
                    WordBreak::ExtendNumLet => WordState::ExtendNumLet,
                    WordBreak::RegionalIndicator if state == WordState::RegionalHalf => {
                        WordState::RegionalFull
                    }
                    WordBreak::RegionalIndicator => WordState::RegionalHalf,
                    WordBreak::WSegSpace => WordState::WSegSpace { clean: true },
                    _ => WordState::Emoji,
                };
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
                    WordBreak::WSegSpace => WordState::WSegSpace { clean: true },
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
                        break; // WB999
                    }
                },
                WordState::WSegSpace { clean } => match cat {
                    WordBreak::WSegSpace if clean => WordState::WSegSpace { clean: true }, // WB3d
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
                    _ => break,
                },
            };
        }

        if let WordState::FormatExtend(kind) = state
            && kind.requires_following()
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

#[derive(Clone, Debug)]
enum BoundaryPhase<'a> {
    Start(WordBoundIndices<'a>),
    Rest(WordBoundIndices<'a>),
    Done,
}

/// Iterator over UAX #29 rule-based word boundary byte offsets (`0..=text.len()`).
///
/// Yields `0` once for an empty string (matching ICU4X's `WordSegmenter::segment_str`).
#[derive(Clone, Debug)]
pub struct WordBoundaries<'a> {
    phase: BoundaryPhase<'a>,
}

impl Iterator for WordBoundaries<'_> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        match core::mem::replace(&mut self.phase, BoundaryPhase::Done) {
            BoundaryPhase::Start(iter) => {
                if iter.rest.is_empty() {
                    self.phase = BoundaryPhase::Done;
                } else {
                    self.phase = BoundaryPhase::Rest(iter);
                }
                Some(0)
            }
            BoundaryPhase::Rest(mut iter) => match iter.next() {
                Some((start, slice)) => {
                    let end = start + slice.len();
                    if !iter.rest.is_empty() {
                        self.phase = BoundaryPhase::Rest(iter);
                    }
                    Some(end)
                }
                None => None,
            },
            BoundaryPhase::Done => None,
        }
    }
}

/// Returns a zero-allocation iterator over `(byte_offset, slice)` word-bound slices in `text`.
#[inline]
pub fn split_word_bound_indices(text: &str) -> WordBoundIndices<'_> {
    WordBoundIndices {
        rest: text,
        offset: 0,
        cached: None,
    }
}

/// Returns a zero-allocation iterator over word boundary byte offsets (`0..=text.len()`).
#[inline]
pub fn word_break_boundaries(text: &str) -> WordBoundaries<'_> {
    WordBoundaries {
        phase: BoundaryPhase::Start(split_word_bound_indices(text)),
    }
}
