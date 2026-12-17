//! Incremental edit validation, UTF-8 / UTF-16 boundary checks, CRLF-aware byte edits,
//! native batch staging, and lightweight `Lang::PLAIN` storage.

use std::borrow::Cow;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::compact::{has_effective_edits, rehydrate_compact_settled};
use super::query::live_line_str;
use super::types::line_ending_from_flags;
use super::{
    CompactFloor, EditError, EditReport, Engine, FreezeState, HighlightSession, LineBytePos,
    LineChange, LineEnding, PendingCursor, SessionEdit, can_replace_compacted_live, init_engine,
    read_pending, should_compact,
};

mod live;
mod plain;

#[cfg(test)]
pub(super) use live::merge_resolved_live;
use live::{read_changes, removed_bytes_live, resolve_and_merge_live};
use plain::apply_edits_plain;
pub(super) use plain::PlainDoc;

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
        let res = self.apply_edits_inner(edits);
        self.sync_gauge();
        res
    }

    fn apply_edits_inner(&mut self, edits: &[SessionEdit<'_>]) -> Result<EditReport, EditError> {
        self.maybe_upgrade_web_engine();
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
            Engine::Auto(doc) => {
                let prev_lc = doc.line_count();
                if edits.is_empty() {
                    return Ok(unchanged_report(self.revision, prev_lc, doc.pending_cursor()));
                }
                let changes = doc.apply_edits(edits)?;
                if changes.is_empty() {
                    return Ok(unchanged_report(
                        self.revision,
                        doc.line_count(),
                        doc.pending_cursor(),
                    ));
                }
                self.revision = self.revision.saturating_add(1);
                Ok(EditReport {
                    revision: self.revision,
                    changed: true,
                    previous_line_count: prev_lc,
                    line_count: doc.line_count(),
                    pending: doc.is_pending(),
                    next_pending_line: doc.next_pending_line(),
                    line_changes: changes,
                })
            }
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
                    let stage = wasm.stage_slice_mut(ptr, total);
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
                    wasm.commit_staged(ptr, total);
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
                        let before_cap = wasm.memory_bytes();
                        let need_compact = should_compact(
                            before_cap,
                            next_byte_len,
                            new_lc,
                            *compact_floor,
                            !allow_churn_check,
                        );
                        self.revision = self.revision.saturating_add(1);
                        if need_compact {
                            let current = self.text();
                            let fresh = init_engine(self.lang, &current);
                            return Ok(self.try_replace_compacted_after_edit(
                                fresh,
                                before_cap,
                                prev_lc,
                                new_lc,
                                next_byte_len,
                                next_pending,
                                line_changes,
                            ));
                        }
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
                    Err(_) => {
                        self.engine = Engine::Faulted;
                        self.revision = self.revision.saturating_add(1);
                        Err(EditError::Faulted)
                    }
                }
            }
        }
    }

    /// Installs `fresh` after an edit triggered compaction only when
    /// [`can_replace_compacted_live`] confirms it is a strictly smaller live engine.
    ///
    /// Rejected candidates leave the existing live engine intact and return the incremental
    /// [`EditReport`]; a non-shrinking `Engine::Live` also rebases `compact_floor` to
    /// `before_cap` and `next_byte_len` so subsequent edits do not rebuild repeatedly.
    pub(super) fn try_replace_compacted_after_edit(
        &mut self,
        fresh: Engine,
        before_cap: usize,
        prev_lc: usize,
        new_lc: usize,
        next_byte_len: usize,
        next_pending: Option<PendingCursor>,
        line_changes: Vec<LineChange>,
    ) -> EditReport {
        if can_replace_compacted_live(&fresh, before_cap) {
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            {
                self.web_gen_checked = crate::web_ready_generation();
            }
            self.engine = fresh;
            let Engine::Live { line_count: clc, pending: cp, .. } = &self.engine else {
                unreachable!("can_replace_compacted_live only accepts Engine::Live");
            };
            return EditReport {
                revision: self.revision,
                changed: true,
                previous_line_count: prev_lc,
                line_count: *clc,
                pending: cp.is_some(),
                next_pending_line: cp.map(|c| c.next_line),
                line_changes: vec![LineChange { old_lines: 0..prev_lc, new_lines: 0..*clc }],
            };
        }
        // Leave `compact_floor` untouched on `Faulted`/`Auto` (matching `compact()`) so transient fallbacks can retry.
        if matches!(fresh, Engine::Live { .. })
            && let Engine::Live { compact_floor, .. } = &mut self.engine
        {
            *compact_floor = if next_pending.is_none() {
                CompactFloor::Settled {
                    cap: before_cap,
                    bytes: next_byte_len,
                    freeze: FreezeState::Eligible,
                }
            } else {
                CompactFloor::Initial { bytes: next_byte_len }
            };
        }
        EditReport {
            revision: self.revision,
            changed: true,
            previous_line_count: prev_lc,
            line_count: new_lc,
            pending: next_pending.is_some(),
            next_pending_line: next_pending.map(|c| c.next_line),
            line_changes,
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
            Engine::Auto(doc) => doc.locate_byte_pair(start, end),
            Engine::Plain(doc) => {
                let total = doc.text.len();
                let locate = |offset: usize| -> Result<ByteLoc, EditError> {
                    let idx = doc.line_of_byte(offset);
                    let l = doc
                        .lines
                        .get(idx)
                        .ok_or(EditError::ByteOutOfBounds { offset, len: total })?;
                    check_byte_in_line(idx, l.start, &doc.text[l.start..l.end], l.ending, offset)?
                        .ok_or(EditError::ByteOutOfBounds { offset, len: total })
                };
                Ok((locate(start)?, locate(end)?))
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
pub(super) enum ByteLoc {
    InLine(LineBytePos),
    MidCrlf { line: usize, line_byte_len: usize },
}

pub(super) fn check_byte_in_line(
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

/// Pushes a [`LineChange`] onto `changes`, coalescing into the preceding span whenever the
/// pre-edit range overlaps or touches `last.old_lines.end`.
pub(super) fn push_coalesced_line_change(
    changes: &mut Vec<LineChange>,
    old_lines: Range<usize>,
    new_lines: Range<usize>,
) {
    if let Some(last) = changes.last_mut()
        && old_lines.start <= last.old_lines.end
    {
        last.old_lines.end = last.old_lines.end.max(old_lines.end);
        last.new_lines.start = last.new_lines.start.min(new_lines.start);
        last.new_lines.end = last.new_lines.end.max(new_lines.end);
    } else {
        changes.push(LineChange { old_lines, new_lines });
    }
}

/// Appends `gap` then `tail` to a merged edit's text. A still-borrowed text becomes one exact-size
/// `concat` (a single allocation) rather than `to_mut`'s copy followed by regrowth.
pub(super) fn append_merged(text: &mut Cow<'_, str>, gap: &str, tail: &str) {
    if let Cow::Borrowed(head) = *text {
        *text = Cow::Owned([head, gap, tail].concat());
        return;
    }
    let s = text.to_mut();
    s.reserve(gap.len() + tail.len());
    s.push_str(gap);
    s.push_str(tail);
}
