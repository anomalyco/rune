//! Incremental [`Lang::AUTO`](crate::Lang::AUTO) session document: compact per-line lexical state,
//! early state convergence, sub-line byte-budget preemption, stale-token preservation on untouched
//! lines below an edit, and exact `O(1)` `memory_bytes()` accounting with zero Wasm arena overhead.

use std::borrow::Cow;
use std::ops::Range;

use crate::Token;
use crate::auto::{
    AutoRun, LexCtx, LineState, ScanState, lex_line_slice, next_line_span,
};

use super::edit::{
    ByteLoc, ResolvedEdit, append_merged, check_byte_in_line, checked_byte_to_utf16,
    checked_utf16_to_byte, sort_and_check_overlaps,
};
use super::types::EditRange;
use super::{
    EditError, LineChange, LineEnding, LineStatus, PendingCursor, SessionEdit, SessionPhase,
    StepBudget, StepResult,
};

struct AutoLine {
    text: Box<str>,
    ending: LineEnding,
    ascii: bool,
    utf16_len: usize,
    in_state: LineState,
    out_state: LineState,
    tokenized: bool,
    dirty: bool,
    tokens: Box<[AutoRun]>,
}

impl AutoLine {
    fn new_dirty(text: &str, ending: LineEnding) -> Self {
        let ascii = text.is_ascii();
        let utf16_len = if ascii { text.len() } else { text.chars().map(char::len_utf16).sum() };
        Self {
            text: text.into(),
            ending,
            ascii,
            utf16_len,
            in_state: LineState::Normal,
            out_state: LineState::Normal,
            tokenized: false,
            dirty: true,
            tokens: Box::default(),
        }
    }

    fn new_settled_empty(ending: LineEnding) -> Self {
        Self {
            text: "".into(),
            ending,
            ascii: true,
            utf16_len: 0,
            in_state: LineState::Normal,
            out_state: LineState::Normal,
            tokenized: true,
            dirty: false,
            tokens: Box::default(),
        }
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        self.text.len() + self.tokens.len() * size_of::<AutoRun>()
    }

    #[inline]
    fn known_ascii_len(&self) -> Option<usize> {
        self.ascii.then_some(self.text.len())
    }
}

struct AutoMidLine {
    line: usize,
    byte_offset: usize,
    state: ScanState,
    ctx: LexCtx,
    in_state: LineState,
    runs: Vec<AutoRun>,
}

pub(super) struct AutoDoc {
    lines: Vec<AutoLine>,
    byte_len: usize,
    content_heap_bytes: usize,
    next_pending: Option<usize>,
    mid_line: Option<AutoMidLine>,
}

impl AutoDoc {
    pub(super) fn new(src: &str) -> Self {
        if src.is_empty() {
            return Self {
                lines: vec![AutoLine::new_settled_empty(LineEnding::None)],
                byte_len: 0,
                content_heap_bytes: 0,
                next_pending: None,
                mid_line: None,
            };
        }
        let bytes = src.as_bytes();
        let mut lines = Vec::with_capacity(bytes.len() / 40 + 1);
        let mut content_heap_bytes = 0usize;
        let mut start = 0usize;
        loop {
            let (end, next_start, ending) = next_line_span(bytes, start);
            let entry = AutoLine::new_dirty(&src[start..end], ending);
            content_heap_bytes += entry.heap_bytes();
            lines.push(entry);
            if ending == LineEnding::None {
                break;
            }
            start = next_start;
        }
        Self {
            lines,
            byte_len: src.len(),
            content_heap_bytes,
            next_pending: Some(0),
            mid_line: None,
        }
    }

    #[inline]
    pub(super) fn line_count(&self) -> usize { self.lines.len() }

    #[inline]
    pub(super) fn byte_len(&self) -> usize { self.byte_len }

    #[inline]
    pub(super) fn memory_bytes(&self) -> usize {
        let mid_bytes =
            self.mid_line.as_ref().map_or(0, |m| m.runs.capacity() * size_of::<AutoRun>());
        self.lines.capacity() * size_of::<AutoLine>() + self.content_heap_bytes + mid_bytes
    }

    #[inline]
    pub(super) fn is_pending(&self) -> bool { self.next_pending.is_some() }

    #[inline]
    pub(super) fn next_pending_line(&self) -> Option<usize> { self.next_pending }

