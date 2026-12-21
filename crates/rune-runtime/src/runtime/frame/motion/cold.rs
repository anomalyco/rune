//! Outlined cold helpers for `RuntimeCore::step_motion`.
//!
//! Keeps rare motion-stepping branches (trace metadata updates, flight pruning, gate-flipped
//! re-latching, uncovered virtual-scroll commits, resident cache idle invalidation, idle-build
//! skip wakes, keep-compensation repaints, edge-scroll repaints, and motion/scroll wake arming)
//! out of line so the main `step_motion` body stays small for fast WebAssembly compilation.

use super::*;

impl RuntimeCore {
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn trace_scene_nodes_cold(&mut self) {
        for node in &self.tree.nodes {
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
        chrome_hold_wake: Option<f64>,
    ) -> bool {
        self.motion.set_non_text_fill_animating(animating);
        if hooks::paint::step_retired_text(self, true) {
            self.motion.add_anim_sources(AnimSource::TEXT_FILL);
            animating = true;
        }
        let phased_hold_wake = (self.pointer.hover_held() && self.tracks_hand_scroll_hover())
            .then(|| self.scroll.wheel_phased_hover_hold_due(self.clock))
            .flatten();
        let scroll_hold_wake = [hold_wake, phased_hold_wake, chrome_hold_wake]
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
            }
            if self.project_kept_chrome(instant_scroll) {
                *chrome_projected = true;
                self.sync_scroll_updates(app, completions_queued, sources, waits, animating);
                self.paint
                    .record_moved(self.scene.paint_changed().iter().copied());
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
        }
        if !forced_off && hooks::paint::can_reuse_keep_same_frame(&self.paint) {
            hooks::paint::advance_keep_frame(&mut self.paint);
        }
        self.motion.sync_live_anim_source((*sources & AnimSource::LIVE) != 0);
        let repaint_anim = hooks::paint::build(self);
        *build_anim |= repaint_anim;
        *post_anim |= repaint_anim;
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn finish_motion_wakes_cold(
        &mut self,
        waits: Option<f64>,
        animating: bool,
        reveals: bool,
        told_scroll: bool,
        chrome_projected: bool,
        hold_wake: Option<f64>,
        chrome_hold_wake: Option<f64>,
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
        let chrome_hold_wake = if !told_scroll && !chrome_projected {
            chrome_hold_wake
        } else {
            self.earliest_chrome_hold_wake_at(self.now_clock().max(self.clock))
        };
        let phased_hold_wake = (self.pointer.hover_held() && self.tracks_hand_scroll_hover())
            .then(|| self.scroll.wheel_phased_hover_hold_due(self.clock))
            .flatten();
        let scroll_hold_wake = [hold_wake, phased_hold_wake, chrome_hold_wake]
            .into_iter()
            .flatten()
            .min_by(f64::total_cmp);
        if scroll_hold_wake.is_some() {
            self.wake_for_scroll_hold(scroll_hold_wake);
        }
    }

    /// Whether any viewport scrolled during this frame, including final settling ticks (where
    /// `scroll_anim` just dropped to `false`) and instant `finish_scroll_requests` jumps.
    /// When an outer frame ID is active, skips re-checking layout reads on later non-scroll
    /// frames even while `frame_scroll_motion` remains latched.
    #[inline]
    pub(super) fn scroll_moved_for_layout_reads(
        &self,
        scroll_anim: bool,
        scroll_clamped: bool,
        snap_moved: bool,
    ) -> bool {
        if scroll_anim || scroll_clamped || snap_moved {
            return true;
        }
        let frame_id = self.frame.last_outer_frame_id();
        if frame_id != 0 && self.scroll.scroll_motion_frame == frame_id {
            return true;
        }
        self.scroll
            .scrolls
            .values()
            .any(|st| st.user_direct || (frame_id == 0 && st.frame_scroll_motion))
    }

    /// Re-commits at most once per frame when post-commit scroll motion crossed a layout-read
    /// threshold (such as a quantized `window_layout_with` band), before `paint::build` runs.
    /// Uses an unprompted commit so swapped band content snaps without enter/exit transitions
    /// while leaving unrelated active streaming growth and `fold_glide` springs intact.
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn recommit_after_scroll_reads_cold(
        &mut self,
        app: &mut dyn AppDriver,
        completions_queued: bool,
        sources: &mut u16,
        waits: &mut Option<f64>,
        animating: &mut bool,
    ) {
        if self.commit.layout_seen.scroll_read_recommitted {
            return;
        }
        let frame_id = self.frame.last_outer_frame_id();
        if !self.layout_feedback_open()
            && frame_id != 0
            && self.scroll.scroll_motion_frame == frame_id
        {
            self.commit
                .step_feedback(crate::runtime::layout_read::FeedbackEvent::Reopened);
        }
        if !self.layout_reads_moved() {
            return;
        }
        self.commit.layout_seen.scroll_read_recommitted = true;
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
        self.commit_for(app, &follow_tx, crate::runtime::CommitWhy::READ);
        self.apply_keeps(app);
        self.step_scroll(0.0);
        if std::mem::take(&mut self.scroll.clamp_pending)
            && !self.commit.virtuals.is_empty()
            && self.virtual_viewport_uncovered()
        {
            self.commit_uncovered_virtual_scroll_cold(app);
        }
        self.sync_scroll_updates(app, completions_queued, sources, waits, animating);
        hooks::paint::record_moved_slice(&mut self.paint, self.scene.paint_changed());
        self.commit.sync_scene_gauge(&self.scene);
    }
}