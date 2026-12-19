//! Base-stream composition, host scanout feedback correlation, `PresentedFrame` hit-testing,
//! feedback draining, and rest/shutdown teardown for [`PresentBridge`].

use std::sync::Arc;

use rune_motion::{NodeId, Vec2};
use rune_paint::Instance;

use super::latch::used;
use super::{Executor, FallbackPose, PresentBridge, SelectedTargets};
use crate::composite::{
    composite_presented_instances_with_captures, splice_presented_overlay_hits_with_scratch,
};
use crate::content::{RetainedLayerContent, RetainedLayerSpec};
use crate::feedback::PresenterFeedback;
use crate::frame::{FrameStatus, FrameTiming, PresentCadenceStats, PresentedFrame};
use crate::query::{
    HitOutcome, HitQuery, HitRejectReason, HitTimestampTrust, PointerQueryKind,
};
use crate::types::{CompositingMode, FrameId, ResourceFence, RetainedLayerId};

macro_rules! dispatch_exec {
    ($exec:expr, $p:ident => $body:expr) => {
        dispatch_exec!($exec, $p => $body, $p => $body)
    };
    ($exec:expr, $p:ident => $inline:expr, $t:ident => $threaded:expr) => {
        match $exec {
            Executor::Inline($p) => $inline,
            #[cfg(not(target_arch = "wasm32"))]
            Executor::Threaded($t) => $threaded,
        }
    };
}

mod feedback;
mod teardown;

/// Compact 128-bit + length fingerprint of the saved non-retained base stream and splice slots.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct BaseStreamFingerprint {
    hash_a: u64,
    hash_b: u64,
    inst_len: usize,
    marks_len: Option<usize>,
    overlay_len: usize,
    surface_len: usize,
    shader_len: usize,
    mask_len: usize,
    contents_len: usize,
}

#[inline]
fn mix_u64(hash_a: &mut u64, hash_b: &mut u64, v: u64) {
    *hash_a ^= v;
    *hash_a = hash_a.wrapping_mul(0x1000_0000_01b3);
    *hash_b = hash_b
        .rotate_left(13)
        .wrapping_add(v.wrapping_mul(0x9e37_79b9_7f4a_7c15))
        ^ (*hash_a >> 17);
}

#[inline]
pub(crate) fn mix_bytes(hash_a: &mut u64, hash_b: &mut u64, bytes: &[u8]) {
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        let w = u64::from_ne_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        mix_u64(hash_a, hash_b, w);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        mix_u64(hash_a, hash_b, u64::from_ne_bytes(tail));
    }
    mix_u64(hash_a, hash_b, bytes.len() as u64);
}

impl PresentBridge {
    /// Computes the live pose to preserve when `spec.id` falls back to standard paint.
    #[inline]
    pub fn fallback_pose_for(&self, spec: &RetainedLayerSpec) -> FallbackPose {
        if !used() {
            return FallbackPose {
                translation: Vec2::ZERO,
                opacity: 1.0,
                scroll_delta: Vec2::ZERO,
                force_isolated: false,
                has_active_motion: false,
            };
        }
        self.fallback_pose_for_cold(spec)
    }

