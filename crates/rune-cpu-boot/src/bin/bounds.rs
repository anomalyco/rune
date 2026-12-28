//! Parallel `pixel_bounds` computation across visible non-scope instance runs separated by
//! `Kind::Layer` / `Kind::LayerEnd` markers, plus CPU effect-slot barrier planning and coalescing.

use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_paint::{EffectBackdropInput, Instance, Kind, SpatialNode, slot_scissor};
#[cfg(any(feature = "layer-effects", test))]
use rune_paint::{LayerStep, plan_effect_backdrop_batches};

use super::super::effect::{EffectMember, rect_tiles};
use super::super::{Scene, backdrop, raster};
use super::{Layer, Show, TOP, covers_any_full_tile, cut, non_scope_bounds, pixel_bounds, region_tiles};

/// Minimum total visible non-scope instances across all runs before `pixel_bounds` fans out
/// across pool workers.
const PARALLEL_BIN_MIN: usize = 1024;
/// Target non-scope instances per parallel work batch.
const BIN_CHUNK: usize = 256;

/// Strictly ascending `(instance_index, plan_index)` scope table replacing `FxHashMap<u32, u32>`
/// on `Bins`, queried via `binary_search_by_key` while keeping the `.get(&u32)` lookup contract.
#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct ScopeMarks(pub(super) Vec<(u32, u32)>);

impl ScopeMarks {
    #[inline]
    pub(crate) fn get(&self, idx: &u32) -> Option<&u32> {
        self.0.binary_search_by_key(idx, |&(k, _)| k).ok().map(|i| &self.0[i].1)
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[(u32, u32)] {
        &self.0
    }
}

/// Reusable scratch buffers for `plan_barriers`, pooled inside [`super::BinsScratch`].
#[derive(Default)]
pub(super) struct BarrierScratch {
    candidates: Vec<(EffectMember, bool)>,
    coalesce_map: Vec<usize>,
    inputs: Vec<EffectBackdropInput>,
    consumed: Vec<bool>,
}

impl BarrierScratch {
    pub(super) fn clear(&mut self) {
        self.candidates.clear();
        self.coalesce_map.clear();
        self.inputs.clear();
        self.consumed.clear();
    }
}

/// One phase barrier in `raster::run_with_cache`: either a top-level `Kind::BackdropBlur` or a
/// (single or coalesced) batch of top-level `Kind::Effect` slots.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum Barrier {
    Blur { at: u32, blur_idx: usize },
    Effect { at: u32, members: Range<usize> },
    EffectLayer { at: u32, plan: u32 },
}

impl Barrier {
    #[inline]
    pub(crate) const fn at(&self) -> u32 {
        match *self {
            Self::Blur { at, .. } | Self::Effect { at, .. } | Self::EffectLayer { at, .. } => at,
        }
    }
}

/// Marks every `Show::Render` layer whose scope contains a `Kind::Effect` when `scene.cpu_effects`
/// is enabled. Returns `true` if any layer was marked.
pub(super) fn mark_cpu_effect_layers(scene: &Scene<'_>, layers: &mut [Layer]) -> bool {
    let (want_fx, want_blur) = (scene.cpu_effects, scene.sw_fx.enabled);
    if (!want_fx && !want_blur) || layers.is_empty() {
        return false;
    }
    let has_any = scene.instances.iter().any(|i| match i.kind() {
        Some(Kind::Effect) => want_fx,
        Some(Kind::BackdropBlur) => want_blur,
        _ => false,
    });
    if !has_any {
        return false;
    }
    let mut any_fx = false;
    for l in layers.iter_mut() {
        if l.show != Show::Render || l.end <= l.begin + 1 {
            continue;
        }
        let start = (l.begin as usize) + 1;
        let end = (l.end as usize).min(scene.instances.len());
        if start >= end { continue; }
        let slice = &scene.instances[start..end];
        let has_fx = want_fx && slice.iter().any(|i| i.kind() == Some(Kind::Effect));
        let has_blur = want_blur && slice.iter().any(|i| i.kind() == Some(Kind::BackdropBlur));
        if has_fx || has_blur {
            l.cpu_effect = true;
            any_fx |= has_fx;
        }
    }
    any_fx
}

