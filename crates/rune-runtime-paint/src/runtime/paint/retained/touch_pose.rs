//! Direct touch-pan and touch-coast routing onto the GPU pose-only retained scroll fast path.
//!
//! Shares the exact same fail-closed guards as wheel/trackpad scrolling (in-bounds check rejecting
//! rubber-band overscroll, observer/virtual-list checks, painted-coverage bounds, and
//! `AnimSource::SCROLL`-only isolation during flings) while keeping `RuntimeCore::scroll` and
//! `PresentBridge` strictly synchronized on every `PoseOnly` frame.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use rune_motion::{NodeId, Vec2};

use crate::present::{
    ArmedPoseLayer, PosePlan, PoseRejectReason, PresentBridge, PropertyUpdate, RetainedLayerId,
};
use crate::runtime::scroll_mode::{self, Event as ModeEvent, ScrollMode};
use crate::runtime::scroll_nudge::Nudge;
use crate::runtime::scroll_touch::{TouchScroll, coast_vel_stopped};
use crate::runtime::{AnimSource, RuntimeCore, SCROLL_DECAY, XMotion};

#[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub struct CoastPoseRollback {
    id: NodeId,
    layer_id: RetainedLayerId,
    prev_offset: Vec2,
    delta: Vec2,
    clock: f64,
    offset_y: f64,
    mode: ScrollMode,
    offset_x: f64,
    x_motion: XMotion,
    hand: Nudge,
}

#[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub struct CoastPoseStep {
    rollback: CoastPoseRollback,
    deferred_hand: Option<(NodeId, f64)>,
}

impl PaintRetainedTouchPoseCoreExt for RuntimeCore {
    /// Routes a resolved direct touch-pan offset update on `viewport_id` into the armed retained
    /// pose fast path, using the exact same fail-closed guards as wheel/trackpad scrolling.
    ///
    /// Rubber-band overscroll outside `[0.0, max]` or RTL horizontal panning fails closed to `Full`
    /// with exact telemetry so elastic edges and RTL mirrors never drift from CPU paint.
    #[cold]
    #[inline(never)]
    fn route_touch_scroll_to_retained_pose_impl(
        &mut self,
        viewport_id: NodeId,
        before_offset: Option<(f64, f64)>,
    ) -> bool {
        if !self.paint.has_active_retained_layers() {
            return false;
        }
        let Some((nx, ny, max_x, max_y, ltr)) = self.scroll.scrolls.get(&viewport_id).map(|st| {
            (
                st.x.offset,
                st.offset,
                st.x.max,
                st.max,
                st.x.flow == crate::el::Flow::Ltr,
            )
        }) else {
            return false;
        };
        let moved_x = before_offset.is_some_and(|(bx, _)| (nx - bx).abs() > 1e-6);
        let moved_y = before_offset.is_some_and(|(_, by)| (ny - by).abs() > 1e-6);
        let moved = moved_x || moved_y;
        if moved_x && !ltr {
            self.note_wheel_rejected_for_pose(PoseRejectReason::UnsupportedSubtree);
            return false;
        }
        let in_bounds = nx.is_finite()
            && ny.is_finite()
            && max_x.is_finite()
            && max_y.is_finite()
            && nx >= 0.0
            && nx <= max_x
            && ny >= 0.0
            && ny <= max_y;
        if !in_bounds {
            self.note_wheel_rejected_for_pose(PoseRejectReason::OutsidePaintedCoverage);
            return false;
        }
        let residual = before_offset.map_or(Vec2::ZERO, |(bx, by)| {
            Vec2::new((nx - bx) as f32, (ny - by) as f32)
        });
        self.route_wheel_to_retained_pose(
            viewport_id,
            Vec2::new(nx as f32, ny as f32),
            residual,
            moved,
        )
    }