    #[inline]
    pub(super) fn pending_cursor(&self) -> Option<PendingCursor> {
        self.next_pending.map(|next_line| {
            let (mid_line, scanned_bytes) = match &self.mid_line {
                Some(m) if m.line == next_line => (true, m.byte_offset),
                _ => (false, 0),
            };
            PendingCursor { next_line, mid_line, scanned_bytes }
        })
    }

    #[inline]
    pub(super) fn phase(&self) -> SessionPhase {
        match self.next_pending {
            None => SessionPhase::Ready,
            Some(next_line) => SessionPhase::Pending {
                next_line,
                mid_line: self.mid_line.as_ref().is_some_and(|m| m.line == next_line),
            },
        }
    }

    #[inline]
    pub(super) fn is_viewport_ready(&self, vp_end: usize) -> bool { self.next_pending.is_none_or(|n| n >= vp_end) }

    #[inline]
    pub(super) fn line_str(&self, line: usize) -> Option<&str> { self.lines.get(line).map(|l| &*l.text) }

    #[inline]
    pub(super) fn line_ending(&self, line: usize) -> Option<LineEnding> { self.lines.get(line).map(|l| l.ending) }

    #[inline]
    pub(super) fn line_byte_len(&self, line: usize) -> Option<usize> { self.lines.get(line).map(|l| l.text.len()) }

    #[inline]
    pub(super) fn line_utf16_len(&self, line: usize) -> Option<usize> { self.lines.get(line).map(|l| l.utf16_len) }

    #[inline]
    pub(super) fn known_ascii_len(&self, line: usize) -> Option<usize> { self.lines.get(line).and_then(AutoLine::known_ascii_len) }

    pub(super) fn line_byte_offset(&self, line: usize) -> Option<usize> {
        if line >= self.lines.len() {
            return None;
        }
        let mut offset = 0usize;
        for l in &self.lines[..line] {
            offset = offset.saturating_add(l.text.len() + l.ending.len_bytes());
        }
        Some(offset)
    }

    pub(super) fn text(&self) -> String {
        let mut out = String::with_capacity(self.byte_len);
        for l in &self.lines {
            out.push_str(&l.text);
            out.push_str(l.ending.as_str());
        }
        out
    }

    pub(super) fn line_status(&self, line: usize, max_bytes: Option<usize>) -> Option<LineStatus> {
        let entry = self.lines.get(line)?;
        if self.next_pending.is_some_and(|n| line >= n) {
            return Some(LineStatus::Pending);
        }
        if max_bytes.is_some_and(|limit| entry.text.len() > limit) {
            return Some(LineStatus::Plain);
        }
        Some(LineStatus::Ready)
    }

    pub(super) fn line_tokens_into(
        &self,
        line: usize,
        max_bytes: Option<usize>,
        out: &mut Vec<(Range<usize>, Token)>,
    ) -> Option<LineStatus> {
        let entry = self.lines.get(line)?;
        let is_pending = self.next_pending.is_some_and(|n| line >= n);
        if max_bytes.is_some_and(|limit| entry.text.len() > limit) {
            return Some(if is_pending { LineStatus::Pending } else { LineStatus::Plain });
        }
        if is_pending {
            let being_sliced = self.mid_line.as_ref().is_some_and(|m| m.line == line);
            if !being_sliced && entry.tokenized && !entry.dirty && !entry.tokens.is_empty() {
                out.extend(entry.tokens.iter().map(|r| (r.start as usize..r.end as usize, r.token)));
            }
            return Some(LineStatus::Pending);
        }
        if !entry.tokens.is_empty() {
            out.extend(entry.tokens.iter().map(|r| (r.start as usize..r.end as usize, r.token)));
        }
        Some(LineStatus::Ready)
    }

