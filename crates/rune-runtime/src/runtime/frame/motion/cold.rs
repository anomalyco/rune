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
}