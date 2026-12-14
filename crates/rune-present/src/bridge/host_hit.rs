//! Base-stream composition, host scanout feedback correlation, `PresentedFrame` hit-testing,
//! feedback draining, and rest/shutdown teardown for [`PresentBridge`].

use std::sync::Arc;

use rune_motion::{NodeId, Vec2};
use rune_paint::Instance;

use super::{Executor, FallbackPose, PresentBridge, SelectedTargets};
use crate::composite::{
    composite_presented_instances_with_captures, splice_presented_overlay_hits,
};
use crate::content::{RetainedLayerContent, RetainedLayerSpec};
use crate::feedback::PresenterFeedback;
use crate::frame::{FrameStatus, FrameTiming, PresentCadenceStats, PresentedFrame};
use crate::query::{
    HitOutcome, HitQuery, HitRejectReason, HitResult, HitStalenessPolicy, HitTimestampTrust,
    PointerQueryKind,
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

#[inline]
fn replace_u32_and_eq(dst: &mut Vec<u32>, src: impl Iterator<Item = u32>) -> bool {
    let prev_len = dst.len();
    let mut idx = 0usize;
    let mut same = true;
    for v in src {
        if idx < prev_len {
            if dst[idx] != v {
                dst[idx] = v;
                same = false;
            }
        } else {
            dst.push(v);
            same = false;
        }
        idx += 1;
    }
    if idx < prev_len {
        dst.truncate(idx);
        same = false;
    }
    same
}

impl PresentBridge {
    /// Computes the live pose to preserve when `spec.id` falls back to standard paint.
    pub fn fallback_pose_for(&self, spec: &RetainedLayerSpec) -> FallbackPose {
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
        let mut base_unchanged = self.has_base_stream
            && !self.last_commit_had_ops
            && crate::content::instances_bytes_eq(&self.base_instances, instances)
            && self.base_overlay_hits.len() == overlay_hits.len()
            && self
                .base_overlay_hits
                .iter()
                .zip(overlay_hits.iter())
                .all(|(a, b)| {
                    a[0].to_bits() == b[0].to_bits()
                        && a[1].to_bits() == b[1].to_bits()
                        && a[2].to_bits() == b[2].to_bits()
                        && a[3].to_bits() == b[3].to_bits()
                })
            && if track_marks {
                self.base_marks.as_deref() == Some(marks.as_slice())
            } else {
                self.base_marks.is_none()
            };
        core::mem::swap(&mut self.base_instances, instances);
        core::mem::swap(&mut self.base_overlay_hits, overlay_hits);
        self.has_base_stream = true;
        if track_marks {
            let slot = self.base_marks.get_or_insert_with(Vec::new);
            core::mem::swap(slot, marks);
        } else {
            self.base_marks = None;
        }
        base_unchanged &= replace_u32_and_eq(&mut self.base_surface_offsets, surface_offsets);
        base_unchanged &= replace_u32_and_eq(&mut self.base_shader_offsets, shader_offsets);
        base_unchanged &= replace_u32_and_eq(&mut self.base_mask_offsets, mask_offsets);

        self.composite_and_splice(frame, instances, marks, overlay_hits, track_marks);
        if !base_unchanged {
            self.base_stream_rev = self.base_stream_rev.wrapping_add(1);
            self.note_rearm_commit_advanced();
        }
        self.update_gauge();
    }

    /// Re-composites `frame` straight from the saved `base_instances` and retained `Arc<Vec<Instance>>`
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
        self.composite_and_splice(frame, instances, marks, overlay_hits, track_marks);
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
        );
        splice_presented_overlay_hits(&self.base_overlay_hits, frame, &self.contents, overlay_hits);
        self.last_composited_frame_id = Some(frame.frame_id);
    }

    #[inline]
    pub fn last_composited_frame_id(&self) -> Option<FrameId> {
        self.last_composited_frame_id
    }

    /// Selects the exact eligible [`PresentedFrame`] shown at `query.event_time_s` together with
    /// its timestamp trust and live [`TargetRegistry`].
    pub fn select_frame_for_query(
        &self,
        query: &HitQuery,
    ) -> Result<(Arc<PresentedFrame>, HitTimestampTrust, SelectedTargets<'_>), HitRejectReason>
    {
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
        self.content_for(id)
            .is_some_and(|c| c.is_occluded_at(point))
    }

    /// Resolves a pointer query against the exact [`PresentedFrame`] shown at `query.event_time_s`,
    /// yielding whenever a higher-z normal UI element / popover / modal in `overlay_occluders`
    /// covers `query.point` above the hit retained layer.
    pub fn hit_test_presented(&self, query: &HitQuery) -> HitOutcome {
        if matches!(query.kind, PointerQueryKind::CapturedMove { .. }) {
            return dispatch_exec!(&self.executor, p => p.hit_test(query));
        }
        let (frame, trust, targets) = match self.select_frame_for_query(query) {
            Ok(v) => v,
            Err(reason) => return HitOutcome::Rejected(reason),
        };
        let targets = targets.as_ref();
        let check_stale = query.staleness == HitStalenessPolicy::RejectStaleTargets;
        if check_stale
            && let Some((target, expected)) = query.expected_target
            && let Err(reason) = targets.check_target(target, expected)
        {
            return HitOutcome::Rejected(reason);
        }
        for entry in &frame.hit_order {
            if !entry.clipped_rect.contains(query.point)
                || self.is_occluded_by_overlay(entry.layer, query.point)
            {
                continue;
            }
            if check_stale
                && let Err(reason) = targets
                    .check_layer(entry.layer, entry.layer_generation)
                    .and_then(|()| targets.check_target(entry.target, entry.target_generation))
            {
                return HitOutcome::Rejected(reason);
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
        dispatch_exec!(&self.executor, p => p.latest_frame())
    }

    #[inline]
    pub fn frame_status(&self, frame_id: FrameId) -> Option<FrameStatus> {
        dispatch_exec!(&self.executor, p => p.frame_status(frame_id))
    }

    #[inline]
    pub fn frame_timing(&self, frame_id: FrameId) -> Option<FrameTiming> {
        dispatch_exec!(&self.executor, p => p.frame_timing(frame_id))
    }

    pub fn stats(&self) -> PresentCadenceStats {
        dispatch_exec!(&self.executor, p => p.stats().clone(), t => t.stats())
    }

    #[inline]
    pub fn has_fence_backpressure(&self) -> bool {
        dispatch_exec!(&self.executor, p => p.has_fence_backpressure())
    }

    pub fn drain_feedback(&mut self) -> Vec<PresenterFeedback> {
        let mut out: Vec<PresenterFeedback> = self.local_feedback.drain(..).collect();
        if self.local_feedback.capacity() > 64 {
            self.local_feedback.shrink_to(16);
        }
        out.extend(dispatch_exec!(&mut self.executor, p => p.drain_feedback()));
        out
    }

    pub fn drain_released_fences(&mut self) -> Vec<ResourceFence> {
        dispatch_exec!(&mut self.executor, p => p.drain_released_fences())
    }

    pub fn drain_released_fences_batch(&mut self, max_count: usize) -> Vec<ResourceFence> {
        dispatch_exec!(&mut self.executor, p => p.drain_released_fences_batch(max_count))
    }
}
