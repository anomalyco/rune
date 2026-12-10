//! Incremental edit validation, UTF-8 / UTF-16 boundary checks, CRLF-aware byte edits,
//! native batch staging, and lightweight `Lang::PLAIN` storage.

use std::borrow::Cow;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::Wasm;

use super::compact::{has_effective_edits, rehydrate_compact_settled};
use super::query::live_line_str;
use super::types::{EditRange, line_ending_from_flags};
use super::{
    CompactFloor, EditError, EditReport, Engine, HighlightSession, LineBytePos, LineChange,
    LineEnding, PendingCursor, SessionEdit, init_engine, mem_slice, mem_slice_mut, read_pending,
    should_compact,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PlainLine {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) ending: LineEnding,
}

pub(super) struct PlainDoc {
    pub(super) text: String,
    pub(super) lines: Vec<PlainLine>,
}

impl PlainDoc {
    pub(super) fn new(src: &str) -> Self {
        let text = src.to_owned();
        let lines = split_plain_lines(&text);
        Self { text, lines }
    }

    pub(super) fn line_str(&self, line: usize) -> Option<&str> {
        let l = self.lines.get(line)?;
        Some(&self.text[l.start..l.end])
    }

    pub(super) fn memory_bytes(&self) -> usize {
        self.text.capacity() + self.lines.capacity() * size_of::<PlainLine>()
    }

    fn line_of_byte(&self, byte: usize) -> usize {
        let clamped = byte.min(self.text.len());
        let idx = self.lines.partition_point(|l| l.start <= clamped);
        idx.saturating_sub(1)
    }
}

fn split_plain_lines(src: &str) -> Vec<PlainLine> {
    let bytes = src.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                lines.push(PlainLine { start, end: i, ending: LineEnding::Lf });
                i += 1;
                start = i;
            }
            b'\r' => {
                if bytes.get(i + 1) == Some(&b'\n') {
                    lines.push(PlainLine { start, end: i, ending: LineEnding::Crlf });
                    i += 2;
                } else {
                    lines.push(PlainLine { start, end: i, ending: LineEnding::Cr });
                    i += 1;
                }
                start = i;
            }
            _ => i += 1,
        }
    }
    lines.push(PlainLine { start, end: bytes.len(), ending: LineEnding::None });
    lines
}


impl HighlightSession {
    /// Applies one incremental edit. Does not run tokenization; call [`step`](Self::step) or
    /// [`flush`](Self::flush) afterward with the active viewport and budget.
    pub fn apply_edit(&mut self, edit: SessionEdit<'_>) -> Result<EditReport, EditError> {
        self.apply_edits(&[edit])
    }

