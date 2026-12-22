//! Per-thread pooled scratch storage for `styled_decorations_in_lines` and
//! `styled_decorations_custom`, bounded in steady state and dropped to `0 B` retained capacity
//! when thread trim or rest hooks fire.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

use super::super::super::cursor::RangeBoxCache;
use super::StyledLineCache;
use crate::{BoundingBox, hash_usable_cap};

/// Logical entry target retained for pooled `StyledLineCache` and `RangeBoxCache` maps
/// (gated with `hash_usable_cap` so `shrink_to` stays idempotent; `64` resolves to `112` usable).
pub(super) const MAX_MAP_ENTRIES: usize = 64;

/// Maximum number of cleared `StyledLine` run vectors retained in the free-list.
pub(super) const MAX_FREE_RUN_VECS: usize = 32;

/// Maximum retained element capacity for pooled geometry vectors and recycled run vectors.
pub(super) const MAX_VEC_CAP: usize = 256;

#[derive(Default)]
pub(super) struct StyledScratch {
    pub(super) lines: StyledLineCache,
    pub(super) boxes: RangeBoxCache,
    pub(super) rects: Vec<(BoundingBox, usize)>,
    pub(super) intervals: Vec<(f64, f64, f64, f64)>,
    pub(super) custom_boxes: Vec<(BoundingBox, f32, usize)>,
    pub(super) custom_intervals: Vec<(f64, f64)>,
}

rune_core::tls::thread_local! {
    static STYLED_SCRATCH: RefCell<Option<StyledScratch>> = const { RefCell::new(None) };
    static STYLED_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static STYLED_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn release_styled_scratch() {
    STYLED_REST_EPOCH
        .try_with(|epoch| epoch.set(epoch.get().wrapping_add(1)))
        .ok();
    let evicted = STYLED_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(release_styled_scratch);
    register_thread_rest_hook(release_styled_scratch);
}

#[inline]
fn clear_and_cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) {
    vec.clear();
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
    }
}

fn clear_and_cap_line_cache(cache: &mut StyledLineCache) {
    cache.free_runs.retain_mut(|runs| {
        let cap = runs.capacity();
        if cap == 0 || cap > MAX_VEC_CAP {
            return false;
        }
        runs.clear();
        true
    });
    cache.free_runs.truncate(MAX_FREE_RUN_VECS);
    for (_, line) in cache.lines.drain() {
        let mut runs = line.index.entries;
        let cap = runs.capacity();
        if cap == 0 || cap > MAX_VEC_CAP || cache.free_runs.len() >= MAX_FREE_RUN_VECS {
            continue;
        }
        runs.clear();
        cache.free_runs.push(runs);
    }
    if cache.free_runs.capacity() > MAX_FREE_RUN_VECS {
        cache.free_runs.shrink_to(MAX_FREE_RUN_VECS);
    }
    if cache.lines.capacity() > hash_usable_cap(MAX_MAP_ENTRIES) {
        cache.lines.shrink_to(MAX_MAP_ENTRIES);
    }
}

struct StyledScratchGuard {
    scratch: StyledScratch,
    rest_epoch: u64,
}

impl Drop for StyledScratchGuard {
    fn drop(&mut self) {
        let stale_epoch = self.rest_epoch.wrapping_add(1);
        if STYLED_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) != self.rest_epoch {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        clear_and_cap_line_cache(&mut scratch.lines);
        scratch.boxes.clear_and_cap(MAX_MAP_ENTRIES);
        clear_and_cap_vec(&mut scratch.rects, MAX_VEC_CAP);
        clear_and_cap_vec(&mut scratch.intervals, MAX_VEC_CAP);
        clear_and_cap_vec(&mut scratch.custom_boxes, MAX_VEC_CAP);
        clear_and_cap_vec(&mut scratch.custom_intervals, MAX_VEC_CAP);
        let mut incoming = Some(scratch);
        let evicted = STYLED_SCRATCH
            .try_with(|cell| {
                let mut slot = cell.try_borrow_mut().ok()?;
                if STYLED_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) != self.rest_epoch {
                    return None;
                }
                let item = incoming.take()?;
                slot.replace(item)
            })
            .ok()
            .flatten();
        drop(evicted);
        drop(incoming);
    }
}

/// Runs `f` with a freshly cleared [`StyledScratch`] taken from this thread's pool, or a fresh
/// fallback when entered re-entrantly or during TLS teardown.
pub(super) fn with_styled_scratch<R>(f: impl FnOnce(&mut StyledScratch) -> R) -> R {
    if !STYLED_HOOKS_REGISTERED
        .try_with(|flag| flag.replace(true))
        .unwrap_or(true)
    {
        register_hooks();
    }
    let rest_epoch = STYLED_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let scratch = STYLED_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut guard = StyledScratchGuard { scratch, rest_epoch };
    let out = f(&mut guard.scratch);
    drop(guard);
    out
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
    pub(super) custom_boxes_len: usize,
    pub(super) custom_boxes_cap: usize,
    pub(super) custom_intervals_len: usize,
    pub(super) custom_intervals_cap: usize,
}

#[cfg(test)]
pub(super) fn pooled_stats() -> Option<ScratchStats> {
    STYLED_SCRATCH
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
                custom_boxes_len: p.custom_boxes.len(),
                custom_boxes_cap: p.custom_boxes.capacity(),
                custom_intervals_len: p.custom_intervals.len(),
                custom_intervals_cap: p.custom_intervals.capacity(),
            })
        })
        .ok()
        .flatten()
}

#[cfg(test)]
pub(super) fn rest_epoch() -> u64 {
    STYLED_REST_EPOCH.try_with(Cell::get).unwrap_or(0)
}
