//! GPU pose-only fast-path state, latching, submission lifecycle, and telemetry methods on
//! [`PresentBridge`].

use rune_motion::{NodeId, Vec2};

use super::{OpenRetainedCapture, PresentBridge};
use crate::composite::sample_outer_clip_px;
use crate::frame::PresentedFrame;
use crate::geom::PresentRect;
use crate::pose::{
    ArmedPoseLayer, ArmedScrollChrome, EvaluatedScrollChrome, POSE_AXIS_X, POSE_AXIS_Y,
    POSE_MAX_ARMED_LAYERS, POSE_MAX_CHROME_QUADS, PoseChromeQuad, PoseFastPathEffect,
    PoseFastPathEvent, PoseFastPathState, PoseFrameInput, PosePlan, PoseRejectReason, PoseSubmit,
    PoseTelemetry, compute_pose_projection, outer_clip_to_integer_scissor, step_pose_fast_path,
};
use crate::query::HitQuery;
use crate::types::{CompositingMode, FrameId, sanitize_scale};
use crate::virtual_window::POSE_MAX_REARM_COMMITS;

/// Explicit bounded lazy/same-gesture arming request state machine on [`PresentBridge`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum LazyPoseArmRequest {
    #[default]
    Idle,
    Pending {
        remaining_commits: u8,
        requested_at_rev: u64,
    },
}

impl OpenRetainedCapture {
    /// Narrows `proven_interval` strictly away from an omitted/unpainted device-pixel rectangle
    /// `[x0, y0, x1, y1]` (already intersected with the node's authored inner clip).
    pub fn note_unpainted_px(&mut self, rect_px: [f32; 4]) {
        if self.spec.scroll.is_none()
            || !(rect_px[2] > rect_px[0] && rect_px[3] > rect_px[1])
            || !rect_px.iter().all(|v| v.is_finite())
        {
            return;
        }
        let s = sanitize_scale(self.dpi_scale);
        let lx0 = rect_px[0] / s - self.base_bounds.x + self.baked_scroll_offset.x;
        let ly0 = rect_px[1] / s - self.base_bounds.y + self.baked_scroll_offset.y;
        let lx1 = rect_px[2] / s - self.base_bounds.x + self.baked_scroll_offset.x;
        let ly1 = rect_px[3] / s - self.base_bounds.y + self.baked_scroll_offset.y;
        self.note_unpainted_local([lx0, ly0, lx1, ly1]);
    }

    /// Narrows `proven_interval` strictly away from a content-local unpainted rectangle
    /// `[lx0, ly0, lx1, ly1]` (logical points).
    pub fn note_unpainted_local(&mut self, local: [f32; 4]) {
        let [lx0, ly0, lx1, ly1] = local;
        if self.spec.scroll.is_none()
            || !(lx1 > lx0 && ly1 > ly0)
            || !local.iter().all(|v| v.is_finite())
        {
            return;
        }
        let scrolls_x = (self.scroll_axes_mask & POSE_AXIS_X) != 0;
        let scrolls_y = (self.scroll_axes_mask & POSE_AXIS_Y) != 0;
        let vis_left = self.baked_scroll_offset.x;
        let vis_right = vis_left + self.base_bounds.w.max(0.0);
        let vis_top = self.baked_scroll_offset.y;
        let vis_bottom = vis_top + self.base_bounds.h.max(0.0);

        let x_lo = if scrolls_x {
            self.proven_interval.min_x.min(vis_left)
        } else {
            vis_left
        };
        let x_hi = if scrolls_x {
            self.proven_interval.max_x.max(vis_right)
        } else {
            vis_right
        };
        let y_lo = if scrolls_y {
            self.proven_interval.min_y.min(vis_top)
        } else {
            vis_top
        };
        let y_hi = if scrolls_y {
            self.proven_interval.max_y.max(vis_bottom)
        } else {
            vis_bottom
        };

        if scrolls_y && lx1 > x_lo && lx0 < x_hi {
            self.culled_any = true;
            if (ly0 <= vis_top && ly1 >= vis_bottom) || (ly0 >= vis_top && ly1 <= vis_bottom) {
                self.proven_interval.max_y = self.proven_interval.min_y;
            } else if ly0 >= vis_top && ly0 < self.proven_interval.max_y {
                self.proven_interval.max_y = ly0.max(self.proven_interval.min_y);
            } else if ly0 < vis_top && ly1 <= vis_bottom && ly1 > self.proven_interval.min_y {
                self.proven_interval.min_y = ly1.min(self.proven_interval.max_y);
            }
        }
        if scrolls_x && ly1 > y_lo && ly0 < y_hi {
            self.culled_any = true;
            if (lx0 <= vis_left && lx1 >= vis_right) || (lx0 >= vis_left && lx1 <= vis_right) {
                self.proven_interval.max_x = self.proven_interval.min_x;
            } else if lx0 >= vis_left && lx0 < self.proven_interval.max_x {
                self.proven_interval.max_x = lx0.max(self.proven_interval.min_x);
            } else if lx0 < vis_left && lx1 <= vis_right && lx1 > self.proven_interval.min_x {
                self.proven_interval.min_x = lx1.min(self.proven_interval.max_x);
            }
        }
    }
}

