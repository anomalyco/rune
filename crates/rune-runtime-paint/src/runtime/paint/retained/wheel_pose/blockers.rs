//! Scoped pose-blocker predicates, stationary chrome effect disjointness checks, and pre-poll /
//! benign-cursor preservation helpers for GPU pose-only retained scrolling.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use rune_motion::{NodeId, Vec2, snap::grid};

use crate::present::{PosePlan, PoseRejectReason, PresentBridge, PresentRect};
use crate::runtime::{AnimSource, RuntimeCore};

/// Paced ambient loop / icon sources (e.g. 30 Hz spinners/shimmers) that may coexist with
/// `PoseOnly` between wake ticks or when all active loops are offloaded to Core Animation.
#[doc(hidden)] pub const PACED_LOOP_ANIM_SOURCES: u16 =
    AnimSource::LOOP | AnimSource::ICON_ANIM;

/// Transient per-frame sources that still force a `Full` frame with `DisarmAndRearm` when active
/// without permanently blocking lazy pose arming across a scroll gesture.
const TRANSIENT_POSE_ANIM_SOURCES: u16 =
    AnimSource::TRACKS | AnimSource::VIRTUAL_FILL | AnimSource::LIVE;

#[path = "chrome_effects.rs"]
mod chrome_effects;
use chrome_effects::{rect_contains, rect_finite, rects_disjoint};

#[inline]
fn present_rect_to_px(rect: PresentRect, scale: f32) -> [f32; 4] {
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    [
        rect.x * s,
        rect.y * s,
        rect.right() * s,
        rect.bottom() * s,
    ]
}

impl PaintRetainedWheelPoseBlockersCoreExt for RuntimeCore {
    /// Returns `true` when all active ambient loops are offloaded to Core Animation
    /// (`host_dot_cycles`) with zero CPU-patched loops, GPU dot cycles, or animated icons.
    #[inline]
    fn all_loops_ca_offloaded(&self) -> bool {
        !self.paint.host_dot_cycles.is_empty()
            && !self.motion.loops_active()
            && self.motion.loops_is_empty()
            && self.paint.keep.or_init().cycles.dot_cycle_count == 0
            && self.paint.keep.or_init().cycles.dot_cycles.is_empty()
            && self.paint.keep.or_init().cycles.icons.is_empty()
            && !self.paint.animated_icons()
    }

    /// Returns `true` when `AnimSource::LOOP | AnimSource::ICON_ANIM` are paced (not due on this
    /// frame, or within the bounded active-scroll deferral window) or fully offloaded to Core
    /// Animation (`host_dot_cycles`).
    #[inline]
    fn paced_loops_exempt_for_pose_frame(&self, now_clock: f64) -> bool {
        self.all_loops_ca_offloaded()
            || (!self.motion.loops_active()
                && !self.paint.animated_icons()
                && self.motion.loop_wake().is_none_or(|w| {
                    w.0 > now_clock || super::guard::can_defer_ambient_loop_wake(self, now_clock)
                }))
    }

    /// `AnimSource` bitmask permitted during a `PoseOnly` frame at `now_clock`.
    #[inline]
    fn pose_frame_allowed_anim_sources(
        &self,
        now_clock: f64,
    ) -> u16 {
        if self.paced_loops_exempt_for_pose_frame(now_clock) {
            AnimSource::SCROLL | PACED_LOOP_ANIM_SOURCES
        } else {
            AnimSource::SCROLL
        }
    }

    /// Node index range of the currently armed retained layer when versioned shapes exist.
    #[inline]
    fn armed_retained_node_range(
        &self,
    ) -> Option<std::ops::Range<usize>> {
        if !self.tree.has_versioned_shapes() {
            return None;
        }
        self.paint
            .present
            .as_deref()
            .and_then(|bridge| bridge.armed_pose_layer())
            .and_then(|armed| self.tree.node_index.get(&armed.root_node).copied())
            .map(|root| root..self.tree.subtree_end(root) + 1)
    }

