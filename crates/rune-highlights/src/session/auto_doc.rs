//! Incremental pure-Rust session document for [`Lang::AUTO`](crate::Lang::AUTO) and
//! [`Lang::BLOOD`](crate::Lang::BLOOD): compact per-line lexical state,
//! flat shared initial source text and pooled token runs, 64-line byte-offset checkpoints, early
//! state convergence, sub-line byte-budget preemption, stale-token preservation on untouched lines
//! below an edit, and exact `O(1)` `memory_bytes()` accounting with zero Wasm arena overhead.

mod store;

use std::borrow::Cow;
use std::ops::Range;

use crate::Token;
use crate::auto::{self, AutoRun, LexCtx, ScanState, next_line_span};
use crate::blood;

use super::edit::{
    ByteLoc, ResolvedEdit, append_merged, checked_byte_to_utf16, checked_utf16_to_byte,
    push_coalesced_line_change, sort_and_check_overlaps,
};
use super::types::EditRange;
use super::{
    EditError, LineChange, LineEnding, LineStatus, PendingCursor, SessionEdit, SessionPhase,
    StepBudget, StepResult,
};

use store::{AutoLine, LineAcc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DocMode {
    Auto,
    Blood,
}

impl DocMode {
    #[inline]
    const fn initial_state(self) -> DocLineState {
        match self {
            Self::Auto => DocLineState::Auto(auto::LineState::Normal),
            Self::Blood => DocLineState::Blood(blood::LineState::StartOfFile),
        }
    }

    #[inline]
    const fn empty_out_state(self) -> DocLineState {
        match self {
            Self::Auto => DocLineState::Auto(auto::LineState::Normal),
            Self::Blood => DocLineState::Blood(blood::LineState::Normal),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum DocLineState {
    Auto(auto::LineState),
    Blood(blood::LineState),
}

impl Default for DocLineState {
    #[inline]
    fn default() -> Self {
        Self::Auto(auto::LineState::Normal)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DocScanState {
    Auto(ScanState, LexCtx),
    Blood(blood::ScanState),
}

impl DocScanState {
    #[inline]
    fn from_line(state: DocLineState) -> Self {
        match state {
            DocLineState::Auto(s) => Self::Auto(ScanState::Line(s), LexCtx::default()),
            DocLineState::Blood(s) => Self::Blood(blood::ScanState::from_line(s)),
        }
    }

    #[inline]
    fn lex_slice(
        self,
        line: &str,
        start_byte: usize,
        max_bytes: Option<usize>,
        runs: &mut Vec<AutoRun>,
    ) -> (usize, Self) {
        match self {
            Self::Auto(state, ctx) => {
                let (next, st, cx) =
                    auto::lex_line_slice(line, start_byte, state, ctx, max_bytes, Some(runs));
                (next, Self::Auto(st, cx))
            }
            Self::Blood(state) => {
                let (next, st) = blood::lex_line_slice(line, start_byte, state, max_bytes, runs);
                (next, Self::Blood(st))
            }
        }
    }

    #[inline]
    const fn finish_line(self) -> DocLineState {
        match self {
            Self::Auto(state, _) => DocLineState::Auto(state.finish_line()),
            Self::Blood(state) => DocLineState::Blood(state.finish_line()),
        }
    }
}

struct AutoMidLine {
    line: usize,
    byte_offset: usize,
    state: DocScanState,
    in_state: DocLineState,
    runs: Vec<AutoRun>,
}

pub(super) struct AutoDoc {
    mode: DocMode,
    lines: Vec<AutoLine>,
    base_text: Box<str>,
    base_ref_lines: usize,
    owned_text_bytes: usize,
    run_pool: Vec<AutoRun>,
    live_runs: usize,
    scratch_runs: Vec<AutoRun>,
    block_bytes: Vec<usize>,
    byte_len: usize,
    next_pending: Option<usize>,
    mid_line: Option<AutoMidLine>,
}

impl AutoDoc {
    pub(super) fn new(src: &str) -> Self {
        Self::with_mode(DocMode::Auto, src)
    }

    pub(super) fn new_blood(src: &str) -> Self {
        Self::with_mode(DocMode::Blood, src)
    }

    fn with_mode(mode: DocMode, src: &str) -> Self {
        if src.is_empty() {
            return Self {
                mode,
                lines: vec![AutoLine::new_settled_empty(
                    LineEnding::None,
                    mode.initial_state(),
                    mode.empty_out_state(),
                )],
                base_text: "".into(),
                base_ref_lines: 0,
                owned_text_bytes: 0,
                run_pool: Vec::new(),
                live_runs: 0,
                scratch_runs: Vec::new(),
                block_bytes: Vec::new(),
                byte_len: 0,
                next_pending: None,
                mid_line: None,
            };
        }
        let built = store::build_lines(src);
        Self {
            mode,
            lines: built.lines,
            base_text: built.base_text,
            base_ref_lines: built.base_ref_lines,
            owned_text_bytes: built.owned_text_bytes,
            run_pool: Vec::new(),
            live_runs: 0,
            scratch_runs: Vec::new(),
            block_bytes: built.block_bytes,
            byte_len: src.len(),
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
        self.lines.capacity() * size_of::<AutoLine>()
            + self.base_text.len()
            + self.owned_text_bytes
            + self.run_pool.capacity() * size_of::<AutoRun>()
            + self.block_bytes.capacity() * size_of::<usize>()
            + self.scratch_runs.capacity() * size_of::<AutoRun>()
            + mid_bytes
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
    pub(super) fn line_str(&self, line: usize) -> Option<&str> { self.lines.get(line).map(|l| l.as_str(&self.base_text)) }

    #[inline]
    pub(super) fn line_ending(&self, line: usize) -> Option<LineEnding> { self.lines.get(line).map(|l| l.ending) }

    #[inline]
    pub(super) fn line_byte_len(&self, line: usize) -> Option<usize> { self.lines.get(line).map(AutoLine::text_len) }

    #[inline]
    pub(super) fn line_utf16_len(&self, line: usize) -> Option<usize> { self.lines.get(line).map(|l| l.utf16_len) }

    #[inline]
    pub(super) fn known_ascii_len(&self, line: usize) -> Option<usize> { self.lines.get(line).and_then(AutoLine::known_ascii_len) }

    pub(super) fn line_byte_offset(&self, line: usize) -> Option<usize> {
        store::line_byte_offset(&self.lines, &self.block_bytes, self.byte_len, line)
    }

    pub(super) fn text(&self) -> String {
        let mut out = String::with_capacity(self.byte_len);
        for l in &self.lines {
            out.push_str(l.as_str(&self.base_text));
            out.push_str(l.ending.as_str());
        }
        out
    }

    pub(super) fn line_status(&self, line: usize, max_bytes: Option<usize>) -> Option<LineStatus> {
        let entry = self.lines.get(line)?;
        if self.next_pending.is_some_and(|n| line >= n) {
            return Some(LineStatus::Pending);
        }
        if max_bytes.is_some_and(|limit| entry.text_len() > limit) {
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
        if max_bytes.is_some_and(|limit| entry.text_len() > limit) {
            return Some(if is_pending { LineStatus::Pending } else { LineStatus::Plain });
        }
        let runs = entry.runs(&self.run_pool);
        if is_pending {
            let being_sliced = self.mid_line.as_ref().is_some_and(|m| m.line == line);
            if !being_sliced && entry.tokenized && !entry.dirty && !runs.is_empty() {
                out.extend(runs.iter().map(|r| (r.start as usize..r.end as usize, r.token)));
            }
            return Some(LineStatus::Pending);
        }
        if !runs.is_empty() {
            out.extend(runs.iter().map(|r| (r.start as usize..r.end as usize, r.token)));
        }
        Some(LineStatus::Ready)
    }

    pub(super) fn locate_byte_pair(
        &self,
        start: usize,
        end: usize,
    ) -> Result<(ByteLoc, ByteLoc), EditError> {
        store::locate_byte_pair(
            &self.lines,
            &self.base_text,
            &self.block_bytes,
            self.byte_len,
            start,
            end,
        )
    }

    fn fast_forward_converged(&mut self) {
        if self.mid_line.is_some() {
            return;
        }
        let Some(mut idx) = self.next_pending else {
            return;
        };
        let lc = self.lines.len();
        let mut incoming = if idx == 0 { self.mode.initial_state() } else { self.lines[idx - 1].out_state };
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
            return idle_step_result(revision, true, None);
        };
        if budget.max_lines == 0 || budget.max_bytes == 0 {
            return idle_step_result(revision, before_cursor >= vp_end, Some(before_cursor));
        }

        let target_end = if before_cursor < vp_end { vp_end } else { lc };
        let mut lines_done = 0usize;
        let mut bytes_done = 0usize;
        let mut scratch_runs = std::mem::take(&mut self.scratch_runs);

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
            let incoming = if cur == 0 { self.mode.initial_state() } else { self.lines[cur - 1].out_state };
            let line_len = self.lines[cur].text_len();
            let term_len = self.lines[cur].ending.len_bytes();
            let total_line_bytes = line_len.saturating_add(term_len);

            if let Some(mut mid) = self.mid_line.take() {
                if mid.line == cur && mid.in_state == incoming {
                    let prev_off = mid.byte_offset;
                    let (next_off, next_state) = mid.state.lex_slice(
                        self.lines[cur].as_str(&self.base_text),
                        prev_off,
                        Some(rem_bytes),
                        &mut mid.runs,
                    );
                    if next_off < line_len {
                        bytes_done = bytes_done.saturating_add(next_off - prev_off);
                        mid.byte_offset = next_off;
                        mid.state = next_state;
                        self.mid_line = Some(mid);
                        break;
                    }
                    let tail_bytes = (line_len - prev_off).saturating_add(term_len);
                    self.commit_line(cur, incoming, next_state.finish_line(), &mid.runs);
                    lines_done += 1;
                    bytes_done = bytes_done.saturating_add(tail_bytes);
                    self.next_pending = (cur + 1 < lc).then_some(cur + 1);
                    continue;
                }
            }

            scratch_runs.clear();
            let slice_limit = (total_line_bytes > rem_bytes).then_some(rem_bytes);
            let (next_off, next_state) = DocScanState::from_line(incoming).lex_slice(
                self.lines[cur].as_str(&self.base_text),
                0,
                slice_limit,
                &mut scratch_runs,
            );
            if slice_limit.is_some() && next_off < line_len {
                bytes_done = bytes_done.saturating_add(next_off);
                self.mid_line = Some(AutoMidLine {
                    line: cur,
                    byte_offset: next_off,
                    state: next_state,
                    in_state: incoming,
                    runs: std::mem::take(&mut scratch_runs),
                });
                break;
            }
            self.commit_line(cur, incoming, next_state.finish_line(), &scratch_runs);
            lines_done += 1;
            bytes_done = bytes_done.saturating_add(total_line_bytes);
            self.next_pending = (cur + 1 < lc).then_some(cur + 1);
        }

        scratch_runs.clear();
        self.scratch_runs = scratch_runs;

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
        let target = end_line.min(self.lines.len());
        let Some(before_cursor) = self.next_pending else {
            return idle_step_result(revision, true, None);
        };
        if target == 0 || before_cursor >= target {
            return idle_step_result(revision, true, Some(before_cursor));
        }
        self.step(revision, 0..target, StepBudget::new(usize::MAX, usize::MAX))
    }

    fn commit_line(
        &mut self,
        line: usize,
        in_state: DocLineState,
        out_state: DocLineState,
        runs: &[AutoRun],
    ) {
        self.live_runs -= self.lines[line].run_len as usize;
        self.lines[line].run_off = 0;
        self.lines[line].run_len = 0;
        let (run_off, run_len) =
            store::append_runs(&mut self.lines, &mut self.run_pool, self.live_runs, runs);
        self.live_runs += run_len as usize;
        let entry = &mut self.lines[line];
        entry.in_state = in_state;
        entry.out_state = out_state;
        entry.tokenized = true;
        entry.dirty = false;
        entry.run_off = run_off;
        entry.run_len = run_len;
        debug_assert!(self.live_runs <= self.run_pool.len());
    }

    fn resolve_line(&self, line: usize) -> Result<(&AutoLine, &str), EditError> {
        let entry = self
            .lines
            .get(line)
            .ok_or(EditError::LineOutOfBounds { line, line_count: self.lines.len() })?;
        Ok((entry, entry.as_str(&self.base_text)))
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
                    let (s_line, s_str) = self.resolve_line(start.line)?;
                    let sc_u16 = checked_byte_to_utf16(
                        start.line,
                        s_str,
                        Some(s_line.utf16_len),
                        start.byte,
                    )?;
                    let (e_line, e_str) = self.resolve_line(end.line)?;
                    let ec_u16 =
                        checked_byte_to_utf16(end.line, e_str, Some(e_line.utf16_len), end.byte)?;
                    if (start.line, start.byte) > (end.line, end.byte) {
                        return Err(EditError::InvertedRange);
                    }
                    (start.line, sc_u16, start.byte, end.line, ec_u16, end.byte)
                }
                EditRange::Utf16 { start, end } => {
                    let (s_line, s_str) = self.resolve_line(start.line)?;
                    let sc_byte = checked_utf16_to_byte(
                        start.line,
                        s_str,
                        Some(s_line.utf16_len),
                        start.unit,
                    )?;
                    let (e_line, e_str) = self.resolve_line(end.line)?;
                    let ec_byte =
                        checked_utf16_to_byte(end.line, e_str, Some(e_line.utf16_len), end.unit)?;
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
            if store::is_noop(&self.lines, &self.base_text, &e) {
                continue;
            }
            if let Some(prev) = merged.last_mut()
                && prev.el == e.sl
            {
                let gap = &self.lines[e.sl].as_str(&self.base_text)[prev.ec_byte..e.sc_byte];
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
        if store::can_apply_single_line_edits(&self.lines, &merged) {
            return Ok(self.apply_single_line_edits(&merged));
        }

        let old_lines = std::mem::take(&mut self.lines);
        let mut old_iter = old_lines.into_iter().enumerate();
        let mut acc = LineAcc::with_capacity(line_count);
        let mut changes: Vec<LineChange> = Vec::with_capacity(merged.len());

        for e in &merged {
            while let Some((idx, line)) = old_iter.next() {
                if idx == e.sl {
                    let end_line = if e.sl == e.el {
                        None
                    } else {
                        old_iter.by_ref().find_map(|(j, l)| (j == e.el).then_some(l))
                    };
                    debug_assert!(e.sl == e.el || end_line.is_some(), "validated end line");
                    let last_ref = end_line.as_ref().unwrap_or(&line);
                    let prefix = &line.as_str(&self.base_text)[..e.sc_byte];
                    let suffix = &last_ref.as_str(&self.base_text)[e.ec_byte..];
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
                    let mut new_start = acc.lines.len();
                    let mut slice = combined.as_str();
                    if slice.is_empty()
                        && final_ending == LineEnding::Lf
                        && let Some(prev_line) = acc.lines.last_mut()
                        && prev_line.ending == LineEnding::Cr
                    {
                        prev_line.ending = LineEnding::Crlf;
                        acc.byte_len += 1;
                        old_start = old_start.saturating_sub(1);
                        new_start = acc.lines.len() - 1;
                        push_coalesced_line_change(
                            &mut changes,
                            old_start..(e.el + 1),
                            new_start..acc.lines.len(),
                        );
                        break;
                    }
                    if slice.starts_with('\n')
                        && let Some(prev_line) = acc.lines.last_mut()
                        && prev_line.ending == LineEnding::Cr
                    {
                        prev_line.ending = LineEnding::Crlf;
                        acc.byte_len += 1;
                        slice = &slice[1..];
                        old_start = old_start.saturating_sub(1);
                        new_start = acc.lines.len() - 1;
                    }

                    let sbytes = slice.as_bytes();
                    let mut from = 0usize;
                    loop {
                        let (lend, nstart, ending) = next_line_span(sbytes, from);
                        let actual_ending =
                            if ending == LineEnding::None { final_ending } else { ending };
                        acc.push_dirty(&slice[from..lend], actual_ending);
                        if ending == LineEnding::None {
                            break;
                        }
                        from = nstart;
                    }
                    push_coalesced_line_change(
                        &mut changes,
                        old_start..(e.el + 1),
                        new_start..acc.lines.len(),
                    );
                    break;
                }
                acc.push_kept(line);
            }
        }
        for (_, line) in old_iter {
            acc.push_kept(line);
        }

        self.lines = acc.lines;
        self.byte_len = acc.byte_len;
        self.owned_text_bytes = acc.owned_text_bytes;
        self.base_ref_lines = acc.base_ref_lines;
        self.live_runs = acc.live_runs;
        self.release_unused_base_text();
        if self.byte_len == 0 {
            self.lines.shrink_to_fit();
            self.release_empty_storage();
        } else {
            if self.lines.capacity() > self.lines.len().saturating_mul(4).max(64) {
                self.lines.shrink_to(self.lines.len().saturating_mul(2).max(64));
            }
            store::maybe_compact_run_pool(&mut self.lines, &mut self.run_pool, self.live_runs);
            self.block_bytes = store::rebuild_block_bytes(&self.lines, self.byte_len);
        }
        self.mark_dirty_from(changes[0].new_lines.start);
        #[cfg(debug_assertions)]
        store::debug_assert_store(
            &self.lines,
            &self.base_text,
            self.base_ref_lines,
            self.owned_text_bytes,
            &self.run_pool,
            self.live_runs,
            &self.block_bytes,
            self.byte_len,
        );
        Ok(changes)
    }

    fn apply_single_line_edits(&mut self, merged: &[ResolvedEdit<'_>]) -> Vec<LineChange> {
        let mut changes = Vec::with_capacity(merged.len());
        let mut dropped_runs = false;
        for e in merged {
            let idx = e.sl;
            let old_len = self.lines[idx].text_len();
            let next_text = store::replace_single_line_text(
                self.lines[idx].as_str(&self.base_text),
                e.sc_byte,
                e.ec_byte,
                &e.new_text,
            );
            let new_len = next_text.len();
            let entry = &mut self.lines[idx];
            if entry.is_base() {
                self.base_ref_lines -= 1;
            } else {
                self.owned_text_bytes -= old_len;
            }
            self.owned_text_bytes += new_len;
            if entry.run_len > 0 {
                self.live_runs -= entry.run_len as usize;
                dropped_runs = true;
            }
            let ending = entry.ending;
            *entry = AutoLine::new_dirty_owned(next_text, ending);

            self.byte_len = (self.byte_len - old_len) + new_len;
            store::update_block_len(
                &mut self.block_bytes,
                idx / store::BLOCK_LINES,
                old_len,
                new_len,
            );
            push_coalesced_line_change(&mut changes, idx..(idx + 1), idx..(idx + 1));
        }
        self.release_unused_base_text();
        if self.byte_len == 0 {
            self.lines.shrink_to_fit();
            self.release_empty_storage();
        } else if dropped_runs {
            store::maybe_compact_run_pool(&mut self.lines, &mut self.run_pool, self.live_runs);
        }
        self.mark_dirty_from(changes[0].new_lines.start);
        debug_assert_eq!(self.base_ref_lines == 0, self.base_text.is_empty());
        debug_assert!(self.live_runs <= self.run_pool.len());
        debug_assert_eq!(self.byte_len == 0, self.block_bytes.is_empty());
        changes
    }

    fn release_unused_base_text(&mut self) {
        if self.base_ref_lines == 0 && !self.base_text.is_empty() {
            self.base_text = "".into();
        }
    }

    fn release_empty_storage(&mut self) {
        debug_assert_eq!(self.live_runs, 0);
        self.base_text = "".into();
        self.base_ref_lines = 0;
        self.owned_text_bytes = 0;
        self.run_pool = Vec::new();
        self.live_runs = 0;
        self.scratch_runs = Vec::new();
        self.block_bytes = Vec::new();
    }

    fn mark_dirty_from(&mut self, first_new_dirty: usize) {
        if self.mid_line.as_ref().is_some_and(|m| m.line >= first_new_dirty) {
            self.mid_line = None;
        }
        self.next_pending = Some(match self.next_pending {
            Some(prev) if prev < first_new_dirty => prev,
            _ => first_new_dirty,
        });
    }
}

fn idle_step_result(
    revision: u64,
    viewport_ready: bool,
    next_pending_line: Option<usize>,
) -> StepResult {
    StepResult {
        revision,
        lines_processed: 0,
        bytes_processed: 0,
        viewport_ready,
        pending: next_pending_line.is_some(),
        next_pending_line,
        settled_lines: None,
    }
}

#[cfg(test)]
#[path = "auto_doc_fast_tests.rs"]
mod auto_doc_fast_tests;
