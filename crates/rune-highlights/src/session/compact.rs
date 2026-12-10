//! Compact frozen read-only representation for settled [`super::HighlightSession`]s.
//!
//! A settled live session retains a `Box<Wasm>` linear-memory arena of at least `3 * 64 KiB`
//! (`192 KiB`, typically `256-512 KiB` after tokenization) even for small files. [`CompactDoc`]
//! extracts the document text, line starts, line flags, and packed per-line UTF-8 token runs into
//! tightly-sized boxed slices so read-only / non-MRU sessions drop to a few kilobytes while
//! serving `line_tokens_into` directly in `O(tokens_on_line)`.

use std::ops::Range;

use crate::{Token, Wasm};

use super::query::decode_line_tokens;
use super::types::{FLAG_WIDE32, line_ending_from_flags};
use super::{LineEnding, mem_slice};

/// Maximum line-relative UTF-8 byte offset representable in a packed 24-bit token record
/// (`16 MiB - 1`), preventing any offset truncation on lines over `u16::MAX` bytes.
const MAX_PACKED_OFFSET: usize = 0x00ff_ffff;

/// Low 2 bits of `line_flags[line]` encode [`LineEnding`].
const ENDING_MASK: u8 = 0b0000_0011;
/// Set in `line_flags[line]` when the line is pure ASCII (`byte_len == utf16_len`).
const FLAG_ASCII: u8 = 1 << 2;

const fn compact_ending_bits(ending: LineEnding) -> u8 {
    match ending {
        LineEnding::None => 0,
        LineEnding::Lf => 1,
        LineEnding::Crlf => 2,
        LineEnding::Cr => 3,
    }
}

const fn ending_from_compact_flags(flags: u8) -> LineEnding {
    match flags & ENDING_MASK {
        0 => LineEnding::None,
        1 => LineEnding::Lf,
        2 => LineEnding::Crlf,
        _ => LineEnding::Cr,
    }
}

/// Flat, immutable storage for a fully settled (`SessionPhase::Ready`) document.
pub(super) struct CompactDoc {
    /// Full document text including original line terminators.
    text: Box<str>,
    /// Starting whole-document UTF-8 byte offset of each line (`len == line_count`).
    line_starts: Box<[u32]>,
    /// Starting index into `tokens` for each line, plus trailing sentinel `tokens.len()`
    /// (`len == line_count + 1`).
    line_tok_starts: Box<[u32]>,
    /// Per-line packed [`LineEnding`] and ASCII flag (`len == line_count`).
    line_flags: Box<[u8]>,
    /// Flat packed `(token_id << 24) | utf8_rel_end` records.
    /// `token_id == 0` (`Token::NONE`) advances `start` across untokenized gaps without emitting
    /// a run; `token_id != 0` emits `(start..end, Token(token_id))` and advances `start = end`.
    tokens: Box<[u32]>,
}

