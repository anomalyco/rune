//! Snapshot and minimal incremental `ScenePatch` commit diffing for [`PresentBridge`].

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::Ordering;

use rune_motion::Vec2;
use rune_core::fx::{FxHashMap, FxHashSet};

use super::latch::used;
use super::{CapturedLayer, CommittedLayerMeta, Executor, FallbackPose, PresentBridge};
use crate::content::{LayerContentKey, RetainedLayerContent, RetainedLayerSpec};
use crate::feedback::{MAX_FEEDBACK_QUEUE, PresenterFeedback, push_feedback_bounded};
use crate::frame::PresentedFrame;
use crate::geom::PresentRect;
#[cfg(not(target_arch = "wasm32"))]
use crate::patch::SnapshotReason;
use crate::patch::{FallbackRejection, PatchApplyError, PropertyUpdate, ScenePatch, SceneSnapshot};
#[cfg(not(target_arch = "wasm32"))]
use crate::threaded::SubmitError;
use crate::types::{
    FallbackReason, HitRegion, LayerTraits, ResourceFence, RetainedLayerDesc, RetainedLayerId,
    TargetGeneration, TargetId, empty_hit_regions, empty_resource_fences, sanitize_scale,
};

mod patch;

pub(super) type FallbackEntry = (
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
        if !used() {
            return None;
        }
        self.prev_content_cold(id)
    }

    #[cold]
    #[inline(never)]
    fn prev_content_cold(&self, id: RetainedLayerId) -> Option<&RetainedLayerContent> {
        self.contents
            .iter()
            .find(|c| c.layer_id == id)
            .or_else(|| self.prev_contents.get(&id))
    }

    /// Recomputes the aggregate pinned glyph-atlas page mask from live `contents` after an
    /// in-place `loop_step` icon-slot mirror updates `content.glyph_pages_mask`.
    #[inline]
    pub fn refresh_glyph_pages(&mut self) {
        if !used() {
            return;
        }
        self.refresh_glyph_pages_cold();
    }

    #[cold]
    #[inline(never)]
    fn refresh_glyph_pages_cold(&mut self) {
        let mut mask = 0u32;
        for content in &self.contents {
            mask |= content.glyph_pages_mask;
        }
        self.glyph_pages = mask;
        self.invalidate_base_fingerprint();
    }

    /// Allocates a fresh monotonic non-zero [`LayerContentKey`].
    #[inline]
    pub fn alloc_content_key(&mut self) -> LayerContentKey {
        if !used() {
            return LayerContentKey(0);
        }
        let key = self.next_content_key;
        self.next_content_key = key.next();
        key
    }

    /// Ensures `id` has a live generation counter; returns it without bumping while live.
    #[inline]
    pub fn target_generation_for(&mut self, id: TargetId) -> TargetGeneration {
        if !used() {
            return TargetGeneration(0);
        }
        self.target_generation_for_cold(id)
    }

    #[cold]
    #[inline(never)]
    fn target_generation_for_cold(&mut self, id: TargetId) -> TargetGeneration {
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

    pub(super) fn bump_removed_target_generations(&mut self, old: &[HitRegion], next: &[HitRegion]) {
        if old.is_empty() {
            return;
        }
        if next.len() <= 16 {
            for r in old {
                if !next.iter().any(|n| n.target == r.target) {
                    self.bump_target_generation(r.target);
                }
            }
        } else {
            let live: FxHashSet<TargetId> = next.iter().map(|n| n.target).collect();
            for r in old {
                if !live.contains(&r.target) {
                    self.bump_target_generation(r.target);
                }
            }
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
    #[inline]
    pub fn commit_captures(
        &mut self,
        viewport: PresentRect,
        dpi_scale: f32,
        now_s: f64,
    ) -> Option<Arc<PresentedFrame>> {
        if !used() {
            return None;
        }
        self.commit_captures_cold(viewport, dpi_scale, now_s)
    }

    #[cold]
    #[inline(never)]
    fn commit_captures_cold(
        &mut self,
        viewport: PresentRect,
        dpi_scale: f32,
        now_s: f64,
    ) -> Option<Arc<PresentedFrame>> {
        let scale = sanitize_scale(dpi_scale);
        let (mut eligible_count, mut want_threaded, mut want_independent) = (0usize, false, false);
        for cap in &self.frame_captures {
            if let CapturedLayer::Eligible { spec, .. } = cap {
                eligible_count += 1;
                want_threaded |= spec.prefer_threaded;
                want_independent |= spec.independent_present;
            }
        }
        if eligible_count > 0 {
            self.ensure_executor_mode(want_threaded, want_independent);
        }

        let viewport_changed =
            self.viewport != viewport || self.dpi_scale.to_bits() != scale.to_bits();
        self.viewport = viewport;
        self.dpi_scale = scale;

        for (_, old) in self.prev_contents.drain() {
            self.capture_pool.recycle_content(old);
        }

        let mut eligible = core::mem::take(&mut self.capture_pool.scratch_eligible);
        eligible.clear();
        eligible.reserve(eligible_count);
        let mut fallbacks = core::mem::take(&mut self.capture_pool.scratch_fallbacks);
        fallbacks.clear();
        fallbacks.reserve(self.frame_captures.len().saturating_sub(eligible_count));
        let mut next_fallback_poses = core::mem::take(&mut self.capture_pool.scratch_fallback_poses);
        next_fallback_poses.clear();
        for cap in self.frame_captures.drain(..) {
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
        let replaced_same_owner = self.contents.len() == 1
            && eligible.len() == 1
            && self.contents[0].painted_coverage.fixed_viewport_box
            && eligible[0].1.painted_coverage.fixed_viewport_box;
        for (owner_slot, old) in self.contents.drain(..).enumerate() {
            let still_eligible = eligible.iter().any(|(s, _)| s.id == old.layer_id);
            let same_root_replaced = eligible.iter().any(|(_, c)| c.root_node == old.root_node);
            let displaced_timeline = owner_slot == 0
                && (replaced_same_owner
                    || (old.painted_coverage.fixed_viewport_box
                        && !next_fallback_poses.contains_key(&old.layer_id)));
            if still_eligible || same_root_replaced || displaced_timeline {
                self.capture_pool.recycle_content(old);
            } else {
                self.prev_contents.insert(old.layer_id, old);
            }
        }
        let mut old_fallback_poses =
            core::mem::replace(&mut self.last_fallback_poses, next_fallback_poses);
        old_fallback_poses.clear();
        self.capture_pool.scratch_fallback_poses = old_fallback_poses;

        let mut mask = 0u32;
        let mut next_order = core::mem::take(&mut self.capture_pool.scratch_next_order);
        next_order.clear();
        next_order.reserve(eligible.len());
        for (_, content) in &eligible {
            mask |= content.glyph_pages_mask;
            next_order.push(content.layer_id);
        }
        self.glyph_pages = mask;

        if self.executor_needs_snapshot() {
            self.needs_snapshot = true;
        }

        let emitted = if self.needs_snapshot {
            self.commit_as_snapshot(&mut eligible, &mut fallbacks, viewport, scale, now_s)
        } else {
            self.commit_as_patch(
                &mut eligible,
                &mut fallbacks,
                viewport,
                scale,
                viewport_changed,
                now_s,
            )
        };
        eligible.clear();
        fallbacks.clear();
        self.capture_pool.scratch_eligible = eligible;
        self.capture_pool.scratch_fallbacks = fallbacks;
        let mut old_order = core::mem::replace(&mut self.committed_order, next_order);
        old_order.clear();
        self.capture_pool.scratch_next_order = old_order;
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

    pub(super) fn shared_hit_regions(
        scratch: &[HitRegion],
        prev: Option<&Arc<[HitRegion]>>,
    ) -> Arc<[HitRegion]> {
        if let Some(existing) = prev
            && &**existing == scratch
        {
            return Arc::clone(existing);
        }
        if scratch.is_empty() {
            empty_hit_regions()
        } else {
            Arc::from(scratch)
        }
    }

    pub(super) fn shared_resource_fences(
        fences: Vec<ResourceFence>,
        prev: Option<&Arc<[ResourceFence]>>,
    ) -> Arc<[ResourceFence]> {
        if let Some(existing) = prev
            && &**existing == fences.as_slice()
        {
            return Arc::clone(existing);
        }
        if fences.is_empty() {
            empty_resource_fences()
        } else {
            Arc::from(fences)
        }
    }

    fn make_layer_desc(
        spec: &RetainedLayerSpec,
        content: &RetainedLayerContent,
        generation: TargetGeneration,
        hit_regions: Arc<[HitRegion]>,
        resource_fences: Arc<[ResourceFence]>,
    ) -> RetainedLayerDesc {
        let mut desc =
            RetainedLayerDesc::new(spec.id, generation, content.base_bounds, content.base_clip)
                .with_content_id(content.key.0)
                .with_translation(spec.translation)
                .with_opacity(spec.opacity)
                .with_force_isolated(spec.force_isolated)
                .with_pinned_for_composition(spec.pinned_for_composition)
                .with_hit_regions(hit_regions)
                .with_resource_fences(resource_fences)
                .with_traits(LayerTraits::SUPPORTED_2D);
        if let Some(scroll) = spec.scroll {
            desc = desc.with_scroll(scroll);
        }
        desc
    }

    /// The committed bookkeeping for a freshly inserted `spec` layer, shared by snapshot and
    /// incremental patch commits.
    fn committed_meta(
        spec: RetainedLayerSpec,
        content: &RetainedLayerContent,
        generation: TargetGeneration,
        hit_regions: Arc<[HitRegion]>,
        resource_fences: Arc<[ResourceFence]>,
    ) -> CommittedLayerMeta {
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
            independent_present: spec.independent_present,
            scroll: spec.scroll,
            last_scroll_impulse_seq: spec.scroll_impulse.map(|(s, _)| s),
            resource_fences,
            hit_regions,
        }
    }

    fn commit_as_snapshot(
        &mut self,
        eligible: &mut Vec<(RetainedLayerSpec, RetainedLayerContent)>,
        fallbacks: &mut Vec<FallbackEntry>,
        viewport: PresentRect,
        dpi_scale: f32,
        now_s: f64,
    ) -> Option<Arc<PresentedFrame>> {
        self.last_commit_had_ops = true;
        self.scene_gen = self.scene_gen.next();
        let mut descs = Vec::with_capacity(eligible.len());
        let mut old_committed = core::mem::take(&mut self.committed);
        let mut next_committed =
            FxHashMap::with_capacity_and_hasher(eligible.len(), Default::default());
        let mut pending_impulses: Vec<(RetainedLayerId, Vec2)> = Vec::new();

        for (mut spec, content) in eligible.drain(..) {
            self.capture_pool.fill_hit_regions_scratch(&content.targets);
            let old = old_committed.remove(&spec.id);
            let (generation, prev_impulse_seq) = match &old {
                Some(prev) => (prev.generation, prev.last_scroll_impulse_seq),
                None => (self.layer_generation_for(spec.id, false), None),
            };
            let hit_regions = Self::shared_hit_regions(
                &self.capture_pool.scratch_hit_regions,
                old.as_ref().map(|m| &m.hit_regions),
            );
            if let Some(prev) = &old
                && prev.hit_regions != hit_regions
            {
                self.bump_removed_target_generations(&prev.hit_regions, &hit_regions);
            }
            let resource_fences = Self::shared_resource_fences(
                core::mem::take(&mut spec.resource_fences),
                old.as_ref().map(|m| &m.resource_fences),
            );
            let desc = Self::make_layer_desc(
                &spec,
                &content,
                generation,
                Arc::clone(&hit_regions),
                Arc::clone(&resource_fences),
            );
            descs.push(desc);
            if let Some((seq, vel)) = spec.scroll_impulse
                && prev_impulse_seq != Some(seq)
                && spec.scroll.is_some()
            {
                pending_impulses.push((spec.id, vel));
            }
            next_committed.insert(
                spec.id,
                Self::committed_meta(spec, &content, generation, hit_regions, resource_fences),
            );
            self.contents.push(content);
        }

        self.committed = next_committed;
        for (id, old) in old_committed {
            for r in old.hit_regions.iter() {
                self.bump_target_generation(r.target);
            }
            let _ = self.layer_generation_for(id, true);
        }

        for (id, traits, reason, _, _) in fallbacks.drain(..) {
            if !traits.is_eligible() {
                push_feedback_bounded(
                    &mut self.local_feedback,
                    PresenterFeedback::LayerFallback(FallbackRejection { layer: id, reason }),
                    MAX_FEEDBACK_QUEUE,
                );
            }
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

    fn rebuild_snapshot_from_live(&mut self, now_s: f64) -> Option<Arc<PresentedFrame>> {
        self.last_commit_had_ops = true;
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
                .with_hit_regions(Arc::clone(&meta.hit_regions))
                .with_resource_fences(Arc::clone(&meta.resource_fences));
                if let Some(sc) = meta.scroll {
                    desc = desc.with_scroll(sc);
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
    #[inline]
    pub fn send_property(
        &mut self,
        update: PropertyUpdate,
        now_s: f64,
    ) -> Option<Arc<PresentedFrame>> {
        if !used() {
            return None;
        }
        self.send_property_cold(update, now_s)
    }

    #[cold]
    #[inline(never)]
    fn send_property_cold(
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
    #[inline]
    pub fn apply_external_patch(
        &mut self,
        patch: ScenePatch,
        now_s: f64,
    ) -> Result<Option<Arc<PresentedFrame>>, PatchApplyError> {
        if !used() {
            return Err(PatchApplyError::Stopped);
        }
        self.apply_external_patch_cold(patch, now_s)
    }

    #[cold]
    #[inline(never)]
    fn apply_external_patch_cold(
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
    #[inline]
    pub fn sample_or_latest(&mut self, now_s: f64) -> Option<Arc<PresentedFrame>> {
        if !used() {
            return None;
        }
        self.sample_or_latest_cold(now_s)
    }

    #[cold]
    #[inline(never)]
    fn sample_or_latest_cold(&mut self, now_s: f64) -> Option<Arc<PresentedFrame>> {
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
