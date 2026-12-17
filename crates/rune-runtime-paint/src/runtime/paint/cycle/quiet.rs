//! In-place loop, animated-icon, pulsing-caret, and fixed-arity versioned-shape co-splicing for
//! quiet ordinary frames (`try_skip_idle_build`).
//!
//! When an ordinary frame arrives (e.g. a clamped scroll wheel event, a no-op poll timer, or a
//! live passive `El::shape_with_rev` bump) on a window whose only active time-varying elements
//! are `loop_step`-compatible loops, animated SVG icons, a pulsing caret, and/or fixed-arity
//! versioned shapes, patching only those recorded slots in place avoids a full
//! `RuntimeCore::build` walk and full instance-buffer re-scan while staying bit-identical to an
//! ordinary build.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

const CARET_BLINK_EPS: f64 = 1e-9;

impl PaintCycleQuietCoreExt for RuntimeCore {
    /// Whether `self.scene.changed()` and `self.paint.keep.moved` contain no nodes outside the
    /// currently recorded `CyclePaint::slides` subtrees (always true when both are empty).
    #[inline]
    fn quiet_scene_and_moved_clean(&self) -> bool {
        let Some(keep) = self.paint.keep.get() else {
            return self.scene.changed().is_empty();
        };
        let slides = &keep.cycles.slides;
        if slides.is_empty() {
            return self.scene.changed().is_empty() && keep.moved.is_empty();
        }
        let nodes = &self.tree.nodes;
        let only_slides = |id: NodeId| slides.iter().any(|sl| sl.owns_subtree_id(nodes, id));
        self.scene.changed().iter().all(|p| only_slides(p.node))
            && keep.moved.iter().copied().all(only_slides)
    }

    /// Whether the last completed paint pass recorded an in-place hard-blinking caret slot.
    #[inline]
    fn has_hard_caret_slot(&self) -> bool {
        self.paint
            .keep
            .get()
            .and_then(|keep| keep.cycles.caret_pulse.as_ref())
            .is_some_and(CaretPulseSlot::is_hard)
    }

    /// Whether any painted loop or GPU dot cycle on the last completed paint pass is still
    /// actively running (excluding finished finite `El::loop_times` tracks and `reduced_motion`
    /// held-still loops).
    #[inline]
    fn has_running_painted_loop(&self) -> bool {
        if self.paint.fast.get().is_none_or(|fast| !fast.had_painted_loop) {
            return false;
        }
        let Some(paint_keep) = self.paint.keep.get() else {
            return self.motion.loops_active();
        };
        let keep = &paint_keep.cycles;
        if self.motion.loops_active() || keep.dot_cycle_count > 0 {
            return true;
        }
        let store = self.scene.store();
        keep.drawn_loops.iter().any(|&i| {
            self.tree.nodes.get(i).is_some_and(|n| {
                let node_t = store.node_time(n.id);
                self.motion.loop_runs(n.id, node_t, self.reduced_motion)
                    || self.motion.loop_track(n.id).is_some_and(|tr| {
                        !tr.held(self.reduced_motion) && tr.pending_start(node_t).is_some()
                    })
            })
        })
    }

    /// Whether any recorded `track_slots` entry currently conflicts with quiet loop patching.
    ///
    /// Dormant `OpacitySource::LiveTween` entries (e.g. a settled `Tween::linear` or overlay
    /// scrollbar opacity binding left recorded in `track_slots` after settling) are permitted when
    /// no scene track, `AnimSource::TRACKS | AnimSource::LIVE`, dirty live lane, or external live
    /// wake is pending; any real `Live::set` / active track immediately fails closed.
    #[inline]
    fn has_active_quiet_track_conflict(&self) -> bool {
        let track_slots = &self.paint.keep.or_init().cycles.track_slots;
        if track_slots.is_empty() {
            return false;
        }
        let live_quiet = !self.scene.store().running()
            && (self.motion.anim_sources() & (AnimSource::TRACKS | AnimSource::LIVE)) == 0
            && !self.frame.live.dirty()
            && !self.live_pending();
        if !live_quiet {
            return true;
        }
        track_slots
            .iter()
            .any(|s| s.source != fast::OpacitySource::LiveTween)
    }

    /// Whether `self.paint.keep.moved` contains no nodes outside the currently recorded
    /// `CyclePaint::slides` subtrees (always true when empty).
    #[inline]
    fn quiet_moved_clean(&self) -> bool {
        let Some(keep) = self.paint.keep.get() else {
            return true;
        };
        let slides = &keep.cycles.slides;
        if slides.is_empty() {
            return keep.moved.is_empty();
        }
        let nodes = &self.tree.nodes;
        let only_slides = |id: NodeId| slides.iter().any(|sl| sl.owns_subtree_id(nodes, id));
        keep.moved.iter().copied().all(only_slides)
    }

