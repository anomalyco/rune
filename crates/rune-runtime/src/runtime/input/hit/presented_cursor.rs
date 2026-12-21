//! Cached retained-layer hit-run table and point-merged cursors combining base `SpatialGrid`
//! candidates with live `PresentedFrame::hit_order` runs in exact global painter order with zero
//! per-query heap allocations.

use std::ops::ControlFlow;

use rune_motion::{NodeId, Vec2};
use rune_core::fx::FxHashMap;

use super::grid::{
    FwdCursor, GRID_THRESHOLD, GridKind, HitGrids, RevCursor, SpatialGrid, find_rev_query,
};
use crate::present::{
    FrameId, HitEntry, HitQuery, PresentBridge, PresentRect, PresentedFrame,
    RetainedLayerContent, RetainedLayerId, RetainedTargetBinding, SceneGeneration, TargetId,
    TargetRegistry,
};
use crate::runtime::RuntimeCore;

/// Contiguous slice of `PresentedFrame::hit_order` belonging to one live retained layer.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct HitRun {
    #[doc(hidden)] pub content_idx: usize,
    #[doc(hidden)] pub hit_slot: usize,
    #[doc(hidden)] pub prefix_targets: usize,
    #[doc(hidden)] pub start: usize,
    #[doc(hidden)] pub end: usize,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<HitRun>() == 40);

/// Minimum `bridge.contents.len()` above which cached `index_map` and `root_map` tables replace
/// linear scans (matching the existing `> 16` threshold).
const CONTENTS_INDEX_THRESHOLD: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
struct ContentsIndexStamp {
    bridge_scene_gen: SceneGeneration,
    grid_seq: u64,
    contents_len: usize,
    contents_ptr: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PresentedRunStamp {
    frame_id: FrameId,
    frame_scene_gen: SceneGeneration,
    contents: ContentsIndexStamp,
    base_len: usize,
    hit_order_len: usize,
    hit_order_ptr: usize,
}

type TargetSnap = (TargetId, u64, NodeId, [u32; 4]);

#[inline]
fn snap_target(t: &RetainedTargetBinding) -> TargetSnap {
    let r = t.local_rect;
    (
        t.target,
        u64::from(t.generation.0),
        t.node_id,
        [r.x.to_bits(), r.y.to_bits(), r.w.to_bits(), r.h.to_bits()],
    )
}

/// Cached local-space [`SpatialGrid`] over one [`RetainedLayerContent::targets`] slice, keyed by
/// [`RetainedLayerId`] so 120 Hz `PoseOnly` scroll ticks and target-identical recaptures reuse the
/// same grid without rebuilding.
struct LayerTargetGrid {
    targets_snap: Vec<TargetSnap>,
    origin_x: f32,
    origin_y: f32,
    grid: SpatialGrid,
}

impl LayerTargetGrid {
    fn build(content: &RetainedLayerContent) -> Option<Self> {
        let len = content.targets.len();
        if len < GRID_THRESHOLD {
            return None;
        }
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for t in &content.targets {
            let r = t.local_rect;
            if r.is_empty() {
                continue;
            }
            let x1 = r.right();
            let y1 = r.bottom();
            if !(x1.is_finite() && y1.is_finite()) {
                return None;
            }
            min_x = min_x.min(r.x);
            min_y = min_y.min(r.y);
            max_x = max_x.max(x1);
            max_y = max_y.max(y1);
        }
        if !(min_x.is_finite() && min_y.is_finite() && max_x > min_x && max_y > min_y) {
            return None;
        }
        let origin_x = min_x - 1.0;
        let origin_y = min_y - 1.0;
        let span_w = (max_x - origin_x) + 1.0;
        let span_h = (max_y - origin_y) + 1.0;
        if !(span_w > 0.0 && span_h > 0.0 && span_w.is_finite() && span_h.is_finite()) {
            return None;
        }
        let mut grid = SpatialGrid::default();
        grid.rebuild_raw(span_w, span_h, len, |idx| {
            let r = content.targets[idx].local_rect;
            if r.is_empty() {
                return [0.0; 4];
            }
            // Pad conservatively by 1e-3 pt so f32 rounding between `point - content_origin` and
            // `content_origin + r` never misses a target on a grid cell boundary.
            let x0 = (r.x - origin_x - 1e-3).max(0.0);
            let y0 = (r.y - origin_y - 1e-3).max(0.0);
            let x1 = (r.right() - origin_x + 1e-3).min(span_w);
            let y1 = (r.bottom() - origin_y + 1e-3).min(span_h);
            [x0, y0, x1, y1]
        });
        Some(Self {
            targets_snap: content.targets.iter().map(snap_target).collect(),
            origin_x,
            origin_y,
            grid,
        })
    }

