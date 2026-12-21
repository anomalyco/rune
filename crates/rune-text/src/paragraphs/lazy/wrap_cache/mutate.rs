//! Shift-table splicing, sorted staged merges, and CoW lifecycle transitions for
//! [`FixedWrapCache`].

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;

use super::super::super::{Flow, TextInput};
use super::super::{AsciiLine, FixedWrapCfg};
use super::rows::should_chunk;
use super::stage::{GroupStage, StagedRows, note_merge_peak};
use super::{
    FIXED_WRAP_CACHE_MAX_BYTES, FIXED_WRAP_ROW_MAX_BYTES, FixedWrapCache, FixedWrapRow,
    FixedWrapRunDigest, MAX_WRAP_SHIFTS, WrapCacheStamp, WrapShiftSpan, WrapStage, payload_budget,
    rc_box_bytes,
};

#[derive(Clone, Copy)]
struct SingleRowProbe<'a> {
    content: &'a str,
    doc_len: usize,
    ascii: &'a AsciiLine,
    fw: FixedWrapCfg,
}

#[inline]
pub(super) fn splice_exact<T>(vec: &mut Vec<T>, lo: usize, hi: usize, insert: Vec<T>) {
    if lo == hi && insert.is_empty() {
        return;
    }
    let new_len = vec.len() - (hi - lo) + insert.len();
    if new_len > vec.capacity() {
        vec.reserve_exact(new_len - vec.len());
    }
    vec.splice(lo..hi, insert);
}

impl FixedWrapCache {
    fn row_head_end(&self, old_start: usize, old_doc_len: usize, delta: isize) -> usize {
        let need_sep = old_start < old_doc_len || delta != 0;
        let (mut lo, mut hi) = (0usize, self.rows.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let keep = self.rows.get(mid).zip(self.row_start_at(mid)).is_some_and(|(row, s)| {
                let end = s.saturating_add(row.byte_len());
                if need_sep { end.saturating_add(row.sep_len()) <= old_start } else { end <= old_start }
            });
            if keep { lo = mid + 1; } else { hi = mid; }
        }
        lo
    }

    fn run_head_end(&self, old_start: usize, old_doc_len: usize, delta: isize) -> usize {
        let allow_eq = old_start == old_doc_len && delta == 0;
        let (mut lo, mut hi) = (0usize, self.runs.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let keep = self.run_range_at(mid).is_some_and(|(_, e)| e < old_start || (allow_eq && e == old_start));
            if keep { lo = mid + 1; } else { hi = mid; }
        }
        lo
    }

    pub(super) fn materialize_shifts(&mut self) -> bool {
        if self.shifts.is_empty() {
            return true;
        }
        if !self.rows.apply_shifts(&self.shifts) {
            self.clear_all();
            return false;
        }
        let (mut si, mut cur) = (0usize, 0i32);
        for (i, d) in self.runs.iter_mut().enumerate() {
            while si < self.shifts.len() && (self.shifts[si].from_run as usize) <= i {
                cur = self.shifts[si].d_byte;
                si += 1;
            }
            if cur != 0 {
                let (Some(ns), Some(ne)) = (d.raw_start.checked_add_signed(cur), d.raw_end.checked_add_signed(cur)) else {
                    self.clear_all();
                    return false;
                };
                (d.raw_start, d.raw_end) = (ns, ne);
            }
        }
        self.shifts.clear();
        true
    }

