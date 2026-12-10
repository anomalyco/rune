//! Cached retained-layer hit-run table and point-merged cursors combining base `SpatialGrid`
//! candidates with live `PresentedFrame::hit_order` runs in exact global painter order with zero
//! per-query heap allocations.

use std::ops::ControlFlow;

use rune_motion::{NodeId, Vec2};
use rustc_hash::FxHashMap;

use super::grid::{FwdCursor, GridKind, HitGrids, RevCursor};
use crate::present::{
    FrameId, HitEntry, HitQuery, PresentBridge, PresentedFrame, RetainedLayerId, SceneGeneration,
    TargetRegistry,
};
use crate::runtime::RuntimeCore;

/// Contiguous slice of `PresentedFrame::hit_order` belonging to one live retained layer.
#[derive(Clone, Copy)]
pub(super) struct HitRun {
    pub(super) content_idx: usize,
    pub(super) hit_slot: usize,
    pub(super) prefix_targets: usize,
    pub(super) start: usize,
    pub(super) end: usize,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<HitRun>() == 40);

#[derive(Clone, Copy, PartialEq, Eq)]
struct PresentedRunStamp {
    frame_id: FrameId,
    frame_scene_gen: SceneGeneration,
    bridge_scene_gen: SceneGeneration,
    base_len: usize,
    grid_seq: u64,
    contents_len: usize,
    contents_ptr: usize,
    hit_order_len: usize,
    hit_order_ptr: usize,
}

/// Reusable cache of `(runs, prefix_targets)` keyed by `(frame_id, scene_gen, bridge_scene_gen,
/// base_len, grid_seq)` so repeated point queries against the same frame allocate zero bytes.
#[derive(Default)]
pub(super) struct PresentedRunCache {
    stamp: Option<PresentedRunStamp>,
    pub(super) runs: Vec<HitRun>,
    pub(super) prefix_targets: Vec<usize>,
    pub(super) total_targets: usize,
    index_map: FxHashMap<RetainedLayerId, usize>,
    #[cfg(test)]
    pub(super) rebuilds: usize,
}

impl PresentedRunCache {
    #[inline]
    pub(super) fn retained_bytes(&self) -> usize {
        self.runs.capacity().saturating_mul(size_of::<HitRun>())
            .saturating_add(self.prefix_targets.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.index_map.capacity().saturating_mul(size_of::<(RetainedLayerId, usize)>() + 1))
    }

    #[inline]
    fn is_fresh(&self, stamp: PresentedRunStamp) -> bool { self.stamp == Some(stamp) }

    fn rebuild(&mut self, stamp: PresentedRunStamp, bridge: &PresentBridge, frame: &PresentedFrame, base_len: usize) {
        self.prefix_targets.clear();
        self.prefix_targets.reserve(bridge.contents.len());
        let mut total = 0usize;
        for c in &bridge.contents {
            self.prefix_targets.push(total);
            total = total.saturating_add(c.targets.len());
        }
        self.total_targets = total;

        self.index_map.clear();
        let use_map = bridge.contents.len() > 16;
        if use_map {
            self.index_map.reserve(bridge.contents.len());
            for (idx, c) in bridge.contents.iter().enumerate() {
                self.index_map.insert(c.layer_id, idx);
            }
        }
        let map_ref = use_map.then_some(&self.index_map);

        self.runs.clear();
        let entries = &frame.hit_order;
        let (mut i, mut needs_sort, mut prev_slot) = (0usize, false, usize::MAX);
        while i < entries.len() {
            let (layer, start) = (entries[i].layer, i);
            i += 1;
            while i < entries.len() && entries[i].layer == layer { i += 1; }
            let Some(content_idx) = resolve_content_idx(bridge, map_ref, layer) else { continue };
            let hit_slot = bridge.contents[content_idx].hit_slot.min(base_len);
            if hit_slot > prev_slot { needs_sort = true; }
            prev_slot = hit_slot;
            self.runs.push(HitRun { content_idx, hit_slot, prefix_targets: self.prefix_targets[content_idx], start, end: i });
        }
        if needs_sort {
            self.runs.sort_unstable_by_key(|r| (std::cmp::Reverse(r.hit_slot), r.start));
        }
        self.stamp = Some(stamp);
        #[cfg(test)]
        { self.rebuilds += 1; }
    }
}

/// Looks up `layer` inside `bridge.contents` in `O(1)` when `index_map` is populated (`L > 16`)
/// or via a tiny linear scan when `L <= 16`.
#[inline]
pub(super) fn resolve_content_idx(
    bridge: &PresentBridge,
    index_map: Option<&FxHashMap<RetainedLayerId, usize>>,
    layer: RetainedLayerId,
) -> Option<usize> {
    if let Some(map) = index_map {
        map.get(&layer).copied()
    } else {
        bridge.contents.iter().position(|c| c.layer_id == layer)
    }
}

