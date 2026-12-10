//! Base-stream composition, host scanout feedback correlation, `PresentedFrame` hit-testing,
//! feedback draining, and rest/shutdown teardown for [`PresentBridge`].

use std::sync::Arc;

use rune_motion::{NodeId, Vec2};
use rune_paint::Instance;
use rustc_hash::FxHashSet;

use super::{
    Executor, FallbackPose, MAX_PENDING_HOST_FRAMES, PendingHostFrame, PresentBridge,
    SelectedTargets,
};
use crate::composite::{
    composite_presented_instances_with_captures, splice_presented_overlay_hits,
};
use crate::content::RetainedLayerContent;
use crate::content::RetainedLayerSpec;
use crate::feedback::PresenterFeedback;
use crate::frame::{FrameStatus, FrameTiming, PresentCadenceStats, PresentedFrame};
use crate::query::{
    HitOutcome, HitQuery, HitRejectReason, HitResult, HitStalenessPolicy, HitTimestampTrust,
    PointerQueryKind,
};
use crate::types::CompositingMode;
use crate::types::{FrameId, ResourceFence, RetainedLayerId, TargetGeneration, TargetId};

/// Maximum retired (non-live) layer IDs retained in `PresentBridge::layer_gens` before pruning.
const MAX_RETIRED_LAYER_GENS: usize = 512;
/// Maximum retired (non-live) target IDs retained in `PresentBridge::target_gens` before pruning.
const MAX_RETIRED_TARGET_GENS: usize = 4_096;
use rune_core::time::{Instant, now};

impl PresentBridge {
    /// Computes the live pose to preserve when `spec.id` falls back to standard paint.
    pub fn fallback_pose_for(&self, spec: &RetainedLayerSpec) -> FallbackPose {
        let base_scroll = self
            .contents
            .iter()
            .find(|c| c.layer_id == spec.id)
            .or_else(|| self.prev_contents.get(&spec.id))
            .map(|c| c.base_scroll_offset)
            .unwrap_or_else(|| spec.scroll.map_or(Vec2::ZERO, |sc| sc.initial_offset));
        if let Some(frame) = self.latest_frame()
            && let Some(sample) = frame.layer(spec.id)
        {
            return FallbackPose {
                translation: sample.snapped_translation,
                opacity: sample.opacity,
                scroll_delta: Vec2::new(
                    sample.snapped_scroll_offset.x - base_scroll.x,
                    sample.snapped_scroll_offset.y - base_scroll.y,
                ),
                force_isolated: spec.force_isolated
                    || matches!(sample.compositing, CompositingMode::IsolatedGroup { .. }),
            };
        }
        if let Some(prev) = self.last_fallback_poses.get(&spec.id).copied() {
            return FallbackPose {
                translation: spec.translation,
                opacity: spec.opacity,
                scroll_delta: prev.scroll_delta,
                force_isolated: spec.force_isolated || spec.opacity < 1.0 - 1e-4,
            };
        }
        FallbackPose {
            translation: spec.translation,
            opacity: spec.opacity,
            scroll_delta: Vec2::ZERO,
            force_isolated: spec.force_isolated || spec.opacity < 1.0 - 1e-4,
        }
    }

    /// Saves the non-retained base streams and composites `frame` into `instances` (+ `marks` +
    /// live `.hit()` `overlay_hits`).
    #[allow(clippy::too_many_arguments)]
    pub fn save_base_and_composite(
        &mut self,
        frame: &PresentedFrame,
        instances: &mut Vec<Instance>,
        marks: &mut Vec<u32>,
        overlay_hits: &mut Vec<[f32; 4]>,
        track_marks: bool,
        surface_offsets: impl Iterator<Item = u32>,
        shader_offsets: impl Iterator<Item = u32>,
        mask_offsets: impl Iterator<Item = u32>,
    ) {
        core::mem::swap(&mut self.base_instances, instances);
        core::mem::swap(&mut self.base_overlay_hits, overlay_hits);
        self.has_base_stream = true;
        if track_marks {
            let slot = self.base_marks.get_or_insert_with(Vec::new);
            core::mem::swap(slot, marks);
        } else {
            self.base_marks = None;
        }
        self.base_surface_offsets.clear();
        self.base_surface_offsets.extend(surface_offsets);
        self.base_shader_offsets.clear();
        self.base_shader_offsets.extend(shader_offsets);
        self.base_mask_offsets.clear();
        self.base_mask_offsets.extend(mask_offsets);

        composite_presented_instances_with_captures(
            &self.base_instances,
            self.base_marks.as_deref(),
            frame,
            &self.contents,
            instances,
            track_marks.then_some(marks),
            &mut self.shifts,
            Some(&mut self.spliced_captures),
        );
        splice_presented_overlay_hits(&self.base_overlay_hits, frame, &self.contents, overlay_hits);
        self.base_stream_rev = self.base_stream_rev.wrapping_add(1);
        self.note_rearm_commit_advanced();
        self.last_composited_frame_id = Some(frame.frame_id);
        self.update_gauge();
    }

