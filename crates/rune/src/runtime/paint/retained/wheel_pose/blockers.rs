//! Scoped pose-blocker predicates, stationary chrome effect disjointness checks, and pre-poll /
//! benign-cursor preservation helpers for GPU pose-only retained scrolling.

use rune_motion::NodeId;

use crate::present::PresentRect;
use crate::runtime::{AnimSource, RuntimeCore};

/// Paced ambient loop / icon sources (e.g. 30 Hz spinners/shimmers) that may coexist with
/// `PoseOnly` between wake ticks or when all active loops are offloaded to Core Animation.
pub(in crate::runtime::paint::retained) const PACED_LOOP_ANIM_SOURCES: u16 =
    AnimSource::LOOP | AnimSource::ICON_ANIM;

/// Transient per-frame sources that still force a `Full` frame with `DisarmAndRearm` when active
/// without permanently blocking lazy pose arming across a scroll gesture.
const TRANSIENT_POSE_ANIM_SOURCES: u16 =
    AnimSource::TRACKS | AnimSource::VIRTUAL_FILL | AnimSource::LIVE;

#[inline]
fn rect_finite(r: [f32; 4]) -> bool {
    r[0].is_finite() && r[1].is_finite() && r[2].is_finite() && r[3].is_finite()
}

#[inline]
fn rects_disjoint(a: [f32; 4], b: [f32; 4]) -> bool {
    rect_finite(a)
        && rect_finite(b)
        && (a[2] <= b[0] || a[0] >= b[2] || a[3] <= b[1] || a[1] >= b[3])
}

#[inline]
fn rect_contains(outer: [f32; 4], inner: [f32; 4]) -> bool {
    rect_finite(outer)
        && rect_finite(inner)
        && outer[0] <= inner[0]
        && outer[1] <= inner[1]
        && outer[2] >= inner[2]
        && outer[3] >= inner[3]
}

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

impl RuntimeCore {
    /// Returns `true` when all active ambient loops are offloaded to Core Animation
    /// (`host_dot_cycles`) with zero CPU-patched loops, GPU dot cycles, or animated icons.
    #[inline]
    pub(in crate::runtime::paint::retained) fn all_loops_ca_offloaded(&self) -> bool {
        !self.paint.host_dot_cycles.is_empty()
            && !self.motion.loops_active()
            && self.motion.loops_is_empty()
            && self.paint.keep.cycles.dot_cycle_count == 0
            && self.paint.keep.cycles.dot_cycles.is_empty()
            && self.paint.keep.cycles.icons.is_empty()
            && !self.paint.animated_icons()
    }

    /// Returns `true` when `AnimSource::LOOP | AnimSource::ICON_ANIM` are paced (not due on this
    /// frame) or fully offloaded to Core Animation (`host_dot_cycles`).
    #[inline]
    pub(in crate::runtime::paint::retained) fn paced_loops_exempt_for_pose_frame(
        &self,
        now_clock: f64,
    ) -> bool {
        self.all_loops_ca_offloaded()
            || (!self.motion.loops_active()
                && !self.paint.animated_icons()
                && self.motion.loop_wake().is_none_or(|w| w.0 > now_clock))
    }

