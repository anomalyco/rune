//! Per-line status, token decoding, text slicing, and UTF-8 / UTF-16 position queries.

use std::ops::Range;

use crate::{Token, Utf16Cursor, Wasm};

use super::edit::{checked_byte_to_utf16, checked_utf16_to_byte};
use super::types::{FLAG_WIDE32, line_ending_from_flags};
use super::{
    EditError, Engine, HighlightSession, LineBytePos, LineEnding, LineStatus, LineTokens, Utf16Pos,
};

impl HighlightSession {
    /// Tokenization status of `line`, or `None` when `line >= line_count()` (including when the
    /// session is [`SessionPhase::Evicted`](super::SessionPhase::Evicted) or
    /// [`SessionPhase::Faulted`](super::SessionPhase::Faulted)).
    pub fn line_status(&mut self, line: usize) -> Option<LineStatus> {
        self.maybe_upgrade_web_engine();
        let max_bytes = self.config.max_line_bytes;
        match &mut self.engine {
            Engine::Plain(doc) => (line < doc.lines.len()).then_some(LineStatus::Plain),
            Engine::Auto(doc) => doc.line_status(line, max_bytes),
            Engine::Live { wasm, line_count, pending, .. } => {
                if line >= *line_count {
                    return None;
                }
                if pending.is_some_and(|c| line >= c.next_line) {
                    return Some(LineStatus::Pending);
                }
                let byte_len = wasm.live_line_byte_len(line as i32) as u32 as usize;
                if max_bytes.is_some_and(|limit| byte_len > limit) {
                    return Some(LineStatus::Plain);
                }
                Some(LineStatus::Ready)
            }
            Engine::Compact(doc) => {
                let byte_len = doc.line_byte_len(line)?;
                if max_bytes.is_some_and(|limit| byte_len > limit) {
                    return Some(LineStatus::Plain);
                }
                Some(LineStatus::Ready)
            }
            Engine::Evicted | Engine::Faulted => None,
        }
    }

    /// Writes `line`'s token runs (line-relative UTF-8 byte ranges, excluding [`Token::NONE`])
    /// into `out` after clearing it, returning the line's [`LineStatus`].
    ///
    /// For [`LineStatus::Pending`], untouched lines below an edit preserve their previous token
    /// records (when within `max_line_bytes`) so views avoid uncolored flashes while background
    /// tokenization catches up; freshly loaded or edited lines yield empty `out`. For
    /// [`LineStatus::Plain`], `out` is always empty.
    pub fn line_tokens_into(
        &mut self,
        line: usize,
        out: &mut Vec<(Range<usize>, Token)>,
    ) -> Option<LineStatus> {
        self.maybe_upgrade_web_engine();
        out.clear();
        let max_bytes = self.config.max_line_bytes;
        let lang = self.lang;
        match &mut self.engine {
            Engine::Plain(doc) => (line < doc.lines.len()).then_some(LineStatus::Plain),
            Engine::Auto(doc) => doc.line_tokens_into(line, max_bytes, out),
            Engine::Live { wasm, line_count, pending, .. } => {
                if line >= *line_count {
                    return None;
                }
                let is_pending = pending.is_some_and(|c| line >= c.next_line);
                let line_i32 = line as i32;
                let byte_len = wasm.live_line_byte_len(line_i32) as u32 as usize;
                if max_bytes.is_some_and(|limit| byte_len > limit) {
                    return Some(if is_pending { LineStatus::Pending } else { LineStatus::Plain });
                }
                let status = if is_pending { LineStatus::Pending } else { LineStatus::Ready };
                let tok_count = wasm.live_line_tok_count(line_i32) as u32 as usize;
                if tok_count == 0 || byte_len == 0 {
                    return Some(status);
                }
                let utf16_len = wasm.live_line_len(line_i32) as u32 as usize;
                let wide = (wasm.live_line_flags(line_i32) & FLAG_WIDE32) != 0;
                let tok_ptr = wasm.live_line_tok_ptr(line_i32) as u32 as usize;
                let text_ptr = wasm.live_line_text_ptr(line_i32) as u32 as usize;
                let Some(tok_bytes_len) = tok_count.checked_mul(if wide { 8 } else { 4 }) else {
                    return Some(if is_pending { LineStatus::Pending } else { LineStatus::Plain });
                };
                let Some((text_bytes, tok_bytes)) =
                    wasm.read_line_and_tokens(text_ptr, byte_len, tok_ptr, tok_bytes_len)
                else {
                    return Some(if is_pending { LineStatus::Pending } else { LineStatus::Plain });
                };
                let Ok(line_text) = std::str::from_utf8(text_bytes) else {
                    return Some(if is_pending { LineStatus::Pending } else { LineStatus::Plain });
                };
                decode_line_tokens(out, line_text, utf16_len, tok_bytes, wide);
                crate::fix_runs_for_lang(lang, line_text, out);
                Some(status)
            }
            Engine::Compact(doc) => {
                let byte_len = doc.line_byte_len(line)?;
                if max_bytes.is_some_and(|limit| byte_len > limit) {
                    return Some(LineStatus::Plain);
                }
                doc.decode_line_into(line, out);
                Some(LineStatus::Ready)
            }
            Engine::Evicted | Engine::Faulted => None,
        }
    }

