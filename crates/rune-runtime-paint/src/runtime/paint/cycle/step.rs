//! Loop-only step execution (`RuntimeCore::loop_step`), parity verification (`loop_checked`),
//! rotation/icon slot sampling, and wake re-arming split from `cycle.rs`.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
#[path = "step/retained.rs"]
#[doc(hidden)] pub mod retained;
#[path = "step/tick.rs"]
#[doc(hidden)] pub mod tick;

use super::*;

/// Begins a `LoopSpatialPatch` and records pre-mutation bounds for geometry-changing slots.
#[inline]
pub(super) fn begin_loop_spatial_patch(
    rt: &RuntimeCore,
    turns: &[f32],
    slides: bool,
    offset_plan: Option<&offset::OffsetPlan>,
    scroll_steps: &[scroll::ScrollStep],
    shape_plan: Option<&crate::runtime::paint::content::shape_patch::LoopShapePlan>,
) -> crate::runtime::paint::keep::chunks::LoopSpatialPatch {
    let vp = [0.0, 0.0, rt.viewport.0 * rt.env.scale, rt.viewport.1 * rt.env.scale];
    let mut patch = crate::runtime::paint::keep::chunks::LoopSpatialPatch::begin(rt, rt.instances_digest_key(), vp);
    if !patch.wants_pre_bounds() { return patch; }
    let (instances, sp) = (&rt.instances, &rt.paint.spatial);
    if let Some(keep) = rt.paint.keep.get() {
        let c = &keep.cycles;
        for (r, &turn) in c.rotations.iter().zip(turns) {
            if instances.get(r.at).is_some_and(|q| q.params[0].to_bits() != turn.to_bits()) {
                patch.record_pre_range(instances, sp, r.at..r.at + 1);
            }
        }
        if slides {
            for sl in &c.slides { patch.record_pre_range(instances, sp, sl.instances.clone()); }
        }
        if let Some(plan) = offset_plan {
            for step in plan.track_updates.iter().chain(&plan.live_updates) {
                patch.record_pre_range(instances, sp, c.offsets[step.slot_idx].inst.clone());
            }
        }
        for step in scroll_steps { patch.record_pre_range(instances, sp, c.scrolls[step.slot_idx].inst.clone()); }
    }
    if let Some(plan) = shape_plan {
        plan.for_each_range(|range| patch.record_pre_range(instances, sp, range));
    }
    patch
}

#[inline]
fn put_loop_scratch(rt: &mut RuntimeCore, mut seq: Vec<f32>, mut turns: Vec<f32>, mut op: fast::OpacityPlan, mut off: offset::OffsetPlan) {
    let cap = seq.capacity() | turns.capacity()
        | op.track_updates.capacity() | op.live_updates.capacity() | op.fill_updates.capacity()
        | off.track_updates.capacity() | off.live_updates.capacity();
    if cap > 0 {
        seq.clear(); turns.clear(); op.clear(); off.track_updates.clear(); off.live_updates.clear();
        let c = &mut rt.paint.keep.or_insert().cycles;
        c.seq_vals_scratch = seq; c.turns_scratch = turns;
        c.opacity_plan_scratch = op; c.offset_plan_scratch = off;
    }
}