impl CompactDoc {
    /// Extracts a settled live `Wasm` document into a [`CompactDoc`].
    ///
    /// Returns `None` without modifying the live session if any document or line offset exceeds
    /// the packed representation bounds (zero truncation) or if live memory reads fail validation.
    pub(super) fn from_live(wasm: &mut Wasm, line_count: usize, byte_len: usize) -> Option<Self> {
        if line_count == 0 || line_count > i32::MAX as usize || u32::try_from(byte_len).is_err() {
            return None;
        }
        let mut text = String::with_capacity(byte_len);
        let mut line_starts = Vec::with_capacity(line_count);
        let mut line_tok_starts = Vec::with_capacity(line_count + 1);
        let mut line_flags = Vec::with_capacity(line_count);
        let mut tokens: Vec<u32> = Vec::new();
        let mut line_scratch: Vec<(Range<usize>, Token)> = Vec::new();

        for line in 0..line_count {
            let li = line as i32;
            let line_byte_len = wasm.live_line_byte_len(li) as u32 as usize;
            if line_byte_len > MAX_PACKED_OFFSET {
                return None;
            }
            let raw_flags = wasm.live_line_flags(li);
            let ending = line_ending_from_flags(raw_flags);
            let utf16_len = wasm.live_line_len(li) as u32 as usize;
            let tok_count = wasm.live_line_tok_count(li) as u32 as usize;
            let text_ptr =
                if line_byte_len > 0 { wasm.live_line_text_ptr(li) as u32 as usize } else { 0 };
            let tok_ptr = if tok_count > 0 && line_byte_len > 0 {
                wasm.live_line_tok_ptr(li) as u32 as usize
            } else {
                0
            };

            let line_text = if line_byte_len == 0 {
                ""
            } else {
                let text_bytes = mem_slice(&wasm.mem, text_ptr, line_byte_len)?;
                std::str::from_utf8(text_bytes).ok()?
            };

            line_starts.push(u32::try_from(text.len()).ok()?);
            line_tok_starts.push(u32::try_from(tokens.len()).ok()?);
            let flags = compact_ending_bits(ending)
                | if line_byte_len == utf16_len { FLAG_ASCII } else { 0 };
            line_flags.push(flags);

            text.push_str(line_text);
            text.push_str(ending.as_str());

            if tok_count > 0 && line_byte_len > 0 {
                let wide = (raw_flags & FLAG_WIDE32) != 0;
                let tok_bytes_len = tok_count.checked_mul(if wide { 8 } else { 4 })?;
                let tok_bytes = mem_slice(&wasm.mem, tok_ptr, tok_bytes_len)?;
                line_scratch.clear();
                decode_line_tokens(&mut line_scratch, line_text, utf16_len, tok_bytes, wide);
                let mut cursor = 0usize;
                for (range, tok) in &line_scratch {
                    if range.start < cursor
                        || range.start >= range.end
                        || range.end > line_byte_len
                    {
                        return None;
                    }
                    if range.start > cursor {
                        tokens.push(range.start as u32);
                    }
                    let ty = tok.index();
                    if ty == 0 || ty >= Token::COUNT {
                        return None;
                    }
                    tokens.push(((ty as u32) << 24) | (range.end as u32));
                    cursor = range.end;
                }
            }
        }

        if text.len() != byte_len {
            return None;
        }
        line_tok_starts.push(u32::try_from(tokens.len()).ok()?);

        Some(Self {
            text: text.into_boxed_str(),
            line_starts: line_starts.into_boxed_slice(),
            line_tok_starts: line_tok_starts.into_boxed_slice(),
            line_flags: line_flags.into_boxed_slice(),
            tokens: tokens.into_boxed_slice(),
        })
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    pub(super) fn byte_len(&self) -> usize {
        self.text.len()
    }

    pub(super) fn memory_bytes(&self) -> usize {
        self.text.len()
            + self.line_starts.len() * size_of::<u32>()
            + self.line_tok_starts.len() * size_of::<u32>()
            + self.line_flags.len() * size_of::<u8>()
            + self.tokens.len() * size_of::<u32>()
    }

    pub(super) fn line_ending(&self, line: usize) -> Option<LineEnding> {
        let flags = *self.line_flags.get(line)?;
        Some(ending_from_compact_flags(flags))
    }

    pub(super) fn line_byte_offset(&self, line: usize) -> Option<usize> {
        self.line_starts.get(line).map(|&s| s as usize)
    }

    fn line_range(&self, line: usize) -> Option<Range<usize>> {
        let start = *self.line_starts.get(line)? as usize;
        let next_start =
            self.line_starts.get(line + 1).map_or(self.text.len(), |&s| s as usize);
        let term_len = ending_from_compact_flags(self.line_flags[line]).len_bytes();
        let end = next_start.checked_sub(term_len)?;
        (end >= start).then_some(start..end)
    }

    pub(super) fn line_byte_len(&self, line: usize) -> Option<usize> {
        self.line_range(line).map(|r| r.end - r.start)
    }

    pub(super) fn line_str(&self, line: usize) -> Option<&str> {
        let range = self.line_range(line)?;
        self.text.get(range)
    }

    pub(super) fn line_utf16_len(&self, line: usize) -> Option<usize> {
        let s = self.line_str(line)?;
        if (self.line_flags[line] & FLAG_ASCII) != 0 {
            Some(s.len())
        } else {
            Some(s.chars().map(char::len_utf16).sum())
        }
    }

    pub(super) fn known_ascii_len(&self, line: usize) -> Option<usize> {
        let flags = *self.line_flags.get(line)?;
        ((flags & FLAG_ASCII) != 0).then(|| self.line_range(line).map_or(0, |r| r.end - r.start))
    }

    pub(super) fn line_of_byte(&self, byte: usize) -> usize {
        let clamped = byte.min(self.text.len());
        let idx = self.line_starts.partition_point(|&s| (s as usize) <= clamped);
        idx.saturating_sub(1)
    }

    /// Decodes `line`'s packed token runs directly into `out` in `O(tokens_on_line)`.
    pub(super) fn decode_line_into(&self, line: usize, out: &mut Vec<(Range<usize>, Token)>) {
        let tok_start = self.line_tok_starts[line] as usize;
        let tok_end = self.line_tok_starts[line + 1] as usize;
        let slice = &self.tokens[tok_start..tok_end];
        if slice.is_empty() {
            return;
        }
        out.reserve(slice.len());
        let mut start = 0usize;
        for &word in slice {
            let end = (word & 0x00ff_ffff) as usize;
            let ty = (word >> 24) as u8;
            if ty != 0 {
                out.push((start..end, Token(ty)));
            }
            start = end;
        }
    }
}