    pub(super) fn locate_byte_pair(
        &self,
        start: usize,
        end: usize,
    ) -> Result<(ByteLoc, ByteLoc), EditError> {
        let mut start_loc = None;
        let mut end_loc = None;
        let mut line_start = 0usize;
        for (idx, l) in self.lines.iter().enumerate() {
            let line_end = line_start + l.text.len();
            let next_start = line_end + l.ending.len_bytes();
            if start_loc.is_none() && (start < next_start || start == line_end) {
                start_loc = check_byte_in_line(idx, line_start, &l.text, l.ending, start)?;
            }
            if end_loc.is_none() && (end < next_start || end == line_end) {
                end_loc = check_byte_in_line(idx, line_start, &l.text, l.ending, end)?;
                if end_loc.is_some() {
                    break;
                }
            }
            line_start = next_start;
        }
        Ok((
            start_loc.ok_or(EditError::ByteOutOfBounds { offset: start, len: self.byte_len })?,
            end_loc.ok_or(EditError::ByteOutOfBounds { offset: end, len: self.byte_len })?,
        ))
    }

    fn fast_forward_converged(&mut self) {
        if self.mid_line.is_some() {
            return;
        }
        let Some(mut idx) = self.next_pending else {
            return;
        };
        let lc = self.lines.len();
        let mut incoming = if idx == 0 { LineState::Normal } else { self.lines[idx - 1].out_state };
        while idx < lc {
            let l = &self.lines[idx];
            if !l.dirty && l.tokenized && l.in_state == incoming {
                incoming = l.out_state;
                idx += 1;
            } else {
                break;
            }
        }
        self.next_pending = (idx < lc).then_some(idx);
    }

    pub(super) fn step(
        &mut self,
        revision: u64,
        viewport_lines: Range<usize>,
        budget: StepBudget,
    ) -> StepResult {
        let lc = self.lines.len();
        let vp_start = viewport_lines.start.min(lc);
        let vp_end = viewport_lines.end.min(lc).max(vp_start);

        let Some(before_cursor) = self.next_pending else {
            return StepResult {
                revision,
                lines_processed: 0,
                bytes_processed: 0,
                viewport_ready: true,
                pending: false,
                next_pending_line: None,
                settled_lines: None,
            };
        };

        if budget.max_lines == 0 || budget.max_bytes == 0 {
            return StepResult {
                revision,
                lines_processed: 0,
                bytes_processed: 0,
                viewport_ready: before_cursor >= vp_end,
                pending: true,
                next_pending_line: Some(before_cursor),
                settled_lines: None,
            };
        }

        let target_end = if before_cursor < vp_end { vp_end } else { lc };
        let mut lines_done = 0usize;
        let mut bytes_done = 0usize;
        let mut scratch_runs = Vec::new();

        while let Some(cur) = self.next_pending {
            if self.mid_line.is_none() {
                self.fast_forward_converged();
                let Some(next_cur) = self.next_pending else {
                    break;
                };
                if next_cur != cur {
                    continue;
                }
            }

            if cur >= target_end || lines_done >= budget.max_lines || bytes_done >= budget.max_bytes
            {
                break;
            }

            let rem_bytes = budget.max_bytes - bytes_done;
            let incoming = if cur == 0 { LineState::Normal } else { self.lines[cur - 1].out_state };
            let line_len = self.lines[cur].text.len();
            let term_len = self.lines[cur].ending.len_bytes();
            let total_line_bytes = line_len.saturating_add(term_len);

            if let Some(mut mid) = self.mid_line.take() {
                if mid.line == cur && mid.in_state == incoming {
                    let prev_off = mid.byte_offset;
                    let (next_off, next_state, next_ctx) = lex_line_slice(
                        &self.lines[cur].text,
                        prev_off,
                        mid.state,
                        mid.ctx,
                        Some(rem_bytes),
                        Some(&mut mid.runs),
                    );
                    if next_off < line_len {
                        bytes_done = bytes_done.saturating_add(next_off - prev_off);
                        mid.byte_offset = next_off;
                        mid.state = next_state;
                        mid.ctx = next_ctx;
                        self.mid_line = Some(mid);
                        break;
                    }
                    let tail_bytes = (line_len - prev_off).saturating_add(term_len);
                    self.commit_line(cur, incoming, next_state.finish_line(), mid.runs);
                    lines_done += 1;
                    bytes_done = bytes_done.saturating_add(tail_bytes);
                    self.next_pending = (cur + 1 < lc).then_some(cur + 1);
                    continue;
                }
            }

            if total_line_bytes <= rem_bytes {
                scratch_runs.clear();
                let (_, end_state, _) = lex_line_slice(
                    &self.lines[cur].text,
                    0,
                    ScanState::Line(incoming),
                    LexCtx::default(),
                    None,
                    Some(&mut scratch_runs),
                );
                let runs = std::mem::take(&mut scratch_runs);
                self.commit_line(cur, incoming, end_state.finish_line(), runs);
                lines_done += 1;
                bytes_done = bytes_done.saturating_add(total_line_bytes);
                self.next_pending = (cur + 1 < lc).then_some(cur + 1);
            } else {
                let mut runs = Vec::new();
                let (next_off, next_state, next_ctx) = lex_line_slice(
                    &self.lines[cur].text,
                    0,
                    ScanState::Line(incoming),
                    LexCtx::default(),
                    Some(rem_bytes),
                    Some(&mut runs),
                );
                if next_off < line_len {
                    bytes_done = bytes_done.saturating_add(next_off);
                    self.mid_line = Some(AutoMidLine {
                        line: cur,
                        byte_offset: next_off,
                        state: next_state,
                        ctx: next_ctx,
                        in_state: incoming,
                        runs,
                    });
                    break;
                }
                self.commit_line(cur, incoming, next_state.finish_line(), runs);
                lines_done += 1;
                bytes_done = bytes_done.saturating_add(total_line_bytes);
                self.next_pending = (cur + 1 < lc).then_some(cur + 1);
            }
        }

        self.fast_forward_converged();
        let after_cursor = self.next_pending.unwrap_or(lc);
        StepResult {
            revision,
            lines_processed: lines_done,
            bytes_processed: bytes_done,
            viewport_ready: self.next_pending.is_none_or(|n| n >= vp_end),
            pending: self.next_pending.is_some(),
            next_pending_line: self.next_pending,
            settled_lines: (after_cursor > before_cursor).then_some(before_cursor..after_cursor),
        }
    }