impl PresentBridge {
    /// Current explicit pose fast-path state (`Full`, `Armed`, `PosePending`, or `Reconcile`).
    #[inline]
    pub fn pose_state(&self) -> &PoseFastPathState {
        &self.pose_state
    }

    /// Admission and exact rejection-reason telemetry counters for the GPU pose-only fast path.
    #[inline]
    pub fn pose_telemetry(&self) -> PoseTelemetry {
        self.pose_telemetry
    }

    /// Returns the armed layer metadata when currently in [`PoseFastPathState::Armed`].
    #[inline]
    pub fn armed_pose_layer(&self) -> Option<&ArmedPoseLayer> {
        self.pose_state.armed()
    }

    /// Returns the currently pending [`PosePlan`] latched for this frame, if any.
    #[inline]
    pub fn pending_pose_plan(&self) -> Option<PosePlan> {
        self.pose_state.pending_plan()
    }

    /// Monotonic counter incremented every time a normal commit replaces `base_instances`.
    #[inline]
    pub fn base_stream_rev(&self) -> u64 {
        self.base_stream_rev
    }

    /// Returns `true` when host arming was already attempted for the current `base_stream_rev`.
    #[inline]
    pub fn already_attempted_arm_for_current_rev(&self) -> bool {
        self.base_stream_rev == 0 || self.last_arm_attempted_rev == self.base_stream_rev
    }

    /// Requests lazy GPU pose arming on the next commit because an actual wheel/trackpad scroll
    /// gesture targeted an eligible unarmed retained viewport.
    #[inline]
    pub fn request_lazy_pose_arm(&mut self) {
        self.lazy_pose_arm = LazyPoseArmRequest::Pending {
            remaining_commits: POSE_MAX_REARM_COMMITS,
            requested_at_rev: self.base_stream_rev,
        };
    }

    /// Carries a bounded same-gesture re-arm request across up to [`POSE_MAX_REARM_COMMITS`]
    /// full/refill commits after an in-gesture painted-coverage or virtual-window handoff.
    #[inline]
    pub fn request_same_gesture_rearm(&mut self) {
        self.request_lazy_pose_arm();
    }

    /// Clears any pending lazy or same-gesture pose arming request.
    #[inline]
    pub fn clear_lazy_pose_arm(&mut self) {
        self.lazy_pose_arm = LazyPoseArmRequest::Idle;
    }

    /// Advances the bounded same-gesture re-arm budget by one committed base-stream revision.
    #[inline]
    pub(super) fn note_rearm_commit_advanced(&mut self) {
        if let LazyPoseArmRequest::Pending {
            remaining_commits,
            requested_at_rev,
        } = self.lazy_pose_arm
            && self.base_stream_rev != requested_at_rev.wrapping_add(1)
        {
            self.lazy_pose_arm = if remaining_commits > 1 {
                LazyPoseArmRequest::Pending {
                    remaining_commits: remaining_commits - 1,
                    requested_at_rev,
                }
            } else {
                LazyPoseArmRequest::Idle
            };
        }
    }

