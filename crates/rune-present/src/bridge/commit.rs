//! Snapshot and minimal incremental `ScenePatch` commit diffing for [`PresentBridge`].

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::Ordering;

use rune_motion::Vec2;
use rustc_hash::FxHashMap;

use super::{CapturedLayer, CommittedLayerMeta, Executor, FallbackPose, PresentBridge};
use crate::content::{
    LayerContentKey, RetainedLayerContent, RetainedLayerSpec, RetainedTargetBinding,
};
use crate::feedback::{MAX_FEEDBACK_QUEUE, PresenterFeedback, push_feedback_bounded};
use crate::frame::PresentedFrame;
use crate::geom::PresentRect;
#[cfg(not(target_arch = "wasm32"))]
use crate::patch::SnapshotReason;
use crate::patch::{
    FallbackRejection, PatchApplyError, PropertyUpdate, ScenePatch, SceneSnapshot, StructuralOp,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::threaded::SubmitError;
use crate::types::{
    FallbackReason, HitRegion, LayerTraits, RetainedLayerDesc, RetainedLayerId, TargetGeneration,
    TargetId, sanitize_scale,
};

type FallbackEntry = (
    RetainedLayerId,
    LayerTraits,
    FallbackReason,
    FallbackPose,
    bool,
);

impl PresentBridge {
    /// Looks up a previously captured `RetainedLayerContent` for zero-copy `Arc<Vec<Instance>>` reuse.
    #[inline]
    pub fn prev_content(&self, id: RetainedLayerId) -> Option<&RetainedLayerContent> {
        self.contents
            .iter()
            .find(|c| c.layer_id == id)
            .or_else(|| self.prev_contents.get(&id))
    }

    /// Allocates a fresh monotonic non-zero [`LayerContentKey`].
    #[inline]
    pub fn alloc_content_key(&mut self) -> LayerContentKey {
        let key = self.next_content_key;
        self.next_content_key = key.next();
        key
    }

    /// Ensures `id` has a live generation counter; returns it without bumping while live.
    pub fn target_generation_for(&mut self, id: TargetId) -> TargetGeneration {
        let floor = self.target_gen_floor;
        *self.target_gens.entry(id).or_insert(floor)
    }

    pub(super) fn bump_target_generation(&mut self, id: TargetId) {
        let floor = self.target_gen_floor;
        let entry = self.target_gens.entry(id).or_insert(floor);
        *entry = entry.next();
        if entry.0 == 0 {
            *entry = TargetGeneration(1);
        }
    }

    pub(super) fn layer_generation_for(
        &mut self,
        id: RetainedLayerId,
        bump: bool,
    ) -> TargetGeneration {
        let floor = self.layer_gen_floor;
        let entry = self.layer_gens.entry(id).or_insert(floor);
        if bump {
            *entry = entry.next();
            if entry.0 == 0 {
                *entry = TargetGeneration(1);
            }
        }
        *entry
    }

    /// Commits the current paint pass's captured eligible & fallback layers into the presenter via
    /// either an authoritative [`SceneSnapshot`] or a minimal incremental [`ScenePatch`].
    pub fn commit_captures(
        &mut self,
        viewport: PresentRect,
        dpi_scale: f32,
        now_s: f64,
    ) -> Option<Arc<PresentedFrame>> {
        let scale = sanitize_scale(dpi_scale);
        let captures = core::mem::take(&mut self.frame_captures);
        let (mut eligible_count, mut want_threaded) = (0usize, false);
        for cap in &captures {
            if let CapturedLayer::Eligible { spec, .. } = cap {
                eligible_count += 1;
                want_threaded |= spec.prefer_threaded;
            }
        }
        if eligible_count > 0 {
            self.ensure_executor_mode(want_threaded);
        }

        let viewport_changed =
            self.viewport != viewport || self.dpi_scale.to_bits() != scale.to_bits();
        self.viewport = viewport;
        self.dpi_scale = scale;

        for (_, old) in self.prev_contents.drain() {
            self.capture_pool.recycle_content(old);
        }

        let mut eligible: Vec<(RetainedLayerSpec, RetainedLayerContent)> =
            Vec::with_capacity(eligible_count);
        let mut fallbacks: Vec<FallbackEntry> =
            Vec::with_capacity(captures.len().saturating_sub(eligible_count));
        let mut next_fallback_poses: FxHashMap<RetainedLayerId, FallbackPose> =
            FxHashMap::default();
        for cap in captures {
            match cap {
                CapturedLayer::Eligible { spec, content } => eligible.push((*spec, *content)),
                CapturedLayer::Fallback {
                    id,
                    traits,
                    reason,
                    pose,
                    duplicate_id,
                } => {
                    if !duplicate_id {
                        next_fallback_poses.insert(id, pose);
                    }
                    fallbacks.push((id, traits, reason, pose, duplicate_id));
                }
            }
        }
        for old in self.contents.drain(..) {
            if eligible.iter().any(|(s, _)| s.id == old.layer_id) {
                self.capture_pool.recycle_content(old);
            } else {
                self.prev_contents.insert(old.layer_id, old);
            }
        }
        self.last_fallback_poses = next_fallback_poses;

        let mut mask = 0u32;
        let mut next_order = Vec::with_capacity(eligible.len());
        for (_, content) in &eligible {
            mask |= content.glyph_pages_mask;
            next_order.push(content.layer_id);
        }
        self.glyph_pages = mask;

        if self.executor_needs_snapshot() {
            self.needs_snapshot = true;
        }

        let emitted = if self.needs_snapshot {
            self.commit_as_snapshot(eligible, fallbacks, viewport, scale, now_s)
        } else {
            self.commit_as_patch(
                eligible,
                fallbacks,
                viewport,
                scale,
                viewport_changed,
                now_s,
            )
        };
        self.committed_order = next_order;
        self.built_this_frame = true;
        self.prune_retired_generations(false);
        self.update_gauge();
        emitted
    }

    fn executor_needs_snapshot(&self) -> bool {
        match &self.executor {
            Executor::Inline(p) => p.state().needs_snapshot(),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.state().needs_snapshot(),
        }
    }

    fn fill_hit_regions(targets: &[RetainedTargetBinding], out: &mut Vec<HitRegion>) {
        out.clear();
        out.reserve(targets.len());
        out.extend(
            targets
                .iter()
                .map(|t| HitRegion::new(t.target, t.generation, t.local_rect)),
        );
    }

    fn make_layer_desc(
        spec: &RetainedLayerSpec,
        content: &RetainedLayerContent,
        generation: TargetGeneration,
        hit_regions: Vec<HitRegion>,
    ) -> RetainedLayerDesc {
        let mut desc =
            RetainedLayerDesc::new(spec.id, generation, content.base_bounds, content.base_clip)
                .with_content_id(content.key.0)
                .with_translation(spec.translation)
                .with_opacity(spec.opacity)
                .with_force_isolated(spec.force_isolated)
                .with_pinned_for_composition(spec.pinned_for_composition)
                .with_hit_regions(hit_regions)
                .with_traits(LayerTraits::SUPPORTED_2D);
        if let Some(scroll) = spec.scroll {
            desc = desc.with_scroll(scroll);
        }
        if !spec.resource_fences.is_empty() {
            desc.resource_fences = spec.resource_fences.clone();
        }
        desc
    }

    fn commit_as_snapshot(
        &mut self,
        eligible: Vec<(RetainedLayerSpec, RetainedLayerContent)>,
        fallbacks: Vec<FallbackEntry>,
        viewport: PresentRect,
        dpi_scale: f32,
        now_s: f64,
    ) -> Option<Arc<PresentedFrame>> {
        self.scene_gen = self.scene_gen.next();
        let mut descs = Vec::with_capacity(eligible.len());
        let mut old_committed = core::mem::take(&mut self.committed);
        let mut next_committed =
            FxHashMap::with_capacity_and_hasher(eligible.len(), Default::default());
        let mut pending_impulses: Vec<(RetainedLayerId, Vec2)> = Vec::new();

        for (spec, content) in eligible {
            let (generation, prev_impulse_seq, mut hit_regions) =
                match old_committed.remove(&spec.id) {
                    Some(old) => (old.generation, old.last_scroll_impulse_seq, old.hit_regions),
                    None => (
                        self.layer_generation_for(spec.id, false),
                        None,
                        Vec::with_capacity(content.targets.len()),
                    ),
                };
            Self::fill_hit_regions(&content.targets, &mut hit_regions);
            let desc = Self::make_layer_desc(&spec, &content, generation, hit_regions.clone());
            descs.push(desc);
            if let Some((seq, vel)) = spec.scroll_impulse
                && prev_impulse_seq != Some(seq)
                && spec.scroll.is_some()
            {
                pending_impulses.push((spec.id, vel));
            }
            next_committed.insert(
                spec.id,
                CommittedLayerMeta {
                    generation,
                    content_key: content.key,
                    content_hash: content.content_hash,
                    base_bounds: content.base_bounds,
                    base_clip: content.base_clip,
                    translation: spec.translation,
                    opacity: spec.opacity,
                    force_isolated: spec.force_isolated,
                    pinned_for_composition: spec.pinned_for_composition,
                    scroll: spec.scroll,
                    last_scroll_impulse_seq: spec.scroll_impulse.map(|(s, _)| s),
                    resource_fences: spec.resource_fences,
                    hit_regions,
                },
            );
            self.contents.push(content);
        }

        self.committed = next_committed;
        for (id, old) in old_committed {
            for r in &old.hit_regions {
                self.bump_target_generation(r.target);
            }
            let _ = self.layer_generation_for(id, true);
        }

        for (id, _, reason, _, _) in fallbacks {
            push_feedback_bounded(
                &mut self.local_feedback,
                PresenterFeedback::LayerFallback(FallbackRejection { layer: id, reason }),
                MAX_FEEDBACK_QUEUE,
            );
        }

        let snap = SceneSnapshot::new(
            self.scene_gen,
            self.surface_gen,
            self.device_gen,
            self.next_seq,
            viewport,
            dpi_scale,
            descs,
        );
        self.needs_snapshot = false;
        let frame = self.submit_snapshot_inner(snap, now_s);
        if !pending_impulses.is_empty() {
            let mut patch = self.begin_patch();
            for (id, velocity) in pending_impulses {
                patch = patch.with_property(PropertyUpdate::ScrollImpulse {
                    id,
                    velocity,
                    decay: None,
                });
            }
            if let Some(f) = self.submit_patch_inner(patch, now_s) {
                return Some(f);
            }
        }
        frame
    }

    fn commit_as_patch(
        &mut self,
        eligible: Vec<(RetainedLayerSpec, RetainedLayerContent)>,
        fallbacks: Vec<FallbackEntry>,
        viewport: PresentRect,
        dpi_scale: f32,
        viewport_changed: bool,
        now_s: f64,
    ) -> Option<Arc<PresentedFrame>> {
        let mut ops_added = false;
        let mut patch = ScenePatch::new(
            self.next_seq,
            self.scene_gen.next(),
            self.surface_gen,
            self.device_gen,
        );

        if viewport_changed {
            patch = patch.with_structural(StructuralOp::SetViewport {
                viewport,
                dpi_scale,
            });
            ops_added = true;
        }

        // Non-duplicate fallback for a previously-retained layer routes through Insert with traits
        // so the presenter removes the stale layer and emits LayerFallback (no double-draw).
        let mut handled_removed: Vec<RetainedLayerId> = Vec::new();
        for (id, traits, reason, _, duplicate_id) in fallbacks {
            if !duplicate_id && let Some(old) = self.committed.remove(&id) {
                for r in old.hit_regions.iter() {
                    self.bump_target_generation(r.target);
                }
                let generation = self.layer_generation_for(id, true);
                let desc = RetainedLayerDesc::new(id, generation, old.base_bounds, old.base_clip)
                    .with_traits(traits);
                patch = patch.with_structural(StructuralOp::Insert {
                    layer: Box::new(desc),
                    index: None,
                });
                handled_removed.push(id);
                ops_added = true;
            } else {
                push_feedback_bounded(
                    &mut self.local_feedback,
                    PresenterFeedback::LayerFallback(FallbackRejection { layer: id, reason }),
                    MAX_FEEDBACK_QUEUE,
                );
            }
        }

        let live_ids: Vec<RetainedLayerId> = eligible.iter().map(|(s, _)| s.id).collect();
        let gone: Vec<RetainedLayerId> = self
            .committed
            .keys()
            .copied()
            .filter(|id| !live_ids.contains(id) && !handled_removed.contains(id))
            .collect();
        for id in gone {
            if let Some(old) = self.committed.remove(&id) {
                for r in old.hit_regions.iter() {
                    self.bump_target_generation(r.target);
                }
            }
            let _ = self.layer_generation_for(id, true);
            patch = patch.with_structural(StructuralOp::Remove { id });
            ops_added = true;
        }

        for (idx, (spec, content)) in eligible.into_iter().enumerate() {
            self.capture_pool.fill_hit_regions_scratch(&content.targets);
            let existing = self.committed.remove(&spec.id);
            // Only re-insert when brand new or scrollability flips; bounds, clip, and
            // force_isolated update in place so live springs and scroll offset are preserved.
            let needs_reinsert = match &existing {
                None => true,
                Some(old) => old.scroll.is_some() != spec.scroll.is_some(),
            };
            if needs_reinsert {
                let had_existing = existing.is_some();
                let prev_impulse_seq = existing.as_ref().and_then(|m| m.last_scroll_impulse_seq);
                let mut hit_regions = existing.map_or_else(Vec::new, |m| m.hit_regions);
                hit_regions.clone_from(&self.capture_pool.scratch_hit_regions);
                let generation = self.layer_generation_for(spec.id, had_existing);
                let desc = Self::make_layer_desc(&spec, &content, generation, hit_regions.clone());
                patch = patch.with_structural(StructuralOp::Insert {
                    layer: Box::new(desc),
                    index: Some(idx),
                });
                if let Some((seq, velocity)) = spec.scroll_impulse
                    && prev_impulse_seq != Some(seq)
                    && spec.scroll.is_some()
                {
                    patch = patch.with_property(PropertyUpdate::ScrollImpulse {
                        id: spec.id,
                        velocity,
                        decay: spec.scroll.map(|s| s.decay),
                    });
                }
                self.committed.insert(
                    spec.id,
                    CommittedLayerMeta {
                        generation,
                        content_key: content.key,
                        content_hash: content.content_hash,
                        base_bounds: content.base_bounds,
                        base_clip: content.base_clip,
                        translation: spec.translation,
                        opacity: spec.opacity,
                        force_isolated: spec.force_isolated,
                        pinned_for_composition: spec.pinned_for_composition,
                        scroll: spec.scroll,
                        last_scroll_impulse_seq: spec.scroll_impulse.map(|(s, _)| s),
                        resource_fences: spec.resource_fences,
                        hit_regions,
                    },
                );
                ops_added = true;
            } else if let Some(mut meta) = existing {
                if meta.base_bounds != content.base_bounds {
                    patch = patch.with_structural(StructuralOp::UpdateBounds {
                        id: spec.id,
                        local_bounds: content.base_bounds,
                        clip_rect: content.base_clip,
                    });
                    meta.base_bounds = content.base_bounds;
                    meta.base_clip = content.base_clip;
                    ops_added = true;
                } else if meta.base_clip != content.base_clip {
                    patch = patch.with_property(PropertyUpdate::SetClip {
                        id: spec.id,
                        clip_rect: content.base_clip,
                    });
                    meta.base_clip = content.base_clip;
                    ops_added = true;
                }
                if meta.content_hash != content.content_hash || meta.content_key != content.key {
                    patch = patch.with_structural(StructuralOp::MarkContentDirty {
                        id: spec.id,
                        content_id: Some(content.key.0),
                    });
                    meta.content_hash = content.content_hash;
                    meta.content_key = content.key;
                    ops_added = true;
                }
                if meta.resource_fences != spec.resource_fences {
                    patch = patch.with_structural(StructuralOp::UpdateResourceFences {
                        id: spec.id,
                        fences: spec.resource_fences.clone(),
                    });
                    meta.resource_fences = spec.resource_fences;
                    ops_added = true;
                }
                if meta.hit_regions != self.capture_pool.scratch_hit_regions {
                    let generation = self.layer_generation_for(spec.id, true);
                    meta.hit_regions
                        .clone_from(&self.capture_pool.scratch_hit_regions);
                    patch = patch.with_structural(StructuralOp::ReplaceHitRegions {
                        id: spec.id,
                        generation,
                        hit_regions: meta.hit_regions.clone(),
                    });
                    meta.generation = generation;
                    ops_added = true;
                }
                if meta.translation.x.to_bits() != spec.translation.x.to_bits()
                    || meta.translation.y.to_bits() != spec.translation.y.to_bits()
                {
                    patch = patch.with_property(PropertyUpdate::SetTranslation {
                        id: spec.id,
                        target: spec.translation,
                        spring: spec.translation_spring,
                    });
                    meta.translation = spec.translation;
                    ops_added = true;
                }
                if meta.opacity.to_bits() != spec.opacity.to_bits()
                    || meta.force_isolated != spec.force_isolated
                {
                    patch = patch.with_property(PropertyUpdate::SetOpacity {
                        id: spec.id,
                        target: spec.opacity,
                        spring: spec.opacity_spring,
                        force_isolated: Some(spec.force_isolated),
                    });
                    meta.opacity = spec.opacity;
                    meta.force_isolated = spec.force_isolated;
                    ops_added = true;
                }
                if meta.pinned_for_composition != spec.pinned_for_composition {
                    patch = patch.with_property(PropertyUpdate::SetPinnedForComposition {
                        id: spec.id,
                        pinned: spec.pinned_for_composition,
                    });
                    meta.pinned_for_composition = spec.pinned_for_composition;
                    ops_added = true;
                }
                if let Some(sc) = spec.scroll {
                    if meta.scroll.map(|m| m.populated) != Some(sc.populated) {
                        patch = patch.with_property(PropertyUpdate::SetPopulatedRange {
                            id: spec.id,
                            populated: sc.populated,
                        });
                        ops_added = true;
                    }
                    meta.scroll = Some(sc);
                }
                if let Some((seq, velocity)) = spec.scroll_impulse
                    && meta.last_scroll_impulse_seq != Some(seq)
                    && spec.scroll.is_some()
                {
                    patch = patch.with_property(PropertyUpdate::ScrollImpulse {
                        id: spec.id,
                        velocity,
                        decay: spec.scroll.map(|s| s.decay),
                    });
                    meta.last_scroll_impulse_seq = Some(seq);
                    ops_added = true;
                }
                self.committed.insert(spec.id, meta);
            }
            self.contents.push(content);
        }

        if self.committed_order != live_ids && live_ids.len() > 1 {
            for (new_index, &id) in live_ids.iter().enumerate() {
                patch = patch.with_structural(StructuralOp::Reorder { id, new_index });
            }
            ops_added = true;
        }

        if !ops_added {
            return self.sample_or_latest(now_s);
        }
        self.next_seq = self.next_seq.wrapping_add(1);
        self.scene_gen = self.scene_gen.next();
        match self.submit_patch_checked(patch, now_s) {
            Ok(frame) => frame.or_else(|| self.latest_frame()),
            Err(disconnected) => {
                #[cfg(not(target_arch = "wasm32"))]
                if disconnected {
                    self.fallback_to_inline_executor();
                }
                #[cfg(target_arch = "wasm32")]
                let _ = disconnected;
                self.needs_snapshot = true;
                self.rebuild_snapshot_from_live(now_s)
            }
        }
    }

    fn rebuild_snapshot_from_live(&mut self, now_s: f64) -> Option<Arc<PresentedFrame>> {
        self.scene_gen = self.scene_gen.next();
        let mut descs = Vec::with_capacity(self.contents.len());
        for content in &self.contents {
            if let Some(meta) = self.committed.get(&content.layer_id) {
                let mut desc = RetainedLayerDesc::new(
                    content.layer_id,
                    meta.generation,
                    meta.base_bounds,
                    meta.base_clip,
                )
                .with_content_id(meta.content_key.0)
                .with_translation(meta.translation)
                .with_opacity(meta.opacity)
                .with_force_isolated(meta.force_isolated)
                .with_pinned_for_composition(meta.pinned_for_composition)
                .with_hit_regions(meta.hit_regions.clone());
                if let Some(sc) = meta.scroll {
                    desc = desc.with_scroll(sc);
                }
                if !meta.resource_fences.is_empty() {
                    desc.resource_fences = meta.resource_fences.clone();
                }
                descs.push(desc);
            }
        }
        let snap = SceneSnapshot::new(
            self.scene_gen,
            self.surface_gen,
            self.device_gen,
            self.next_seq,
            self.viewport,
            self.dpi_scale,
            descs,
        );
        self.needs_snapshot = false;
        self.submit_snapshot_inner(snap, now_s)
    }

    fn begin_patch(&mut self) -> ScenePatch {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.scene_gen = self.scene_gen.next();
        ScenePatch::new(seq, self.scene_gen, self.surface_gen, self.device_gen)
    }

    fn submit_snapshot_inner(
        &mut self,
        snap: SceneSnapshot,
        now_s: f64,
    ) -> Option<Arc<PresentedFrame>> {
        match &mut self.executor {
            Executor::Inline(p) => p.apply_snapshot(snap, now_s),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => {
                if t.submit_snapshot(snap.clone(), now_s).is_ok() && t.sync() {
                    return t.latest_frame();
                }
                // Dead/disconnected worker thread: fall back cleanly to InlinePresenter so drained
                // retained instances never disappear blank.
                self.fallback_to_inline_executor();
                if let Executor::Inline(p) = &mut self.executor {
                    p.apply_snapshot(snap, now_s)
                } else {
                    None
                }
            }
        }
    }

    fn submit_patch_inner(&mut self, patch: ScenePatch, now_s: f64) -> Option<Arc<PresentedFrame>> {
        match self.submit_patch_checked(patch, now_s) {
            Ok(frame) => frame,
            Err(disconnected) => {
                #[cfg(not(target_arch = "wasm32"))]
                if disconnected {
                    self.fallback_to_inline_executor();
                    return self.rebuild_snapshot_from_live(now_s);
                }
                #[cfg(target_arch = "wasm32")]
                let _ = disconnected;
                None
            }
        }
    }

    /// Returns `Err(true)` when the native worker disconnected, `Err(false)` on sequence gap or
    /// channel overflow requiring an authoritative snapshot.
    fn submit_patch_checked(
        &mut self,
        patch: ScenePatch,
        now_s: f64,
    ) -> Result<Option<Arc<PresentedFrame>>, bool> {
        match &mut self.executor {
            Executor::Inline(p) => p.apply_patch(patch, now_s).map_err(|_| false),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => match t.submit_patch(patch, now_s) {
                Ok(()) => {
                    if t.sync() {
                        Ok(t.latest_frame())
                    } else {
                        Err(true)
                    }
                }
                Err(SubmitError::ChannelFullNeedsSnapshot) => Err(false),
                Err(SubmitError::Disconnected) => Err(true),
            },
        }
    }

    /// Submits an imperative [`PropertyUpdate`] directly to the live presenter.
    pub fn send_property(
        &mut self,
        update: PropertyUpdate,
        now_s: f64,
    ) -> Option<Arc<PresentedFrame>> {
        if self.contents.is_empty() {
            self.manual_active = true;
        }
        let patch = self.begin_patch().with_property(update);
        self.submit_patch_inner(patch, now_s)
    }

    /// Submits a caller-authored [`ScenePatch`] directly to the live presenter.
    pub fn apply_external_patch(
        &mut self,
        patch: ScenePatch,
        now_s: f64,
    ) -> Result<Option<Arc<PresentedFrame>>, PatchApplyError> {
        if self.contents.is_empty() {
            self.manual_active = true;
        }
        let next_seq = patch.end_seq.wrapping_add(1);
        let scene_gen = patch.scene_gen;
        #[cfg(not(target_arch = "wasm32"))]
        let expected_seq = self.next_seq;
        let res = match &mut self.executor {
            Executor::Inline(p) => p.apply_patch(patch, now_s),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => match t.submit_patch(patch, now_s) {
                Ok(()) => {
                    if t.sync() {
                        Ok(t.latest_frame())
                    } else {
                        Err(PatchApplyError::Stopped)
                    }
                }
                Err(SubmitError::ChannelFullNeedsSnapshot) => Err(PatchApplyError::NeedsSnapshot(
                    SnapshotReason::ChannelOverflow { expected_seq },
                )),
                Err(SubmitError::Disconnected) => Err(PatchApplyError::Stopped),
            },
        };
        if res.is_ok() {
            self.next_seq = next_seq;
            self.scene_gen = scene_gen;
        }
        res
    }

    /// Advances `InlinePresenter` if a tick is due at `now_s`, or reads the latest frame emitted by
    /// native `ThreadedPresenter` (clearing the coalesced wake latch).
    pub fn sample_or_latest(&mut self, now_s: f64) -> Option<Arc<PresentedFrame>> {
        #[cfg(not(target_arch = "wasm32"))]
        self.wake_pending.store(false, Ordering::Release);
        match &mut self.executor {
            Executor::Inline(p) => {
                if !p.is_idle() {
                    let _ = p.advance_to(now_s);
                }
                p.latest_frame()
            }
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.latest_frame(),
        }
    }
}
