//! Committed retained 2D scene, resource lifetime fence tracking, live target generation registry,
//! incremental old+new ink damage computation, and frame sampling.

use rune_motion::Vec2;
use rustc_hash::FxHashMap;

use super::frame::{
    DamageReason, DamageRect, FrameStatus, FrameTiming, HitEntry, LayerSample, PresentedFrame,
    TimestampKind,
};
use super::registry::{FenceTracker, TargetRegistry, dedup_fences};
use super::motion::{OpacityTrack, ScrollTrack, Vec2Track};
use super::patch::{
    FallbackRejection, PatchOp, PropertyUpdate, ScenePatch, SceneSnapshot, ScrollReport,
    StructuralOp,
};
use super::geom::{ClampedEdges, PrefetchHint, PresentRect};
use super::types::{
    CompositingMode, DeviceGeneration, FrameId, HitRegion, ResourceFence, RetainedLayerDesc,
    RetainedLayerId, SceneGeneration, ScrollConfig, SnapPolicy, SurfaceGeneration,
    TargetGeneration, sanitize_scale,
};

static SCENE_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.present.scene");

struct SceneGauge(procwatch::Lease);

impl Default for SceneGauge {
    fn default() -> Self {
        Self(procwatch::Lease::empty(&SCENE_GAUGE))
    }
}

impl core::fmt::Debug for SceneGauge {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("SceneGauge").field(&self.0.bytes()).finish()
    }
}

impl SceneGauge {
    #[inline]
    fn set(&mut self, bytes: usize) {
        if procwatch::gauges_enabled() {
            self.0.set(bytes);
        }
    }
}

#[derive(Clone, Debug)]
struct RetainedLayer {
    id: RetainedLayerId,
    generation: TargetGeneration,
    local_bounds: PresentRect,
    clip_rect: PresentRect,
    translation: Vec2Track,
    opacity: OpacityTrack,
    force_isolated: bool,
    pinned_for_composition: bool,
    pinned_translation: Vec2,
    pinned_scroll: Vec2,
    scroll: Option<ScrollTrack>,
    hit_regions: Vec<HitRegion>,
    resource_fences: Vec<ResourceFence>,
}

impl RetainedLayer {
    fn from_desc(desc: RetainedLayerDesc) -> Self {
        let viewport = desc.local_bounds.size();
        let scroll = desc.scroll.map(|cfg| ScrollTrack::new(cfg, viewport));
        let pinned_scroll = scroll.map_or(Vec2::ZERO, |s| s.offset());
        Self {
            id: desc.id,
            generation: desc.generation,
            local_bounds: desc.local_bounds,
            clip_rect: desc.clip_rect,
            translation: Vec2Track::at_rest(desc.translation),
            opacity: OpacityTrack::at_rest(desc.opacity),
            force_isolated: desc.force_isolated,
            pinned_for_composition: desc.pinned_for_composition,
            pinned_translation: desc.translation,
            pinned_scroll,
            scroll,
            hit_regions: desc.hit_regions,
            resource_fences: dedup_fences(&desc.resource_fences),
        }
    }

    fn is_moving(&self, now_s: f64) -> bool {
        if self.opacity.is_moving(now_s) {
            return true;
        }
        if self.pinned_for_composition {
            return false;
        }
        self.translation.is_moving(now_s)
            || self.scroll.as_ref().is_some_and(|s| s.is_moving(now_s))
    }

    fn to_desc_at(&self, now_s: f64) -> RetainedLayerDesc {
        let (translation, _, _) = if self.pinned_for_composition {
            (self.pinned_translation, Vec2::ZERO, false)
        } else {
            self.translation.sample(now_s)
        };
        let scroll = self.scroll.as_ref().map(|s| ScrollConfig {
            populated: s.populated(),
            initial_offset: if self.pinned_for_composition {
                self.pinned_scroll
            } else {
                s.peek_offset(now_s, self.local_bounds.size())
            },
            decay: s.decay(),
        });
        RetainedLayerDesc {
            id: self.id,
            generation: self.generation,
            local_bounds: self.local_bounds,
            clip_rect: self.clip_rect,
            translation,
            opacity: self.opacity.peek(now_s),
            force_isolated: self.force_isolated,
            pinned_for_composition: self.pinned_for_composition,
            scroll,
            hit_regions: self.hit_regions.clone(),
            resource_fences: self.resource_fences.clone(),
            traits: super::types::LayerTraits::SUPPORTED_2D,
        }
    }