    fn single_row_replacement(
        &self,
        probe: SingleRowProbe<'_>,
        r_lo: usize,
        old_start: usize,
        old_end: usize,
        new_end: usize,
        old_doc_len: usize,
        new_doc_len: usize,
    ) -> Option<FixedWrapRow> {
        if probe.doc_len != new_doc_len
            || old_start >= new_end
            || new_end > new_doc_len
            || new_end > probe.content.len()
            || !probe.content.is_char_boundary(old_start)
            || !probe.content.is_char_boundary(new_end)
        {
            return None;
        }
        let existing = self.rows.get(r_lo)?;
        let ex_start = self.row_start_at(r_lo)?;
        let ex_end = ex_start.checked_add(existing.byte_len())?;
        let ex_span_end = ex_end.checked_add(existing.sep_len())?;
        let old_at_eof = old_end == old_doc_len && ex_end == old_doc_len;
        if ex_start != old_start || (!old_at_eof && ex_span_end != old_end) {
            return None;
        }
        let slice = &probe.content[old_start..new_end];
        let (words, crlf) = if let Some(raw) = slice.strip_suffix('\n') {
            if old_at_eof {
                return None;
            }
            raw.strip_suffix('\r').map_or((raw, false), |w| (w, true))
        } else if old_at_eof && new_end == new_doc_len && probe.content.len() == new_doc_len {
            if slice.ends_with('\r') {
                return None;
            }
            (slice, false)
        } else {
            return None;
        };
        if words.is_empty()
            || words.len() > FIXED_WRAP_ROW_MAX_BYTES
            || words.as_bytes().contains(&b'\n')
            || words.as_bytes().contains(&b'\r')
        {
            return None;
        }
        if !words.is_ascii() {
            return FixedWrapRow::invalid(old_start, words.len(), crlf);
        }
        if !words.bytes().any(|b| b.is_ascii_alphabetic()) { return None; }
        let metrics = probe.fw.measure_line(probe.ascii, words, false)?;
        FixedWrapRow::new(old_start, words.len(), metrics, true, crlf)
    }

