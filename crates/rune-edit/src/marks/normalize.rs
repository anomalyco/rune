//! Keeping inline marks canonical: a cheap check for already-normalized marks, then clamping,
//! stripping marks from code, rule and heading lines, and merging same-kind ranges.

use std::cell::{Cell, RefCell};
use std::collections::BinaryHeap;

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

use super::*;

/// Maximum element capacity kept warm per pooled buffer after an active trim hook fires
/// (`events` keeps twice this capacity because each overlapping mark emits start and end events).
pub(super) const ACTIVE_TRIM_CAP: usize = 64;
/// Maximum element capacity kept warm per pooled buffer between calls in steady state
/// (`events` keeps twice this capacity because each overlapping mark emits start and end events).
pub(super) const MAX_RETAINED_CAP: usize = 256;

/// Per-thread scratch buffers reused across non-canonical [`TextEdit::normalize_marks`] calls.
#[derive(Default)]
pub(super) struct MarkNormScratch {
    pub(super) work: Vec<(usize, MarkRange)>,
    pub(super) aux: Vec<(usize, MarkRange)>,
    strip_all: Vec<Range<usize>>,
    strip_bold: Vec<Range<usize>>,
    events: Vec<(usize, bool, usize)>,
    active: Vec<bool>,
    heap: BinaryHeap<(usize, usize)>,
}

#[inline]
fn clear_and_cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) -> usize {
    vec.clear();
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
        if vec.capacity() > max_cap {
            *vec = Vec::new();
        }
    }
    vec.capacity()
}

#[inline]
fn clear_and_cap_heap<T: Ord>(heap: &mut BinaryHeap<T>, max_cap: usize) -> usize {
    heap.clear();
    if heap.capacity() > max_cap {
        heap.shrink_to(max_cap);
        if heap.capacity() > max_cap {
            *heap = BinaryHeap::new();
        }
    }
    heap.capacity()
}

impl MarkNormScratch {
    fn clear_and_cap(&mut self, max_cap: usize) -> bool {
        let event_cap = max_cap.saturating_mul(2);
        let kept = clear_and_cap_vec(&mut self.work, max_cap)
            | clear_and_cap_vec(&mut self.aux, max_cap)
            | clear_and_cap_vec(&mut self.strip_all, max_cap)
            | clear_and_cap_vec(&mut self.strip_bold, max_cap)
            | clear_and_cap_vec(&mut self.events, event_cap)
            | clear_and_cap_vec(&mut self.active, max_cap)
            | clear_and_cap_heap(&mut self.heap, max_cap);
        kept > 0
    }
}

