//! Bounded incremental tokenization for [`HighlightSession`]: viewport-first [`step`] with
//! sub-line preemption and synchronous [`flush_through`] / [`flush`].
//!
//! [`step`]: HighlightSession::step
//! [`flush_through`]: HighlightSession::flush_through
//! [`flush`]: HighlightSession::flush

use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::types::line_ending_from_flags;
use super::{
    Engine, HighlightSession, PendingCursor, STAT_LINES_TOKENIZED, StepBudget, StepResult,
    read_pending, record_settled_floor,
};

impl HighlightSession {
    /// Advances incremental tokenization within `budget`, prioritizing `viewport_lines`.
    ///
    /// - When pending work lies before `viewport_lines.end`, this call stops as soon as the
    ///   viewport finishes (so interactive callers and workers can publish visible colors with
    ///   minimal latency) or `budget` is exhausted.
    /// - When `viewport_lines` is already settled, this call spends `budget` advancing remaining
    ///   background lines toward the end of the document, so looping while `result.pending`
    ///   always converges the entire file.
    /// - When the next pending line exceeds the remaining byte budget, `step` preempts mid-line
    ///   via the live engine's sub-line budget so a single multi-megabyte line cannot stall a tick.
    pub fn step(&mut self, viewport_lines: Range<usize>, budget: StepBudget) -> StepResult {
        let res = self.step_inner(viewport_lines, budget);
        self.sync_gauge();
        res
    }

    fn step_inner(&mut self, viewport_lines: Range<usize>, budget: StepBudget) -> StepResult {
        self.maybe_upgrade_web_engine();
        let rev = self.revision;
        if let Engine::Auto(doc) = &mut self.engine {
            return doc.step(rev, viewport_lines, budget);
        }
        let Engine::Live { wasm, line_count, byte_len, pending, compact_floor } = &mut self.engine else {
            return StepResult {
                revision: rev,
                lines_processed: 0,
                bytes_processed: 0,
                viewport_ready: matches!(self.engine, Engine::Plain(_) | Engine::Compact(_)),
                pending: false,
                next_pending_line: None,
                settled_lines: None,
            };
        };
        let lc = *line_count;
        let vp_start = viewport_lines.start.min(lc);
        let vp_end = viewport_lines.end.min(lc).max(vp_start);

        let Some(start_cursor) = *pending else {
            return StepResult {
                revision: rev,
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
                revision: rev,
                lines_processed: 0,
                bytes_processed: 0,
                viewport_ready: start_cursor.next_line >= vp_end,
                pending: true,
                next_pending_line: Some(start_cursor.next_line),
                settled_lines: None,
            };
        }

        let target_end = if start_cursor.next_line < vp_end { vp_end } else { lc };
        let target_end_i32 = target_end.min(i32::MAX as usize) as i32;
        let before_cursor = start_cursor.next_line;

        let run = catch_unwind(AssertUnwindSafe(|| {
            let mut lines_done = 0usize;
            let mut bytes_done = 0usize;
            let mut cur = *pending;
            while let Some(c) = cur {
                if c.next_line >= target_end
                    || lines_done >= budget.max_lines
                    || bytes_done >= budget.max_bytes
                {
                    break;
                }
                let line_i32 = c.next_line as i32;
                let line_bytes = (wasm.live_line_byte_len(line_i32) as u32 as usize)
                    .saturating_add(line_ending_from_flags(wasm.live_line_flags(line_i32)).len_bytes());
                let rem_bytes = budget.max_bytes - bytes_done;

                if !c.mid_line && line_bytes <= rem_bytes {
                    let _ = wasm.live_run(1, target_end_i32, 0);
                    lines_done += 1;
                    bytes_done = bytes_done.saturating_add(line_bytes);
                    cur = read_pending(wasm);
                } else {
                    // Never pass byte_budget = 0 (unbounded) while resuming a mid-line scan:
                    // the engine advances fewer source bytes per call than `chunk`, so switching
                    // to 0 would finish an arbitrarily long line tail in one unbudgeted call.
                    let chunk = rem_bytes.clamp(1, i32::MAX as usize) as i32;
                    let _ = wasm.live_run(1, target_end_i32, chunk);
                    let slice_bytes = chunk as usize;
                    let next = read_pending(wasm);
                    match next {
                        Some(np) if np.next_line == c.next_line => {
                            bytes_done = bytes_done.saturating_add(slice_bytes);
                            cur = Some(PendingCursor {
                                next_line: np.next_line,
                                mid_line: true,
                                scanned_bytes: c.scanned_bytes.saturating_add(slice_bytes).min(line_bytes),
                            });
                            break;
                        }
                        other => {
                            let rem_line_bytes = line_bytes.saturating_sub(c.scanned_bytes);
                            lines_done += 1;
                            bytes_done = bytes_done.saturating_add(rem_line_bytes.min(rem_bytes));
                            cur = other;
                        }
                    }
                }
            }
            (cur, lines_done, bytes_done)
        }));

        match run {
            Ok((next_pending, lines_processed, bytes_processed)) => {
                *pending = next_pending;
                if next_pending.is_none() {
                    record_settled_floor(compact_floor, wasm.memory_bytes(), *byte_len);
                }
                let after_cursor = next_pending.map_or(lc, |c| c.next_line);
                let settled_lines =
                    (after_cursor > before_cursor).then_some(before_cursor..after_cursor);
                StepResult {
                    revision: rev,
                    lines_processed,
                    bytes_processed,
                    viewport_ready: next_pending.is_none_or(|c| c.next_line >= vp_end),
                    pending: next_pending.is_some(),
                    next_pending_line: next_pending.map(|c| c.next_line),
                    settled_lines,
                }
            }
            Err(_) => {
                self.engine = Engine::Faulted;
                self.revision = self.revision.saturating_add(1);
                StepResult {
                    revision: self.revision,
                    lines_processed: 0,
                    bytes_processed: 0,
                    viewport_ready: false,
                    pending: false,
                    next_pending_line: None,
                    settled_lines: None,
                }
            }
        }
    }