    /// Returns `true` when a wheel/trackpad scroll gesture has requested lazy GPU pose arming.
    #[inline]
    pub fn wants_lazy_pose_arm(&self) -> bool {
        matches!(
            self.lazy_pose_arm,
            LazyPoseArmRequest::Pending {
                remaining_commits,
                ..
            } if remaining_commits > 0
        )
    }

    /// Records that host arming succeeded/staged for the current `base_stream_rev`.
    #[inline]
    pub fn mark_arm_attempted_for_current_rev(&mut self) {
        self.last_arm_attempted_rev = self.base_stream_rev;
        self.lazy_pose_arm = LazyPoseArmRequest::Idle;
    }

    /// Records that `plan_arm_single_layer` deferred arming on the current `base_stream_rev`
    /// (e.g. while budgeted virtual overscan fill is still in flight) without dropping the
    /// bounded same-gesture re-arm request for subsequent refill commits.
    #[inline]
    pub fn note_arm_deferred_for_current_rev(&mut self) {
        self.last_arm_attempted_rev = self.base_stream_rev;
    }

    /// Consumes whether a completed pose-only scroll burst needs a trailing hover refresh.
    #[inline]
    pub fn take_pose_burst_hover_refresh(&mut self) -> bool {
        core::mem::take(&mut self.pose_burst_needs_hover_refresh)
    }

    /// Records one wheel frame evaluated against the pose-only fast path.
    #[inline]
    pub fn record_pose_wheel_frame(&mut self) {
        self.pose_telemetry.record_wheel_frame();
    }

    /// Records a pose-only rejection reason in telemetry.
    #[inline]
    pub fn record_pose_rejection(&mut self, reason: PoseRejectReason) {
        self.pose_telemetry.record_rejected(reason);
    }

    /// Marks whether a pose-eligible wheel delta arrived since the last frame.
    #[inline]
    pub fn set_pending_pose_wheel(&mut self, pending: bool) {
        self.pending_pose_wheel = pending;
    }

    /// Returns `true` when an armed layer is ready and either a pose-eligible wheel arrived or the
    /// presenter has a newer uncomposited/animating pose frame ready to draw.
    #[inline]
    pub fn can_take_pose_only_frame(&self) -> bool {
        matches!(self.pose_state, PoseFastPathState::Armed(_))
            && self.has_base_stream
            && self.contents.len() == POSE_MAX_ARMED_LAYERS
            && (self.pending_pose_wheel || self.has_uncomposited_frame() || self.is_animating())
    }