impl CyclePaint {
    /// Paint drew node `node`'s loop, one a loop-only step has to draw too: not one reduced
    /// motion holds still (`LoopTrack::held_still`), which records no slot and doesn't move.
    #[inline]
    #[doc(hidden)] pub fn note_drawn_loop(&mut self, node: usize) {
        self.drawn_loops.push(node);
    }

    /// Whether this paint recorded at least one paced ambient loop (dot cycle, opacity cycle,
    /// rotation, slide shimmer, or animated icon) with no unrelated motion, tooltip, or dwell
    /// deadline folded into `raw_loop_wake`.
    #[inline]
    #[doc(hidden)] pub fn has_deferrable_ambient_loops(&self) -> bool {
        !self.mixed
            && (self.dot_cycle_count > 0
                || !self.dot_cycles.is_empty()
                || !self.drawn_loops.is_empty()
                || !self.slots.is_empty()
                || !self.sequences.is_empty()
                || !self.rotations.is_empty()
                || !self.slides.is_empty()
                || !self.icons.is_empty())
    }

    #[inline]
    #[doc(hidden)] pub fn open_slide_owns(&self, node: usize) -> bool {
        self.open.is_some_and(|k| self.slides[k].owns_node(node))
    }

    #[inline]
    fn retained_slot_counts(&self) -> [usize; 7] {
        [
            self.drawn_loops.len(),
            self.dot_cycle_count,
            self.icons.len(),
            self.track_slots.len(),
            self.slides.len(),
            self.offsets.len(),
            usize::from(self.caret_pulse.is_some()),
        ]
    }

    #[inline]
    pub(super) fn has_any_retained_slot(&self) -> bool {
        !self.slots.is_empty()
            || !self.sequences.is_empty()
            || !self.dot_cycles.is_empty()
            || !self.rotations.is_empty()
            || !self.icons.is_empty()
            || !self.track_slots.is_empty()
            || !self.fill_slots.is_empty()
            || !self.slides.is_empty()
            || !self.offsets.is_empty()
            || self.caret_pulse.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn begin_retained_capture(&mut self) {
        if self.open.is_some() || self.has_open_cycle() || self.open_track.is_some() {
            self.retained_conflict = true;
        }
        self.retained_capture_counts = self.retained_slot_counts();
    }

    #[inline]
    #[doc(hidden)] pub fn end_retained_capture(&mut self, allow_stationary_direct: bool) {
        if self.open.is_some()
            || self.has_open_cycle()
            || self.open_track.is_some()
            || (!allow_stationary_direct
                && self.retained_slot_counts() != self.retained_capture_counts)
        {
            self.retained_conflict = true;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn mark_retained_conflict(&mut self) {
        self.retained_conflict = true;
    }

    #[inline]
    fn map_slot_kind(kind: &mut SlotKind, map: impl Fn(&mut usize) -> bool) -> bool {
        match kind {
            SlotKind::Rect { at, .. } => map(at),
            SlotKind::Layer { at, end, .. } => map(at) && map(end),
            SlotKind::Instances(items) => items.iter_mut().all(|it| map(&mut it.at)),
        }
    }
}

impl PaintCycleStepCoreExt for RuntimeCore {
    /// The paint the instances come from, and the instances a loop-only step changes (ascending).
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    fn cycle_paint(&self) -> (u64, Vec<u32>) {
        let Some(keep) = self.paint.keep.get() else { return (0, Vec::new()); };
        let c = &keep.cycles;
        let mut out = Vec::with_capacity(c.slots.len());
        for s in &c.slots {
            s.push_indices(&mut out);
        }
        for s in &c.dot_cycles {
            s.push_indices(&mut out);
        }
        rune_core::sort::sort_u32(&mut out);
        out.dedup();
        (c.paint, out)
    }

    /// Whether the last step spliced a passive `El::shape_with_rev` revision in place. Such an
    /// instance keeps its index, so the host cannot tell it changed from the slot list alone.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), target_arch = "wasm32")), allow(dead_code))]
    fn cycle_shape_spliced(&self) -> bool {
        self.paint.keep.get().is_some_and(|k| k.cycles.shape_spliced)
    }

    /// The paint the instances come from.
    fn paint_count(&self) -> u64 {
        self.paint.keep.get().map_or(0, |keep| keep.cycles.paint)
    }

    /// Stamp uniquely identifying the current contents of `self.instances` across full `build()`
    /// passes, `El::shape_with_rev` in-place splices, retained-present recomposites, and `loop_step`.
    #[inline]
    fn instances_digest_key(&self) -> (u64, u64, u64, usize) {
        (self.tree.build_gen, self.paint_count(), self.paint.fast.get().map_or(0, |fast| fast.loop_steps), self.instances.len())
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn bump_loop_steps_for_test(&mut self) {
        let fast = self.paint.fast.or_insert();
        fast.loop_steps = fast.loop_steps.wrapping_add(1);
    }



    /// A frame that only a window's loops asked for, `dt` seconds after the last: samples every
    /// loop and animated SVG icon into the instances it drew, and nothing else runs (no poll,
    /// view, layout or paint). Returns the instances it wrote (ascending), or why it takes an
    /// ordinary frame: anything else is due (input, a wake, a timer, a commit, other motion), a
    /// loop on screen is one a step can't draw, or a step would show or hide anything.
    fn loop_step(&mut self, dt: f64) -> Result<Vec<u32>, &'static str> {
        let mut patched = Vec::new();
        self.loop_step_with_check_into(dt, checking(), &mut patched)?;
        Ok(patched)
    }

    /// Zero-allocation steady-state variant of [`Self::loop_step`] that clears and writes the
    /// ascending patched instance indices into caller-owned `out`, retaining its capacity across
    /// frames.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn loop_step_into(
        &mut self,
        dt: f64,
        out: &mut Vec<u32>,
    ) -> Result<(), &'static str> {
        self.loop_step_with_check_into(dt, checking(), out)
    }

    /// A loop-only step that only says what it would draw, for the ordinary frame that runs
    /// instead to be compared with (`loop_checked`), whether or not `RUNE_LOOP_CHECK` is set.
    fn loop_step_checked(&mut self, dt: f64) -> Result<Vec<u32>, &'static str> {
        let mut patched = Vec::new();
        self.loop_step_with_check_into(dt, true, &mut patched)?;
        Ok(patched)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn set_loop_check_clock(&mut self, clock: f64) {
        self.paint.keep.or_insert().cycles.check_clock = Some(clock);
    }

    #[inline]
    fn set_paint_keep_copies(&mut self, copies: bool) {
        self.paint.set_paint_keep_copies(copies);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn set_paint_keep_force_copy(&mut self, on: bool) {
        self.paint.keep.or_insert().force_copy = on;
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn loop_step_with_check(&mut self, dt: f64, check: bool) -> Result<Vec<u32>, &'static str> {
        let mut patched = Vec::new();
        self.loop_step_with_check_into(dt, check, &mut patched)?;
        Ok(patched)
    }

    fn loop_step_with_check_into(
        &mut self,
        dt: f64,
        check: bool,
        patched: &mut Vec<u32>,
    ) -> Result<(), &'static str> {
        patched.clear();
        let check = check
            && !cfg!(all(
                target_arch = "wasm32",
                target_os = "unknown",
                not(debug_assertions),
                not(test),
                not(feature = "test-helpers"),
            ));
        if self.paint.has_busy_retained_layers() || self.paint.keep.or_init().cycles.retained_conflict {
            return Err("retained present");
        }
        // Checked on the virtual clock (headless), the step is due where the frame will be.
        let virtual_check = check && self.wall_start.is_none();
        let wall = if virtual_check { self.clock + dt } else { self.now_clock() };
        let keep = &self.paint.keep.or_init().cycles;
        let loops = keep.slots.len() + keep.sequences.len() + keep.rotations.len() + keep.slides.iter().map(super::super::slide::Slide::loop_count).sum::<usize>();
        let drawn_loops = keep.drawn_loops.len();
        let has_icons = !keep.icons.is_empty();
        let has_dot_cycles = keep.dot_cycle_count > 0;
        let has_loops = drawn_loops > 0 || !keep.dot_cycles.is_empty();
        // Paint recorded a running loop or dot cycle: under reduced motion, only an essential one.
        let has_running_loops = loops > 0 || has_dot_cycles;
        let has_track_slots = !keep.track_slots.is_empty()
            || !keep.fill_slots.is_empty()
            || keep.offsets.iter().any(|s| s.source == offset::OffsetSource::Track);
        let has_live_slots = self.has_live_opacity_slots() || self.has_live_offset_slots();
        let has_scroll_slots = !keep.scrolls.is_empty();
        let has_caret_pulse_slot = keep.caret_pulse.as_ref().is_some_and(CaretPulseSlot::is_pulse);
        let has_caret_hard_slot = keep.caret_pulse.as_ref().is_some_and(CaretPulseSlot::is_hard);
        let has_tracks = (self.motion.anim_sources & AnimSource::TRACKS) != 0 || self.scene.store().running();
        let external_live_wake = self.frame.live.waker().visible_pending();
        let live_src = (self.motion.anim_sources & AnimSource::LIVE) != 0;
        let has_live = !external_live_wake && self.frame.live.dirty() && live_src;
        let has_scroll = (self.motion.anim_sources & AnimSource::SCROLL) != 0;
        let has_caret_pulse = (self.motion.anim_sources & AnimSource::CARET_PULSE) != 0;
        let caret_hard_due = !self.paint.caret_offloaded() && self.edit.caret_blink.due().is_some_and(|(_, d)| wall + 1e-9 >= d || (!self.animating && self.loop_wake_due(d, wall)));
        let has_hard_caret_step = caret_hard_due && has_caret_hard_slot;
        let has_dirty_shapes = self.has_dirty_shape_for_mode();
        if has_scroll && self.paint.has_active_retained_layers() {
            return Err("retained present");
        }
        let max_dt = if !self.animating && let Some(step) = self.ambient {
            f64::from(step) + crate::frame::clock::MAX_GAP
        } else {
            crate::frame::clock::MAX_GAP
        };
        let waiting = self.waiting_work_for_loop_step(has_live && has_live_slots);
        debug_assert!(keep.generation != self.commit.commits || (loops <= drawn_loops && keep.dot_cycles.len() <= keep.dot_cycle_count));
        let why = if keep.generation != self.commit.commits { "other motion or a commit" }
            else if !has_loops && !has_dot_cycles && !has_icons && !has_tracks && !live_src && !has_scroll && !has_caret_pulse && !has_hard_caret_step { "no loop" }
            else if drawn_loops > 0 && loops != drawn_loops { self.loop_refusal() }
            else if has_dot_cycles && keep.dot_cycles.len() != keep.dot_cycle_count { "a dot cycle it can't step" }
            else if keep.mixed { "other motion or a commit" }
            // Reduced motion steps only for an essential loop or dot cycle, and not beside a
            // recorded animated icon: a window without one keeps ordinary frames.
            else if (self.wall_start.is_none() && !virtual_check) || (self.reduced_motion && (has_icons || !has_running_loops)) || self.time_scale <= 0.0 || !self.live_visible() || self.tracing() { "not live" }
            else if !dt.is_finite() || dt < 0.0 || ((self.animating || (!has_icons && !has_hard_caret_step)) && dt > max_dt) { "late" }
            else if self.poll_wake_deadline().is_some_and(|d| d <= wall) { "timer due" }
            else if self.motion.scroll_hold_wake().is_some_and(|(d, _)| wall >= d || (!self.animating && self.loop_wake_due(d, wall))) { "scroll hold wake" }
            else if caret_hard_due && !has_caret_hard_slot { "caret blink due" }
            else if self.commit.virtual_fill.resuming(wall) || self.commit.virtual_items.fill_resuming(wall) { "a list filling" }
            else { waiting.unwrap_or_default() };
        if !why.is_empty() { return Err(why); }
        // Running, only loops / icons / recorded opacity tracks / linear live opacity tweens /
        // rigid scrolls / pulsing or hard-blinking carets move; resting, a stepped cycle's,
        // animated icon's, or hard-blinking caret's wake is due.
        let due = self.motion.loop_wake().is_some_and(|(due, _)| self.loop_wake_due(due, wall));
        let mut allowed = AnimSource::LOOP;
        if has_icons { allowed |= AnimSource::ICON_ANIM; }
        if has_track_slots { allowed |= AnimSource::TRACKS; }
        if has_live_slots && has_live { allowed |= AnimSource::LIVE; }
        if has_scroll_slots { allowed |= AnimSource::SCROLL; }
        if has_caret_pulse_slot { allowed |= AnimSource::CARET_PULSE; }
        let disallowed = self.motion.anim_sources & !allowed;
        if self.animating && disallowed != 0 {
            let other = [(AnimSource::TRACKS, "motion: a track"), (AnimSource::GROWTH, "motion: growth"), (AnimSource::SCROLL, "motion: a scroll"),
                (AnimSource::REVEAL, "motion: a reveal"), (AnimSource::LIVE, "motion: a live value"), (AnimSource::TEXT_FILL, "motion: text filling"),
                (AnimSource::VIRTUAL_FILL, "motion: a list filling"), (AnimSource::SCALE_SETTLE, "motion: a scale settling"),
                (AnimSource::VIDEO, "motion: a video"), (AnimSource::TEXT_FLIGHT, "motion: a text flight"),
                (AnimSource::ICON_ANIM, "motion: an animated icon"), (AnimSource::SHADER_CLOCK, "motion: a shader clock"), (AnimSource::CARET_PULSE, "motion: a pulsing caret")];
            return Err(other.iter().find(|(bit, _)| disallowed & bit != 0).map_or("motion: unknown", |o| o.1));
        }
        if !self.animating && !due { return Err("no loop due"); }
        if !self.slots_hold() || (due && !has_icons && !has_tracks && !has_live && !has_scroll && !has_caret_pulse && !has_hard_caret_step && self.ambient.is_none()) { return Err("a slot moved"); }
        if has_icons && !self.icon_slots_ready() { return Err("an animated icon needs an atlas slot"); }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        let rewind_active = if let Some(rewind) = self.motion.rewind() {
            if !rewind.can_record_unchanged(self.motion.rewind_writer_id(), self.viewport) {
                return Err("rewind: needs sync");
            }
            if self.paint.keep.or_init().cycles.slides.iter().any(|sl| !sl.can_update_drawn()) {
                return Err("rewind: slide");
            }
            let active = !rewind.is_paused();
            if active && self.paint.keep.or_init().cycles.has_inexact_rewind_cycle {
                return Err("rewind: keyed cycle");
            }
            active
        } else {
            false
        };
        #[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))))]
        let rewind_active = false;
        let mut t = self.t + dt * f64::from(self.time_scale);
        if !self.animating && let Some((deadline, animation_time)) = self.motion.loop_wake() {
            let elapsed = animation_time - (deadline - wall).max(0.0) * f64::from(self.time_scale);
            t = t.max(elapsed);
        }
        let step_dt = (t - self.t) as f32;
        self.paint.slide_poses(&self.tree.nodes, self.tree.geom(&self.commit.layout), &self.motion, &self.scene, &self.instances, self.t, self.reduced_motion, rewind_active, t)?;
        let (mut seq_vals, mut turns, mut opacity_plan, mut offset_plan) = self.paint.keep.get_mut().map_or_else(
            || (Vec::new(), Vec::new(), fast::OpacityPlan::default(), offset::OffsetPlan::default()),
            |k| {
                let c = &mut k.cycles;
                (std::mem::take(&mut c.seq_vals_scratch), std::mem::take(&mut c.turns_scratch), std::mem::take(&mut c.opacity_plan_scratch), std::mem::take(&mut c.offset_plan_scratch))
            },
        );
        let res: Result<(), &'static str> = (|| {
            sequence::plan_opacities_into(self, t, &mut seq_vals)?;
            self.rotation_turns_into(wall, t, &mut turns)?;
            self.plan_opacity_slots_into(wall, t, has_live, &mut opacity_plan, &mut offset_plan)?;
            let scroll_step = self.plan_scroll_slots(step_dt)?;
            let scroll_steps = scroll_step.as_slice();
            let caret_plan = self.plan_caret_pulse(wall, has_caret_pulse)?;
            let shape_plan = if has_dirty_shapes {
                Some(crate::runtime::paint::hooks::plan_loop_shape_splices(self)?)
            } else {
                None
            };
            if check {
                // What the step would draw, for the ordinary frame that runs instead (`loop_checked`).
                let mut predicted = self.instances.clone();
                for s in &self.paint.keep.or_init().cycles.slots {
                    s.apply(s.curve.sample(wall), &mut predicted);
                }
                for (s, &v) in self.paint.keep.or_init().cycles.sequences.iter().zip(&seq_vals) {
                    s.apply(v, &mut predicted);
                }
                for s in &self.paint.keep.or_init().cycles.dot_cycles {
                    s.apply(wall, self.reduced_motion, &mut predicted);
                }
                for (r, &turn) in self.paint.keep.or_init().cycles.rotations.iter().zip(&turns) {
                    predicted[r.at].params[0] = turn;
                }
                self.paint.predict_slides(&mut predicted);
                if has_icons {
                    self.predict_icon_slots(t, &mut predicted);
                }
                self.predict_opacity_plan(&opacity_plan, &mut predicted);
                self.predict_offset_steps(&offset_plan, &mut predicted);
                self.predict_scroll_steps(scroll_steps, &mut predicted);
                if let Some(cp) = caret_plan
                    && let Some(slot) = &self.paint.keep.or_init().cycles.caret_pulse
                {
                    slot.apply_fill(cp.fill, &mut predicted);
                }
                if let Some(sp) = shape_plan {
                    crate::runtime::paint::hooks::predict_loop_shape_splices(self, sp, &mut predicted);
                }
                self.paint.keep.or_insert().cycles.check = Some(predicted);
                self.paint.keep.or_insert().cycles.check_clock = Some(wall);
                self.paint.keep.or_insert().cycles.check_t = Some(t);
                return Err("checked against an ordinary frame");
            }
            let stamp_snap = self.idle_stamp_loop_snapshot();
            let spatial_patch = begin_loop_spatial_patch(
                self,
                &turns,
                true,
                Some(&offset_plan),
                scroll_steps,
                shape_plan.as_ref(),
            );
            let has_offset_updates = !offset_plan.is_empty();
            let has_track_or_offset = !opacity_plan.track_updates.is_empty()
                || !opacity_plan.live_updates.is_empty()
                || !opacity_plan.fill_updates.is_empty()
                || has_offset_updates;
            self.clock = wall;
            self.t = t;
            self.motion.note_loop_clock_step(wall, t);
            self.scene.set_time(t);
            let _ = self.text.mask_cache_frame(false);
            self.sample_cycle_slots(patched);
            sequence::apply_opacities(self, &seq_vals, patched, true);
            self.apply_rotations(&turns, patched);
            self.paint.apply_slides(&self.tree.nodes, self.tree.geom(&self.commit.layout), &self.scene, &mut self.instances, patched, false);
            let icon_wake = if has_icons { self.sample_icon_slots(patched) } else { None };
            self.apply_opacity_plan(&opacity_plan, &offset_plan, wall, patched);
            self.scroll.scroll_motion_frame = if scroll_steps.is_empty() { 0 } else {
                self.apply_scroll_steps(scroll_steps, patched); self.frame.last_outer_frame_id()
            };
            let applied_caret_pulse = caret_plan.is_some();
            if let Some(cp) = caret_plan {
                self.apply_caret_pulse(cp, wall, patched);
            }
            let spliced_shape = shape_plan.is_some();
            if let Some(sp) = shape_plan {
                crate::runtime::paint::hooks::apply_loop_shape_splices(self, sp);
            }
            for range in &self.paint.keep.or_init().cycles.spliced_shape_ranges {
                patched.extend(range.start..range.end);
            }
            if has_icons {
                self.paint.icon_anim_wake = icon_wake;
            }
            self.rearm_loop_wake(icon_wake);
            #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
            if rewind_active {
                self.record_loop_rewind(&opacity_plan, &offset_plan, scroll_steps);
            }
            rune_core::sort::sort_u32(patched);
            patched.dedup();
            if !patched.is_empty() {
                let fast = self.paint.fast.or_insert();
                fast.loop_steps = fast.loop_steps.wrapping_add(1);
            }
            spatial_patch.finish(self, patched);
            self.sync_loop_step_upload_prefix(patched, None);
            if !scroll_steps.is_empty() {
                if !self.animating {
                    self.record_idle_paint_stamp(false, false, false);
                } else if let Some(fast) = self.paint.fast.get_mut() {
                    fast.clear_idle_stamp();
                }
            } else {
                if has_track_or_offset {
                    let node_index = &self.tree.node_index;
                    quiet::prune_patched_track_moved(
                        self.paint.keep.or_insert(),
                        &opacity_plan,
                        &offset_plan,
                        |id, start, end| node_index.get(&id).is_some_and(|&i| i >= start && i < end),
                    );
                }
                if has_track_or_offset && !self.animating {
                    self.record_idle_paint_stamp(false, false, false);
                } else {
                    self.sync_idle_stamp_after_loop_step(stamp_snap, applied_caret_pulse, spliced_shape);
                }
            }
            Ok(())
        })();
        put_loop_scratch(self, seq_vals, turns, opacity_plan, offset_plan);
        res
    }

    /// `RUNE_LOOP_CHECK=1` is set (`checking`).
    fn loop_check_on(&self) -> bool { checking() }

    /// `RUNE_LOOP_CHECK=1`: what the last loop-only step would have drawn against what the
    /// ordinary frame that ran instead drew. The instances that differ, and by how much at most
    /// (the largest difference in any field, in pixels or colour; infinite when their number or
    /// soft edges differ). None when no step was checked.
    fn loop_checked(&mut self) -> Option<(usize, f32)> {
        self.paint.keep.or_insert().cycles.check_clock = None;
        self.paint.keep.or_insert().cycles.check_t = None;
        let predicted = self.paint.keep.or_insert().cycles.check.take()?;
        if predicted.len() != self.instances.len() { return Some((usize::MAX, f32::INFINITY)); }
        let (mut differ, mut worst) = (0, 0.0f32);
        for (i, (p, q)) in predicted.iter().zip(&self.instances).enumerate() {
            if bytemuck::bytes_of(p) == bytemuck::bytes_of(q) { continue; }
            let fields = |i: &Instance| [i.rect, i.radii, i.fill, i.border, i.params, i.uv, i.clip];
            let d = if p.fade != q.fade { f32::INFINITY } else {
                fields(p).iter().flatten().zip(fields(q).iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
            };
            if d > 1e-3 {
                differ += 1;
                // `RUNE_LOOP_CHECK_DETAIL=1`: which instance, and what the step and the frame had.
                if detail() {
                    eprintln!("rune: loop check: instance {i} (kind {}) step {:?} frame {:?}", q.params[1], (p.rect, p.fill, p.params, p.clip, p.uv), (q.rect, q.fill, q.params, q.clip, q.uv));
                }
            }
            worst = worst.max(d);
        }
        Some((differ, worst))
    }

    /// A layer may have folded a primitive after its slot was observed. Never patch a different
    /// instance, even if the instance count stayed the same.
    fn slots_hold(&self) -> bool {
        let c = &self.paint.keep.or_init().cycles;
        c.slots.iter().all(|s| s.holds(&self.instances))
            && c.sequences.iter().all(|s| s.holds(&self.instances))
            && c.dot_cycles.iter().all(|s| s.holds(&self.instances))
            && c.rotations.iter().all(|s| self.instances.get(s.at).is_some_and(|q| q.rect == s.rect && q.kind() == Some(crate::render::Kind::Glyph) && q.uv == s.uv))
            && c.icons.iter().all(|s| self.instances.get(s.at).is_some_and(|q| q.rect == s.rect && q.kind() == Some(crate::render::Kind::Glyph)))
            && c.track_slots.iter().all(|s| s.holds(&self.instances))
            && c.fill_slots.iter().all(|s| s.holds(&self.instances))
            && c.offsets.iter().all(|s| s.holds(&self.instances))
            && c.scrolls.iter().all(|s| s.holds(&self.instances))
            && c.caret_pulse.as_ref().is_none_or(|cp| cp.holds(&self.instances))
            && self.retained_slides_pose_valid()
    }

    /// True when every recorded animated icon already has both double-buffered atlas slots on
    /// live (non-evicted) pages so `loop_step` never allocates or evicts a glyph page.
    fn icon_slots_ready(&self) -> bool {
        if self.paint.keep.or_init().cycles.icons.is_empty() {
            return true;
        }
        crate::runtime::hooks::icon_slots_ready(self)
    }

    fn icon_slots_ready_impl(&self) -> bool {
        self.paint.keep.or_init().cycles.icons.iter().all(|s| {
            self.text.icon_anim_slots_ready_with_playback_source(&s.ic, s.sized, s.facing, s.stroke_scale, s.rate, s.playback, s.scope_id)
        })
    }

    /// Evaluates animated SVG icon slots at `t` into `predicted` for `RUNE_LOOP_CHECK=1`.
    /// Updates the in-place double-buffered atlas tiles without mutating stored playback clocks so
    /// the ordinary frame running immediately after advances identically and reuses the tile slot.
    fn predict_icon_slots(&mut self, t: f64, predicted: &mut [Instance]) {
        if self.paint.keep.or_init().cycles.icons.is_empty() {
            return;
        }
        crate::runtime::hooks::predict_icon_slots(self, t, predicted);
    }

    fn predict_icon_slots_impl(&mut self, t: f64, predicted: &mut [Instance]) {
        for s in &self.paint.keep.or_init().cycles.icons {
            let Some((dur, is_indef)) = self.text.icon_anim_clip_info_source(&s.ic) else { continue };
            let ic_key = s.ic.cache_key();
            let mut clock = self.paint.icon_playback_clock(s.node_id, s.scope_id, ic_key);
            let sample = clock.advance(s.playback, dur, is_indef, t, self.reduced_motion);
            let mount_t = if s.playback.is_auto() && !is_indef { t - sample.sample_t } else { 0.0 };
            let input = crate::text::PlaybackInput { playback: s.playback, clock, reduced_motion: self.reduced_motion };
            let Some(anim) = self.text.animated_icon_quad_in_place_with_playback_source(&s.ic, s.sized, s.origin, s.facing, s.stroke_scale, s.rate, t, mount_t, input, s.scope_id) else {
                continue;
            };
            let next = icon_inst(&anim.quad, s.origin, s.draw_side, s.turn, [0.0; 4], [0.0; 4], [0.0; 4]);
            let q = &mut predicted[s.at];
            q.uv = next.uv;
            q.params[2] = next.params[2];
        }
    }

    /// Evaluates animated SVG icon slots in place without rebuilding or walking the paint tree,
    /// patching only the `uv` and atlas page of instances whose quantized pixels actually changed
    /// and returning the earliest next animated-icon sample timestamp (in animation time).
    fn sample_icon_slots(&mut self, patched: &mut Vec<u32>) -> Option<f64> {
        if self.paint.keep.or_init().cycles.icons.is_empty() {
            return None;
        }
        crate::runtime::hooks::sample_icon_slots(self, patched)
    }

    fn sample_icon_slots_impl(&mut self, patched: &mut Vec<u32>) -> Option<f64> {
        let icons = &self.paint.keep.or_init().cycles.icons;
        if icons.is_empty() {
            return None;
        }
        let mut next_wake: Option<f64> = None;
        let mut any_live = false;
        let mut any_moving = false;
        let clocks = &mut self.paint.icon_anim_clocks;
        for s in icons {
            let Some((dur, is_indef)) = self.text.icon_anim_clip_info_source(&s.ic) else { continue };
            let key = (s.node_id, s.scope_id, s.ic.cache_key());
            let clock = if s.playback.is_auto() && is_indef { clocks.get_mut(&key) } else { Some(clocks.entry(key).or_default()) };
            let (mount_t, clock_snap) = if let Some(clock) = clock {
                let sample = clock.advance(s.playback, dur, is_indef, self.t, self.reduced_motion);
                (if s.playback.is_auto() && !is_indef { self.t - sample.sample_t } else { 0.0 }, *clock)
            } else {
                (0.0, crate::PlaybackClock::new())
            };
            let input = crate::text::PlaybackInput { playback: s.playback, clock: clock_snap, reduced_motion: self.reduced_motion };
            let Some(anim) = self.text.animated_icon_quad_in_place_with_playback_source(&s.ic, s.sized, s.origin, s.facing, s.stroke_scale, s.rate, self.t, mount_t, input, s.scope_id) else {
                continue;
            };
            match anim.state {
                crate::text::AnimState::Moving => {
                    any_live = true;
                    any_moving = true;
                }
                crate::text::AnimState::WaitingUntil(at) => {
                    any_live = true;
                    next_wake = Some(match next_wake { Some(w) => w.min(at), None => at });
                }
                crate::text::AnimState::Finished => {}
            }
            let next = icon_inst(&anim.quad, s.origin, s.draw_side, s.turn, [0.0; 4], [0.0; 4], [0.0; 4]);
            let q = &mut self.instances[s.at];
            if anim.changed || q.uv != next.uv || q.params[2] != next.params[2] {
                q.uv = next.uv;
                q.params[2] = next.params[2];
                patched.push(s.at as u32);
            }
        }
        self.paint.animated_icons_shown = any_live;
        let icon_moving = any_moving && self.time_scale > 0.0;
        self.paint.animated_icons = icon_moving;
        let mut sources = self.motion.anim_sources() & !AnimSource::ICON_ANIM;
        if icon_moving {
            sources |= AnimSource::ICON_ANIM;
        }
        self.motion.set_anim_sources(sources);
        self.animating = sources != 0;
        next_wake
    }

    /// Samples each cycle at the clock into its slot, re-reporting previously-mutated slots for
    /// missed-drawable safety (`loop_step` / `paint_cycle_tick`).
    fn sample_cycle_slots(&mut self, patched: &mut Vec<u32>) {
        self.sample_cycle_slots_with(patched, true);
    }

    /// Samples each opacity cycle and GPU `DotCycle` at `self.clock`.
    ///
    /// When `include_prior_dirty` is `false` (`try_patch_quiet_loops`), only slots whose written
    /// instance bits actually changed on this frame are pushed into `patched`, keeping
    /// `loop_steps`, `Presented::digest_cache`, and `UploadPrefixTracker` intact on unchanged
    /// quiet polls between stepped ticks. When `include_prior_dirty` is `true` (`loop_step` /
    /// `paint_cycle_tick`), any slot already mutated since the last full build is also re-reported
    /// so a renderer that missed an earlier drawable redraws every diverged slot.
    fn sample_cycle_slots_with(
        &mut self,
        patched: &mut Vec<u32>,
        include_prior_dirty: bool,
    ) {
        let clock = self.clock;
        let reduced_motion = self.reduced_motion;
        let slot_count = self.paint.keep.or_init().cycles.slots.len();
        for idx in 0..slot_count {
            let (node, op_sc, paint_sc, hit_sc, v, changed, desc_len) = {
                let s = &self.paint.keep.or_init().cycles.slots[idx];
                let v = s.curve.sample(clock);
                let changed = s.apply_changed(v, &mut self.instances);
                (s.node, s.opacity_scale, s.paint_scale, s.hit_scale, v, changed, s.descendants.len())
            };
            self.paint.inh_scratch[node].opacity = v * op_sc;
            self.paint.update_inh_mod_at_anim(node, |m| {
                if let Some(ps) = paint_sc { m.paint_opacity = v * ps; }
                m.hit_opacity = v * hit_sc;
            });
            for di in 0..desc_len {
                let (child, op_scale, hit_scale) = self.paint.keep.or_init().cycles.slots[idx].descendants[di];
                self.paint.inh_scratch[child].opacity = v * op_scale;
                self.paint.update_inh_mod_at_anim(child, |m| m.hit_opacity = v * hit_scale);
            }
            let cyc = &mut self.paint.keep.or_insert().cycles;
            if changed {
                if idx < 64 {
                    cyc.slots_dirty |= 1u64 << idx;
                } else {
                    cyc.slots_dirty_overflow = true;
                }
            }
            let was_dirty = if idx < 64 {
                (cyc.slots_dirty & (1u64 << idx)) != 0
            } else {
                cyc.slots_dirty_overflow
            };
            if changed || (include_prior_dirty && was_dirty) {
                cyc.slots[idx].push_indices(patched);
            }
        }
        let cyc = &mut self.paint.keep.or_insert().cycles;
        for (idx, s) in cyc.dot_cycles.iter_mut().enumerate() {
            let mut changed = false;
            if !s.matches_sample(clock, reduced_motion) {
                let held = s.spec.held(reduced_motion);
                let sampled_clock = s.spec.sample_clock(clock);
                let slice = &mut self.instances[s.first_inst..s.first_inst + s.count];
                for (inst, dot) in slice.iter_mut().zip(s.spec.dots.iter()) {
                    let v = dot_cycle::sample_dot_opacity(dot, sampled_clock, held);
                    let dot_o = s.scale * v;
                    let base = blend::flat_base(s.color, s.srgb, s.color.a * dot_o < 1.0);
                    let fill = base.map(|c| c * dot_o);
                    if inst.fill.map(f32::to_bits) != fill.map(f32::to_bits)
                        || inst.params[3].to_bits() != dot_o.to_bits()
                    {
                        inst.fill = fill;
                        inst.params[3] = dot_o;
                        changed = true;
                    }
                }
                s.sampled_clock_bits = sampled_clock.to_bits();
                s.reduced_motion = reduced_motion;
            }
            if changed {
                if idx < 64 {
                    cyc.dot_cycles_dirty |= 1u64 << idx;
                } else {
                    cyc.dot_cycles_dirty_overflow = true;
                }
            }
            let was_dirty = if idx < 64 {
                (cyc.dot_cycles_dirty & (1u64 << idx)) != 0
            } else {
                cyc.dot_cycles_dirty_overflow
            };
            if changed || (include_prior_dirty && was_dirty) {
                s.push_indices(patched);
            }
        }
    }



}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintCycleStepCoreExt {
    fn cycle_paint(&self) -> (u64, Vec<u32>);
    fn cycle_shape_spliced(&self) -> bool;
    fn paint_count(&self) -> u64;
    fn instances_digest_key(&self) -> (u64, u64, u64, usize);
    #[cfg(any(test, feature = "test-helpers"))]
    fn bump_loop_steps_for_test(&mut self);
    fn loop_step(&mut self, dt: f64) -> Result<Vec<u32>, &'static str>;
    fn loop_step_into(&mut self, dt: f64, out: &mut Vec<u32>) -> Result<(), &'static str>;
    fn loop_step_checked(&mut self, dt: f64) -> Result<Vec<u32>, &'static str>;
    #[cfg(any(test, feature = "test-helpers"))]
    fn set_loop_check_clock(&mut self, clock: f64);
    fn set_paint_keep_copies(&mut self, copies: bool);
    #[cfg(any(test, feature = "test-helpers"))]
    fn set_paint_keep_force_copy(&mut self, on: bool);
    #[cfg(any(test, feature = "test-helpers"))]
    fn loop_step_with_check(&mut self, dt: f64, check: bool) -> Result<Vec<u32>, &'static str>;
    fn loop_step_with_check_into(&mut self, dt: f64, check: bool, patched: &mut Vec<u32>) -> Result<(), &'static str>;
    fn loop_check_on(&self) -> bool;
    fn loop_checked(&mut self) -> Option<(usize, f32)>;
    fn slots_hold(&self) -> bool;
    fn icon_slots_ready(&self) -> bool;
    fn icon_slots_ready_impl(&self) -> bool;
    fn predict_icon_slots(&mut self, t: f64, predicted: &mut [Instance]);
    fn predict_icon_slots_impl(&mut self, t: f64, predicted: &mut [Instance]);
    fn sample_icon_slots(&mut self, patched: &mut Vec<u32>) -> Option<f64>;
    fn sample_icon_slots_impl(&mut self, patched: &mut Vec<u32>) -> Option<f64>;
    fn sample_cycle_slots(&mut self, patched: &mut Vec<u32>);
    fn sample_cycle_slots_with(&mut self, patched: &mut Vec<u32>, include_prior_dirty: bool);
}