    fn approx_heap_bytes(&self) -> usize {
        self.hit_regions.capacity() * core::mem::size_of::<HitRegion>()
            + self.resource_fences.capacity() * core::mem::size_of::<ResourceFence>()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PrevLayerVisual {
    order: usize,
    screen_bounds: PresentRect,
    visible_bounds: Option<PresentRect>,
    scroll_offset: Vec2,
    opacity: f32,
    compositing: CompositingMode,
}

/// Summary returned by [`CommittedScene::apply_patch`].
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
    layers: Vec<RetainedLayer>,
    index_by_id: FxHashMap<RetainedLayerId, usize>,
    prev_visuals: FxHashMap<RetainedLayerId, PrevLayerVisual>,
    scratch_visuals: FxHashMap<RetainedLayerId, PrevLayerVisual>,
    full_damage_pending: bool,
    targets: TargetRegistry,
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
            layers: Vec::new(),
            index_by_id: FxHashMap::default(),
            prev_visuals: FxHashMap::default(),
            scratch_visuals: FxHashMap::default(),
            full_damage_pending: true,
            targets: TargetRegistry::default(),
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

    /// Returns `true` when any committed layer has active spring motion or unclamped scroll decay.
    pub fn has_active_motion(&self, now_s: f64) -> bool {
        self.layers.iter().any(|l| l.is_moving(now_s))
    }

    /// Replaces the entire scene from an authoritative [`SceneSnapshot`].
    ///
    /// Layers declaring unsupported Phase 1 traits are rejected gracefully and returned in the
    /// fallback list so the caller keeps them on the standard rendering path.
    pub fn install_snapshot(
        &mut self,
        snapshot: SceneSnapshot,
        fences: &mut FenceTracker,
        released: &mut Vec<ResourceFence>,
    ) -> Vec<FallbackRejection> {
        for layer in self.layers.drain(..) {
            fences.unpin_many(&layer.resource_fences, released);
        }
        self.index_by_id.clear();
        self.targets.clear();
        self.prev_visuals.clear();
        self.scratch_visuals.clear();

        self.scene_gen = snapshot.scene_gen;
        self.surface_gen = snapshot.surface_gen;
        self.device_gen = snapshot.device_gen;
        self.viewport = snapshot.viewport;
        self.dpi_scale = sanitize_scale(snapshot.dpi_scale);
        self.full_damage_pending = true;

        let mut fallbacks = Vec::new();
        for desc in snapshot.layers {
            if let Some(reason) = desc.traits.first_unsupported() {
                fallbacks.push(FallbackRejection { layer: desc.id, reason });
                continue;
            }
            self.insert_layer_inner(desc, None, fences, released);
        }
        self.update_gauge();
        fallbacks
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
                            out.fallbacks.push(FallbackRejection { layer: layer.id, reason });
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
                    StructuralOp::ReplaceHitRegions { id, generation, hit_regions } => {
                        if let Some(&idx) = self.index_by_id.get(&id) {
                            let layer = &mut self.layers[idx];
                            self.targets.unregister_layer(layer.id, layer.generation, &layer.hit_regions);
                            layer.generation = generation;
                            layer.hit_regions = hit_regions;
                            self.targets.register_layer(layer.id, layer.generation, &layer.hit_regions);
                        }
                    }
                    StructuralOp::UpdateResourceFences { id, fences: next_fences } => {
                        if let Some(&idx) = self.index_by_id.get(&id) {
                            let deduped = dedup_fences(&next_fences);
                            fences.pin_many(&deduped);
                            let old = core::mem::replace(
                                &mut self.layers[idx].resource_fences,
                                deduped,
                            );
                            fences.unpin_many(&old, released);
                        }
                    }
                    StructuralOp::SetViewport { viewport, dpi_scale } => {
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
        let layer = &mut self.layers[idx];
        let viewport = layer.local_bounds.size();
        match prop {
            PropertyUpdate::SetTranslation { target, spring, .. } => {
                layer.translation.retarget(now_s, target, spring);
            }
            PropertyUpdate::SetOpacity { target, spring, force_isolated, .. } => {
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
                    let edges = scroll.set_populated(populated, viewport);
                    if edges.is_any() {
                        out.scroll_clamps = out.scroll_clamps.saturating_add(1);
                    }
                }
            }
            PropertyUpdate::SetPinnedForComposition { pinned, .. } => {
                if pinned && !layer.pinned_for_composition {
                    let (t, _, _) = layer.translation.sample(now_s);
                    layer.pinned_translation = t;
                    layer.pinned_scroll =
                        layer.scroll.as_ref().map_or(Vec2::ZERO, |s| s.peek_offset(now_s, viewport));
                }
                layer.pinned_for_composition = pinned;
            }
            PropertyUpdate::ScrollDelta { delta, .. } => {
                if layer.pinned_for_composition {
                    return;
                }
                if let Some(scroll) = &mut layer.scroll {
                    let (moved, edges) = scroll.apply_delta(delta, now_s, viewport);
                    if edges.is_any() {
                        out.scroll_clamps = out.scroll_clamps.saturating_add(1);
                    }
                    if moved || edges.is_any() {
                        out.scroll_reports.push(scroll.make_report(layer.id, Vec2::ZERO));
                    }
                }
            }
            PropertyUpdate::ScrollImpulse { velocity, decay, .. } => {
                if layer.pinned_for_composition {
                    return;
                }
                if let Some(scroll) = &mut layer.scroll {
                    let edges = scroll.start_momentum(velocity, decay, now_s, viewport);
                    if edges.is_any() {
                        out.scroll_clamps = out.scroll_clamps.saturating_add(1);
                    }
                }
            }
            PropertyUpdate::StopScrollMomentum { .. } => {
                if let Some(scroll) = &mut layer.scroll {
                    scroll.stop_momentum(now_s, viewport);
                }
            }
            PropertyUpdate::ScrollCommit { correction, .. } => {
                if let Some(scroll) = &mut layer.scroll {
                    let (accepted, edges) = scroll.apply_commit_correction(correction, now_s, viewport);
                    if accepted {
                        if edges.is_any() {
                            out.scroll_clamps = out.scroll_clamps.saturating_add(1);
                        }
                        if layer.pinned_for_composition {
                            layer.pinned_scroll = scroll.offset();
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
        if self.index_by_id.contains_key(&desc.id) {
            self.remove_layer_inner(desc.id, fences, released);
        }
        let layer = RetainedLayer::from_desc(desc);
        fences.pin_many(&layer.resource_fences);
        self.targets.register_layer(layer.id, layer.generation, &layer.hit_regions);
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
            self.targets.unregister_layer(removed.id, removed.generation, &removed.hit_regions);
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
    /// the front-to-back hit-order list, pins resource fences for the frame, and emits scroll
    /// reconciliation reports and prefetch advisories.
    pub(crate) fn sample_frame(
        &mut self,
        frame_id: FrameId,
        sample_time_s: f64,
        target_present_s: f64,
        fences: &mut FenceTracker,
    ) -> SampleOutcome {
        let mut samples = Vec::with_capacity(self.layers.len());
        let mut damage = Vec::new();
        let mut prefetch_hints: Vec<PrefetchHint> = Vec::new();
        let mut scroll_reports = Vec::new();
        let mut scroll_clamps = 0u64;
        let mut frame_fences = Vec::new();
        let mut any_motion = false;

        self.scratch_visuals.clear();
        let full_reset = self.full_damage_pending;
        self.full_damage_pending = false;

        if full_reset && !self.viewport.is_empty() {
            damage.push(DamageRect { rect: self.viewport, reason: DamageReason::FullReset });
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
                        (layer.pinned_scroll, Vec2::ZERO, ClampedEdges::NONE, false, Some(pop))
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
                        (s.offset, s.velocity, s.clamped_edges, s.still_moving, Some(pop))
                    }
                } else {
                    (Vec2::ZERO, Vec2::ZERO, ClampedEdges::NONE, false, None)
                };

            let layer_moving = op_moving || trans_moving || scroll_moving;
            any_motion |= layer_moving;

            let snapped_translation =
                self.snap_policy.snap_translation(translation, self.dpi_scale, trans_moving);
            let screen_bounds = layer.local_bounds.translated(snapped_translation);
            let visible_bounds = screen_bounds.intersect(layer.clip_rect);

            let visual = PrevLayerVisual {
                order,
                screen_bounds,
                visible_bounds,
                scroll_offset,
                opacity,
                compositing,
            };

            if !full_reset {
                let new_vis = if opacity > 0.0 {
                    visible_bounds.and_then(|r| r.intersect(self.viewport))
                } else {
                    None
                };
                match self.prev_visuals.get(&layer.id) {
                    None => {
                        if let Some(rect) = new_vis {
                            damage.push(DamageRect { rect, reason: DamageReason::LayerInserted });
                        }
                    }
                    Some(prev) => {
                        let reason = if prev.screen_bounds != visual.screen_bounds
                            || prev.visible_bounds != visual.visible_bounds
                        {
                            Some(DamageReason::LayerMoved)
                        } else if prev.scroll_offset != visual.scroll_offset {
                            Some(DamageReason::LayerScrolled)
                        } else if (prev.opacity - visual.opacity).abs() > 1e-5
                            || prev.compositing != visual.compositing
                        {
                            Some(DamageReason::LayerOpacityChanged)
                        } else if prev.order != visual.order {
                            Some(DamageReason::LayerReordered)
                        } else {
                            None
                        };
                        if let Some(reason) = reason {
                            let old_vis = if prev.opacity > 0.0 {
                                prev.visible_bounds.and_then(|r| r.intersect(self.viewport))
                            } else {
                                None
                            };
                            if let Some(rect) = old_vis {
                                damage.push(DamageRect { rect, reason });
                            }
                            if let Some(rect) = new_vis
                                && old_vis != Some(rect)
                            {
                                damage.push(DamageRect { rect, reason });
                            }
                        }
                    }
                }
            }

            self.scratch_visuals.insert(layer.id, visual);
            frame_fences.extend_from_slice(&layer.resource_fences);

            samples.push(LayerSample {
                id: layer.id,
                local_bounds: layer.local_bounds,
                clip_rect: layer.clip_rect,
                screen_bounds,
                visible_bounds,
                populated_scroll,
                translation,
                snapped_translation,
                translation_velocity: trans_vel,
                scroll_offset,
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
                    damage.push(DamageRect { rect, reason: DamageReason::LayerRemoved });
                }
            }
        }

        core::mem::swap(&mut self.prev_visuals, &mut self.scratch_visuals);
        self.scratch_visuals.clear();

        // Build front-to-back hit-order table matching the exact clipped, snapped geometry drawn.
        let mut hit_order = Vec::new();
        for (idx, layer) in self.layers.iter().enumerate().rev() {
            let sample = &samples[idx];
            let effective_clip = if layer.scroll.is_some() {
                sample.visible_bounds
            } else {
                Some(sample.clip_rect)
            }
            .and_then(|c| c.intersect(self.viewport));
            let Some(clip) = effective_clip else {
                continue;
            };
            let content_origin = Vec2::new(
                sample.screen_bounds.x - sample.scroll_offset.x,
                sample.screen_bounds.y - sample.scroll_offset.y,
            );
            for region in layer.hit_regions.iter().rev() {
                if !region.pointer_events {
                    continue;
                }
                if sample.opacity <= 0.0 && !region.hit_test_invisible {
                    continue;
                }
                let screen_rect = PresentRect::new(
                    content_origin.x + region.local_rect.x,
                    content_origin.y + region.local_rect.y,
                    region.local_rect.w,
                    region.local_rect.h,
                );
                let Some(clipped_rect) = screen_rect.intersect(clip) else {
                    continue;
                };
                hit_order.push(HitEntry {
                    target: region.target,
                    layer: layer.id,
                    clipped_rect,
                    local_origin: screen_rect.origin(),
                    target_generation: region.generation,
                    layer_generation: layer.generation,
                    hit_test_invisible: region.hit_test_invisible,
                });
            }
        }

        frame_fences.sort_unstable();
        frame_fences.dedup();
        fences.pin_many(&frame_fences);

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

        SampleOutcome { frame, scroll_reports, scroll_clamps }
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
        self.targets.clear();
        self.full_damage_pending = true;
        if self.layers.capacity() > 64 {
            self.layers.shrink_to(16);
        }
        self.update_gauge();
    }

    /// Marks the surface generation changed, requesting full damage on the next snapshot.
    pub(crate) fn set_surface_gen(&mut self, surface_gen: SurfaceGeneration) {
        self.surface_gen = surface_gen;
        self.full_damage_pending = true;
    }

    /// Marks the device generation changed, requesting full damage on the next snapshot.
    pub(crate) fn set_device_gen(&mut self, device_gen: DeviceGeneration) {
        self.device_gen = device_gen;
        self.full_damage_pending = true;
    }

    /// Approximate Rust heap bytes owned by this committed scene.
    pub fn approx_heap_bytes(&self) -> usize {
        let layers_bytes: usize = self.layers.iter().map(RetainedLayer::approx_heap_bytes).sum();
        self.layers.capacity() * core::mem::size_of::<RetainedLayer>()
            + layers_bytes
            + self.index_by_id.capacity()
                * (core::mem::size_of::<RetainedLayerId>() + core::mem::size_of::<usize>())
            + (self.prev_visuals.capacity() + self.scratch_visuals.capacity())
                * (core::mem::size_of::<RetainedLayerId>()
                    + core::mem::size_of::<PrevLayerVisual>())
            + self.targets.approx_heap_bytes()
    }

    fn update_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let bytes = self.approx_heap_bytes();
            self.gauge.set(bytes);
        }
    }
}