    /// Validates whether the current committed scene can arm the single-layer GPU pose-only fast
    /// path, returning the initial arming [`PosePlan`] and [`ArmedPoseLayer`] on success.
    pub fn plan_arm_single_layer(
        &self,
        frame: &PresentedFrame,
        target_size_px: [u32; 2],
        atlas_epoch: u64,
        binding_epoch: u64,
    ) -> Result<(ArmedPoseLayer, PosePlan), PoseRejectReason> {
        if self.contents.is_empty() || frame.layers.is_empty() {
            return Err(PoseRejectReason::NoArmedLayer);
        }
        if self.contents.len() > POSE_MAX_ARMED_LAYERS || frame.layers.len() > POSE_MAX_ARMED_LAYERS
        {
            return Err(PoseRejectReason::MultipleRetainedLayers);
        }
        let content = &self.contents[0];
        let sample = &frame.layers[0];
        if sample.id != content.layer_id {
            return Err(PoseRejectReason::GenerationMismatch);
        }
        if sample.compositing != CompositingMode::Direct {
            return Err(PoseRejectReason::NonDirectCompositing);
        }
        if !sample.is_visible() {
            return Err(PoseRejectReason::EmptyOrClippedOut);
        }
        if content.painted_coverage.fixed_viewport_box
            && (sample.snapped_translation.x != 0.0 || sample.snapped_translation.y != 0.0)
        {
            return Err(PoseRejectReason::NonDirectCompositing);
        }
        content
            .painted_coverage
            .validate_direct_pose(content.instances.len())?;
        if sample.populated_scroll.is_some()
            && !content
                .painted_coverage
                .covers_scroll_offset(sample.snapped_scroll_offset, sample.local_bounds.size())
        {
            return Err(PoseRejectReason::OutsidePaintedCoverage);
        }
        if let Some(cert) = &content.virtual_window {
            if !cert.validate_static(content.root_node, frame.viewport, frame.dpi_scale) {
                return Err(PoseRejectReason::GenerationMismatch);
            }
            let vp_size = sample.local_bounds.size();
            if !cert.admits_scroll_offset(
                f64::from(sample.scroll_offset.x),
                f64::from(sample.scroll_offset.y),
                vp_size,
            ) || !cert.admits_scroll_offset(
                f64::from(sample.snapped_scroll_offset.x),
                f64::from(sample.snapped_scroll_offset.y),
                vp_size,
            ) {
                return Err(PoseRejectReason::OutsidePaintedCoverage);
            }
        }
        let Some(outer_clip_px) = sample_outer_clip_px(sample, frame.viewport, frame.dpi_scale)
        else {
            return Err(PoseRejectReason::EmptyOrClippedOut);
        };
        let scissor_px = outer_clip_to_integer_scissor(outer_clip_px, target_size_px)?;
        let prefix_end = content.z_slot.min(self.base_instances.len());
        let retained_len = content.instances.len();
        let total = self.base_instances.len().saturating_add(retained_len);
        let (Ok(prefix_u32), Ok(retained_u32), Ok(total_u32)) = (
            u32::try_from(prefix_end),
            u32::try_from(retained_len),
            u32::try_from(total),
        ) else {
            return Err(PoseRejectReason::ResourceBudgetExceeded);
        };
        let (chrome, chrome_count) = match &content.scroll_chrome {
            Some(sc) => {
                if let Some(base_slot) = sc.base_thumb_slot {
                    let Some(actual) = self.base_instances.get(base_slot as usize) else {
                        return Err(PoseRejectReason::UnsupportedSubtree);
                    };
                    if sc
                        .thumb_template
                        .is_none_or(|t| bytemuck::bytes_of(&t) != bytemuck::bytes_of(actual))
                    {
                        return Err(PoseRejectReason::UnsupportedSubtree);
                    }
                }
                let (quads, count, _) = sc.build_pose_quads(
                    prefix_u32,
                    retained_u32,
                    total_u32,
                    sample.scroll_offset.y,
                )?;
                (quads, count)
            }
            None => ([PoseChromeQuad::default(); POSE_MAX_CHROME_QUADS], 0),
        };
        let projection = compute_pose_projection(sample, content, frame.dpi_scale);
        let armed = ArmedPoseLayer {
            layer_id: content.layer_id,
            layer_generation: sample.generation,
            root_node: content.root_node,
            content_key: content.key,
            scene_gen: frame.scene_gen,
            surface_gen: frame.surface_gen,
            device_gen: frame.device_gen,
            viewport: frame.viewport,
            dpi_scale: sanitize_scale(frame.dpi_scale),
            base_bounds: content.base_bounds,
            prefix_end: prefix_u32,
            retained_len: retained_u32,
            total_instances: total_u32,
            base_scroll_offset: content.base_scroll_offset,
            painted_coverage: content.painted_coverage,
            virtual_window: content.virtual_window,
            scroll_chrome: content.scroll_chrome,
            atlas_epoch,
            binding_epoch,
            last_frame_id: frame.frame_id,
            last_scroll_offset: sample.scroll_offset,
            last_translation: sample.snapped_translation,
        };
        let plan = PosePlan {
            encoded_frame_id: frame.frame_id,
            layer_id: content.layer_id,
            content_key: content.key,
            prefix_end: prefix_u32,
            retained_start: prefix_u32,
            retained_end: prefix_u32.saturating_add(retained_u32),
            total_instances: total_u32,
            projection,
            scissor_px,
            chrome_count,
            chrome,
        };
        Ok((armed, plan))
    }

    /// Transitions the pose state machine into `Armed` once the GPU buffer has been populated with
    /// `[prefix, raw_retained_instances, suffix]`.
    pub fn commit_armed_pose(&mut self, armed: ArmedPoseLayer) -> PoseFastPathEffect {
        self.pending_pose_wheel = false;
        self.lazy_pose_arm = LazyPoseArmRequest::Idle;
        step_pose_fast_path(
            &mut self.pose_state,
            PoseFastPathEvent::Arm(armed),
            &mut self.pose_telemetry,
        )
    }