    /// Removes entries touching `old_start..old_end`, inserts already-normalized entries whose
    /// coordinates lie strictly inside `old_start..new_end`, and shifts the surviving tail by
    /// `new_end - old_end` in `O(log R)` when no rows or runs are removed or inserted.
    fn apply_edit_and_insert(
        &mut self,
        old_start: usize,
        old_end: usize,
        new_end: usize,
        mut new_rows: StagedRows,
        mut new_runs: Vec<FixedWrapRunDigest>,
        max_bytes: usize,
        single_row: Option<SingleRowProbe<'_>>,
    ) {
        let old_doc_len = self.stamp.doc_len;
        let Some(delta) = isize::try_from(new_end).ok().and_then(|n| n.checked_sub(isize::try_from(old_end).ok()?)) else {
            self.clear_all();
            return;
        };
        let Some(new_doc_len) = old_doc_len.checked_add_signed(delta) else {
            self.clear_all();
            return;
        };
        if self.is_empty() && new_rows.is_empty() && new_runs.is_empty() {
            self.stamp.doc_len = new_doc_len;
            return;
        }
        let r_lo = self.row_head_end(old_start, old_doc_len, delta);
        let r_hi = self.row_lower_bound(old_end);
        let d_lo = self.run_head_end(old_start, old_doc_len, delta);
        let d_hi = self.run_lower_bound(old_end);
        if r_lo > r_hi || d_lo > d_hi {
            self.clear_all();
            self.stamp.doc_len = new_doc_len;
            return;
        }
        let replaced_single = if new_rows.is_empty()
            && r_hi - r_lo == 1
            && self.rows.is_chunked()
            && should_chunk(self.rows.len(), max_bytes)
            && let Some(probe) = single_row
            && let Some(row) = self.single_row_replacement(
                probe, r_lo, old_start, old_end, new_end, old_doc_len, new_doc_len,
            )
        {
            new_rows = StagedRows::Flat(vec![row], GroupStage::new());
            true
        } else {
            false
        };
        let budget = payload_budget(max_bytes);
        let row_cap_bytes = self.rows.allocated_bytes();
        let run_cap_bytes = self.runs.capacity().saturating_mul(size_of::<FixedWrapRunDigest>());
        let shift_cap_bytes = self.shifts.capacity().saturating_mul(size_of::<WrapShiftSpan>());
        let want_shift_bytes = self.shifts.capacity()
            .max(self.shifts.len().saturating_add(2).min(MAX_WRAP_SHIFTS))
            .saturating_mul(size_of::<WrapShiftSpan>());
        let data_budget = budget.saturating_sub(want_shift_bytes);
        let kept_runs = self.runs.len() - (d_hi - d_lo);
        let max_runs = (data_budget / 8)
            .min(data_budget.saturating_sub(row_cap_bytes))
            / size_of::<FixedWrapRunDigest>();
        new_runs.truncate(max_runs.saturating_sub(kept_runs));
        let kept_rows = self.rows.len() - (r_hi - r_lo);
        let next_run_bytes = run_cap_bytes.max(
            kept_runs.saturating_add(new_runs.len()).saturating_mul(size_of::<FixedWrapRunDigest>()),
        );
        let row_data_budget = data_budget.saturating_sub(next_run_bytes);
        let max_row_budget = budget.saturating_sub(next_run_bytes).saturating_sub(shift_cap_bytes);
        let (allowed_rows, next_row_bytes, in_place_single) = if r_lo == r_hi && new_rows.is_empty() {
            (0, row_cap_bytes, false)
        } else if replaced_single && row_cap_bytes <= max_row_budget {
            (1, row_cap_bytes, true)
        } else {
            let (allowed, bytes) =
                self.rows.plan_splice_budget(kept_rows, new_rows.len(), row_data_budget, max_bytes);
            (allowed, bytes, false)
        };
        new_rows.truncate(allowed_rows);
        let shift_remaining = budget
            .saturating_sub(next_row_bytes)
            .saturating_sub(next_run_bytes)
            .saturating_sub(shift_cap_bytes);
        let max_shift_cap = self.shifts.capacity()
            .saturating_add(shift_remaining / size_of::<WrapShiftSpan>())
            .min(MAX_WRAP_SHIFTS);
        let can_lazy = old_doc_len <= i32::MAX as usize && new_doc_len <= i32::MAX as usize;
        if can_lazy
            && let Ok(delta_i32) = i32::try_from(delta)
            && try_splice_shifts(
                &mut self.shifts,
                self.rows.len(),
                self.runs.len(),
                r_lo,
                r_hi,
                new_rows.len(),
                d_lo,
                d_hi,
                new_runs.len(),
                delta_i32,
                max_shift_cap,
            )
        {
            let splice_row_budget = if in_place_single {
                budget
                    .saturating_sub(next_run_bytes)
                    .saturating_sub(self.shifts.capacity().saturating_mul(size_of::<WrapShiftSpan>()))
            } else {
                row_data_budget
            };
            self.rows.splice_rows(r_lo, r_hi, new_rows, splice_row_budget, max_bytes);
            splice_exact(&mut self.runs, d_lo, d_hi, new_runs);
            self.stamp.doc_len = new_doc_len;
            return;
        }
        if !self.materialize_shifts() {
            self.stamp.doc_len = new_doc_len;
            return;
        }
        if delta != 0 {
            if !self.rows.add_delta_from(r_hi, delta) {
                self.clear_all();
                self.stamp.doc_len = new_doc_len;
                return;
            }
            for d in &mut self.runs[d_hi..] {
                let (Some(ns), Some(ne)) = (
                    (d.raw_start as usize).checked_add_signed(delta).and_then(|v| u32::try_from(v).ok()),
                    (d.raw_end as usize).checked_add_signed(delta).and_then(|v| u32::try_from(v).ok()),
                ) else {
                    self.clear_all();
                    self.stamp.doc_len = new_doc_len;
                    return;
                };
                (d.raw_start, d.raw_end) = (ns, ne);
            }
        }
        let splice_row_budget = if in_place_single {
            budget
                .saturating_sub(next_run_bytes)
                .saturating_sub(self.shifts.capacity().saturating_mul(size_of::<WrapShiftSpan>()))
        } else {
            row_data_budget
        };
        self.rows.splice_rows(r_lo, r_hi, new_rows, splice_row_budget, max_bytes);
        splice_exact(&mut self.runs, d_lo, d_hi, new_runs);
        self.stamp.doc_len = new_doc_len;
    }

    pub(in crate::paragraphs::lazy) fn merge_staged(&mut self, staged: WrapStage) {
        let cap = staged.max_bytes.min(FIXED_WRAP_CACHE_MAX_BYTES);
        self.merge_staged_with_cap(staged, cap);
    }

