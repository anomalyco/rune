//! Compact frozen read-only representation for settled [`super::HighlightSession`]s.
//!
//! A settled live session retains a `Box<Wasm>` linear-memory arena of at least `3 * 64 KiB`
//! (`192 KiB`, typically `256-512 KiB` after tokenization) even for small files. [`CompactDoc`]
//! extracts the document text, line starts, line flags, and packed per-line UTF-8 token runs into
//! tightly-sized boxed slices so read-only / non-MRU sessions drop to a few kilobytes while
//! serving `line_tokens_into` directly in `O(tokens_on_line)`.

use std::borrow::Cow;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::{Lang, Token, Wasm};

use super::edit::{
    ResolvedEdit, checked_byte_to_utf16, checked_utf16_to_byte, sort_and_check_overlaps,
};
use super::query::for_each_line_token;
use super::types::{EditRange, FLAG_WIDE32, line_ending_from_flags};
use super::{
    EditError, Engine, LineEnding, SessionEdit, init_engine, read_pending, record_settled_floor,
};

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
    /// Pre-scans line byte lengths before allocating so documents containing a line exceeding
    /// `MAX_PACKED_OFFSET` reject with zero heap allocation. Returns `None` without modifying the
    /// live session if any offset exceeds packed bounds (zero truncation) or if live memory reads
    /// fail validation.
    pub(super) fn from_live(lang: Lang, wasm: &mut Wasm, line_count: usize, byte_len: usize) -> Option<Self> {
        if line_count == 0 || line_count > i32::MAX as usize || u32::try_from(byte_len).is_err() {
            return None;
        }
        let mut est_tokens = 0usize;
        for line in 0..line_count {
            let li = line as i32;
            let line_byte_len = wasm.live_line_byte_len(li) as u32 as usize;
            if line_byte_len > MAX_PACKED_OFFSET {
                return None;
            }
            if line_byte_len > 0 {
                est_tokens = est_tokens.saturating_add(wasm.live_line_tok_count(li) as u32 as usize);
            }
        }

        let mut text = String::with_capacity(byte_len);
        let mut line_starts = Vec::with_capacity(line_count);
        let mut line_tok_starts = Vec::with_capacity(line_count + 1);
        let mut line_flags = Vec::with_capacity(line_count);
        let max_est = wasm.memory_bytes() / size_of::<u32>();
        let mut tokens: Vec<u32> = Vec::with_capacity(est_tokens.min(max_est));

        for line in 0..line_count {
            let li = line as i32;
            let line_byte_len = wasm.live_line_byte_len(li) as u32 as usize;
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

            line_starts.push(u32::try_from(text.len()).ok()?);
            line_tok_starts.push(u32::try_from(tokens.len()).ok()?);
            let flags = compact_ending_bits(ending)
                | if line_byte_len == utf16_len { FLAG_ASCII } else { 0 };
            line_flags.push(flags);

            if line_byte_len == 0 {
                text.push_str(ending.as_str());
            } else if tok_count > 0 {
                let wide = (raw_flags & FLAG_WIDE32) != 0;
                let tok_bytes_len = tok_count.checked_mul(if wide { 8 } else { 4 })?;
                let (text_bytes, tok_bytes) =
                    wasm.read_line_and_tokens(text_ptr, line_byte_len, tok_ptr, tok_bytes_len)?;
                let line_text = std::str::from_utf8(text_bytes).ok()?;
                text.push_str(line_text);
                text.push_str(ending.as_str());
                if !pack_line_tokens_for_lang(lang, &mut tokens, line_text, utf16_len, tok_bytes, wide) {
                    return None;
                }
            } else {
                let text_bytes = wasm.read_line_bytes(text_ptr, line_byte_len)?;
                let line_text = std::str::from_utf8(text_bytes).ok()?;
                text.push_str(line_text);
                text.push_str(ending.as_str());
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
        if (*self.line_flags.get(line)? & FLAG_ASCII) != 0 {
            self.line_byte_len(line)
        } else {
            None
        }
    }

    pub(super) fn line_of_byte(&self, byte: usize) -> usize {
        let clamped = byte.min(self.text.len());
        let idx = self.line_starts.partition_point(|&s| (s as usize) <= clamped);
        idx.saturating_sub(1)
    }

    /// Decodes `line`'s packed token runs directly into `out` in `O(tokens_on_line)`.
    pub(super) fn decode_line_into(&self, line: usize, out: &mut Vec<(Range<usize>, Token)>) {
        let count = (self.line_tok_starts[line + 1] as usize)
            .saturating_sub(self.line_tok_starts[line] as usize);
        if count > 0 {
            out.reserve(count);
            self.decode_line_offset_into(line, 0, out);
        }
    }

    /// Appends document-relative token runs for `start..end` directly into `out`, skipping lines
    /// wider than `max_bytes`. Caller ensures `start <= end <= self.line_count()`.
    pub(super) fn append_doc_tokens(
        &self,
        start: usize,
        end: usize,
        max_bytes: Option<usize>,
        out: &mut Vec<(Range<usize>, Token)>,
    ) {
        let est = match max_bytes {
            Some(limit) if limit < MAX_PACKED_OFFSET => (start..end).fold(0usize, |acc, line| {
                if self.line_range(line).is_some_and(|r| r.end - r.start <= limit) {
                    acc.saturating_add(
                        self.line_tok_starts[line + 1].saturating_sub(self.line_tok_starts[line]) as usize,
                    )
                } else {
                    acc
                }
            }),
            _ => self.line_tok_starts[end].saturating_sub(self.line_tok_starts[start]) as usize,
        };
        out.reserve(est);
        for line in start..end {
            let Some(range) = self.line_range(line) else { continue };
            if max_bytes.is_none_or(|limit| range.end - range.start <= limit) {
                self.decode_line_offset_into(line, range.start, out);
            }
        }
    }

    fn decode_line_offset_into(
        &self,
        line: usize,
        offset: usize,
        out: &mut Vec<(Range<usize>, Token)>,
    ) {
        let mut start = 0usize;
        for &word in &self.tokens[self.line_tok_starts[line] as usize..self.line_tok_starts[line + 1] as usize] {
            let end = (word & 0x00ff_ffff) as usize;
            let ty = (word >> 24) as u8;
            if ty != 0 {
                out.push((offset + start..offset + end, Token(ty)));
            }
            start = end;
        }
    }
}

/// Stream-packs raw live token records into `tokens` without an intermediate scratch `Vec`,
/// coalescing contiguous untokenized gaps and omitting trailing `Token::NONE` / out-of-range runs.
#[cfg(test)]
fn pack_line_tokens(tokens: &mut Vec<u32>, line_text: &str, utf16_len: usize, tok_bytes: &[u8], wide: bool) -> bool {
    pack_line_tokens_for_lang(Lang::PLAIN, tokens, line_text, utf16_len, tok_bytes, wide)
}

fn pack_line_tokens_for_lang(
    lang: Lang,
    tokens: &mut Vec<u32>,
    line_text: &str,
    utf16_len: usize,
    tok_bytes: &[u8],
    wide: bool,
) -> bool {
    if line_text.len() > MAX_PACKED_OFFSET { return false; }
    let mut cursor = 0usize;
    for_each_line_token(line_text, utf16_len, tok_bytes, wide, |start, end, ty| {
        let ty = crate::fix_token_for_lang(lang, &line_text[start..end], ty);
        if start > cursor {
            tokens.push(start as u32);
        }
        tokens.push((u32::from(ty) << 24) | (end as u32));
        cursor = end;
    });
    true
}

/// Validates `edits` directly against `doc` (bounds, char/surrogate boundaries, inverted ranges,
/// overlaps, and live staging size limits) and returns `Ok(false)` when every edit is a no-op so
/// callers keep [`Engine::Compact`] intact without allocating `Wasm` or losing settled tokens.
pub(super) fn has_effective_edits(
    doc: &CompactDoc,
    edits: &[SessionEdit<'_>],
) -> Result<bool, EditError> {
    if edits.is_empty() {
        return Ok(false);
    }
    let line_count = doc.line_count();
    let mut items = Vec::with_capacity(edits.len());
    for edit in edits {
        let (sl, sc_u16, sc_byte, el, ec_u16, ec_byte) = match edit.range {
            EditRange::LineBytes { start, end } => {
                let s_text = doc
                    .line_str(start.line)
                    .ok_or(EditError::LineOutOfBounds { line: start.line, line_count })?;
                let sc_u16 = checked_byte_to_utf16(
                    start.line,
                    s_text,
                    doc.known_ascii_len(start.line),
                    start.byte,
                )?;
                let e_text = doc
                    .line_str(end.line)
                    .ok_or(EditError::LineOutOfBounds { line: end.line, line_count })?;
                let ec_u16 = checked_byte_to_utf16(
                    end.line,
                    e_text,
                    doc.known_ascii_len(end.line),
                    end.byte,
                )?;
                if (start.line, start.byte) > (end.line, end.byte) {
                    return Err(EditError::InvertedRange);
                }
                (start.line, sc_u16, start.byte, end.line, ec_u16, end.byte)
            }
            EditRange::Utf16 { start, end } => {
                let s_text = doc
                    .line_str(start.line)
                    .ok_or(EditError::LineOutOfBounds { line: start.line, line_count })?;
                let sc_byte = checked_utf16_to_byte(
                    start.line,
                    s_text,
                    doc.known_ascii_len(start.line),
                    start.unit,
                )?;
                let e_text = doc
                    .line_str(end.line)
                    .ok_or(EditError::LineOutOfBounds { line: end.line, line_count })?;
                let ec_byte = checked_utf16_to_byte(
                    end.line,
                    e_text,
                    doc.known_ascii_len(end.line),
                    end.unit,
                )?;
                if (start.line, start.unit) > (end.line, end.unit) {
                    return Err(EditError::InvertedRange);
                }
                (start.line, start.unit, sc_byte, end.line, end.unit, ec_byte)
            }
        };
        items.push(ResolvedEdit {
            sl,
            sc_u16,
            sc_byte,
            el,
            ec_u16,
            ec_byte,
            new_text: Cow::Borrowed(edit.new_text),
        });
    }
    sort_and_check_overlaps(&mut items)?;

    let mut merged_count = 0usize;
    let mut inserted_total = 0usize;
    let mut prev_el: Option<usize> = None;
    let mut prev_ec_byte = 0usize;
    for e in items {
        let a = doc.line_byte_offset(e.sl).unwrap_or(0) + e.sc_byte;
        let b = doc.line_byte_offset(e.el).unwrap_or(0) + e.ec_byte;
        if &doc.text()[a..b] == e.new_text.as_ref() {
            continue;
        }
        if prev_el == Some(e.sl) {
            let gap_len = e.sc_byte.saturating_sub(prev_ec_byte);
            inserted_total = inserted_total
                .checked_add(gap_len)
                .and_then(|n| n.checked_add(e.new_text.len()))
                .ok_or(EditError::TooLarge)?;
            prev_el = Some(e.el);
            prev_ec_byte = e.ec_byte;
        } else {
            merged_count += 1;
            inserted_total =
                inserted_total.checked_add(e.new_text.len()).ok_or(EditError::TooLarge)?;
            prev_el = Some(e.el);
            prev_ec_byte = e.ec_byte;
        }
    }
    if merged_count == 0 {
        return Ok(false);
    }
    let header = merged_count
        .checked_mul(24)
        .and_then(|n| n.checked_add(4))
        .ok_or(EditError::TooLarge)?;
    let total = header.checked_add(inserted_total).ok_or(EditError::TooLarge)?;
    if total > i32::MAX as usize {
        return Err(EditError::TooLarge);
    }
    Ok(true)
}

/// Re-hydrates a compact document into a settled [`Engine::Live`] instance on the pre-edit text
/// so untouched lines above and below an upcoming edit retain their settled tokens (matching the
/// [`super::LineTokens`] contract).
pub(super) fn rehydrate_compact_settled(lang: Lang, doc: &CompactDoc) -> Engine {
    let mut engine = init_engine(lang, doc.text());
    if let Engine::Live { wasm, byte_len, pending, compact_floor, .. } = &mut engine
        && pending.is_some()
    {
        let flushed = catch_unwind(AssertUnwindSafe(|| {
            let _ = wasm.live_run(i32::MAX, 0, 0);
            read_pending(wasm)
        }));
        match flushed {
            Ok(next_pending) => {
                *pending = next_pending;
                if next_pending.is_none() {
                    record_settled_floor(compact_floor, wasm.memory_bytes(), *byte_len);
                }
            }
            Err(_) => return Engine::Faulted,
        }
    }
    engine
}

#[cfg(test)]
#[path = "compact_fast_tests.rs"]
mod compact_fast_tests;