#[inline]
fn outer_from_inside(inside: Option<[i32; 4]>) -> Option<Option<[u32; 4]>> {
    match inside {
        None => Some(None),
        Some([x0, y0, x1, y1]) if x1 > x0 && y1 > y0 => {
            Some(Some([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32]))
        }
        Some(_) => None,
    }
}

/// Target-local pixel bounds `[x0, y0, x1, y1)` for a `Kind::Effect` slot via `slot_scissor`.
#[inline]
pub(super) fn effect_slot_bounds(
    scene: &Scene<'_>,
    local_idx: u32,
    size: (u32, u32),
    inside: Option<[i32; 4]>,
) -> [i32; 4] {
    let Some(outer) = outer_from_inside(inside) else {
        return [0; 4];
    };
    let (_, root_inst) = scene.root_instance(local_idx);
    let draw = scene.effect_backdrop_at(local_idx);
    match slot_scissor(root_inst, draw.as_ref(), scene.origin, [size.0, size.1], outer, None) {
        Some(([sx, sy, sw, sh], _)) => [sx as i32, sy as i32, (sx + sw) as i32, (sy + sh) as i32],
        None => [0; 4],
    }
}

#[cfg(any(feature = "layer-effects", test))]
fn layer_step_at(
    layers: &[Layer],
    scope: &ScopeMarks,
    begin: u32,
) -> Option<LayerStep> {
    let &p = scope.get(&begin)?;
    let l = layers.get(p as usize)?;
    if l.begin != begin || l.end < begin {
        return None;
    }
    match l.show {
        Show::Hidden => Some(LayerStep::Skip { end: l.end }),
        Show::Flat | Show::InlineCutout(_) => Some(LayerStep::Inline),
        Show::Render => {
            if l.cpu_effect {
                return Some(LayerStep::Barrier);
            }
            let b = l.bounds;
            if b[2] <= b[0] || b[3] <= b[1] {
                Some(LayerStep::Skip { end: l.end })
            } else {
                Some(LayerStep::Composite {
                    end: l.end,
                    bounds: [b[0] as f32, b[1] as f32, b[2] as f32, b[3] as f32],
                })
            }
        }
    }
}

/// One contiguous visible non-scope instance run sharing the same enclosing clip and layer target.
#[derive(Clone, Copy)]
pub(super) struct BoundsRun {
    pub start: u32,
    pub end: u32,
    pub inside: Option<[i32; 4]>,
    pub within_val: u32,
    pub stack_empty: bool,
}

struct Batch<'a> {
    first: usize,
    last: usize,
    runs: &'a [BoundsRun],
    bounds: &'a mut [[i32; 4]],
    within: &'a mut [u32],
}

/// Safe disjoint work cursor over ascending `BoundsRun` spans, handing each worker a batch of up
/// to `BIN_CHUNK` non-scope instances with disjoint mutable slices into `bounds` and `within`.
struct RunCursor<'a> {
    runs: &'a [BoundsRun],
    run_idx: usize,
    at: usize,
    bounds_rest: &'a mut [[i32; 4]],
    within_rest: &'a mut [u32],
}

impl<'a> RunCursor<'a> {
    fn new(runs: &'a [BoundsRun], bounds: &'a mut [[i32; 4]], within: &'a mut [u32]) -> Self {
        Self {
            runs,
            run_idx: 0,
            at: 0,
            bounds_rest: bounds,
            within_rest: within,
        }
    }

    fn next_batch(&mut self) -> Option<Batch<'a>> {
        let run0 = loop {
            let &r = self.runs.get(self.run_idx)?;
            if r.end > r.start {
                break r;
            }
            self.run_idx += 1;
        };
        let start0 = (run0.start as usize).max(self.at);
        if start0 > self.at {
            let skip = start0 - self.at;
            let (_, b_tail) = std::mem::take(&mut self.bounds_rest).split_at_mut(skip);
            let (_, w_tail) = std::mem::take(&mut self.within_rest).split_at_mut(skip);
            self.bounds_rest = b_tail;
            self.within_rest = w_tail;
            self.at = start0;
        }