    #[inline]
    fn matches_targets(&self, content: &RetainedLayerContent) -> bool {
        self.targets_snap.len() == content.targets.len()
            && self
                .targets_snap
                .iter()
                .zip(&content.targets)
                .all(|(snap, t)| *snap == snap_target(t))
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        self.grid
            .retained_bytes()
            .saturating_add(self.targets_snap.capacity().saturating_mul(size_of::<TargetSnap>()))
    }
}

/// Soft cap before sweeping retired [`RetainedLayerId`] grid entries out of `layer_grids`.
const LAYER_GRID_SWEEP_CAP: usize = 32;

/// Reusable cache of `(runs, prefix_targets)` keyed by `(frame_id, scene_gen, bridge_scene_gen,
/// base_len, grid_seq)` and stamp-validated `(index_map, root_map)` lookups for `bridge.contents`
/// so repeated point, wheel, tooltip, and pose queries allocate zero bytes, plus lazy local-space
/// target grids keyed by [`RetainedLayerId`] across 120 Hz `PoseOnly` ticks.
#[derive(Default)]
#[doc(hidden)] pub struct PresentedRunCache {
    stamp: Option<PresentedRunStamp>,
    #[doc(hidden)] pub runs: Vec<HitRun>,
    #[doc(hidden)] pub prefix_targets: Vec<usize>,
    #[doc(hidden)] pub total_targets: usize,
    contents_stamp: Option<ContentsIndexStamp>,
    index_map: FxHashMap<RetainedLayerId, usize>,
    root_map: FxHashMap<NodeId, usize>,
    layer_grids: FxHashMap<RetainedLayerId, Option<LayerTargetGrid>>,
    layer_grids_gen: u64,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub rebuilds: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub layer_grid_rebuilds: usize,
}