    pub(super) fn flush_through(&mut self, revision: u64, end_line: usize) -> StepResult {
        let lc = self.lines.len();
        let target = end_line.min(lc);
        let Some(before_cursor) = self.next_pending else {
            return StepResult {
                revision,
                lines_processed: 0,
                bytes_processed: 0,
                viewport_ready: true,
                pending: false,
                next_pending_line: None,
                settled_lines: None,
            };
        };
        if target == 0 || before_cursor >= target {
            return StepResult {
                revision,
                lines_processed: 0,
                bytes_processed: 0,
                viewport_ready: true,
                pending: true,
                next_pending_line: Some(before_cursor),
                settled_lines: None,
            };
        }
        let mut lines_done = 0usize;
        let mut bytes_done = 0usize;
        let mut scratch_runs = Vec::new();

        while let Some(cur) = self.next_pending {
            if self.mid_line.is_none() {
                self.fast_forward_converged();
                let Some(next_cur) = self.next_pending else {
                    break;
                };
                if next_cur != cur {
                    continue;
                }
            }
            if cur >= target {
                break;
            }
            let incoming = if cur == 0 { LineState::Normal } else { self.lines[cur - 1].out_state };
            let line_len = self.lines[cur].text.len();
            let term_len = self.lines[cur].ending.len_bytes();

            if let Some(mut mid) = self.mid_line.take()
                && mid.line == cur
                && mid.in_state == incoming
            {
                let prev_off = mid.byte_offset;
                let (_, end_state, _) = lex_line_slice(
                    &self.lines[cur].text,
                    prev_off,
                    mid.state,
                    mid.ctx,
                    None,
                    Some(&mut mid.runs),
                );
                self.commit_line(cur, incoming, end_state.finish_line(), mid.runs);
                lines_done += 1;
                bytes_done = bytes_done.saturating_add((line_len - prev_off) + term_len);
                self.next_pending = (cur + 1 < lc).then_some(cur + 1);
                continue;
            }

            scratch_runs.clear();
            let (_, end_state, _) = lex_line_slice(
                &self.lines[cur].text,
                0,
                ScanState::Line(incoming),
                LexCtx::default(),
                None,
                Some(&mut scratch_runs),
            );
            let runs = std::mem::take(&mut scratch_runs);
            self.commit_line(cur, incoming, end_state.finish_line(), runs);
            lines_done += 1;
            bytes_done = bytes_done.saturating_add(line_len + term_len);
            self.next_pending = (cur + 1 < lc).then_some(cur + 1);
        }

        self.fast_forward_converged();
        let after_cursor = self.next_pending.unwrap_or(lc);
        StepResult {
            revision,
            lines_processed: lines_done,
            bytes_processed: bytes_done,
            viewport_ready: self.next_pending.is_none_or(|n| n >= target),
            pending: self.next_pending.is_some(),
            next_pending_line: self.next_pending,
            settled_lines: (after_cursor > before_cursor).then_some(before_cursor..after_cursor),
        }
    }