    /// Re-composites `frame` straight from the saved `base_instances` and retained `Arc<[Instance]>`
    /// slices without running `view()`, layout, or `build()`.
    pub fn recomposite_from_base(
        &mut self,
        frame: &PresentedFrame,
        instances: &mut Vec<Instance>,
        marks: &mut Vec<u32>,
        overlay_hits: &mut Vec<[f32; 4]>,
        track_marks: bool,
    ) -> bool {
        if !self.has_base_stream {
            return false;
        }
        for content in &self.contents {
            if content.painted_coverage.fixed_viewport_box
                && let Some(sample) = frame.layer(content.layer_id)
                && (sample.snapped_translation.x != 0.0
                    || sample.snapped_translation.y != 0.0
                    || sample.compositing != CompositingMode::Direct)
            {
                return false;
            }
        }
        composite_presented_instances_with_captures(
            &self.base_instances,
            self.base_marks.as_deref(),
            frame,
            &self.contents,
            instances,
            track_marks.then_some(marks),
            &mut self.shifts,
            Some(&mut self.spliced_captures),
        );
        splice_presented_overlay_hits(&self.base_overlay_hits, frame, &self.contents, overlay_hits);
        self.last_composited_frame_id = Some(frame.frame_id);
        true
    }

    #[inline]
    pub fn last_composited_frame_id(&self) -> Option<FrameId> {
        self.last_composited_frame_id
    }

    /// Records predicted scanout target (`presents_at` matching `FrameEncoded::presents_at()`) and
    /// correlates `(frame_seq, drawable_seq)` with the currently composited [`FrameId`].
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn note_host_frame_encoded(
        &mut self,
        frame_seq: Option<u64>,
        drawable_seq: Option<u64>,
        presents_at: Option<Instant>,
    ) {
        let Some(present_frame_id) = self.last_composited_frame_id else {
            return;
        };
        self.note_host_frame_encoded_for_id(present_frame_id, frame_seq, drawable_seq, presents_at);
    }