    /// Latches exactly one [`PresentedFrame`], validates generations/epochs/coverage, and produces
    /// a [`PosePlan`] without splicing any CPU instances.
    #[allow(clippy::too_many_arguments)]
    pub fn try_begin_pose_frame(
        &mut self,
        now_s: f64,
        viewport: PresentRect,
        dpi_scale: f32,
        target_size_px: [u32; 2],
        atlas_epoch: u64,
        binding_epoch: u64,
        overlay_hits: &mut Vec<[f32; 4]>,
    ) -> Result<PosePlan, PoseRejectReason> {
        self.pending_pose_wheel = false;
        if self.contents.len() != POSE_MAX_ARMED_LAYERS || !self.has_base_stream {
            let reason = if self.contents.is_empty() {
                PoseRejectReason::NoArmedLayer
            } else {
                PoseRejectReason::MultipleRetainedLayers
            };
            self.invalidate_pose(reason, None, Vec2::ZERO);
            return Err(reason);
        }
        let Some(frame) = self.sample_or_latest(now_s) else {
            self.invalidate_pose(PoseRejectReason::NoArmedLayer, None, Vec2::ZERO);
            return Err(PoseRejectReason::NoArmedLayer);
        };
        if frame.layers.len() != POSE_MAX_ARMED_LAYERS {
            let reason = if frame.layers.is_empty() {
                PoseRejectReason::EmptyOrClippedOut
            } else {
                PoseRejectReason::MultipleRetainedLayers
            };
            self.invalidate_pose(reason, None, Vec2::ZERO);
            return Err(reason);
        }
        let input = PoseFrameInput {
            frame_id: frame.frame_id,
            scene_gen: frame.scene_gen,
            surface_gen: frame.surface_gen,
            device_gen: frame.device_gen,
            viewport,
            dpi_scale: sanitize_scale(dpi_scale),
            target_size_px,
            atlas_epoch,
            binding_epoch,
            sample: frame.layers[0],
        };
        match step_pose_fast_path(
            &mut self.pose_state,
            PoseFastPathEvent::BeginPose(input),
            &mut self.pose_telemetry,
        ) {
            PoseFastPathEffect::DrawPose(plan) => {
                self.pose_burst_needs_hover_refresh = true;
                if self.contents[0].scroll_chrome.is_some() {
                    self.chrome_pose_dirty = true;
                }
                if !self.contents[0].overlay_local_rects.is_empty() {
                    crate::composite::splice_presented_overlay_hits(
                        &self.base_overlay_hits,
                        &frame,
                        &self.contents,
                        overlay_hits,
                    );
                }
                Ok(plan)
            }
            PoseFastPathEffect::RequestFullCommit { reason, .. } => {
                if reason == PoseRejectReason::OutsidePaintedCoverage {
                    self.request_same_gesture_rearm();
                }
                Err(reason)
            }
            PoseFastPathEffect::RetireEncodedPose {
                encoded_frame_id, ..
            } => {
                let _ = self.mark_discarded(encoded_frame_id);
                self.retire_gpu_frame(encoded_frame_id);
                Err(PoseRejectReason::SubmitFailed)
            }
            PoseFastPathEffect::None | PoseFastPathEffect::ReleaseGpuBindings => {
                Err(PoseRejectReason::NoArmedLayer)
            }
        }
    }

    /// Marks the pending pose frame `encoded_frame_id` as successfully submitted to the GPU,
    /// returning the state machine from `PosePending` to `Armed` without re-querying latest frame.
    pub fn note_pose_submit_succeeded(&mut self, encoded_frame_id: FrameId) {
        self.finish_pose_submit_event(
            PoseFastPathEvent::SubmitSucceeded { encoded_frame_id },
            encoded_frame_id,
        );
    }

    /// Like [`Self::note_pose_submit_succeeded`], recording exact GPU chrome vs 16-byte content
    /// payload bytes reported by the renderer.
    pub fn note_pose_submit_succeeded_with_stats(
        &mut self,
        encoded_frame_id: FrameId,
        submit: PoseSubmit,
    ) {
        self.finish_pose_submit_event(
            PoseFastPathEvent::SubmitSucceededWithStats {
                encoded_frame_id,
                submit,
            },
            encoded_frame_id,
        );
    }