    /// Earliest non-`poll` deadline included in `poll_wake_deadline()` (touch/pointer holds,
    /// gesture arena, tooltip/help, key repeat/keymap, paste queue).
    #[inline]
    fn non_frame_poll_wake_deadline(&self) -> Option<f64> {
        [
            self.pointer.touch_hold_deadline(),
            self.pointer.touch_press_delay_deadline(),
            self.pointer.mouse_long_press_deadline(),
            self.pointer.gesture_arena_deadline(),
            self.pointer.help_wake_deadline(self.clock),
            self.pointer.press_repeat_deadline(),
            self.kbd.keymap.pending_deadline(),
            self.edit.paste_queue.pending_deadline(),
        ]
        .into_iter()
        .flatten()
        .min_by(f64::total_cmp)
    }

    /// Returns `true` when every stationary chrome `LayerMaskDraw`, `LayerDropShadowDraw`, and
    /// `LayerMotionBlurDraw` is strictly disjoint from (or, for masks/drop shadows, an invariant
    /// outer wrapper around) the armed/candidate retained layer scissor and never spans into or
    /// encloses the retained instance range.
    fn pose_chrome_effect_rects_clear(
        &self,
        target_viewport: Option<NodeId>,
    ) -> bool {
        if self.paint.layer_masks.is_empty()
            && self.paint.layer_drop_shadows.is_empty()
            && self.paint.layer_motion_blurs.is_empty()
            && self.paint.backdrop_filters.is_empty()
            && self.paint.materials.is_empty()
        {
            return true;
        }
        let Some((outer_clip_px, retained_span)) = self.pose_target_clip_and_span(target_viewport)
        else {
            return false;
        };
        if !rect_finite(outer_clip_px)
            || outer_clip_px[2] <= outer_clip_px[0]
            || outer_clip_px[3] <= outer_clip_px[1]
        {
            return false;
        }
        for mask in &self.paint.layer_masks {
            if !self.layer_instance_disjoint_from_retained(mask.layer_instance, retained_span) {
                return false;
            }
            let rect = [
                mask.box_rect[0],
                mask.box_rect[1],
                mask.box_rect[0] + mask.box_rect[2],
                mask.box_rect[1] + mask.box_rect[3],
            ];
            if !rects_disjoint(rect, outer_clip_px) && !rect_contains(rect, outer_clip_px) {
                return false;
            }
        }
        for ds in &self.paint.layer_drop_shadows {
            if !self.layer_instance_disjoint_from_retained(ds.layer_instance, retained_span) {
                return false;
            }
            let box_rect = [
                ds.box_rect[0],
                ds.box_rect[1],
                ds.box_rect[0] + ds.box_rect[2],
                ds.box_rect[1] + ds.box_rect[3],
            ];
            let reach_rect = [
                ds.box_rect[0] - ds.reach_px[0],
                ds.box_rect[1] - ds.reach_px[1],
                ds.box_rect[0] + ds.box_rect[2] + ds.reach_px[2],
                ds.box_rect[1] + ds.box_rect[3] + ds.reach_px[3],
            ];
            if !rects_disjoint(reach_rect, outer_clip_px)
                && !rect_contains(box_rect, outer_clip_px)
            {
                return false;
            }
        }
        for mb in &self.paint.layer_motion_blurs {
            if !self.layer_instance_disjoint_from_retained(mb.layer_instance, retained_span) {
                return false;
            }
            let smear_rect = [
                mb.box_rect[0] - mb.reach_px[0],
                mb.box_rect[1] - mb.reach_px[1],
                mb.box_rect[0] + mb.box_rect[2] + mb.reach_px[0],
                mb.box_rect[1] + mb.box_rect[3] + mb.reach_px[1],
            ];
            if !rects_disjoint(smear_rect, outer_clip_px) {
                return false;
            }
        }
        chrome_effects::materials_and_backdrop_filters_clear(
            self,
            outer_clip_px,
            retained_span,
            target_viewport,
        )
    }

