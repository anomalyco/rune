//! Reuse an unchanged paint pass on quiet timer or ordinary draw frames.
//!
//! When an idle window wakes solely for a background poll timer (e.g. `tab_hibernate.poll`) that
//! neither mutates app state nor lands a commit, animation, scroll, focus, pointer, selection,
//! image, font, or caret-blink change, skipping `self.build()` avoids walking the entire node tree
//! and repainting unkeepable containers (`scroll`, `input`, `links`, ancestor chains) only for
//! `Presented::unchanged_core` to discard the identical instances.

#[path = "idle_paint/stamp.rs"]
#[doc(hidden)] pub mod stamp;

#[doc(hidden)] pub use stamp::IdlePaintStamp;

use super::*;

/// Outcome of [`RuntimeCore::try_skip_idle_build`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum IdleBuildSkip {
    /// Fall back to a full [`RuntimeCore::build`] pass.
    Rebuild,
    /// Skipped `build()` (zero-patch idle/pixels/shape splice or quiet in-place loop/icon patch).
    Skipped { animating: bool },
}

impl RuntimeCore {
    /// Whether any mounted `NativeSurface` carries a pull-driven video player
    /// (`video().is_some()`). Push-driven surfaces (such as embedded browser/office views) never
    /// run `pull_video` during `RuntimeCore::build`: their latest frame is latched later in
    /// `SurfaceRenderer::prepare`, while `Presented` compares `SurfaceStamp::revision` so newly
    /// pushed frames still present.
    #[inline]
    #[doc(hidden)] pub fn has_pull_video_surface(&self) -> bool {
        #[cfg(feature = "media")]
        {
            if !hooks::paint::had_any_surface(&self.paint) && self.surfaces.is_empty() {
                return false;
            }
            crate::runtime::hooks::has_pull_video(&self.surfaces)
        }
        #[cfg(not(feature = "media"))]
        {
            false
        }
    }

    /// Whether all active `scroll.requests.keeps()` are strictly passive and unchanged since the
    /// painted frame, so skipping `build()` (and `follow_keeps()` / `finish_keeps()`) is
    /// indistinguishable from running them. Fails closed if any reveal is active, any keep target
    /// moved by `>= 1/64 pt`, any fold-hold flag or scroll motion is active, or `finish_keeps()`
    /// would prune the keep on this frame.
    fn scroll_keeps_passive_and_unchanged(&self) -> bool {
        if !self.scroll.requests.has_keeps() {
            return true;
        }
        if !self.scroll.requests.glide_reveal_is_idle()
            || self.scroll.requests.reveals().next().is_some()
            || self.paint.drawn.len() != self.tree.slot_cap()
        {
            return false;
        }
        for keep in self.scroll.requests.keeps() {
            if let Some(hold) = &keep.hold
                && (hold.just_finished_give
                    || hold.just_finished_shut_frames > 0
                    || self.fold_header_giving(&hold.path)
                    || self.fold_header_shut(&hold.path))
            {
                return false;
            }
            let Some(i) = self.live_index(&keep.path) else {
                return false;
            };
            let Some(s) = self
                .viewport_of(i)
                .filter(|&s| self.tree.node(s).path == keep.viewport)
            else {
                return false;
            };
            let scale = self.paint.drawn_scale_at(s);
            if scale <= 1e-4 {
                return false;
            }
            let yi = self.spatial_offset_xywh(i, self.paint.drawn[i])[1];
            let ys = self.spatial_offset_xywh(s, self.paint.drawn[s])[1];
            let delta = (yi - ys) / scale - keep.was;
            if !delta.is_finite() || delta.abs() >= 1.0 / 64.0 {
                return false;
            }
            let Some(st) = self.scroll.scrolls.get(&self.tree.node(s).id) else {
                return false;
            };
            if self.pointer.touch_scroll().is_some() {
                return false;
            }
            if st.moving()
                || st.direct()
                || st.coast() != 0.0
                || st.nudge.due().is_some()
                || st.slack.moving()
                || st.slack.height() == 0.0
                || st.slack.hold_wake_at().is_some_and(|at| at <= self.t)
            {
                return false;
            }
        }
        true
    }

    /// Whether any painted `ElementShaderDraw` is dynamic (clock, changed/animating `Live`
    /// uniform, or auxiliary `Pixels` texture) or lacks a verified owning mounted `El::shader`
    /// node, so dynamic or synthetic/orphan shaders fail closed on idle-build skipping while
    /// mounted static or settled non-clock shaders remain eligible.
    #[inline]
    fn has_dynamic_element_shader(&self) -> bool {
        hooks::paint::has_dynamic_or_unowned_element_shader(self)
    }

    /// Universal preconditions shared by zero-patch idle skips, tooltip-fade overlay redraws, and
    /// quiet loop/icon/caret patching.
    fn idle_paint_base_eligible(
        &self,
        allow_slide_moved: bool,
        allow_caret_pulse: bool,
        allow_tooltip_fade: bool,
        allow_tracks: bool,
        allow_hover_held: bool,
    ) -> bool {
        let interaction_active = self.pointer.pos.is_some()
            || self.kbd.focus.keyboard()
            || self.kbd.armed_space.is_held()
            || !self.pointer.active_tracks_empty()
            || self.pointer.captured();
        let paint_ready = if allow_slide_moved {
            hooks::paint::idle_paint_state_ready_ignoring_moved(&self.paint)
        } else {
            hooks::paint::idle_paint_state_ready(&self.paint)
        };
        self.tree.built
            && self.tree.built_matches()
            && !self.text.atlas.missed_this_frame()
            && paint_ready
            && !self.tracing()
            && !hooks::paint::raster_check_on()
            && self.motion.rewind_can_record_unchanged(self.viewport)
            && self.motion.flights().is_empty()
            && self.motion.flying.is_empty()
            && !self.motion.has_fading_reveals(&self.scene)
            && !self
                .motion
                .launches()
                .placeholder_fading(self.t, self.reduced_motion)
            && (allow_tracks || !self.scene.store().running())
            && self.scene.exiting().is_empty()
            && !self.tree.text_fill_due(&self.paint.text_rows)
            && !self.has_pull_video_surface()
            && hooks::paint::idle_fast_base_eligible(
                &self.paint,
                !self.pointer.hover_dirty
                    && (allow_tracks || !self.scene.store().running())
                    && self.frame.queue.is_empty(),
            )
            && !self.paint.repaint_pending
            && !self.paint.videos_active()
            && !self.paint.shader_clocks_active()
            && !self.has_dynamic_element_shader()
            && !self.paint.scale_settling()
            && !self.paint.drawn_rect_wrote
            && (allow_caret_pulse || !self.edit.caret_blink.is_pulsing())
            && !self.edit.app_ime_composing()
            && self.scroll_keeps_passive_and_unchanged()
            && (!interaction_active || !self.pointer.hover_dirty)
            && (allow_hover_held || !self.pointer.hover_held())
            && !self.pointer.any_button_down()
            && !self.pointer_captured()
            && !self.pointer.hover_delays.waiting()
            && (allow_tooltip_fade
                || (!self.tooltip_waiting()
                    && !self.pointer.help_wait_due(self.clock)
                    && !self.pointer.help_leaving()))
            && !self.pointer.press_repeat_waiting()
            && !self.drag_ends_pending()
            && !self.pointer.autoscroll_armed()
            && !self.edit.selectable.edge.running()
            && !self.scroll.drag_edge.running()
            && self.pointer.app_drag.is_idle()
            && !self.pointer.app_drag.has_hover()
            && !self.dragging_files()
            && self.pointer.drag_out_request.is_none()
            && self.host.titlebar.action.is_none()
            && self.edit.text_drag.drop_caret().is_none()
            && crate::app_drag::peek_global().is_none()
    }

    /// Whether the last completed paint pass left the runtime free of any time-varying or
    /// externally-polled paint inputs, so a subsequent quiet frame with an identical
    /// [`IdlePaintStamp`] is guaranteed to emit bit-identical instances and hit tables.
    #[doc(hidden)] pub fn idle_paint_eligible(&self) -> bool {
        self.idle_paint_eligible_inner(false, false, false)
    }

    /// Like [`Self::idle_paint_eligible`], except allowing a steady `self.pointer.hover_held()`
    /// during continuous spatial pure scrolling, plus optional caller-verified `keep.moved` and
    /// strictly-waiting (`Mode::Waiting`) animation tracks. Hover/hold changes still fail closed
    /// via `IdlePaintStamp`, `hover_dirty`, or a due `scroll_hold_wake`.
    #[doc(hidden)] pub fn idle_paint_eligible_for_spatial_scroll(
        &self,
        allow_moved: bool,
        allow_tracks: bool,
    ) -> bool {
        self.idle_paint_eligible_inner(allow_moved, true, allow_tracks)
    }

    fn idle_paint_eligible_with_moved(&self, allow_slide_moved: bool) -> bool {
        self.idle_paint_eligible_inner(allow_slide_moved, false, false)
    }

    fn idle_paint_eligible_inner(
        &self,
        allow_slide_moved: bool,
        allow_hover_held: bool,
        allow_tracks: bool,
    ) -> bool {
        // Inspect each wake lane separately (`raw_loop_wake`, `image_wake`, `scroll_hold_wake`)
        // instead of only the combined min `motion.loop_wake()`, so an earlier `scroll_hold_wake`
        // can never mask (or drop upon expiry) a pending delayed loop wake or animated-image wake.
        let scroll_hold_ok = self
            .motion
            .scroll_hold_wake()
            .is_none_or(|(due, _)| self.clock < due);
        let image_wake_ok = self.motion.image_wake().is_none();
        let caret_blink_ok = self
            .edit
            .caret_blink
            .due()
            .is_none_or(|(_, blink_due)| self.clock + 1e-9 < blink_due);
        let raw_loop_wake_ok = match self.motion.raw_loop_wake() {
            None => caret_blink_ok && self.slack_hold_wake_at().is_none(),
            Some((due, at)) => {
                self.clock < due
                    && (self
                        .edit
                        .caret_blink
                        .due()
                        .is_some_and(|(_, blink_due)| (due - blink_due).abs() < 1e-6)
                        || self
                            .slack_hold_wake_at()
                            .is_some_and(|slack_at| (at - slack_at).abs() < 1e-6)
                        || (allow_tracks
                            && self
                                .paint
                                .spatial
                                .waiting_wake_at
                                .is_some_and(|wait_at| (at - wait_at).abs() < 1e-6)))
            }
        };
        self.idle_paint_base_eligible(
            allow_slide_moved,
            false,
            false,
            allow_tracks,
            allow_hover_held,
        )
            && !self.motion.loops_active()
            && scroll_hold_ok
            && image_wake_ok
            && caret_blink_ok
            && raw_loop_wake_ok
            && !hooks::paint::has_running_painted_loop(self)
            && !self.paint.animated_icons()
            && !self.paint.animated_icons_shown()
            && self.paint.icon_anim_wake().is_none()
    }

    /// Whether the frame is otherwise idle except for an active tooltip fade whose instances sit
    /// strictly at the tail of `self.instances`, allowing an overlay-only redraw without `build()`.
    fn tooltip_fade_only_eligible(&self) -> bool {
        let (start, end) = self.pointer.help_instance_range();
        let fade = if self.reduced_motion { [0.0; 2] } else { self.help_look().fade };
        !self.reduced_motion
            && self.pointer.tooltip_fade_overlay_active(self.clock, fade)
            && !self.pointer.native_help(self.commit.defaults.help.is_some())
            && !self.pointer.help_wait_due(self.clock)
            && start <= end
            && end == self.instances.len()
            && self.idle_paint_base_eligible(false, false, true, false, false)
            && !self.motion.loops_active()
            && !hooks::paint::has_running_painted_loop(self)
            && !self.paint.animated_icons()
            && !self.paint.animated_icons_shown()
            && self.paint.icon_anim_wake().is_none()
            && self.slack_hold_wake_at().is_none()
    }

    /// Attempts to skip [`RuntimeCore::build`] during a quiet resting frame (zero-patch idle
    /// skip, content-only same-size `Pixels` refresh, active/passive versioned-shape splice, or
    /// in-place patching of `loop_step`-compatible loops and animated SVG icons).
    #[inline]
    #[doc(hidden)] pub fn try_skip_idle_build(
        &mut self,
        motion_clean: bool,
        tracks_only: bool,
    ) -> IdleBuildSkip {
        let has_stamp = hooks::paint::clear_last_idle_quiet_skip_and_has_stamp(&mut self.paint);
        if (!motion_clean && !tracks_only) || !has_stamp || !self.frame.queue.is_empty() {
            return IdleBuildSkip::Rebuild;
        }
        self.try_skip_idle_build_active(tracks_only)
    }

    #[inline(never)]
    fn try_skip_idle_build_active(&mut self, tracks_only: bool) -> IdleBuildSkip {
        let fast = hooks::paint::idle_fast_snapshot(&self.paint);
        let headless = fast.headless_step;
        if fast.has_snapshot_recorder || (!headless && fast.headless_geom_only) {
            return IdleBuildSkip::Rebuild;
        }
        let Some(prev) = fast.idle_stamp else {
            return IdleBuildSkip::Rebuild;
        };
        let (headless_geom_only, frame_quiet, frame_pixels_candidate, frame_active_shape_candidate) = (
            fast.headless_geom_only,
            fast.frame_quiet,
            fast.frame_pixels_candidate,
            fast.frame_active_shape_candidate,
        );
        if self.text.has_pending_smoothing_change() || self.help_changes() {
            return IdleBuildSkip::Rebuild;
        }
        if tracks_only || self.frame.frame_quiet_track_live_candidate {
            return if headless {
                IdleBuildSkip::Rebuild
            } else {
                self.try_skip_quiet_loop_build(prev)
            };
        }
        let direct_fill_only = !headless
            && !headless_geom_only
            && self.frame.frame_direct_fill_candidate
            && !self.frame.last_latch_direct_fills.is_empty();
        if direct_fill_only {
            // Bail before `idle_paint_eligible_with_moved` when custom shader/layer/backdrop draws
            // are present so we skip the O(N) owner scans in `cycle/quiet.rs` and `upload_prefix.rs`.
            if !self.paint.has_custom_layer_draws()
                && self.scene.changed_ids().iter().all(|&id| {
                    self.frame
                        .last_latch_direct_fills
                        .binary_search_by_key(&id.0, |&(_, fid)| fid.0)
                        .is_ok()
                })
                && self.idle_paint_eligible_with_moved(true)
            {
                return self.try_skip_direct_live_fill_build(prev);
            }
            return IdleBuildSkip::Rebuild;
        }
        let live_text_only = !headless
            && !headless_geom_only
            && self.frame.live.text_latch.candidate
            && !self.frame.live.text_latch.nodes.is_empty();
        if live_text_only {
            if !self.paint.has_custom_layer_draws()
                && !self.text_epoch_behind()
                && self.scene.changed().is_empty()
                && self.idle_paint_eligible()
            {
                return self.try_skip_live_text_build(prev);
            }
            return IdleBuildSkip::Rebuild;
        }
        if !self.scene.changed().is_empty() || !self.idle_paint_eligible() {
            if headless {
                return IdleBuildSkip::Rebuild;
            }
            if self.scene.changed().is_empty() && self.tooltip_fade_only_eligible() {
                return self.try_repaint_tooltip_overlay(prev);
            }
            return self.try_skip_quiet_loop_build(prev);
        }
        let all_images_current = if headless_geom_only {
            hooks::paint::headless_shown_pixels_current(self)
        } else {
            self.images.all_shown_current()
        };
        let mode = self.paint.passive_shape_mode;
        let dirty_shape = if headless_geom_only {
            hooks::paint::has_dirty_headless_shape(self, mode != crate::el::PassiveShapeMode::Live)
        } else {
            hooks::paint::has_dirty_shape_for_mode(self)
        };
        let idle_quiet = frame_quiet
            && all_images_current
            && matches!(
                mode,
                crate::el::PassiveShapeMode::Hold | crate::el::PassiveShapeMode::Live
            )
            && !dirty_shape;
        let pixels_in_place = !headless
            && !all_images_current
            && frame_pixels_candidate
            && !dirty_shape;
        let passive_only = !headless
            && mode == crate::el::PassiveShapeMode::Live
            && dirty_shape
            && frame_quiet
            && !hooks::paint::has_dirty_active_shape(self);
        let active_only = !headless
            && dirty_shape
            && frame_active_shape_candidate
            && (mode == crate::el::PassiveShapeMode::Hold
                || (mode == crate::el::PassiveShapeMode::Live && !hooks::paint::has_dirty_passive_shape(self)));
        let shape_only = (active_only || passive_only)
            && all_images_current
            && !self.needs_commit()
            && !self.commit.relayout
            && !self.text.async_fallbacks_ready()
            && !self.frame.live_size_springs
            && self.frame.live_size_patches.is_empty()
            && self.frame.live_text_reflows.is_empty();
        if (!idle_quiet && !pixels_in_place && !shape_only) || !self.idle_stamp_scalars_match(prev)
        {
            return IdleBuildSkip::Rebuild;
        }
        let cur = self.compute_idle_paint_stamp();
        if hooks::paint::has_hard_caret_slot(self) && cur.caret_blink_stamp != prev.caret_blink_stamp {
            if headless {
                return IdleBuildSkip::Rebuild;
            }
            return self.try_skip_quiet_loop_build(prev);
        }
        #[cfg(all(
            debug_assertions,
            not(any(feature = "retained-paint", test, feature = "test-helpers")),
        ))]
        if !headless
            && cur.caret_blink_stamp != prev.caret_blink_stamp
            && cur.matches_ignoring_caret_blink(prev)
        {
            crate::runtime::tooling_hooks::retained_paint_caret_blink_fallback();
        }
        if shape_only {
            let spliced = if passive_only {
                cur == prev && self.try_splice_passive_frame()
            } else {
                cur.matches_ignoring_active_shapes(prev) && self.try_splice_active_shapes()
            };
            if !spliced {
                return IdleBuildSkip::Rebuild;
            }
            if let Some(after) = self.text.mask_cache_frame(false) {
                self.schedule_wakes([after]);
            }
            self.motion.set_anim_sources(0);
            self.motion.record_rewind_unchanged_tree(
                self.clock,
                self.viewport,
                &self.tree,
                &self.paint,
            );
            let mut next_stamp = cur;
            next_stamp.active_shape_hash = self.active_shape_hash(true);
            hooks::paint::record_shape_splice_skip(&mut self.paint, next_stamp, active_only);
            return IdleBuildSkip::Skipped { animating: false };
        }
        if cur != prev {
            return IdleBuildSkip::Rebuild;
        }
        if pixels_in_place {
            let Some(updated) = self.images.try_refresh_shown_in_place() else {
                return IdleBuildSkip::Rebuild;
            };
            hooks::paint::refresh_keep_images_and_clear_hold(&mut self.paint, &updated);
            if let Some(after) = self.text.mask_cache_frame(false) {
                self.schedule_wakes([after]);
            }
            hooks::paint::record_idle_skip_hits(&mut self.paint, self.tree.live_len());
            self.motion.set_anim_sources(0);
            self.motion.record_rewind_unchanged_tree(
                self.clock,
                self.viewport,
                &self.tree,
                &self.paint,
            );
            hooks::paint::record_pixels_build_skip(&mut self.paint);
            return IdleBuildSkip::Skipped { animating: false };
        }
        if let Some((_, blink_due)) = self.edit.caret_blink.due()
            && blink_due > self.clock
        {
            self.wake_for_caret_blink(blink_due);
        }
        if let Some(after) = self.text.mask_cache_frame(false) {
            self.schedule_wakes([after]);
        }
        if !hooks::paint::headless_geom_only(&self.paint) {
            let pre = (hooks::paint::paint_count(self), self.instances.len());
            hooks::paint::sync_quiet_idle_upload_prefix(self, &[], pre);
        }
        hooks::paint::record_idle_skip_hits(&mut self.paint, self.tree.live_len());
        self.motion.set_anim_sources(0);
        self.motion.record_rewind_unchanged_tree(
            self.clock,
            self.viewport,
            &self.tree,
            &self.paint,
        );
        hooks::paint::record_quiet_idle_skip(&mut self.paint);
        IdleBuildSkip::Skipped { animating: false }
    }

    /// Patches direct, unsmoothed `El::live_fill` leaf rects in place when no other paint input,
    /// image, versioned shape, or scene node changed, avoiding a full `RuntimeCore::build` walk.
    fn try_skip_direct_live_fill_build(&mut self, prev: IdlePaintStamp) -> IdleBuildSkip {
        let mode = self.paint.passive_shape_mode;
        if !self.images.all_shown_current()
            || !matches!(
                mode,
                crate::el::PassiveShapeMode::Hold | crate::el::PassiveShapeMode::Live
            )
            || hooks::paint::has_dirty_shape_for_mode(self)
            || !self.idle_stamp_scalars_match(prev)
        {
            return IdleBuildSkip::Rebuild;
        }
        let cur = self.compute_idle_paint_stamp();
        if cur != prev || !hooks::paint::try_patch_direct_live_fills(self) {
            return IdleBuildSkip::Rebuild;
        }
        if let Some((_, blink_due)) = self.edit.caret_blink.due()
            && blink_due > self.clock
        {
            self.wake_for_caret_blink(blink_due);
        }
        if let Some(after) = self.text.mask_cache_frame(false) {
            self.schedule_wakes([after]);
        }
        self.motion.set_anim_sources(0);
        self.motion.record_rewind_unchanged_tree(
            self.clock,
            self.viewport,
            &self.tree,
            &self.paint,
        );
        let next_stamp = self.compute_idle_paint_stamp_with_scroll_mix(Some(cur.scroll_mix));
        hooks::paint::set_idle_stamp(&mut self.paint, Some(next_stamp));
        IdleBuildSkip::Skipped { animating: false }
    }

    /// Splices fixed-box `El::live_text` (and non-reflowing `El::live_text_reflow`) glyph
    /// instances in place when no other paint input, image, versioned shape, or scene node changed.
    fn try_skip_live_text_build(&mut self, prev: IdlePaintStamp) -> IdleBuildSkip {
        let mode = self.paint.passive_shape_mode;
        if !self.images.all_shown_current()
            || !matches!(mode, crate::el::PassiveShapeMode::Hold | crate::el::PassiveShapeMode::Live)
            || hooks::paint::has_dirty_shape_for_mode(self)
            || (mode == crate::el::PassiveShapeMode::Hold && hooks::paint::has_dirty_passive_shape(self))
            || !self.idle_stamp_scalars_match_ignoring_live_text(prev)
        {
            return IdleBuildSkip::Rebuild;
        }
        let cur = self.compute_idle_paint_stamp();
        if !cur.matches_ignoring_live_text(prev) || !hooks::paint::try_splice_live_texts(self) {
            return IdleBuildSkip::Rebuild;
        }
        if let Some((_, blink_due)) = self.edit.caret_blink.due() && blink_due > self.clock {
            self.wake_for_caret_blink(blink_due);
        }
        if let Some(after) = self.text.mask_cache_frame(false) { self.schedule_wakes([after]); }
        self.motion.set_anim_sources(0);
        self.motion.record_rewind_unchanged_tree(self.clock, self.viewport, &self.tree, &self.paint);
        let next_stamp = self.compute_idle_paint_stamp_with_scroll_mix(Some(cur.scroll_mix));
        hooks::paint::set_idle_stamp(&mut self.paint, Some(next_stamp));
        IdleBuildSkip::Skipped { animating: false }
    }

    /// Repaints only the trailing tooltip overlay slice via [`RuntimeCore::update_help`] when a
    /// quiet-screen tooltip fade is the sole changing visual, skipping full-tree `build()`.
    fn try_repaint_tooltip_overlay(&mut self, prev: IdlePaintStamp) -> IdleBuildSkip {
        if !hooks::paint::frame_quiet(&self.paint)
            || !self.images.all_shown_current()
            || !matches!(
                self.paint.passive_shape_mode,
                crate::el::PassiveShapeMode::Hold | crate::el::PassiveShapeMode::Live
            )
            || hooks::paint::has_dirty_shape_for_mode(self)
        {
            return IdleBuildSkip::Rebuild;
        }
        if !self.idle_stamp_scalars_match(prev) {
            return IdleBuildSkip::Rebuild;
        }
        let cur = self.compute_idle_paint_stamp();
        if cur != prev {
            return IdleBuildSkip::Rebuild;
        }
        let (base_len, end_len) = self.pointer.help_instance_range();
        if base_len > end_len || end_len != self.instances.len() {
            return IdleBuildSkip::Rebuild;
        }
        self.instances.truncate(base_len);
        self.update_help();
        self.images.end_overlay_frame();
        if self.track_marks {
            self.marks.resize(self.instances.len(), 0);
        }
        if let Some((_, blink_due)) = self.edit.caret_blink.due()
            && blink_due > self.clock
        {
            self.wake_for_caret_blink(blink_due);
        }
        if let Some(after) = self.text.mask_cache_frame(false) {
            self.schedule_wakes([after]);
        }
        hooks::paint::bump_paint_and_invalidate_upload_prefix(&mut self.paint);
        hooks::paint::record_idle_skip_hits(&mut self.paint, self.tree.live_len());
        self.motion.set_anim_sources(0);
        self.motion.record_rewind_unchanged_tree(
            self.clock,
            self.viewport,
            &self.tree,
            &self.paint,
        );
        let next_eligible = !self.text.atlas.missed_this_frame()
            && (self.idle_paint_eligible() || self.tooltip_fade_only_eligible());
        let next_stamp =
            next_eligible.then(|| self.compute_idle_paint_stamp_with_scroll_mix(Some(cur.scroll_mix)));
        hooks::paint::record_tooltip_overlay_skip(&mut self.paint, next_stamp);
        IdleBuildSkip::Skipped { animating: false }
    }

    fn try_skip_quiet_loop_build(&mut self, prev: IdlePaintStamp) -> IdleBuildSkip {
        let has_dirty_shapes = hooks::paint::has_dirty_shape_for_mode(self);
        let quiet_ok =
            hooks::paint::frame_quiet(&self.paint) || self.frame.frame_quiet_track_live_candidate;
        if !quiet_ok
            || !self.images.all_shown_current()
            || !matches!(
                self.paint.passive_shape_mode,
                crate::el::PassiveShapeMode::Hold | crate::el::PassiveShapeMode::Live
            )
            || !self.idle_paint_base_eligible(true, true, false, true, false)
            || !hooks::paint::quiet_scene_and_moved_clean(self)
        {
            return IdleBuildSkip::Rebuild;
        }
        if !hooks::paint::quiet_loop_slots_eligible(self) {
            #[cfg(all(
                debug_assertions,
                not(any(feature = "retained-paint", test, feature = "test-helpers")),
            ))]
            if self.idle_stamp_scalars_match(prev)
                && (self.edit.caret_blink.is_pulsing()
                    || self
                        .edit
                        .caret_blink
                        .due()
                        .is_some_and(|(_, blink_due)| self.clock + 1e-9 >= blink_due)
                    || {
                        let cur = self.compute_idle_paint_stamp();
                        cur.caret_blink_stamp != prev.caret_blink_stamp
                            && cur.matches_ignoring_caret_blink(prev)
                    })
            {
                crate::runtime::tooling_hooks::retained_paint_caret_blink_fallback();
            }
            return IdleBuildSkip::Rebuild;
        }
        if has_dirty_shapes
            && (self.needs_commit()
                || self.commit.relayout
                || self.text.async_fallbacks_ready()
                || self.frame.live_size_springs
                || !self.frame.live_size_patches.is_empty()
                || !self.frame.live_text_reflows.is_empty())
        {
            return IdleBuildSkip::Rebuild;
        }
        if !self.idle_stamp_scalars_match(prev) {
            return IdleBuildSkip::Rebuild;
        }
        let cur = self.compute_idle_paint_stamp();
        let ignore_active_shapes = has_dirty_shapes && hooks::paint::has_dirty_active_shape(self);
        let ignore_hard_caret = hooks::paint::has_hard_caret_slot(self);
        let stamp_ok = if !ignore_active_shapes && !ignore_hard_caret {
            cur == prev
        } else {
            let (mut a, mut b) = (cur, prev);
            if ignore_active_shapes {
                a.active_shape_hash = 0;
                b.active_shape_hash = 0;
            }
            if ignore_hard_caret {
                a.caret_blink_stamp = 0;
                b.caret_blink_stamp = 0;
            }
            a == b
        };
        if !stamp_ok {
            return IdleBuildSkip::Rebuild;
        }
        let (atlas_before, outlines_before) = (
            self.text.atlas.rasterized(),
            self.text.atlas.outlines.generation(),
        );
        let Some(animating) = hooks::paint::try_patch_quiet_loops(self, has_dirty_shapes) else {
            return IdleBuildSkip::Rebuild;
        };
        let mut next_stamp = cur;
        let atlas_after = self.text.atlas.rasterized();
        if atlas_after != atlas_before {
            next_stamp.atlas_rasterized = atlas_after;
        }
        let outlines_after = self.text.atlas.outlines.generation();
        if outlines_after != outlines_before {
            next_stamp.outlines_gen = outlines_after;
        }
        next_stamp.caret_blink_stamp = self.compute_caret_blink_stamp();
        next_stamp.active_shape_hash = self.active_shape_hash(true);
        hooks::paint::record_quiet_loop_skip(&mut self.paint, next_stamp);
        IdleBuildSkip::Skipped { animating }
    }

    /// Updates the cached [`IdlePaintStamp`] after a full [`RuntimeCore::build`] completes.
    #[doc(hidden)] pub fn record_idle_paint_stamp(
        &mut self,
        other_anim: bool,
        animating: bool,
        build_anim: bool,
    ) {
        let is_snap = hooks::paint::is_snapshot(&self.paint);
        let fast = hooks::paint::idle_fast_snapshot(&self.paint);
        let (headless_geom_only, headless_step, has_snapshot_recorder) =
            (fast.headless_geom_only, fast.headless_step, fast.has_snapshot_recorder);
        let dirty_active_shape = if headless_geom_only {
            hooks::paint::has_dirty_headless_shape(self, true)
        } else {
            hooks::paint::has_dirty_active_shape(self)
        };
        let images_current = if headless_geom_only {
            hooks::paint::headless_shown_pixels_current(self)
        } else {
            self.images.all_shown_current()
        };
        let base_ok = (!is_snap || headless_step || has_snapshot_recorder)
            && !build_anim
            && self.frame.queue.is_empty()
            && !dirty_active_shape
            && !self.text.has_pending_smoothing_change()
            && images_current;
        let quiet_allowed_sources = AnimSource::LOOP
            | AnimSource::ICON_ANIM
            | AnimSource::CARET_PULSE
            | AnimSource::TRACKS
            | AnimSource::LIVE;
        let has_quiet_tracks = !self.scene.store().has_pending_sets()
            && ((self.motion.anim_sources() & (AnimSource::TRACKS | AnimSource::LIVE)) != 0
                || self.scene.store().running());
        let only_quiet_anim = !other_anim
            || ((self.edit.caret_blink.is_pulsing() || has_quiet_tracks)
                && (self.motion.anim_sources() & !quiet_allowed_sources) == 0);
        let eligible = base_ok
            && ((!animating
                && (self.idle_paint_eligible()
                    || (!is_snap && self.tooltip_fade_only_eligible())))
                || (!is_snap
                    && only_quiet_anim
                    && self.idle_paint_base_eligible(true, true, false, true, false)
                    && hooks::paint::quiet_moved_clean(self)
                    && {
                        #[cfg(all(
                            debug_assertions,
                            not(any(feature = "retained-paint", test, feature = "test-helpers")),
                        ))]
                        if animating && self.edit.caret_blink.is_pulsing() {
                            crate::runtime::tooling_hooks::retained_paint_caret_blink_fallback();
                        }
                        hooks::paint::quiet_loop_slots_eligible(self)
                    }));
        let stamp = eligible.then(|| self.compute_idle_paint_stamp());
        hooks::paint::set_idle_stamp(&mut self.paint, stamp);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn idle_skip_counts(&self) -> (u64, u64, u64) {
        hooks::paint::idle_skip_counts(&self.paint)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn clear_idle_stamp_for_test(&mut self) {
        hooks::paint::clear_idle_stamp(&mut self.paint);
    }
}