    /// Allocates and returns [`LineTokens`] for `line`, or `None` when `line >= line_count()`.
    pub fn line_tokens(&mut self, line: usize) -> Option<LineTokens> {
        let mut runs = Vec::new();
        let status = self.line_tokens_into(line, &mut runs)?;
        Some(LineTokens { revision: self.revision, status, runs })
    }

    /// Collects document-relative `(byte_range, Token)` runs across `lines` for every
    /// [`LineStatus::Ready`] line in that range. Lines that are `Pending` or `Plain` contribute
    /// no runs while preserving exact byte offsets for subsequent lines.
    pub fn doc_tokens_in_lines(&mut self, lines: Range<usize>) -> Vec<(Range<usize>, Token)> {
        self.maybe_upgrade_web_engine();
        let lc = self.line_count();
        let start = lines.start.min(lc);
        let end = lines.end.min(lc).max(start);
        let mut out = Vec::new();
        if start == end {
            return out;
        }
        let max_bytes = self.config.max_line_bytes;
        let lang = self.lang;
        match &mut self.engine {
            Engine::Compact(doc) => doc.append_doc_tokens(start, end, max_bytes, &mut out),
            Engine::Auto(doc) => {
                let ready_end = doc.next_pending_line().map_or(end, |n| n.min(end));
                let mut offset = if start < ready_end { doc.line_byte_offset(start).unwrap_or(0) } else { return out };
                for line in start..ready_end {
                    let base = out.len();
                    if doc.line_tokens_into(line, max_bytes, &mut out) != Some(LineStatus::Ready) {
                        out.truncate(base);
                    } else if offset != 0 {
                        for (r, _) in &mut out[base..] { r.start += offset; r.end += offset; }
                    }
                    let len = doc.line_byte_len(line).unwrap_or(0);
                    offset = offset.saturating_add(len).saturating_add(doc.line_ending(line).map_or(0, LineEnding::len_bytes));
                }
            }
            Engine::Live { wasm, pending, .. } => {
                let ready_end = pending.map_or(end, |c| c.next_line.min(end));
                let mut offset = if start < ready_end { live_line_byte_offset(wasm, start) } else { return out };
                for line in start..ready_end {
                    let li = line as i32;
                    let byte_len = wasm.live_line_byte_len(li) as u32 as usize;
                    let raw_flags = wasm.live_line_flags(li);
                    let term = line_ending_from_flags(raw_flags).len_bytes();
                    if byte_len > 0 && max_bytes.is_none_or(|limit| byte_len <= limit) {
                        let tok_count = wasm.live_line_tok_count(li) as u32 as usize;
                        let wide = (raw_flags & FLAG_WIDE32) != 0;
                        if tok_count > 0
                            && let Some(tok_bytes_len) = tok_count.checked_mul(if wide { 8 } else { 4 })
                        {
                            let utf16_len = wasm.live_line_len(li) as u32 as usize;
                            let tok_ptr = wasm.live_line_tok_ptr(li) as u32 as usize;
                            let text_ptr = wasm.live_line_text_ptr(li) as u32 as usize;
                            if let Some((text_bytes, tok_bytes)) =
                                wasm.read_line_and_tokens(text_ptr, byte_len, tok_ptr, tok_bytes_len)
                                && let Ok(line_text) = std::str::from_utf8(text_bytes)
                            {
                                out.reserve(tok_count);
                                for_each_line_token(line_text, utf16_len, tok_bytes, wide, |s, e, ty| {
                                    let ty = crate::fix_token_for_lang(lang, &line_text[s..e], ty);
                                    out.push((offset + s..offset + e, Token(ty)));
                                });
                            }
                        }
                    }
                    offset = offset.saturating_add(byte_len).saturating_add(term);
                }
            }
            Engine::Plain(_) | Engine::Evicted | Engine::Faulted => {}
        }
        out
    }