        let batch_run_start = self.run_idx;
        let first = self.at;
        let mut taken = 0usize;
        let mut cur_idx = self.run_idx;
        let mut cur_at = self.at;
        let mut last = first;

        while let Some(&r) = self.runs.get(cur_idx) {
            let rs = (r.start as usize).max(cur_at);
            let re = r.end as usize;
            if re <= rs {
                cur_idx += 1;
                continue;
            }
            let avail = re - rs;
            let budget = BIN_CHUNK.saturating_sub(taken);
            if avail > budget && taken > 0 {
                break;
            }
            let step = avail.min(budget);
            last = rs + step;
            taken += step;
            cur_at = last;
            if last == re {
                cur_idx += 1;
            }
            if taken >= BIN_CHUNK {
                break;
            }
        }

        let batch_run_end =
            if cur_idx < self.runs.len() && cur_at > self.runs[cur_idx].start as usize {
                cur_idx + 1
            } else {
                cur_idx
            };
        let span_len = last - first;
        let (b_chunk, b_tail) = std::mem::take(&mut self.bounds_rest).split_at_mut(span_len);
        let (w_chunk, w_tail) = std::mem::take(&mut self.within_rest).split_at_mut(span_len);
        self.bounds_rest = b_tail;
        self.within_rest = w_tail;
        self.run_idx = cur_idx;
        self.at = last;

        Some(Batch {
            first,
            last,
            runs: &self.runs[batch_run_start..batch_run_end],
            bounds: b_chunk,
            within: w_chunk,
        })
    }
}

