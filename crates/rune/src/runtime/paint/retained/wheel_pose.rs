//! Direct notched-wheel [`WheelEase`](crate::runtime::scroll_wheel::WheelEase) smooth-glide
//! stepping, scroll-threshold interval computation, and read-only [`crate::El::drawn_rect_into`]
//! synchronization on the GPU pose-only retained scroll fast path.

use rune_motion::{NodeId, Vec2};

use crate::present::{
    ArmedPoseLayer, OpenRetainedCapture, PoseRejectReason, PresentBridge, PropertyUpdate,
    RetainedLayerId,
};
use crate::runtime::scroll_mode::ScrollMode;
use crate::runtime::scroll_nudge::Nudge;
use crate::runtime::scroll_touch::TouchScroll;
use crate::runtime::{AnimSource, RuntimeCore, XMotion, scroll_wheel};

pub(super) struct WheelEasePoseRollback {
    id: NodeId,
    layer_id: RetainedLayerId,
    prev_offset: Vec2,
    delta: Vec2,
    clock: f64,
    offset_y: f64,
    mode: ScrollMode,
    hand: Nudge,
    animating: bool,
    anim_sources: u16,
}

pub(super) struct WheelEasePoseStep {
    pub(super) rollback: WheelEasePoseRollback,
    pub(super) deferred_hand: Option<(NodeId, f64)>,
}

struct PreviewedWheelEase {
    id: NodeId,
    stick: bool,
    curve: scroll_wheel::WheelEase,
    next_y: f64,
    step_s: f64,
    dt: f32,
    lands: bool,
}

impl RuntimeCore {
    /// Routes a notched-wheel retarget (`wheel_notch`) on `viewport_id` into the retained pose
    /// fast path, requesting lazy pose arming when unarmed and marking scroll animation active
    /// when an armed layer can step the [`scroll_wheel::WheelEase`] curve inside `PoseOnly`.
    pub(in crate::runtime) fn route_wheel_notch_to_retained_pose(
        &mut self,
        viewport_id: NodeId,
        aim_y: f64,
        moved: bool,
    ) -> bool {
        let Some(bridge) = self.paint.present.as_deref() else {
            return false;
        };
        if !bridge.has_active_layers() {
            return false;
        }
        let (sx, sy) = self
            .scroll
            .scrolls
            .get(&viewport_id)
            .map_or((0.0, aim_y), |s| (s.x.offset, s.offset));
        let cur_offset = Vec2::new(sx as f32, sy as f32);
        let aim_offset = Vec2::new(sx as f32, aim_y as f32);

        let Some(armed) = bridge.armed_pose_layer().copied() else {
            let can_lazy_arm = bridge.contents.len() == 1
                && bridge.contents[0].root_node == viewport_id
                && (self.viewport_allows_lazy_pose_arm(
                    viewport_id,
                    cur_offset,
                    &bridge.contents[0],
                ) || self.viewport_allows_lazy_pose_arm(
                    viewport_id,
                    aim_offset,
                    &bridge.contents[0],
                ));
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                if can_lazy_arm {
                    bridge.request_lazy_pose_arm();
                }
                bridge.record_pose_rejection(PoseRejectReason::NoArmedLayer);
            }
            return false;
        };