    fn finish_pose_submit_event(&mut self, event: PoseFastPathEvent, encoded_frame_id: FrameId) {
        let effect = step_pose_fast_path(&mut self.pose_state, event, &mut self.pose_telemetry);
        match effect {
            PoseFastPathEffect::None => {
                self.last_composited_frame_id = Some(encoded_frame_id);
            }
            PoseFastPathEffect::RetireEncodedPose {
                encoded_frame_id: stale,
                ..
            } => {
                let _ = self.mark_discarded(stale);
                self.retire_gpu_frame(stale);
            }
            _ => {}
        }
    }

    /// Returns `true` while an armed pose layer owns certified scroll chrome or a `PoseOnly`
    /// chrome mutation has not yet been superseded by a full paint.
    #[inline]
    pub fn needs_input_chrome_sync(&self) -> bool {
        self.chrome_pose_dirty
            || self
                .pose_state
                .armed_or_pending()
                .is_some_and(|a| a.scroll_chrome.is_some())
    }

    /// Evaluates the certified scroll-chrome state matching the exact [`PresentedFrame`] visible
    /// at `event_time_s` (ignoring retired/discarded frames and unpresented future frames), or
    /// `None` when no certified chrome is active or no eligible frame is available.
    pub fn evaluate_presented_chrome_at(
        &self,
        event_time_s: f64,
    ) -> Option<(NodeId, ArmedScrollChrome, EvaluatedScrollChrome)> {
        if self.contents.len() != POSE_MAX_ARMED_LAYERS {
            return None;
        }
        let content = &self.contents[0];
        let chrome = content.scroll_chrome?;
        let query = HitQuery::hover(Vec2::ZERO, event_time_s);
        let (frame, _, _) = self.select_frame_for_query(&query).ok()?;
        let sample = frame.layer(content.layer_id)?;
        let logical_y = chrome.logical_scroll_y_for_sample(sample.scroll_offset.y);
        let eval = chrome.evaluate(logical_y)?;
        Some((content.root_node, chrome, eval))
    }

    fn sync_base_chrome_and_occluders(
        &mut self,
        root_node: NodeId,
        chrome: &ArmedScrollChrome,
        eval: &EvaluatedScrollChrome,
    ) -> bool {
        let next_key = (root_node, eval.logical_scroll_y.to_bits());
        if self.last_applied_chrome == Some(next_key) {
            return false;
        }
        let prev_logical_y = self
            .last_applied_chrome
            .filter(|(n, _)| *n == root_node)
            .map_or(chrome.arm_logical_scroll_y, |(_, bits)| {
                f32::from_bits(bits)
            });
        let prev_eval = chrome.evaluate(prev_logical_y);
        if let (Some(base_slot), Some(inst)) = (chrome.base_thumb_slot, eval.thumb_instance)
            && let Some(dst) = self.base_instances.get_mut(base_slot as usize)
        {
            *dst = inst;
        }
        if chrome.spec.thumb_only && !self.contents.is_empty() {
            let old_rect = prev_eval
                .as_ref()
                .and_then(ArmedScrollChrome::press_present_rect);
            let new_rect = ArmedScrollChrome::press_present_rect(eval);
            let occluders = &mut self.contents[0].overlay_occluders;
            // `overlay_occluders` is only queried via order-independent containment
            // (`RetainedLayerContent::is_occluded_at`), so O(1) `swap_remove` / `push`
            // preserve exact hit-testing semantics without shifting up to 512 rects.
            if let Some(old_r) = old_rect
                && let Some(pos) = occluders.iter().position(|&r| r == old_r)
            {
                match new_rect {
                    Some(nr) => occluders[pos] = nr,
                    None => {
                        occluders.swap_remove(pos);
                    }
                }
            } else if let Some(nr) = new_rect
                && !occluders.contains(&nr)
            {
                occluders.push(nr);
            }
        }
        self.last_applied_chrome = Some(next_key);
        true
    }