    /// Merges sorted, disjoint `staged_runs` into `self.runs` within the combined transient budget
    /// (taking ownership so `staged_runs` is freed before row merging begins).
    fn merge_runs(&mut self, mut staged_runs: Vec<FixedWrapRunDigest>, staged_row_bytes: usize, budget: usize) -> bool {
        if staged_runs.is_empty() {
            return true;
        }
        if !self.runs.is_empty() && staged_runs.len() <= self.runs.len() / 8 {
            let mut replaced = true;
            for sd in &staged_runs {
                let target = (sd.raw_start as usize, sd.raw_end as usize);
                let idx = self.run_lower_bound(target.0);
                if idx < self.runs.len() && self.run_range_at(idx) == Some(target) {
                    self.runs[idx].pre_lines_hash = sd.pre_lines_hash;
                } else {
                    replaced = false;
                    break;
                }
            }
            if replaced {
                return true;
            }
        }
        if !self.materialize_shifts() {
            return false;
        }
        const RUN_BYTES: usize = size_of::<FixedWrapRunDigest>();
        let mut shift_bytes = self.shifts.capacity().saturating_mul(size_of::<WrapShiftSpan>());
        let row_bytes = self.rows.allocated_bytes();
        let max_runs = (budget / 8)
            .min(budget.saturating_sub(shift_bytes).saturating_sub(row_bytes))
            / RUN_BYTES;
        if max_runs == 0 {
            self.runs = Vec::new();
            return true;
        }
        let (mut w, mut j) = (0usize, 0usize);
        for i in 0..self.runs.len() {
            let o = self.runs[i];
            while j < staged_runs.len() && staged_runs[j].raw_end <= o.raw_start {
                j += 1;
            }
            if j < staged_runs.len() && staged_runs[j].raw_start < o.raw_end {
                continue;
            }
            self.runs[w] = o;
            w += 1;
        }
        self.runs.truncate(w);
        if self.runs.is_empty() {
            if self.runs.capacity() > 0 {
                self.runs = Vec::new();
            }
            staged_runs.truncate(max_runs);
            if staged_runs.capacity() > staged_runs.len() {
                staged_runs.shrink_to_fit();
            }
            self.runs = staged_runs;
            return true;
        }
        let max_cap = self.runs.capacity().max(staged_runs.capacity());
        let mut target = self.runs.len().saturating_add(staged_runs.len()).min(max_runs);
        let mut use_in_place = target <= max_cap;
        if !use_in_place {
            if self.shifts.capacity() > 0 {
                self.shifts = Vec::new();
                shift_bytes = 0;
            }
            let base_free = budget
                .saturating_sub(shift_bytes)
                .saturating_sub(row_bytes)
                .saturating_sub(staged_row_bytes);
            let mut avail = base_free.saturating_sub(
                self.runs.capacity().saturating_add(staged_runs.capacity()).saturating_mul(RUN_BYTES),
            ) / RUN_BYTES;
            if avail < target {
                let in_place = max_cap.min(target);
                let avail_shrunk = base_free.saturating_sub(
                    self.runs.len().saturating_add(staged_runs.len()).saturating_mul(RUN_BYTES),
                ) / RUN_BYTES;
                if avail_shrunk > in_place && avail_shrunk > avail {
                    if self.runs.capacity() > self.runs.len() {
                        self.runs.shrink_to_fit();
                    }
                    if staged_runs.capacity() > staged_runs.len() {
                        staged_runs.shrink_to_fit();
                    }
                    avail = base_free.saturating_sub(
                        self.runs.capacity().saturating_add(staged_runs.capacity()).saturating_mul(RUN_BYTES),
                    ) / RUN_BYTES;
                }
                let cur_in_place = self.runs.capacity().max(staged_runs.capacity()).min(target);
                if avail < target {
                    if avail > cur_in_place {
                        target = avail;
                    } else {
                        target = cur_in_place;
                        use_in_place = true;
                    }
                }
            }
        }
        let (mut ko, mut kn) = (0usize, 0usize);
        while ko + kn < target {
            if ko < self.runs.len() && (kn == staged_runs.len() || self.runs[ko].raw_start < staged_runs[kn].raw_start) {
                ko += 1;
            } else {
                kn += 1;
            }
        }
        self.runs.truncate(ko);
        staged_runs.truncate(kn);
        let base_live = rc_box_bytes()
            .saturating_add(shift_bytes)
            .saturating_add(row_bytes)
            .saturating_add(staged_row_bytes);
        if use_in_place {
            if target > self.runs.capacity() {
                std::mem::swap(&mut self.runs, &mut staged_runs);
                std::mem::swap(&mut ko, &mut kn);
            }
            self.runs.extend_from_slice(&staged_runs);
            let (mut i, mut j, mut dst) = (ko, kn, target);
            while j > 0 {
                dst -= 1;
                if i > 0 && self.runs[i - 1].raw_start > staged_runs[j - 1].raw_start {
                    i -= 1;
                    self.runs[dst] = self.runs[i];
                } else {
                    j -= 1;
                    self.runs[dst] = staged_runs[j];
                }
            }
            note_merge_peak(
                base_live.saturating_add(
                    self.runs.capacity().saturating_add(staged_runs.capacity()).saturating_mul(RUN_BYTES),
                ),
            );
            if self.runs.capacity() > self.runs.len() {
                self.runs.shrink_to_fit();
            }
        } else {
            let mut merged = Vec::new();
            merged.reserve_exact(target);
            note_merge_peak(
                base_live.saturating_add(
                    self.runs.capacity()
                        .saturating_add(staged_runs.capacity())
                        .saturating_add(merged.capacity())
                        .saturating_mul(RUN_BYTES),
                ),
            );
            let (mut i, mut j) = (0usize, 0usize);
            while i < ko && j < kn {
                if self.runs[i].raw_start < staged_runs[j].raw_start {
                    merged.push(self.runs[i]);
                    i += 1;
                } else {
                    merged.push(staged_runs[j]);
                    j += 1;
                }
            }
            if i < ko {
                merged.extend_from_slice(&self.runs[i..ko]);
            }
            if j < kn {
                merged.extend_from_slice(&staged_runs[j..kn]);
            }
            if merged.capacity() > merged.len() {
                merged.shrink_to_fit();
            }
            self.runs = merged;
        }
        true
    }