/// Computes `bounds` and `within` for every non-scope run in `runs`, collects top-level
/// `BackdropBlur` and `Kind::Effect` barriers into `blurs`/`effect_members`/`barriers`/`quiet`,
/// and records full-tile `Rect`/`Effect` candidates in `full_tile`, fanning out across `wide`
/// whenever `total_non_scope >= PARALLEL_BIN_MIN`.
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_bounds(
    scene: &Scene<'_>,
    runs: &[BoundsRun],
    total_non_scope: usize,
    size: (u32, u32),
    cols: u32,
    rows: u32,
    wide: Option<&dyn raster::Exec>,
    layers: &[Layer],
    scope: &ScopeMarks,
    bounds: &mut [[i32; 4]],
    within: &mut [u32],
    quiet: &mut [bool],
    blurs: &mut Vec<(u32, backdrop::Record)>,
    effect_members: &mut Vec<EffectMember>,
    barriers: &mut Vec<Barrier>,
    full_tile: &mut Vec<u32>,
    barrier_scratch: &mut BarrierScratch,
) {
    let (w, h) = size;
    let (wi, hi) = (w as i32, h as i32);
    let mut saw_effect_slot = false;
    if let Some(exec) = wide
        && exec.threads() > 1
        && total_non_scope >= PARALLEL_BIN_MIN
    {
        let saw_blur = AtomicBool::new(false);
        let saw_full = AtomicBool::new(false);
        let saw_fx = AtomicBool::new(false);
        let work = Mutex::new(RunCursor::new(runs, bounds, within));
        exec.run(&|| loop {
            let next = work.lock().unwrap_or_else(|e| e.into_inner()).next_batch();
            let Some(batch) = next else { break };
            let mut local_blur = false;
            let mut local_full = false;
            let mut local_fx = false;
            for r in batch.runs {
                let lo = (r.start as usize).max(batch.first);
                let hi_idx = (r.end as usize).min(batch.last);
                if hi_idx <= lo {
                    continue;
                }
                let rel_lo = lo - batch.first;
                let rel_hi = hi_idx - batch.first;
                if r.within_val != TOP {
                    batch.within[rel_lo..rel_hi].fill(r.within_val);
                }
                let track_full = r.within_val == TOP;
                for (off, (slot, i)) in batch.bounds[rel_lo..rel_hi]
                    .iter_mut()
                    .zip(&scene.instances[lo..hi_idx])
                    .enumerate()
                {
                    let idx = lo + off;
                    let kind = i.kind();
                    if kind == Some(Kind::BackdropBlur) {
                        if r.stack_empty || (scene.sw_fx.enabled && track_full) {
                            local_blur = true;
                        }
                        *slot = [0; 4];
                        continue;
                    }
                    if scene.cpu_effects && track_full && kind == Some(Kind::Effect) {
                        local_fx = true;
                    }
                    let b = non_scope_bounds(scene, idx, i, wi, hi, r.inside);
                    *slot = b;
                    if track_full
                        && (kind == Some(Kind::Rect)
                            || (!scene.cpu_effects && kind == Some(Kind::Effect)))
                        && covers_any_full_tile(b, w, h, cols, rows)
                    {
                        local_full = true;
                    }
                }
            }
            if local_blur {
                saw_blur.store(true, Ordering::Relaxed);
            }
            if local_full {
                saw_full.store(true, Ordering::Relaxed);
            }
            if local_fx {
                saw_fx.store(true, Ordering::Relaxed);
            }
        });
        if saw_blur.load(Ordering::Relaxed) {
            for r in runs {
                if !r.stack_empty && !(scene.sw_fx.enabled && r.within_val == TOP) {
                    continue;
                }
                let (start, end) = (r.start as usize, r.end as usize);
                for (off, i) in scene.instances[start..end].iter().enumerate() {
                    if i.kind() != Some(Kind::BackdropBlur) {
                        continue;
                    }
                    let at = start + off;
                    let bb = backdrop::bounds(i, (w, h));
                    bounds[at] = r.inside.map_or(bb, |o| super::cut(bb, o));
                    if let Some(rec) = backdrop::plan(i, (w, h)) {
                        for t in region_tiles(rec.region, cols, rows) {
                            quiet[t] = true;
                        }
                        blurs.push((at as u32, rec));
                    }
                }
            }
        }
        if saw_full.load(Ordering::Relaxed) {
            for r in runs {
                if r.within_val != TOP {
                    continue;
                }
                let (start, end) = (r.start as usize, r.end as usize);
                for (off, (b, i)) in bounds[start..end]
                    .iter()
                    .zip(&scene.instances[start..end])
                    .enumerate()
                {
                    if covers_any_full_tile(*b, w, h, cols, rows)
                        && (i.kind() == Some(Kind::Rect)
                            || (!scene.cpu_effects && i.kind() == Some(Kind::Effect)))
                    {
                        full_tile.push((start + off) as u32);
                    }
                }
            }
        }
        saw_effect_slot = saw_fx.load(Ordering::Relaxed);
    } else {
        for r in runs {
            let (start, end) = (r.start as usize, r.end as usize);
            if r.within_val != TOP {
                within[start..end].fill(r.within_val);
            }
            let track_full = r.within_val == TOP;
            for (off, (slot, i)) in bounds[start..end]
                .iter_mut()
                .zip(&scene.instances[start..end])
                .enumerate()
            {
                let idx = start + off;
                let kind = i.kind();
                if kind == Some(Kind::BackdropBlur) {
                    if r.stack_empty || (scene.sw_fx.enabled && track_full) {
                        let bb = backdrop::bounds(i, (w, h));
                        *slot = r.inside.map_or(bb, |o| super::cut(bb, o));
                        if let Some(rec) = backdrop::plan(i, (w, h)) {
                            for t in region_tiles(rec.region, cols, rows) {
                                quiet[t] = true;
                            }
                            blurs.push((idx as u32, rec));
                        }
                    }
                    continue;
                }
                if scene.cpu_effects && track_full && kind == Some(Kind::Effect) {
                    saw_effect_slot = true;
                }
                let b = non_scope_bounds(scene, idx, i, wi, hi, r.inside);
                *slot = b;
                if track_full
                    && (kind == Some(Kind::Rect)
                        || (!scene.cpu_effects && kind == Some(Kind::Effect)))
                    && covers_any_full_tile(b, w, h, cols, rows)
                {
                    full_tile.push(idx as u32);
                }
            }
        }
    }
    plan_barriers(
        scene,
        runs,
        size,
        cols,
        rows,
        layers,
        scope,
        bounds,
        blurs,
        quiet,
        effect_members,
        barriers,
        saw_effect_slot,
        barrier_scratch,
    );
}