    /// Validates, sorts, deduplicates no-ops, merges same-line entries, and applies a batch of
    /// non-overlapping pre-edit replacements.
    ///
    /// No-op batches leave [`revision`](Self::revision) unchanged and report `changed: false`.
    pub fn apply_edits(&mut self, edits: &[SessionEdit<'_>]) -> Result<EditReport, EditError> {
        if let Engine::Compact(doc) = &self.engine {
            if !has_effective_edits(doc, edits)? {
                return Ok(unchanged_report(self.revision, doc.line_count(), None));
            }
            let live = rehydrate_compact_settled(self.lang, doc);
            if matches!(live, Engine::Faulted) {
                self.engine = Engine::Faulted;
                self.revision = self.revision.saturating_add(1);
                return Err(EditError::Faulted);
            }
            self.engine = live;
        }
        match &mut self.engine {
            Engine::Evicted => Err(EditError::Evicted),
            Engine::Faulted => Err(EditError::Faulted),
            Engine::Compact(_) => unreachable!("compact engine re-hydrated above"),
            Engine::Plain(doc) => {
                let prev_lc = doc.lines.len();
                if edits.is_empty() {
                    return Ok(unchanged_report(self.revision, prev_lc, None));
                }
                let changes = apply_edits_plain(doc, edits)?;
                if changes.is_empty() {
                    return Ok(unchanged_report(self.revision, doc.lines.len(), None));
                }
                self.revision = self.revision.saturating_add(1);
                Ok(EditReport {
                    revision: self.revision,
                    changed: true,
                    previous_line_count: prev_lc,
                    line_count: doc.lines.len(),
                    pending: false,
                    next_pending_line: None,
                    line_changes: changes,
                })
            }
            Engine::Live { wasm, line_count, byte_len, pending, compact_floor } => {
                let prev_lc = *line_count;
                if edits.is_empty() {
                    return Ok(unchanged_report(self.revision, prev_lc, *pending));
                }
                let merged = resolve_and_merge_live(wasm, prev_lc, edits)?;
                if merged.is_empty() {
                    return Ok(unchanged_report(self.revision, prev_lc, *pending));
                }
                let mut removed_total = 0usize;
                let mut inserted_total = 0usize;
                for e in &merged {
                    removed_total = removed_total.saturating_add(removed_bytes_live(wasm, e));
                    inserted_total = inserted_total.saturating_add(e.new_text.len());
                }
                let header = merged
                    .len()
                    .checked_mul(24)
                    .and_then(|n| n.checked_add(4))
                    .ok_or(EditError::TooLarge)?;
                let total = header.checked_add(inserted_total).ok_or(EditError::TooLarge)?;
                if total > i32::MAX as usize {
                    return Err(EditError::TooLarge);
                }
                let next_byte_len =
                    (*byte_len).saturating_sub(removed_total).saturating_add(inserted_total);

                let staged = catch_unwind(AssertUnwindSafe(|| {
                    let ptr = wasm.live_stage(total as i32) as u32 as usize;
                    let stage = mem_slice_mut(&mut wasm.mem, ptr, total)
                        .unwrap_or_else(|| crate::rt::trap());
                    stage[0..4].copy_from_slice(&(merged.len() as u32).to_le_bytes());
                    let mut text_off = header;
                    for (i, e) in merged.iter().enumerate() {
                        let at = 4 + i * 24;
                        stage[at..at + 4].copy_from_slice(&(e.sl as u32).to_le_bytes());
                        stage[at + 4..at + 8].copy_from_slice(&(e.sc_u16 as u32).to_le_bytes());
                        stage[at + 8..at + 12].copy_from_slice(&(e.el as u32).to_le_bytes());
                        stage[at + 12..at + 16].copy_from_slice(&(e.ec_u16 as u32).to_le_bytes());
                        stage[at + 16..at + 20].copy_from_slice(&(text_off as u32).to_le_bytes());
                        stage[at + 20..at + 24]
                            .copy_from_slice(&(e.new_text.len() as u32).to_le_bytes());
                        if !e.new_text.is_empty() {
                            stage[text_off..text_off + e.new_text.len()]
                                .copy_from_slice(e.new_text.as_bytes());
                            text_off += e.new_text.len();
                        }
                    }
                    wasm.live_apply_edits(ptr as i32, 0);
                    let new_lc = wasm.live_line_count() as u32 as usize;
                    let next_pending = read_pending(wasm);
                    let changes = read_changes(wasm);
                    (new_lc, next_pending, changes)
                }));

                match staged {
                    Ok((new_lc, next_pending, line_changes)) => {
                        *line_count = new_lc;
                        *byte_len = next_byte_len;
                        *pending = next_pending;
                        // Track peak length before first settle so paste-then-delete reclaims;
                        // if an already-settled doc grows significantly, wait for it to settle
                        // before judging token-buffer growth as bloat.
                        let allow_churn_check = match compact_floor {
                            CompactFloor::Initial { bytes } => {
                                *bytes = (*bytes).max(next_byte_len);
                                false
                            }
                            CompactFloor::Settled { bytes, .. } if next_byte_len > *bytes => {
                                if next_byte_len >= bytes.saturating_mul(2) {
                                    *compact_floor = CompactFloor::Initial { bytes: next_byte_len };
                                    false
                                } else {
                                    true
                                }
                            }
                            CompactFloor::Settled { .. } => true,
                        };
                        let need_compact = should_compact(
                            wasm.mem.capacity(),
                            next_byte_len,
                            new_lc,
                            *compact_floor,
                            !allow_churn_check,
                        );
                        self.revision = self.revision.saturating_add(1);
                        if need_compact {
                            let current = self.text();
                            self.engine = init_engine(self.lang, &current);
                            match &self.engine {
                                Engine::Live { line_count: clc, pending: cp, .. } => {
                                    Ok(EditReport {
                                        revision: self.revision,
                                        changed: true,
                                        previous_line_count: prev_lc,
                                        line_count: *clc,
                                        pending: cp.is_some(),
                                        next_pending_line: cp.map(|c| c.next_line),
                                        line_changes: vec![LineChange {
                                            old_lines: 0..prev_lc,
                                            new_lines: 0..*clc,
                                        }],
                                    })
                                }
                                _ => Err(EditError::Faulted),
                            }
                        } else {
                            Ok(EditReport {
                                revision: self.revision,
                                changed: true,
                                previous_line_count: prev_lc,
                                line_count: new_lc,
                                pending: next_pending.is_some(),
                                next_pending_line: next_pending.map(|c| c.next_line),
                                line_changes,
                            })
                        }
                    }
                    Err(_) => {
                        self.engine = Engine::Faulted;
                        self.revision = self.revision.saturating_add(1);
                        Err(EditError::Faulted)
                    }
                }
            }
        }
    }

    /// Applies an edit addressed by whole-document UTF-8 byte offsets (including original line
    /// terminators). Offsets splitting an existing `\r\n` pair, or edits forming a new `\r\n`
    /// across adjacent `\r` and `\n` terminators, are widened so line breaks coalesce identically
    /// across `Live`, `Plain`, and fresh sessions.
    pub fn apply_byte_edit(
        &mut self,
        range: Range<usize>,
        new_text: &str,
    ) -> Result<EditReport, EditError> {
        match &self.engine {
            Engine::Evicted => return Err(EditError::Evicted),
            Engine::Faulted => return Err(EditError::Faulted),
            _ => {}
        }
        if range.start > range.end {
            return Err(EditError::InvertedRange);
        }
        let total = self.byte_len();
        if range.end > total {
            return Err(EditError::ByteOutOfBounds { offset: range.end, len: total });
        }
        let (start_loc, end_loc) = self.locate_byte_pair(range.start, range.end)?;
        let (mut start_pos, mut prepend_cr) = match start_loc {
            ByteLoc::InLine(pos) => (pos, false),
            ByteLoc::MidCrlf { line, line_byte_len } => {
                (LineBytePos::new(line, line_byte_len), true)
            }
        };
        let (mut end_pos, mut append_lf) = match end_loc {
            ByteLoc::InLine(pos) => (pos, false),
            ByteLoc::MidCrlf { line, .. } => (LineBytePos::new(line + 1, 0), true),
        };
        let after_cr = !prepend_cr
            && start_pos.byte == 0
            && start_pos.line > 0
            && self.line_ending(start_pos.line - 1) == Some(LineEnding::Cr);
        let before_lf = !append_lf
            && self.line_byte_len(end_pos.line) == Some(end_pos.byte)
            && self.line_ending(end_pos.line) == Some(LineEnding::Lf);
        let starts_lf = new_text.starts_with('\n') || (new_text.is_empty() && append_lf);
        let ends_cr = new_text.ends_with('\r') || (new_text.is_empty() && prepend_cr);
        let joins_cr_lf = after_cr && before_lf && new_text.is_empty();
        if after_cr && (starts_lf || joins_cr_lf) {
            let prev = start_pos.line - 1;
            let prev_len = self.line_byte_len(prev).unwrap_or(0);
            start_pos = LineBytePos::new(prev, prev_len);
            prepend_cr = true;
        }
        if before_lf && (ends_cr || joins_cr_lf) {
            end_pos = LineBytePos::new(end_pos.line + 1, 0);
            append_lf = true;
        }
        if !prepend_cr && !append_lf {
            return self.apply_edit(SessionEdit::from_line_bytes(start_pos, end_pos, new_text));
        }
        let mut adjusted = String::with_capacity(
            new_text.len() + usize::from(prepend_cr) + usize::from(append_lf),
        );
        if prepend_cr {
            adjusted.push('\r');
        }
        adjusted.push_str(new_text);
        if append_lf {
            adjusted.push('\n');
        }
        self.apply_edit(SessionEdit::from_line_bytes(start_pos, end_pos, &adjusted))
    }


    fn locate_byte_pair(
        &mut self,
        start: usize,
        end: usize,
    ) -> Result<(ByteLoc, ByteLoc), EditError> {
        let mut start_loc = None;
        let mut end_loc = None;
        match &mut self.engine {
            Engine::Plain(doc) => {
                for (idx, l) in doc.lines.iter().enumerate() {
                    if start_loc.is_none()
                        && let Some(loc) =
                            check_byte_in_line(idx, l.start, &doc.text[l.start..l.end], l.ending, start)?
                    {
                        start_loc = Some(loc);
                    }
                    if end_loc.is_none()
                        && let Some(loc) =
                            check_byte_in_line(idx, l.start, &doc.text[l.start..l.end], l.ending, end)?
                    {
                        end_loc = Some(loc);
                        break;
                    }
                }
                let total = doc.text.len();
                Ok((
                    start_loc.ok_or(EditError::ByteOutOfBounds { offset: start, len: total })?,
                    end_loc.ok_or(EditError::ByteOutOfBounds { offset: end, len: total })?,
                ))
            }
            Engine::Live { wasm, line_count, byte_len, .. } => {
                let mut line_start = 0usize;
                for idx in 0..*line_count {
                    let li = idx as i32;
                    let len = wasm.live_line_byte_len(li) as u32 as usize;
                    let ending = line_ending_from_flags(wasm.live_line_flags(li));
                    let line_end = line_start.saturating_add(len);
                    let next_start = line_end.saturating_add(ending.len_bytes());
                    if start_loc.is_none() && (start < next_start || start == line_end) {
                        let s = live_line_str(wasm, idx).ok_or(EditError::Faulted)?;
                        start_loc = check_byte_in_line(idx, line_start, s, ending, start)?;
                    }
                    if end_loc.is_none() && (end < next_start || end == line_end) {
                        let s = live_line_str(wasm, idx).ok_or(EditError::Faulted)?;
                        end_loc = check_byte_in_line(idx, line_start, s, ending, end)?;
                        if end_loc.is_some() {
                            break;
                        }
                    }
                    line_start = next_start;
                }
                let total = *byte_len;
                Ok((
                    start_loc.ok_or(EditError::ByteOutOfBounds { offset: start, len: total })?,
                    end_loc.ok_or(EditError::ByteOutOfBounds { offset: end, len: total })?,
                ))
            }
            Engine::Compact(doc) => {
                let total = doc.byte_len();
                let locate = |offset: usize| -> Result<ByteLoc, EditError> {
                    let idx = doc.line_of_byte(offset);
                    let line_start = doc.line_byte_offset(idx).unwrap_or(0);
                    let s = doc.line_str(idx).unwrap_or("");
                    let ending = doc.line_ending(idx).unwrap_or(LineEnding::None);
                    check_byte_in_line(idx, line_start, s, ending, offset)?
                        .ok_or(EditError::ByteOutOfBounds { offset, len: total })
                };
                Ok((locate(start)?, locate(end)?))
            }
            Engine::Evicted => Err(EditError::Evicted),
            Engine::Faulted => Err(EditError::Faulted),
        }
    }
}

fn unchanged_report(
    revision: u64,
    line_count: usize,
    pending: Option<PendingCursor>,
) -> EditReport {
    EditReport {
        revision,
        changed: false,
        previous_line_count: line_count,
        line_count,
        pending: pending.is_some(),
        next_pending_line: pending.map(|c| c.next_line),
        line_changes: Vec::new(),
    }
}

#[derive(Clone, Copy)]
enum ByteLoc {
    InLine(LineBytePos),
    MidCrlf { line: usize, line_byte_len: usize },
}

fn check_byte_in_line(
    line: usize,
    line_start: usize,
    line_text: &str,
    ending: LineEnding,
    offset: usize,
) -> Result<Option<ByteLoc>, EditError> {
    let line_end = line_start + line_text.len();
    if offset <= line_end {
        let col = offset - line_start;
        if !line_text.is_char_boundary(col) {
            return Err(EditError::InvalidCharBoundary { offset });
        }
        return Ok(Some(ByteLoc::InLine(LineBytePos::new(line, col))));
    }
    if ending == LineEnding::Crlf && offset == line_end + 1 {
        return Ok(Some(ByteLoc::MidCrlf { line, line_byte_len: line_text.len() }));
    }
    Ok(None)
}


fn read_changes(wasm: &mut Wasm) -> Vec<LineChange> {
    let base = wasm.live_changes_ptr() as u32 as usize;
    let Some(header) = mem_slice(&wasm.mem, base, 4) else {
        return Vec::new();
    };
    let count = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let Some(body_len) = count.checked_mul(16) else {
        return Vec::new();
    };
    let Some(body_start) = base.checked_add(4) else {
        return Vec::new();
    };
    let Some(body) = mem_slice(&wasm.mem, body_start, body_len) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(count);
    for c in body.as_chunks::<16>().0 {
        let w = |o: usize| u32::from_le_bytes([c[o], c[o + 1], c[o + 2], c[o + 3]]) as usize;
        out.push(LineChange { old_lines: w(0)..w(4), new_lines: w(8)..w(12) });
    }
    out
}


pub(super) fn checked_byte_to_utf16(
    line: usize,
    s: &str,
    known_utf16_len: Option<usize>,
    byte: usize,
) -> Result<usize, EditError> {
    if byte > s.len() {
        return Err(EditError::ColumnOutOfBounds { line, column: byte, line_len: s.len() });
    }
    if !s.is_char_boundary(byte) {
        return Err(EditError::InvalidCharBoundary { offset: byte });
    }
    if known_utf16_len == Some(s.len()) || s.is_ascii() {
        return Ok(byte);
    }
    Ok(s[..byte].chars().map(char::len_utf16).sum())
}

pub(super) fn checked_utf16_to_byte(
    line: usize,
    s: &str,
    known_utf16_len: Option<usize>,
    unit: usize,
) -> Result<usize, EditError> {
    if let Some(u16_len) = known_utf16_len {
        if unit > u16_len {
            return Err(EditError::ColumnOutOfBounds { line, column: unit, line_len: u16_len });
        }
        if u16_len == s.len() {
            return Ok(unit);
        }
    } else if s.is_ascii() {
        return if unit <= s.len() {
            Ok(unit)
        } else {
            Err(EditError::ColumnOutOfBounds { line, column: unit, line_len: s.len() })
        };
    }
    let mut cur = 0usize;
    for (byte, ch) in s.char_indices() {
        if cur == unit {
            return Ok(byte);
        }
        let next = cur + ch.len_utf16();
        if next > unit {
            return Err(EditError::SplitsSurrogatePair { line, unit });
        }
        cur = next;
    }
    if cur == unit {
        Ok(s.len())
    } else {
        Err(EditError::ColumnOutOfBounds { line, column: unit, line_len: cur })
    }
}

pub(super) struct ResolvedEdit<'a> {
    pub(super) sl: usize,
    pub(super) sc_u16: usize,
    pub(super) sc_byte: usize,
    pub(super) el: usize,
    pub(super) ec_u16: usize,
    pub(super) ec_byte: usize,
    pub(super) new_text: Cow<'a, str>,
}

