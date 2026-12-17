//! Opt-in bounded sub-rectangle backdrop copies and disjoint-slot split coalescing for
//! `El::effect_backdrop(true)` slots (`EffectBackdropDraw`).
//!
//! Ordinary `El::effect_backdrop(true)` slots emit no entry in `Renderer`'s sparse side-table
//! and keep full-target unbatched copies by default. Slots that opt into
//! `El::effect_backdrop_bounded(true)` or `El::effect_backdrop_rect(...)` clamp BOTH the
//! backdrop copy (`ActivePass::split`) AND `EffectPhase::Draw` to the slot's clipped
//! device-pixel copy rect so shaders can never sample stale uncopied texels. Consecutive
//! bounded slots that also opt into `El::effect_backdrop_coalesce(true)` coalesce into one
//! `ActivePass::split` whenever their clipped rects are pairwise disjoint and intervening draws
//! do not write into any batch member's rect.

use crate::backdrop_blur::plan::{
    GapSummary, LayerStep, gap_touches_region, rects_overlap, summarize_gap,
};
use crate::{Instance, Kind, Renderer};

/// Maximum bounded `El::effect_backdrop_coalesce(true)` slots grouped into one shared
/// `ActivePass::split` (matching `backdrop_blur::plan::MAX_BATCH_MEMBERS`).
pub const MAX_EFFECT_BACKDROP_BATCH: usize = 32;

#[inline]
fn canonicalize_f32(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

/// Sparse per-slot configuration emitted beside `Runtime::instances` for opted-in bounded
/// `El::effect_backdrop(true)` slots.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EffectBackdropDraw {
    /// Index of the `Kind::Effect` record in the frame's `Instance` stream.
    pub at: u32,
    /// Optional explicit screen-space (window device-pixel) bounding rectangle `[x0, y0, x1, y1]`
    /// resolved from `El::effect_backdrop_rect` plus `effect_bleed`. When `None`, the slot's own
    /// `instance.rect` expanded by `instance.params[2]` (`effect_bleed`) is used.
    pub rect_px: Option<[f32; 4]>,
    /// Opts this bounded slot into disjoint-batch pass-split coalescing with adjacent opted-in
    /// bounded slots in the same render pass (`El::effect_backdrop_coalesce(true)`).
    pub coalesce: bool,
}

impl EffectBackdropDraw {
    /// Builds a bounded backdrop configuration for the slot at instance index `at`.
    #[inline]
    pub fn new(at: u32, rect_px: Option<[f32; 4]>, coalesce: bool) -> Self {
        let rect_px = rect_px.map(|r| {
            if r.iter().all(|v| v.is_finite()) && r[2] > r[0] && r[3] > r[1] {
                r.map(canonicalize_f32)
            } else {
                [0.0; 4]
            }
        });
        Self { at, rect_px, coalesce }
    }

    /// Bounded to the slot's own `rect + effect_bleed`, unbatched.
    #[inline]
    pub const fn bounded(at: u32) -> Self {
        Self { at, rect_px: None, coalesce: false }
    }

    /// Bounded to the slot's own `rect + effect_bleed`, opted into disjoint-batch coalescing.
    #[inline]
    pub const fn coalesced(at: u32) -> Self {
        Self { at, rect_px: None, coalesce: true }
    }

    /// Bounded to an explicit screen-space device-pixel rectangle `[x0, y0, x1, y1]`.
    #[inline]
    pub fn with_rect(at: u32, rect_px: [f32; 4], coalesce: bool) -> Self {
        Self::new(at, Some(rect_px), coalesce)
    }

    /// Translates any explicit `rect_px` by `(dx, dy)` window device pixels (used by isolated
    /// `ScaledPaint` / `SubtreeCapture` origin translation).
    #[inline]
    pub fn translate(&mut self, dx: f32, dy: f32) {
        if let Some(r) = &mut self.rect_px {
            r[0] = canonicalize_f32(r[0] + dx);
            r[1] = canonicalize_f32(r[1] + dy);
            r[2] = canonicalize_f32(r[2] + dx);
            r[3] = canonicalize_f32(r[3] + dy);
        }
    }
}

/// Planned coalescing batch assignment for one `Kind::Effect` slot (only emitted for slots
/// belonging to a multi-slot batch of 2 or more members).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlannedEffectBackdrop {
    pub at: u32,
    pub batch: u32,
}

/// Sparse per-frame side-table and batch plan owned by [`crate::layers::Layers`].
/// Zero allocations when no slot opts into bounded backdrop copies.
#[derive(Default)]
pub struct EffectBackdropState {
    pub pending: Vec<EffectBackdropDraw>,
    pub planned: Vec<PlannedEffectBackdrop>,
}

