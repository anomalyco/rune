//! Direct notched-wheel [`WheelEase`](crate::runtime::scroll_wheel::WheelEase) smooth-glide
//! stepping and unified scroll/chrome hold-wake synchronization on the GPU pose-only retained
//! scroll fast path.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use rune_motion::{NodeId, Vec2};

use crate::present::{
    ArmedPoseLayer, PoseRejectReason, PresentBridge, PropertyUpdate, RetainedLayerId,
};
use crate::runtime::scroll_mode::ScrollMode;
use crate::runtime::scroll_nudge::Nudge;
use crate::runtime::scroll_touch::TouchScroll;
use crate::runtime::{AnimSource, RuntimeCore, XMotion, scroll_wheel};

/// Trailing settle window (seconds) after an unphased direct-wheel `PoseOnly` frame before
/// scheduling one non-`view()` `build()` pass to resync an active `Rewind` tape.
#[doc(hidden)] pub const DIRECT_WHEEL_REWIND_SETTLE: f64 = 0.15;

#[doc(hidden)] pub mod blockers;
#[doc(hidden)] pub use blockers::PACED_LOOP_ANIM_SOURCES;

#[doc(hidden)] pub struct WheelEasePoseRollback {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub layer_id: RetainedLayerId,
    prev_presenter_offset: Vec2,
    sent_delta: Vec2,
    #[doc(hidden)] pub clock: f64,
    offset_y: f64,
    #[doc(hidden)] pub mode: ScrollMode,
    hand: Nudge,
    #[doc(hidden)] pub animating: bool,
    #[doc(hidden)] pub anim_sources: u16,
}

#[doc(hidden)] pub struct WheelEasePoseStep {
    #[doc(hidden)] pub rollback: WheelEasePoseRollback,
    #[doc(hidden)] pub deferred_hand: Option<(NodeId, f64)>,
    #[doc(hidden)] pub landed: bool,
}

#[doc(hidden)] pub struct PreviewedWheelEase {
    #[doc(hidden)] pub id: NodeId,
    stick: bool,
    curve: scroll_wheel::WheelEase,
    next_y: f64,
    step_s: f64,
    dt: f32,
    lands: bool,
}