    pub(in crate::paragraphs::lazy) fn merge_staged_with_cap(&mut self, mut staged: WrapStage, max_bytes: usize) {
        if staged.is_empty() {
            return;
        }
        staged.normalize(max_bytes, self.heap_bytes());
        let (staged_rows, staged_runs) = staged.into_parts();
        let budget = payload_budget(max_bytes);
        if !self.merge_runs(staged_runs, staged_rows.allocated_bytes(), budget) {
            return;
        }
        if !staged_rows.is_empty() {
            let mut replaced = false;
            if !self.rows.is_empty() && staged_rows.len() <= self.rows.len() / 8 {
                replaced = true;
                for j in 0..staged_rows.len() {
                    let sr = staged_rows.get(j);
                    let target = sr.raw_start as usize;
                    let idx = self.row_lower_bound(target);
                    let (keep, none) = (staged_rows.tag_is_keep(j), staged_rows.tag_is_none(j));
                    let old_empty = self.rows.row_groups(idx).is_empty();
                    if let Some(existing) = self.rows.get(idx)
                        && self.row_start_at(idx) == Some(target)
                        && existing.byte_len() == sr.byte_len()
                        && (keep || (none == old_empty))
                    {
                        self.rows.set_row_keep(idx, FixedWrapRow { raw_start: existing.raw_start, ..sr });
                    } else {
                        replaced = false;
                        break;
                    }
                }
            }
            if !replaced {
                let shift_bytes = self.shifts.capacity().saturating_mul(size_of::<WrapShiftSpan>());
                let run_bytes = self.runs.capacity().saturating_mul(size_of::<FixedWrapRunDigest>());
                let row_budget = budget.saturating_sub(shift_bytes).saturating_sub(run_bytes);
                let skip = self.row_start_at(0).is_some_and(|first| {
                    self.rows.misaligned_prefix_cannot_fit(first, &staged_rows, row_budget, max_bytes)
                });
                note_merge_peak(self.heap_bytes().saturating_add(staged_rows.allocated_bytes()));
                if skip {
                    drop(staged_rows);
                } else {
                    if !self.materialize_shifts() {
                        return;
                    }
                    self.rows.merge_sorted(staged_rows, row_budget, max_bytes);
                }
            }
        }
        self.prune_trailing_runs();
        self.enforce_cap(max_bytes);
        self.sync_gauge();
    }