impl EffectBackdropState {
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        self.pending
            .capacity()
            .saturating_mul(std::mem::size_of::<EffectBackdropDraw>())
            .saturating_add(
                self.planned
                    .capacity()
                    .saturating_mul(std::mem::size_of::<PlannedEffectBackdrop>()),
            )
    }
}

/// Computes the unclipped non-empty window device-pixel bounds `[x0, y0, x1, y1]` for a bounded
/// `Kind::Effect` slot, or `None` when coordinates are non-finite or the rectangle is empty
/// (`x1 <= x0 || y1 <= y0`).
#[inline]
pub fn slot_unclipped_rect_px(instance: &Instance, draw: &EffectBackdropDraw) -> Option<[f32; 4]> {
    let raw = match draw.rect_px {
        Some(r) => r,
        None => {
            let bleed = if instance.params[2].is_finite() {
                instance.params[2].max(0.0)
            } else {
                0.0
            };
            let r = instance.rect;
            [r[0] - bleed, r[1] - bleed, r[0] + r[2].max(0.0) + bleed, r[1] + r[3].max(0.0) + bleed]
        }
    };
    (raw.iter().all(|v| v.is_finite()) && raw[2] > raw[0] && raw[3] > raw[1]).then_some(raw)
}

/// Resolves an effect slot's target-local draw scissor `[x, y, w, h]` and optional window
/// device-pixel backdrop copy rectangle `[x0, y0, x1, y1]`.
///
/// - For default unbounded slots (`draw == None` or non-backdrop slots), returns the clip scissor
///   intersected with `origin..origin + size`, `outer`, and `bound`, with `copy_px = None`
///   (full-target copy, unchanged).
/// - For bounded backdrop slots (`draw == Some(_)` and `instance.params[0] != 0.0`), intersects
///   the scissor with the slot's clipped device-pixel rect + bleed (or explicit `rect_px`) and
///   returns BOTH that clamped scissor AND the matching `Some(copy_px)` so the backdrop copy and
///   `EffectPhase::Draw` share the exact same pixel bounds.
pub fn slot_scissor(
    instance: &Instance,
    draw: Option<&EffectBackdropDraw>,
    origin: [f32; 2],
    size: [u32; 2],
    outer: Option<[u32; 4]>,
    bound: Option<[u32; 4]>,
) -> Option<([u32; 4], Option<[f32; 4]>)> {
    let c = instance.clip;
    if !c.iter().all(|v| v.is_finite()) || !origin.iter().all(|v| v.is_finite()) {
        return None;
    }
    let edge = |v: f32, o: f32, max: u32| ((v - o).clamp(0.0, max as f32) as u32).min(max);
    let (mut x0, mut y0) = (edge(c[0].floor(), origin[0], size[0]), edge(c[1].floor(), origin[1], size[1]));
    let (mut x1, mut y1) = (edge(c[2].ceil(), origin[0], size[0]), edge(c[3].ceil(), origin[1], size[1]));
    for [ox, oy, ow, oh] in [outer, bound].into_iter().flatten() {
        (x0, y0, x1, y1) = (
            x0.max(ox),
            y0.max(oy),
            x1.min(ox.saturating_add(ow)),
            y1.min(oy.saturating_add(oh)),
        );
    }
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    if instance.params[0] != 0.0
        && let Some(d) = draw
    {
        let unclipped = slot_unclipped_rect_px(instance, d)?;
        let bx0 = edge(unclipped[0].floor(), origin[0], size[0]);
        let by0 = edge(unclipped[1].floor(), origin[1], size[1]);
        let bx1 = edge(unclipped[2].ceil(), origin[0], size[0]);
        let by1 = edge(unclipped[3].ceil(), origin[1], size[1]);
        x0 = x0.max(bx0);
        y0 = y0.max(by0);
        x1 = x1.min(bx1);
        y1 = y1.min(by1);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let copy_px = [
            origin[0].floor() + x0 as f32,
            origin[1].floor() + y0 as f32,
            origin[0].ceil() + x1 as f32,
            origin[1].ceil() + y1 as f32,
        ];
        return Some(([x0, y0, x1 - x0, y1 - y0], Some(copy_px)));
    }
    Some(([x0, y0, x1 - x0, y1 - y0], None))
}

