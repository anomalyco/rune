//! Loop-only step execution (`RuntimeCore::loop_step`), parity verification (`loop_checked`),
//! rotation/icon slot sampling, and wake re-arming split from `cycle.rs`.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
#[path = "step/retained.rs"]
#[doc(hidden)] pub mod retained;
#[path = "step/tick.rs"]
#[doc(hidden)] pub mod tick;

use super::*;

impl CyclePaint {
    /// Paint drew node `node`'s loop, one a loop-only step has to draw too: not one reduced
    /// motion holds still (`LoopTrack::held_still`), which records no slot and doesn't move.
    #[inline]
    #[doc(hidden)] pub fn note_drawn_loop(&mut self, node: usize) {
        self.drawn_loops.push(node);
    }

    #[inline]
    #[doc(hidden)] pub fn open_slide_owns(&self, node: usize) -> bool {
        self.open.is_some_and(|k| self.slides[k].owns_node(node))
    }

    #[inline]
    fn retained_slot_counts(&self) -> [usize; 6] {
        [
            self.drawn_loops.len(),
            self.dot_cycle_count,
            self.icons.len(),
            self.track_slots.len(),
            self.slides.len(),
            usize::from(self.caret_pulse.is_some()),
        ]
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
        if self.paint.has_busy_retained_layers() || self.paint.keep.or_init().cycles.retained_conflict {
            return Err("retained present");
        }
        // Checked on the virtual clock (headless), the step is due where the frame will be.
        let virtual_check = check && self.wall_start.is_none();
        let wall = if virtual_check { self.clock + dt } else { self.now_clock() };
        let keep = &self.paint.keep.or_init().cycles;
        let loops = keep.slots.len() + keep.rotations.len() + keep.slides.iter().map(super::super::slide::Slide::loop_count).sum::<usize>();
        let drawn_loops = keep.drawn_loops.len();
        let has_icons = !keep.icons.is_empty();
        let has_dot_cycles = keep.dot_cycle_count > 0;
        let has_loops = drawn_loops > 0 || !keep.dot_cycles.is_empty();
        // Paint recorded a running loop or dot cycle: under reduced motion, only an essential one.
        let has_running_loops = loops > 0 || has_dot_cycles;
        let has_track_slots = !keep.track_slots.is_empty();
        let has_live_slots = self.has_live_opacity_slots();
        let has_scroll_slots = !keep.scrolls.is_empty();
        let has_caret_pulse_slot = keep.caret_pulse.as_ref().is_some_and(CaretPulseSlot::is_pulse);
        let has_caret_hard_slot = keep.caret_pulse.as_ref().is_some_and(CaretPulseSlot::is_hard);
        let has_tracks = (self.motion.anim_sources & AnimSource::TRACKS) != 0 || self.scene.store().running();
        let external_live_wake = self.frame.live.waker().visible_pending();
        let live_src = (self.motion.anim_sources & AnimSource::LIVE) != 0;
        let has_live = !external_live_wake && self.frame.live.dirty() && live_src;
        let has_scroll = (self.motion.anim_sources & AnimSource::SCROLL) != 0;
        let has_caret_pulse = (self.motion.anim_sources & AnimSource::CARET_PULSE) != 0;
        let caret_hard_due = self.edit.caret_blink.due().is_some_and(|(_, d)| wall + 1e-9 >= d || (!self.animating && self.loop_wake_due(d, wall)));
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
        self.paint.slide_poses(&self.tree.nodes, &self.motion, &self.scene, &self.instances, self.t, self.reduced_motion, rewind_active, t)?;
        let turns = self.rotation_turns(wall, t)?;
        let opacity_plan = self.plan_opacity_slots(wall, t, has_live)?;
        let scroll_steps = self.plan_scroll_slots(step_dt)?;
        let caret_plan = self.plan_caret_pulse(wall, has_caret_pulse)?;
        let shape_plan = if has_dirty_shapes { Some(crate::runtime::paint::hooks::plan_loop_shape_splices(self)?) } else { None };
        if check {
            // What the step would draw, for the ordinary frame that runs instead (`loop_checked`).
            let mut predicted = self.instances.clone();
            for s in &self.paint.keep.or_init().cycles.slots {
                s.apply(s.curve.sample(wall), &mut predicted);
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
            self.predict_scroll_steps(&scroll_steps, &mut predicted);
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
        let non_quiet_slots = !scroll_steps.is_empty()
            || !opacity_plan.track_updates.is_empty()
            || !opacity_plan.live_updates.is_empty();
        self.clock = wall;
        self.t = t;
        self.motion.note_loop_clock_step(wall, t);
        self.scene.set_time(t);
        let _ = self.text.mask_cache_frame(false);
        self.sample_cycle_slots(patched);
        self.apply_rotations(&turns, patched);
        self.paint.apply_slides(&self.tree.nodes, &self.scene, &mut self.instances, patched, false);
        let icon_wake = if has_icons { self.sample_icon_slots(patched) } else { None };
        self.apply_opacity_plan(&opacity_plan, wall, patched);
        self.scroll.scroll_motion_frame = if scroll_steps.is_empty() { 0 } else {
            self.apply_scroll_steps(&scroll_steps, patched); self.frame.last_outer_frame_id()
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
            self.record_loop_rewind(&opacity_plan);
        }
        rune_core::sort::sort_u32(patched);
        patched.dedup();
        if !patched.is_empty() {
            let fast = self.paint.fast.or_insert();
            fast.loop_steps = fast.loop_steps.wrapping_add(1);
        }
        self.sync_loop_step_upload_prefix(patched, None);
        if non_quiet_slots {
            if !self.animating {
                if !opacity_plan.track_updates.is_empty() || !opacity_plan.live_updates.is_empty() {
                    let keep = self.paint.keep.or_insert();
                    let slots = &keep.cycles.track_slots;
                    // Updated opacity slots already invalidated their `PaintRec` keep chain in
                    // `apply_single_opacity_slot`, so drop only their IDs from `keep.moved` to
                    // allow `record_idle_paint_stamp` to restore `idle_stamp` when nothing else moved.
                    keep.moved.retain(|id| {
                        !opacity_plan
                            .track_updates
                            .iter()
                            .chain(&opacity_plan.live_updates)
                            .any(|&(idx, _)| slots[idx].node_id == *id)
                    });
                }
                self.record_idle_paint_stamp(false, false, false);
            } else {
                if let Some(fast) = self.paint.fast.get_mut() { fast.clear_idle_stamp(); }
            }
        } else {
            self.sync_idle_stamp_after_loop_step(stamp_snap, applied_caret_pulse, spliced_shape);
        }
        Ok(())
    }

    /// `RUNE_LOOP_CHECK=1` is set (`checking`).
    fn loop_check_on(&self) -> bool { checking() }

    /// Why a loop on screen has no slot or window (`loop_step`'s answer): the first such loop's
    /// reason, from what paint read.
    fn loop_refusal(&self) -> &'static str {
        let c = &self.paint.keep.or_init().cycles;
        if let Some(why) = c.missed { return why; }
        for &i in &c.drawn_loops {
            if c.slots.iter().any(|s| s.node == i)
                || c.rotations.iter().any(|s| s.node == i)
                || c.slides.iter().any(|s| s.owns_node(i))
            {
                continue;
            }
            let n = &self.tree.nodes[i];
            if self.motion.loop_held(n.id, self.reduced_motion) { return "a held loop still settling"; }
            match n.looping.as_ref().map(|l| l.kind) {
                Some(rune_motion::LoopKind::OpacityCycle(_)) => {
                    let inh = self.paint.inh_scratch.get(i).copied().unwrap_or_default();
                    let parent = n.parent().map_or_else(|| self.root_inh(), |p| self.paint.inh_scratch[p]);
                    return if inh.in_cache() || inh.skip_paint() || self.paint.inh_mod_of(&inh).turn != 0 || self.paint.inh_cold_of(&inh).blur != 0.0
                            || parent.in_cache() || parent.skip_paint() || self.paint.inh_mod_of(&parent).turn != 0 { "a cycle in a layer" }
                        else if !self.paint.seen.get(i).copied().unwrap_or(false) { "a cycle out of sight" }
                        else if !n.a11y.hidden { "a cycle screen readers see" }
                        else if n.vis.layer_opacity != 1.0 || n.vis.paint_alpha != 1.0 { "a cycle that fades itself" }
                        else if n.handlers.get().is_some() || n.focus.get().is_some() || n.vis_flags.hit() { "a cycle that takes input" }
                        else { "a cycle paint didn't record" };
                }
                Some(rune_motion::LoopKind::Rotation | rune_motion::LoopKind::RotationPaced { .. }) => {
                    let inh = self.paint.inh_scratch.get(i).copied().unwrap_or_default();
                    let parent = n.parent().map_or_else(|| self.root_inh(), |p| self.paint.inh_scratch[p]);
                    return if inh.in_cache() || inh.skip_paint() || self.paint.inh_mod_of(&inh).turn != 0 || parent.in_cache() || parent.skip_paint() || self.paint.inh_mod_of(&parent).turn != 0 { "a rotation in a layer" }
                        else if !self.paint.seen.get(i).copied().unwrap_or(false) { "a rotation out of sight" }
                        else if self.tree.nodes.get(i + 1).is_some_and(|m| m.parent() == Some(i)) { "a rotation with children" }
                        else if n.handlers.get().is_some() || n.focus.get().is_some() || n.vis_flags.hit() { "a rotation that takes input" }
                        else if n.vis.icon.is_none() { "a rotation without an icon" }
                        else { "a rotation paint didn't record" };
                }
                _ => return "a loop that isn't a cycle, a rotation or a window",
            }
        }
        "a loop it can't draw"
    }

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
            && c.dot_cycles.iter().all(|s| s.holds(&self.instances))
            && c.rotations.iter().all(|s| self.instances.get(s.at).is_some_and(|q| q.rect == s.rect && q.params[1] == KIND_GLYPH && q.uv == s.uv))
            && c.icons.iter().all(|s| self.instances.get(s.at).is_some_and(|q| q.rect == s.rect && q.params[1] == KIND_GLYPH))
            && c.track_slots.iter().all(|s| s.holds(&self.instances))
            && c.scrolls.iter().all(|s| s.holds(&self.instances))
            && c.caret_pulse.as_ref().is_none_or(|cp| cp.holds(&self.instances))
            && self.retained_slides_pose_valid()
    }

    /// The angle (radians) each recorded rotation slot takes at animation time `t`, or why a step
    /// can't draw it.
    fn rotation_turns(&self, wall: f64, t: f64) -> Result<Vec<f32>, &'static str> {
        let rotations = &self.paint.keep.or_init().cycles.rotations;
        if rotations.is_empty() {
            return Ok(Vec::new());
        }
        let store = self.scene.store();
        let mut turns = Vec::with_capacity(rotations.len());
        for s in rotations {
            let track = self.motion.loop_track(s.node_id).ok_or("a rotation stopped")?;
            let time = store.node_time(s.node_id) + (t - self.t) * f64::from(store.node_time_scale(s.node_id));
            if !track.active(time) {
                return Err("a rotation stopped");
            }
            turns.push(s.base_turn + track.sample_at(time, wall, self.reduced_motion));
        }
        Ok(turns)
    }

    /// Writes each rotation slot's sampled angle into its `KIND_GLYPH` instance, preserving
    /// missed-drawable re-reporting for `loop_step` (`include_prior_dirty = true`).
    fn apply_rotations(&mut self, turns: &[f32], patched: &mut Vec<u32>) {
        self.apply_rotations_with(turns, patched, true);
    }

    /// Writes each rotation slot's sampled angle into its `KIND_GLYPH` instance, reporting a slot
    /// in `patched` only when its `params[0]` bits changed (or when `include_prior_dirty` is true
    /// and the slot already mutated since the last full build).
    fn apply_rotations_with(
        &mut self,
        turns: &[f32],
        patched: &mut Vec<u32>,
        include_prior_dirty: bool,
    ) {
        for (s, &turn) in self.paint.keep.or_insert().cycles.rotations.iter_mut().zip(turns) {
            let dst = &mut self.instances[s.at].params[0];
            let changed = dst.to_bits() != turn.to_bits();
            if changed {
                *dst = turn;
                s.dirty_since_build = true;
            }
            if changed || (include_prior_dirty && s.dirty_since_build) {
                patched.push(s.at as u32);
            }
        }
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
        let count = self.paint.keep.or_init().cycles.icons.len();
        for idx in 0..count {
            let s = self.paint.keep.or_init().cycles.icons[idx].clone();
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
        if self.paint.keep.or_init().cycles.icons.is_empty() {
            return None;
        }
        let mut next_wake: Option<f64> = None;
        let mut any_live = false;
        let mut any_moving = false;
        let count = self.paint.keep.or_init().cycles.icons.len();
        for idx in 0..count {
            let s = self.paint.keep.or_init().cycles.icons[idx].clone();
            let Some((dur, is_indef)) = self.text.icon_anim_clip_info_source(&s.ic) else { continue };
            let ic_key = s.ic.cache_key();
            let (mount_t, clock_snap) = if s.playback.is_auto() && is_indef && !self.paint.has_icon_playback_clock(s.node_id, s.scope_id, ic_key) {
                (0.0, crate::PlaybackClock::new())
            } else {
                let clock = self.paint.icon_playback_clock_mut(s.node_id, s.scope_id, ic_key);
                let sample = clock.advance(s.playback, dur, is_indef, self.t, self.reduced_motion);
                let mt = if s.playback.is_auto() && !is_indef { self.t - sample.sample_t } else { 0.0 };
                (mt, *clock)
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

    /// Re-arms `loop_wake` to the earlier of any quantized GPU `DotCycle` boundary, any stepped
    /// ambient loop wake, and `icon_wake`.
    fn rearm_loop_wake(&mut self, icon_wake: Option<f64>) {
        let prev_scroll_hold = self.motion.scroll_hold_wake();
        self.motion.clear_loop_wake();
        let c = &self.paint.keep.or_init().cycles;
        let has_other_loops = !c.slots.is_empty() || !c.rotations.is_empty() || !c.slides.is_empty();
        let store = self.scene.store();
        for s in &c.dot_cycles {
            let node_time_scale = self
                .tree
                .nodes
                .get(s.node)
                .map_or(0.0, |n| store.node_time_scale(n.id));
            if node_time_scale > 0.0
                && !s.spec.held(self.reduced_motion)
                && s.spec.has_animated_dots()
                && let Some((hz, dt)) = crate::runtime::paint::helpers::dot_cycle_wake_rate(&s.spec, self.host.renderer_kind.is_cpu())
            {
                let next_clock = if self.clock >= 0.0 {
                    (((self.clock * hz) + 1e-9).floor() + 1.0) / hz
                } else {
                    self.clock + dt
                };
                let wait = (next_clock - self.clock).max(1e-9);
                self.motion
                    .arm_loop_wake(next_clock, self.t + wait * f64::from(self.time_scale));
            }
        }
        if (has_other_loops || c.dot_cycles.is_empty())
            && let Some(dt) = self
                .ambient
                .map(|a| c.ambient_period.unwrap_or_else(|| f64::from(a)))
        {
            self.motion
                .arm_loop_wake(self.clock + dt, self.t + dt * f64::from(self.time_scale));
        }
        if let Some(at) = icon_wake && self.time_scale > 0.0 {
            let wake = self.clock + (at - self.t).max(0.0) / f64::from(self.time_scale);
            self.motion.arm_loop_wake(wake, at);
        }
        if let Some((_, blink_due)) = self.edit.caret_blink.due() {
            self.wake_for_caret_blink(blink_due);
        }
        self.motion.set_scroll_hold_wake(prev_scroll_hold);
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



    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    fn record_loop_rewind(&mut self, opacity_plan: &fast::OpacityPlan) {
        let c = &self.paint.keep.or_init().cycles;
        let any_slide = c.slides.iter().any(|sl| sl.has_rewind_target);
        let any_track = opacity_plan.track_updates.iter().chain(&opacity_plan.live_updates)
            .any(|&(idx, _)| c.track_slots[idx].has_rewind_target);
        if !c.has_keyed_cycle && !any_slide && !any_track {
            self.motion.record_rewind_unchanged(self.clock, self.viewport, &self.tree.nodes, &self.paint);
            return;
        }
        let mut changed = std::mem::take(&mut self.paint.keep.or_insert().cycles.rewind_changed);
        let mut deltas = std::mem::take(&mut self.paint.keep.or_insert().cycles.rewind_deltas);
        changed.clear();
        let c = &self.paint.keep.or_init().cycles;
        if c.has_keyed_cycle {
            for s in &c.slots { s.push_rewind_nodes(&self.tree.nodes, &mut changed); }
        }
        if any_slide {
            for sl in &c.slides { sl.push_rewind_nodes(&self.tree.nodes, &mut changed); }
        }
        if any_track {
            for &(idx, _) in opacity_plan.track_updates.iter().chain(&opacity_plan.live_updates) {
                c.track_slots[idx].push_rewind_nodes(&self.tree.nodes, &mut changed);
            }
        }
        rune_core::sort::sort_usize(&mut changed);
        changed.dedup();
        self.motion.record_rewind_slot_deltas(self.clock, self.viewport, &self.tree.nodes, &self.paint, &changed, &mut deltas);
        self.paint.keep.or_insert().cycles.rewind_changed = changed;
        self.paint.keep.or_insert().cycles.rewind_deltas = deltas;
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
    fn loop_refusal(&self) -> &'static str;
    fn loop_checked(&mut self) -> Option<(usize, f32)>;
    fn slots_hold(&self) -> bool;
    fn rotation_turns(&self, wall: f64, t: f64) -> Result<Vec<f32>, &'static str>;
    fn apply_rotations(&mut self, turns: &[f32], patched: &mut Vec<u32>);
    fn apply_rotations_with(&mut self, turns: &[f32], patched: &mut Vec<u32>, include_prior_dirty: bool);
    fn icon_slots_ready(&self) -> bool;
    fn icon_slots_ready_impl(&self) -> bool;
    fn predict_icon_slots(&mut self, t: f64, predicted: &mut [Instance]);
    fn predict_icon_slots_impl(&mut self, t: f64, predicted: &mut [Instance]);
    fn sample_icon_slots(&mut self, patched: &mut Vec<u32>) -> Option<f64>;
    fn sample_icon_slots_impl(&mut self, patched: &mut Vec<u32>) -> Option<f64>;
    fn rearm_loop_wake(&mut self, icon_wake: Option<f64>);
    fn sample_cycle_slots(&mut self, patched: &mut Vec<u32>);
    fn sample_cycle_slots_with(&mut self, patched: &mut Vec<u32>, include_prior_dirty: bool);
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    fn record_loop_rewind(&mut self, opacity_plan: &fast::OpacityPlan);
}