    /// Requests lazy GPU pose arming for an actively coasting touch fling on `viewport_id` so the
    /// post-lift `Full` frame re-arms `PresentBridge` for zero-rebuild `PoseOnly` fling frames.
    #[cold]
    #[inline(never)]
    fn request_lazy_pose_arm_for_touch_coast_impl(
        &mut self,
        viewport_id: NodeId,
    ) {
        if self.has_continuous_pose_blocker_for(Some(viewport_id)) {
            return;
        }
        let Some(bridge) = self.paint.present.as_deref() else {
            return;
        };
        if !bridge.has_active_layers()
            || bridge.contents.len() != 1
            || bridge.contents[0].root_node != viewport_id
        {
            return;
        }
        let Some((nx, ny, max_x, max_y, ltr)) = self.scroll.scrolls.get(&viewport_id).map(|st| {
            (
                st.x.offset,
                st.offset,
                st.x.max,
                st.max,
                st.x.flow == crate::el::Flow::Ltr,
            )
        }) else {
            return;
        };
        if !nx.is_finite()
            || !ny.is_finite()
            || !max_x.is_finite()
            || !max_y.is_finite()
            || nx < 0.0
            || nx > max_x
            || ny < 0.0
            || ny > max_y
        {
            return;
        }
        if matches!(
            self.pointer.touch_scroll(),
            Some(TouchScroll::Coasting {
                horizontal: true,
                ..
            })
        ) && !ltr
        {
            return;
        }
        let can_arm = self.viewport_allows_lazy_pose_arm(
            viewport_id,
            Vec2::new(nx as f32, ny as f32),
            &bridge.contents[0],
        );
        if can_arm && let Some(bridge) = self.paint.present.as_deref_mut() {
            bridge.request_lazy_pose_arm();
        }
    }