    #[cold]
    #[inline(never)]
    fn fallback_pose_for_cold(&self, spec: &RetainedLayerSpec) -> FallbackPose {
        let base_scroll = self
            .content_for(spec.id)
            .or_else(|| self.prev_contents.get(&spec.id))
            .map_or_else(
                || spec.scroll.map_or(Vec2::ZERO, |sc| sc.initial_offset),
                |c| c.base_scroll_offset,
            );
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
                has_active_motion: sample.has_active_motion,
            };
        }
        let scroll_delta = self
            .last_fallback_poses
            .get(&spec.id)
            .map_or(Vec2::ZERO, |prev| prev.scroll_delta);
        FallbackPose {
            translation: spec.translation,
            opacity: spec.opacity,
            scroll_delta,
            force_isolated: spec.force_isolated || spec.opacity < 1.0 - 1e-4,
            has_active_motion: false,
        }
    }

    pub(super) fn compute_base_fingerprint(&self) -> BaseStreamFingerprint {
        let (mut ha, mut hb) = (0xcbf2_9ce4_8422_2325_u64, 0x517c_c1b7_2722_0a95_u64);
        mix_bytes(&mut ha, &mut hb, bytemuck::cast_slice::<Instance, u8>(&self.base_instances));
        mix_u64(&mut ha, &mut hb, 0x1111_1111_1111_1111);
        if let Some(marks) = self.base_marks.as_deref() {
            for &m in marks {
                mix_u64(&mut ha, &mut hb, u64::from(m));
            }
        }
        mix_u64(&mut ha, &mut hb, 0x2222_2222_2222_2222);
        for r in &self.base_overlay_hits {
            let lo = u64::from(r[0].to_bits()) | (u64::from(r[1].to_bits()) << 32);
            let hi = u64::from(r[2].to_bits()) | (u64::from(r[3].to_bits()) << 32);
            mix_u64(&mut ha, &mut hb, lo);
            mix_u64(&mut ha, &mut hb, hi);
        }
        mix_u64(&mut ha, &mut hb, 0x3333_3333_3333_3333);
        for &v in &self.base_surface_offsets {
            mix_u64(&mut ha, &mut hb, u64::from(v));
        }
        mix_u64(&mut ha, &mut hb, 0x4444_4444_4444_4444);
        for &v in &self.base_shader_offsets {
            mix_u64(&mut ha, &mut hb, u64::from(v));
        }
        mix_u64(&mut ha, &mut hb, 0x5555_5555_5555_5555);
        for &v in &self.base_mask_offsets {
            mix_u64(&mut ha, &mut hb, u64::from(v));
        }
        mix_u64(&mut ha, &mut hb, 0x6666_6666_6666_6666);
        for c in &self.contents {
            mix_u64(&mut ha, &mut hb, c.layer_id.0);
            mix_u64(&mut ha, &mut hb, c.key.0);
            mix_u64(&mut ha, &mut hb, c.z_slot as u64);
            mix_u64(&mut ha, &mut hb, c.surface_slot as u64);
            mix_u64(&mut ha, &mut hb, c.overlay_slot as u64);
            mix_u64(&mut ha, &mut hb, c.content_hash);
            mix_u64(&mut ha, &mut hb, u64::from(c.stationary_targets.count));
            for &[s, e] in &c.stationary_targets.overlay
                [..(c.stationary_targets.count as usize).min(crate::pose::POSE_MAX_STATIONARY_SPANS)]
            {
                mix_u64(&mut ha, &mut hb, u64::from(s) | (u64::from(e) << 32));
            }
            mix_u64(&mut ha, &mut hb, c.overlay_local_rects.len() as u64);
            for r in &c.overlay_local_rects {
                let lo = u64::from(r.x.to_bits()) | (u64::from(r.y.to_bits()) << 32);
                let hi = u64::from(r.w.to_bits()) | (u64::from(r.h.to_bits()) << 32);
                mix_u64(&mut ha, &mut hb, lo);
                mix_u64(&mut ha, &mut hb, hi);
            }
        }
        BaseStreamFingerprint {
            hash_a: ha,
            hash_b: hb,
            inst_len: self.base_instances.len(),
            marks_len: self.base_marks.as_ref().map(Vec::len),
            overlay_len: self.base_overlay_hits.len(),
            surface_len: self.base_surface_offsets.len(),
            shader_len: self.base_shader_offsets.len(),
            mask_len: self.base_mask_offsets.len(),
            contents_len: self.contents.len(),
        }
    }

    /// Saves the non-retained base streams and composites `frame` into `instances` (+ `marks` +
    /// live `.hit()` `overlay_hits`).
    #[allow(clippy::too_many_arguments)]
    #[inline]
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
        if !used() {
            return;
        }
        self.save_base_and_composite_cold(
            frame,
            instances,
            marks,
            overlay_hits,
            track_marks,
            surface_offsets,
            shader_offsets,
            mask_offsets,
        );
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    fn save_base_and_composite_cold(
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
        let was_has_base_stream = self.has_base_stream;
        let prev_fp = if was_has_base_stream {
            self.saved_base_fingerprint
                .take()
                .or_else(|| Some(self.compute_base_fingerprint()))
        } else {
            self.prev_base_fingerprint.take()
        };
        let prev_marks_some = self.base_marks.is_some();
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

        let cur_fp = self.compute_base_fingerprint();
        self.saved_base_fingerprint = Some(cur_fp);
        let base_unchanged = !self.last_commit_had_ops && prev_fp == Some(cur_fp);
        let can_skip_splice = !was_has_base_stream
            && base_unchanged
            && self.saved_composited_valid
            && self.last_composited_frame_id == Some(frame.frame_id)
            && prev_marks_some == track_marks;
        if !can_skip_splice {
            self.composite_and_splice(frame, instances, marks, overlay_hits, track_marks);
        }
        self.saved_composited_lens = Some((
            instances.len(),
            track_marks.then_some(marks.len()),
            overlay_hits.len(),
        ));
        self.saved_composited_valid = true;
        if !base_unchanged {
            self.base_stream_rev = self.base_stream_rev.wrapping_add(1);
            self.note_rearm_commit_advanced();
        }
        self.update_gauge();
    }

    /// Re-composites `frame` straight from the saved `base_instances` and retained `Arc<Vec<Instance>>`
    /// slices without running `view()`, layout, or `build()`.
    #[inline]
    pub fn recomposite_from_base(
        &mut self,
        frame: &PresentedFrame,
        instances: &mut Vec<Instance>,
        marks: &mut Vec<u32>,
        overlay_hits: &mut Vec<[f32; 4]>,
        track_marks: bool,
    ) -> bool {
        used()
            && self.recomposite_from_base_cold(
                frame,
                instances,
                marks,
                overlay_hits,
                track_marks,
            )
    }

    #[cold]
    #[inline(never)]
    fn recomposite_from_base_cold(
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
        self.composite_and_splice(frame, instances, marks, overlay_hits, track_marks);
        self.saved_composited_lens = Some((
            instances.len(),
            track_marks.then_some(marks.len()),
            overlay_hits.len(),
        ));
        self.saved_composited_valid =
            self.saved_base_fingerprint.is_some() && self.base_marks.is_some() == track_marks;
        true
    }

    fn composite_and_splice(
        &mut self,
        frame: &PresentedFrame,
        instances: &mut Vec<Instance>,
        marks: &mut Vec<u32>,
        overlay_hits: &mut Vec<[f32; 4]>,
        track_marks: bool,
    ) {
        composite_presented_instances_with_captures(
            &self.base_instances,
            self.base_marks.as_deref(),
            frame,
            &self.contents,
            instances,
            track_marks.then_some(marks),
            &mut self.shifts,
            Some(&mut self.spliced_captures),
            &mut self.capture_pool.scratch_composite_plan,
            &mut self.capture_pool.scratch_content_index,
        );
        splice_presented_overlay_hits_with_scratch(
            &self.base_overlay_hits,
            frame,
            &self.contents,
            overlay_hits,
            &mut self.capture_pool.scratch_composite_plan,
            &mut self.capture_pool.scratch_content_index,
        );
        self.last_composited_frame_id = Some(frame.frame_id);
    }

    #[inline]
    pub fn last_composited_frame_id(&self) -> Option<FrameId> {
        if !used() {
            return None;
        }
        self.last_composited_frame_id
    }

    /// Applies `.confirmed_only()` to `query` while [`Self::uses_confirmed_only_hits`] is `true`.
    #[inline]
    pub fn effective_hit_query(&self, query: &HitQuery) -> HitQuery {
        if used() && self.uses_confirmed_only_hits() {
            query.confirmed_only()
        } else {
            *query
        }
    }

    /// Selects the exact eligible [`PresentedFrame`] shown at `query.event_time_s` together with
    /// its timestamp trust and live [`TargetRegistry`].
    #[inline]
    pub fn select_frame_for_query(
        &self,
        query: &HitQuery,
    ) -> Result<(Arc<PresentedFrame>, HitTimestampTrust, SelectedTargets<'_>), HitRejectReason>
    {
        if !used() {
            return Err(HitRejectReason::NoPresentedFrame);
        }
        self.select_frame_for_query_cold(query)
    }

    #[cold]
    #[inline(never)]
    fn select_frame_for_query_cold(
        &self,
        query: &HitQuery,
    ) -> Result<(Arc<PresentedFrame>, HitTimestampTrust, SelectedTargets<'_>), HitRejectReason>
    {
        let effective = self.effective_hit_query(query);
        let query = &effective;
        dispatch_exec!(
            &self.executor,
            p => p.select_frame_for_query(query)
                .map(|(f, tr, tg)| (f, tr, SelectedTargets::Borrowed(tg))),
            t => t.select_frame_for_query(query)
                .map(|(f, tr, tg)| (f, tr, SelectedTargets::Shared(tg)))
        )
    }

    /// Returns `true` when any higher-z normal UI / overlay occluder rect blocks `point` over `id`.
    #[inline]
    pub fn is_occluded_by_overlay(&self, id: RetainedLayerId, point: Vec2) -> bool {
        used()
            && self
                .content_for(id)
                .is_some_and(|c| c.is_occluded_at(point))
    }

    /// Resolves a pointer query against the exact [`PresentedFrame`] shown at `query.event_time_s`,
    /// yielding whenever a higher-z normal UI element / popover / modal in `overlay_occluders`
    /// covers `query.point` above the hit retained layer.
    #[inline]
    pub fn hit_test_presented(&self, query: &HitQuery) -> HitOutcome {
        if !used() {
            return HitOutcome::Rejected(HitRejectReason::NoPresentedFrame);
        }
        self.hit_test_presented_cold(query)
    }

    #[cold]
    #[inline(never)]
    fn hit_test_presented_cold(&self, query: &HitQuery) -> HitOutcome {
        if matches!(query.kind, PointerQueryKind::CapturedMove { .. }) {
            let effective = self.effective_hit_query(query);
            return dispatch_exec!(&self.executor, p => p.hit_test(&effective));
        }
        let (frame, trust, targets) = match self.select_frame_for_query_cold(query) {
            Ok(v) => v,
            Err(reason) => return HitOutcome::Rejected(reason),
        };
        crate::hit::select::hit_test_frame_entries(
            &frame,
            trust,
            query,
            targets.as_ref(),
            |layer, pt| self.is_occluded_by_overlay(layer, pt),
        )
    }

    /// Returns the captured [`RetainedLayerContent`] owning `id`, if any.
    #[inline]
    pub fn content_for(&self, id: RetainedLayerId) -> Option<&RetainedLayerContent> {
        if !used() {
            return None;
        }
        self.contents.iter().find(|c| c.layer_id == id)
    }

    /// Returns the captured [`RetainedLayerContent`] directly referencing `node_id`, if any.
    #[inline]
    pub fn content_for_node(&self, node_id: NodeId) -> Option<&RetainedLayerContent> {
        if !used() {
            return None;
        }
        self.content_for_node_cold(node_id)
    }

    #[cold]
    #[inline(never)]
    fn content_for_node_cold(&self, node_id: NodeId) -> Option<&RetainedLayerContent> {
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
    #[inline]
    pub fn presented_content_pose(
        &self,
        content: &RetainedLayerContent,
        event_time_s: f64,
    ) -> Option<(Vec2, Vec2, [f32; 4])> {
        if !used() {
            return None;
        }
        self.presented_content_pose_cold(content, event_time_s)
    }

    #[cold]
    #[inline(never)]
    fn presented_content_pose_cold(
        &self,
        content: &RetainedLayerContent,
        event_time_s: f64,
    ) -> Option<(Vec2, Vec2, [f32; 4])> {
        let confirmed_only = self.uses_confirmed_only_hits();
        let query = if confirmed_only {
            HitQuery::hover(Vec2::ZERO, event_time_s).confirmed_only()
        } else {
            HitQuery::hover(Vec2::ZERO, event_time_s)
        };
        let frame = self
            .select_frame_for_query_cold(&query)
            .map(|(f, _, _)| f)
            .ok()
            .or_else(|| (!confirmed_only).then(|| self.latest_frame_cold()).flatten())?;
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
    #[inline]
    pub fn presented_node_offset(&self, node_id: NodeId, event_time_s: f64) -> Option<Vec2> {
        if !used() {
            return None;
        }
        self.presented_node_offset_cold(node_id, event_time_s)
    }

    #[cold]
    #[inline(never)]
    fn presented_node_offset_cold(&self, node_id: NodeId, event_time_s: f64) -> Option<Vec2> {
        let content = self.content_for_node_cold(node_id)?;
        let (content_delta, root_translation, _) =
            self.presented_content_pose_cold(content, event_time_s)?;
        if content.root_node == node_id && content.painted_coverage.fixed_viewport_box {
            Some(root_translation)
        } else {
            Some(content_delta)
        }
    }

    #[inline]
    pub fn latest_frame(&self) -> Option<Arc<PresentedFrame>> {
        if !used() {
            return None;
        }
        self.latest_frame_cold()
    }

    #[cold]
    #[inline(never)]
    fn latest_frame_cold(&self) -> Option<Arc<PresentedFrame>> {
        dispatch_exec!(&self.executor, p => p.latest_frame())
    }

    #[inline]
    pub fn frame(&self, frame_id: FrameId) -> Option<Arc<PresentedFrame>> {
        if !used() {
            return None;
        }
        self.frame_cold(frame_id)
    }

    #[cold]
    #[inline(never)]
    fn frame_cold(&self, frame_id: FrameId) -> Option<Arc<PresentedFrame>> {
        dispatch_exec!(&self.executor, p => p.frame(frame_id))
    }

    #[inline]
    pub fn frame_status(&self, frame_id: FrameId) -> Option<FrameStatus> {
        if !used() {
            return None;
        }
        self.frame_status_cold(frame_id)
    }

    #[cold]
    #[inline(never)]
    fn frame_status_cold(&self, frame_id: FrameId) -> Option<FrameStatus> {
        dispatch_exec!(&self.executor, p => p.frame_status(frame_id))
    }

    #[inline]
    pub fn frame_timing(&self, frame_id: FrameId) -> Option<FrameTiming> {
        if !used() {
            return None;
        }
        self.frame_timing_cold(frame_id)
    }

    #[cold]
    #[inline(never)]
    fn frame_timing_cold(&self, frame_id: FrameId) -> Option<FrameTiming> {
        dispatch_exec!(&self.executor, p => p.frame_timing(frame_id))
    }

    #[inline]
    pub fn history_evictions(&self) -> u64 {
        if !used() {
            return 0;
        }
        self.history_evictions_cold()
    }

    #[cold]
    #[inline(never)]
    fn history_evictions_cold(&self) -> u64 {
        dispatch_exec!(&self.executor, p => p.history_evictions())
    }

    #[inline]
    pub fn stats(&self) -> PresentCadenceStats {
        if !used() {
            return PresentCadenceStats::default();
        }
        self.stats_cold()
    }

    #[cold]
    #[inline(never)]
    fn stats_cold(&self) -> PresentCadenceStats {
        dispatch_exec!(&self.executor, p => p.stats().clone(), t => t.stats())
    }

    #[inline]
    pub fn has_fence_backpressure(&self) -> bool {
        used() && self.has_fence_backpressure_cold()
    }

    #[cold]
    #[inline(never)]
    fn has_fence_backpressure_cold(&self) -> bool {
        dispatch_exec!(&self.executor, p => p.has_fence_backpressure())
    }

    #[inline]
    pub fn drain_feedback(&mut self) -> Vec<PresenterFeedback> {
        if !used() {
            return Vec::new();
        }
        self.drain_feedback_cold()
    }

    #[cold]
    #[inline(never)]
    fn drain_feedback_cold(&mut self) -> Vec<PresenterFeedback> {
        let mut out: Vec<PresenterFeedback> = self.local_feedback.drain(..).collect();
        if self.local_feedback.capacity() > 64 {
            self.local_feedback.shrink_to(16);
        }
        out.extend(dispatch_exec!(&mut self.executor, p => p.drain_feedback()));
        out
    }

    #[inline]
    pub fn drain_released_fences(&mut self) -> Vec<ResourceFence> {
        if !used() {
            return Vec::new();
        }
        self.drain_released_fences_cold()
    }

    #[cold]
    #[inline(never)]
    fn drain_released_fences_cold(&mut self) -> Vec<ResourceFence> {
        dispatch_exec!(&mut self.executor, p => p.drain_released_fences())
    }

    #[inline]
    pub fn drain_released_fences_batch(&mut self, max_count: usize) -> Vec<ResourceFence> {
        if !used() {
            return Vec::new();
        }
        self.drain_released_fences_batch_cold(max_count)
    }

    #[cold]
    #[inline(never)]
    fn drain_released_fences_batch_cold(&mut self, max_count: usize) -> Vec<ResourceFence> {
        dispatch_exec!(&mut self.executor, p => p.drain_released_fences_batch(max_count))
    }
}