    /// Zero-copy borrow of `line`'s text excluding its terminator, or `None` if out of bounds.
    pub fn line_text(&mut self, line: usize) -> Option<&str> {
        match &mut self.engine {
            Engine::Plain(doc) => doc.line_str(line),
            Engine::Auto(doc) => doc.line_str(line),
            Engine::Live { wasm, line_count, .. } => {
                if line >= *line_count {
                    return None;
                }
                live_line_str(wasm, line)
            }
            Engine::Compact(doc) => doc.line_str(line),
            Engine::Evicted | Engine::Faulted => None,
        }
    }

    /// Original line terminator of `line`, or `None` if out of bounds.
    pub fn line_ending(&mut self, line: usize) -> Option<LineEnding> {
        match &mut self.engine {
            Engine::Plain(doc) => doc.lines.get(line).map(|l| l.ending),
            Engine::Auto(doc) => doc.line_ending(line),
            Engine::Live { wasm, line_count, .. } => {
                if line >= *line_count {
                    return None;
                }
                Some(line_ending_from_flags(wasm.live_line_flags(line as i32)))
            }
            Engine::Compact(doc) => doc.line_ending(line),
            Engine::Evicted | Engine::Faulted => None,
        }
    }

    /// UTF-8 byte length of `line` excluding its terminator.
    pub fn line_byte_len(&mut self, line: usize) -> Option<usize> {
        match &mut self.engine {
            Engine::Plain(doc) => doc.lines.get(line).map(|l| l.end - l.start),
            Engine::Auto(doc) => doc.line_byte_len(line),
            Engine::Live { wasm, line_count, .. } => {
                if line >= *line_count {
                    return None;
                }
                Some(wasm.live_line_byte_len(line as i32) as u32 as usize)
            }
            Engine::Compact(doc) => doc.line_byte_len(line),
            Engine::Evicted | Engine::Faulted => None,
        }
    }

    /// UTF-16 code-unit length of `line` excluding its terminator.
    pub fn line_utf16_len(&mut self, line: usize) -> Option<usize> {
        match &mut self.engine {
            Engine::Plain(doc) => doc.line_str(line).map(|s| {
                if s.is_ascii() {
                    s.len()
                } else {
                    s.chars().map(char::len_utf16).sum()
                }
            }),
            Engine::Auto(doc) => doc.line_utf16_len(line),
            Engine::Live { wasm, line_count, .. } => {
                if line >= *line_count {
                    return None;
                }
                Some(wasm.live_line_len(line as i32) as u32 as usize)
            }
            Engine::Compact(doc) => doc.line_utf16_len(line),
            Engine::Evicted | Engine::Faulted => None,
        }
    }

    /// Starting whole-document UTF-8 byte offset of `line`, or `None` if out of bounds.
    ///
    /// Runs in `O(line)` time for live sessions (summing line lengths without keeping a separate
    /// offset table). When collecting tokens across many lines, prefer
    /// [`doc_tokens_in_lines`](Self::doc_tokens_in_lines) or accumulate lengths incrementally.
    pub fn line_byte_offset(&mut self, line: usize) -> Option<usize> {
        match &mut self.engine {
            Engine::Plain(doc) => doc.lines.get(line).map(|l| l.start),
            Engine::Auto(doc) => doc.line_byte_offset(line),
            Engine::Live { wasm, line_count, .. } => {
                if line >= *line_count {
                    return None;
                }
                Some(live_line_byte_offset(wasm, line))
            }
            Engine::Compact(doc) => doc.line_byte_offset(line),
            Engine::Evicted | Engine::Faulted => None,
        }
    }