    fn commit_line(
        &mut self,
        line: usize,
        in_state: LineState,
        out_state: LineState,
        runs: Vec<AutoRun>,
    ) {
        let entry = &mut self.lines[line];
        self.content_heap_bytes -= entry.tokens.len() * size_of::<AutoRun>();
        entry.in_state = in_state;
        entry.out_state = out_state;
        entry.tokenized = true;
        entry.dirty = false;
        entry.tokens = runs.into_boxed_slice();
        self.content_heap_bytes += entry.tokens.len() * size_of::<AutoRun>();
    }

    pub(super) fn apply_edits(
        &mut self,
        edits: &[SessionEdit<'_>],
    ) -> Result<Vec<LineChange>, EditError> {
        let line_count = self.lines.len();
        let mut items = Vec::with_capacity(edits.len());
        for edit in edits {
            let (sl, sc_u16, sc_byte, el, ec_u16, ec_byte) = match edit.range {
                EditRange::LineBytes { start, end } => {
                    let s_line = self
                        .lines
                        .get(start.line)
                        .ok_or(EditError::LineOutOfBounds { line: start.line, line_count })?;
                    let sc_u16 = checked_byte_to_utf16(
                        start.line,
                        &s_line.text,
                        Some(s_line.utf16_len),
                        start.byte,
                    )?;
                    let e_line = self
                        .lines
                        .get(end.line)
                        .ok_or(EditError::LineOutOfBounds { line: end.line, line_count })?;
                    let ec_u16 = checked_byte_to_utf16(
                        end.line,
                        &e_line.text,
                        Some(e_line.utf16_len),
                        end.byte,
                    )?;
                    if (start.line, start.byte) > (end.line, end.byte) {
                        return Err(EditError::InvertedRange);
                    }
                    (start.line, sc_u16, start.byte, end.line, ec_u16, end.byte)
                }
                EditRange::Utf16 { start, end } => {
                    let s_line = self
                        .lines
                        .get(start.line)
                        .ok_or(EditError::LineOutOfBounds { line: start.line, line_count })?;
                    let sc_byte = checked_utf16_to_byte(
                        start.line,
                        &s_line.text,
                        Some(s_line.utf16_len),
                        start.unit,
                    )?;
                    let e_line = self
                        .lines
                        .get(end.line)
                        .ok_or(EditError::LineOutOfBounds { line: end.line, line_count })?;
                    let ec_byte = checked_utf16_to_byte(
                        end.line,
                        &e_line.text,
                        Some(e_line.utf16_len),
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

        let mut merged: Vec<ResolvedEdit<'_>> = Vec::with_capacity(items.len());
        for e in items {
            if self.is_noop(&e) {
                continue;
            }
            if let Some(prev) = merged.last_mut()
                && prev.el == e.sl
            {
                let gap = &self.lines[e.sl].text[prev.ec_byte..e.sc_byte];
                append_merged(&mut prev.new_text, gap, &e.new_text);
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

        let old_lines = std::mem::take(&mut self.lines);
        let mut old_iter = old_lines.into_iter().enumerate();
        let mut new_lines: Vec<AutoLine> = Vec::with_capacity(line_count);
        let mut changes = Vec::with_capacity(merged.len());
        let mut next_heap_bytes = 0usize;
        let mut next_byte_len = 0usize;

        for e in &merged {
            while let Some((idx, line)) = old_iter.next() {
                if idx == e.sl {
                    let end_line = if e.sl == e.el {
                        None
                    } else {
                        let mut found = None;
                        for (j, l) in old_iter.by_ref() {
                            if j == e.el {
                                found = Some(l);
                                break;
                            }
                        }
                        Some(found.expect("validated end line"))
                    };
                    let last_ref = end_line.as_ref().unwrap_or(&line);
                    let prefix = &line.text[..e.sc_byte];
                    let suffix = &last_ref.text[e.ec_byte..];
                    let mut combined =
                        String::with_capacity(prefix.len() + e.new_text.len() + suffix.len());
                    combined.push_str(prefix);
                    combined.push_str(&e.new_text);
                    combined.push_str(suffix);

                    let mut final_ending = last_ref.ending;
                    if final_ending == LineEnding::Lf && combined.ends_with('\r') {
                        combined.pop();
                        final_ending = LineEnding::Crlf;
                    }

                    let mut old_start = e.sl;
                    let mut new_start = new_lines.len();
                    let mut slice = combined.as_str();
                    if slice.starts_with('\n')
                        && let Some(prev_line) = new_lines.last_mut()
                        && prev_line.ending == LineEnding::Cr
                    {
                        prev_line.ending = LineEnding::Crlf;
                        next_byte_len += 1;
                        slice = &slice[1..];
                        if changes.last().is_none_or(|c: &LineChange| c.old_lines.end < e.sl) {
                            old_start = old_start.saturating_sub(1);
                            new_start = new_lines.len() - 1;
                        }
                    }

                    let sbytes = slice.as_bytes();
                    let mut from = 0usize;
                    loop {
                        let (lend, nstart, ending) = next_line_span(sbytes, from);
                        let actual_ending =
                            if ending == LineEnding::None { final_ending } else { ending };
                        let entry = AutoLine::new_dirty(&slice[from..lend], actual_ending);
                        next_heap_bytes += entry.heap_bytes();
                        next_byte_len += entry.text.len() + entry.ending.len_bytes();
                        new_lines.push(entry);
                        if ending == LineEnding::None {
                            break;
                        }
                        from = nstart;
                    }
                    changes.push(LineChange {
                        old_lines: old_start..(e.el + 1),
                        new_lines: new_start..new_lines.len(),
                    });
                    break;
                }
                next_heap_bytes += line.heap_bytes();
                next_byte_len += line.text.len() + line.ending.len_bytes();
                new_lines.push(line);
            }
        }
        for (_, line) in old_iter {
            next_heap_bytes += line.heap_bytes();
            next_byte_len += line.text.len() + line.ending.len_bytes();
            new_lines.push(line);
        }

        if next_byte_len == 0 {
            new_lines.shrink_to_fit();
        } else if new_lines.capacity() > new_lines.len().saturating_mul(4).max(64) {
            new_lines.shrink_to(new_lines.len().saturating_mul(2).max(64));
        }

        let first_new_dirty = changes[0].new_lines.start;
        if self.mid_line.as_ref().is_some_and(|m| m.line >= first_new_dirty) {
            self.mid_line = None;
        }
        self.next_pending = Some(match self.next_pending {
            Some(prev) if prev < first_new_dirty => prev,
            _ => first_new_dirty,
        });
        self.lines = new_lines;
        self.byte_len = next_byte_len;
        self.content_heap_bytes = next_heap_bytes;
        debug_assert_eq!(
            self.content_heap_bytes,
            self.lines.iter().map(AutoLine::heap_bytes).sum::<usize>()
        );
        Ok(changes)
    }

    fn is_noop(&self, e: &ResolvedEdit<'_>) -> bool {
        let removed = if e.sl == e.el {
            e.ec_byte - e.sc_byte
        } else {
            let mut total =
                (self.lines[e.sl].text.len() - e.sc_byte) + self.lines[e.sl].ending.len_bytes();
            for l in &self.lines[(e.sl + 1)..e.el] {
                total += l.text.len() + l.ending.len_bytes();
            }
            total + e.ec_byte
        };
        if removed != e.new_text.len() {
            return false;
        }
        if removed == 0 {
            return true;
        }
        let target = e.new_text.as_bytes();
        let mut offset = 0usize;
        for idx in e.sl..=e.el {
            let l = &self.lines[idx];
            let a = if idx == e.sl { e.sc_byte } else { 0 };
            let b = if idx == e.el { e.ec_byte } else { l.text.len() };
            let slice = &l.text.as_bytes()[a..b];
            if !target[offset..].starts_with(slice) {
                return false;
            }
            offset += slice.len();
            if idx < e.el {
                let term = l.ending.as_str().as_bytes();
                if !target[offset..].starts_with(term) {
                    return false;
                }
                offset += term.len();
            }
        }
        offset == target.len()
    }
}