    fn pose_target_clip_and_span(
        &self,
        target_viewport: Option<NodeId>,
    ) -> Option<([f32; 4], Option<(usize, usize)>)> {
        let vp = PresentRect::new(0.0, 0.0, self.viewport.0, self.viewport.1);
        if let Some(bridge) = self.paint.present.as_deref() {
            if let Some(armed) = bridge.armed_pose_layer() {
                let outer_clip_px = bridge
                    .latest_frame()
                    .and_then(|f| f.layer(armed.layer_id).copied())
                    .and_then(|sample| {
                        rune_present::composite::sample_outer_clip_px(
                            &sample,
                            armed.viewport,
                            armed.dpi_scale,
                        )
                    })
                    .or_else(|| {
                        armed
                            .base_bounds
                            .intersect(armed.viewport)
                            .map(|r| present_rect_to_px(r, armed.dpi_scale))
                    })?;
                let start = armed.prefix_end as usize;
                let end = start
                    .saturating_add(armed.retained_len as usize)
                    .saturating_add(usize::from(armed.fade_count()));
                return Some((outer_clip_px, Some((start, end))));
            }
            if bridge.contents.len() == 1 {
                let content = &bridge.contents[0];
                if target_viewport.is_none_or(|id| content.root_node == id) {
                    let outer_clip_px = bridge
                        .latest_frame()
                        .and_then(|f| f.layer(content.layer_id).copied())
                        .and_then(|sample| {
                            rune_present::composite::sample_outer_clip_px(
                                &sample,
                                vp,
                                content.dpi_scale,
                            )
                        })
                        .or_else(|| {
                            content
                                .base_bounds
                                .intersect(content.base_clip)
                                .and_then(|r| r.intersect(vp))
                                .map(|r| present_rect_to_px(r, content.dpi_scale))
                        })?;
                    let start = content.z_slot.min(bridge.base_instances.len());
                    let end = start
                        .saturating_add(content.instances.len())
                        .saturating_add(usize::from(content.fade_count()));
                    return Some((outer_clip_px, Some((start, end))));
                }
            }
        }
        let vp_id = target_viewport?;
        let &vi = self.tree.node_index.get(&vp_id)?;
        let drawn = self.paint.drawn.get(vi).copied()?;
        let rect = PresentRect::new(drawn[0], drawn[1], drawn[2], drawn[3]).intersect(vp)?;
        Some((present_rect_to_px(rect, self.env.scale), None))
    }