    /// Synchronously finishes all pending lines before `end_line`.
    pub fn flush_through(&mut self, end_line: usize) -> StepResult {
        let res = self.flush_through_inner(end_line);
        self.sync_gauge();
        res
    }

    fn flush_through_inner(&mut self, end_line: usize) -> StepResult {
        self.maybe_upgrade_web_engine();
        let rev = self.revision;
        if let Engine::Auto(doc) = &mut self.engine {
            return doc.flush_through(rev, end_line);
        }
        let Engine::Live { wasm, line_count, byte_len, pending, compact_floor } = &mut self.engine else {
            return StepResult {
                revision: rev,
                lines_processed: 0,
                bytes_processed: 0,
                viewport_ready: matches!(self.engine, Engine::Plain(_) | Engine::Compact(_)),
                pending: false,
                next_pending_line: None,
                settled_lines: None,
            };
        };
        let lc = *line_count;
        let target = end_line.min(lc);
        let Some(start_cursor) = *pending else {
            return StepResult {
                revision: rev,
                lines_processed: 0,
                bytes_processed: 0,
                viewport_ready: true,
                pending: false,
                next_pending_line: None,
                settled_lines: None,
            };
        };
        if target == 0 || start_cursor.next_line >= target {
            return StepResult {
                revision: rev,
                lines_processed: 0,
                bytes_processed: 0,
                viewport_ready: true,
                pending: true,
                next_pending_line: Some(start_cursor.next_line),
                settled_lines: None,
            };
        }
        let target_arg = if target >= lc { 0 } else { target.min(i32::MAX as usize) as i32 };
        let before_cursor = start_cursor.next_line;
        let run = catch_unwind(AssertUnwindSafe(|| {
            let s0_before = wasm.live_stats(STAT_LINES_TOKENIZED) as u32 as usize;
            let _ = wasm.live_run(i32::MAX, target_arg, 0);
            let s0_after = wasm.live_stats(STAT_LINES_TOKENIZED) as u32 as usize;
            let next_pending = read_pending(wasm);
            let lines_processed = s0_after.saturating_sub(s0_before);
            let after_cursor = next_pending.map_or(lc, |c| c.next_line);
            let scan_end = before_cursor.saturating_add(lines_processed).min(after_cursor);
            let mut bytes_processed = 0usize;
            for l in before_cursor..scan_end {
                let li = l as i32;
                let line_len = (wasm.live_line_byte_len(li) as u32 as usize)
                    .saturating_add(line_ending_from_flags(wasm.live_line_flags(li)).len_bytes());
                let counted = if l == before_cursor {
                    line_len.saturating_sub(start_cursor.scanned_bytes)
                } else {
                    line_len
                };
                bytes_processed = bytes_processed.saturating_add(counted);
            }
            (next_pending, lines_processed, bytes_processed)
        }));
        match run {
            Ok((next_pending, lines_processed, bytes_processed)) => {
                *pending = next_pending;
                if next_pending.is_none() {
                    record_settled_floor(compact_floor, wasm.memory_bytes(), *byte_len);
                }
                let after_cursor = next_pending.map_or(lc, |c| c.next_line);
                StepResult {
                    revision: rev,
                    lines_processed,
                    bytes_processed,
                    viewport_ready: next_pending.is_none_or(|c| c.next_line >= target),
                    pending: next_pending.is_some(),
                    next_pending_line: next_pending.map(|c| c.next_line),
                    settled_lines: (after_cursor > before_cursor)
                        .then_some(before_cursor..after_cursor),
                }
            }
            Err(_) => {
                self.engine = Engine::Faulted;
                self.revision = self.revision.saturating_add(1);
                StepResult {
                    revision: self.revision,
                    lines_processed: 0,
                    bytes_processed: 0,
                    viewport_ready: false,
                    pending: false,
                    next_pending_line: None,
                    settled_lines: None,
                }
            }
        }
    }

    /// Synchronously finishes all pending tokenization across the entire document.
    pub fn flush(&mut self) -> StepResult {
        let lc = self.line_count();
        self.flush_through(lc)
    }
}