fn barrier_at_lt(a: &Barrier, b: &Barrier) -> bool {
    a.at() < b.at()
}

#[allow(clippy::too_many_arguments)]
fn plan_barriers(
    scene: &Scene<'_>,
    runs: &[BoundsRun],
    size: (u32, u32),
    cols: u32,
    rows: u32,
    layers: &[Layer],
    scope: &ScopeMarks,
    bounds: &[[i32; 4]],
    blurs: &[(u32, backdrop::Record)],
    quiet: &mut [bool],
    effect_members: &mut Vec<EffectMember>,
    barriers: &mut Vec<Barrier>,
    saw_effect_slot: bool,
    barrier_scratch: &mut BarrierScratch,
) {
    effect_members.clear();
    barriers.clear();
    for (blur_idx, &(at, _)) in blurs.iter().enumerate() {
        barriers.push(Barrier::Blur { at, blur_idx });
    }
    if !scene.cpu_effects && !scene.sw_fx.enabled {
        return;
    }
    // `layers` is sorted by strictly ascending `begin`, so tracking the furthest `end` of prior
    // turned or CPU-effect `Show::Render` scopes checks strict enclosure in O(1) per layer.
    let mut added_effect_layers = false;
    let mut max_isolated_end = 0u32;
    for (p, l) in layers.iter().enumerate() {
        if l.show != Show::Render {
            continue;
        }
        let enclosed = l.end < max_isolated_end;
        if (l.turn.is_some() || l.cpu_effect) && l.end > max_isolated_end {
            max_isolated_end = l.end;
        }
        if !l.cpu_effect || enclosed {
            continue;
        }
        let b = bounds[l.end as usize];
        if b[2] <= b[0] || b[3] <= b[1] {
            continue;
        }
        let r = [b[0] as u32, b[1] as u32, (b[2] - b[0]) as u32, (b[3] - b[1]) as u32];
        for t in rect_tiles(r, cols, rows) {
            quiet[t] = true;
        }
        barriers.push(Barrier::EffectLayer { at: l.end, plan: p as u32 });
        added_effect_layers = true;
    }
    if !scene.cpu_effects || !saw_effect_slot {
        if added_effect_layers {
            rune_core::sort::small_sort_unstable_by(barriers, barrier_at_lt);
        }
        return;
    }
    let (w, h) = size;
    let candidates = &mut barrier_scratch.candidates;
    candidates.clear();
    for r in runs {
        if r.within_val != TOP {
            continue;
        }
        let Some(outer) = outer_from_inside(r.inside) else {
            continue;
        };
        let (start, end) = (r.start as usize, r.end as usize);
        for (off, i) in scene.instances[start..end].iter().enumerate() {
            if i.kind() != Some(Kind::Effect) {
                continue;
            }
            let local_idx = (start + off) as u32;
            let (_, root_inst) = scene.root_instance(local_idx);
            let draw = scene.effect_backdrop_at(local_idx);
            let Some((scissor, copy_px)) =
                slot_scissor(root_inst, draw.as_ref(), scene.origin, [w, h], outer, None)
            else {
                continue;
            };
            let needs_backdrop = root_inst.params[0] != 0.0;
            let snapshot_rect = if needs_backdrop {
                if copy_px.is_some() { scissor } else { [0, 0, w, h] }
            } else {
                [0; 4]
            };
            for t in rect_tiles(scissor, cols, rows) {
                quiet[t] = true;
            }
            if needs_backdrop && snapshot_rect != scissor {
                for t in rect_tiles(snapshot_rect, cols, rows) {
                    quiet[t] = true;
                }
            }
            let coalesce = needs_backdrop && copy_px.is_some() && draw.is_some_and(|d| d.coalesce);
            candidates.push((
                EffectMember {
                    local_idx,
                    scissor,
                    needs_backdrop,
                    snapshot_rect,
                },
                coalesce,
            ));
        }
    }
    if candidates.is_empty() {
        if added_effect_layers {
            rune_core::sort::small_sort_unstable_by(barriers, barrier_at_lt);
        }
        return;
    }
    let coalesce_map = &mut barrier_scratch.coalesce_map;
    coalesce_map.clear();
    let inputs = &mut barrier_scratch.inputs;
    inputs.clear();
    for (idx, &(m, coalesce)) in candidates.iter().enumerate() {
        if !coalesce {
            continue;
        }
        coalesce_map.push(idx);
        let region_px = [
            m.scissor[0] as f32,
            m.scissor[1] as f32,
            (m.scissor[0] + m.scissor[2]) as f32,
            (m.scissor[1] + m.scissor[3]) as f32,
        ];
        inputs.push(EffectBackdropInput {
            at: m.local_idx,
            target: None,
            region_px,
            coalesce: true,
        });
    }
    let consumed = &mut barrier_scratch.consumed;
    consumed.clear();
    consumed.resize(candidates.len(), false);
    if inputs.len() >= 2 {
        #[cfg(any(feature = "layer-effects", test))]
        let groups = plan_effect_backdrop_batches(inputs.as_slice(), scene.instances, &[], |begin| {
            layer_step_at(layers, scope, begin)
        });
        #[cfg(not(any(feature = "layer-effects", test)))]
        let groups: Vec<Vec<usize>> = {
            // Match `rune_render::effect_backdrop`'s singleton fallback when `layer-effects` is off.
            let _ = scope;
            let mut order: Vec<usize> = (0..inputs.len()).collect();
            rune_core::sort::small_sort_unstable_by(&mut order, |&a, &b| {
                (inputs[a].at, a) < (inputs[b].at, b)
            });
            order.into_iter().map(|i| vec![i]).collect()
        };
        for group in groups {
            if group.is_empty() {
                continue;
            }
            let start = effect_members.len();
            let first_at = candidates[coalesce_map[group[0]]].0.local_idx;
            for &g_idx in &group {
                let cand_idx = coalesce_map[g_idx];
                consumed[cand_idx] = true;
                effect_members.push(candidates[cand_idx].0);
            }
            barriers.push(Barrier::Effect {
                at: first_at,
                members: start..effect_members.len(),
            });
        }
    }
    for (idx, &(m, _)) in candidates.iter().enumerate() {
        if consumed[idx] {
            continue;
        }
        let start = effect_members.len();
        effect_members.push(m);
        barriers.push(Barrier::Effect {
            at: m.local_idx,
            members: start..effect_members.len(),
        });
    }
    rune_core::sort::small_sort_unstable_by(barriers, barrier_at_lt);
}
/// Computes target-clipped pixel bounds for an instance carrying a non-zero `spatial_id`,
/// translating a stack copy by `SpatialNode::offset` and intersecting with up to 4 ancestor
/// spatial clip rectangles (matching `shader.wgsl`'s `base_vs` / `eval_spatial`).
#[inline]
pub(super) fn spatial_pixel_bounds(scene: &Scene<'_>, i: &Instance, w: i32, h: i32) -> [i32; 4] {
    let sid = i.spatial_id();
    let sn0 = scene.spatial_node(sid);
    if sn0.opacity <= 0.0 || sn0.opacity.is_nan() {
        return [0; 4];
    }
    let mut shifted = *i;
    shifted.translate(sn0.offset[0], sn0.offset[1]);
    let mut b = pixel_bounds(&shifted, w, h);
    if b[2] == 0
        && let Some(fb) = shifted.effect_fallback_rect()
    {
        b = fb.pixel_bounds(w, h);
    }
    if b[2] <= b[0] || b[3] <= b[1] {
        return [0; 4];
    }
    let mut cur = sid;
    for _ in 0..4 {
        let node = scene.spatial_node(cur);
        let c = node.clip;
        if !(c[2] > c[0] && c[3] > c[1]) {
            return [0; 4];
        }
        let cx0 = ((c[0] - 0.5).floor().max(0.0) as i32).clamp(0, w);
        let cy0 = ((c[1] - 0.5).floor().max(0.0) as i32).clamp(0, h);
        let cx1 = ((c[2] + 0.5).ceil().max(0.0) as i32).clamp(0, w);
        let cy1 = ((c[3] + 0.5).ceil().max(0.0) as i32).clamp(0, h);
        b = cut(b, [cx0, cy0, cx1, cy1]);
        if b[2] <= b[0] || b[3] <= b[1] {
            return [0; 4];
        }
        let parent = ((node.meta >> 8) & 0xFF) as u16;
        if parent == 0 {
            break;
        }
        cur = parent;
    }
    b
}