    /// `AnimSource` bitmask permitted during a `PoseOnly` frame at `now_clock`.
    #[inline]
    pub(in crate::runtime::paint::retained) fn pose_frame_allowed_anim_sources(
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
    pub(in crate::runtime::paint::retained) fn armed_retained_node_range(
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
    pub(in crate::runtime::paint::retained) fn non_frame_poll_wake_deadline(&self) -> Option<f64> {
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
    /// `LayerScrollFadeBlurDraw` is strictly disjoint from (or an invariant outer wrapper around)
    /// the armed/candidate retained layer scissor and never spans into or encloses the retained
    /// instance range.
    pub(in crate::runtime::paint::retained) fn pose_chrome_effect_rects_clear(
        &self,
        target_viewport: Option<NodeId>,
    ) -> bool {
        if self.paint.layer_masks.is_empty()
            && self.paint.layer_drop_shadows.is_empty()
            && self.paint.layer_scroll_fade_blurs.is_empty()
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
        for sfb in &self.paint.layer_scroll_fade_blurs {
            if !self.layer_instance_disjoint_from_retained(sfb.layer_instance, retained_span) {
                return false;
            }
            if !rects_disjoint(sfb.clip_rect, outer_clip_px)
                && !rect_contains(sfb.clip_rect, outer_clip_px)
            {
                return false;
            }
        }
        true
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
                let end = start.saturating_add(armed.retained_len as usize);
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
                    let end = start.saturating_add(content.instances.len());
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
    pub(crate) fn has_continuous_pose_blocker(&self) -> bool {
        self.has_continuous_pose_blocker_for(None)
    }

    /// Like [`Self::has_continuous_pose_blocker`], optionally scoping stationary chrome effect
    /// disjointness checks against `target_viewport` during pass-through pre-arming.
    #[inline]
    pub(in crate::runtime::paint::retained) fn has_continuous_pose_blocker_for(
        &self,
        target_viewport: Option<NodeId>,
    ) -> bool {
        let now_clock = self.now_clock();
        let mut exempt_anim = AnimSource::SCROLL | TRANSIENT_POSE_ANIM_SOURCES;
        if self.all_loops_ca_offloaded()
            || (!self.motion.loops_active()
                && !self.paint.animated_icons()
                && (self.ambient.is_some()
                    || self.motion.loop_wake().is_none_or(|w| w.0 > now_clock)))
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
            || !self.pose_chrome_effect_rects_clear(target_viewport)
            || !self.paint.backdrop_filters.is_empty()
            || !self.paint.materials.is_empty()
            || self.has_post_composite_overlays()
    }

    /// Returns `true` when a paced 30 Hz `loop_wake` tick legitimately preempted an armed frame
    /// without mutating the runtime or posed retained layer, so disarming does not increment
    /// `consecutive_zero_pose_arms`.
    pub(super) fn is_transient_paced_loop_wake_tick(&self) -> bool {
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
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn can_pre_poll_for_pose(&self, app_wake_pending: bool) -> bool {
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
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn pre_poll_for_pose(&mut self, app: &mut dyn crate::runtime::AppDriver) -> bool {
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
            || self.commit.virtual_fill.resuming(self.clock)
            || self.commit.virtual_items.fill_resuming(self.clock);
        self.resting_wake_frame(needs_full);
        if !needs_full && keep_scroll_clock {
            self.clock = saved_clock;
        }
        needs_full
    }

    /// Returns `true` when `TouchKind::Other` (such as a benign 1 px `CursorMoved` pointer jiggle
    /// during active wheel/trackpad scrolling) carries zero pending commits, queued input, active
    /// pointer/drag/selection interaction, or non-deferred hover commits, so `PoseOnly` stays
    /// alive instead of disarming with `UnrelatedDirtyOrCommit`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn can_preserve_pose_across_other_touch(&self) -> bool {
        let Some(bridge) = self.paint.present.as_deref() else {
            return false;
        };
        let Some(armed) = bridge.armed_pose_layer() else {
            return false;
        };
        let active_pose_scroll = bridge.has_pending_pose_wheel()
            || bridge.is_animating()
            || self.wheel_ease_pose_active()
            || self.touch_coast_animating();
        if !active_pose_scroll {
            return false;
        }
        let b = armed.base_bounds;
        let pointer_in_armed = self
            .pointer
            .pos
            .is_some_and(|(x, y)| x >= b.x && x <= b.x + b.w && y >= b.y && y <= b.y + b.h);
        let no_interaction = !self.has_active_pointer_interaction()
            && !self.any_button_down()
            && !self.pointer.captured()
            && self.pointer.drags_open == 0
            && !self.has_active_drag_out()
            && self.pointer.drag_out_request.is_none()
            && self.host.titlebar.action.is_none()
            && self.text_selection().is_none_or(|(_, r)| r.is_empty())
            && !self.keys_queued()
            && !self.drag_ends_pending()
            && !self.needs_commit()
            && !self.has_pending_input()
            && !self.live_pending()
            && !self.has_pending_frame_captures()
            && !self.has_pending_subtree_captures()
            && !self.has_pending_after_presented();
        no_interaction && (self.pointer.hover_held() || pointer_in_armed)
    }
}