        if armed.root_node != viewport_id {
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                bridge.clear_lazy_pose_arm();
                let _ = bridge.invalidate_pose(
                    PoseRejectReason::ScrollChainHandoff,
                    Some(cur_offset),
                    Vec2::ZERO,
                );
            }
            return false;
        }

        if let Err(reason) = self.verify_armed_virtual_window_live(&armed, Some((sx, sy))) {
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                if reason == PoseRejectReason::OutsidePaintedCoverage {
                    bridge.request_same_gesture_rearm();
                } else {
                    bridge.clear_lazy_pose_arm();
                }
                let auth =
                    (reason == PoseRejectReason::OutsidePaintedCoverage).then_some(cur_offset);
                let _ = bridge.invalidate_pose(reason, auth, Vec2::ZERO);
            }
            return false;
        }

        if !self.viewport_allows_pose_only_scroll(viewport_id) {
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                bridge.clear_lazy_pose_arm();
                let _ = bridge.invalidate_pose(
                    PoseRejectReason::UnsupportedSubtree,
                    Some(cur_offset),
                    Vec2::ZERO,
                );
            }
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

    /// Returns `true` when any scroll viewport currently holds an active `WheelEase` curve.
    #[inline]
    pub(super) fn any_wheel_ease_active(&self) -> bool {
        self.scroll
            .scrolls
            .values()
            .any(|st| st.mode.wheel().is_some() || matches!(st.x.motion, XMotion::Wheel(_)))
    }

    /// Returns `true` when the armed retained scroll viewport has an active vertical `WheelEase`
    /// glide driving presenter animation frames.
    #[inline]
    pub(super) fn wheel_ease_pose_active(&self) -> bool {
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
        if (self.motion.anim_sources() & !AnimSource::SCROLL) != 0 {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        if self.motion.rewind().is_some()
            || !self.scroll.requests.is_empty()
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
        let scale = f64::from(self.env.scale * self.zoom());
        curve.follow(st.offset);
        if curve.target() > st.max || (stick && curve.ends_at_end() && curve.target() < st.max) {
            curve.retarget(st.max, scale);
        }
        curve.advance(f64::from(dt), false);
        let raw = curve.value().clamp(0.0, st.max);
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

        self.verify_armed_virtual_window_live(armed, Some((st.x.offset, next_y)))?;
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
    /// inside [`crate::present::VirtualWindowCertificate`] and `PaintedCoverage`.
    pub(super) fn can_pose_only_wheel_ease(
        &self,
        armed: &ArmedPoseLayer,
    ) -> Result<bool, PoseRejectReason> {
        self.preview_wheel_ease_for_pose(armed, None)
            .map(|opt| opt.is_some())
    }

    /// Advances an active `WheelEase` on the armed retained viewport by one frame step and stages
    /// its `ScrollDelta` onto `PresentBridge`, returning a rollback token so any downstream failure
    /// restores runtime and presenter state verbatim.
    pub(super) fn advance_wheel_ease_for_pose(
        &mut self,
        explicit_dt_s: Option<f64>,
    ) -> Result<Option<WheelEasePoseStep>, PoseRejectReason> {
        let Some(armed) = self
            .paint
            .present
            .as_deref()
            .filter(|b| b.has_base_stream() && b.contents.len() == 1)
            .and_then(|b| b.armed_pose_layer().copied())
        else {
            return Ok(None);
        };
        let preview = match self.preview_wheel_ease_for_pose(&armed, explicit_dt_s) {
            Ok(Some(p)) => p,
            Ok(None) => return Ok(None),
            Err(reason) => {
                if let Some(bridge) = self.paint.present.as_deref_mut() {
                    bridge.record_pose_wheel_frame();
                    if reason == PoseRejectReason::OutsidePaintedCoverage {
                        bridge.request_same_gesture_rearm();
                    } else {
                        bridge.clear_lazy_pose_arm();
                    }
                    let _ = bridge.invalidate_pose(reason, None, Vec2::ZERO);
                }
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
        let (rollback, new_offset, delta, moved, deferred_hand) = {
            let Some(st) = self.scroll.scrolls.get_mut(&preview.id) else {
                return Err(PoseRejectReason::NoArmedLayer);
            };
            let prev_x = st.x.offset;
            let prev_y = st.offset;
            let prev_offset = Vec2::new(prev_x as f32, prev_y as f32);
            let new_offset = Vec2::new(prev_x as f32, preview.next_y as f32);
            let delta = Vec2::new(0.0, (preview.next_y - prev_y) as f32);
            let moved = (preview.next_y - prev_y).abs() > 1e-6;
            let deferred_hand = (track_hand && preview.dt > 0.0 && (moved || !preview.lands))
                .then_some((preview.id, next_clock));
            let rollback = WheelEasePoseRollback {
                id: preview.id,
                layer_id: armed.layer_id,
                prev_offset,
                delta,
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
            (rollback, new_offset, delta, moved, deferred_hand)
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

        if !self.route_wheel_to_retained_pose(preview.id, new_offset, delta, moved) {
            self.rollback_wheel_ease_pose(
                rollback,
                PoseRejectReason::OutsidePaintedCoverage,
                false,
            );
            return Err(PoseRejectReason::OutsidePaintedCoverage);
        }
        Ok(Some(WheelEasePoseStep {
            rollback,
            deferred_hand,
        }))
    }

    pub(super) fn rollback_wheel_ease_pose(
        &mut self,
        rb: WheelEasePoseRollback,
        reason: PoseRejectReason,
        revert_bridge_delta: bool,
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
                if rb.delta != Vec2::ZERO {
                    let _ = bridge.send_property(
                        PropertyUpdate::ScrollDelta {
                            id: rb.layer_id,
                            delta: Vec2::new(-rb.delta.x, -rb.delta.y),
                        },
                        now_s,
                    );
                }
                let _ = bridge.invalidate_pose(reason, Some(rb.prev_offset), Vec2::ZERO);
            }
        }
    }

    /// Recomputes and arms the earliest scroll/chrome hold wake across all viewports without
    /// clobbering unrelated loop or caret wakes.
    pub(super) fn sync_retained_scroll_hold_wake(&mut self) {
        let now = self.now_clock();
        let phased_hold_due = (self.pointer.hover_held() && self.tracks_hand_scroll_hover())
            .then(|| self.scroll.wheel_phased_hover_hold_due(now))
            .flatten();
        let chrome_hold_due = self
            .paint
            .present
            .as_deref()
            .and_then(|b| b.contents.first().map(|c| c.root_node))
            .and_then(|root| self.tree.node_index.get(&root).copied())
            .and_then(|vi| {
                self.tree.nodes[vi]
                    .cold
                    .get()
                    .and_then(|c| c.rare.get())
                    .and_then(|r| r.scroll_chrome.as_ref())
                    .and_then(|d| d.post_pose_hold_wake_at(self.clock))
            });
        let earliest_hold_due = self
            .scroll
            .scrolls
            .values()
            .flat_map(|st| [st.nudge.due(), st.hand.due()])
            .flatten()
            .chain(phased_hold_due)
            .chain(chrome_hold_due)
            .min_by(f64::total_cmp);
        self.wake_for_scroll_hold(earliest_hold_due);
    }

    /// Updates every captured descendant read-only `El::drawn_rect_into` target inside active
    /// retained layers to match `frame` via `Live::store_quiet` (zero `live_pending` wakes).
    pub(super) fn sync_captured_drawn_rects_for_frame(
        &self,
        frame: &crate::present::PresentedFrame,
    ) {
        for group in self.paint.keep.retained.drawn_rect_groups() {
            let Some(sample) = frame.layer(group.layer_id) else {
                continue;
            };
            let dx = sample.snapped_translation.x
                - (sample.snapped_scroll_offset.x - group.base_scroll_offset.x);
            let dy = sample.snapped_translation.y
                - (sample.snapped_scroll_offset.y - group.base_scroll_offset.y);
            for (base, live) in self.paint.keep.retained.drawn_rect_slice(group) {
                if !live.source.has_active_subscribers() {
                    live.store_quiet([base[0] + dx, base[1] + dy, base[2], base[3]]);
                }
            }
        }
    }

    /// Returns `true` when every captured descendant `El::drawn_rect_into` target on the active
    /// retained layer still has zero visual `El::live_*` subscribers across all windows.
    #[inline]
    pub(super) fn captured_drawn_rects_unsubscribed(&self) -> bool {
        self.paint.keep.retained.all_drawn_rects_unsubscribed()
    }

    pub(super) fn capture_retained_drawn_rects(
        &mut self,
        cap: &OpenRetainedCapture,
        base_scroll_offset: Vec2,
    ) {
        let lists = self.node_lists();
        if lists.drawn_rect.is_empty() {
            return;
        }
        let skip_root = cap.fixed_viewport_box || self.tree.nodes[cap.node_index].scroll.is_some();
        let mut entries: Vec<([f32; 4], crate::Live<[f32; 4]>)> = Vec::new();
        for &j in &lists.drawn_rect {
            let in_posed = if j == cap.node_index {
                !skip_root
            } else {
                j > cap.node_index && self.is_descendant_of(j, cap.node_index)
            };
            if !in_posed || self.subtree_exiting(j) {
                continue;
            }
            let Some(&base_rect) = self.paint.drawn.get(j) else {
                continue;
            };
            let Some(live) = self.tree.nodes[j]
                .handlers
                .get()
                .and_then(|h| h.drawn_rect.as_ref())
            else {
                continue;
            };
            if !live.source.has_active_subscribers() {
                entries.push((base_rect, live.clone()));
            }
        }
        if !entries.is_empty() {
            self.paint.keep.retained.push_drawn_rect_group(
                cap.spec.id,
                base_scroll_offset,
                entries,
            );
        }
    }

    /// Computes the admissible vertical scroll-offset interval `(min, min_inc, max, max_inc)`
    /// around `ref_y` for scroll viewport `viewport_idx`, intersecting detached `stick_bottom`
    /// (`y < st.max - 1.0`) and declarative root threshold observers (`on_at_bottom`,
    /// `on_far_from_bottom`, `on_near_top`).
    pub(super) fn compute_viewport_threshold_bounds_at(
        &self,
        viewport_idx: usize,
        scroll_max_y: f64,
        ref_y: f64,
        require_unpinned: Option<&crate::runtime::ScrollState>,
    ) -> Result<(f64, bool, f64, bool), ()> {
        let Some(node) = self.tree.nodes.get(viewport_idx) else {
            return Err(());
        };
        let Some(sc) = node.scroll else {
            return Ok((f64::NEG_INFINITY, true, f64::INFINITY, true));
        };
        if !ref_y.is_finite() || !scroll_max_y.is_finite() {
            return Err(());
        }
        if let Some(st) = require_unpinned
            && (st.laid().is_some() || st.slack.height() != 0.0 || st.slack.moving())
        {
            return Err(());
        }
        let mut lo = f64::NEG_INFINITY;
        let mut lo_inc = true;
        let mut hi = f64::INFINITY;
        let mut hi_inc = true;
        let mut intersect_lo = |bound: f64, inc: bool| {
            if bound > lo {
                lo = bound;
                lo_inc = inc;
            } else if bound == lo {
                lo_inc &= inc;
            }
        };
        let mut intersect_hi = |bound: f64, inc: bool| {
            if bound < hi {
                hi = bound;
                hi_inc = inc;
            } else if bound == hi {
                hi_inc &= inc;
            }
        };

        let at_cut = scroll_max_y - crate::runtime::scroll::bottom::AT_BOTTOM;
        if sc.stick_bottom {
            if require_unpinned.is_some_and(crate::runtime::ScrollState::pinned) || ref_y >= at_cut
            {
                return Err(());
            }
            intersect_hi(at_cut, false);
        }

        if let Some(h) = node.handlers.get() {
            if h.on_at_bottom.is_some() {
                if ref_y >= at_cut {
                    intersect_lo(at_cut, true);
                } else {
                    intersect_hi(at_cut, false);
                }
            }
            if let Some((min, basis, _)) = &h.on_far_from_bottom {
                let thresh = f64::from(self.far_from_bottom_threshold(viewport_idx, *min, basis));
                if !thresh.is_finite() {
                    return Err(());
                }
                let far_now = scroll_max_y - ref_y > thresh;
                let mut cut = scroll_max_y - thresh;
                if far_now {
                    while cut > f64::NEG_INFINITY && !(scroll_max_y - cut.next_down() > thresh) {
                        cut = cut.next_down();
                    }
                    intersect_hi(cut, false);
                } else {
                    while cut < f64::INFINITY && (scroll_max_y - cut > thresh) {
                        cut = cut.next_up();
                    }
                    intersect_lo(cut, true);
                }
            }
            if let Some((threshold, _)) = &h.on_near_top {
                let thresh = f64::from(threshold.max(0.0));
                if !thresh.is_finite() {
                    return Err(());
                }
                if ref_y < thresh {
                    intersect_hi(thresh, false);
                } else {
                    intersect_lo(thresh, true);
                }
            }
        }

        if lo > hi || (lo == hi && !(lo_inc && hi_inc)) {
            return Err(());
        }
        Ok((lo, lo_inc, hi, hi_inc))
    }

    #[inline]
    pub(super) fn compute_viewport_threshold_bounds(
        &self,
        viewport_idx: usize,
        st: &crate::runtime::ScrollState,
    ) -> Result<(f64, bool, f64, bool), ()> {
        self.compute_viewport_threshold_bounds_at(viewport_idx, st.max, st.offset, Some(st))
    }
}