pub(super) fn sort_and_check_overlaps(items: &mut [ResolvedEdit<'_>]) -> Result<(), EditError> {
    // Valid batches have strictly disjoint ranges; any equal keys fail the overlap check below.
    items.sort_unstable_by_key(|e| (e.sl, e.sc_u16, e.el, e.ec_u16));
    for pair in items.windows(2) {
        let (prev, cur) = (&pair[0], &pair[1]);
        if prev.el > cur.sl || (prev.el == cur.sl && prev.ec_u16 > cur.sc_u16) {
            return Err(EditError::OverlappingEdits);
        }
        if prev.sl == cur.sl
            && prev.sc_u16 == cur.sc_u16
            && prev.el == cur.el
            && prev.ec_u16 == cur.ec_u16
            && prev.sl == prev.el
            && prev.sc_u16 == prev.ec_u16
        {
            return Err(EditError::OverlappingEdits);
        }
    }
    Ok(())
}

/// Appends `gap` then `tail` to a merged edit's text. A still-borrowed text becomes one exact-size
/// `concat` (a single allocation) rather than `to_mut`'s copy followed by regrowth.
fn append_merged(text: &mut Cow<'_, str>, gap: &str, tail: &str) {
    if let Cow::Borrowed(head) = *text {
        *text = Cow::Owned([head, gap, tail].concat());
        return;
    }
    let s = text.to_mut();
    s.reserve(gap.len() + tail.len());
    s.push_str(gap);
    s.push_str(tail);
}

fn resolve_and_merge_live<'a>(
    wasm: &mut Wasm,
    line_count: usize,
    edits: &[SessionEdit<'a>],
) -> Result<Vec<ResolvedEdit<'a>>, EditError> {
    let mut items = Vec::with_capacity(edits.len());
    for edit in edits {
        let (sl, sc_u16, sc_byte, el, ec_u16, ec_byte) = match edit.range {
            EditRange::LineBytes { start, end } => {
                if start.line >= line_count {
                    return Err(EditError::LineOutOfBounds { line: start.line, line_count });
                }
                if end.line >= line_count {
                    return Err(EditError::LineOutOfBounds { line: end.line, line_count });
                }
                let s_u16_len = wasm.live_line_len(start.line as i32) as u32 as usize;
                let s_text = live_line_str(wasm, start.line).ok_or(EditError::Faulted)?;
                let sc_u16 = checked_byte_to_utf16(start.line, s_text, Some(s_u16_len), start.byte)?;
                let e_u16_len = wasm.live_line_len(end.line as i32) as u32 as usize;
                let e_text = live_line_str(wasm, end.line).ok_or(EditError::Faulted)?;
                let ec_u16 = checked_byte_to_utf16(end.line, e_text, Some(e_u16_len), end.byte)?;
                if (start.line, start.byte) > (end.line, end.byte) {
                    return Err(EditError::InvertedRange);
                }
                (start.line, sc_u16, start.byte, end.line, ec_u16, end.byte)
            }
            EditRange::Utf16 { start, end } => {
                if start.line >= line_count {
                    return Err(EditError::LineOutOfBounds { line: start.line, line_count });
                }
                if end.line >= line_count {
                    return Err(EditError::LineOutOfBounds { line: end.line, line_count });
                }
                let s_u16_len = wasm.live_line_len(start.line as i32) as u32 as usize;
                let s_text = live_line_str(wasm, start.line).ok_or(EditError::Faulted)?;
                let sc_byte = checked_utf16_to_byte(start.line, s_text, Some(s_u16_len), start.unit)?;
                let e_u16_len = wasm.live_line_len(end.line as i32) as u32 as usize;
                let e_text = live_line_str(wasm, end.line).ok_or(EditError::Faulted)?;
                let ec_byte = checked_utf16_to_byte(end.line, e_text, Some(e_u16_len), end.unit)?;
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

    let mut merged: Vec<ResolvedEdit<'a>> = Vec::with_capacity(items.len());
    for e in items {
        if is_noop_live(wasm, &e) {
            continue;
        }
        // The native `liveApplyEdits` batch contract requires at most one entry ending/starting
        // on the same line, matching `@pierre/highlights`'s host batch preparation.
        if let Some(prev) = merged.last_mut()
            && prev.el == e.sl
        {
            let gap = live_line_str(wasm, e.sl)
                .and_then(|s| s.get(prev.ec_byte..e.sc_byte))
                .unwrap_or("");
            append_merged(&mut prev.new_text, gap, &e.new_text);
            prev.el = e.el;
            prev.ec_u16 = e.ec_u16;
            prev.ec_byte = e.ec_byte;
        } else {
            merged.push(e);
        }
    }
    Ok(merged)
}

fn removed_bytes_live(wasm: &mut Wasm, e: &ResolvedEdit<'_>) -> usize {
    if e.sl == e.el {
        return e.ec_byte - e.sc_byte;
    }
    let first_len = wasm.live_line_byte_len(e.sl as i32) as u32 as usize;
    let first_term = line_ending_from_flags(wasm.live_line_flags(e.sl as i32)).len_bytes();
    let mut total = (first_len - e.sc_byte) + first_term;
    for l in (e.sl + 1)..e.el {
        let li = l as i32;
        total += wasm.live_line_byte_len(li) as u32 as usize;
        total += line_ending_from_flags(wasm.live_line_flags(li)).len_bytes();
    }
    total + e.ec_byte
}

fn is_noop_live(wasm: &mut Wasm, e: &ResolvedEdit<'_>) -> bool {
    let range_bytes = removed_bytes_live(wasm, e);
    if range_bytes != e.new_text.len() {
        return false;
    }
    if range_bytes == 0 {
        return true;
    }
    let target = e.new_text.as_bytes();
    let mut offset = 0usize;
    for line in e.sl..=e.el {
        let Some(text) = live_line_str(wasm, line) else {
            return false;
        };
        let a = if line == e.sl { e.sc_byte } else { 0 };
        let b = if line == e.el { e.ec_byte } else { text.len() };
        let Some(slice) = text.get(a..b) else {
            return false;
        };
        if !target.get(offset..).is_some_and(|t| t.starts_with(slice.as_bytes())) {
            return false;
        }
        offset += slice.len();
        if line < e.el {
            let term = line_ending_from_flags(wasm.live_line_flags(line as i32)).as_str();
            if !target.get(offset..).is_some_and(|t| t.starts_with(term.as_bytes())) {
                return false;
            }
            offset += term.len();
        }
    }
    offset == target.len()
}

fn apply_edits_plain(
    doc: &mut PlainDoc,
    edits: &[SessionEdit<'_>],
) -> Result<Vec<LineChange>, EditError> {
    let line_count = doc.lines.len();
    let mut items = Vec::with_capacity(edits.len());
    for edit in edits {
        let (sl, sc_u16, sc_byte, el, ec_u16, ec_byte) = match edit.range {
            EditRange::LineBytes { start, end } => {
                let s_text = doc
                    .line_str(start.line)
                    .ok_or(EditError::LineOutOfBounds { line: start.line, line_count })?;
                let sc_u16 = checked_byte_to_utf16(start.line, s_text, None, start.byte)?;
                let e_text = doc
                    .line_str(end.line)
                    .ok_or(EditError::LineOutOfBounds { line: end.line, line_count })?;
                let ec_u16 = checked_byte_to_utf16(end.line, e_text, None, end.byte)?;
                if (start.line, start.byte) > (end.line, end.byte) {
                    return Err(EditError::InvertedRange);
                }
                (start.line, sc_u16, start.byte, end.line, ec_u16, end.byte)
            }
            EditRange::Utf16 { start, end } => {
                let s_text = doc
                    .line_str(start.line)
                    .ok_or(EditError::LineOutOfBounds { line: start.line, line_count })?;
                let sc_byte = checked_utf16_to_byte(start.line, s_text, None, start.unit)?;
                let e_text = doc
                    .line_str(end.line)
                    .ok_or(EditError::LineOutOfBounds { line: end.line, line_count })?;
                let ec_byte = checked_utf16_to_byte(end.line, e_text, None, end.unit)?;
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

    let mut merged: Vec<ResolvedEdit<'_>> = Vec::with_capacity(items.len());
    for e in items {
        let a = doc.lines[e.sl].start + e.sc_byte;
        let b = doc.lines[e.el].start + e.ec_byte;
        if doc.text[a..b] == *e.new_text {
            continue;
        }
        if let Some(prev) = merged.last_mut()
            && prev.el == e.sl
        {
            let gap_start = doc.lines[e.sl].start + prev.ec_byte;
            let gap_end = doc.lines[e.sl].start + e.sc_byte;
            append_merged(&mut prev.new_text, &doc.text[gap_start..gap_end], &e.new_text);
            prev.el = e.el;
            prev.ec_u16 = e.ec_u16;
            prev.ec_byte = e.ec_byte;
        } else {
            merged.push(e);
        }
    }
    if merged.is_empty() {
        return Ok(Vec::new());
    }

    let mut next_text = String::with_capacity(doc.text.len());
    let mut spans = Vec::with_capacity(merged.len());
    let mut cur = 0usize;
    for e in &merged {
        let a = doc.lines[e.sl].start + e.sc_byte;
        let b = doc.lines[e.el].start + e.ec_byte;
        next_text.push_str(&doc.text[cur..a]);
        let new_start_byte = next_text.len();
        next_text.push_str(&e.new_text);
        let new_end_byte = next_text.len();
        spans.push((e.sl..e.el + 1, new_start_byte, new_end_byte));
        cur = b;
    }
    next_text.push_str(&doc.text[cur..]);
    doc.text = next_text;
    doc.lines = split_plain_lines(&doc.text);

    let mut changes = Vec::with_capacity(spans.len());
    for (old_lines, new_start_byte, new_end_byte) in spans {
        let ns = doc.line_of_byte(new_start_byte);
        let ne = (doc.line_of_byte(new_end_byte) + 1).min(doc.lines.len());
        changes.push(LineChange { old_lines, new_lines: ns..ne });
    }
    Ok(changes)
}
