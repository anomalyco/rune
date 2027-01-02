//! Outlined cold helpers for `RuntimeCore::step_motion`.
//!
//! Keeps rare motion-stepping branches (trace metadata updates, flight pruning, gate-flipped
//! re-latching, uncovered virtual-scroll commits, resident cache idle invalidation, idle-build
//! skip wakes, keep-compensation repaints, edge-scroll repaints, and motion/scroll wake arming)
//! out of line so the main `step_motion` body stays small for fast WebAssembly compilation.

use super::*;

#[inline]
fn norm_f64_bits(v: f64) -> u64 {
    if v == 0.0 { 0.0_f64.to_bits() } else { v.to_bits() }
}

impl RuntimeCore {
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn trace_scene_nodes_cold(&mut self) {
        for (_, node) in self.tree.walk_nodes() {
            self.scene.trace_name(node.id, node.trace_name);
            self.scene.trace_namespace(node.id, node.trace_namespace);
        }
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn handle_pruned_flights_cold(&mut self) {
        self.update_layer_paint_order();
        if self
            .tree
            .fresh_input_indices()
            .is_none_or(|ix| !ix.modal_nodes.is_empty())
        {
            self.refresh_modal_index();
        }
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn handle_gate_flipped_cold(
        &mut self,
        app: &mut dyn AppDriver,
        animating: &mut bool,
        sources: &mut u16,
        waits: &mut Option<f64>,
    ) {
        let took = self.take_live_wake();
        if self.latch_live(took) {
            *sources |= AnimSource::LIVE;
            *animating = true;
            *waits = None;
        }
        let gate_size = self.apply_live_sizes(app);
        self.finish_live_size_in_motion(app, gate_size, animating, sources);
        self.scene.present();
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn commit_uncovered_virtual_scroll_cold(&mut self, app: &mut dyn AppDriver) {
        self.commit_virtual_scroll(app, &Tx::default());
        self.scene.present();
        self.commit.sync_scene_gauge(&self.scene);
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn invalidate_resident_cache_idle_cold(&mut self) {
        hooks::paint::invalidate_resident_cache_idle(
            &mut self.paint,
            &self.text.atlas.resident_caches,
        );
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn handle_idle_build_skip_wakes_cold(
        &mut self,
        mut animating: bool,
        hold_wake: Option<f64>,
    ) -> bool {
        self.motion.set_non_text_fill_animating(animating);
        if hooks::paint::step_retired_text(self, true) {
            self.motion.add_anim_sources(AnimSource::TEXT_FILL);
            animating = true;
        }
        let phased_hold_wake = (self.pointer.hover_held() && self.tracks_hand_scroll_hover())
            .then(|| self.scroll.wheel_phased_hover_hold_due(self.clock))
            .flatten();
        let scroll_hold_wake = [hold_wake, phased_hold_wake]
            .into_iter()
            .flatten()
            .min_by(f64::total_cmp);
        if scroll_hold_wake.is_some() {
            self.wake_for_scroll_hold(scroll_hold_wake);
        }
        self.commit.sync_scene_gauge(&self.scene);
        animating
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn follow_keeps_repaint_loop_cold(
        &mut self,
        app: &mut dyn AppDriver,
        instant_scroll: bool,
        forced_off: bool,
        completions_queued: bool,
        sources: &mut u16,
        waits: &mut Option<f64>,
        animating: &mut bool,
        build_anim: &mut bool,
        chrome_projected: &mut bool,
    ) {
        let mut kept_moved = false;
        for _ in 0..3 {
            if !self.follow_keeps() {
                break;
            }
            kept_moved = true;
            if self.materialize_eager_scroll_culls() {
                self.paint
                    .record_moved(self.scene.paint_changed().iter().copied());
                hooks::paint::record_origin_moved_slice(&mut self.paint, self.scene.origin_moved());
            }
            if self.project_kept_chrome(instant_scroll) {
                *chrome_projected = true;
                self.sync_scroll_updates(app, completions_queued, sources, waits, animating);
                self.paint
                    .record_moved(self.scene.paint_changed().iter().copied());
                hooks::paint::record_origin_moved_slice(&mut self.paint, self.scene.origin_moved());
            }
            if !forced_off && hooks::paint::can_reuse_keep_same_frame(&self.paint) {
                hooks::paint::advance_keep_frame(&mut self.paint);
            }
            self.motion.sync_live_anim_source((*sources & AnimSource::LIVE) != 0);
            *build_anim |= hooks::paint::build(self);
        }
        // Reconcile synchronous `on_scroll_offset` with post-`follow_keeps()` geometry/source so
        // coexisting `on_scroll_offset` and `on_scroll_offset_tx` receive the same final
        // `ScrollPos` in every frame (already-projected `scroll_chrome` deduplicates cleanly).
        if kept_moved && self.tell_scroll_offsets(instant_scroll) {
            *chrome_projected = true;
            self.sync_scroll_updates(app, completions_queued, sources, waits, animating);
            self.paint
                .record_moved(self.scene.paint_changed().iter().copied());
                hooks::paint::record_origin_moved_slice(&mut self.paint, self.scene.origin_moved());
            if !forced_off && hooks::paint::can_reuse_keep_same_frame(&self.paint) {
                hooks::paint::advance_keep_frame(&mut self.paint);
            }
            self.motion.sync_live_anim_source((*sources & AnimSource::LIVE) != 0);
            *build_anim |= hooks::paint::build(self);
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn edge_scroll_repaint_cold(
        &mut self,
        app: &mut dyn AppDriver,
        instant_scroll: bool,
        forced_off: bool,
        completions_queued: bool,
        sources: &mut u16,
        waits: &mut Option<f64>,
        animating: &mut bool,
        build_anim: &mut bool,
        post_anim: &mut bool,
        chrome_projected: &mut bool,
    ) {
        if self.tell_scroll_offsets(instant_scroll) {
            *chrome_projected = true;
            self.sync_scroll_updates(app, completions_queued, sources, waits, animating);
            self.paint
                .record_moved(self.scene.paint_changed().iter().copied());
                hooks::paint::record_origin_moved_slice(&mut self.paint, self.scene.origin_moved());
        }
        if !forced_off && hooks::paint::can_reuse_keep_same_frame(&self.paint) {
            hooks::paint::advance_keep_frame(&mut self.paint);
        }
        self.motion.sync_live_anim_source((*sources & AnimSource::LIVE) != 0);
        let repaint_anim = hooks::paint::build(self);
        *build_anim |= repaint_anim;
        *post_anim |= repaint_anim;
    }

    /// Folds any fading `El::reveal` started by a post-`reveals_active` recommit or scroll-driven
    /// repaint into `reveals`, `animating`, `non_text_fill`, and `sources`, and drops any stale
    /// `pure_scroll_stamp` captured before the reveal began.
    #[inline]
    pub(super) fn note_fading_reveals(
        &mut self,
        reveals: &mut bool,
        animating: &mut bool,
        non_text_fill: &mut bool,
        sources: &mut u16,
    ) {
        if !*reveals && self.motion.has_fading_reveals(&self.scene) {
            *reveals = true;
            self.paint.spatial.pure_scroll_stamp = None;
            if self.reveal_fps() <= 0.0 {
                *animating = true;
                *non_text_fill = true;
                *sources |= AnimSource::REVEAL;
            }
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn finish_motion_wakes_cold(
        &mut self,
        waits: Option<f64>,
        animating: bool,
        reveals: bool,
        hold_wake: Option<f64>,
        sources: &mut u16,
    ) {
        if let Some(at) = waits {
            self.wake_for_motion(at);
        }
        if !animating
            && !self.scroll.scrolls.is_empty()
            && let Some(at) = self.slack_hold_wake_at()
        {
            self.wake_for_motion(at);
        }
        if reveals && self.reveal_fps() > 0.0 {
            if animating {
                *sources |= AnimSource::REVEAL;
            } else {
                self.wake_for_motion(
                    self.t + (1.0 / f64::from(self.reveal_fps())) * f64::from(self.time_scale),
                );
            }
        }
        if let Some(at) = self.paint.icon_anim_wake() {
            self.wake_for_icon_anim(at);
        }
        let phased_hold_wake = (self.pointer.hover_held() && self.tracks_hand_scroll_hover())
            .then(|| self.scroll.wheel_phased_hover_hold_due(self.clock))
            .flatten();
        let scroll_hold_wake = [hold_wake, phased_hold_wake]
            .into_iter()
            .flatten()
            .min_by(f64::total_cmp);
        if scroll_hold_wake.is_some() {
            self.wake_for_scroll_hold(scroll_hold_wake);
        }
    }

    /// Records an exact, sorted `(node_id, offset_bits, x_shift_bits)` snapshot of all scroll
    /// viewports while `layout_seen` is non-empty (reusing capacity with zero steady-state
    /// allocations). Clears and frees the buffer when no layout reads are registered.
    #[inline]
    #[doc(hidden)] pub fn record_scroll_offsets(&mut self) {
        if self.commit.layout_seen.is_empty() {
            self.commit.layout_seen.clear_scroll_offsets();
            return;
        }
        let out = &mut self.commit.layout_seen.last_scroll_offsets;
        out.clear();
        out.extend(self.scroll.scrolls.iter().map(|(&id, st)| {
            (id.0, norm_f64_bits(st.offset), norm_f64_bits(st.x.shift()))
        }));
        out.sort_unstable_by_key(|&(id, _, _)| id);
        self.commit.layout_seen.has_scroll_offsets = true;
    }

    /// Whether any scroll viewport was added, removed, or moved since the last exact snapshot
    /// (covering glides, wheel eases, momentum, touch, snaps, `scroll_to_bottom_instant`,
    /// reveal/stop/keep shifts, and shrink clamps) with zero collisions and zero allocations.
    #[inline]
    #[doc(hidden)] pub fn scroll_offset_changed_for_reads(&self) -> bool {
        if !self.commit.layout_seen.has_scroll_offsets {
            return !self.scroll.scrolls.is_empty();
        }
        let last = &self.commit.layout_seen.last_scroll_offsets;
        if self.scroll.scrolls.len() != last.len() {
            return true;
        }
        last.iter().any(|&(id, y_bits, x_bits)| {
            self.scroll.scrolls.get(&NodeId(id)).is_none_or(|st| {
                norm_f64_bits(st.offset) != y_bits || norm_f64_bits(st.x.shift()) != x_bits
            })
        })
    }

    /// Non-mutating check run after `tell_scroll_offsets` in case a scroll-tell re-commit clamped
    /// an offset across another layout-read threshold without leaving a pending scroll-tell commit.
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn scroll_reads_changed_after_tell_cold(&mut self) -> bool {
        let pending = self.scroll_offset_changed_for_reads()
            && self.layout_feedback_open()
            && self.layout_reads_moved_peek();
        self.commit.layout_seen.pending_unprompted_scroll_read |= pending;
        pending
    }

    /// Re-commits at most once per outer frame when post-commit scroll motion crossed a layout-read
    /// threshold (such as a quantized `window_layout_with` band), before `tell_scroll_offsets` and
    /// `paint::build`. Returns `true` when a follow-up frame must run to pick up a subsequent
    /// threshold crossing (a later timer substep sharing the same outer frame, or a post-commit
    /// `step_scroll(0.0)` shrink clamp on non-virtual content), setting
    /// `pending_unprompted_scroll_read` so that follow-up remains unprompted even with `INPUT`.
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn recommit_after_scroll_reads_cold(
        &mut self,
        app: &mut dyn AppDriver,
        completions_queued: bool,
        sources: &mut u16,
        waits: &mut Option<f64>,
        animating: &mut bool,
    ) -> bool {
        let frame_id = self.frame.last_outer_frame_id();
        let already_recommitted = if frame_id != 0 {
            self.commit.layout_seen.scroll_read_recommitted_frame == Some(frame_id)
        } else {
            self.commit.layout_seen.scroll_read_recommitted
        };
        if already_recommitted {
            let pending = self.layout_feedback_open() && self.layout_reads_moved_peek();
            self.commit.layout_seen.pending_unprompted_scroll_read |= pending;
            return pending;
        }
        if !self.layout_feedback_open()
            && frame_id != 0
            && self.scroll.scroll_motion_frame == frame_id
        {
            self.commit
                .step_feedback(crate::runtime::layout_read::FeedbackEvent::Reopened);
        }
        if !self.layout_reads_moved() {
            return false;
        }
        self.commit.layout_seen.pending_unprompted_scroll_read = false;
        if frame_id != 0 {
            self.commit.layout_seen.scroll_read_recommitted_frame = Some(frame_id);
        } else {
            self.commit.layout_seen.scroll_read_recommitted = true;
        }
        self.count_layout_echo(true, false);
        let follow_tx = Tx {
            commit: if self.settled {
                crate::el::Commit::SettleKeepScroll
            } else {
                crate::el::Commit::Unprompted
            },
            unprompted: true,
            preserve_scroll_slack: true,
            ..Tx::default()
        };
        let state_unchanged = !self.commit.dirty
            && !self.commit.state_dirty
            && !self.commit.relayout
            && !self.scroll_tell_pending()
            && self.commit.commits > 0;
        self.commit.dirty = false;
        self.commit.set_read_moved(true);
        self.commit.set_state_unchanged(state_unchanged);
        hooks::paint::record_moved_slice(&mut self.paint, self.scene.paint_changed());
        hooks::paint::record_origin_moved_slice(&mut self.paint, self.scene.origin_moved());
        self.commit_for(app, &follow_tx, crate::runtime::CommitWhy::READ);
        self.apply_keeps(app);
        self.step_scroll(0.0);
        let clamped = std::mem::take(&mut self.scroll.clamp_pending);
        if clamped && !self.commit.virtuals.is_empty() && self.virtual_viewport_uncovered() {
            self.commit_uncovered_virtual_scroll_cold(app);
        }
        self.sync_scroll_updates(app, completions_queued, sources, waits, animating);
        hooks::paint::record_moved_slice(&mut self.paint, self.scene.paint_changed());
        hooks::paint::record_origin_moved_slice(&mut self.paint, self.scene.origin_moved());
        self.commit.sync_scene_gauge(&self.scene);
        let pending = (clamped || self.scroll_offset_changed_for_reads())
            && self.layout_feedback_open()
            && self.layout_reads_moved_peek();
        self.commit.layout_seen.pending_unprompted_scroll_read |= pending;
        pending
    }

    /// Synchronizes scroll threshold and visible-row observers ahead of `build()` when scroll
    /// moved in `step_motion`, so `VirtualWindowCertificate` certifies on the very first frame and
    /// `self.frame.queue` stays empty for `maybe_stage_arm_retained_pose`.
    #[cold]
    #[inline(never)]
    pub(super) fn sync_scroll_observers_before_build(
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
        let mut taken = self.take_action_queue().into_vec();
        for q in taken.drain(..) {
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
        self.recycle_action_vec(taken);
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
                hooks::paint::record_moved_slice(&mut self.paint, self.scene.paint_changed());
        hooks::paint::record_origin_moved_slice(&mut self.paint, self.scene.origin_moved());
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
            hooks::paint::record_moved_slice(&mut self.paint, self.scene.paint_changed());
        hooks::paint::record_origin_moved_slice(&mut self.paint, self.scene.origin_moved());
        }
        needs_followup
    }
}
