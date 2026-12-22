//! Zero-allocation UAX #29 rule-based word segmentation (`WB1..WB999`).

use crate::{WordBreak, lookup};

const SWAR_LO: u64 = 0x0101_0101_0101_0101u64;
const SWAR_HI: u64 = 0x8080_8080_8080_8080u64;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7fu64;

#[inline(always)]
const fn splat(b: u8) -> u64 {
    (b as u64) * SWAR_LO
}

/// Sets bit 7 of each lane iff its low 7 bits lie in `lo..=hi` (`1 <= lo <= hi <= 0x7f`),
/// without cross-lane carry. `lo7` must already be masked with `SWAR_LO7`.
#[inline(always)]
const fn in_range_lo7(lo7: u64, lo: u8, hi: u8) -> u64 {
    !lo7.wrapping_add(splat(127 - hi)) & lo7.wrapping_add(splat(128 - lo)) & SWAR_HI
}

/// Sets bit 7 of each lane iff that byte equals `b`, without cross-lane carry.
#[inline(always)]
const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ splat(b);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Sets bit 7 of each lane iff that byte is not in `[A-Za-z0-9_]`, without cross-lane carry.
#[inline(always)]
const fn not_ident_mask(w: u64) -> u64 {
    let lo = w & SWAR_LO7;
    let ident = in_range_lo7(lo, b'A', b'Z')
        | in_range_lo7(lo, b'a', b'z')
        | in_range_lo7(lo, b'0', b'9')
        | eq_byte(w, b'_');
    ((w & SWAR_HI) | !ident) & SWAR_HI
}

/// Sets bit 7 of each lane iff that byte is not ASCII space (`0x20`), without cross-lane carry.
#[inline(always)]
const fn not_space_mask(w: u64) -> u64 {
    let x = w ^ splat(b' ');
    ((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

#[inline(always)]
const fn is_ascii_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn scan_ascii_until(
    bytes: &[u8],
    word_stop: impl Fn(u64) -> u64,
    byte_stop: impl Fn(u8) -> bool,
) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (i, chunk) in chunks.iter().enumerate() {
        let mask = word_stop(u64::from_le_bytes(*chunk));
        if mask != 0 {
            return i * 8 + (mask.trailing_zeros() >> 3) as usize;
        }
    }
    let base = chunks.len() * 8;
    for (i, &b) in tail.iter().enumerate() {
        if byte_stop(b) {
            return base + i;
        }
    }
    bytes.len()
}

const fn expected_ascii_wb(b: u8) -> WordBreak {
    match b {
        b'A'..=b'Z' | b'a'..=b'z' => WordBreak::ALetter,
        b'0'..=b'9' => WordBreak::Numeric,
        b'_' => WordBreak::ExtendNumLet,
        b' ' => WordBreak::WSegSpace,
        b'\r' => WordBreak::CR,
        b'\n' => WordBreak::LF,
        0x0B | 0x0C => WordBreak::Newline,
        b':' => WordBreak::MidLetter,
        b',' | b';' => WordBreak::MidNum,
        b'.' => WordBreak::MidNumLet,
        b'\'' => WordBreak::SingleQuote,
        b'"' => WordBreak::DoubleQuote,
        _ => WordBreak::Other,
    }
}

const _: () = {
    let mut b = 0u8;
    while b < 128 {
        let props = lookup(b as char);
        assert!(props.word_break() as u8 == expected_ascii_wb(b) as u8);
        assert!(!props.is_extended_pictographic());
        b += 1;
    }
};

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

impl<'a> WordBoundIndices<'a> {
    #[inline]
    fn next_prop(&self, idx: usize) -> Option<WordBreak> {
        let ch = self.rest[idx..].chars().next()?;
        let next_idx = idx + ch.len_utf8();
        self.rest[next_idx..]
            .chars()
            .next()
            .map(|c| lookup(c).word_break())
    }

    #[inline(always)]
    fn take_ascii(&mut self, len: usize) -> (usize, &'a str) {
        self.cached = None;
        let start = self.offset;
        let slice = &self.rest[..len];
        self.rest = &self.rest[len..];
        self.offset = start + len;
        (start, slice)
    }
}

impl<'a> Iterator for WordBoundIndices<'a> {
    type Item = (usize, &'a str);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let bytes = self.rest.as_bytes();
        let &b0 = bytes.first()?;

        let mut scan_from = 0usize;
        let mut idx = 0usize;
        let mut state = WordState::Start;

        if b0 < 0x80 {
            if is_ascii_ident(b0) {
                let k = scan_ascii_until(bytes, not_ident_mask, |b| !is_ascii_ident(b));
                let Some(next_b) = bytes.get(k).copied() else {
                    return Some(self.take_ascii(k));
                };
                let prev_b = bytes[k - 1];
                let (tail_state, is_bridge) = if prev_b.is_ascii_alphabetic() {
                    (WordState::Letter, matches!(next_b, b':' | b'.' | b'\''))
                } else if prev_b.is_ascii_digit() {
                    (WordState::Numeric, matches!(next_b, b',' | b';' | b'.' | b'\''))
                } else {
                    (WordState::ExtendNumLet, false)
                };
                if next_b < 0x80 && !is_bridge {
                    return Some(self.take_ascii(k));
                }
                self.cached = None;
                scan_from = k;
                idx = k - 1;
                state = tail_state;
            } else if b0 == b' ' {
                let k = scan_ascii_until(bytes, not_space_mask, |b| b != b' ');
                if bytes.get(k).is_none_or(|&b| b < 0x80) {
                    return Some(self.take_ascii(k));
                }
                self.cached = None;
                scan_from = k;
                idx = k - 1;
                state = WordState::WSegSpace { clean: true };
            } else if b0 == b'\r' {
                let len = if bytes.get(1).copied() == Some(b'\n') { 2 } else { 1 };
                return Some(self.take_ascii(len));
            } else if matches!(b0, b'\n' | 0x0B | 0x0C)
                || bytes.get(1).is_none_or(|&b1| b1 < 0x80)
            {
                return Some(self.take_ascii(1));
            }
        }

        let mut take_curr = true;
        let mut take_cat = true;
        let mut save_idx = 0usize;
        let mut cat = WordBreak::Other;
        let mut save_cat = WordBreak::Other;

        for (rel, ch) in self.rest[scan_from..].char_indices() {
            idx = scan_from + rel;
            let prev_zwj = cat == WordBreak::ZWJ;
            let (next_cat, is_ext_pict) = match self.cached.take() {
                Some(c) if !prev_zwj => (c, false),
                Some(c) => (c, lookup(ch).is_extended_pictographic()),
                None => {
                    let props = lookup(ch);
                    (props.word_break(), props.is_extended_pictographic())
                }
            };
            cat = next_cat;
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
            if prev_zwj && is_ext_pict {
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

#[cfg(test)]
#[path = "word_fast_tests.rs"]
mod word_fast_tests;