#[inline]
pub(super) fn valid_run_entries<'a>(
    frame: &'a PresentedFrame,
    run: HitRun,
    reg: &TargetRegistry,
) -> Option<&'a [HitEntry]> {
    let entries = &frame.hit_order[run.start..run.end];
    if entries.first().is_some_and(|e| reg.check_layer(e.layer, e.layer_generation).is_err()) {
        return None;
    }
    Some(entries)
}

#[inline]
fn run_stamp(bridge: &PresentBridge, frame: &PresentedFrame, base_len: usize, grid_seq: u64) -> PresentedRunStamp {
    PresentedRunStamp {
        frame_id: frame.frame_id,
        frame_scene_gen: frame.scene_gen,
        bridge_scene_gen: bridge.scene_gen(),
        base_len,
        grid_seq,
        contents_len: bridge.contents.len(),
        contents_ptr: bridge.contents.as_ptr() as usize,
        hit_order_len: frame.hit_order.len(),
        hit_order_ptr: frame.hit_order.as_ptr() as usize,
    }
}

impl RuntimeCore {
    /// Ensures `HitGrids::presented_runs` is populated for `(frame.frame_id, bridge.scene_gen(), base_len)`.
    pub(super) fn ensure_presented_runs(&self, bridge: &PresentBridge, frame: &PresentedFrame, base_len: usize) {
        let stamp = run_stamp(bridge, frame, base_len, self.hit.grid_seq());
        if self.hit.grids.borrow().as_deref().is_some_and(|g| g.presented_runs.is_fresh(stamp)) {
            return;
        }
        let mut slot = self.hit.grids.borrow_mut();
        let grids = slot.get_or_insert_with(|| Box::new(HitGrids::default()));
        grids.presented_runs.rebuild(stamp, bridge, frame, base_len);
    }

    #[cfg(test)]
    pub(in crate::runtime::input::hit) fn presented_runs_rebuilds(&self) -> usize {
        self.hit.grids.borrow().as_deref().map_or(0, |g| g.presented_runs.rebuilds)
    }

    /// Walks merged normal UI hits (via `SpatialGrid` when above threshold) and retained
    /// `PresentedFrame::hit_order` entries at `(x, y)` in reverse global painter order with zero
    /// per-query allocations, passing each entry's exact unified global hit index to `f`.
    ///
    /// Note: holds a shared `self.hit.grids.borrow()` across `f`, so `f` must not mutably borrow
    /// `self.hit.grids`.
    #[inline]
    pub(in crate::runtime::input::hit) fn find_hit_with_presented<T>(
        &self, x: f32, y: f32, f: impl FnMut(usize, NodeId, [f32; 4]) -> Option<T>,
    ) -> Option<T> {
        self.find_hit_with_presented_opt_grid(x, y, true, f)
    }

