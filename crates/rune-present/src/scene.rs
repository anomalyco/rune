//! Committed retained 2D scene holding versioned generations, analytic tracks, painter order,
//! copy-on-write shared [`TargetRegistry`], and incremental old+new ink damage computation.

use std::sync::Arc;

use rune_motion::Vec2;
use rune_core::fx::FxHashMap;

use super::frame::PresentedFrame;
use super::geom::{ClampedEdges, PresentRect};
use super::layer::{PrevLayerVisual, RetainedLayer, SceneGauge};
use super::motion::ScrollTrack;
use super::patch::{
    FallbackRejection, PatchOp, ScenePatch, SceneSnapshot, ScrollReport, StructuralOp,
};
use super::registry::{FenceTracker, TargetRegistry, dedup_fences};
use super::types::{
    DeviceGeneration, ResourceFence, RetainedLayerDesc, RetainedLayerId, SceneGeneration,
    SnapPolicy, SurfaceGeneration, sanitize_scale,
};

mod property;
mod sample;

#[inline]
fn bump_nonzero(counter: &mut u64) -> u64 {
    let v = *counter;
    *counter = v.wrapping_add(1).max(1);
    v
}

/// Summary returned by [`CommittedScene::install_snapshot`] and [`CommittedScene::apply_patch`].
#[derive(Clone, Debug, Default)]
pub(crate) struct PatchSceneResult {
    pub(crate) fallbacks: Vec<FallbackRejection>,
    pub(crate) scroll_reports: Vec<ScrollReport>,
    pub(crate) scroll_clamps: u64,
    pub(crate) coalesced_updates: u64,
}

impl PatchSceneResult {
    fn push_scroll(&mut self, report: Option<ScrollReport>, clamped: bool) {
        self.scroll_clamps = self.scroll_clamps.saturating_add(u64::from(clamped));
        self.scroll_reports.extend(report);
    }

    fn record_scroll(
        &mut self,
        scroll: &mut ScrollTrack,
        id: RetainedLayerId,
        moved: bool,
        edges: ClampedEdges,
        vel: Vec2,
    ) {
        let clamped = edges.is_any();
        self.push_scroll(
            (moved || clamped).then(|| scroll.make_report(id, vel)),
            clamped,
        );
    }
}

/// Summary returned by [`CommittedScene::sample_frame`].
#[derive(Clone, Debug)]
pub(crate) struct SampleOutcome {
    pub(crate) frame: PresentedFrame,
    pub(crate) scroll_reports: Vec<ScrollReport>,
    pub(crate) scroll_clamps: u64,
}

/// Presenter-owned retained 2D scene holding committed generations, analytic tracks,
/// painter order, live target generations, and previous-frame ink rects for exact damage.
#[derive(Debug)]
pub struct CommittedScene {
    scene_gen: SceneGeneration,
    surface_gen: SurfaceGeneration,
    device_gen: DeviceGeneration,
    viewport: PresentRect,
    dpi_scale: f32,
    snap_policy: SnapPolicy,
    prefetch_refill_s: f32,
    next_scroll_epoch: u64,
    next_content_rev: u64,
    layers: Vec<RetainedLayer>,
    index_by_id: FxHashMap<RetainedLayerId, usize>,
    /// Previous visuals of layers removed since the last `sample_frame`, drained to emit
    /// `DamageReason::LayerRemoved` (or restored onto a same-patch re-inserted layer).
    removed_visuals: Vec<(RetainedLayerId, PrevLayerVisual)>,
    full_damage_pending: bool,
    targets: Arc<TargetRegistry>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    targets_gen: u64,
    gauge: SceneGauge,
}

