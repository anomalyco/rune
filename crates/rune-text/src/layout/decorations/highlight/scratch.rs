//! Per-thread pooled scratch storage for `highlight_decorations_flow`, bounded in steady state
//! and dropped to `0 B` retained capacity when thread trim or rest hooks fire.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

use super::super::super::cursor::RangeBoxCache;
use super::super::{Visit, count_visit};
use super::{HighlightLineCache, HighlightRun, HighlightScratch};
use crate::{BoundingBox, hash_usable_cap};

/// Maximum logical entry target retained for pooled `HighlightLineCache` and `RangeBoxCache` maps
/// (gated with `hash_usable_cap` so `shrink_to` stays idempotent).
pub(super) const MAX_MAP_ENTRIES: usize = 64;

/// Maximum number of cleared `HighlightLine` run vectors retained in the free-list.
pub(super) const MAX_FREE_RUN_VECS: usize = 32;

/// Maximum retained element capacity for pooled `rects`, `intervals`, and recycled run vectors.
pub(super) const MAX_VEC_CAP: usize = 256;

#[derive(Default)]
struct PooledHighlightScratch {
    lines: HighlightLineCache,
    boxes: RangeBoxCache,
    rects: Vec<(BoundingBox, usize)>,
    intervals: Vec<(f64, f64, f64, f64)>,
}

rune_core::tls::thread_local! {
    static HIGHLIGHT_SCRATCH: RefCell<Option<PooledHighlightScratch>> = const { RefCell::new(None) };
    static HIGHLIGHT_REST_GEN: Cell<u64> = const { Cell::new(0) };
    static HIGHLIGHT_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn release_highlight_scratch() {
    HIGHLIGHT_REST_GEN
        .try_with(|g| g.set(g.get().wrapping_add(1)))
        .ok();
    let evicted = HIGHLIGHT_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(release_highlight_scratch);
    register_thread_rest_hook(release_highlight_scratch);
}

#[inline]
fn clear_and_cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) {
    vec.clear();
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
    }
}

fn clear_and_cap_line_cache(cache: &mut HighlightLineCache) {
    cache.free_runs.retain_mut(|runs| {
        let cap = runs.capacity();
        if cap == 0 || cap > MAX_VEC_CAP {
            return false;
        }
        runs.clear();
        true
    });
    cache.free_runs.truncate(MAX_FREE_RUN_VECS);
    for (_, mut line) in cache.lines.drain() {
        let cap = line.runs.capacity();
        if cap == 0 || cap > MAX_VEC_CAP || cache.free_runs.len() >= MAX_FREE_RUN_VECS {
            continue;
        }
        line.runs.clear();
        cache.free_runs.push(line.runs);
    }
    if cache.free_runs.capacity() > MAX_FREE_RUN_VECS {
        cache.free_runs.shrink_to(MAX_FREE_RUN_VECS);
    }
    if cache.lines.capacity() > hash_usable_cap(MAX_MAP_ENTRIES) {
        cache.lines.shrink_to(MAX_MAP_ENTRIES);
    }
}

struct HighlightScratchGuard {
    scratch: HighlightScratch,
    stashed_lines: HighlightLineCache,
    stashed_boxes: RangeBoxCache,
    rest_gen: u64,
}

impl Drop for HighlightScratchGuard {
    fn drop(&mut self) {
        let stale_gen = self.rest_gen.wrapping_add(1);
        if HIGHLIGHT_REST_GEN.try_with(Cell::get).unwrap_or(stale_gen) != self.rest_gen {
            return;
        }
        let lines = match self.scratch.lines.take() {
            Some(mut used) => {
                clear_and_cap_line_cache(&mut used);
                used
            }
            None => std::mem::take(&mut self.stashed_lines),
        };
        let boxes = match self.scratch.boxes.take() {
            Some(mut used) => {
                used.clear_and_cap(MAX_MAP_ENTRIES);
                used
            }
            None => std::mem::take(&mut self.stashed_boxes),
        };
        let mut rects = std::mem::take(&mut self.scratch.rects);
        clear_and_cap_vec(&mut rects, MAX_VEC_CAP);
        let mut intervals = std::mem::take(&mut self.scratch.intervals);
        clear_and_cap_vec(&mut intervals, MAX_VEC_CAP);
        let mut pending = Some(PooledHighlightScratch { lines, boxes, rects, intervals });
        let evicted = HIGHLIGHT_SCRATCH
            .try_with(|cell| {
                let mut slot = cell.try_borrow_mut().ok()?;
                let item = pending.take()?;
                slot.replace(item)
            })
            .ok()
            .flatten();
        drop(evicted);
        drop(pending);
    }
}