/// One bounded backdrop effect slot candidate fed into [`plan_effect_backdrop_batches`].
#[derive(Clone, Copy, Debug)]
pub struct EffectBackdropInput {
    pub at: u32,
    pub target: Option<usize>,
    /// Integer-snapped window device-pixel copy/draw rectangle `[x0, y0, x1, y1]`.
    pub region_px: [f32; 4],
    pub coalesce: bool,
}

fn gap_has_backdrop_blur(
    start: u32,
    end: u32,
    instances: &[Instance],
    layer_at: &impl Fn(u32) -> Option<LayerStep>,
) -> bool {
    let mut idx = start;
    while idx < end {
        let Some(inst) = instances.get(idx as usize) else {
            return true;
        };
        match inst.kind() {
            Some(Kind::BackdropBlur) => return true,
            Some(Kind::Layer) => match layer_at(idx) {
                Some(LayerStep::Skip { end: le } | LayerStep::Composite { end: le, .. })
                    if le >= idx =>
                {
                    idx = le.saturating_add(1);
                    continue;
                }
                Some(LayerStep::Inline) => {}
                _ => return true,
            },
            _ => {}
        }
        idx += 1;
    }
    false
}

fn summarize_effect_gap(
    prev_at: u32,
    next_at: u32,
    instances: &[Instance],
    surfaces: &[u32],
    layer_at: &impl Fn(u32) -> Option<LayerStep>,
) -> GapSummary {
    let start = prev_at.saturating_add(1);
    if start > next_at
        || surfaces.iter().any(|&before| before > prev_at && before <= next_at)
        || gap_has_backdrop_blur(start, next_at, instances, layer_at)
    {
        return GapSummary { start, end: next_at, barrier: true, bounds: None };
    }
    summarize_gap(start, next_at, instances, surfaces, layer_at)
}

/// Groups consecutive bounded `El::effect_backdrop_coalesce(true)` slots within each render pass
/// (`target`) into shared `ActivePass::split` batches whenever:
/// 1. Every member in the batch opts into `coalesce`.
/// 2. Batch members have pairwise-disjoint integer device-pixel copy rects (`!rects_overlap`).
/// 3. Intervening instances between members contain no barriers (`Kind::Effect`,
///    `Kind::BackdropBlur`, native surfaces, non-finite records) and write into no batch
///    member's copy rect (`summarize_gap` + `gap_touches_region`).
///
/// Returns groups of indices into `inputs`, sorted by each group's first member `at`.
pub fn plan_effect_backdrop_batches(
    inputs: &[EffectBackdropInput],
    instances: &[Instance],
    surfaces: &[u32],
    layer_at: impl Fn(u32) -> Option<LayerStep>,
) -> Vec<Vec<usize>> {
    if inputs.is_empty() {
        return Vec::new();
    }
    if inputs.len() == 1 {
        return vec![vec![0]];
    }
    let mut by_target: Vec<(Option<usize>, Vec<usize>)> = Vec::with_capacity(inputs.len().min(4));
    for (idx, inp) in inputs.iter().enumerate() {
        if let Some((_, list)) = by_target.iter_mut().find(|(t, _)| *t == inp.target) {
            list.push(idx);
        } else {
            by_target.push((inp.target, vec![idx]));
        }
    }
    let mut out: Vec<Vec<usize>> = Vec::with_capacity(inputs.len());
    let mut gaps: Vec<GapSummary> = Vec::new();
    for (_, list) in by_target {
        if list.len() == 1 {
            out.push(list);
            continue;
        }
        gaps.clear();
        gaps.extend(list.windows(2).map(|w| {
            summarize_effect_gap(inputs[w[0]].at, inputs[w[1]].at, instances, surfaces, &layer_at)
        }));
        let mut batch_start = 0usize;
        for pos in 1..list.len() {
            let cand = &inputs[list[pos]];
            let can_join = inputs[list[batch_start]].coalesce
                && cand.coalesce
                && (pos - batch_start) < MAX_EFFECT_BACKDROP_BATCH
                && (batch_start..pos).all(|m| !rects_overlap(inputs[list[m]].region_px, cand.region_px))
                && (batch_start..pos).all(|g| !gap_touches_region(gaps[g], cand.region_px, instances, &layer_at))
                && (batch_start..pos)
                    .all(|m| !gap_touches_region(gaps[pos - 1], inputs[list[m]].region_px, instances, &layer_at));
            if !can_join {
                out.push(list[batch_start..pos].to_vec());
                batch_start = pos;
            }
        }
        out.push(list[batch_start..].to_vec());
    }
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| inputs[a[0]].at < inputs[b[0]].at);
    out
}

