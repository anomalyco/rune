//! Committed retained 2D scene holding versioned generations, analytic tracks, painter order,
//! copy-on-write shared [`TargetRegistry`], and incremental old+new ink damage computation.

use std::sync::Arc;

use rune_motion::Vec2;
use rustc_hash::FxHashMap;

use super::frame::{
    DamageReason, DamageRect, FrameStatus, FrameTiming, LayerSample, PresentedFrame, TimestampKind,
};
use super::geom::{ClampedEdges, PrefetchHint, PresentRect};
use super::layer::{PrevLayerVisual, RetainedLayer, SceneGauge, push_layer_damage};
use super::patch::{
    FallbackRejection, PatchOp, PropertyUpdate, ScenePatch, SceneSnapshot, ScrollReport,
    StructuralOp,
};
use super::registry::{FenceTracker, TargetRegistry, dedup_fences};
use super::types::{
    CompositingMode, DeviceGeneration, FrameId, ResourceFence, RetainedLayerDesc, RetainedLayerId,
    SceneGeneration, SnapPolicy, SurfaceGeneration, sanitize_scale,
};

/// Summary returned by [`CommittedScene::install_snapshot`] and [`CommittedScene::apply_patch`].
#[derive(Clone, Debug, Default)]
pub(crate) struct PatchSceneResult {
    pub(crate) fallbacks: Vec<FallbackRejection>,
    pub(crate) scroll_reports: Vec<ScrollReport>,
    pub(crate) scroll_clamps: u64,
    pub(crate) coalesced_updates: u64,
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
    prev_visuals: FxHashMap<RetainedLayerId, PrevLayerVisual>,
    scratch_visuals: FxHashMap<RetainedLayerId, PrevLayerVisual>,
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
        Self {
            scene_gen: SceneGeneration(0),
            surface_gen: SurfaceGeneration(0),
            device_gen: DeviceGeneration(0),
            viewport,
            dpi_scale: sanitize_scale(dpi_scale),
            snap_policy,
            prefetch_refill_s: if prefetch_refill_s.is_finite() {
                prefetch_refill_s.max(0.0)
            } else {
                0.0
            },
            next_scroll_epoch: 1,
            next_content_rev: 1,
            layers: Vec::new(),
            index_by_id: FxHashMap::default(),
            prev_visuals: FxHashMap::default(),
            scratch_visuals: FxHashMap::default(),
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
        let rev = self.next_content_rev;
        self.next_content_rev = self.next_content_rev.wrapping_add(1).max(1);
        rev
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
        let mut accepted: Vec<Option<RetainedLayerDesc>> =
            Vec::with_capacity(snapshot.layers.len());
        let mut seen: FxHashMap<RetainedLayerId, usize> =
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
            let slot = accepted.len();
            seen.insert(desc.id, slot);
            accepted.push(Some(desc));
        }

        let mut next_layers = Vec::with_capacity(seen.len());
        let mut next_index = FxHashMap::default();
        next_index.reserve(seen.len());
        let mut next_targets = TargetRegistry::default();
        let mut next_epoch = self.next_scroll_epoch;
        let mut alloc_epoch = || {
            let e = next_epoch;
            next_epoch = next_epoch.wrapping_add(1).max(1);
            e
        };

        for desc in accepted.into_iter().flatten() {
            let old = old_index.get(&desc.id).and_then(|&idx| old_layers.get(idx));
            let content_rev = self.alloc_content_rev();
            let (layer, report, clamped) = RetainedLayer::from_snapshot_carrying_over(
                desc,
                old,
                now_s,
                content_rev,
                &mut alloc_epoch,
            );
            if clamped {
                out.scroll_clamps = out.scroll_clamps.saturating_add(1);
            }
            if let Some(r) = report {
                out.scroll_reports.push(r);
            }
            // Pin incoming fences BEFORE unpinning old layers.
            fences.pin_many(&layer.resource_fences);
            next_targets.register_layer(layer.id, layer.generation, &layer.hit_regions);
            let idx = next_layers.len();
            next_index.insert(layer.id, idx);
            next_layers.push(layer);
        }
        self.next_scroll_epoch = next_epoch;