    /// Variant of [`Self::find_hit_with_presented`] allowing callers to bypass `SpatialGrid` on
    /// fractional-zoom 1-ULP cell boundaries while preserving cached retained runs and zero-alloc
    /// traversal. Holds a shared `self.hit.grids.borrow()` across `f`.
    pub(super) fn find_hit_with_presented_opt_grid<T>(
        &self, x: f32, y: f32, allow_grid: bool, mut f: impl FnMut(usize, NodeId, [f32; 4]) -> Option<T>,
    ) -> Option<T> {
        let slice = &self.hit.hits;
        let base_len = slice.len();
        let Some(bridge) = self.paint.present.as_deref() else {
            return if allow_grid {
                self.find_base_hit_index_at(x, y, f)
            } else {
                slice.iter().enumerate().rev().find_map(|(k, &(id, r))| f(k, id, r))
            };
        };
        let point = Vec2::new(x, y);
        let selected = bridge.select_frame_for_query(&HitQuery::hover(point, self.present_event_time_s())).ok();
        let use_grid = allow_grid && self.should_use_grid(base_len, x, y);
        if use_grid { self.ensure_grid(GridKind::Hits, slice, |&e| e); }
        if let Some((ref frame, _, _)) = selected { self.ensure_presented_runs(bridge, frame, base_len); }
        let borrow = self.hit.grids.borrow();
        let (runs, total_targets) = match (&selected, borrow.as_deref()) {
            (Some(_), Some(g)) => (g.presented_runs.runs.as_slice(), g.presented_runs.total_targets),
            _ => (&[][..], bridge.contents.iter().map(|c| c.targets.len()).sum()),
        };
        let mut base_cur = if use_grid && let Some(s) = borrow.as_deref().and_then(|g| g.hits.query_slices(x, y)) {
            RevCursor::Grid(s)
        } else {
            RevCursor::Full(base_len)
        };
        let (mut ri, mut c_end, mut rem_targets, mut next_base) = (0usize, bridge.contents.len(), total_targets, base_cur.next());

        loop {
            let take_run = match (runs.get(ri), next_base) {
                (Some(run), Some(k)) => run.hit_slot > k,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            if take_run {
                let run = runs[ri];
                ri += 1;
                if let Some((ref frame, _, ref targets)) = selected {
                    let content = &bridge.contents[run.content_idx];
                    if content.is_occluded_at(point) { continue; }
                    let reg = targets.as_ref();
                    let Some(entries) = valid_run_entries(frame, run, reg) else { continue };
                    let mut local_cursor = content.targets.len();
                    for entry in entries {
                        if !entry.clipped_rect.contains(point)
                            || reg.check_target(entry.target, entry.target_generation).is_err()
                        {
                            continue;
                        }
                        let idx_u = entry.local_idx as usize;
                        let local_idx = if content.targets.get(idx_u).is_some_and(|t| t.target == entry.target) {
                            local_cursor = idx_u;
                            idx_u
                        } else {
                            content.targets[..local_cursor.min(content.targets.len())].iter()
                                .rposition(|t| t.target == entry.target)
                                .or_else(|| content.targets.iter().rposition(|t| t.target == entry.target))
                                .map_or(0, |idx| { local_cursor = idx; idx })
                        };
                        let unified_k = run.hit_slot + run.prefix_targets + local_idx;
                        if let Some(out) = f(unified_k, NodeId(entry.target.0), entry.clipped_rect.edges()) {
                            return Some(out);
                        }
                    }
                }
            } else if let Some(k) = next_base {
                next_base = base_cur.next();
                while c_end > 0 && bridge.contents[c_end - 1].hit_slot.min(base_len) > k {
                    c_end -= 1;
                    rem_targets = rem_targets.saturating_sub(bridge.contents[c_end].targets.len());
                }
                let (id, r) = slice[k];
                if let Some(out) = f(k + rem_targets, id, r) { return Some(out); }
            }
        }
        None
    }

    /// Visits merged normal UI hits and retained `PresentedFrame::hit_order` entries at `(x, y)`
    /// in reverse global painter order until `Break`. Holds a shared `self.hit.grids.borrow()`.
    pub(in crate::runtime::input::hit) fn for_each_hit_rev_with_presented(
        &self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4]) -> ControlFlow<()>,
    ) {
        let _ = self.find_hit_with_presented(x, y, |_, id, r| match f(id, r) {
            ControlFlow::Continue(()) => None,
            ControlFlow::Break(()) => Some(()),
        });
    }

    /// Visits merged normal UI hits (via `SpatialGrid` when above threshold) and retained
    /// `PresentedFrame::hit_order` entries at `(x, y)` in ascending global painter order. Holds a
    /// shared `self.hit.grids.borrow()` across `f`.
    pub(in crate::runtime::input::hit) fn for_each_hit_with_presented(
        &self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4]),
    ) {
        let slice = &self.hit.hits;
        let base_len = slice.len();
        let Some(bridge) = self.paint.present.as_deref() else {
            self.for_each_base_hit_at(x, y, f);
            return;
        };
        let point = Vec2::new(x, y);
        let Ok((frame, _, targets)) = bridge.select_frame_for_query(&HitQuery::hover(point, self.present_event_time_s())) else {
            self.for_each_base_hit_at(x, y, f);
            return;
        };
        let use_grid = self.should_use_grid(base_len, x, y);
        if use_grid { self.ensure_grid(GridKind::Hits, slice, |&e| e); }
        self.ensure_presented_runs(bridge, &frame, base_len);
        let borrow = self.hit.grids.borrow();
        let runs = borrow.as_deref().map_or(&[][..], |g| g.presented_runs.runs.as_slice());
        let mut base_cur = if use_grid && let Some(s) = borrow.as_deref().and_then(|g| g.hits.query_slices(x, y)) {
            FwdCursor::Grid(s)
        } else {
            FwdCursor::Full { cur: 0, end: base_len }
        };
        let reg = targets.as_ref();
        let (mut ri, mut next_base) = (runs.len(), base_cur.next());

        loop {
            let take_run = match (ri.checked_sub(1).map(|i| runs[i]), next_base) {
                (Some(run), Some(k)) => run.hit_slot <= k,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            if take_run {
                ri -= 1;
                let run = runs[ri];
                if bridge.contents[run.content_idx].is_occluded_at(point) { continue; }
                let Some(entries) = valid_run_entries(&frame, run, reg) else { continue };
                for entry in entries.iter().rev() {
                    if !entry.clipped_rect.contains(point)
                        || reg.check_target(entry.target, entry.target_generation).is_err()
                    {
                        continue;
                    }
                    f(NodeId(entry.target.0), entry.clipped_rect.edges());
                }
            } else if let Some(k) = next_base {
                next_base = base_cur.next();
                let (id, r) = slice[k];
                f(id, r);
            }
        }
    }
}