    /// Converts a line-relative UTF-8 byte column to its exact UTF-16 code-unit column.
    pub fn utf8_to_utf16(&mut self, pos: LineBytePos) -> Result<Utf16Pos, EditError> {
        match &mut self.engine {
            Engine::Evicted => Err(EditError::Evicted),
            Engine::Faulted => Err(EditError::Faulted),
            Engine::Plain(doc) => {
                let lc = doc.lines.len();
                let s = doc
                    .line_str(pos.line)
                    .ok_or(EditError::LineOutOfBounds { line: pos.line, line_count: lc })?;
                let unit = checked_byte_to_utf16(pos.line, s, None, pos.byte)?;
                Ok(Utf16Pos::new(pos.line, unit))
            }
            Engine::Auto(doc) => {
                let lc = doc.line_count();
                let s = doc
                    .line_str(pos.line)
                    .ok_or(EditError::LineOutOfBounds { line: pos.line, line_count: lc })?;
                let known = doc.known_ascii_len(pos.line);
                let unit = checked_byte_to_utf16(pos.line, s, known, pos.byte)?;
                Ok(Utf16Pos::new(pos.line, unit))
            }
            Engine::Live { wasm, line_count, .. } => {
                let lc = *line_count;
                if pos.line >= lc {
                    return Err(EditError::LineOutOfBounds { line: pos.line, line_count: lc });
                }
                let utf16_len = wasm.live_line_len(pos.line as i32) as u32 as usize;
                let s = live_line_str(wasm, pos.line).ok_or(EditError::Faulted)?;
                let unit = checked_byte_to_utf16(pos.line, s, Some(utf16_len), pos.byte)?;
                Ok(Utf16Pos::new(pos.line, unit))
            }
            Engine::Compact(doc) => {
                let lc = doc.line_count();
                let s = doc
                    .line_str(pos.line)
                    .ok_or(EditError::LineOutOfBounds { line: pos.line, line_count: lc })?;
                let known = doc.known_ascii_len(pos.line);
                let unit = checked_byte_to_utf16(pos.line, s, known, pos.byte)?;
                Ok(Utf16Pos::new(pos.line, unit))
            }
        }
    }

    /// Converts a line-relative UTF-16 code-unit column to its exact UTF-8 byte column, rejecting
    /// positions that split a UTF-16 surrogate pair.
    pub fn utf16_to_utf8(&mut self, pos: Utf16Pos) -> Result<LineBytePos, EditError> {
        match &mut self.engine {
            Engine::Evicted => Err(EditError::Evicted),
            Engine::Faulted => Err(EditError::Faulted),
            Engine::Plain(doc) => {
                let lc = doc.lines.len();
                let s = doc
                    .line_str(pos.line)
                    .ok_or(EditError::LineOutOfBounds { line: pos.line, line_count: lc })?;
                let byte = checked_utf16_to_byte(pos.line, s, None, pos.unit)?;
                Ok(LineBytePos::new(pos.line, byte))
            }
            Engine::Auto(doc) => {
                let lc = doc.line_count();
                let s = doc
                    .line_str(pos.line)
                    .ok_or(EditError::LineOutOfBounds { line: pos.line, line_count: lc })?;
                let known = doc.known_ascii_len(pos.line);
                let byte = checked_utf16_to_byte(pos.line, s, known, pos.unit)?;
                Ok(LineBytePos::new(pos.line, byte))
            }
            Engine::Live { wasm, line_count, .. } => {
                let lc = *line_count;
                if pos.line >= lc {
                    return Err(EditError::LineOutOfBounds { line: pos.line, line_count: lc });
                }
                let utf16_len = wasm.live_line_len(pos.line as i32) as u32 as usize;
                let s = live_line_str(wasm, pos.line).ok_or(EditError::Faulted)?;
                let byte = checked_utf16_to_byte(pos.line, s, Some(utf16_len), pos.unit)?;
                Ok(LineBytePos::new(pos.line, byte))
            }
            Engine::Compact(doc) => {
                let lc = doc.line_count();
                let s = doc
                    .line_str(pos.line)
                    .ok_or(EditError::LineOutOfBounds { line: pos.line, line_count: lc })?;
                let known = doc.known_ascii_len(pos.line);
                let byte = checked_utf16_to_byte(pos.line, s, known, pos.unit)?;
                Ok(LineBytePos::new(pos.line, byte))
            }
        }
    }