rune_core::tls::thread_local! {
    static MARK_NORM_SCRATCH: RefCell<Option<MarkNormScratch>> = const { RefCell::new(None) };
    static MARK_NORM_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static MARK_NORM_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn park_scratch(scratch: MarkNormScratch, expected_epoch: u64) {
    let stale_epoch = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    MARK_NORM_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && MARK_NORM_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

fn trim_mark_norm_scratch() {
    let epoch = MARK_NORM_REST_EPOCH
        .try_with(|epoch| {
            let next = epoch.get().wrapping_add(1);
            epoch.set(next);
            next
        })
        .ok();
    let taken = MARK_NORM_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    let Some(mut scratch) = taken else {
        return;
    };
    let Some(epoch) = epoch else {
        drop(scratch);
        return;
    };
    if scratch.clear_and_cap(ACTIVE_TRIM_CAP) {
        park_scratch(scratch, epoch);
    }
}

fn release_mark_norm_scratch() {
    MARK_NORM_REST_EPOCH
        .try_with(|epoch| epoch.set(epoch.get().wrapping_add(1)))
        .ok();
    let evicted = MARK_NORM_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(trim_mark_norm_scratch);
    register_thread_rest_hook(release_mark_norm_scratch);
}

struct MarkNormScratchGuard {
    scratch: MarkNormScratch,
    rest_epoch: u64,
}

impl Drop for MarkNormScratchGuard {
    fn drop(&mut self) {
        let stale_epoch = self.rest_epoch.wrapping_add(1);
        if MARK_NORM_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) != self.rest_epoch {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        if scratch.clear_and_cap(MAX_RETAINED_CAP) {
            park_scratch(scratch, self.rest_epoch);
        }
    }
}

/// Runs `f` with a cleared [`MarkNormScratch`] taken from this thread's slot, or a fresh fallback
/// when entered re-entrantly or during TLS teardown.
pub(super) fn with_mark_norm_scratch<R>(f: impl FnOnce(&mut MarkNormScratch) -> R) -> R {
    if !MARK_NORM_HOOKS_REGISTERED
        .try_with(|flag| flag.replace(true))
        .unwrap_or(true)
    {
        register_hooks();
    }
    let rest_epoch = MARK_NORM_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let scratch = MARK_NORM_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut guard = MarkNormScratchGuard { scratch, rest_epoch };
    debug_assert!(guard.scratch.work.is_empty());
    debug_assert!(guard.scratch.aux.is_empty());
    debug_assert!(guard.scratch.strip_all.is_empty());
    debug_assert!(guard.scratch.strip_bold.is_empty());
    debug_assert!(guard.scratch.events.is_empty());
    debug_assert!(guard.scratch.active.is_empty());
    debug_assert!(guard.scratch.heap.is_empty());
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}

#[inline]
fn take_mark_range(slot: &mut MarkRange) -> MarkRange {
    std::mem::replace(slot, MarkRange { start: 0, end: 0, mark: Mark::Bold })
}

impl TextEdit {
    fn marks_are_canonical(&self, bits: u16, has_strip: bool) -> bool {
        let (marks, bytes, len) = (self.marks.as_slice(), self.text.as_bytes(), self.text.len());
        let (mut last_kind, mut prev_key) = ([None::<usize>; 8], None);
        for (i, m) in marks.iter().enumerate() {
            let k = m.mark.kind_order();
            if bits & (1 << k) == 0 || m.start >= m.end || m.end > len
                || !self.text.is_char_boundary(m.start) || !self.text.is_char_boundary(m.end)
            {
                return false;
            }
            if let Mark::Color(h) = &m.mark
                && (h.len() != 7 || !h.starts_with('#') || !h.as_bytes()[1..].iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            {
                return false;
            }
            if let Mark::Link(url) = &m.mark
                && !html::is_safe_href(url)
            {
                return false;
            }
            if matches!(m.mark, Mark::Pill(_)) && bytes[m.start..m.end].contains(&b'\n') {
                return false;
            }
            let key = (m.start, m.end, k);
            if prev_key.is_some_and(|pk| pk > key) { return false; }
            prev_key = Some(key);
            if let Some(prev) = last_kind[k as usize].map(|pi| &marks[pi]) {
                let ok = match k {
                    6 => prev.end <= m.start,
                    5 | 7 => prev.end < m.start || (prev.end == m.start && prev.mark != m.mark),
                    _ => prev.end < m.start,
                };
                if !ok { return false; }
            }
            last_kind[k as usize] = Some(i);
        }
        if has_strip && !marks.is_empty() {
            let runs = self.blocks.runs();
            let stop_line = runs.last().map_or(0, |r| r.end as usize);
            let (mut mi, mut max_any, mut max_bold, mut ri) = (0usize, 0usize, 0usize, 0usize);
            let mut line_bad = |idx: usize, ls: usize, le: usize| -> bool {
                while mi < marks.len() && marks[mi].start < le {
                    let m = &marks[mi];
                    max_any = max_any.max(m.end);
                    if m.mark == Mark::Bold { max_bold = max_bold.max(m.end); }
                    mi += 1;
                }
                while ri < runs.len() && (runs[ri].end as usize) <= idx { ri += 1; }
                let blk = runs.get(ri).filter(|r| (r.start as usize) <= idx).map_or(Block::Paragraph, |r| r.block);
                (matches!(blk, Block::Code | Block::Rule) && max_any > ls)
                    || (blk.is_heading() && max_bold > ls)
            };
            let (mut ls, mut idx) = (0, 0);
            for (i, &b) in bytes.iter().enumerate() {
                if b == b'\n' {
                    if line_bad(idx, ls, i + 1) { return false; }
                    (ls, idx) = (i + 1, idx + 1);
                    if idx >= stop_line { return true; }
                }
            }
            if idx < stop_line && line_bad(idx, ls, len) { return false; }
        }
        true
    }

    pub(crate) fn normalize_marks(&mut self) {
        if self.marks.is_empty() {
            return;
        }
        let bits = self.effective_allowed_marks();
        let has_strip = self.blocks.any(|b| matches!(b, Block::Code | Block::Rule | Block::Heading(_)));
        if self.marks_are_canonical(bits, has_strip) {
            return;
        }
        with_mark_norm_scratch(|scratch| {
            let len = self.text.len();
            let slice = self.marks.as_slice();
            for (i, m) in slice.iter().enumerate() {
                if bits & (1 << m.mark.kind_order()) == 0 {
                    continue;
                }
                let start = Self::clamp_char_boundary(&self.text, m.start);
                let end = Self::clamp_char_boundary(&self.text, m.end);
                if start >= end || end > len {
                    continue;
                }
                let mark = match &m.mark {
                    Mark::Link(url) if !html::is_safe_href(url) => continue,
                    Mark::Color(raw) => {
                        let Some(norm) = html::normalize_hex(raw) else { continue };
                        Mark::Color(norm)
                    }
                    other => other.clone(),
                };
                if scratch.work.is_empty() {
                    scratch.work.reserve(slice.len() - i);
                }
                let orig_idx = scratch.work.len();
                scratch.work.push((orig_idx, MarkRange { start, end, mark }));
            }
            if scratch.work.is_empty() {
                self.marks.clear();
                return;
            }

            // Strip all inline marks from `Block::Code` and `Block::Rule` lines, and strip
            // redundant `Mark::Bold` from `Block::Heading` lines (headings are inherently bold).
            if has_strip {
                let runs = self.blocks.runs();
                // Lines at or past the final stripping run never strip marks, so stop scanning there.
                let stop_line = runs
                    .iter()
                    .rfind(|r| matches!(r.block, Block::Code | Block::Rule | Block::Heading(_)))
                    .map_or(0, |r| r.end as usize);
                let mut line_start = 0;
                let mut idx = 0;
                let mut ri = 0;
                while idx < stop_line {
                    while ri < runs.len() && (runs[ri].end as usize) <= idx {
                        ri += 1;
                    }
                    let blk = runs
                        .get(ri)
                        .filter(|r| (r.start as usize) <= idx)
                        .map_or(Block::Paragraph, |r| r.block);
                    let nl = self.text[line_start..].find('\n');
                    let line_end = nl.map_or(len, |rel| line_start + rel + 1);
                    if matches!(blk, Block::Code | Block::Rule) {
                        scratch.strip_all.push(line_start..line_end);
                        scratch.strip_bold.push(line_start..line_end);
                    } else if blk.is_heading() {
                        scratch.strip_bold.push(line_start..line_end);
                    }
                    let Some(rel) = nl else {
                        break;
                    };
                    line_start += rel + 1;
                    idx += 1;
                }
                // `strip_all` is always a subset of `strip_bold`.
                if !scratch.strip_bold.is_empty() {
                    scratch.aux.reserve(scratch.work.len());
                    for (orig_idx, m) in scratch.work.drain(..) {
                        let excluded = if m.mark == Mark::Bold {
                            &scratch.strip_bold
                        } else {
                            &scratch.strip_all
                        };
                        let mut start = m.start;
                        let first = excluded.partition_point(|cr| cr.end <= start);
                        for cr in &excluded[first..] {
                            if cr.start >= m.end {
                                break;
                            }
                            if start < cr.start {
                                scratch.aux.push((
                                    orig_idx,
                                    MarkRange { start, end: cr.start, mark: m.mark.clone() },
                                ));
                            }
                            start = start.max(cr.end);
                        }
                        if start < m.end {
                            scratch.aux.push((
                                orig_idx,
                                MarkRange { start, end: m.end, mark: m.mark },
                            ));
                        }
                    }
                    std::mem::swap(&mut scratch.work, &mut scratch.aux);
                }
                if scratch.work.is_empty() {
                    self.marks.clear();
                    return;
                }
            }

            // Partition by mark kind and sort each kind by `(start, end, orig_idx)` in one pass
            // so `Pill` ties stay stable and `Link`/`Color` overlap checks avoid `bounds`.
            rune_core::sort::small_sort_unstable_by(&mut scratch.work, |a, b| {
                (a.1.mark.kind_order(), a.1.start, a.1.end, a.0)
                    < (b.1.mark.kind_order(), b.1.start, b.1.end, b.0)
            });

            let bytes = self.text.as_bytes();
            let mut merged = Vec::with_capacity(scratch.work.len());
            let mut run_start = 0;
            while run_start < scratch.work.len() {
                let kind = scratch.work[run_start].1.mark.kind_order();
                let mut run_end = run_start + 1;
                while run_end < scratch.work.len()
                    && scratch.work[run_end].1.mark.kind_order() == kind
                {
                    run_end += 1;
                }
                if kind == 6 {
                    // `Mark::Pill`: whole objects on one line that never merge; the first of two
                    // overlapping pills wins (`run` is already sorted by `(start, end, orig_idx)`).
                    let mut end = 0;
                    for (_, m) in &mut scratch.work[run_start..run_end] {
                        if m.start >= end && !bytes[m.start..m.end].contains(&b'\n') {
                            end = m.end;
                            merged.push(take_mark_range(m));
                        }
                    }
                } else if (kind == 5 || kind == 7)
                    && scratch.work[run_start..run_end]
                        .windows(2)
                        .any(|w| w[1].1.start < w[0].1.end)
                {
                    // `Mark::Link` / `Mark::Color`: resolve overlaps so later original entries
                    // overwrite earlier ones, then merge adjacent equal values.
                    resolve_overlapping_marks(
                        &scratch.work[run_start..run_end],
                        &mut merged,
                        &mut scratch.events,
                        &mut scratch.active,
                        &mut scratch.heap,
                    );
                } else {
                    // Boolean marks and disjoint `Link`/`Color` runs are already sorted by
                    // `(start, end)`; coalesce overlapping boolean or adjacent equal ranges.
                    let mut run = scratch.work[run_start..run_end].iter_mut();
                    if let Some((_, first)) = run.next() {
                        let mut cur = take_mark_range(first);
                        for (_, m) in run {
                            if m.mark == cur.mark && m.start <= cur.end {
                                cur.end = cur.end.max(m.end);
                            } else {
                                merged.push(cur);
                                cur = take_mark_range(m);
                            }
                        }
                        merged.push(cur);
                    }
                }
                run_start = run_end;
            }
            scratch.work.clear();

            rune_core::sort::small_sort_unstable_by(&mut merged, |a, b| {
                (a.start, a.end, a.mark.kind_order()) < (b.start, b.end, b.mark.kind_order())
            });
            self.marks.replace_if_changed(merged);
        });
    }
}

/// Resolves overlapping `Mark::Link` / `Mark::Color` entries in `O(M log M)` time with later
/// original entries (`list[i].0`) winning, appending sorted, disjoint, equal-value-coalesced
/// ranges to `merged` and cloning each winning mark only when emitting a final interval.
fn resolve_overlapping_marks(
    list: &[(usize, MarkRange)],
    merged: &mut Vec<MarkRange>,
    events: &mut Vec<(usize, bool, usize)>,
    active: &mut Vec<bool>,
    heap: &mut BinaryHeap<(usize, usize)>,
) {
    events.clear();
    events.reserve(list.len() * 2);
    for (local_idx, (_, m)) in list.iter().enumerate() {
        if m.start < m.end {
            events.push((m.start, true, local_idx));
            events.push((m.end, false, local_idx));
        }
    }
    if events.is_empty() {
        return;
    }
    rune_core::sort::small_sort_unstable_by(events, |a, b| a.0 < b.0);

    active.clear();
    active.resize(list.len(), false);
    heap.clear();
    heap.reserve(list.len());
    let mut last_top: Option<usize> = None;
    let mut prev_pos = events[0].0;
    let mut ei = 0;

    while ei < events.len() {
        let pos = events[ei].0;
        if pos > prev_pos {
            if let Some(&(_, top)) = heap.peek() {
                let extends = last_top
                    .is_some_and(|prev| prev == top || list[prev].1.mark == list[top].1.mark);
                if extends {
                    if let Some(last) = merged.last_mut() {
                        last.end = pos;
                    }
                } else {
                    merged.push(MarkRange {
                        start: prev_pos,
                        end: pos,
                        mark: list[top].1.mark.clone(),
                    });
                }
                last_top = Some(top);
            } else {
                last_top = None;
            }
        }
        // Apply every start/end event at `pos` together; since `m.start < m.end`, all `local_idx`
        // values at `pos` are distinct, so tie order among same-position events is immaterial.
        // Key the max-heap by `(orig_idx, local_idx)` so later original entries still win after
        // sorting by `(start, end, orig_idx)`, while keeping stripped fragments distinct in
        // `active` via `local_idx`.
        while ei < events.len() && events[ei].0 == pos {
            let (_, is_start, local_idx) = events[ei];
            active[local_idx] = is_start;
            if is_start {
                heap.push((list[local_idx].0, local_idx));
            }
            ei += 1;
        }
        while heap.peek().is_some_and(|&(_, top)| !active[top]) {
            heap.pop();
        }
        prev_pos = pos;
    }
}

#[cfg(test)]
pub(super) struct MarkNormScratchStats {
    pub(super) work_len: usize,
    pub(super) work_cap: usize,
    pub(super) aux_len: usize,
    pub(super) aux_cap: usize,
    pub(super) strip_all_len: usize,
    pub(super) strip_all_cap: usize,
    pub(super) strip_bold_len: usize,
    pub(super) strip_bold_cap: usize,
    pub(super) events_len: usize,
    pub(super) events_cap: usize,
    pub(super) active_len: usize,
    pub(super) active_cap: usize,
    pub(super) heap_len: usize,
    pub(super) heap_cap: usize,
}

#[cfg(test)]
pub(super) fn mark_norm_scratch_stats() -> Option<MarkNormScratchStats> {
    MARK_NORM_SCRATCH
        .try_with(|cell| {
            let slot = cell.try_borrow().ok()?;
            let s = slot.as_ref()?;
            Some(MarkNormScratchStats {
                work_len: s.work.len(),
                work_cap: s.work.capacity(),
                aux_len: s.aux.len(),
                aux_cap: s.aux.capacity(),
                strip_all_len: s.strip_all.len(),
                strip_all_cap: s.strip_all.capacity(),
                strip_bold_len: s.strip_bold.len(),
                strip_bold_cap: s.strip_bold.capacity(),
                events_len: s.events.len(),
                events_cap: s.events.capacity(),
                active_len: s.active.len(),
                active_cap: s.active.capacity(),
                heap_len: s.heap.len(),
                heap_cap: s.heap.capacity(),
            })
        })
        .ok()
        .flatten()
}

#[cfg(test)]
pub(super) fn mark_norm_rest_epoch() -> u64 {
    MARK_NORM_REST_EPOCH.try_with(Cell::get).unwrap_or(0)
}

#[cfg(test)]
pub(super) fn mark_norm_hooks_registered() -> bool {
    MARK_NORM_HOOKS_REGISTERED.try_with(Cell::get).unwrap_or(false)
}