impl CommittedScene {
    pub fn new(
        viewport: PresentRect,
        dpi_scale: f32,
        snap_policy: SnapPolicy,
        prefetch_refill_s: f32,
    ) -> Self {
        let r = prefetch_refill_s;
        Self {
            scene_gen: SceneGeneration(0),
            surface_gen: SurfaceGeneration(0),
            device_gen: DeviceGeneration(0),
            viewport,
            dpi_scale: sanitize_scale(dpi_scale),
            snap_policy,
            prefetch_refill_s: if r.is_finite() { r.max(0.0) } else { 0.0 },
            next_scroll_epoch: 1,
            next_content_rev: 1,
            layers: Vec::new(),
            index_by_id: FxHashMap::default(),
            removed_visuals: Vec::new(),
            full_damage_pending: true,
            targets: Arc::new(TargetRegistry::default()),
            targets_gen: 0,
            gauge: SceneGauge::default(),
        }
    }

    #[inline]
    pub fn scene_gen(&self) -> SceneGeneration {
        self.scene_gen
    }
    #[inline]
    pub fn surface_gen(&self) -> SurfaceGeneration {
        self.surface_gen
    }
    #[inline]
    pub fn device_gen(&self) -> DeviceGeneration {
        self.device_gen
    }
    #[inline]
    pub fn viewport(&self) -> PresentRect {
        self.viewport
    }
    #[inline]
    pub fn dpi_scale(&self) -> f32 {
        self.dpi_scale
    }
    #[inline]
    pub fn layer_count(&self) -> usize {
        self.layers.len()
    }
    #[inline]
    pub fn targets(&self) -> &TargetRegistry {
        &self.targets
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn targets_arc(&self) -> &Arc<TargetRegistry> {
        &self.targets
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn targets_gen(&self) -> u64 {
        self.targets_gen
    }
    #[inline]
    fn alloc_content_rev(&mut self) -> u64 {
        bump_nonzero(&mut self.next_content_rev)
    }

    /// Returns `true` when any committed layer has active spring motion or unclamped scroll decay.
    pub fn has_active_motion(&self, now_s: f64) -> bool {
        self.layers.iter().any(|l| l.is_moving(now_s))
    }

    /// Replaces the entire scene from an authoritative [`SceneSnapshot`] in O(n).
    ///
    /// - Pins incoming resource lifetime fences **before** unpinning old layers so live shared
    ///   fences never drop to zero during surface or device recovery.
    /// - Carries over active spring, opacity, and scroll tracks for matching `(id, generation)`
    ///   layers so snapshot recovery does not freeze mid-flight motion or break scroll tracking.
    /// - Rejects layers carrying excluded Phase 1 traits back to the standard paint path.
    pub fn install_snapshot(
        &mut self,
        snapshot: SceneSnapshot,
        now_s: f64,
        fences: &mut FenceTracker,
        released: &mut Vec<ResourceFence>,
    ) -> Vec<FallbackRejection> {
        self.install_snapshot_with_reports(snapshot, now_s, fences, released)
            .fallbacks
    }

    pub(crate) fn install_snapshot_with_reports(
        &mut self,
        snapshot: SceneSnapshot,
        now_s: f64,
        fences: &mut FenceTracker,
        released: &mut Vec<ResourceFence>,
    ) -> PatchSceneResult {
        let mut out = PatchSceneResult::default();
        let old_layers = core::mem::take(&mut self.layers);
        let old_index = core::mem::take(&mut self.index_by_id);

        // Deduplicate incoming layer IDs in O(n), letting the last occurrence win while
        // discarding earlier occurrences of an ID whose later entry fails eligibility.
        let mut accepted = Vec::with_capacity(snapshot.layers.len());
        let mut seen =
            FxHashMap::with_capacity_and_hasher(snapshot.layers.len(), Default::default());
        for desc in snapshot.layers {
            if let Some(prev_slot) = seen.remove(&desc.id) {
                accepted[prev_slot] = None;
            }
            if let Some(reason) = desc.traits.first_unsupported() {
                out.fallbacks.push(FallbackRejection {
                    layer: desc.id,
                    reason,
                });
                continue;
            }
            seen.insert(desc.id, accepted.len());
            accepted.push(Some(desc));
        }

        let mut next_layers = Vec::with_capacity(seen.len());
        let mut next_index = FxHashMap::with_capacity_and_hasher(seen.len(), Default::default());
        let mut target_cap = 0usize;
        let mut stationary_cap = 0usize;
        for desc in accepted.iter().flatten() {
            target_cap = target_cap.saturating_add(desc.hit_regions.len());
            stationary_cap = stationary_cap
                .saturating_add(desc.hit_regions.iter().filter(|r| r.stationary).count());
        }
        let mut next_epoch = self.next_scroll_epoch;
        let mut alloc_epoch = || bump_nonzero(&mut next_epoch);
        // `self.targets` is never read while building the incoming snapshot; reuse it in place
        // when uniquely owned, and replace with a fresh registry instead of cloning stale maps
        // when a reader still holds the previous `Arc`.
        if Arc::get_mut(&mut self.targets).is_none() {
            self.targets = Arc::new(TargetRegistry::default());
        }
        let next_targets = Arc::make_mut(&mut self.targets);
        next_targets.clear_with_capacity(seen.len(), target_cap, stationary_cap);

        for desc in accepted.into_iter().flatten() {
            let old = old_index.get(&desc.id).and_then(|&idx| old_layers.get(idx));
            let content_rev = bump_nonzero(&mut self.next_content_rev);
            let (layer, report, clamped) = RetainedLayer::from_snapshot_carrying_over(
                desc,
                old,
                now_s,
                content_rev,
                &mut alloc_epoch,
            );
            out.push_scroll(report, clamped);
            // Pin incoming fences BEFORE unpinning old layers.
            fences.pin_many(&layer.resource_fences);
            next_targets.register_layer(layer.id, layer.generation, &layer.hit_regions);
            next_index.insert(layer.id, next_layers.len());
            next_layers.push(layer);
        }
        self.next_scroll_epoch = next_epoch;
        for old in old_layers {
            fences.unpin_many(&old.resource_fences, released);
        }

        (self.layers, self.index_by_id) = (next_layers, next_index);
        self.targets_gen = self.targets_gen.wrapping_add(1);
        self.removed_visuals.clear();
        (self.scene_gen, self.surface_gen, self.device_gen) = (
            snapshot.scene_gen,
            snapshot.surface_gen,
            snapshot.device_gen,
        );
        (self.viewport, self.dpi_scale, self.full_damage_pending) =
            (snapshot.viewport, sanitize_scale(snapshot.dpi_scale), true);
        self.update_gauge();
        out
    }

    /// Applies one validated incremental [`ScenePatch`] in strict authored order.
    pub(crate) fn apply_patch(
        &mut self,
        mut patch: ScenePatch,
        now_s: f64,
        fences: &mut FenceTracker,
        released: &mut Vec<ResourceFence>,
    ) -> PatchSceneResult {
        let mut out = PatchSceneResult::default();
        let newly_coalesced = patch.coalesce_in_place();
        out.coalesced_updates = patch.coalesced_count.max(newly_coalesced);
        self.scene_gen = patch.scene_gen;
        for op in patch.ops {
            match op {
                PatchOp::Structural(s) => self.apply_structural(s, fences, released, &mut out),
                PatchOp::Property(p) => self.apply_property(p, now_s, &mut out),
            }
        }
        self.update_gauge();
        out
    }

    fn apply_structural(
        &mut self,
        op: StructuralOp,
        fences: &mut FenceTracker,
        released: &mut Vec<ResourceFence>,
        out: &mut PatchSceneResult,
    ) {
        match op {
            StructuralOp::Insert { layer, index } => {
                if let Some(reason) = layer.traits.first_unsupported() {
                    // Remove any stale retained layer sharing this ID so it cannot
                    // double-draw beside the standard fallback path.
                    self.remove_layer_inner(layer.id, fences, released);
                    out.fallbacks.push(FallbackRejection {
                        layer: layer.id,
                        reason,
                    });
                    return;
                }
                self.insert_layer_inner(*layer, index, fences, released);
            }
            StructuralOp::Remove { id } => self.remove_layer_inner(id, fences, released),
            StructuralOp::Reorder { id, new_index } => {
                if let Some(&old_idx) = self.index_by_id.get(&id) {
                    let clamped = new_index.min(self.layers.len().saturating_sub(1));
                    if old_idx != clamped {
                        let layer = self.layers.remove(old_idx);
                        self.layers.insert(clamped, layer);
                        self.reindex_range(old_idx.min(clamped), old_idx.max(clamped) + 1);
                    }
                }
            }
            StructuralOp::ReplaceHitRegions {
                id,
                generation,
                hit_regions,
            } => {
                if let Some(&idx) = self.index_by_id.get(&id) {
                    let targets = Arc::make_mut(&mut self.targets);
                    let layer = &mut self.layers[idx];
                    targets.unregister_layer(layer.id, layer.generation, &layer.hit_regions);
                    (layer.generation, layer.hit_regions) = (generation, hit_regions);
                    targets.register_layer(layer.id, layer.generation, &layer.hit_regions);
                    self.targets_gen = self.targets_gen.wrapping_add(1);
                }
            }
            StructuralOp::UpdateResourceFences {
                id,
                fences: next_fences,
            } => {
                if let Some(&idx) = self.index_by_id.get(&id) {
                    let deduped = dedup_fences(next_fences);
                    fences.pin_many(&deduped);
                    let rev = self.alloc_content_rev();
                    let old = core::mem::replace(&mut self.layers[idx].resource_fences, deduped);
                    self.layers[idx].content_rev = rev;
                    fences.unpin_many(&old, released);
                }
            }
            StructuralOp::MarkContentDirty { id, content_id } => {
                if let Some(&idx) = self.index_by_id.get(&id) {
                    let rev = self.alloc_content_rev();
                    self.layers[idx].content_rev = rev;
                    self.layers[idx].content_id = content_id.or(self.layers[idx].content_id);
                }
            }
            StructuralOp::UpdateBounds {
                id,
                local_bounds,
                clip_rect,
            } => {
                if let Some(&idx) = self.index_by_id.get(&id) {
                    let (rep, clamped) = self.layers[idx].update_bounds(local_bounds, clip_rect);
                    out.push_scroll(rep, clamped);
                }
            }
            StructuralOp::SetViewport {
                viewport,
                dpi_scale,
            } => {
                let next_scale = sanitize_scale(dpi_scale);
                if self.viewport != viewport || (self.dpi_scale - next_scale).abs() > 1e-6 {
                    (self.viewport, self.dpi_scale, self.full_damage_pending) =
                        (viewport, next_scale, true);
                }
            }
        }
    }

    fn insert_layer_inner(
        &mut self,
        desc: RetainedLayerDesc,
        index: Option<usize>,
        fences: &mut FenceTracker,
        released: &mut Vec<ResourceFence>,
    ) {
        let rev = self.alloc_content_rev();
        let mut next_epoch = self.next_scroll_epoch;
        let mut layer = RetainedLayer::from_desc(desc, rev, &mut || bump_nonzero(&mut next_epoch));
        self.next_scroll_epoch = next_epoch;

        // Pin incoming fences BEFORE removing any replaced layer sharing the same ID.
        fences.pin_many(&layer.resource_fences);
        if self.index_by_id.contains_key(&layer.id) {
            self.remove_layer_inner(layer.id, fences, released);
        }
        if let Some(pos) = self
            .removed_visuals
            .iter()
            .position(|(rid, _)| *rid == layer.id)
        {
            let (_, prev) = self.removed_visuals.swap_remove(pos);
            layer.prev_visual = Some(prev);
        }
        Arc::make_mut(&mut self.targets).register_layer(
            layer.id,
            layer.generation,
            &layer.hit_regions,
        );
        self.targets_gen = self.targets_gen.wrapping_add(1);
        let id = layer.id;
        let at = index.map_or(self.layers.len(), |i| i.min(self.layers.len()));
        self.layers.insert(at, layer);
        if at + 1 == self.layers.len() {
            self.index_by_id.insert(id, at);
        } else {
            self.reindex_range(at, self.layers.len());
        }
    }

    fn remove_layer_inner(
        &mut self,
        id: RetainedLayerId,
        fences: &mut FenceTracker,
        released: &mut Vec<ResourceFence>,
    ) {
        if let Some(idx) = self.index_by_id.remove(&id) {
            let removed = self.layers.remove(idx);
            if let Some(prev) = removed.prev_visual
                && !self.full_damage_pending
                && !self.removed_visuals.iter().any(|(rid, _)| *rid == removed.id)
            {
                self.removed_visuals.push((removed.id, prev));
            }
            Arc::make_mut(&mut self.targets).unregister_layer(
                removed.id,
                removed.generation,
                &removed.hit_regions,
            );
            self.targets_gen = self.targets_gen.wrapping_add(1);
            fences.unpin_many(&removed.resource_fences, released);
            self.reindex_range(idx, self.layers.len());
        }
    }

    fn reindex_range(&mut self, start: usize, end: usize) {
        for (offset, layer) in self.layers[start..end].iter().enumerate() {
            self.index_by_id.insert(layer.id, start + offset);
        }
    }

    /// Exports the current scene state as a full authoritative [`SceneSnapshot`].
    pub fn snapshot_at(&self, next_seq: u64, now_s: f64) -> SceneSnapshot {
        SceneSnapshot {
            scene_gen: self.scene_gen,
            surface_gen: self.surface_gen,
            device_gen: self.device_gen,
            next_seq,
            viewport: self.viewport,
            dpi_scale: self.dpi_scale,
            layers: self.layers.iter().map(|l| l.to_desc_at(now_s)).collect(),
        }
    }

    /// Clears all layers and unpins their resource lifetime fences.
    pub fn clear(&mut self, fences: &mut FenceTracker, released: &mut Vec<ResourceFence>) {
        for layer in self.layers.drain(..) {
            fences.unpin_many(&layer.resource_fences, released);
        }
        self.index_by_id.clear();
        if self.index_by_id.capacity() > 64 {
            self.index_by_id.shrink_to(16);
        }
        if let Some(targets) = Arc::get_mut(&mut self.targets) {
            targets.clear();
        } else {
            self.targets = Arc::new(TargetRegistry::default());
        }
        self.targets_gen = self.targets_gen.wrapping_add(1);
        self.full_damage_pending = true;
        if self.layers.capacity() > 64 {
            self.layers.shrink_to(16);
        }
        self.removed_visuals.clear();
        if self.removed_visuals.capacity() > 64 {
            self.removed_visuals.shrink_to(16);
        }
        self.update_gauge();
    }

    pub(crate) fn set_surface_gen(&mut self, surface_gen: SurfaceGeneration) {
        (self.surface_gen, self.full_damage_pending) = (surface_gen, true);
    }
    pub(crate) fn set_device_gen(&mut self, device_gen: DeviceGeneration) {
        (self.device_gen, self.full_damage_pending) = (device_gen, true);
    }

    /// Approximate Rust heap bytes owned by this committed scene.
    pub fn approx_heap_bytes(&self) -> usize {
        super::layer::scene_heap_bytes(
            &self.layers,
            self.index_by_id.capacity(),
            self.removed_visuals.capacity(),
            self.targets.approx_heap_bytes(),
        )
    }

    fn update_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let bytes = self.approx_heap_bytes();
            self.gauge.set(bytes);
        }
    }
}