    /// Evaluates the certified scroll-chrome state matching the exact [`PresentedFrame`] visible
    /// at `event_time_s`, returning `Some` (and reverting `base_instances` + `.thumb_only()`
    /// `overlay_occluders`) only when the visible frame's scroll offset differs from the last
    /// applied chrome state (`None` O(1) no-op on repeated pointer moves at the same frame).
    pub fn sync_input_chrome_at(
        &mut self,
        event_time_s: f64,
    ) -> Option<(NodeId, ArmedScrollChrome, EvaluatedScrollChrome)> {
        let (root_node, chrome, eval) = self.evaluate_presented_chrome_at(event_time_s)?;
        if !self.sync_base_chrome_and_occluders(root_node, &chrome, &eval) {
            return None;
        }
        Some((root_node, chrome, eval))
    }

    /// Evaluates the certified scroll-chrome state for a specific prepared `frame_id` (falling
    /// back to `latest_frame`), updating `base_instances` and `thumb_only` `overlay_occluders` so
    /// subsequent CPU re-composites and occlusion checks stay in lockstep with GPU pose draws.
    pub fn apply_pose_chrome_for_frame(
        &mut self,
        frame_id: FrameId,
    ) -> Option<(NodeId, ArmedScrollChrome, EvaluatedScrollChrome, bool)> {
        if self.contents.len() != POSE_MAX_ARMED_LAYERS {
            return None;
        }
        let frame = self
            .latest_frame()
            .filter(|f| f.frame_id == frame_id || !f.is_discarded())?;
        let content = &self.contents[0];
        let chrome = content.scroll_chrome?;
        let sample = frame.layer(content.layer_id)?;
        let logical_y = chrome.logical_scroll_y_for_sample(sample.scroll_offset.y);
        let eval = chrome.evaluate(logical_y)?;
        let root_node = content.root_node;
        let changed = self.sync_base_chrome_and_occluders(root_node, &chrome, &eval);
        Some((root_node, chrome, eval, changed))
    }

    /// Retires `encoded_frame_id` when GPU encoding, acquire, or submission failed so the failed
    /// pose frame is never correlated or settled.
    pub fn note_pose_submit_failed(&mut self, encoded_frame_id: FrameId, reason: PoseRejectReason) {
        let effect = step_pose_fast_path(
            &mut self.pose_state,
            PoseFastPathEvent::SubmitFailed {
                encoded_frame_id,
                reason,
            },
            &mut self.pose_telemetry,
        );
        let retire_id = match effect {
            PoseFastPathEffect::RetireEncodedPose {
                encoded_frame_id: id,
                ..
            } => id,
            _ => encoded_frame_id,
        };
        let _ = self.mark_discarded(retire_id);
        self.retire_gpu_frame(retire_id);
    }

    /// Invalidates any armed or pending GPU pose fast-path state and records `reason`.
    pub fn invalidate_pose(
        &mut self,
        reason: PoseRejectReason,
        authoritative_offset: Option<Vec2>,
        residual_delta: Vec2,
    ) -> PoseFastPathEffect {
        self.pending_pose_wheel = false;
        let effect = step_pose_fast_path(
            &mut self.pose_state,
            PoseFastPathEvent::Invalidate {
                reason,
                authoritative_offset,
                residual_delta,
            },
            &mut self.pose_telemetry,
        );
        if let PoseFastPathEffect::RetireEncodedPose {
            encoded_frame_id, ..
        } = effect
        {
            let _ = self.mark_discarded(encoded_frame_id);
            self.retire_gpu_frame(encoded_frame_id);
        }
        effect
    }

    /// Clears `Reconcile` / `Armed` back to `Full` on a normal full commit or rest/shutdown
    /// without double-counting rejection telemetry.
    pub(super) fn reset_pose_to_full_quiet(&mut self) {
        self.pending_pose_wheel = false;
        self.pose_burst_needs_hover_refresh = false;
        self.last_applied_chrome = None;
        if let PoseFastPathState::PosePending { plan, .. } = self.pose_state {
            let _ = self.mark_discarded(plan.encoded_frame_id);
            self.retire_gpu_frame(plan.encoded_frame_id);
        }
        let _ = step_pose_fast_path(
            &mut self.pose_state,
            PoseFastPathEvent::CommittedFull,
            &mut self.pose_telemetry,
        );
    }
}