impl PresentedRunCache {
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        // Only count heap buffers owned by each `LayerTargetGrid` (`SpatialGrid` Vecs); inline
        // `LayerTargetGrid` storage is already accounted for in `self.layer_grids.capacity()`.
        let layer_grid_heap: usize = self
            .layer_grids
            .values()
            .filter_map(|g| g.as_ref().map(LayerTargetGrid::heap_bytes))
            .sum();
        self.runs.capacity().saturating_mul(size_of::<HitRun>())
            .saturating_add(self.prefix_targets.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.index_map.capacity().saturating_mul(size_of::<(RetainedLayerId, usize)>() + 1))
            .saturating_add(self.root_map.capacity().saturating_mul(size_of::<(NodeId, usize)>() + 1))
            .saturating_add(
                self.layer_grids
                    .capacity()
                    .saturating_mul(size_of::<(RetainedLayerId, Option<LayerTargetGrid>)>() + 1),
            )
            .saturating_add(layer_grid_heap)
    }

    fn ensure_layer_grids(&mut self, bridge: &PresentBridge) {
        let mut live_eligible = 0usize;
        for content in &bridge.contents {
            if content.has_stationary_targets || content.targets.len() < GRID_THRESHOLD {
                continue;
            }
            live_eligible += 1;
            let fresh = self
                .layer_grids
                .get(&content.layer_id)
                .is_some_and(|slot| slot.as_ref().is_some_and(|g| g.matches_targets(content)));
            if !fresh {
                let built = LayerTargetGrid::build(content);
                #[cfg(any(test, feature = "test-helpers"))]
                if built.is_some() {
                    self.layer_grid_rebuilds += 1;
                }
                self.layer_grids.insert(content.layer_id, built);
            }
        }
        // Evict retired `RetainedLayerId` entries in O(L) only when stale ids exist and either
        // `layer_grids` grew past `LAYER_GRID_SWEEP_CAP` or `bridge.scene_gen()` advanced.
        let scene_gen = bridge.scene_gen().0;
        let scene_advanced = self.layer_grids_gen != scene_gen;
        self.layer_grids_gen = scene_gen;
        if self.layer_grids.len() > live_eligible
            && (self.layer_grids.len() > LAYER_GRID_SWEEP_CAP || scene_advanced)
        {
            if live_eligible == 0 {
                self.layer_grids.clear();
            } else if bridge.contents.len() <= 16 {
                self.layer_grids
                    .retain(|&id, _| bridge.contents.iter().any(|c| c.layer_id == id));
            } else {
                let live_ids: rune_core::fx::FxHashSet<RetainedLayerId> =
                    bridge.contents.iter().map(|c| c.layer_id).collect();
                self.layer_grids.retain(|id, _| live_ids.contains(id));
            }
        }
    }

    #[inline]
    fn layer_grid_for(&self, content: &RetainedLayerContent) -> Option<&LayerTargetGrid> {
        if content.has_stationary_targets { return None; }
        self.layer_grids
            .get(&content.layer_id)
            .and_then(|slot| slot.as_ref())
            .filter(|g| g.matches_targets(content))
    }

    #[inline]
    fn is_fresh(&self, stamp: PresentedRunStamp) -> bool { self.stamp == Some(stamp) }

    fn ensure_contents_index(&mut self, stamp: ContentsIndexStamp, bridge: &PresentBridge) {
        if bridge.contents.len() <= CONTENTS_INDEX_THRESHOLD {
            if self.contents_stamp.is_some() {
                self.index_map.clear();
                self.root_map.clear();
                self.contents_stamp = None;
            }
            return;
        }
        if self.contents_stamp == Some(stamp) {
            return;
        }
        self.index_map.clear();
        self.root_map.clear();
        self.index_map.reserve(bridge.contents.len());
        self.root_map.reserve(bridge.contents.len());
        for (idx, c) in bridge.contents.iter().enumerate() {
            // Preserve `origin/dev` duplicate parity: `index_map` is last-wins (matching prior
            // `collect`/`insert` for `len > 16`), while `root_map` is first-wins (matching
            // `Iterator::find` in `presented_pose_for`).
            self.index_map.insert(c.layer_id, idx);
            self.root_map.entry(c.root_node).or_insert(idx);
        }
        self.contents_stamp = Some(stamp);
    }

    fn rebuild(&mut self, stamp: PresentedRunStamp, bridge: &PresentBridge, frame: &PresentedFrame, base_len: usize) {
        self.prefix_targets.clear();
        self.prefix_targets.reserve(bridge.contents.len());
        let mut total = 0usize;
        for c in &bridge.contents {
            self.prefix_targets.push(total);
            total = total.saturating_add(c.targets.len());
        }
        self.total_targets = total;

        self.ensure_contents_index(stamp.contents, bridge);
        let map_ref = self.contents_stamp.is_some().then_some(&self.index_map);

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
            rune_core::sort::small_sort_unstable_by(&mut self.runs, |a, b| {
                (b.hit_slot, a.start) < (a.hit_slot, b.start)
            });
        }
        self.stamp = Some(stamp);
        #[cfg(any(test, feature = "test-helpers"))]
        { self.rebuilds += 1; }
    }
}

/// Looks up `layer` inside `bridge.contents` in `O(1)` when `index_map` is populated (`L > 16`)
/// or via a tiny linear scan when `L <= 16`.
#[inline]
#[doc(hidden)] pub fn resolve_content_idx(
    bridge: &PresentBridge,
    index_map: Option<&FxHashMap<RetainedLayerId, usize>>,
    layer: RetainedLayerId,
) -> Option<usize> {
    if let Some(map) = index_map {
        map.get(&layer).copied()
    } else if bridge.contents.len() > CONTENTS_INDEX_THRESHOLD {
        bridge.contents.iter().rposition(|c| c.layer_id == layer)
    } else {
        bridge.contents.iter().position(|c| c.layer_id == layer)
    }
}