/// Runs `f` with a freshly cleared [`HighlightScratch`] taken from this thread's pool, or a fresh
/// fallback when entered re-entrantly or during TLS teardown.
///
/// When `multi` is `false`, `scratch.lines` and `scratch.boxes` stay `None` so single-highlight
/// passes use the direct scan path while any previously warmed caches remain parked on the guard.
pub(super) fn with_highlight_scratch<R>(
    multi: bool,
    f: impl FnOnce(&mut HighlightScratch) -> R,
) -> R {
    if !HIGHLIGHT_HOOKS_REGISTERED
        .try_with(|flag| flag.replace(true))
        .unwrap_or(true)
    {
        register_hooks();
    }
    let rest_gen = HIGHLIGHT_REST_GEN.try_with(Cell::get).unwrap_or(0);
    let pooled = HIGHLIGHT_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
        .unwrap_or_default();
    let (lines, stashed_lines) = if multi {
        (Some(pooled.lines), HighlightLineCache::default())
    } else {
        (None, pooled.lines)
    };
    let (boxes, stashed_boxes) = if multi {
        (Some(pooled.boxes), RangeBoxCache::default())
    } else {
        (None, pooled.boxes)
    };
    let mut guard = HighlightScratchGuard {
        scratch: HighlightScratch {
            lines,
            boxes,
            rects: pooled.rects,
            intervals: pooled.intervals,
            para_lines: None,
        },
        stashed_lines,
        stashed_boxes,
        rest_gen,
    };
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}

/// Sorts unsorted highlight runs by `start` and populates prefix-max end offsets in place,
/// matching `IntervalIndex::new` while retaining ownership of the recyclable `Vec`.
pub(super) fn finish_runs(runs: &mut [(HighlightRun, usize)], sorted: bool) {
    if !sorted {
        rune_core::sort::small_sort_unstable_by(runs, |a, b| a.0.start < b.0.start);
    }
    let mut cur_max = 0usize;
    for (_, max_end) in runs {
        cur_max = cur_max.max(*max_end);
        *max_end = cur_max;
    }
}

/// Binary-searches the first run whose prefix-max end fails `before`, counting
/// `Visit::HighlightRun` identically to `IntervalIndex::partition_from`.
pub(super) fn partition_runs_from(
    runs: &[(HighlightRun, usize)],
    before: impl Fn(usize) -> bool,
) -> &[(HighlightRun, usize)] {
    let first = runs.partition_point(|(_, p)| {
        count_visit(Visit::HighlightRun);
        before(*p)
    });
    &runs[first..]
}

/// Advances monotonic `cursor` to the first run whose prefix-max end fails `before`, falling back
/// to binary search when moving backward, matching `IntervalIndex::seek`.
pub(super) fn seek_runs(
    runs: &[(HighlightRun, usize)],
    cursor: &mut usize,
    before: impl Fn(usize) -> bool,
) -> &[(HighlightRun, usize)] {
    let mut i = *cursor;
    if i == 0 || before(runs[i - 1].1) {
        while i < runs.len() && before(runs[i].1) {
            count_visit(Visit::HighlightRun);
            i += 1;
        }
    } else {
        i = runs.partition_point(|(_, p)| {
            count_visit(Visit::HighlightRun);
            before(*p)
        });
    }
    *cursor = i;
    &runs[i..]
}

#[cfg(test)]
pub(super) struct ScratchStats {
    pub(super) lines_len: usize,
    pub(super) lines_cap: usize,
    pub(super) free_runs_len: usize,
    pub(super) free_runs_cap: usize,
    pub(super) free_runs_max_vec_cap: usize,
    pub(super) free_runs_total_len: usize,
    pub(super) boxes_lens: [usize; 3],
    pub(super) boxes_caps: [usize; 3],
    pub(super) boxes_spilled: bool,
    pub(super) rects_len: usize,
    pub(super) rects_cap: usize,
    pub(super) intervals_len: usize,
    pub(super) intervals_cap: usize,
}

#[cfg(test)]
pub(super) fn pooled_stats() -> Option<ScratchStats> {
    HIGHLIGHT_SCRATCH
        .try_with(|cell| {
            let slot = cell.borrow();
            let p = slot.as_ref()?;
            let (boxes_lens, boxes_caps, boxes_spilled) = p.boxes.stats();
            Some(ScratchStats {
                lines_len: p.lines.lines.len(),
                lines_cap: p.lines.lines.capacity(),
                free_runs_len: p.lines.free_runs.len(),
                free_runs_cap: p.lines.free_runs.capacity(),
                free_runs_max_vec_cap: p.lines.free_runs.iter().map(Vec::capacity).max().unwrap_or(0),
                free_runs_total_len: p.lines.free_runs.iter().map(Vec::len).sum(),
                boxes_lens,
                boxes_caps,
                boxes_spilled,
                rects_len: p.rects.len(),
                rects_cap: p.rects.capacity(),
                intervals_len: p.intervals.len(),
                intervals_cap: p.intervals.capacity(),
            })
        })
        .ok()
        .flatten()
}

#[cfg(test)]
pub(super) fn rest_gen() -> u64 {
    HIGHLIGHT_REST_GEN.try_with(Cell::get).unwrap_or(0)
}