    /// Returns `true` when `armed` is driven strictly by one in-bounds touch-coasting fling with
    /// zero other animating sources, scroll viewports, overscroll, or scroll observers.
    ///
    /// Note: `virtual_rows` viewports admit active finger pans (`TouchScroll::Dragging`) via
    /// `verify_armed_virtual_window_live`, while post-lift `TouchScroll::Coasting` fails closed
    /// here (via `viewport_allows_pose_only_scroll` / `structural_virtual_list_for_viewport`) so
    /// virtual rows remount seamlessly across fling coasts.
    fn can_pose_only_touch_coast(
        &self,
        armed: &ArmedPoseLayer,
    ) -> Result<(), PoseRejectReason> {
        let Some(TouchScroll::Coasting { id, horizontal, touch_origin, curve }) = self.pointer.touch_scroll() else {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        };
        if curve == crate::runtime::scroll_touch::StretchCurve::HostTrackpad {
            return Err(PoseRejectReason::UnsupportedSubtree);
        }
        if id != armed.root_node {
            return Err(PoseRejectReason::ScrollChainHandoff);
        }
        if self.reduced_motion || self.settled || self.time_scale <= 0.0 {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        let now_clock = self.now_clock();
        let sources = self.motion.anim_sources();
        if (sources & AnimSource::SCROLL) == 0
            || (sources & !self.pose_frame_allowed_anim_sources(now_clock)) != 0
        {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        if !self.scroll.requests.is_empty()
            || self.scroll.drag_edge.active()
            || self.autoscroll_cursor().is_some()
        {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        let Some(&vi) = self.tree.node_index.get(&id) else {
            return Err(PoseRejectReason::GenerationMismatch);
        };
        if self.tree.nodes[vi].hidden() || self.subtree_exiting(vi) {
            return Err(PoseRejectReason::UnsupportedSubtree);
        }
        if !self.viewport_allows_pose_only_scroll(id) {
            return Err(PoseRejectReason::UnsupportedSubtree);
        }
        let Some(st) = self.scroll.scrolls.get(&id) else {
            return Err(PoseRejectReason::NoArmedLayer);
        };
        if st.nudge.due().is_some() || st.slack.height() != 0.0 || st.held {
            return Err(PoseRejectReason::UnsupportedSubtree);
        }
        if horizontal && st.x.flow != crate::el::Flow::Ltr {
            return Err(PoseRejectReason::UnsupportedSubtree);
        }
        if !st.x.offset.is_finite()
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
        let v = if horizontal { st.x.coast() } else { st.coast() };
        if !v.is_finite() || coast_vel_stopped(v, touch_origin) {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        let other_axis_idle = if horizontal {
            matches!(st.mode, ScrollMode::Rest(_))
        } else {
            matches!(st.x.motion, XMotion::Rest)
        };
        if !other_axis_idle {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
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
        self.verify_armed_virtual_window_live(armed, Some((st.x.offset, st.offset)))?;
        if !armed.painted_coverage.covers_scroll_offset(
            Vec2::new(st.x.offset as f32, st.offset as f32),
            armed.base_bounds.size(),
        ) {
            return Err(PoseRejectReason::OutsidePaintedCoverage);
        }
        Ok(())
    }

    /// Whether an active touch-scroll fling is currently coasting and animating.
    #[inline]
    fn touch_coast_animating(&self) -> bool {
        matches!(
            self.pointer.touch_scroll(),
            Some(TouchScroll::Coasting { .. })
        ) && self.animating
    }

    /// Whether `bridge`'s staged pose frame belongs solely to the unconsumed final pan delta
    /// recorded when a deferred web touch-scroll lift launched the active coasting viewport.
    #[inline]
    fn bridge_ready_is_deferred_touch_pan(&self, bridge: &PresentBridge) -> bool {
        let Some((vp, expected_frame)) = self.paint.deferred_touch_coast_pan else {
            return false;
        };
        matches!(
            self.pointer.touch_scroll(),
            Some(TouchScroll::Coasting { id, .. }) if id == vp
        ) && !bridge.is_animating()
            && bridge.has_pending_pose_wheel()
            && bridge.armed_pose_layer().is_some_and(|a| a.root_node == vp)
            && bridge.latest_frame().map(|f| f.frame_id) == expected_frame
    }

    /// Arms `AnimSource::SCROLL` and `self.animating` when a deferred web `TouchPhase::Ended` lift
    /// leaves a touch-scroll fling eligible for `PoseOnly` stepping, recording any unconsumed
    /// same-viewport final pan frame in `PresentBridge` so the next `PoseOnly` frame flushes that
    /// delta and advances momentum together instead of stalling or falling back to `Full`.
    ///
    /// Returns `true` only when the next `rAF` may stay on `WebFrameTouch::ScrollOnly`; returns
    /// `false` (leaving `self.animating` and `anim_sources` unchanged) for zero-momentum settles,
    /// overscroll rebounds, unarmed layers, or independent presenter work so the caller promotes
    /// `frame_touch` to `Full` cleanly without spinning.
    #[cold]
    #[inline(never)]
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn prepare_deferred_touch_coast_for_pose_impl(&mut self) -> bool {
        self.paint.deferred_touch_coast_pan = None;
        let Some(TouchScroll::Coasting { id, .. }) = self.pointer.touch_scroll() else {
            return false;
        };
        let Some((sx, sy)) = self
            .scroll
            .scrolls
            .get(&id)
            .map(|st| (st.x.offset as f32, st.offset as f32))
        else {
            return false;
        };
        let Some((armed, pending_pan, independent_ready)) =
            self.paint.present.as_deref().and_then(|bridge| {
                if !bridge.has_base_stream() || bridge.contents.len() != 1 {
                    return None;
                }
                let armed = bridge.armed_pose_layer()?.clone();
                let latest = bridge.latest_frame();
                let latest_id = latest.as_deref().map(|f| f.frame_id);
                let tol_x = 1e-3_f32.max(1e-6 * sx.abs());
                let tol_y = 1e-3_f32.max(1e-6 * sy.abs());
                let offset_matches = latest
                    .as_deref()
                    .and_then(|f| f.layer(armed.layer_id))
                    .is_some_and(|l| {
                        (l.scroll_offset.x - sx).abs() <= tol_x
                            && (l.scroll_offset.y - sy).abs() <= tol_y
                    });
                let pending_pan = armed.root_node == id
                    && !bridge.is_animating()
                    && bridge.has_pending_pose_wheel()
                    && offset_matches;
                let independent_ready = bridge.can_take_pose_only_frame() && !pending_pan;
                Some((
                    armed,
                    pending_pan.then_some((id, latest_id)),
                    independent_ready,
                ))
            })
        else {
            return false;
        };
        if independent_ready || armed.root_node != id {
            return false;
        }
        let prev_sources = self.motion.anim_sources();
        self.motion.add_anim_sources(AnimSource::SCROLL);
        if self.can_pose_only_touch_coast(&armed).is_err() {
            self.motion.set_anim_sources(prev_sources);
            return false;
        }
        self.animating = true;
        self.paint.deferred_touch_coast_pan = pending_pan;
        true
    }

    /// Like [`Self::step_retained_pose_only`], also advancing a single armed touch-coasting scroll
    /// viewport directly onto the retained pose when no independent wheel/presenter frame is
    /// already pending (merging an unconsumed final pan delta recorded on deferred lift).
    ///
    /// Fail-closed and atomic: if a touch fling is active while the presenter already has
    /// independent pending work, or if preflight / `step_retained_pose_only` fails (edge contact,
    /// settle, virtual-window check, painted-coverage exit, or generation/binding change),
    /// restores `ScrollState`, `self.clock`, `scroll_hold_wake`, and `PresentBridge` verbatim so
    /// the caller's same-frame `Full` fallback steps cleanly with zero double-advance.
    #[cold]
    #[inline(never)]
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn step_retained_pose_only_with_coast_impl(
        &mut self,
        dt_s: f64,
        target_size_px: [u32; 2],
        atlas_epoch: u64,
        binding_epoch: u64,
    ) -> Result<PosePlan, PoseRejectReason> {
        let deferred_pan = self
            .paint
            .present
            .as_deref()
            .is_some_and(|b| self.bridge_ready_is_deferred_touch_pan(b));
        self.paint.deferred_touch_coast_pan = None;
        let touch_coasting = self.touch_coast_animating();
        let wheel_easing = self
            .paint
            .present
            .as_deref()
            .is_some_and(|b| !b.has_pending_pose_wheel())
            && self.any_wheel_ease_active();
        if wheel_easing {
            if touch_coasting {
                return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
            }
            return self.step_retained_pose_only_with_dt(
                Some(dt_s),
                target_size_px,
                atlas_epoch,
                binding_epoch,
            );
        }
        let already_ready = !deferred_pan
            && self
                .paint
                .present
                .as_deref()
                .is_some_and(PresentBridge::can_take_pose_only_frame);
        if touch_coasting && already_ready {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        if already_ready {
            return self.step_retained_pose_only(target_size_px, atlas_epoch, binding_epoch);
        }
        let Some(step) = self.advance_touch_coast_for_pose(dt_s)? else {
            return Err(PoseRejectReason::NoArmedLayer);
        };
        let res = self.step_retained_pose_only(target_size_px, atlas_epoch, binding_epoch);
        match res {
            Ok(plan) => {
                if let Some((id, next_clock)) = step.deferred_hand {
                    self.note_hand_scroll_frame(id, next_clock);
                }
                Ok(plan)
            }
            Err(reason) => {
                self.rollback_touch_coast_pose(step.rollback, reason, true);
                Err(reason)
            }
        }
    }

    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn advance_touch_coast_for_pose(
        &mut self,
        dt_s: f64,
    ) -> Result<Option<CoastPoseStep>, PoseRejectReason> {
        let Some(armed) = self
            .paint
            .present
            .as_deref()
            .filter(|b| b.has_base_stream() && b.contents.len() == 1)
            .and_then(|b| b.armed_pose_layer().cloned())
        else {
            return Ok(None);
        };
        let Some(TouchScroll::Coasting { id, horizontal, touch_origin, .. }) = self.pointer.touch_scroll() else {
            return Ok(None);
        };
        self.can_pose_only_touch_coast(&armed)?;
        if !dt_s.is_finite() || dt_s < 0.0 {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        let clamped_dt_s = dt_s.min(crate::frame::clock::MAX_GAP);
        let dt = (clamped_dt_s * f64::from(self.time_scale)) as f32;
        if !dt.is_finite() || dt < 0.0 {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        let Some(st) = self.scroll.scrolls.get(&id) else {
            return Err(PoseRejectReason::NoArmedLayer);
        };
        let (prev_x, prev_y, max_x, max_y) = (st.x.offset, st.offset, st.x.max, st.max);
        let v = if horizontal { st.x.coast() } else { st.coast() };
        let decay = (-SCROLL_DECAY * dt).exp();
        let step_delta = f64::from(v * (1.0 - decay) / SCROLL_DECAY);
        let next_axis = (if horizontal { prev_x } else { prev_y }) + step_delta;
        let next_v = v * decay;
        let axis_max = if horizontal { max_x } else { max_y };
        if !next_axis.is_finite() || !next_v.is_finite() || next_axis < 0.0 || next_axis > axis_max
        {
            return Err(PoseRejectReason::OutsidePaintedCoverage);
        }
        if coast_vel_stopped(next_v, touch_origin) {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        let (next_x, next_y) = if horizontal {
            (next_axis, prev_y)
        } else {
            (prev_x, next_axis)
        };
        let prev_offset = Vec2::new(prev_x as f32, prev_y as f32);
        let new_offset = Vec2::new(next_x as f32, next_y as f32);
        let delta = Vec2::new((next_x - prev_x) as f32, (next_y - prev_y) as f32);
        if let Err(reason) = self.verify_armed_virtual_window_live(&armed, Some((next_x, next_y))) {
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                if reason == PoseRejectReason::OutsidePaintedCoverage {
                    bridge.request_same_gesture_rearm();
                } else {
                    bridge.clear_lazy_pose_arm();
                }
                let auth =
                    (reason == PoseRejectReason::OutsidePaintedCoverage).then_some(new_offset);
                let _ = bridge.invalidate_pose(reason, auth, delta);
            }
            return Err(reason);
        }
        if !armed
            .painted_coverage
            .covers_scroll_offset(new_offset, armed.base_bounds.size())
        {
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                bridge.request_same_gesture_rearm();
                let _ = bridge.invalidate_pose(
                    PoseRejectReason::OutsidePaintedCoverage,
                    Some(new_offset),
                    delta,
                );
            }
            return Err(PoseRejectReason::OutsidePaintedCoverage);
        }

        let prev_clock = self.clock;
        let next_clock = if self.wall_start.is_some() {
            self.now_clock().max(prev_clock)
        } else {
            prev_clock + clamped_dt_s
        };
        let moved = (next_x - prev_x).abs() > 1e-6 || (next_y - prev_y).abs() > 1e-6;
        let track_hand = self.tracks_hand_scroll_hover();
        let deferred_hand = (moved && track_hand && dt > 0.0).then_some((id, next_clock));
        let rollback = {
            let Some(st) = self.scroll.scrolls.get_mut(&id) else {
                return Err(PoseRejectReason::NoArmedLayer);
            };
            let rollback = CoastPoseRollback {
                id,
                layer_id: armed.layer_id,
                prev_offset,
                delta,
                clock: prev_clock,
                offset_y: prev_y,
                mode: st.mode,
                offset_x: prev_x,
                x_motion: st.x.motion,
                hand: st.hand.clone(),
            };
            if horizontal {
                st.x.offset = next_x;
            } else {
                st.offset = next_y;
            }
            let source = if moved {
                crate::ScrollSource::Momentum
            } else {
                crate::ScrollSource::None
            };
            let _ = scroll_mode::step(
                &mut st.mode,
                ModeEvent::Coast {
                    moving: true,
                    source,
                },
            );
            if horizontal {
                st.x.set_coast(next_v);
            } else {
                st.mode = st.mode.to_momentum(next_v);
            }
            if deferred_hand.is_some() {
                st.hand_moved(next_clock);
            }
            rollback
        };
        let mut rollback = rollback;
        self.clock = next_clock;
        match self.route_wheel_to_retained_pose_checked(id, new_offset, delta, moved) {
            Ok((prev_presenter_offset, sent_delta)) => {
                rollback.prev_offset = prev_presenter_offset;
                rollback.delta = sent_delta;
                Ok(Some(CoastPoseStep {
                    rollback,
                    deferred_hand,
                }))
            }
            Err(reason) => {
                self.rollback_touch_coast_pose(rollback, reason, false);
                Err(reason)
            }
        }
    }

    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn rollback_touch_coast_pose(
        &mut self,
        rb: CoastPoseRollback,
        reason: PoseRejectReason,
        revert_bridge_delta: bool,
    ) {
        self.clock = rb.clock;
        if let Some(st) = self.scroll.scrolls.get_mut(&rb.id) {
            st.offset = rb.offset_y;
            st.mode = rb.mode;
            st.x.offset = rb.offset_x;
            st.x.motion = rb.x_motion;
            st.hand = rb.hand;
        }
        self.sync_retained_scroll_hold_wake();
        if revert_bridge_delta {
            let now_s = self.present_clock_s();
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                if rb.delta != Vec2::ZERO {
                    let _ = bridge.send_property(
                        PropertyUpdate::ScrollDelta {
                            id: rb.layer_id,
                            delta: Vec2::new(-rb.delta.x, -rb.delta.y),
                        },
                        now_s,
                    );
                }
                if reason == PoseRejectReason::OutsidePaintedCoverage {
                    bridge.request_same_gesture_rearm();
                } else {
                    bridge.clear_lazy_pose_arm();
                }
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedTouchPoseCoreExt {
    fn route_touch_scroll_to_retained_pose_impl(&mut self, viewport_id: NodeId, before_offset: Option<(f64, f64)>) -> bool;
    fn request_lazy_pose_arm_for_touch_coast_impl(&mut self, viewport_id: NodeId);
    fn can_pose_only_touch_coast(&self, armed: &ArmedPoseLayer) -> Result<(), PoseRejectReason>;
    fn touch_coast_animating(&self) -> bool;
    fn bridge_ready_is_deferred_touch_pan(&self, bridge: &PresentBridge) -> bool;
    fn prepare_deferred_touch_coast_for_pose_impl(&mut self) -> bool;
    fn step_retained_pose_only_with_coast_impl(&mut self, dt_s: f64, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason>;
    fn advance_touch_coast_for_pose(&mut self, dt_s: f64) -> Result<Option<CoastPoseStep>, PoseRejectReason>;
    fn rollback_touch_coast_pose(&mut self, rb: CoastPoseRollback, reason: PoseRejectReason, revert_bridge_delta: bool);
}
