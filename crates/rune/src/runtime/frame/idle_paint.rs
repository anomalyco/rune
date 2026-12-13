//! Reuse an unchanged paint pass on quiet timer or ordinary draw frames.
//!
//! When an idle window wakes solely for a background poll timer (e.g. `tab_hibernate.poll`) that
//! neither mutates app state nor lands a commit, animation, scroll, focus, pointer, selection,
//! image, font, or caret-blink change, skipping `self.build()` avoids walking the entire node tree
//! and repainting unkeepable containers (`scroll`, `input`, `links`, ancestor chains) only for
//! `Presented::unchanged_core` to discard the identical instances.

use std::hash::{Hash, Hasher};

use super::*;

/// Outcome of [`RuntimeCore::try_skip_idle_build`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IdleBuildSkip {
    /// Fall back to a full [`RuntimeCore::build`] pass.
    Rebuild,
    /// Skipped `build()` (zero-patch idle/pixels/shape splice or quiet in-place loop/icon patch).
    Skipped { animating: bool },
}

/// Compact snapshot of every external paint input read by [`RuntimeCore::build`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime) struct IdlePaintStamp {
    commits: u64,
    nodes_gen: u64,
    node_count: usize,
    build_gen: u64,
    live_text_gen: u64,
    live_layout_gen: u64,
    composition_gen: u64,
    touch_selection_rev: u64,
    scale_bits: u32,
    viewport_bits: [u32; 2],
    window_scale_bits: u32,
    text_emit_key: u64,
    atlas_rasterized: u64,
    atlas_resets: u64,
    outlines_gen: u64,
    icon_swap_id: u64,
    image_max_side: u32,
    image_layout_gen: u64,
    active_shape_hash: u64,
    caret_blink_stamp: u64,
    state_hash: u64,
}

impl IdlePaintStamp {
    #[inline]
    fn matches_ignoring_active_shapes(self, other: Self) -> bool {
        Self {
            active_shape_hash: 0,
            ..self
        } == Self {
            active_shape_hash: 0,
            ..other
        }
    }
}