impl Renderer {
    #[doc(hidden)]
    pub fn set_effect_backdrops(&mut self, draws: &[EffectBackdropDraw]) {
        if self.layers.effect_backdrops.pending.as_slice() == draws {
            return;
        }
        self.layers.effect_backdrops.pending.clear();
        self.layers.effect_backdrops.pending.extend_from_slice(draws);
        if !self.layers.effect_backdrops.pending.is_sorted_by_key(|d| d.at) {
            rune_core::sort::small_sort_unstable_by(
                &mut self.layers.effect_backdrops.pending,
                |a, b| a.at < b.at,
            );
        }
    }

    #[inline]
    pub(crate) fn effect_backdrop_at(&self, at: u32) -> Option<&EffectBackdropDraw> {
        let pending = &self.layers.effect_backdrops.pending;
        if pending.is_empty() {
            return None;
        }
        let idx = pending.binary_search_by_key(&at, |d| d.at).ok()?;
        pending.get(idx)
    }

    #[inline]
    pub(crate) fn effect_backdrop_batch_at(&self, at: u32) -> Option<u32> {
        let planned = &self.layers.effect_backdrops.planned;
        if planned.is_empty() {
            return None;
        }
        let idx = planned.binary_search_by_key(&at, |p| p.at).ok()?;
        Some(planned[idx].batch)
    }

    /// Pre-plans coalesced `ActivePass::split` batches for bounded `El::effect_backdrop_coalesce(true)`
    /// slots while `instances` are in hand during `prepare_inner_impl`. Zero work and zero
    /// allocations when no slot opts into coalescing.
    pub(crate) fn prepare_effect_backdrops(&mut self, instances: &[Instance], (vw, vh): (u32, u32)) {
        self.layers.effect_backdrops.planned.clear();
        if vw == 0
            || vh == 0
            || self.effects.is_empty()
            || !self.layers.effect_backdrops.pending.iter().any(|d| d.coalesce)
        {
            return;
        }
        let mut inputs: Vec<EffectBackdropInput> = Vec::new();
        for &(at, ref inst) in &self.effects {
            if inst.kind() != Some(Kind::Effect) || inst.params[0] == 0.0 {
                continue;
            }
            let Some(draw) = self.effect_backdrop_at(at) else { continue };
            if !draw.coalesce {
                continue;
            }
            let Some((target, inline_clip)) = self.effect_target(at) else { continue };
            let (origin, size) = self.target_frame(target);
            let outer = inline_clip.and_then(|ic| {
                if !ic.iter().all(|v| v.is_finite()) || !origin.iter().all(|v| v.is_finite()) {
                    return None;
                }
                let edge = |v: f32, o: f32, max: u32| ((v - o).clamp(0.0, max as f32) as u32).min(max);
                let x0 = edge(ic[0].floor(), origin[0], size[0]);
                let y0 = edge(ic[1].floor(), origin[1], size[1]);
                let x1 = edge(ic[2].ceil(), origin[0], size[0]);
                let y1 = edge(ic[3].ceil(), origin[1], size[1]);
                (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
            });
            if inline_clip.is_some() && outer.is_none() {
                continue;
            }
            let Some((_, Some(region_px))) = slot_scissor(inst, Some(draw), origin, size, outer, None) else {
                continue;
            };
            inputs.push(EffectBackdropInput { at, target, region_px, coalesce: true });
        }
        if inputs.len() < 2 {
            return;
        }
        #[cfg(feature = "media")]
        let surface_positions: Vec<u32> = self
            .surfaces
            .as_ref()
            .map(|s| (0..s.len()).map(|i| s.before_instance(i)).collect())
            .unwrap_or_default();
        #[cfg(not(feature = "media"))]
        let surface_positions: [u32; 0] = [];
        let layers = &self.layers;
        let groups = plan_effect_backdrop_batches(&inputs, instances, &surface_positions, |begin| {
            layers.layer_step_at(begin)
        });
        let mut batch_id = 0u32;
        for group in groups {
            if group.len() < 2 {
                continue;
            }
            for &idx in &group {
                self.layers
                    .effect_backdrops
                    .planned
                    .push(PlannedEffectBackdrop { at: inputs[idx].at, batch: batch_id });
            }
            batch_id = batch_id.saturating_add(1);
        }
        if !self.layers.effect_backdrops.planned.is_sorted_by_key(|p| p.at) {
            rune_core::sort::small_sort_unstable_by(
                &mut self.layers.effect_backdrops.planned,
                |a, b| a.at < b.at,
            );
        }
    }
}

#[cfg(test)]
#[path = "effect_backdrop_tests.rs"]
mod tests;