/// Conservative layer-contribution bounds for a non-scope instance with `spatial_id != 0`.
#[inline]
pub(super) fn spatial_layer_bounds(nodes: &[SpatialNode], i: &Instance) -> (f32, f32, f32, f32) {
    let sn = crate::spatial_node_at(nodes, i.spatial_id());
    if sn.opacity <= 0.0 || sn.opacity.is_nan() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let mut shifted = *i;
    shifted.translate(sn.offset[0], sn.offset[1]);
    let (x0, y0, x1, y1) = shifted.layer_bounds_non_scope();
    let c = sn.clip;
    if !(x1 > x0 && y1 > y0 && c[2] > c[0] && c[3] > c[1]) {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let (ox0, oy0, ox1, oy1) = (x0.max(c[0]), y0.max(c[1]), x1.min(c[2]), y1.min(c[3]));
    if ox1 > ox0 && oy1 > oy0 { (ox0, oy0, ox1, oy1) } else { (0.0, 0.0, 0.0, 0.0) }
}

/// Window-space spatial state resolved for a `Kind::Layer` marker in `plan_layers_inner`.
pub(super) struct ResolvedLayerSpatial {
    pub(super) sp_off: [f32; 2],
    pub(super) eff_clip: [f32; 4],
    pub(super) hole: [f32; 4],
    pub(super) hidden: bool,
}

#[inline]
pub(super) fn resolve_layer_spatial(
    nodes: &[SpatialNode],
    i: &Instance,
    is_cache_marker: bool,
) -> ResolvedLayerSpatial {
    let sid = i.spatial_id();
    if sid == 0 {
        return ResolvedLayerSpatial {
            sp_off: [0.0, 0.0],
            eff_clip: i.clip,
            hole: if is_cache_marker { [0.0; 4] } else { i.radii },
            hidden: false,
        };
    }
    let sn = crate::spatial_node_at(nodes, sid);
    let sp_off = sn.offset;
    let mut hidden = sn.opacity <= 0.0
        || sn.opacity.is_nan()
        || !sp_off[0].is_finite()
        || !sp_off[1].is_finite();
    let mut shifted = *i;
    if !hidden && (sp_off[0] != 0.0 || sp_off[1] != 0.0) {
        shifted.translate(sp_off[0], sp_off[1]);
    }
    let mut eff_clip = shifted.clip;
    if !hidden {
        let mut cur = sid;
        for _ in 0..4 {
            let node = crate::spatial_node_at(nodes, cur);
            if !(node.clip[2] > node.clip[0] && node.clip[3] > node.clip[1]) {
                hidden = true;
                break;
            }
            eff_clip = [
                eff_clip[0].max(node.clip[0]),
                eff_clip[1].max(node.clip[1]),
                eff_clip[2].min(node.clip[2]),
                eff_clip[3].min(node.clip[3]),
            ];
            let fp = ((node.meta >> 8) & 0xFF) as u16;
            if fp == 0 {
                break;
            }
            cur = fp;
        }
    }
    ResolvedLayerSpatial {
        sp_off,
        eff_clip,
        hole: if is_cache_marker { [0.0; 4] } else { shifted.radii },
        hidden,
    }
}