    #[cfg(test)]
    pub(in crate::paragraphs::lazy) fn run_capacity(&self) -> usize {
        self.runs.capacity()
    }

    #[cfg(test)]
    pub(in crate::paragraphs::lazy) fn row_capacity(&self) -> usize {
        self.rows.capacity()
    }

    #[cfg(test)]
    pub(in crate::paragraphs::lazy) fn shift_capacity(&self) -> usize {
        self.shifts.capacity()
    }
}

const MAX_SHIFT_BUF: usize = MAX_WRAP_SHIFTS + 2;

#[allow(clippy::too_many_arguments)]
fn try_splice_shifts(
    shifts: &mut Vec<WrapShiftSpan>,
    old_rows_len: usize,
    old_runs_len: usize,
    r_lo: usize,
    r_hi: usize,
    r_ins: usize,
    d_lo: usize,
    d_hi: usize,
    d_ins: usize,
    delta: i32,
    max_shift_cap: usize,
) -> bool {
    if shifts.is_empty() && delta == 0 {
        return true;
    }
    let new_rows_len = old_rows_len - (r_hi - r_lo) + r_ins;
    let new_runs_len = old_runs_len - (d_hi - d_lo) + d_ins;
    let (Some(r_diff), Some(d_diff)) = (
        isize::try_from(r_ins).ok().and_then(|v| v.checked_sub(isize::try_from(r_hi - r_lo).ok()?)),
        isize::try_from(d_ins).ok().and_then(|v| v.checked_sub(isize::try_from(d_hi - d_lo).ok()?)),
    ) else {
        return false;
    };
    let (Ok(r_lo_u), Ok(d_lo_u), Ok(r_new_hi_u), Ok(d_new_hi_u)) = (
        u32::try_from(r_lo),
        u32::try_from(d_lo),
        u32::try_from(r_lo + r_ins),
        u32::try_from(d_lo + d_ins),
    ) else {
        return false;
    };
    let mut buf = [WrapShiftSpan { from_row: 0, from_run: 0, d_byte: 0 }; MAX_SHIFT_BUF];
    let mut len = 0usize;
    let mut push = |fr: u32, fd: u32, db: i32| -> bool {
        if len > 0 {
            let last = &mut buf[len - 1];
            if fr < last.from_row || fd < last.from_run {
                return false;
            }
            if last.from_row == fr && last.from_run == fd {
                last.d_byte = db;
                if len >= 2 && buf[len - 2].d_byte == db {
                    len -= 1;
                }
                return true;
            }
            if last.d_byte == db {
                return true;
            }
        }
        if len >= MAX_SHIFT_BUF {
            return false;
        }
        buf[len] = WrapShiftSpan { from_row: fr, from_run: fd, d_byte: db };
        len += 1;
        true
    };
    let mut d_base = 0i32;
    for &s in shifts.iter() {
        let (fr, fd) = (s.from_row as usize, s.from_run as usize);
        if (fr < r_lo && fd > d_lo) || (fd < d_lo && fr > r_lo) {
            return false;
        }
        if fr <= r_lo && fd <= d_lo && (fr < r_lo || fd < d_lo) && !push(s.from_row, s.from_run, s.d_byte) {
            return false;
        }
        if fr <= r_hi && fd <= d_hi {
            d_base = s.d_byte;
        }
    }
    if (r_ins > 0 || d_ins > 0) && !push(r_lo_u, d_lo_u, 0) {
        return false;
    }
    let Some(tail_d) = d_base.checked_add(delta) else {
        return false;
    };
    if !push(r_new_hi_u, d_new_hi_u, tail_d) {
        return false;
    }
    for &s in shifts.iter() {
        let (fr, fd) = (s.from_row as usize, s.from_run as usize);
        if fr > r_hi || fd > d_hi {
            if fr < r_hi || fd < d_hi {
                return false;
            }
            let (Some(nfr), Some(nfd), Some(ndb)) = (
                fr.checked_add_signed(r_diff).and_then(|v| u32::try_from(v).ok()),
                fd.checked_add_signed(d_diff).and_then(|v| u32::try_from(v).ok()),
                s.d_byte.checked_add(delta),
            ) else {
                return false;
            };
            if !push(nfr, nfd, ndb) {
                return false;
            }
        }
    }
    let mut start = 0usize;
    while start < len && buf[start].d_byte == 0 {
        start += 1;
    }
    while len > start
        && (buf[len - 1].from_row as usize) >= new_rows_len
        && (buf[len - 1].from_run as usize) >= new_runs_len
    {
        len -= 1;
    }
    let final_len = len - start;
    if final_len > MAX_WRAP_SHIFTS {
        return false;
    }
    if final_len > shifts.capacity() {
        if final_len > max_shift_cap {
            return false;
        }
        shifts.clear();
        shifts.reserve_exact(final_len);
    } else {
        shifts.clear();
    }
    shifts.extend_from_slice(&buf[start..len]);
    true
}

