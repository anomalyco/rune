//! In-place loop and animated-icon patching for quiet ordinary frames (`try_skip_idle_build`).
//!
//! When an ordinary frame arrives (e.g. a clamped scroll wheel event or a no-op poll timer) on a
//! window whose only active time-varying elements are `loop_step`-compatible loops or animated SVG
//! icons, patching only those recorded slots in place avoids a full `RuntimeCore::build` walk and
//! full instance-buffer re-scan while staying bit-identical to an ordinary build.

use super::*;

impl RuntimeCore {
    /// Whether `self.scene.changed()` and `self.paint.keep.moved` contain no nodes outside the
    /// currently recorded `CyclePaint::slides` subtrees (always true when both are empty).
    #[inline]
    pub(in crate::runtime) fn quiet_scene_and_moved_clean(&self) -> bool {
        let slides = &self.paint.keep.cycles.slides;
        if slides.is_empty() {
            return self.scene.changed().is_empty() && self.paint.keep.moved.is_empty();
        }
        let nodes = &self.tree.nodes;
        let only_slides = |id: NodeId| slides.iter().any(|sl| sl.owns_subtree_id(nodes, id));
        self.scene.changed().iter().all(|p| only_slides(p.node))
            && self.paint.keep.moved.iter().copied().all(only_slides)
    }

    /// Whether the last completed paint pass recorded only `loop_step`-patchable loops and/or
    /// animated SVG icons, with zero mixed deadlines, zero retained-layer conflicts, and every
    /// active slot intact and ready for in-place patching.
    pub(in crate::runtime) fn quiet_loop_slots_eligible(&self) -> bool {
        if self.paint.is_snapshot()
            || self.loop_check_on()
            || !self.live_visible()
            || self.time_scale <= 0.0
            || self.paint.has_busy_retained_layers()
            || self.edit.caret_blink.due().is_some()
        {
            return false;
        }
        let keep = &self.paint.keep.cycles;
        if keep.mixed
            || keep.retained_conflict
            || keep.generation != self.commit.commits
            || !keep.track_slots.is_empty()
            || !keep.scrolls.is_empty()
            || keep.caret_pulse.is_some()
            || !keep.spliced_shape_ranges.is_empty()
        {
            return false;
        }
        let loops = keep.slots.len()
            + keep.rotations.len()
            + keep
                .slides
                .iter()
                .map(super::super::slide::Slide::loop_count)
                .sum::<usize>();
        let drawn_loops = keep.drawn_loops.len();
        let has_icons = !keep.icons.is_empty();
        let has_dot_cycles = keep.dot_cycle_count > 0;
        let has_running_loops = loops > 0 || has_dot_cycles;
        if !has_running_loops && !has_icons {
            return false;
        }
        if drawn_loops != loops || keep.dot_cycles.len() != keep.dot_cycle_count {
            return false;
        }
        if self.reduced_motion && (has_icons || !has_running_loops) {
            return false;
        }
        if (self.paint.animated_icons()
            || self.paint.animated_icons_shown()
            || self.paint.icon_anim_wake().is_some())
            && !has_icons
        {
            return false;
        }
        if (self.motion.loops_active() || self.paint.fast.had_painted_loop) && !has_running_loops {
            return false;
        }
        if !self.slots_hold() || (has_icons && !self.icon_slots_ready()) {
            return false;
        }
        if let Some(rewind) = self.motion.rewind() {
            if !rewind.can_record_unchanged(self.motion.rewind_writer_id(), self.viewport) {
                return false;
            }
            if keep.slides.iter().any(|sl| !sl.can_update_drawn()) {
                return false;
            }
            if !rewind.is_paused() && keep.has_inexact_rewind_cycle {
                return false;
            }
        }
        true
    }

    /// Patches only recorded `loop_step`-compatible loops and animated SVG icons in place at the
    /// current `(self.clock, self.t)` (already stepped by `step_motion`), keeping `CyclePaint`,
    /// `UploadPrefixTracker`, `loop_wake`, `anim_sources`, and `Rewind` synchronized.
    ///
    /// Returns `Some(animating)` on success, or `None` to fall back cleanly to full `self.build()`.
    pub(in crate::runtime) fn try_patch_quiet_loops(&mut self) -> Option<bool> {
        if !self.quiet_loop_slots_eligible() {
            return None;
        }
        let wall = self.clock;
        let t = self.t;
        let has_icons = !self.paint.keep.cycles.icons.is_empty();
        let rewind_active = self.motion.rewind().is_some_and(|r| !r.is_paused());
        // Validate every fallible pose before mutating `self.instances` or any runtime state.
        self.paint
            .slide_poses(
                &self.tree.nodes,
                &self.motion,
                &self.scene,
                &self.instances,
                t,
                self.reduced_motion,
                rewind_active,
                t,
            )
            .ok()?;
        let turns = self.rotation_turns(wall, t).ok()?;

        let pre = (self.paint_count(), self.instances.len());
        if let Some(after) = self.text.mask_cache_frame(false) {
            self.schedule_wakes([after]);
        }
        let mut patched = Vec::new();
        self.sample_cycle_slots(&mut patched);
        self.apply_rotations(&turns, &mut patched);
        self.paint.apply_slides(
            &self.tree.nodes,
            &self.scene,
            &mut self.instances,
            &mut patched,
            true,
        );
        let icon_wake = if has_icons {
            self.sample_icon_slots(&mut patched)
        } else {
            None
        };
        self.paint.icon_anim_wake = icon_wake;
        self.rearm_loop_wake(icon_wake);
        if rewind_active {
            let empty_opacity = fast::OpacityPlan {
                track_updates: Vec::new(),
                live_updates: Vec::new(),
                any_live_active: false,
                touched_live_lane: false,
            };
            self.record_loop_rewind(&empty_opacity);
        }
        patched.sort_unstable();
        patched.dedup();
        if self.paint.keep.moved.len() > 1 {
            self.paint.keep.moved.sort_unstable_by_key(|id| id.0);
            self.paint.keep.moved.dedup();
        }
        if !patched.is_empty() {
            self.paint.fast.loop_steps = self.paint.fast.loop_steps.wrapping_add(1);
        }
        self.sync_quiet_idle_upload_prefix(&patched, pre);
        self.paint.record_idle_skip_hits(self.tree.nodes.len());
        let mut sources = 0u16;
        if self.motion.loops_active() {
            sources |= AnimSource::LOOP;
        }
        if self.paint.animated_icons() {
            sources |= AnimSource::ICON_ANIM;
        }
        self.motion.set_anim_sources(sources);
        let animating = sources != 0;
        self.animating = animating;
        Some(animating)
    }
}