    fn layer_instance_disjoint_from_retained(
        &self,
        layer_inst: u32,
        retained_span: Option<(usize, usize)>,
    ) -> bool {
        let Some((r_start, r_end)) = retained_span else {
            return true;
        };
        let idx = layer_inst as usize;
        if idx >= r_end {
            return true;
        }
        if idx >= r_start {
            return false;
        }
        let Some(slice) = self.instances.get(idx..r_start) else {
            return false;
        };
        let mut depth = 0usize;
        for inst in slice {
            match inst.kind() {
                Some(rune_paint::Kind::Layer) => depth += 1,
                Some(rune_paint::Kind::LayerEnd) => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return true;
                    }
                }
                _ => {}
            }
        }
        depth == 0
    }

    /// Returns `true` when a persistent per-frame blocker is active that would immediately reject
    /// `PoseOnly` again on the very next frame, preventing `ArmAndDraw -> Disarm` thrashing.
    #[inline]
    fn has_continuous_pose_blocker(&self) -> bool {
        !super::super::latch::used() || self.has_continuous_pose_blocker_for(None)
    }

    #[inline]
    fn prepare_pose_arm_staging(&mut self) -> bool {
        super::super::latch::used() && super::guard::prepare_pose_arm_staging(self)
    }

    /// Like [`Self::has_continuous_pose_blocker`], optionally scoping stationary chrome effect
    /// disjointness checks against `target_viewport` during pass-through pre-arming.
    #[inline]
    fn has_continuous_pose_blocker_for(
        &self,
        target_viewport: Option<NodeId>,
    ) -> bool {
        if self.host.renderer_kind.is_cpu() {
            return true;
        }
        let capture_blocks = if self.touch_pan_active() {
            self.pointer.has_non_pan_capture()
        } else {
            self.pointer.captured()
        };
        if capture_blocks
            || self.pointer.drags_open > 0
            || self.has_active_drag_out()
            || self.text_selection().is_some_and(|(_, r)| !r.is_empty())
        {
            return true;
        }
        let now_clock = self.now_clock();
        let mut exempt_anim = AnimSource::SCROLL | TRANSIENT_POSE_ANIM_SOURCES;
        if self.paced_loops_exempt_for_pose_frame(now_clock)
            || (!self.motion.loops_active()
                && !self.paint.animated_icons()
                && self.ambient.is_some())
        {
            exempt_anim |= PACED_LOOP_ANIM_SOURCES;
        }
        self.reduced_motion
            || self.settled
            || self.time_scale <= 0.0
            || self.has_dirty_active_shape()
            || (self.motion.anim_sources() & !exempt_anim) != 0
            || self.edit.caret_blink.is_pulsing()
            || !self.surfaces.is_empty()
            || !self.paint.element_shaders.is_empty()
            || !self.paint.layer_scroll_fade_blurs.is_empty()
            || !self.pose_chrome_effect_rects_clear(target_viewport)
            || !self.paint.effect_backdrops.is_empty()
            || self.has_post_composite_overlays()
    }

    /// Returns `true` when a paced 30 Hz `loop_wake` tick legitimately preempted an armed frame
    /// without mutating the runtime or posed retained layer, so disarming does not increment
    /// `consecutive_zero_pose_arms`.
    fn is_transient_paced_loop_wake_tick(&self) -> bool {
        let now_clock = self.now_clock();
        self.motion.loop_wake().is_some_and(|w| w.0 <= now_clock)
            && !self.needs_commit()
            && !self.has_pending_input()
            && !self.live_pending()
            && !self.has_dirty_active_or_retained_shape(self.armed_retained_node_range())
            && !self.motion.loops_active()
            && !self.paint.animated_icons()
    }

    /// Returns `true` when the runtime is otherwise ready for `PoseOnly` and the only runtime
    /// blocker is a due `frame` poll wake (`poll.cadence` / `wake_after`), or when the runtime is
    /// already `PoseOnly`-ready and the host wants to drain a pure `app_wake_pending`.
    #[cold] #[inline(never)] #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn can_pre_poll_for_pose_impl(&self, app_wake_pending: bool) -> bool {
        let now_clock = self.now_clock();
        let frame_poll_due = self
            .frame
            .next_wake_deadline(self.clock)
            .is_some_and(|due| due <= now_clock);
        if !frame_poll_due && !app_wake_pending {
            return false;
        }
        self.can_pose_only_frame_with_options(false, true).is_ok()
    }

    /// Runs a due `poll` step before deciding `FrameDecision::PoseOnly` vs `Full` when an armed
    /// retained layer is otherwise ready for `PoseOnly`.
    ///
    /// Returns `true` if `poll` mutated state or requested full-frame work (leaving
    /// `TimerWake::Asked` armed so the ensuing `Full` frame never double-polls), or `false` if
    /// the poll was a pure no-op (re-arming subsequent wakes from the poll clock so `PoseOnly`
    /// proceeds without disarming).
    #[cold] #[inline(never)] #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn pre_poll_for_pose_impl(&mut self, app: &mut dyn crate::runtime::AppDriver) -> bool {
        if !self.any_wheel_ease_active()
            && let Err((reason, ran)) = self.try_slide_armed_visible_rows_for_pose(app)
        {
            let _ = self.finish_pose_slide_reject(None, reason, ran);
            return true;
        }
        let saved_clock = self.clock;
        let keep_scroll_clock = self.any_wheel_ease_active() || self.touch_coast_animating();
        let stale = self.poll_alone(app);
        let steps = self
            .frame
            .pending
            .has_immediate_wake_at(self.clock, self.frame.wall_now_ns(self.clock));
        let retained_range = self.armed_retained_node_range();
        let needs_full = stale
            || self.needs_commit()
            || self.has_pending_input()
            || self.live_pending()
            || self.has_dirty_active_or_retained_shape(retained_range)
            || self.host.window_frame.is_some()
            || self.host.window_opacity.is_some()
            || steps
            || (self.commit.virtual_fill.resuming(self.clock)
                && !self.armed_scrollport_sole_virtual_fill())
            || self.commit.virtual_items.fill_resuming(self.clock);
        if !needs_full {
            // Schedule pending wakes immediately while arming `TimerWake::Asked` so any late
            // `PoseOnly` rejection falling back to `FrameDecision::Full` on this frame never
            // double-polls in `frame_step`; `step_retained_pose_only_inner` clears it on `Ok`.
            self.frame.schedule_pending_wakes_from(self.clock);
        }
        self.resting_wake_frame(true);
        if !needs_full && keep_scroll_clock {
            self.clock = saved_clock;
        }
        needs_full
    }

    /// Like [`Self::step_retained_pose_only`], passing `app` so a certified virtual list's
    /// read-only `on_visible_rows` callback can slide `VirtualWindowCertificate` bounds in-place
    /// without breaking out of `PoseOnly`.
    #[cold] #[inline(never)] #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn step_retained_pose_only_with_driver_impl(
        &mut self,
        app: &mut dyn crate::runtime::AppDriver,
        target_size_px: [u32; 2],
        atlas_epoch: u64,
        binding_epoch: u64,
    ) -> Result<PosePlan, PoseRejectReason> {
        self.step_retained_pose_only_inner(
            Some(app),
            None,
            target_size_px,
            atlas_epoch,
            binding_epoch,
        )
    }

    /// Synchronously delivers `on_visible_rows` for an armed virtual list whose scroll offset
    /// crossed a mounted row boundary while staying inside `painted_interval`, remount edges, and
    /// threshold bounds.
    ///
    /// - If the callback returns `false` and produces zero runtime/`Tx`/`Live` mutations, slides
    ///   `VirtualWindowCertificate` in-place and returns `Ok(())` so `PoseOnly` continues with zero
    ///   rebuild.
    /// - If it returns `true` or mutates any state, updates `v.reported_visible` (preventing
    ///   double-fire on the fallback frame), marks `commit.dirty` / merges `Tx`, and returns
    ///   `Err(PoseRejectReason::UnrelatedDirtyOrCommit)` so the host falls back to `Full`.
    fn try_slide_armed_visible_rows_for_pose(
        &mut self,
        app: &mut dyn crate::runtime::AppDriver,
    ) -> Result<(), (PoseRejectReason, bool)> {
        let Some(armed) = self
            .paint
            .present
            .as_deref()
            .and_then(PresentBridge::armed_pose_layer)
            .cloned()
        else {
            return Ok(());
        };
        let Some(cert) = &armed.virtual_window else {
            return Ok(());
        };
        if !cert.has_visible_rows_observer {
            return Ok(());
        }
        let Some(st) = self.scroll.scrolls.get(&armed.root_node) else {
            return Err((PoseRejectReason::GenerationMismatch, false));
        };
        let (sx, sy) = (st.x.offset, st.offset);
        let max_y = cert.scroll_max_y_pt;
        if !max_y.is_finite() || max_y < 0.0 {
            return Err((PoseRejectReason::GenerationMismatch, false));
        }
        let snapped_raw = f64::from(grid(sy as f32, armed.dpi_scale));
        if !sy.is_finite() || !snapped_raw.is_finite() {
            return Err((PoseRejectReason::OutsidePaintedCoverage, false));
        }
        let sy_cl = sy.clamp(0.0, max_y);
        let lo = cert.list_offset_at(sy_cl);
        let snapped_y = snapped_raw.clamp(0.0, max_y);
        let snapped_lo = cert.list_offset_at(snapped_y);
        if cert.preserves_visible_range_at(lo) && cert.preserves_visible_range_at(snapped_lo) {
            return Ok(());
        }
        self.verify_armed_virtual_window_live_for_slide(&armed, Some((sx, sy)))
            .map_err(|r| (r, false))?;
        let Some((first_vis, end_vis)) = cert.visible_range_at(sy_cl) else {
            return Err((PoseRejectReason::OutsidePaintedCoverage, false));
        };
        let Some(&list_idx) = self.tree.node_index.get(&cert.list_node) else {
            return Err((PoseRejectReason::GenerationMismatch, false));
        };
        let list_path = self.tree.nodes[list_idx].path.clone();

        let dirty0 = self.commit.dirty;
        let relayout0 = self.commit.relayout;
        let live_pending0 = self.live_pending();
        let pending_input0 = self.has_pending_input();
        let needs_commit0 = self.needs_commit();
        let window_frame0 = self.host.window_frame;
        let window_opacity0 = self.host.window_opacity;
        let retained_range = self.armed_retained_node_range();
        let dirty_shape0 = self.has_dirty_active_or_retained_shape(retained_range.clone());

        let mut obs_tx = crate::Tx::default();
        let res = self.run_action(
            app,
            crate::runtime::Action::VisibleRows(list_path.clone(), first_vis..end_vis),
            None,
            None,
            &mut obs_tx,
        );
        if let Some(v) = self.commit.virtuals.get_mut(list_path.as_str()) {
            v.reported_visible = Some(first_vis..end_vis);
        }
        self.frame
            .queue
            .retain(|a| !matches!(a, crate::runtime::Action::VisibleRows(p, _) if *p == list_path));

        let tx_mutated = tx_has_pose_mutations(&obs_tx);
        let mutated = res.ran
            || res.shared
            || tx_mutated
            || self.commit.dirty != dirty0
            || self.commit.relayout != relayout0
            || self.live_pending() != live_pending0
            || self.has_pending_input() != pending_input0
            || self.needs_commit() != needs_commit0
            || self.host.window_frame != window_frame0
            || self.host.window_opacity != window_opacity0
            || self.has_dirty_active_or_retained_shape(retained_range) != dirty_shape0;
        if mutated {
            if res.ran {
                self.commit.dirty = true;
            }
            if res.shared {
                app.notify_state_changed();
            }
            if tx_mutated {
                crate::runtime::input::action::merge(&mut self.frame.pending, obs_tx);
            }
            return Err((PoseRejectReason::UnrelatedDirtyOrCommit, true));
        }
        if !self
            .paint
            .present
            .as_deref_mut()
            .is_some_and(|b| b.slide_armed_visible_rows_at(first_vis, end_vis, lo, snapped_lo))
        {
            return Err((PoseRejectReason::OutsidePaintedCoverage, true));
        }
        Ok(())
    }

    fn finish_pose_slide_reject(
        &mut self,
        wheel_step: Option<super::WheelEasePoseStep>,
        reason: PoseRejectReason,
        observer_ran: bool,
    ) -> PoseRejectReason {
        if let Some(ws) = wheel_step {
            if !observer_ran {
                self.rollback_wheel_ease_pose(ws.rollback, reason, true, true);
                return reason;
            }
            // Observer already delivered for the stepped candidate offset and updated
            // `v.reported_visible`: keep `st.offset`/`st.mode` at the candidate offset so
            // `frame_step`'s `report_visible_rows` never contradicts or double-fires on fallback.
            self.clock = ws.rollback.clock;
            self.sync_retained_scroll_hold_wake();
        }
        if let Some(bridge) = self.paint.present.as_deref_mut() {
            if reason == PoseRejectReason::OutsidePaintedCoverage {
                bridge.request_same_gesture_rearm();
            } else {
                bridge.clear_lazy_pose_arm();
            }
            let _ = bridge.invalidate_pose(reason, None, Vec2::ZERO);
        }
        reason
    }

    /// Synchronizes scroll threshold and visible-row observers ahead of `build()` when scroll
    /// moved in `step_motion`, so `VirtualWindowCertificate` certifies on the very first frame and
    /// `self.frame.queue` stays empty for `maybe_stage_arm_retained_pose`.
    #[cold]
    #[inline(never)]
    fn sync_scroll_observers_before_build(
        &mut self,
        app: &mut dyn crate::runtime::AppDriver,
        completions_queued: bool,
        observer_snaps: bool,
        sources: &mut u16,
        waits: &mut Option<f64>,
        animating: &mut bool,
    ) -> bool {
        let allow_visible =
            usize::from(self.frame.visible_rows_followups) < crate::runtime::layout_read::PASSES;
        self.report_at_bottom();
        self.report_near_top();
        if allow_visible {
            let _ = self.report_visible_rows();
        }
        let mut obs_tx = crate::Tx::default();
        let (mut dirty, mut shared, mut visible_dirty) = (false, false, false);
        for q in std::mem::take(&mut self.frame.queue) {
            let is_visible = matches!(
                q.action,
                crate::runtime::Action::VisibleRows(..)
                    | crate::runtime::Action::FullyVisibleRows(..)
                    | crate::runtime::Action::VisibleRowsDetail(..)
            );
            if (allow_visible && is_visible)
                || matches!(
                    q.action,
                    crate::runtime::Action::AtBottom(..)
                        | crate::runtime::Action::FarFromBottom(..)
                        | crate::runtime::Action::NearTop(..)
                )
            {
                let res = self.run_action(app, q.action, None, None, &mut obs_tx);
                dirty |= res.ran;
                visible_dirty |= is_visible && res.ran;
                shared |= res.shared;
            } else {
                self.frame.queue.push_queued(q);
            }
        }
        if shared {
            app.notify_state_changed();
        }
        let mut needs_followup = false;
        if dirty {
            if self.layout_feedback_open() {
                self.count_layout_echo(true, false);
                let mut follow_tx = crate::Tx {
                    commit: if self.settled {
                        crate::el::Commit::SettleKeepScroll
                    } else if observer_snaps {
                        crate::el::Commit::Instant
                    } else {
                        crate::el::Commit::Animate
                    },
                    preserve_scroll_slack: true,
                    ..crate::Tx::default()
                };
                crate::runtime::input::action::merge(&mut follow_tx, obs_tx);
                self.commit.dirty = false;
                self.commit.set_state_unchanged(false);
                if visible_dirty {
                    self.frame.visible_rows_followups =
                        self.frame.visible_rows_followups.saturating_add(1);
                }
                self.commit_for(app, &follow_tx, crate::runtime::CommitWhy::LAYOUT);
                self.apply_keeps(app);
                self.scene.present();
                self.paint
                    .record_moved(self.scene.paint_changed().iter().copied());
                self.commit.sync_scene_gauge(&self.scene);
                let running = self.scene.store().running();
                *waits = running.then(|| self.scene.store().waiting_until()).flatten();
                if running && waits.is_none() {
                    *sources |= AnimSource::TRACKS;
                    *animating = true;
                }
            } else {
                self.commit.dirty = true;
                crate::runtime::input::action::merge(&mut self.frame.pending, obs_tx);
                needs_followup = true;
            }
        } else {
            crate::runtime::input::action::merge(&mut self.frame.pending, obs_tx);
        }
        if self.live_pending() {
            self.sync_scroll_updates(app, completions_queued, sources, waits, animating);
            self.paint
                .record_moved(self.scene.paint_changed().iter().copied());
        }
        needs_followup
    }

    #[inline]
    fn has_active_pose_scroll_gesture(&self) -> bool {
        self.wheel_gesture_active()
            || self.has_active_scroll_coast()
            || self.scroll.has_active_wheel_ease()
            || self.touch_coast_animating()
    }

    /// Returns `true` when a pass-through `Full` paint should retain `same_gesture_rearm` across
    /// virtual overscan fill, sticky clamping, or an active wheel/ease/coast scroll gesture.
    fn should_preserve_gesture_rearm_on_empty(
        &self,
        bridge: &PresentBridge,
        had_lazy_rearm: bool,
    ) -> bool {
        if !had_lazy_rearm {
            return false;
        }
        if self.passthrough_scrollport_virtual_filling(bridge)
            || self.passthrough_scrollport_sticky_clamped(bridge)
        {
            return true;
        }
        self.has_active_pose_scroll_gesture()
            && !self.has_continuous_pose_blocker()
            && bridge.frame_captures.iter().any(|c| {
                matches!(
                    c,
                    crate::present::CapturedLayer::Fallback { traits, .. } if traits.is_eligible()
                )
            })
    }

    /// Keeps `same_gesture_rearm` alive across mid-gesture `Full` overscan splice frames until
    /// either `ArmAndDraw` succeeds or the wheel gesture, wheel ease, and touch coast end.
    fn preserve_gesture_rearm_after_splice(
        &self,
        bridge: &mut PresentBridge,
        had_lazy_rearm: bool,
    ) {
        if had_lazy_rearm
            && self.has_active_pose_scroll_gesture()
            && bridge.armed_pose_layer().is_none()
            && !self.has_continuous_pose_blocker()
        {
            bridge.request_same_gesture_rearm();
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedWheelPoseBlockersCoreExt {
    fn all_loops_ca_offloaded(&self) -> bool;
    fn paced_loops_exempt_for_pose_frame(&self, now_clock: f64) -> bool;
    fn pose_frame_allowed_anim_sources(&self, now_clock: f64) -> u16;
    fn armed_retained_node_range(&self) -> Option<std::ops::Range<usize>>;
    fn non_frame_poll_wake_deadline(&self) -> Option<f64>;
    fn pose_chrome_effect_rects_clear(&self, target_viewport: Option<NodeId>) -> bool;
    fn pose_target_clip_and_span(&self, target_viewport: Option<NodeId>) -> Option<([f32; 4], Option<(usize, usize)>)>;
    fn layer_instance_disjoint_from_retained(&self, layer_inst: u32, retained_span: Option<(usize, usize)>) -> bool;
    fn has_continuous_pose_blocker(&self) -> bool;
    fn prepare_pose_arm_staging(&mut self) -> bool;
    fn has_continuous_pose_blocker_for(&self, target_viewport: Option<NodeId>) -> bool;
    fn is_transient_paced_loop_wake_tick(&self) -> bool;
    fn can_pre_poll_for_pose_impl(&self, app_wake_pending: bool) -> bool;
    fn pre_poll_for_pose_impl(&mut self, app: &mut dyn crate::runtime::AppDriver) -> bool;
    fn step_retained_pose_only_with_driver_impl(&mut self, app: &mut dyn crate::runtime::AppDriver, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason>;
    fn try_slide_armed_visible_rows_for_pose(&mut self, app: &mut dyn crate::runtime::AppDriver) -> Result<(), (PoseRejectReason, bool)>;
    fn finish_pose_slide_reject(&mut self, wheel_step: Option<super::WheelEasePoseStep>, reason: PoseRejectReason, observer_ran: bool) -> PoseRejectReason;
    fn sync_scroll_observers_before_build(&mut self, app: &mut dyn crate::runtime::AppDriver, completions_queued: bool, observer_snaps: bool, sources: &mut u16, waits: &mut Option<f64>, animating: &mut bool) -> bool;
    fn has_active_pose_scroll_gesture(&self) -> bool;
    fn should_preserve_gesture_rearm_on_empty(&self, bridge: &PresentBridge, had_lazy_rearm: bool) -> bool;
    fn preserve_gesture_rearm_after_splice(&self, bridge: &mut PresentBridge, had_lazy_rearm: bool);
}

#[inline]
fn tx_has_pose_mutations(tx: &crate::Tx) -> bool {
    tx.cold.is_some()
        || !tx.wakes.is_empty()
        || tx.request_poll
        || tx.relayout
        || tx.polled_change
        || tx.asked_motion
        || tx.blur
        || tx.pointer_mode_set.is_some()
        || tx.motion.is_some()
        || tx.color_motion.is_some()
        || tx.has_arming_wakes()
}