    /// Whether any painted [`crate::render::ElementShaderDraw`] lacks a unique owning mounted
    /// static (non-clock, non-`Live`, non-texture) `El::shader` node or fails marker/spec
    /// verification.
    fn has_dynamic_or_unowned_element_shader(&self) -> bool {
        let draws = self.paint.element_shaders();
        if draws.is_empty() {
            return false;
        }
        let recs = &self.paint.keep.or_init().recs;
        if !self.paint.keep.or_init().is_recording()
            || self.paint.has_active_retained_layers()
            || recs.len() != self.tree.nodes.len()
        {
            return true;
        }
        for (draw_idx, draw) in draws.iter().enumerate() {
            let layer_idx = draw.layer_instance;
            if draws[..draw_idx]
                .iter()
                .any(|prev| prev.layer_instance == layer_idx)
            {
                return true;
            }
            let Some(inst) = self.instances.get(layer_idx as usize) else {
                return true;
            };
            if inst.kind() != Some(crate::render::Kind::Layer)
                || inst.params[3] != crate::render::LAYER_SHADER_PARAM
                || inst.uv != crate::render::pack_u64_f32(draw.state_hash)
            {
                return true;
            }
            // In DFS pre-order, the highest-index node whose base-stream instance span contains
            // `layer_idx` is the exact innermost owner that emitted that layer marker.
            let extras = &self.paint.keep.or_init().rec_extras;
            let Some(owner) = recs.iter().enumerate().rev().find_map(|(i, rec)| {
                let inst = rec.inst(extras);
                (rec.capture_slot() == 0 && inst[0] <= layer_idx && layer_idx < inst[1])
                    .then_some(i)
            }) else {
                return true;
            };
            let node = &self.tree.nodes[owner];
            if recs[owner].id != node.id || node.hidden() {
                return true;
            }
            let Some(shader) = node.vis.cold.get().and_then(|vc| vc.shader.as_ref()) else {
                return true;
            };
            if shader.has_live()
                || shader.has_textures()
                || shader.uses_clock()
                || draw.time != 0.0
                || shader.spec().content_hash() != draw.spec.content_hash()
            {
                return true;
            }
        }
        false
    }