        for old in old_layers {
            fences.unpin_many(&old.resource_fences, released);
        }

        self.layers = next_layers;
        self.index_by_id = next_index;
        self.targets = Arc::new(next_targets);
        self.targets_gen = self.targets_gen.wrapping_add(1);
        self.prev_visuals.clear();
        self.scratch_visuals.clear();

        self.scene_gen = snapshot.scene_gen;
        self.surface_gen = snapshot.surface_gen;
        self.device_gen = snapshot.device_gen;
        self.viewport = snapshot.viewport;
        self.dpi_scale = sanitize_scale(snapshot.dpi_scale);
        self.full_damage_pending = true;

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
                PatchOp::Structural(structural) => match structural {
                    StructuralOp::Insert { layer, index } => {
                        if let Some(reason) = layer.traits.first_unsupported() {
                            // Remove any stale retained layer sharing this ID so it cannot
                            // double-draw beside the standard fallback path.
                            self.remove_layer_inner(layer.id, fences, released);
                            out.fallbacks.push(FallbackRejection {
                                layer: layer.id,
                                reason,
                            });
                            continue;
                        }
                        self.insert_layer_inner(*layer, index, fences, released);
                    }
                    StructuralOp::Remove { id } => {
                        self.remove_layer_inner(id, fences, released);
                    }
                    StructuralOp::Reorder { id, new_index } => {
                        if let Some(&old_idx) = self.index_by_id.get(&id) {
                            let clamped = new_index.min(self.layers.len().saturating_sub(1));
                            if old_idx != clamped {
                                let layer = self.layers.remove(old_idx);
                                self.layers.insert(clamped, layer);
                                self.rebuild_indices();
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
                            targets.unregister_layer(
                                layer.id,
                                layer.generation,
                                &layer.hit_regions,
                            );
                            layer.generation = generation;
                            layer.hit_regions = hit_regions;
                            targets.register_layer(layer.id, layer.generation, &layer.hit_regions);
                            self.targets_gen = self.targets_gen.wrapping_add(1);
                        }
                    }
                    StructuralOp::UpdateResourceFences {
                        id,
                        fences: next_fences,
                    } => {
                        if let Some(&idx) = self.index_by_id.get(&id) {
                            let deduped = dedup_fences(&next_fences);
                            fences.pin_many(&deduped);
                            let rev = self.alloc_content_rev();
                            let old =
                                core::mem::replace(&mut self.layers[idx].resource_fences, deduped);
                            self.layers[idx].content_rev = rev;
                            fences.unpin_many(&old, released);
                        }
                    }
                    StructuralOp::MarkContentDirty { id, content_id } => {
                        if let Some(&idx) = self.index_by_id.get(&id) {
                            let rev = self.alloc_content_rev();
                            self.layers[idx].content_rev = rev;
                            if let Some(cid) = content_id {
                                self.layers[idx].content_id = Some(cid);
                            }
                        }
                    }
                    StructuralOp::UpdateBounds {
                        id,
                        local_bounds,
                        clip_rect,
                    } => {
                        if let Some(&idx) = self.index_by_id.get(&id) {
                            let (rep, clamped) =
                                self.layers[idx].update_bounds(local_bounds, clip_rect);
                            out.scroll_clamps =
                                out.scroll_clamps.saturating_add(u64::from(clamped));
                            if let Some(r) = rep {
                                out.scroll_reports.push(r);
                            }
                        }
                    }
                    StructuralOp::SetViewport {
                        viewport,
                        dpi_scale,
                    } => {
                        let next_scale = sanitize_scale(dpi_scale);
                        if self.viewport != viewport || (self.dpi_scale - next_scale).abs() > 1e-6 {
                            self.viewport = viewport;
                            self.dpi_scale = next_scale;
                            self.full_damage_pending = true;
                        }
                    }
                },
                PatchOp::Property(prop) => self.apply_property(prop, now_s, &mut out),
            }
        }
        self.update_gauge();
        out
    }

    fn apply_property(&mut self, prop: PropertyUpdate, now_s: f64, out: &mut PatchSceneResult) {
        let Some(&idx) = self.index_by_id.get(&prop.layer_id()) else {
            return;
        };
        let next_epoch_ref = &mut self.next_scroll_epoch;
        let layer = &mut self.layers[idx];
        let viewport = layer.local_bounds.size();
        match prop {
            PropertyUpdate::SetTranslation { target, spring, .. } => {
                layer.translation.retarget(now_s, target, spring);
            }
            PropertyUpdate::SetOpacity {
                target,
                spring,
                force_isolated,
                ..
            } => {
                if let Some(iso) = force_isolated {
                    layer.force_isolated = iso;
                }
                layer.opacity.retarget(now_s, target, spring);
            }
            PropertyUpdate::SetClip { clip_rect, .. } => {
                layer.clip_rect = clip_rect;
            }
            PropertyUpdate::SetPopulatedRange { populated, .. } => {
                if let Some(scroll) = &mut layer.scroll {
                    let (moved, edges) = scroll.set_populated(populated, viewport);
                    out.scroll_clamps = out.scroll_clamps.saturating_add(u64::from(edges.is_any()));
                    if moved || edges.is_any() {
                        out.scroll_reports
                            .push(scroll.make_report(layer.id, Vec2::ZERO));
                    }
                }
            }
            PropertyUpdate::SetPinnedForComposition { pinned, .. } => {
                if pinned && !layer.pinned_for_composition {
                    let (t, _, _) = layer.translation.sample(now_s);
                    layer.pinned_translation = t;
                    layer.pinned_scroll = layer
                        .scroll
                        .as_ref()
                        .map_or(Vec2::ZERO, |s| s.peek_offset(now_s, viewport));
                }
                layer.pinned_for_composition = pinned;
            }
            PropertyUpdate::ScrollDelta { delta, .. } => {
                if layer.pinned_for_composition {
                    return;
                }
                if let Some(scroll) = &mut layer.scroll {
                    let (moved, edges) = scroll.apply_delta(delta, now_s, viewport);
                    out.scroll_clamps = out.scroll_clamps.saturating_add(u64::from(edges.is_any()));
                    if moved || edges.is_any() {
                        out.scroll_reports
                            .push(scroll.make_report(layer.id, Vec2::ZERO));
                    }
                }
            }
            PropertyUpdate::ScrollImpulse {
                velocity, decay, ..
            } => {
                if !layer.pinned_for_composition
                    && let Some(scroll) = &mut layer.scroll
                {
                    let (moved, edges, vel) =
                        scroll.start_momentum(velocity, decay, now_s, viewport);
                    out.scroll_clamps = out.scroll_clamps.saturating_add(u64::from(edges.is_any()));
                    if moved || edges.is_any() {
                        out.scroll_reports.push(scroll.make_report(layer.id, vel));
                    }
                }
            }
            PropertyUpdate::StopScrollMomentum { .. } => {
                if let Some(scroll) = &mut layer.scroll {
                    let sample = scroll.stop_momentum(now_s, viewport);
                    out.scroll_clamps = out
                        .scroll_clamps
                        .saturating_add(u64::from(sample.clamped_edges.is_any()));
                    if sample.moved || sample.clamped_edges.is_any() {
                        out.scroll_reports
                            .push(scroll.make_report(layer.id, Vec2::ZERO));
                    }
                }
            }
            PropertyUpdate::ScrollCommit { correction, .. } => {
                if layer.pinned_for_composition {
                    return;
                }
                if let Some(scroll) = &mut layer.scroll {
                    let res = scroll.apply_commit_correction(correction, now_s, viewport, || {
                        let e = *next_epoch_ref;
                        *next_epoch_ref = next_epoch_ref.wrapping_add(1).max(1);
                        e
                    });
                    if res.accepted {
                        out.scroll_clamps = out
                            .scroll_clamps
                            .saturating_add(u64::from(res.clamped_edges.is_any()));
                        if res.emit_report {
                            out.scroll_reports
                                .push(scroll.make_report(layer.id, res.velocity));
                        }
                    }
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
        let layer = RetainedLayer::from_desc(desc, rev, &mut || {
            let e = next_epoch;
            next_epoch = next_epoch.wrapping_add(1).max(1);
            e
        });
        self.next_scroll_epoch = next_epoch;

        // Pin incoming fences BEFORE removing any replaced layer sharing the same ID.
        fences.pin_many(&layer.resource_fences);
        if self.index_by_id.contains_key(&layer.id) {
            self.remove_layer_inner(layer.id, fences, released);
        }
        Arc::make_mut(&mut self.targets).register_layer(
            layer.id,
            layer.generation,
            &layer.hit_regions,
        );
        self.targets_gen = self.targets_gen.wrapping_add(1);
        let at = index.map_or(self.layers.len(), |i| i.min(self.layers.len()));
        self.layers.insert(at, layer);
        self.rebuild_indices();
    }

    fn remove_layer_inner(
        &mut self,
        id: RetainedLayerId,
        fences: &mut FenceTracker,
        released: &mut Vec<ResourceFence>,
    ) {
        if let Some(&idx) = self.index_by_id.get(&id) {
            let removed = self.layers.remove(idx);
            Arc::make_mut(&mut self.targets).unregister_layer(
                removed.id,
                removed.generation,
                &removed.hit_regions,
            );
            self.targets_gen = self.targets_gen.wrapping_add(1);
            fences.unpin_many(&removed.resource_fences, released);
            self.rebuild_indices();
        }
    }

    fn rebuild_indices(&mut self) {
        self.index_by_id.clear();
        for (idx, layer) in self.layers.iter().enumerate() {
            self.index_by_id.insert(layer.id, idx);
        }
    }

    /// Evaluates every retained layer at `sample_time_s`, computes old+new dirty rects, builds
    /// the front-to-back hit-order list matching drawn bounds, and emits scroll reports and
    /// prefetch advisories. Caller owns GPU in-flight fence pinning for the returned frame.
    pub(crate) fn sample_frame(
        &mut self,
        frame_id: FrameId,
        sample_time_s: f64,
        target_present_s: f64,
    ) -> SampleOutcome {
        let mut samples = Vec::with_capacity(self.layers.len());
        let mut damage = Vec::new();
        let mut prefetch_hints: Vec<PrefetchHint> = Vec::new();
        let (mut scroll_reports, mut scroll_clamps) = (Vec::new(), 0u64);
        let fence_cap: usize = self.layers.iter().map(|l| l.resource_fences.len()).sum();
        let mut frame_fences = Vec::with_capacity(fence_cap);
        let mut any_motion = false;

        self.scratch_visuals.clear();
        let full_reset = self.full_damage_pending;
        self.full_damage_pending = false;

        if full_reset && !self.viewport.is_empty() {
            damage.push(DamageRect {
                rect: self.viewport,
                reason: DamageReason::FullReset,
            });
        }

        for (order, layer) in self.layers.iter_mut().enumerate() {
            let (opacity, op_moving) = layer.opacity.sample_and_settle(sample_time_s);
            let compositing = CompositingMode::for_opacity(opacity, layer.force_isolated);

            let (translation, trans_vel, trans_moving) = if layer.pinned_for_composition {
                (layer.pinned_translation, Vec2::ZERO, false)
            } else {
                layer.translation.sample_and_settle(sample_time_s)
            };

            let viewport_size = layer.local_bounds.size();
            let (scroll_offset, scroll_vel, clamped_edges, scroll_moving, populated_scroll) =
                if let Some(scroll) = &mut layer.scroll {
                    let pop = scroll.populated();
                    if layer.pinned_for_composition {
                        (
                            layer.pinned_scroll,
                            Vec2::ZERO,
                            ClampedEdges::NONE,
                            false,
                            Some(pop),
                        )
                    } else {
                        let s = scroll.sample(sample_time_s, viewport_size);
                        if s.clamped_edges.is_any() {
                            scroll_clamps = scroll_clamps.saturating_add(1);
                        }
                        if s.moved || s.clamped_edges.is_any() {
                            scroll_reports.push(scroll.make_report(layer.id, s.velocity));
                        }
                        if let Some(hint) = pop.prefetch_hint(
                            layer.id,
                            s.offset,
                            s.velocity,
                            viewport_size,
                            self.prefetch_refill_s,
                        ) {
                            prefetch_hints.push(hint);
                        }
                        (
                            s.offset,
                            s.velocity,
                            s.clamped_edges,
                            s.still_moving,
                            Some(pop),
                        )
                    }
                } else {
                    (Vec2::ZERO, Vec2::ZERO, ClampedEdges::NONE, false, None)
                };

            let layer_moving = op_moving || trans_moving || scroll_moving;
            any_motion |= layer_moving;

            let snapped_translation =
                self.snap_policy
                    .snap_translation(translation, self.dpi_scale, trans_moving);
            let snapped_scroll_offset = if populated_scroll.is_some() {
                self.snap_policy
                    .snap_translation(scroll_offset, self.dpi_scale, scroll_moving)
            } else {
                Vec2::ZERO
            };
            let screen_bounds = layer.local_bounds.translated(snapped_translation);
            let visible_bounds = screen_bounds.intersect(layer.clip_rect);

            let visual = PrevLayerVisual {
                order: order as u32,
                generation: layer.generation,
                content_rev: layer.content_rev,
                screen_bounds,
                visible_bounds,
                scroll_offset: snapped_scroll_offset,
                opacity,
                compositing,
            };

            if !full_reset {
                push_layer_damage(
                    self.prev_visuals.get(&layer.id),
                    &visual,
                    self.viewport,
                    &mut damage,
                );
            }

            self.scratch_visuals.insert(layer.id, visual);
            frame_fences.extend_from_slice(&layer.resource_fences);

            samples.push(LayerSample {
                id: layer.id,
                content_id: layer.content_id,
                local_bounds: layer.local_bounds,
                clip_rect: layer.clip_rect,
                screen_bounds,
                visible_bounds,
                populated_scroll,
                translation,
                snapped_translation,
                translation_velocity: trans_vel,
                scroll_offset,
                snapped_scroll_offset,
                scroll_velocity: scroll_vel,
                compositing,
                opacity,
                generation: layer.generation,
                clamped_edges,
                has_active_motion: layer_moving,
                pinned_for_composition: layer.pinned_for_composition,
            });
        }

        if !full_reset {
            for (&id, prev) in &self.prev_visuals {
                if !self.scratch_visuals.contains_key(&id)
                    && prev.opacity > 0.0
                    && let Some(rect) = prev.visible_bounds.and_then(|r| r.intersect(self.viewport))
                {
                    damage.push(DamageRect {
                        rect,
                        reason: DamageReason::LayerRemoved,
                    });
                }
            }
        }

        core::mem::swap(&mut self.prev_visuals, &mut self.scratch_visuals);
        self.scratch_visuals.clear();

        let hit_order = super::layer::build_hit_order(&self.layers, &samples, self.viewport);

        frame_fences.sort_unstable();
        frame_fences.dedup();
        self.update_gauge();

        let frame = PresentedFrame {
            frame_id,
            scene_gen: self.scene_gen,
            surface_gen: self.surface_gen,
            device_gen: self.device_gen,
            dpi_scale: self.dpi_scale,
            viewport: self.viewport,
            timing: FrameTiming {
                sample_time_s,
                target_present_s,
                confirmed_present_s: None,
                kind: TimestampKind::Predicted,
            },
            status: FrameStatus::Submitted,
            layers: samples,
            hit_order,
            damage,
            prefetch_hints,
            resource_fences: frame_fences,
            has_active_motion: any_motion,
        };

        SampleOutcome {
            frame,
            scroll_reports,
            scroll_clamps,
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
        self.prev_visuals.clear();
        self.scratch_visuals.clear();
        Arc::make_mut(&mut self.targets).clear();
        self.targets_gen = self.targets_gen.wrapping_add(1);
        self.full_damage_pending = true;
        if self.layers.capacity() > 64 {
            self.layers.shrink_to(16);
        }
        for m in [&mut self.prev_visuals, &mut self.scratch_visuals] {
            if m.capacity() > 64 {
                m.shrink_to(16);
            }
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
            self.prev_visuals.capacity() + self.scratch_visuals.capacity(),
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