/// Looks up `root_node` inside `bridge.contents` in `O(1)` when `root_map` is populated
/// (`L > 16`, first-wins) or via a tiny linear scan when `L <= 16`.
#[inline]
pub(super) fn resolve_root_idx(
    bridge: &PresentBridge,
    root_map: Option<&FxHashMap<NodeId, usize>>,
    root_node: NodeId,
) -> Option<usize> {
    if let Some(map) = root_map {
        map.get(&root_node).copied()
    } else {
        bridge.contents.iter().position(|c| c.root_node == root_node)
    }
}

#[inline]
#[doc(hidden)] pub fn valid_run_entries<'a>(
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
fn contents_index_stamp(bridge: &PresentBridge, grid_seq: u64) -> ContentsIndexStamp {
    ContentsIndexStamp {
        bridge_scene_gen: bridge.scene_gen(),
        grid_seq,
        contents_len: bridge.contents.len(),
        contents_ptr: bridge.contents.as_ptr().addr(),
    }
}

#[inline]
fn run_stamp(bridge: &PresentBridge, frame: &PresentedFrame, base_len: usize, grid_seq: u64) -> PresentedRunStamp {
    PresentedRunStamp {
        frame_id: frame.frame_id,
        frame_scene_gen: frame.scene_gen,
        contents: contents_index_stamp(bridge, grid_seq),
        base_len,
        hit_order_len: frame.hit_order.len(),
        hit_order_ptr: frame.hit_order.as_ptr().addr(),
    }
}