impl RuntimeCore {
    /// Whether any mounted `NativeSurface` carries a pull-driven video player
    /// (`video().is_some()`). Push-driven surfaces (such as embedded browser/office views) never
    /// run `pull_video` during `RuntimeCore::build`: their latest frame is latched later in
    /// `SurfaceRenderer::prepare`, while `Presented` compares `SurfaceStamp::revision` so newly
    /// pushed frames still present.
    #[inline]
    pub(crate) fn has_pull_video_surface(&self) -> bool {
        #[cfg(feature = "media")]
        {
            if !self.paint.fast.had_any_surface && self.surfaces.is_empty() {
                return false;
            }
            self.surfaces.iter().any(|s| s.surface.video().is_some())
        }
        #[cfg(not(feature = "media"))]
        {
            let _ = self.paint.fast.had_any_surface;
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
            || self.paint.drawn.len() != self.tree.nodes.len()
        {
            return false;
        }
        for keep in self.scroll.requests.keeps() {
            if let Some(hold) = &keep.hold
                && (hold.just_finished_give
                    || hold.just_finished_shut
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
                .filter(|&s| self.tree.nodes[s].path == keep.viewport)
            else {
                return false;
            };
            let scale = self.paint.drawn_scale_at(s);
            if scale <= 1e-4 {
                return false;
            }
            let delta = (self.paint.drawn[i][1] - self.paint.drawn[s][1]) / scale - keep.was;
            if !delta.is_finite() || delta.abs() >= 1.0 / 64.0 {
                return false;
            }
            let Some(st) = self.scroll.scrolls.get(&self.tree.nodes[s].id) else {
                return false;
            };
            if st.moving()
                || st.direct()
                || st.coast() != 0.0
                || st.held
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

    /// Universal preconditions shared by zero-patch idle skips, tooltip-fade overlay redraws, and
    /// quiet loop/icon/caret patching.
    fn idle_paint_base_eligible(
        &self,
        allow_slide_moved: bool,
        allow_caret_pulse: bool,
        allow_tooltip_fade: bool,
    ) -> bool {
        let interaction_active = self.pointer.pos.is_some()
            || self.kbd.focus.keyboard()
            || !self.pointer.active_tracks_empty()
            || self.pointer.captured();
        let paint_ready = if allow_slide_moved {
            self.paint.idle_paint_state_ready_ignoring_moved()
        } else {
            self.paint.idle_paint_state_ready()
        };
        self.tree.built
            && self.tree.built_matches()
            && !self.text.atlas.missed_this_frame()
            && paint_ready
            && !self.tracing()
            && !raster_check::on()
            && self.motion.rewind_can_record_unchanged(self.viewport)
            && self.motion.flights().is_empty()
            && self.motion.flying.is_empty()
            && !self.motion.has_fading_reveals(&self.scene)
            && !self
                .motion
                .launches()
                .placeholder_fading(self.t, self.reduced_motion)
            && !self.scene.store().running()
            && self.scene.exiting().is_empty()
            && !self.text_fill_due()
            && !self.has_pull_video_surface()
            && !self.paint.fast.had_unkeepable_image
            && !self.paint.fast.image_resume_pending
            && (!self.paint.fast.last_build_interaction
                || (!self.pointer.hover_dirty
                    && !self.scene.store().running()
                    && self.frame.queue.is_empty()))
            && !self.paint.videos_active()
            && !self.paint.shader_clocks_active()
            && !self.paint.scale_settling()
            && !self.paint.drawn_rect_wrote
            && (allow_caret_pulse || !self.edit.caret_blink.is_pulsing())
            && !self.edit.app_ime_composing()
            && self.scroll_keeps_passive_and_unchanged()
            && (!interaction_active || !self.pointer.hover_dirty)
            && !self.pointer.hover_held()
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
    fn idle_paint_eligible(&self) -> bool {
        // A future hard-blink caret wake (`BlinkEffect::WakeAt`) lives in `motion.loop_wake`.
        // Permit skipping while `self.clock < due` and the sole armed wake matches `caret_blink.due()`,
        // keeping the armed wake intact across skipped quiet frames.
        let loop_wake_ok = match self.motion.loop_wake() {
            None => true,
            Some((due, at)) => {
                self.clock < due
                    && (self
                        .edit
                        .caret_blink
                        .due()
                        .is_some_and(|(_, blink_due)| (due - blink_due).abs() < 1e-6)
                        || self
                            .slack_hold_wake_at()
                            .is_some_and(|slack_at| (at - slack_at).abs() < 1e-6))
            }
        };
        self.idle_paint_base_eligible(false, false, false)
            && !self.motion.loops_active()
            && loop_wake_ok
            && !self.paint.fast.had_painted_loop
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
            && self.idle_paint_base_eligible(false, false, true)
            && !self.motion.loops_active()
            && !self.paint.fast.had_painted_loop
            && !self.paint.animated_icons()
            && !self.paint.animated_icons_shown()
            && self.paint.icon_anim_wake().is_none()
            && self.slack_hold_wake_at().is_none()
    }

    fn compute_idle_paint_stamp(&self) -> IdlePaintStamp {
        let mut h = rune_motion::Fx::default();
        (
            self.paint.srgb_blend,
            self.transparent,
            self.track_marks,
            self.reduced_motion,
            self.host.system_reduced_transparency,
            self.env.system_dark,
            self.host.window_focused,
            self.host.nonactivating_overlay,
            self.host.window_resting,
            self.paint.material_flags_bits(),
            self.paint.max_native_materials(),
            self.text.smoothing,
        )
            .hash(&mut h);
        (
            self.time_scale.to_bits(),
            self.text.font_smoothing(),
            self.host.page.is_some(),
            self.images.animated_images_paused(),
            self.host.system_invert_colors,
        )
            .hash(&mut h);
        let (page_win_top, page_win_h) = self.page_window();
        for v in [
            self.root_y_offset(),
            self.page_scroll_y(),
            page_win_top,
            page_win_h,
        ] {
            h.write_u32(v.to_bits());
        }
        for c in self.clear_color() {
            h.write_u32(c.to_bits());
        }
        self.kbd.focus.path().hash(&mut h);
        (
            self.kbd.focus.keyboard(),
            self.kbd.focus.shown(),
            self.kbd.focus.entered_by_keys(),
            self.kbd.focus.hovered(),
            self.default_ring_owner(),
            self.active_modal(),
            self.commit.defaults.force_focus_rings,
        )
            .hash(&mut h);
        if let Some(ring) = self.commit.defaults.focus_ring {
            let c = ring.color;
            [ring.width, ring.offset, c.r, c.g, c.b, c.a]
                .map(f32::to_bits)
                .hash(&mut h);
        }
        self.commit.defaults.marks.hash(&mut h);
        self.pointer.left().hash(&mut h);
        self.pointer.hover_held().hash(&mut h);
        self.pointer.hover_hold_released().hash(&mut h);
        if let Some((id, link)) = self.hovered_link() {
            h.write_u8(1);
            h.write_u64(id.0);
            link.hash(&mut h);
        } else {
            h.write_u8(0);
        }
        self.pointer.hash_help_paint_state(&mut h);
        self.edit.link_focus().hash(&mut h);
        if let Some(dc) = self.edit.text_drag.drop_caret() {
            h.write_u8(1);
            dc.path.hash(&mut h);
            dc.byte.hash(&mut h);
            matches!(dc.side, parley::Affinity::Upstream).hash(&mut h);
        } else {
            h.write_u8(0);
        }
        matches!(self.edit.selectable.affinity, parley::Affinity::Upstream).hash(&mut h);
        if let Some(sel) = self.edit.selectable.phase.selection() {
            h.write_u8(1);
            sel.path.hash(&mut h);
            sel.content.len().hash(&mut h);
            sel.anchor.hash(&mut h);
            sel.focus.hash(&mut h);
            sel.between.hash(&mut h);
            if let Some(far) = sel.far.as_ref() {
                h.write_u8(1);
                far.path.hash(&mut h);
                far.content.len().hash(&mut h);
            } else {
                h.write_u8(0);
            }
        } else {
            h.write_u8(0);
        }
        let mut scroll_mix = 0u64;
        for (&id, st) in &self.scroll.scrolls {
            let mut sh = rune_motion::Fx::default();
            sh.write_u64(id.0);
            sh.write_u64(st.offset.to_bits());
            sh.write_u64(st.x.offset.to_bits());
            sh.write_u32(st.held as u32);
            sh.write_u32(st.slack.height().to_bits());
            scroll_mix = scroll_mix.wrapping_add(sh.finish());
        }
        for (path, &off) in &self.edit.input_scroll {
            let mut sh = rune_motion::Fx::default();
            path.hash(&mut sh);
            sh.write_u32(off.to_bits());
            scroll_mix = scroll_mix.wrapping_add(sh.finish());
        }
        h.write_u64(scroll_mix);
        for keep in self.scroll.requests.keeps() {
            h.write_u8(1);
            keep.path.hash(&mut h);
            keep.viewport.hash(&mut h);
            h.write_u32(keep.was.to_bits());
            keep.explicit.hash(&mut h);
            if let Some(hold) = &keep.hold {
                h.write_u8(1);
                hold.path.hash(&mut h);
                h.write_u32(hold.inset.to_bits());
                hold.just_finished_give.hash(&mut h);
                hold.just_finished_shut.hash(&mut h);
            } else {
                h.write_u8(0);
            }
        }
        h.write_u8(0);

        let caret_blink_stamp = self.compute_caret_blink_stamp();
        let active_shape_hash = self.active_shape_hash(false);

        IdlePaintStamp {
            commits: self.commit.commits,
            nodes_gen: self.tree.nodes_gen(),
            node_count: self.tree.nodes.len(),
            build_gen: self.tree.build_gen,
            live_text_gen: self.frame.live_text_gen,
            live_layout_gen: self.frame.live_layout_gen,
            composition_gen: self.edit.composition_gen,
            touch_selection_rev: self.edit.touch_selection_rev,
            scale_bits: self.env.scale.to_bits(),
            viewport_bits: [self.viewport.0.to_bits(), self.viewport.1.to_bits()],
            window_scale_bits: self.window_scale().to_bits(),
            text_emit_key: self.text.emit_key(),
            atlas_rasterized: self.text.atlas.rasterized(),
            atlas_resets: self.text.atlas.resets(),
            outlines_gen: self.text.atlas.outlines.generation(),
            icon_swap_id: crate::text::icon::swap_id() as u64,
            image_max_side: crate::pixels::max_side(),
            image_layout_gen: self.images.layout_gen(),
            active_shape_hash,
            caret_blink_stamp,
            state_hash: h.finish(),
        }
    }

    fn compute_caret_blink_stamp(&self) -> u64 {
        let mut bh = rune_motion::Fx::default();
        bh.write_u64(self.edit.caret_blink.paint_stamp());
        self.caret_blink_eligible().hash(&mut bh);
        self.caret_window_focused().hash(&mut bh);
        if let Some(timing) = self.host.system_caret_blink {
            let (on, off) = timing.as_secs_pair();
            bh.write_u8(1);
            bh.write_u64(on.to_bits());
            bh.write_u64(off.to_bits());
        } else {
            bh.write_u8(0);
        }
        bh.finish()
    }

    fn active_shape_hash(&self, painted: bool) -> u64 {
        if !self.tree.has_versioned_shapes() {
            return 0;
        }
        let mut sh = rune_motion::Fx::default();
        for &i in &self.tree.versioned_shape_nodes {
            if let Some(n) = self.tree.nodes.get(i)
                && let Some(sb) = n.vis.cold.get().and_then(|vc| vc.shape_builder.as_ref())
                && sb.is_active()
            {
                sh.write_u64(n.id.0);
                if painted {
                    match self.shape_painted_rev(n.id, n.epoch) {
                        Some(rev) => {
                            sh.write_u8(1);
                            sh.write_u64(rev);
                        }
                        None => sh.write_u8(0),
                    }
                } else {
                    sh.write_u8(1);
                    sh.write_u64(sb.current_rev());
                }
            }
        }
        sh.finish()
    }

    /// Attempts to skip [`RuntimeCore::build`] during a quiet resting frame (zero-patch idle
    /// skip, content-only same-size `Pixels` refresh, active/passive versioned-shape splice, or
    /// in-place patching of `loop_step`-compatible loops and animated SVG icons).
    pub(super) fn try_skip_idle_build(&mut self, motion_clean: bool) -> IdleBuildSkip {
        if self.paint.is_snapshot() || !motion_clean || !self.frame.queue.is_empty() {
            return IdleBuildSkip::Rebuild;
        }
        let Some(prev) = self.paint.fast.idle_stamp else {
            return IdleBuildSkip::Rebuild;
        };
        if self.text.has_pending_smoothing_change() || self.help_changes() {
            return IdleBuildSkip::Rebuild;
        }
        if !self.scene.changed().is_empty() || !self.idle_paint_eligible() {
            if self.scene.changed().is_empty() && self.tooltip_fade_only_eligible() {
                return self.try_repaint_tooltip_overlay(prev);
            }
            return self.try_skip_quiet_loop_build(prev);
        }
        let all_images_current = self.images.all_shown_current();
        let mode = self.paint.passive_shape_mode;
        let dirty_shape = self.has_dirty_shape_for_mode();
        let idle_quiet = self.paint.fast.frame_quiet
            && all_images_current
            && matches!(
                mode,
                crate::el::PassiveShapeMode::Hold | crate::el::PassiveShapeMode::Live
            )
            && !dirty_shape;
        let pixels_in_place =
            !all_images_current && self.paint.fast.frame_pixels_candidate && !dirty_shape;
        let passive_only = mode == crate::el::PassiveShapeMode::Live
            && dirty_shape
            && self.paint.fast.frame_quiet
            && !self.has_dirty_active_shape();
        let active_only = dirty_shape
            && self.paint.fast.frame_active_shape_candidate
            && (mode == crate::el::PassiveShapeMode::Hold
                || (mode == crate::el::PassiveShapeMode::Live && !self.has_dirty_passive_shape()));
        let shape_only = (active_only || passive_only)
            && all_images_current
            && !self.needs_commit()
            && !self.commit.relayout
            && !self.text.async_fallbacks_ready()
            && !self.frame.live_size_springs
            && self.frame.live_size_patches.is_empty()
            && self.frame.live_text_reflows.is_empty();
        if !idle_quiet && !pixels_in_place && !shape_only {
            return IdleBuildSkip::Rebuild;
        }
        let cur = self.compute_idle_paint_stamp();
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
            self.motion.record_rewind_unchanged(
                self.clock,
                self.viewport,
                &self.tree.nodes,
                &self.paint,
            );
            let mut next_stamp = cur;
            next_stamp.active_shape_hash = self.active_shape_hash(true);
            self.paint.fast.idle_stamp = Some(next_stamp);
            #[cfg(test)]
            {
                self.paint.fast.active_shape_splices += u64::from(active_only);
            }
            return IdleBuildSkip::Skipped { animating: false };
        }
        if cur != prev {
            return IdleBuildSkip::Rebuild;
        }
        if pixels_in_place {
            let Some(updated) = self.images.try_refresh_shown_in_place() else {
                return IdleBuildSkip::Rebuild;
            };
            for held in &mut self.paint.keep.images {
                for &(id, generation) in &updated {
                    held.refresh_generation(id, generation);
                }
            }
            if let Some(after) = self.text.mask_cache_frame(false) {
                self.schedule_wakes([after]);
            }
            self.paint.fast.upload_prefix.hold_build_frame = None;
            self.paint.record_idle_skip_hits(self.tree.nodes.len());
            self.motion.set_anim_sources(0);
            self.motion.record_rewind_unchanged(
                self.clock,
                self.viewport,
                &self.tree.nodes,
                &self.paint,
            );
            #[cfg(test)]
            {
                self.paint.fast.pixels_build_skips += 1;
            }
            return IdleBuildSkip::Skipped { animating: false };
        }
        if let Some(after) = self.text.mask_cache_frame(false) {
            self.schedule_wakes([after]);
        }
        self.sync_quiet_idle_upload_prefix(&[], (self.paint_count(), self.instances.len()));
        self.paint.record_idle_skip_hits(self.tree.nodes.len());
        self.motion.set_anim_sources(0);
        self.motion.record_rewind_unchanged(
            self.clock,
            self.viewport,
            &self.tree.nodes,
            &self.paint,
        );
        #[cfg(test)]
        {
            self.paint.fast.idle_build_skips += 1;
        }
        IdleBuildSkip::Skipped { animating: false }
    }

    /// Repaints only the trailing tooltip overlay slice via [`RuntimeCore::update_help`] when a
    /// quiet-screen tooltip fade is the sole changing visual, skipping full-tree `build()`.
    fn try_repaint_tooltip_overlay(&mut self, prev: IdlePaintStamp) -> IdleBuildSkip {
        if !self.paint.fast.frame_quiet
            || !self.images.all_shown_current()
            || !matches!(
                self.paint.passive_shape_mode,
                crate::el::PassiveShapeMode::Hold | crate::el::PassiveShapeMode::Live
            )
            || self.has_dirty_shape_for_mode()
        {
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
        let prev_images = self.images.copies;
        self.instances.truncate(base_len);
        self.update_help();
        if self.images.copies != prev_images {
            self.images.end_frame();
        }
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
        self.paint.fast.invalidate_upload_prefix();
        self.paint.record_idle_skip_hits(self.tree.nodes.len());
        self.motion.set_anim_sources(0);
        self.motion.record_rewind_unchanged(
            self.clock,
            self.viewport,
            &self.tree.nodes,
            &self.paint,
        );
        let next_eligible = !self.text.atlas.missed_this_frame()
            && (self.idle_paint_eligible() || self.tooltip_fade_only_eligible());
        self.paint.fast.idle_stamp = next_eligible.then(|| self.compute_idle_paint_stamp());
        #[cfg(test)]
        {
            self.paint.fast.idle_build_skips += 1;
        }
        IdleBuildSkip::Skipped { animating: false }
    }

    fn try_skip_quiet_loop_build(&mut self, prev: IdlePaintStamp) -> IdleBuildSkip {
        let has_dirty_shapes = self.has_dirty_shape_for_mode();
        if !self.paint.fast.frame_quiet
            || !self.images.all_shown_current()
            || !matches!(
                self.paint.passive_shape_mode,
                crate::el::PassiveShapeMode::Hold | crate::el::PassiveShapeMode::Live
            )
            || !self.idle_paint_base_eligible(true, true, false)
            || !self.quiet_scene_and_moved_clean()
            || !self.quiet_loop_slots_eligible()
        {
            return IdleBuildSkip::Rebuild;
        }
        if has_dirty_shapes
            && (self.needs_commit()
                || self.commit.relayout
                || self.text.async_fallbacks_ready()
                || self.frame.live_size_springs
                || !self.frame.live_size_patches.is_empty()
                || !self.frame.live_text_reflows.is_empty()
                || self.motion.rewind().is_some())
        {
            return IdleBuildSkip::Rebuild;
        }
        let cur = self.compute_idle_paint_stamp();
        let stamp_ok = if has_dirty_shapes && self.has_dirty_active_shape() {
            cur.matches_ignoring_active_shapes(prev)
        } else {
            cur == prev
        };
        if !stamp_ok {
            return IdleBuildSkip::Rebuild;
        }
        let Some(animating) = self.try_patch_quiet_loops(has_dirty_shapes) else {
            return IdleBuildSkip::Rebuild;
        };
        let mut next_stamp = cur;
        next_stamp.caret_blink_stamp = self.compute_caret_blink_stamp();
        next_stamp.active_shape_hash = self.active_shape_hash(true);
        self.paint.fast.idle_stamp = Some(next_stamp);
        #[cfg(test)]
        {
            self.paint.fast.quiet_loop_patches += 1;
        }
        IdleBuildSkip::Skipped { animating }
    }

    /// Updates the cached [`IdlePaintStamp`] after a full [`RuntimeCore::build`] completes.
    pub(in crate::runtime) fn record_idle_paint_stamp(
        &mut self,
        other_anim: bool,
        animating: bool,
        build_anim: bool,
    ) {
        let base_ok = !self.paint.is_snapshot()
            && !build_anim
            && self.frame.queue.is_empty()
            && !self.has_dirty_active_shape()
            && !self.text.has_pending_smoothing_change()
            && self.images.all_shown_current();
        let quiet_allowed_sources =
            AnimSource::LOOP | AnimSource::ICON_ANIM | AnimSource::CARET_PULSE;
        let only_quiet_anim = !other_anim
            || (self.edit.caret_blink.is_pulsing()
                && (self.motion.anim_sources() & !quiet_allowed_sources) == 0);
        let eligible = base_ok
            && ((!animating && (self.idle_paint_eligible() || self.tooltip_fade_only_eligible()))
                || (only_quiet_anim
                    && self.idle_paint_base_eligible(false, true, false)
                    && self.quiet_loop_slots_eligible()));
        self.paint.fast.idle_stamp = eligible.then(|| self.compute_idle_paint_stamp());
    }

    #[cfg(test)]
    pub(crate) fn idle_skip_counts(&self) -> (u64, u64, u64) {
        (
            self.paint.fast.idle_build_skips,
            self.paint.fast.pixels_build_skips,
            self.paint.fast.active_shape_splices,
        )
    }

    #[cfg(test)]
    pub(crate) fn clear_idle_stamp_for_test(&mut self) {
        self.paint.fast.clear_idle_stamp();
    }
}

#[cfg(test)]
#[path = "idle_paint_draw_tests.rs"]
mod draw_tests;
#[cfg(test)]
#[path = "idle_paint_hover_tests.rs"]
mod hover_tests;
#[cfg(test)]
#[path = "pixels_fast_tests.rs"]
mod pixels_fast_tests;
#[cfg(test)]
#[path = "idle_paint_loop_tests.rs"]
mod loop_tests;
#[cfg(test)]
#[path = "idle_paint_tests.rs"]
mod tests;