    /// Records predicted scanout target and `(frame_seq, drawable_seq)` correlation for the
    /// exact `present_frame_id` latched when this frame was prepared (never re-querying latest).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn note_host_frame_encoded_for_id(
        &mut self,
        present_frame_id: FrameId,
        frame_seq: Option<u64>,
        drawable_seq: Option<u64>,
        presents_at: Option<Instant>,
    ) {
        // Stamp predicted scanout deadline at most once per FrameId so re-presenting an unchanged
        // settled frame does not push its display deadline forward to a future vsync.
        if let Some(target) = presents_at
            && self.last_target_stamped_frame_id != Some(present_frame_id)
        {
            let target_s = self.secs_for_instant(target);
            if self.set_frame_target_present(present_frame_id, target_s) {
                self.last_target_stamped_frame_id = Some(present_frame_id);
            }
        }
        if frame_seq.is_none() && drawable_seq.is_none() {
            return;
        }
        if self.pending_present.len() >= MAX_PENDING_HOST_FRAMES {
            self.pending_present.pop_front();
        }
        self.pending_present.push_back(PendingHostFrame {
            frame_seq,
            drawable_seq,
            present_frame_id,
        });
    }

    /// Stamps `frame_id`'s predicted scanout deadline directly from [`crate::timing::encoded::FrameEncoded`].
    pub fn record_frame_encoded(
        &mut self,
        frame_id: FrameId,
        encoded: &crate::timing::encoded::FrameEncoded,
    ) -> bool {
        match encoded.presents_at() {
            Some(target) => {
                let target_s = self.secs_for_instant(target);
                self.set_frame_target_present(frame_id, target_s)
            }
            None => false,
        }
    }

    /// Feeds [`crate::timing::presented::FramePresented`] feedback into the presenter for `frame_id`.
    ///
    /// Leaves the frame `Submitted` when `presented.presented_at()` is `None` (matching `#4728`
    /// semantics for swap chains like DXGI that can omit overwritten timestamps).
    pub fn record_frame_presented(
        &mut self,
        frame_id: FrameId,
        presented: &crate::timing::presented::FramePresented,
    ) -> bool {
        match presented.presented_at() {
            Some(actual) => {
                let actual_s = self.secs_for_instant(actual);
                self.confirm_presented(frame_id, actual_s)
            }
            None => false,
        }
    }

    /// Applies a completed platform drawable outcome (`Presented(Some(at))`, `Presented(None)`, or
    /// explicit compositor `Discarded`) by matching `drawable_seq` in `pending_present`.
    /// Matches a [`crate::timing::presented::FramePresented`] by its correlated [`crate::timing::encoded::FrameEncoded::seq`].
    pub fn record_frame_presented_by_seq(
        &mut self,
        presented: &crate::timing::presented::FramePresented,
    ) -> bool {
        let Some(pos) = self
            .pending_present
            .iter()
            .position(|p| p.frame_seq == Some(presented.seq()))
        else {
            return false;
        };
        let Some(entry) = self.pending_present.remove(pos) else {
            return false;
        };
        self.record_frame_presented(entry.present_frame_id, presented)
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn apply_drawable_outcome(
        &mut self,
        drawable_seq: u64,
        outcome: crate::timing::presented::PresentedOutcome,
    ) -> bool {
        let Some(pos) = self
            .pending_present
            .iter()
            .position(|p| p.drawable_seq == Some(drawable_seq))
        else {
            return false;
        };
        let Some(entry) = self.pending_present.remove(pos) else {
            return false;
        };
        match outcome {
            crate::timing::presented::PresentedOutcome::Presented(Some(actual)) => {
                let actual_s = self.secs_for_instant(actual);
                self.confirm_presented(entry.present_frame_id, actual_s)
            }
            crate::timing::presented::PresentedOutcome::Presented(None) => {
                // Keep `Submitted` status; retire GPU fences for completed slot without discarding.
                self.retire_gpu_frame(entry.present_frame_id);
                false
            }
            crate::timing::presented::PresentedOutcome::Discarded => {
                // Only discard a FrameId when no sibling drawable for that same settled FrameId is
                // still pending and it has not already been confirmed on screen.
                let has_sibling_pending = self
                    .pending_present
                    .iter()
                    .any(|p| p.present_frame_id == entry.present_frame_id);
                let already_confirmed =
                    self.frame_status(entry.present_frame_id) == Some(FrameStatus::Confirmed);
                if has_sibling_pending || already_confirmed {
                    false
                } else {
                    self.mark_discarded(entry.present_frame_id)
                }
            }
        }
    }

    pub fn set_frame_target_present(&mut self, frame_id: FrameId, target_present_s: f64) -> bool {
        match &mut self.executor {
            Executor::Inline(p) => p.set_frame_target_present(frame_id, target_present_s),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t
                .set_frame_target_present(frame_id, target_present_s)
                .is_ok(),
        }
    }

    pub fn confirm_presented(&mut self, frame_id: FrameId, actual_present_s: f64) -> bool {
        match &mut self.executor {
            Executor::Inline(p) => p.confirm_presented(frame_id, actual_present_s),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => {
                let ok = t.confirm_presented(frame_id, actual_present_s).is_ok();
                if ok {
                    let _ = t.sync();
                }
                ok
            }
        }
    }

    pub fn mark_discarded(&mut self, frame_id: FrameId) -> bool {
        match &mut self.executor {
            Executor::Inline(p) => p.mark_discarded(frame_id),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => {
                let ok = t.mark_discarded(frame_id).is_ok();
                if ok {
                    let _ = t.sync();
                }
                ok
            }
        }
    }

    pub fn retire_gpu_frame(&mut self, frame_id: FrameId) {
        match &mut self.executor {
            Executor::Inline(p) => p.retire_gpu_frame(frame_id),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => {
                t.retire_gpu_frame(frame_id).ok();
            }
        }
    }

    /// Selects the exact eligible [`PresentedFrame`] shown at `query.event_time_s` together with
    /// its timestamp trust and live [`TargetRegistry`].
    pub fn select_frame_for_query(
        &self,
        query: &HitQuery,
    ) -> Result<(Arc<PresentedFrame>, HitTimestampTrust, SelectedTargets<'_>), HitRejectReason>
    {
        match &self.executor {
            Executor::Inline(p) => {
                let (frame, trust, targets) = p.select_frame_for_query(query)?;
                Ok((frame, trust, SelectedTargets::Borrowed(targets)))
            }
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => {
                let (frame, trust, targets) = t.select_frame_for_query(query)?;
                Ok((frame, trust, SelectedTargets::Shared(targets)))
            }
        }
    }

    /// Returns `true` when any higher-z normal UI / overlay occluder rect blocks `point` over `id`.
    #[inline]
    pub fn is_occluded_by_overlay(&self, id: RetainedLayerId, point: Vec2) -> bool {
        self.contents
            .iter()
            .find(|c| c.layer_id == id)
            .is_some_and(|c| c.is_occluded_at(point))
    }

    /// Resolves a pointer query against the exact [`PresentedFrame`] shown at `query.event_time_s`,
    /// yielding whenever a higher-z normal UI element / popover / modal in `overlay_occluders`
    /// covers `query.point` above the hit retained layer.
    pub fn hit_test_presented(&self, query: &HitQuery) -> HitOutcome {
        if matches!(query.kind, PointerQueryKind::CapturedMove { .. }) {
            return match &self.executor {
                Executor::Inline(p) => p.hit_test(query),
                #[cfg(not(target_arch = "wasm32"))]
                Executor::Threaded(t) => t.hit_test(query),
            };
        }
        let (frame, trust, targets) = match self.select_frame_for_query(query) {
            Ok(v) => v,
            Err(reason) => return HitOutcome::Rejected(reason),
        };
        let targets = targets.as_ref();
        if query.staleness == HitStalenessPolicy::RejectStaleTargets
            && let Some((target, expected)) = query.expected_target
            && let Err(reason) = targets.check_target(target, expected)
        {
            return HitOutcome::Rejected(reason);
        }
        for entry in &frame.hit_order {
            if !entry.clipped_rect.contains(query.point) {
                continue;
            }
            if self.is_occluded_by_overlay(entry.layer, query.point) {
                continue;
            }
            if query.staleness == HitStalenessPolicy::RejectStaleTargets {
                if let Err(reason) = targets.check_layer(entry.layer, entry.layer_generation) {
                    return HitOutcome::Rejected(reason);
                }
                if let Err(reason) = targets.check_target(entry.target, entry.target_generation) {
                    return HitOutcome::Rejected(reason);
                }
            }
            return HitOutcome::Hit(HitResult {
                target: entry.target,
                target_generation: entry.target_generation,
                layer: entry.layer,
                layer_generation: entry.layer_generation,
                frame_id: frame.frame_id,
                scene_gen: frame.scene_gen,
                surface_gen: frame.surface_gen,
                device_gen: frame.device_gen,
                dpi_scale: frame.dpi_scale,
                window_point: query.point,
                local_point: Vec2::new(
                    query.point.x - entry.local_origin.x,
                    query.point.y - entry.local_origin.y,
                ),
                trust,
            });
        }
        HitOutcome::Miss {
            frame_id: frame.frame_id,
            trust,
        }
    }

    /// Returns the captured [`RetainedLayerContent`] owning `id`, if any.
    #[inline]
    pub fn content_for(&self, id: RetainedLayerId) -> Option<&RetainedLayerContent> {
        self.contents.iter().find(|c| c.layer_id == id)
    }

    /// Returns the captured [`RetainedLayerContent`] directly referencing `node_id`, if any.
    #[inline]
    pub fn content_for_node(&self, node_id: NodeId) -> Option<&RetainedLayerContent> {
        self.contents.iter().find(|c| {
            c.root_node == node_id
                || c.targets.iter().any(|t| t.node_id == node_id)
                || c.wheel_targets.iter().any(|(nid, _)| *nid == node_id)
                || c.help_targets.iter().any(|(nid, _, _, _)| *nid == node_id)
        })
    }

    /// Returns `(content_delta, root_translation, outer_clip)` in logical points for `content` at
    /// `event_time_s`, where `content_delta` includes presenter translation minus scroll delta,
    /// `root_translation` is presenter translation alone, and `outer_clip` is the layer's live
    /// screen clip (`[0.0; 4]` when invisible or clipped outside the viewport).
    pub fn presented_content_pose(
        &self,
        content: &RetainedLayerContent,
        event_time_s: f64,
    ) -> Option<(Vec2, Vec2, [f32; 4])> {
        let query = HitQuery::hover(Vec2::ZERO, event_time_s);
        let frame = self
            .select_frame_for_query(&query)
            .map(|(f, _, _)| f)
            .ok()
            .or_else(|| self.latest_frame())?;
        let sample = frame.layer(content.layer_id)?;
        let content_delta = Vec2::new(
            sample.snapped_translation.x
                - (sample.snapped_scroll_offset.x - content.base_scroll_offset.x),
            sample.snapped_translation.y
                - (sample.snapped_scroll_offset.y - content.base_scroll_offset.y),
        );
        let clip = if !sample.is_visible() {
            [0.0; 4]
        } else {
            let base = if sample.populated_scroll.is_some() {
                sample.visible_bounds
            } else {
                sample.visible_bounds.map(|_| sample.clip_rect)
            };
            base.and_then(|r| r.intersect(frame.viewport))
                .map_or([0.0; 4], crate::geom::PresentRect::edges)
        };
        Some((content_delta, sample.snapped_translation, clip))
    }

    /// Returns the `(dx, dy)` logical-point offset currently presented for `node_id` at
    /// `event_time_s`, if `node_id` belongs to a live retained layer.
    pub fn presented_node_offset(&self, node_id: NodeId, event_time_s: f64) -> Option<Vec2> {
        let content = self.content_for_node(node_id)?;
        let (content_delta, root_translation, _) =
            self.presented_content_pose(content, event_time_s)?;
        if content.root_node == node_id && content.painted_coverage.fixed_viewport_box {
            Some(root_translation)
        } else {
            Some(content_delta)
        }
    }

    #[inline]
    pub fn latest_frame(&self) -> Option<Arc<PresentedFrame>> {
        match &self.executor {
            Executor::Inline(p) => p.latest_frame(),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.latest_frame(),
        }
    }

    #[inline]
    pub fn frame_status(&self, frame_id: FrameId) -> Option<FrameStatus> {
        match &self.executor {
            Executor::Inline(p) => p.frame_status(frame_id),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.frame_status(frame_id),
        }
    }

    #[inline]
    pub fn frame_timing(&self, frame_id: FrameId) -> Option<FrameTiming> {
        match &self.executor {
            Executor::Inline(p) => p.frame_timing(frame_id),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.frame_timing(frame_id),
        }
    }

    pub fn stats(&self) -> PresentCadenceStats {
        match &self.executor {
            Executor::Inline(p) => p.stats().clone(),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.stats(),
        }
    }

    #[inline]
    pub fn has_fence_backpressure(&self) -> bool {
        match &self.executor {
            Executor::Inline(p) => p.has_fence_backpressure(),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.has_fence_backpressure(),
        }
    }

    pub fn drain_feedback(&mut self) -> Vec<PresenterFeedback> {
        let mut out: Vec<PresenterFeedback> = self.local_feedback.drain(..).collect();
        if self.local_feedback.capacity() > 64 {
            self.local_feedback.shrink_to(16);
        }
        let inner = match &mut self.executor {
            Executor::Inline(p) => p.drain_feedback(),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.drain_feedback(),
        };
        out.extend(inner);
        out
    }

    pub fn drain_released_fences(&mut self) -> Vec<ResourceFence> {
        match &mut self.executor {
            Executor::Inline(p) => p.drain_released_fences(),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.drain_released_fences(),
        }
    }

    pub fn drain_released_fences_batch(&mut self, max_count: usize) -> Vec<ResourceFence> {
        match &mut self.executor {
            Executor::Inline(p) => p.drain_released_fences_batch(max_count),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.drain_released_fences_batch(max_count),
        }
    }

    /// Trims transient buffers during rest; returns `true` when the bridge is completely idle and
    /// holds zero retained layers, pending confirmations, or undrained feedback/fences so
    /// `PaintState::present` can drop back to `None` (joining any background thread cleanly).
    pub fn rest(&mut self, idle_rest: bool) -> bool {
        self.clear_lazy_pose_arm();
        self.reset_pose_to_full_quiet();
        self.prev_contents.clear();
        if self.prev_contents.capacity() > 16 {
            self.prev_contents.shrink_to(0);
        }
        if self.frame_captures.capacity() > 16 {
            self.frame_captures.shrink_to(0);
        }
        if self.drained_z_slots.capacity() > 16 {
            self.drained_z_slots.shrink_to(0);
        }
        self.chrome_paint_spans.clear();
        if self.chrome_paint_spans.capacity() > 16 {
            self.chrome_paint_spans.shrink_to(0);
        }
        if !self.has_base_stream && self.base_instances.capacity() > 256 {
            self.base_instances = Vec::new();
        }
        if !self.has_base_stream && self.base_overlay_hits.capacity() > 64 {
            self.base_overlay_hits = Vec::new();
        }
        if self.base_surface_offsets.is_empty() && self.base_surface_offsets.capacity() > 32 {
            self.base_surface_offsets = Vec::new();
        }
        if self.base_shader_offsets.is_empty() && self.base_shader_offsets.capacity() > 32 {
            self.base_shader_offsets = Vec::new();
        }
        if self.base_mask_offsets.is_empty() && self.base_mask_offsets.capacity() > 32 {
            self.base_mask_offsets = Vec::new();
        }
        if self.spliced_captures.is_empty() && self.spliced_captures.capacity() > 32 {
            self.spliced_captures = Vec::new();
        }
        if self.last_fallback_poses.is_empty() && self.last_fallback_poses.capacity() > 16 {
            self.last_fallback_poses.shrink_to(0);
        }
        self.prune_retired_generations(true);
        // Tear down the background executor and release the bridge once all retained layers have
        // unmounted, settled, and unpinned all fences — even if the app never polled feedback.
        if idle_rest
            && self.contents.is_empty()
            && self.last_fallback_poses.is_empty()
            && !self.is_animating()
            && !self.has_pending_confirmations()
            && self.active_fence_count() == 0
        {
            self.manual_active = false;
            self.local_feedback.clear();
            self.shutdown();
            return true;
        }
        self.update_gauge();
        false
    }

    /// Shuts down the active executor, joining any native presenter thread cleanly.
    pub fn shutdown(&mut self) {
        self.shutdown_executor_only();
        self.pending_present.clear();
        self.open_capture = None;
        self.frame_captures.clear();
        self.drained_z_slots.clear();
        self.chrome_paint_spans.clear();
        self.contents.clear();
        self.prev_contents.clear();
        self.base_instances = Vec::new();
        self.base_marks = None;
        self.base_overlay_hits = Vec::new();
        self.spliced_captures.clear();
        self.last_fallback_poses.clear();
        self.committed.clear();
        self.committed_order.clear();
        self.prune_retired_generations(true);
        self.clear_lazy_pose_arm();
        self.reset_pose_to_full_quiet();
        self.has_base_stream = false;
        self.last_composited_frame_id = None;
        self.last_target_stamped_frame_id = None;
        self.glyph_pages = 0;
        self.gauge.set(0);
    }

    /// Prunes retired layer/target generation entries that are neither live nor tracked on the
    /// fallback path while advancing `layer_gen_floor` / `target_gen_floor` past every pruned
    /// generation so re-inserted IDs never collide with stale `PresentedFrame` history entries.
    pub(super) fn prune_retired_generations(&mut self, force: bool) {
        let live_layers = self.committed.len() + self.last_fallback_poses.len();
        if force || self.layer_gens.len() > live_layers.saturating_add(MAX_RETIRED_LAYER_GENS) {
            let committed = &self.committed;
            let fallbacks = &self.last_fallback_poses;
            let floor = &mut self.layer_gen_floor;
            self.layer_gens.retain(|id, generation| {
                let keep = committed.contains_key(id) || fallbacks.contains_key(id);
                if !keep {
                    let next = generation.0.saturating_add(1).max(1);
                    if next > floor.0 {
                        *floor = TargetGeneration(next);
                    }
                }
                keep
            });
            let min_cap = (self.layer_gens.len() * 2).max(16);
            if self.layer_gens.capacity() > min_cap.saturating_mul(2).max(64) {
                self.layer_gens.shrink_to(min_cap);
            }
        }

        let live_target_count: usize = self.committed.values().map(|m| m.hit_regions.len()).sum();
        if force
            || self.target_gens.len() > live_target_count.saturating_add(MAX_RETIRED_TARGET_GENS)
        {
            let mut live_targets: FxHashSet<TargetId> =
                FxHashSet::with_capacity_and_hasher(live_target_count, Default::default());
            for meta in self.committed.values() {
                for r in meta.hit_regions.iter() {
                    live_targets.insert(r.target);
                }
            }
            for content in &self.contents {
                for t in &content.targets {
                    live_targets.insert(t.target);
                }
            }
            let floor = &mut self.target_gen_floor;
            self.target_gens.retain(|id, generation| {
                let keep = live_targets.contains(id);
                if !keep {
                    let next = generation.0.saturating_add(1).max(1);
                    if next > floor.0 {
                        *floor = TargetGeneration(next);
                    }
                }
                keep
            });
            let min_cap = (self.target_gens.len() * 2).max(64);
            if self.target_gens.capacity() > min_cap.saturating_mul(2).max(256) {
                self.target_gens.shrink_to(min_cap);
            }
        }
    }

    #[doc(hidden)]
    #[inline]
    pub fn gen_table_lens(&self) -> (usize, usize) {
        (self.layer_gens.len(), self.target_gens.len())
    }

    pub(super) fn shutdown_executor_only(&mut self) {
        match &mut self.executor {
            Executor::Inline(p) => p.shutdown(),
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded(t) => t.shutdown(),
        }
    }

    /// Approximate Rust heap bytes held directly by this bridge.
    pub fn approx_heap_bytes(&self) -> usize {
        let contents: usize = self
            .contents
            .iter()
            .map(RetainedLayerContent::approx_heap_bytes)
            .sum();
        let prev: usize = self
            .prev_contents
            .values()
            .map(RetainedLayerContent::approx_heap_bytes)
            .sum();
        let base = self.base_instances.capacity() * core::mem::size_of::<Instance>()
            + self
                .base_marks
                .as_ref()
                .map_or(0, |m| m.capacity() * core::mem::size_of::<u32>());
        let aux = self.base_surface_offsets.capacity() * 4
            + self.base_shader_offsets.capacity() * 4
            + self.base_mask_offsets.capacity() * 4
            + self.spliced_captures.capacity()
                * core::mem::size_of::<(usize, usize, usize, usize)>()
            + self.pending_present.capacity() * core::mem::size_of::<PendingHostFrame>()
            + self.layer_gens.capacity()
                * core::mem::size_of::<(RetainedLayerId, TargetGeneration)>()
            + self.target_gens.capacity() * core::mem::size_of::<(TargetId, TargetGeneration)>();
        contents + prev + base + aux
    }

    pub(super) fn update_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let bytes = self.approx_heap_bytes();
            self.gauge.set(bytes);
        }
    }

    /// Current wall clock seconds relative to `epoch` when not running under a virtual clock.
    #[inline]
    pub fn wall_now_s(&self) -> f64 {
        now().saturating_duration_since(self.epoch).as_secs_f64()
    }
}