fn fresh_from_staged(stamp: WrapCacheStamp, staged: WrapStage) -> Option<Rc<RefCell<FixedWrapCache>>> {
    if staged.is_empty() {
        return None;
    }
    let mut cache = FixedWrapCache::empty_with_stamp(stamp);
    cache.merge_staged(staged);
    (!cache.is_empty()).then(|| Rc::new(RefCell::new(cache)))
}

fn update_cache_in_place(
    cache: &mut FixedWrapCache,
    new_stamp: WrapCacheStamp,
    edit: Option<(usize, usize, usize)>,
    mut staged: WrapStage,
    single_row: Option<SingleRowProbe<'_>>,
) {
    let cap = staged.max_bytes.min(FIXED_WRAP_CACHE_MAX_BYTES);
    if let Some((at, t_old, t_new)) = edit {
        if !staged.is_empty() {
            staged.normalize(cap, cache.heap_bytes());
        }
        if !staged.is_empty() && staged.all_inside(at, t_new) {
            let (rows, runs) = staged.into_parts();
            cache.apply_edit_and_insert(at, t_old, t_new, rows, runs, cap, None);
        } else {
            let probe = if staged.is_empty() { single_row } else { None };
            cache.apply_edit_and_insert(at, t_old, t_new, StagedRows::empty(), Vec::new(), cap, probe);
            cache.merge_staged_with_cap(staged, cap);
        }
    } else {
        cache.merge_staged_with_cap(staged, cap);
    }
    cache.stamp = new_stamp;
    cache.enforce_cap(cap);
    cache.sync_gauge();
}

/// Resolves the next [`FixedWrapCache`] after a layout, rebreak, or eviction pass.
///
/// Mutates `prev` in place only when `Rc::strong_count == 1 && Rc::weak_count == 0`; when shared
/// performs copy-on-write (sharing unchanged 16-row chunks above 512 rows under `>= 64 KiB`
/// budgets) or shares `prev` verbatim when neither bytes nor staged entries changed; falls back to
/// building fresh from `staged` only if `prev` is currently borrowed mutably.
pub(in crate::paragraphs) fn finish_layout_wrap_cache(
    prev: Option<Rc<RefCell<FixedWrapCache>>>,
    stamps: Option<(WrapCacheStamp, WrapCacheStamp)>,
    edit: Option<(usize, usize, usize)>,
    staged: WrapStage,
) -> Option<Rc<RefCell<FixedWrapCache>>> {
    finish_layout_wrap_cache_inner(prev, stamps, edit, staged, None)
}