impl RuntimeCore {
    /// Ensures `HitGrids::presented_runs` is populated for `(frame.frame_id, bridge.scene_gen(), base_len)`.
    #[doc(hidden)] pub fn ensure_presented_runs(&self, bridge: &PresentBridge, frame: &PresentedFrame, base_len: usize) {
        let stamp = run_stamp(bridge, frame, base_len, self.hit.grid_seq());
        if self.hit.grids.borrow().as_deref().is_some_and(|g| g.presented_runs.is_fresh(stamp)) {
            return;
        }
        let mut slot = self.hit.grids.borrow_mut();
        let grids = slot.get_or_insert_with(|| Box::new(HitGrids::default()));
        grids.presented_runs.rebuild(stamp, bridge, frame, base_len);
        grids.presented_runs.ensure_layer_grids(bridge);
    }

    /// Passes cached `(index_map, root_map)` to `f` when `bridge.contents.len() > 16`, populating
    /// them once per `(bridge_scene_gen, grid_seq, contents_len, contents_ptr)`. Passes
    /// `(None, None)` without allocating when `len <= 16`, and without panicking if
    /// `self.hit.grids` is already borrowed while a rebuild is needed.
    #[inline]
    pub(super) fn with_presented_contents_index<R>(
        &self,
        bridge: &PresentBridge,
        f: impl FnOnce(
            Option<&FxHashMap<RetainedLayerId, usize>>,
            Option<&FxHashMap<NodeId, usize>>,
        ) -> R,
    ) -> R {
        if bridge.contents.len() <= CONTENTS_INDEX_THRESHOLD {
            return f(None, None);
        }
        let stamp = contents_index_stamp(bridge, self.hit.grid_seq());
        if let Ok(borrow) = self.hit.grids.try_borrow() {
            if let Some(g) = borrow.as_deref()
                && g.presented_runs.contents_stamp == Some(stamp)
            {
                return f(Some(&g.presented_runs.index_map), Some(&g.presented_runs.root_map));
            }
        }
        if let Ok(mut slot) = self.hit.grids.try_borrow_mut() {
            let grids = slot.get_or_insert_with(|| Box::new(HitGrids::default()));
            grids.presented_runs.ensure_contents_index(stamp, bridge);
        } else {
            return f(None, None);
        }
        let borrow = self.hit.grids.borrow();
        if let Some(g) = borrow.as_deref()
            && g.presented_runs.contents_stamp == Some(stamp)
        {
            f(Some(&g.presented_runs.index_map), Some(&g.presented_runs.root_map))
        } else {
            f(None, None)
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn presented_runs_rebuilds(&self) -> usize {
        self.hit.grids.borrow().as_deref().map_or(0, |g| g.presented_runs.rebuilds)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn presented_layer_grid_rebuilds(&self) -> usize {
        self.hit.grids.borrow().as_deref().map_or(0, |g| g.presented_runs.layer_grid_rebuilds)
    }

    /// Walks merged normal UI hits (via `SpatialGrid` when above threshold) and retained
    /// `PresentedFrame::hit_order` entries at `(x, y)` in reverse global painter order with zero
    /// per-query allocations, passing each entry's exact unified global hit index to `f`.
    ///
    /// Note: holds a shared `self.hit.grids.borrow()` across `f`, so `f` must not mutably borrow
    /// `self.hit.grids`.
    #[inline]
    #[doc(hidden)] pub fn find_hit_with_presented<T>(
        &self, x: f32, y: f32, f: impl FnMut(usize, NodeId, [f32; 4]) -> Option<T>,
    ) -> Option<T> {
        self.find_hit_with_presented_opt_grid(x, y, true, f)
    }

    /// Variant of [`Self::find_hit_with_presented`] allowing callers to bypass `SpatialGrid` on
    /// fractional-zoom 1-ULP cell boundaries while preserving cached retained runs and zero-alloc
    /// traversal. Holds a shared `self.hit.grids.borrow()` across `f`.
    #[inline]
    #[doc(hidden)] pub fn find_hit_with_presented_opt_grid<T>(
        &self, x: f32, y: f32, allow_grid: bool, mut f: impl FnMut(usize, NodeId, [f32; 4]) -> Option<T>,
    ) -> Option<T> {
        let mut out = None;
        self.find_hit_with_presented_opt_grid_dyn(x, y, allow_grid, &mut |k, id, r| {
            out = f(k, id, r);
            out.is_some()
        });
        out
    }

    #[inline(never)]
    fn find_hit_with_presented_opt_grid_dyn(
        &self,
        x: f32,
        y: f32,
        allow_grid: bool,
        visit: &mut dyn FnMut(usize, NodeId, [f32; 4]) -> bool,
    ) -> bool {
        let slice = &self.hit.hits;
        let base_len = slice.len();
        let Some(bridge) = self.paint.present.as_deref() else {
            return if allow_grid {
                self.find_base_hit_index_at(x, y, |k, id, r| visit(k, id, r).then_some(())).is_some()
            } else {
                slice.iter().enumerate().rev().any(|(k, &(id, r))| visit(k, id, r))
            };
        };
        let point = Vec2::new(x, y);
        let selected = bridge.select_frame_for_query(&bridge.effective_hit_query(&HitQuery::hover(point, self.present_event_time_s()))).ok();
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
                    // Fast local-space spatial grid lookup keyed by `LayerContentKey` when this
                    // layer has `>= GRID_THRESHOLD` targets: one `layer_clip.contains(point)`
                    // check and a local-space query at `point - (screen_bounds.origin -
                    // snapped_scroll_offset)` avoid scanning every visible entry across 120 Hz
                    // `PoseOnly` scroll ticks with zero per-tick spatial grid rebuilds.
                    if allow_grid
                        && !content.has_stationary_targets
                        && let Some(sample) = frame.layer(content.layer_id)
                        && sample.content_id == Some(content.key.0)
                        && sample.opacity > 0.0
                        && content.targets.len() >= GRID_THRESHOLD
                        && let Some(layer_clip) = sample.visible_bounds.and_then(|v| v.intersect(frame.viewport))
                        && let Some(lg) = borrow.as_deref().and_then(|g| g.presented_runs.layer_grid_for(content))
                    {
                        if !layer_clip.contains(point) {
                            continue;
                        }
                        let content_origin = Vec2::new(
                            sample.screen_bounds.x - sample.snapped_scroll_offset.x,
                            sample.screen_bounds.y - sample.snapped_scroll_offset.y,
                        );
                        let local_x = point.x - content_origin.x;
                        let local_y = point.y - content_origin.y;
                        let qx = local_x - lg.origin_x;
                        let qy = local_y - lg.origin_y;
                        if let Some(query) = lg.grid.query_fast(qx, qy) {
                            let hit = find_rev_query(query, |local_idx| {
                                let binding = content.targets.get(local_idx)?;
                                let screen_rect = PresentRect::new(
                                    content_origin.x + binding.local_rect.x,
                                    content_origin.y + binding.local_rect.y,
                                    binding.local_rect.w,
                                    binding.local_rect.h,
                                );
                                let clipped_rect = screen_rect.intersect(layer_clip)?;
                                // Match `build_hit_order`'s `TargetId` / `TargetGeneration` checks;
                                // `entries` already validated `layer_generation` via `valid_run_entries`.
                                if !clipped_rect.contains(point)
                                    || reg.check_target(binding.target, binding.generation).is_err()
                                {
                                    return None;
                                }
                                let unified_k = run.hit_slot + run.prefix_targets + local_idx;
                                visit(unified_k, binding.node_id, clipped_rect.edges()).then_some(())
                            });
                            if hit.is_some() {
                                return true;
                            }
                            continue;
                        }
                        // Local point fell outside all local_rects' bounding box (hence misses every target).
                        continue;
                    }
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
                        if visit(unified_k, NodeId(entry.target.0), entry.clipped_rect.edges()) {
                            return true;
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
                if visit(k + rem_targets, id, r) { return true; }
            }
        }
        false
    }

    /// Visits merged normal UI hits and retained `PresentedFrame::hit_order` entries at `(x, y)`
    /// in reverse global painter order until `Break`. Holds a shared `self.hit.grids.borrow()`.
    #[doc(hidden)] pub fn for_each_hit_rev_with_presented(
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
    #[doc(hidden)] pub fn for_each_hit_with_presented(
        &self, x: f32, y: f32, mut f: impl FnMut(NodeId, [f32; 4]),
    ) {
        let slice = &self.hit.hits;
        let base_len = slice.len();
        let Some(bridge) = self.paint.present.as_deref() else {
            self.for_each_base_hit_at(x, y, f);
            return;
        };
        let point = Vec2::new(x, y);
        let Ok((frame, _, targets)) = bridge.select_frame_for_query(&bridge.effective_hit_query(&HitQuery::hover(point, self.present_event_time_s()))) else {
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
                let content = &bridge.contents[run.content_idx];
                if content.is_occluded_at(point) { continue; }
                let Some(entries) = valid_run_entries(&frame, run, reg) else { continue };
                if !content.has_stationary_targets
                    && let Some(sample) = frame.layer(content.layer_id)
                    && sample.content_id == Some(content.key.0)
                    && sample.opacity > 0.0
                    && content.targets.len() >= GRID_THRESHOLD
                    && let Some(layer_clip) = sample.visible_bounds.and_then(|v| v.intersect(frame.viewport))
                    && let Some(lg) = borrow.as_deref().and_then(|g| g.presented_runs.layer_grid_for(content))
                {
                    if !layer_clip.contains(point) {
                        continue;
                    }
                    let content_origin = Vec2::new(
                        sample.screen_bounds.x - sample.snapped_scroll_offset.x,
                        sample.screen_bounds.y - sample.snapped_scroll_offset.y,
                    );
                    let qx = (point.x - content_origin.x) - lg.origin_x;
                    let qy = (point.y - content_origin.y) - lg.origin_y;
                    if let Some(slices) = lg.grid.query_slices(qx, qy) {
                        let mut cur = FwdCursor::Grid(slices);
                        while let Some(local_idx) = cur.next() {
                            let Some(binding) = content.targets.get(local_idx) else { continue };
                            let screen_rect = PresentRect::new(
                                content_origin.x + binding.local_rect.x,
                                content_origin.y + binding.local_rect.y,
                                binding.local_rect.w,
                                binding.local_rect.h,
                            );
                            let Some(clipped_rect) = screen_rect.intersect(layer_clip) else { continue };
                            if !clipped_rect.contains(point)
                                || reg.check_target(binding.target, binding.generation).is_err()
                            {
                                continue;
                            }
                            f(binding.node_id, clipped_rect.edges());
                        }
                    }
                    continue;
                }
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