    /// Whether the last completed paint pass recorded only `loop_step`-patchable loops, animated
    /// SVG icons, and/or a pulsing or hard-blinking caret slot, with zero mixed deadlines, zero
    /// retained-layer conflicts, no unrecorded hard-blink caret toggle due at `self.clock`, and
    /// every active slot intact and ready for in-place patching.
    fn quiet_loop_slots_eligible(&self) -> bool {
        let Some(paint_keep) = self.paint.keep.get() else {
            return false;
        };
        let keep = &paint_keep.cycles;
        let has_caret_pulse_slot = keep.caret_pulse.as_ref().is_some_and(CaretPulseSlot::is_pulse);
        let has_caret_hard_slot = keep.caret_pulse.as_ref().is_some_and(CaretPulseSlot::is_hard);
        if self.paint.is_snapshot()
            || self.loop_check_on()
            || !self.live_visible()
            || self.time_scale <= 0.0
            || self.paint.has_busy_retained_layers()
            || self
                .motion
                .scroll_hold_wake()
                .is_some_and(|(due, _)| self.clock >= due)
            || (!has_caret_hard_slot
                && self
                    .edit
                    .caret_blink
                    .due()
                    .is_some_and(|(_, due)| self.clock + CARET_BLINK_EPS >= due))
        {
            return false;
        }
        if keep.mixed
            || keep.retained_conflict
            || keep.generation != self.commit.commits
            || self.has_active_quiet_track_conflict()
            || (!keep.scrolls.is_empty()
                && ((self.motion.anim_sources() & AnimSource::SCROLL) != 0
                    || self.has_active_scroll_coast()))
        {
            return false;
        }
        let has_caret_pulse = self.edit.caret_blink.is_pulsing();
        if has_caret_pulse
            && (!has_caret_pulse_slot
                || !self.caret_blink_eligible()
                || self.host.system_caret_blink.is_none())
        {
            return false;
        }
        let has_caret_hard = has_caret_hard_slot
            && self.caret_blink_eligible()
            && self.host.system_caret_blink.is_some();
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
        let has_caret = (has_caret_pulse && has_caret_pulse_slot) || has_caret_hard;
        if !has_running_loops && !has_icons && !has_caret {
            return false;
        }
        if drawn_loops != loops || keep.dot_cycles.len() != keep.dot_cycle_count {
            return false;
        }
        if self.reduced_motion && (has_icons || has_caret || !has_running_loops) {
            return false;
        }
        if (self.paint.animated_icons()
            || self.paint.animated_icons_shown()
            || self.paint.icon_anim_wake().is_some())
            && !has_icons
        {
            return false;
        }
        if (self.motion.loops_active() || self.has_running_painted_loop()) && !has_running_loops {
            return false;
        }
        if !self.slots_hold() || (has_icons && !self.icon_slots_ready()) {
            return false;
        }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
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

    /// Patches recorded `loop_step`-compatible loops, animated SVG icons, optional pulsing caret
    /// slot, and optional fixed-arity `El::shape_with_rev` leaves in place at `(self.clock,
    /// self.t)` (already stepped by `step_motion`), keeping `CyclePaint`, `UploadPrefixTracker`,
    /// `loop_wake` (including any future hard-blink caret wake), `anim_sources`, and `Rewind`
    /// synchronized.
    ///
    /// Returns `Some(animating)` on success, or `None` to fall back cleanly to full `self.build()`.
    fn try_patch_quiet_loops(
        &mut self,
        has_dirty_shapes: bool,
    ) -> Option<bool> {
        if !self.quiet_loop_slots_eligible() {
            return None;
        }
        let wall = self.clock;
        let t = self.t;
        let has_icons = !self.paint.keep.or_init().cycles.icons.is_empty();
        let has_caret_pulse = self.edit.caret_blink.is_pulsing();
        let rewind_active = self.motion.rewind_recording();
        // Validate every fallible pose and splice plan before mutating `self.instances` or any
        // runtime state.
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
        let caret_plan = self.plan_caret_pulse(wall, has_caret_pulse).ok()?;
        let shape_plan = if has_dirty_shapes {
            Some(crate::runtime::paint::hooks::plan_loop_shape_splices(self).ok()?)
        } else {
            None
        };

        let pre = (self.paint_count(), self.instances.len());
        if let Some(after) = self.text.mask_cache_frame(false) {
            self.schedule_wakes([after]);
        }
        let mut patched = std::mem::take(&mut self.paint.keep.or_insert().cycles.quiet_patched);
        patched.clear();
        self.sample_cycle_slots_with(&mut patched, false);
        self.apply_rotations_with(&turns, &mut patched, false);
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
        if let Some(cp) = caret_plan {
            self.apply_caret_pulse(cp, wall, &mut patched);
        }
        let spliced_shape = shape_plan.is_some();
        if let Some(sp) = shape_plan {
            crate::runtime::paint::hooks::apply_loop_shape_splices(self, sp);
        }
        for range in &self.paint.keep.or_init().cycles.spliced_shape_ranges {
            patched.extend(range.start..range.end);
        }
        if spliced_shape {
            // Advance `cycles.paint` so `Renderer::arm_cycle`'s `(paint, size)` cull cache never
            // reuses pre-splice geometry when a spliced shape moves into a cycle's dirty region.
            self.paint.keep.or_insert().cycles.bump_paint();
        }
        self.paint.icon_anim_wake = icon_wake;
        self.rearm_loop_wake(icon_wake);
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        if rewind_active {
            let empty_opacity = fast::OpacityPlan {
                track_updates: Vec::new(),
                live_updates: Vec::new(),
                any_live_active: false,
                touched_live_lane: false,
            };
            self.record_loop_rewind(&empty_opacity);
        }
        rune_core::sort::sort_u32(&mut patched);
        patched.dedup();
        if self.paint.keep.or_init().moved.len() > 1 {
            rune_core::sort::small_sort_unstable_by(&mut self.paint.keep.or_insert().moved, |a, b| a.0 < b.0);
            self.paint.keep.or_insert().moved.dedup();
        }
        if !patched.is_empty() {
            let fast = self.paint.fast.or_insert();
            fast.loop_steps = fast.loop_steps.wrapping_add(1);
        }
        if self.paint.has_active_retained_layers() && !patched.is_empty() {
            self.sync_loop_step_upload_prefix(&patched, None);
        } else {
            self.sync_quiet_idle_upload_prefix(&patched, pre);
        }
        patched.clear();
        self.paint.keep.or_insert().cycles.quiet_patched = patched;
        self.paint.record_idle_skip_hits(self.tree.nodes.len());
        let mut sources = 0u16;
        if self.motion.loops_active() {
            sources |= AnimSource::LOOP;
        }
        if self.paint.animated_icons() {
            sources |= AnimSource::ICON_ANIM;
        }
        if self.edit.caret_blink.is_pulsing() {
            sources |= AnimSource::CARET_PULSE;
        }
        self.motion.set_anim_sources(sources);
        let animating = sources != 0;
        self.animating = animating;
        Some(animating)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintCycleQuietCoreExt {
    fn quiet_scene_and_moved_clean(&self) -> bool;
    fn has_hard_caret_slot(&self) -> bool;
    fn has_running_painted_loop(&self) -> bool;
    fn has_active_quiet_track_conflict(&self) -> bool;
    fn quiet_moved_clean(&self) -> bool;
    fn has_dynamic_or_unowned_element_shader(&self) -> bool;
    fn quiet_loop_slots_eligible(&self) -> bool;
    fn try_patch_quiet_loops(&mut self, has_dirty_shapes: bool) -> Option<bool>;
}