impl PaintRetainedWheelPoseCoreExt for RuntimeCore {
    /// Routes a notched-wheel retarget (`wheel_notch`) on `viewport_id` into the retained pose
    /// fast path, requesting lazy pose arming when unarmed and marking scroll animation active
    /// when an armed layer can step the [`scroll_wheel::WheelEase`] curve inside `PoseOnly`.
    #[cold] #[inline(never)] fn route_wheel_notch_to_retained_pose_impl(
        &mut self,
        viewport_id: NodeId,
        aim_y: f64,
        moved: bool,
    ) -> bool {
        let Some(bridge) = self.paint.present.as_deref() else {
            return false;
        };
        if !bridge.has_active_layers() {
            if moved {
                self.request_lazy_pose_arm_for_passthrough_wheel_at(viewport_id, Some(aim_y));
            }
            return false;
        }
        let (sx, sy) = self
            .scroll
            .scrolls
            .get(&viewport_id)
            .map_or((0.0, aim_y), |s| (s.x.offset, s.offset));
        let cur_offset = Vec2::new(sx as f32, sy as f32);
        let aim_offset = Vec2::new(sx as f32, aim_y as f32);

        let Some(armed) = bridge.armed_pose_layer().cloned() else {
            if !bridge.contents.iter().any(|c| c.root_node == viewport_id)
                && !self.node_declares_retained_layer(viewport_id)
            {
                return false;
            }
            let can_lazy_arm = !self.has_continuous_pose_blocker_for(Some(viewport_id))
                && bridge.contents.len() == 1
                && bridge.contents[0].root_node == viewport_id
                && (self.viewport_allows_lazy_pose_arm(
                    viewport_id,
                    cur_offset,
                    &bridge.contents[0],
                ) || self.viewport_allows_lazy_pose_arm(
                    viewport_id,
                    aim_offset,
                    &bridge.contents[0],
                ) || self.viewport_allows_scroll_chrome_prearm(
                    viewport_id,
                    cur_offset,
                    aim_offset,
                    &bridge.contents[0],
                ));
            let sub = self.classify_unarmed_pose_subreason(viewport_id, can_lazy_arm);
            if can_lazy_arm {
                self.note_lazy_pose_arm_viewport(Some(viewport_id));
            }
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                if can_lazy_arm {
                    bridge.request_lazy_pose_arm();
                }
                bridge.record_pose_no_armed_rejection(sub);
            }
            return false;
        };

        if armed.root_node != viewport_id {
            self.invalidate_pose_on_wheel(
                PoseRejectReason::ScrollChainHandoff,
                Some(cur_offset),
                false,
            );
            return false;
        }

        if let Err(reason) = self.verify_armed_virtual_window_live_for_slide(&armed, Some((sx, sy))) {
            let coverage = reason == PoseRejectReason::OutsidePaintedCoverage;
            self.invalidate_pose_on_wheel(reason, coverage.then_some(cur_offset), coverage);
            return false;
        }

        if !self.viewport_allows_pose_only_scroll(viewport_id) {
            self.invalidate_pose_on_wheel(
                PoseRejectReason::UnsupportedSubtree,
                Some(cur_offset),
                false,
            );
            return false;
        }

        if moved {
            self.sync_retained_scroll_hold_wake();
            if self
                .scroll
                .scrolls
                .get(&viewport_id)
                .is_some_and(|st| st.mode.wheel().is_some())
            {
                self.animating = true;
                self.motion.add_anim_sources(AnimSource::SCROLL);
            }
        }
        true
    }

    /// Requests lazy GPU pose arming immediately on the first wheel/notch event targeting a
    /// retained scrollport currently in pass-through (e.g. an unrevealed `Phase::Hidden` or
    /// fading overlay `.hover_target()` scrollbar), so `PoseOnly` arms on the first settled frame
    /// instead of waiting through an entire fade-in / glide without an arm request.
    #[cold] #[inline(never)] fn request_lazy_pose_arm_for_passthrough_wheel_impl(
        &mut self,
        viewport_id: NodeId,
    ) {
        self.request_lazy_pose_arm_for_passthrough_wheel_at(viewport_id, None);
    }

    fn invalidate_pose_on_wheel(
        &mut self,
        reason: PoseRejectReason,
        authoritative_offset: Option<Vec2>,
        rearm: bool,
    ) {
        if let Some(bridge) = self.paint.present.as_deref_mut() {
            bridge.record_pose_wheel_frame();
            if rearm {
                bridge.request_same_gesture_rearm();
            } else {
                bridge.clear_lazy_pose_arm();
            }
            let _ = bridge.invalidate_pose(reason, authoritative_offset, Vec2::ZERO);
        }
    }

    fn request_lazy_pose_arm_for_passthrough_wheel_at(
        &mut self,
        viewport_id: NodeId,
        target_y: Option<f64>,
    ) {
        if self.has_continuous_pose_blocker_for(Some(viewport_id))
            || !self.viewport_allows_passthrough_pose_prearm(viewport_id, target_y)
        {
            return;
        }
        let sub = self.classify_unarmed_pose_subreason(viewport_id, false);
        if self.paint.present.as_deref().is_none_or(|b| b.armed_pose_layer().is_some() || !b.contents.is_empty()) {
            return;
        }
        self.note_lazy_pose_arm_viewport(Some(viewport_id));
        if let Some(bridge) = self.paint.present.as_deref_mut() {
            bridge.record_pose_wheel_frame();
            bridge.request_lazy_pose_arm();
            bridge.record_pose_no_armed_rejection(sub);
        }
    }

    fn viewport_allows_passthrough_pose_prearm(
        &self,
        viewport_id: NodeId,
        target_y: Option<f64>,
    ) -> bool {
        let Some(&vi) = self.tree.node_index.get(&viewport_id) else {
            return false;
        };
        let n = &self.tree.nodes[vi];
        if n.hidden()
            || n.inert()
            || self.subtree_exiting(vi)
            || n.virtual_list()
            || n.virtual_items()
            || n.scroll_snap.is_some()
        {
            return false;
        }
        let has_retained = n
            .cold
            .get()
            .and_then(|c| c.retained_layer.as_deref())
            .is_some();
        if !has_retained {
            return false;
        }
        let Some(sc) = n.scroll else {
            return false;
        };
        let Some(st) = self.scroll.scrolls.get(&viewport_id) else {
            return false;
        };
        let eval_y = target_y.unwrap_or(st.offset);
        if st.laid().is_some()
            || (sc.stick_bottom
                && (st.pinned()
                    || st.slack.height() != 0.0
                    || st.slack.moving()
                    || eval_y >= st.max - crate::runtime::scroll::bottom::AT_BOTTOM))
        {
            return false;
        }
        if let Some(h) = n.handlers.get()
            && super::virtual_window::has_blocking_viewport_root_observer(h)
        {
            return false;
        }
        true
    }

    fn viewport_allows_scroll_chrome_prearm(
        &self,
        viewport_id: NodeId,
        cur_offset: Vec2,
        aim_offset: Vec2,
        content: &crate::present::RetainedLayerContent,
    ) -> bool {
        let Some(&vi) = self.tree.node_index.get(&viewport_id) else {
            return false;
        };
        let has_chrome = self.tree.nodes[vi]
            .cold
            .get()
            .and_then(|c| c.rare.get())
            .and_then(|r| r.scroll_chrome.as_ref())
            .is_some();
        if !has_chrome
            || !self.viewport_allows_passthrough_pose_prearm(
                viewport_id,
                Some(f64::from(aim_offset.y)),
            )
        {
            return false;
        }
        match self.structural_virtual_list_for_viewport_at(vi, Some(aim_offset.y)) {
            Ok(None) => {
                super::virtual_window::coverage_allows_refill_arm(
                    &content.painted_coverage,
                    content.instances.len(),
                ) && (content
                    .painted_coverage
                    .covers_scroll_offset(cur_offset, content.base_bounds.size())
                    || content
                        .painted_coverage
                        .covers_scroll_offset(aim_offset, content.base_bounds.size()))
            }
            Ok(Some(_)) => super::virtual_window::coverage_allows_refill_arm(
                &content.painted_coverage,
                content.instances.len(),
            ),
            Err(()) => false,
        }
    }

    /// Returns `true` when any scroll viewport currently holds an active `WheelEase` curve.
    #[inline]
    fn any_wheel_ease_active(&self) -> bool {
        self.scroll
            .scrolls
            .values()
            .any(|st| st.mode.wheel().is_some() || matches!(st.x.motion, XMotion::Wheel(_)))
    }

    /// Returns `true` when the armed retained scroll viewport has an active vertical `WheelEase`
    /// glide driving presenter animation frames.
    #[inline]
    fn wheel_ease_pose_active(&self) -> bool {
        let Some(armed) = self
            .paint
            .present
            .as_deref()
            .and_then(|b| b.pose_state().armed_or_pending())
        else {
            return false;
        };
        self.scroll
            .scrolls
            .get(&armed.root_node)
            .is_some_and(|st| st.mode.wheel().is_some())
    }

    fn preview_wheel_ease_for_pose(
        &self,
        armed: &ArmedPoseLayer,
        explicit_dt_s: Option<f64>,
    ) -> Result<Option<PreviewedWheelEase>, PoseRejectReason> {
        if !self.any_wheel_ease_active() {
            return Ok(None);
        }
        let id = armed.root_node;
        if self.reduced_motion || self.settled || self.time_scale <= 0.0 {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        let now_clock = self.now_clock();
        let allowed = self.pose_frame_allowed_anim_sources(now_clock)
            | if self.only_armed_chrome_opacity_tracks_active() { AnimSource::TRACKS } else { 0 };
        if (self.motion.anim_sources() & !allowed) != 0 {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        if !self.scroll.requests.is_empty()
            || self.scroll.drag_edge.active()
            || self.autoscroll_cursor().is_some()
            || matches!(
                self.pointer.touch_scroll(),
                Some(TouchScroll::Coasting { .. })
            )
        {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        let Some(&vi) = self.tree.node_index.get(&id) else {
            return Err(PoseRejectReason::GenerationMismatch);
        };
        let node = &self.tree.nodes[vi];
        if node.hidden() || self.subtree_exiting(vi) || node.scroll_snap.is_some() {
            return Err(PoseRejectReason::UnsupportedSubtree);
        }
        let Some(st) = self.scroll.scrolls.get(&id) else {
            return Err(PoseRejectReason::NoArmedLayer);
        };
        let Some(mut curve) = st.mode.wheel() else {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        };
        if !matches!(st.x.motion, XMotion::Rest)
            || st.nudge.due().is_some()
            || st.slack.height() != 0.0
            || st.slack.moving()
            || st.held
            || st.laid().is_some()
            || !st.x.offset.is_finite()
            || !st.x.max.is_finite()
            || st.x.offset < 0.0
            || st.x.offset > st.x.max
            || !st.offset.is_finite()
            || !st.max.is_finite()
            || st.offset < 0.0
            || st.offset > st.max
        {
            return Err(PoseRejectReason::UnsupportedSubtree);
        }
        for (&other_id, other) in &self.scroll.scrolls {
            if other_id == id {
                continue;
            }
            if !matches!(other.mode, ScrollMode::Rest(_) | ScrollMode::Pinned(_))
                || !matches!(other.x.motion, XMotion::Rest)
                || other.slack.height() != 0.0
                || other.nudge.due().is_some()
            {
                return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
            }
        }
        if !self.viewport_allows_pose_only_scroll(id) {
            return Err(PoseRejectReason::UnsupportedSubtree);
        }

        let raw_gap = match explicit_dt_s {
            Some(dt_s) => {
                if !dt_s.is_finite() || dt_s < 0.0 {
                    return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
                }
                dt_s.min(crate::frame::clock::MAX_GAP)
            }
            None if self.wall_start.is_some() => (self.now_clock() - self.clock)
                .clamp(0.0, crate::frame::clock::MAX_GAP)
                .max(1e-6),
            None => crate::frame::clock::RESUME_STEP,
        };
        let step_s = if curve.is_fresh() {
            raw_gap.min(crate::frame::clock::RESUME_STEP)
        } else {
            raw_gap
        };
        let dt = (step_s * f64::from(self.time_scale)) as f32;
        if !dt.is_finite() || dt < 0.0 {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }

        let stick = node.scroll.is_some_and(|s| s.stick_bottom);
        // `self.env.scale` already equals `window_scale * zoom`.
        let scale = f64::from(self.env.scale);
        curve.follow(st.offset);
        if curve.target() > st.max || (stick && curve.ends_at_end() && curve.target() < st.max) {
            curve.retarget(st.max, scale);
        }
        curve.advance(f64::from(dt), false);
        let (max_y, val) = (if st.max.is_finite() { st.max.max(0.0) } else { 0.0 }, curve.value());
        let raw = if val.is_finite() { val.clamp(0.0, max_y) } else { 0.0 };
        let at_end = stick && curve.ends_at_end() && (st.max - raw) * scale <= 1.0 / 64.0;
        let next_y = if at_end {
            st.max
        } else if curve.done() {
            scroll_wheel::on_grid_or_end(raw, st.max, scale)
        } else {
            raw
        };
        curve.applied(next_y);
        let pins = stick && curve.ends_at_end() && next_y == st.max;
        let lands = curve.done() || pins;

        self.verify_armed_virtual_window_live_for_slide(armed, Some((st.x.offset, next_y)))?;
        let next_vec = Vec2::new(st.x.offset as f32, next_y as f32);
        if !armed
            .painted_coverage
            .covers_scroll_offset(next_vec, armed.base_bounds.size())
        {
            return Err(PoseRejectReason::OutsidePaintedCoverage);
        }

        Ok(Some(PreviewedWheelEase {
            id,
            stick,
            curve,
            next_y,
            step_s,
            dt,
            lands,
        }))
    }

    /// Validates whether `armed` has an active vertical `WheelEase` whose next step remains wholly
    /// inside [`crate::present::VirtualWindowCertificate`], `ScrollThresholdBounds`, and
    /// `PaintedCoverage`.
    fn can_pose_only_wheel_ease(
        &self,
        armed: &ArmedPoseLayer,
    ) -> Result<bool, PoseRejectReason> {
        self.preview_wheel_ease_for_pose(armed, None)
            .map(|opt| opt.is_some())
    }

    /// Advances an active `WheelEase` on the armed retained viewport by one frame step and stages
    /// its exact `ScrollDelta` onto `PresentBridge`, returning a rollback token so any downstream
    /// failure restores runtime and presenter state verbatim.
    fn advance_wheel_ease_for_pose(
        &mut self,
        explicit_dt_s: Option<f64>,
    ) -> Result<Option<WheelEasePoseStep>, PoseRejectReason> {
        let Some(armed) = self
            .paint
            .present
            .as_deref()
            .filter(|b| b.has_base_stream() && b.contents.len() == 1)
            .and_then(|b| b.armed_pose_layer().cloned())
        else {
            return Ok(None);
        };
        let preview = match self.preview_wheel_ease_for_pose(&armed, explicit_dt_s) {
            Ok(Some(p)) => p,
            Ok(None) => return Ok(None),
            Err(reason) => {
                let rearm = reason == PoseRejectReason::OutsidePaintedCoverage;
                self.invalidate_pose_on_wheel(reason, None, rearm);
                return Err(reason);
            }
        };

        let prev_clock = self.clock;
        let next_clock = if self.wall_start.is_some() && explicit_dt_s.is_none() {
            self.now_clock().max(prev_clock)
        } else {
            prev_clock + preview.step_s
        };
        let track_hand = self.tracks_hand_scroll_hover();
        let (mut rollback, new_offset, residual_delta, moved, deferred_hand) = {
            let Some(st) = self.scroll.scrolls.get_mut(&preview.id) else {
                return Err(PoseRejectReason::NoArmedLayer);
            };
            let prev_x = st.x.offset;
            let prev_y = st.offset;
            let prev_offset = Vec2::new(prev_x as f32, prev_y as f32);
            let new_offset = Vec2::new(prev_x as f32, preview.next_y as f32);
            let residual_delta = Vec2::new(0.0, (preview.next_y - prev_y) as f32);
            let moved = (preview.next_y - prev_y).abs() > 1e-6;
            let deferred_hand = (track_hand && preview.dt > 0.0 && (moved || !preview.lands))
                .then_some((preview.id, next_clock));
            let rollback = WheelEasePoseRollback {
                id: preview.id,
                layer_id: armed.layer_id,
                prev_presenter_offset: prev_offset,
                sent_delta: Vec2::ZERO,
                clock: prev_clock,
                offset_y: prev_y,
                mode: st.mode,
                hand: st.hand.clone(),
                animating: self.animating,
                anim_sources: self.motion.anim_sources(),
            };
            st.offset = preview.next_y;
            st.moved();
            if moved {
                st.note_source(crate::ScrollSource::Direct);
            }
            if preview.lands {
                st.land(preview.stick);
            } else {
                st.mode = st.mode.to_wheel(preview.curve);
            }
            if deferred_hand.is_some() {
                st.hand_moved(next_clock);
            }
            (rollback, new_offset, residual_delta, moved, deferred_hand)
        };

        self.clock = next_clock;
        if preview.lands {
            let remaining = self.motion.anim_sources() & !AnimSource::SCROLL;
            self.motion.set_anim_sources(remaining);
            self.animating = remaining != 0
                || self
                    .paint
                    .present
                    .as_deref()
                    .is_some_and(PresentBridge::is_animating);
        } else {
            self.motion.add_anim_sources(AnimSource::SCROLL);
            self.animating = true;
        }

        match self.route_wheel_to_retained_pose_checked(
            preview.id,
            new_offset,
            residual_delta,
            moved,
        ) {
            Ok((prev_presenter_offset, sent_delta)) => {
                rollback.prev_presenter_offset = prev_presenter_offset;
                rollback.sent_delta = sent_delta;
                Ok(Some(WheelEasePoseStep {
                    rollback,
                    deferred_hand,
                    landed: preview.lands,
                }))
            }
            Err(reason) => {
                self.rollback_wheel_ease_pose(rollback, reason, false, false);
                Err(reason)
            }
        }
    }

    fn rollback_wheel_ease_pose(
        &mut self,
        rb: WheelEasePoseRollback,
        reason: PoseRejectReason,
        revert_bridge_delta: bool,
        invalidate_bridge: bool,
    ) {
        self.clock = rb.clock;
        self.animating = rb.animating;
        self.motion.set_anim_sources(rb.anim_sources);
        if let Some(st) = self.scroll.scrolls.get_mut(&rb.id) {
            st.offset = rb.offset_y;
            st.mode = rb.mode;
            st.hand = rb.hand;
        }
        self.sync_retained_scroll_hold_wake();
        if revert_bridge_delta {
            let now_s = self.present_clock_s();
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                if rb.sent_delta != Vec2::ZERO {
                    let _ = bridge.send_property(
                        PropertyUpdate::ScrollDelta {
                            id: rb.layer_id,
                            delta: Vec2::new(-rb.sent_delta.x, -rb.sent_delta.y),
                        },
                        now_s,
                    );
                }
                if invalidate_bridge {
                    let _ =
                        bridge.invalidate_pose(reason, Some(rb.prev_presenter_offset), Vec2::ZERO);
                }
                if matches!(
                    reason,
                    PoseRejectReason::OutsidePaintedCoverage
                        | PoseRejectReason::AtlasOrBindingChanged
                        | PoseRejectReason::SubmitFailed
                ) {
                    bridge.request_same_gesture_rearm();
                } else {
                    bridge.clear_lazy_pose_arm();
                }
            }
        }
    }

    /// Recomputes and arms the earliest scroll/chrome hold wake across all viewports and all
    /// mounted `scroll_chrome` drivers without clobbering unrelated loop or caret wakes.
    fn sync_retained_scroll_hold_wake(&mut self) {
        let now = self.now_clock();
        let earliest_hold_due = self.earliest_retained_scroll_hold_due(now);
        self.wake_for_scroll_hold(earliest_hold_due);
    }

    fn earliest_retained_scroll_hold_due(&mut self, now: f64) -> Option<f64> {
        let phased_hold_due = (self.pointer.hover_held() && self.tracks_hand_scroll_hover())
            .then(|| self.scroll.wheel_phased_hover_hold_due(now))
            .flatten();
        let chrome_hold_due = self.earliest_chrome_hold_wake_at(now);
        self.scroll
            .scrolls
            .values()
            .flat_map(|st| [st.nudge.due(), st.hand.due()])
            .flatten()
            .chain(phased_hold_due)
            .chain(chrome_hold_due)
            .min_by(f64::total_cmp)
    }

    /// Arms `scroll_hold_wake` at `due` (preserving any earlier scroll/chrome hold wake and
    /// independent of distant unrelated `loop_wake`s) so an active unpaused `Rewind` resyncs via
    /// one trailing non-`view()` `build()` pass.
    #[inline]
    fn schedule_rewind_resync_at(&mut self, due: f64) {
        if self.motion.rewind_recording() && !self.needs_commit() {
            let now = self.now_clock();
            let target = self
                .earliest_retained_scroll_hold_due(now)
                .map_or(due, |existing| existing.min(due));
            self.wake_for_scroll_hold(Some(target));
        }
    }

    /// Records the exact host/runtime gate rejection reason in telemetry when a pose-eligible
    /// wheel, `WheelEase`, `TouchCoast`, or presenter frame fell back to `Full` at the frame gate.
    #[cold] #[inline(never)] fn record_pose_gate_rejection_impl(
        &mut self,
        wheel_only: bool,
        other_input: bool,
        runtime_pose: Result<(), PoseRejectReason>,
        resize_or_moving: bool,
        comp_or_srgb: bool,
    ) {
        let active_runtime_glide = self.wheel_ease_pose_active() || self.touch_coast_animating();
        let wheel_gesture = self.wheel_gesture_active();
        let continuous_blocker = self.has_continuous_pose_blocker();
        let transient_paced_loop_wake = !continuous_blocker
            && !other_input
            && !resize_or_moving
            && !comp_or_srgb
            && matches!(runtime_pose, Err(PoseRejectReason::UnrelatedDirtyOrCommit))
            && self.is_transient_paced_loop_wake_tick();
        let Some(bridge) = self.paint.present.as_deref_mut() else { return };
        let can_take_pose = bridge.can_take_pose_only_frame();
        let was_armed = matches!(bridge.pose_state(), crate::present::PoseFastPathState::Armed(_));
        if !can_take_pose && !wheel_only && !active_runtime_glide && !(was_armed && wheel_gesture) {
            return;
        }
        let reason = match runtime_pose {
            Err(r) if r != PoseRejectReason::NoArmedLayer => r,
            _ if resize_or_moving => PoseRejectReason::DragOrResizeActive,
            _ if comp_or_srgb => PoseRejectReason::CompositorOrEffectPass,
            _ if other_input => PoseRejectReason::UnrelatedDirtyOrCommit,
            Err(r) => r,
            Ok(()) => PoseRejectReason::UnrelatedDirtyOrCommit,
        };
        if wheel_only
            && reason == PoseRejectReason::NoArmedLayer
            && !active_runtime_glide
            && bridge.armed_pose_layer().is_none()
        {
            // Already counted during wheel dispatch by `route_wheel_*` / `note_wheel_rejected_for_pose`.
            return;
        }
        let active_wheel_gesture =
            active_runtime_glide || wheel_only || can_take_pose || wheel_gesture;
        match classify_pose_gate_rejection(PoseGateRejectInput {
            reason,
            was_armed,
            active_wheel_gesture,
            continuous_blocker,
        }) {
            PoseGateRejectAction::DisarmAndRearm => {
                if transient_paced_loop_wake {
                    let _ = bridge.invalidate_pose_transient_wake(reason, None, Vec2::ZERO);
                } else {
                    let _ = bridge.invalidate_pose(reason, None, Vec2::ZERO);
                }
                bridge.request_same_gesture_rearm();
            }
            PoseGateRejectAction::Disarm => {
                bridge.clear_lazy_pose_arm();
                let _ = bridge.invalidate_pose(reason, None, Vec2::ZERO);
            }
            PoseGateRejectAction::RecordOnly { rearm } => {
                if rearm { bridge.request_same_gesture_rearm(); }
                if reason == PoseRejectReason::NoArmedLayer {
                    let sub = match bridge.pose_state() {
                        crate::present::PoseFastPathState::Reconcile { .. } => rune_present::PoseNoArmedReason::Reconciling,
                        _ if bridge.contents.is_empty() => rune_present::PoseNoArmedReason::NotCaptured,
                        _ => rune_present::PoseNoArmedReason::NotYetCommitted,
                    };
                    bridge.record_pose_no_armed_rejection(sub);
                } else {
                    bridge.record_pose_rejection(reason);
                }
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedWheelPoseCoreExt {
    fn route_wheel_notch_to_retained_pose_impl(&mut self, viewport_id: NodeId, aim_y: f64, moved: bool) -> bool;
    fn request_lazy_pose_arm_for_passthrough_wheel_impl(&mut self, viewport_id: NodeId);
    fn invalidate_pose_on_wheel(&mut self, reason: PoseRejectReason, authoritative_offset: Option<Vec2>, rearm: bool);
    fn request_lazy_pose_arm_for_passthrough_wheel_at(&mut self, viewport_id: NodeId, target_y: Option<f64>);
    fn viewport_allows_passthrough_pose_prearm(&self, viewport_id: NodeId, target_y: Option<f64>) -> bool;
    fn viewport_allows_scroll_chrome_prearm(&self, viewport_id: NodeId, cur_offset: Vec2, aim_offset: Vec2, content: &crate::present::RetainedLayerContent) -> bool;
    fn any_wheel_ease_active(&self) -> bool;
    fn wheel_ease_pose_active(&self) -> bool;
    fn preview_wheel_ease_for_pose(&self, armed: &ArmedPoseLayer, explicit_dt_s: Option<f64>) -> Result<Option<PreviewedWheelEase>, PoseRejectReason>;
    fn can_pose_only_wheel_ease(&self, armed: &ArmedPoseLayer) -> Result<bool, PoseRejectReason>;
    fn advance_wheel_ease_for_pose(&mut self, explicit_dt_s: Option<f64>) -> Result<Option<WheelEasePoseStep>, PoseRejectReason>;
    fn rollback_wheel_ease_pose(&mut self, rb: WheelEasePoseRollback, reason: PoseRejectReason, revert_bridge_delta: bool, invalidate_bridge: bool);
    fn sync_retained_scroll_hold_wake(&mut self);
    fn earliest_retained_scroll_hold_due(&mut self, now: f64) -> Option<f64>;
    fn schedule_rewind_resync_at(&mut self, due: f64);
    fn record_pose_gate_rejection_impl(&mut self, wheel_only: bool, other_input: bool, runtime_pose: Result<(), PoseRejectReason>, resize_or_moving: bool, comp_or_srgb: bool);
}

/// Explicit gate-rejection disposition for an armed retained pose layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PoseGateRejectAction {
    /// No armed layer to disarm; record rejection telemetry (and keep coverage re-arm when needed).
    RecordOnly { rearm: bool },
    /// Structural or continuous-blocker rejection while armed: disarm without requesting
    /// same-gesture re-arm so persistent blockers never thrash `ArmAndDraw -> Disarm`.
    Disarm,
    /// Transient non-structural or painted-coverage rejection while armed during an active
    /// scroll gesture: disarm and request bounded same-gesture re-arm (`POSE_MAX_REARM_COMMITS`)
    /// so the next eligible commit resumes `PoseOnly`.
    DisarmAndRearm,
}

/// Inputs to [`classify_pose_gate_rejection`].
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct PoseGateRejectInput {
    #[doc(hidden)] pub reason: PoseRejectReason,
    #[doc(hidden)] pub was_armed: bool,
    #[doc(hidden)] pub active_wheel_gesture: bool,
    #[doc(hidden)] pub continuous_blocker: bool,
}

#[inline]
#[doc(hidden)] pub fn classify_pose_gate_rejection(input: PoseGateRejectInput) -> PoseGateRejectAction {
    if input.reason == PoseRejectReason::OutsidePaintedCoverage {
        return if input.was_armed && input.active_wheel_gesture {
            PoseGateRejectAction::DisarmAndRearm
        } else {
            PoseGateRejectAction::RecordOnly { rearm: true }
        };
    }
    if !input.was_armed {
        return PoseGateRejectAction::RecordOnly { rearm: false };
    }
    let transient = matches!(
        input.reason,
        PoseRejectReason::UnrelatedDirtyOrCommit
            | PoseRejectReason::PostCompositeOverlay
            | PoseRejectReason::CompositorOrEffectPass
            | PoseRejectReason::AtlasOrBindingChanged
            | PoseRejectReason::NoArmedLayer
    );
    if input.active_wheel_gesture && transient && !input.continuous_blocker {
        PoseGateRejectAction::DisarmAndRearm
    } else if input.active_wheel_gesture {
        PoseGateRejectAction::Disarm
    } else {
        PoseGateRejectAction::RecordOnly { rearm: false }
    }
}
