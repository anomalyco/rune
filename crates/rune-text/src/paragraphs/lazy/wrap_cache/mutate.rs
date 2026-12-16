//! Shift-table splicing, sorted staged merges, and CoW lifecycle transitions for
//! [`FixedWrapCache`].

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;

use super::super::super::TextInput;
use super::super::{AsciiLine, FixedWrapCfg};
use super::{
    COW_MAX_BYTES, FIXED_WRAP_CACHE_MAX_BYTES, FixedWrapCache, FixedWrapRow, FixedWrapRunDigest,
    MAX_WRAP_SHIFTS, WrapCacheStamp, WrapShiftSpan, WrapStage, payload_budget,
};

#[inline]
fn splice_exact<T>(vec: &mut Vec<T>, lo: usize, hi: usize, insert: Vec<T>) {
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
            let row = self.rows[mid];
            let keep = self.row_start_at(mid).is_some_and(|s| {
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
        let (mut si, mut cur) = (0usize, 0i32);
        for (i, r) in self.rows.iter_mut().enumerate() {
            while si < self.shifts.len() && (self.shifts[si].from_row as usize) <= i {
                cur = self.shifts[si].d_byte;
                si += 1;
            }
            if cur != 0 {
                let Some(ns) = r.raw_start.checked_add_signed(cur) else {
                    self.clear_all();
                    return false;
                };
                r.raw_start = ns;
            }
        }
        (si, cur) = (0, 0);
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

    /// Removes entries touching `old_start..old_end`, inserts already-normalized entries whose
    /// coordinates lie strictly inside `old_start..new_end`, and shifts the surviving tail by
    /// `new_end - old_end` in `O(log R)` when no rows or runs are removed or inserted.
    fn apply_edit_and_insert(
        &mut self,
        old_start: usize,
        old_end: usize,
        new_end: usize,
        mut new_rows: Vec<FixedWrapRow>,
        mut new_runs: Vec<FixedWrapRunDigest>,
        max_bytes: usize,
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
        let budget = payload_budget(max_bytes);
        let row_cap_bytes = self.rows.capacity().saturating_mul(size_of::<FixedWrapRow>());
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
        let max_rows = data_budget.saturating_sub(next_run_bytes) / size_of::<FixedWrapRow>();
        new_rows.truncate(max_rows.saturating_sub(kept_rows));
        let next_row_bytes = row_cap_bytes.max(
            kept_rows.saturating_add(new_rows.len()).saturating_mul(size_of::<FixedWrapRow>()),
        );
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
            splice_exact(&mut self.rows, r_lo, r_hi, new_rows);
            splice_exact(&mut self.runs, d_lo, d_hi, new_runs);
            self.stamp.doc_len = new_doc_len;
            return;
        }
        if !self.materialize_shifts() {
            self.stamp.doc_len = new_doc_len;
            return;
        }
        if delta != 0 {
            for r in &mut self.rows[r_hi..] {
                let Some(ns) = (r.raw_start as usize).checked_add_signed(delta).and_then(|v| u32::try_from(v).ok()) else {
                    self.clear_all();
                    self.stamp.doc_len = new_doc_len;
                    return;
                };
                r.raw_start = ns;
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
        splice_exact(&mut self.rows, r_lo, r_hi, new_rows);
        splice_exact(&mut self.runs, d_lo, d_hi, new_runs);
        self.stamp.doc_len = new_doc_len;
    }

    pub(in crate::paragraphs::lazy) fn merge_staged(&mut self, staged: WrapStage) {
        let cap = staged.max_bytes.min(FIXED_WRAP_CACHE_MAX_BYTES);
        self.merge_staged_with_cap(staged, cap);
    }

    pub(in crate::paragraphs::lazy) fn merge_staged_with_cap(&mut self, mut staged: WrapStage, max_bytes: usize) {
        if staged.is_empty() {
            return;
        }
        staged.normalize();
        let budget = payload_budget(max_bytes);
        if !staged.runs.is_empty() {
            let mut replaced = false;
            if !self.runs.is_empty() && staged.runs.len() <= self.runs.len() / 8 {
                replaced = true;
                for sd in &staged.runs {
                    let target = (sd.raw_start as usize, sd.raw_end as usize);
                    let idx = self.run_lower_bound(target.0);
                    if idx < self.runs.len() && self.run_range_at(idx) == Some(target) {
                        self.runs[idx].pre_lines_hash = sd.pre_lines_hash;
                    } else {
                        replaced = false;
                        break;
                    }
                }
            }
            if !replaced {
                if !self.materialize_shifts() {
                    return;
                }
                let shift_bytes = self.shifts.capacity().saturating_mul(size_of::<WrapShiftSpan>());
                let row_bytes = self.rows.capacity().saturating_mul(size_of::<FixedWrapRow>());
                let max_runs = (budget / 8)
                    .min(budget.saturating_sub(shift_bytes).saturating_sub(row_bytes))
                    / size_of::<FixedWrapRunDigest>();
                if max_runs == 0 {
                    self.runs = Vec::new();
                } else if self.runs.is_empty() {
                    staged.runs.truncate(max_runs);
                    if staged.runs.capacity() > max_runs {
                        staged.runs.shrink_to_fit();
                    }
                    self.runs = staged.runs;
                } else {
                    let target = self.runs.len().saturating_add(staged.runs.len()).min(max_runs);
                    let mut merged = Vec::new();
                    merged.reserve_exact(target);
                    let (mut i, mut j) = (0usize, 0usize);
                    while merged.len() < target && i < self.runs.len() && j < staged.runs.len() {
                        let (o, n) = (self.runs[i], staged.runs[j]);
                        if o.raw_end <= n.raw_start {
                            merged.push(o);
                            i += 1;
                        } else if o.raw_start < n.raw_end {
                            i += 1;
                        } else {
                            merged.push(n);
                            j += 1;
                        }
                    }
                    if merged.len() < target && i < self.runs.len() {
                        let take = (target - merged.len()).min(self.runs.len() - i);
                        merged.extend_from_slice(&self.runs[i..i + take]);
                    }
                    if merged.len() < target && j < staged.runs.len() {
                        let take = (target - merged.len()).min(staged.runs.len() - j);
                        merged.extend_from_slice(&staged.runs[j..j + take]);
                    }
                    if merged.capacity() > merged.len() {
                        merged.shrink_to_fit();
                    }
                    self.runs = merged;
                }
            }
        }
        if !staged.rows.is_empty() {
            let mut replaced = false;
            if !self.rows.is_empty() && staged.rows.len() <= self.rows.len() / 8 {
                replaced = true;
                for sr in &staged.rows {
                    let target = sr.raw_start as usize;
                    let idx = self.row_lower_bound(target);
                    if idx < self.rows.len()
                        && self.row_start_at(idx) == Some(target)
                        && self.rows[idx].byte_len() == sr.byte_len()
                    {
                        self.rows[idx] = FixedWrapRow { raw_start: self.rows[idx].raw_start, ..*sr };
                    } else {
                        replaced = false;
                        break;
                    }
                }
            }
            if !replaced {
                if !self.materialize_shifts() {
                    return;
                }
                let shift_bytes = self.shifts.capacity().saturating_mul(size_of::<WrapShiftSpan>());
                let run_bytes = self.runs.capacity().saturating_mul(size_of::<FixedWrapRunDigest>());
                let max_rows = budget.saturating_sub(shift_bytes).saturating_sub(run_bytes) / size_of::<FixedWrapRow>();
                if max_rows == 0 {
                    self.rows = Vec::new();
                } else if self.rows.is_empty() {
                    staged.rows.truncate(max_rows);
                    if staged.rows.capacity() > max_rows {
                        staged.rows.shrink_to_fit();
                    }
                    self.rows = staged.rows;
                } else {
                    let target = self.rows.len().saturating_add(staged.rows.len()).min(max_rows);
                    let mut merged = Vec::new();
                    merged.reserve_exact(target);
                    let (mut i, mut j) = (0usize, 0usize);
                    while merged.len() < target && i < self.rows.len() && j < staged.rows.len() {
                        let (o, n) = (self.rows[i], staged.rows[j]);
                        let o_end = o.raw_start.saturating_add(o.byte_len() as u32);
                        let n_end = n.raw_start.saturating_add(n.byte_len() as u32);
                        if o_end <= n.raw_start {
                            merged.push(o);
                            i += 1;
                        } else if o.raw_start < n_end {
                            i += 1;
                        } else {
                            merged.push(n);
                            j += 1;
                        }
                    }
                    if merged.len() < target && i < self.rows.len() {
                        let take = (target - merged.len()).min(self.rows.len() - i);
                        merged.extend_from_slice(&self.rows[i..i + take]);
                    }
                    if merged.len() < target && j < staged.rows.len() {
                        let take = (target - merged.len()).min(staged.rows.len() - j);
                        merged.extend_from_slice(&staged.rows[j..j + take]);
                    }
                    if merged.capacity() > merged.len() {
                        merged.shrink_to_fit();
                    }
                    self.rows = merged;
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
) {
    let cap = staged.max_bytes.min(FIXED_WRAP_CACHE_MAX_BYTES);
    if let Some((at, t_old, t_new)) = edit {
        if !staged.is_empty() {
            staged.normalize();
        }
        if !staged.is_empty() && staged.all_inside(at, t_new) {
            cache.apply_edit_and_insert(at, t_old, t_new, staged.rows, staged.runs, cap);
        } else {
            cache.apply_edit_and_insert(at, t_old, t_new, Vec::new(), Vec::new(), cap);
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
/// and `heap_bytes <= 256 KiB` performs copy-on-write; otherwise builds fresh from `staged` (or
/// shares `prev` verbatim when neither bytes nor staged entries changed).
pub(in crate::paragraphs) fn finish_layout_wrap_cache(
    prev: Option<Rc<RefCell<FixedWrapCache>>>,
    stamps: Option<(WrapCacheStamp, WrapCacheStamp)>,
    edit: Option<(usize, usize, usize)>,
    staged: WrapStage,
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
                update_cache_in_place(&mut c, new_stamp, active_edit, staged);
                c.is_empty()
            };
            return (!empty).then_some(wc);
        }
        let cloned = {
            let c = wc.borrow();
            (c.heap_bytes() <= COW_MAX_BYTES).then(|| c.clone_data())
        };
        if let Some(mut next) = cloned {
            update_cache_in_place(&mut next, new_stamp, active_edit, staged);
            return (!next.is_empty()).then(|| Rc::new(RefCell::new(next)));
        }
        return fresh_from_staged(new_stamp, staged);
    }
    fresh_from_staged(new_stamp, staged)
}

/// Resolves the next [`FixedWrapCache`] across an incremental splice pass.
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
    if !allow_fw_plain || stamped_epoch != epoch_start {
        return None;
    }
    let fw = FixedWrapCfg::from_ascii(ascii, spec.style.family, scale, max_width, spec.mono_tab_columns, spec.wrap_anywhere)?;
    let old_stamp = WrapCacheStamp::from_cfg(old_len, style_key, epoch_start, family_features_hash, fw);
    let new_stamp = WrapCacheStamp::from_cfg(spec.content.len(), style_key, stamped_epoch, family_features_hash, fw);
    finish_layout_wrap_cache(prev, Some((old_stamp, new_stamp)), Some(edit), staged)
}