fn finish_layout_wrap_cache_inner(
    prev: Option<Rc<RefCell<FixedWrapCache>>>,
    stamps: Option<(WrapCacheStamp, WrapCacheStamp)>,
    edit: Option<(usize, usize, usize)>,
    staged: WrapStage,
    single_row: Option<SingleRowProbe<'_>>,
) -> Option<Rc<RefCell<FixedWrapCache>>> {
    let (old_stamp, new_stamp) = stamps?;
    let is_edit = edit.is_some_and(|(at, t_old, t_new)| t_old != t_new || at < old_stamp.doc_len || t_old < old_stamp.doc_len);
    let active_edit = is_edit.then(|| edit.expect("checked is_some"));
    if let Some(wc) = prev
        && wc.try_borrow().is_ok_and(|c| c.matches_stamp(&old_stamp))
    {
        if !is_edit && staged.is_empty() {
            return Some(wc);
        }
        if Rc::strong_count(&wc) == 1 && Rc::weak_count(&wc) == 0 {
            let empty = {
                let mut c = wc.borrow_mut();
                update_cache_in_place(&mut c, new_stamp, active_edit, staged, single_row);
                c.is_empty()
            };
            return (!empty).then_some(wc);
        }
        if let Ok(c) = wc.try_borrow() {
            let mut next = c.clone_cow();
            drop(c);
            update_cache_in_place(&mut next, new_stamp, active_edit, staged, single_row);
            return (!next.is_empty()).then(|| Rc::new(RefCell::new(next)));
        }
        return fresh_from_staged(new_stamp, staged);
    }
    fresh_from_staged(new_stamp, staged)
}

/// Resolves the next [`FixedWrapCache`] across an incremental splice pass.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(in crate::paragraphs) fn finish_spliced_wrap_cache(
    prev: Option<Rc<RefCell<FixedWrapCache>>>,
    ascii: &AsciiLine,
    spec: &TextInput<'_>,
    scale: f32,
    max_width: Option<f32>,
    style_key: u64,
    allow_fw_plain: bool,
    old_len: usize,
    edit: (usize, usize, usize),
    epoch_start: u64,
    stamped_epoch: u64,
    family_features_hash: u64,
    staged: WrapStage,
) -> Option<Rc<RefCell<FixedWrapCache>>> {
    finish_spliced_wrap_cache_with_len(prev, ascii, spec, scale, max_width, style_key, allow_fw_plain, old_len, spec.content.len(), edit, epoch_start, stamped_epoch, family_features_hash, staged)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::paragraphs) fn finish_spliced_wrap_cache_with_len(
    prev: Option<Rc<RefCell<FixedWrapCache>>>, ascii: &AsciiLine, spec: &TextInput<'_>, scale: f32,
    max_width: Option<f32>, style_key: u64, allow_fw_plain: bool, old_len: usize, new_len: usize,
    edit: (usize, usize, usize), epoch_start: u64, stamped_epoch: u64, family_features_hash: u64, staged: WrapStage,
) -> Option<Rc<RefCell<FixedWrapCache>>> {
    if !allow_fw_plain || stamped_epoch != epoch_start { return None; }
    let fw = FixedWrapCfg::from_ascii(ascii, spec.style.family, scale, max_width, spec.mono_tab_columns, spec.wrap_anywhere)?;
    if !spec.hanging_indent.is_none() { return None; }
    let old_stamp = WrapCacheStamp::from_ascii_cfg(old_len, style_key, epoch_start, family_features_hash, ascii, fw);
    let new_stamp = WrapCacheStamp::from_ascii_cfg(new_len, style_key, stamped_epoch, family_features_hash, ascii, fw);
    let probe = (spec.paragraphs_flow() != Some(Flow::Rtl))
        .then_some(SingleRowProbe { content: spec.content, doc_len: new_len, ascii, fw });
    finish_layout_wrap_cache_inner(prev, Some((old_stamp, new_stamp)), Some(edit), staged, probe)
}