    /// Reconstructs the full document text with each line's original line terminator.
    /// Returns an empty `String` when evicted or faulted.
    pub fn text(&mut self) -> String {
        match &mut self.engine {
            Engine::Plain(doc) => doc.text.clone(),
            Engine::Auto(doc) => doc.text(),
            Engine::Live { wasm, line_count, byte_len, .. } => {
                let mut out = String::with_capacity(*byte_len);
                for line in 0..*line_count {
                    let ending = line_ending_from_flags(wasm.live_line_flags(line as i32));
                    if let Some(s) = live_line_str(wasm, line) {
                        out.push_str(s);
                    }
                    out.push_str(ending.as_str());
                }
                out
            }
            Engine::Compact(doc) => doc.text().to_owned(),
            Engine::Evicted | Engine::Faulted => String::new(),
        }
    }

}

pub(super) fn live_line_str(wasm: &mut Wasm, line: usize) -> Option<&str> {
    let li = line as i32;
    let len = wasm.live_line_byte_len(li) as u32 as usize;
    if len == 0 {
        return Some("");
    }
    let ptr = wasm.live_line_text_ptr(li) as u32 as usize;
    let bytes = wasm.read_line_bytes(ptr, len)?;
    std::str::from_utf8(bytes).ok()
}

fn live_line_byte_offset(wasm: &mut Wasm, line: usize) -> usize {
    (0..line).fold(0usize, |off, l| {
        let li = l as i32;
        let len = wasm.live_line_byte_len(li) as u32 as usize;
        off.saturating_add(len).saturating_add(line_ending_from_flags(wasm.live_line_flags(li)).len_bytes())
    })
}

#[inline]
pub(super) fn for_each_line_token(
    line_text: &str, utf16_len: usize, tok_bytes: &[u8], wide: bool, emit: impl FnMut(usize, usize, u8),
) {
    #[inline(always)]
    fn walk(tok_bytes: &[u8], wide: bool, mut map_end: impl FnMut(usize) -> usize, mut emit: impl FnMut(usize, usize, u8)) {
        let mut start = 0usize;
        if wide {
            for c in tok_bytes.as_chunks::<8>().0 {
                let raw = u32::from_le_bytes([c[0], c[1], c[2], c[3]]) as usize;
                let end = map_end(raw).max(start);
                let ty = u32::from_le_bytes([c[4], c[5], c[6], c[7]]);
                if ty != 0 && end > start && (ty as usize) < Token::COUNT {
                    emit(start, end, ty as u8);
                }
                start = end;
            }
            return;
        }
        for c in tok_bytes.as_chunks::<4>().0 {
            let w = u32::from_le_bytes(*c);
            let end = map_end((w & 0x00ff_ffff) as usize).max(start);
            let ty = w >> 24;
            if ty != 0 && end > start && (ty as usize) < Token::COUNT {
                emit(start, end, ty as u8);
            }
            start = end;
        }
    }
    // Every non-ASCII UTF-8 scalar has len_utf8() > len_utf16(), so equality proves pure ASCII.
    let len = line_text.len();
    if len == utf16_len {
        walk(tok_bytes, wide, |e| e.min(len), emit);
    } else {
        let mut cursor = Utf16Cursor { src: line_text, byte: 0, unit: 0 };
        walk(tok_bytes, wide, |e| cursor.byte_at(e), emit);
    }
}

pub(crate) fn decode_line_tokens(
    out: &mut Vec<(Range<usize>, Token)>,
    line_text: &str,
    utf16_len: usize,
    tok_bytes: &[u8],
    wide: bool,
) {
    out.reserve(tok_bytes.len() / if wide { 8 } else { 4 });
    for_each_line_token(line_text, utf16_len, tok_bytes, wide, |start, end, ty| {
        out.push((start..end, Token(ty)));
    });
}

#[cfg(test)]
impl HighlightSession {
    // Exposes decode_line_tokens to crate-root unit tests while keeping session::query private.
    pub(crate) fn decode_line_tokens_for_test(
        out: &mut Vec<(Range<usize>, Token)>,
        line_text: &str,
        utf16_len: usize,
        tok_bytes: &[u8],
        wide: bool,
    ) {
        decode_line_tokens(out, line_text, utf16_len, tok_bytes, wide);
    }
}
