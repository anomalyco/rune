//! Loop-only step execution (`RuntimeCore::loop_step`), parity verification (`loop_checked`),
//! rotation/icon slot sampling, and wake re-arming split from `cycle.rs`.

use super::*;

/// Maximum early-arrival tolerance when checking whether a paced loop's `loop_wake` is due.
///
/// When a hardware display link or frame cap paces a window at the same cadence as a capped loop
/// (for example `App::ambient_fps(30.0)` driving a 30 fps `Loader`), the runtime's own timer is
/// withheld and frames arrive on the paced display ticks instead. Frame-to-frame wakeup and
/// drawable-acquire jitter (~0.5–3 ms) routinely lands `wall` a few milliseconds before
/// `last_clock + interval`. Accepting up to a quarter of the armed interval (capped at 5 ms)
/// absorbs pacing jitter without accepting a full hardware tick early on 60 Hz (16.7 ms) or
/// 120 Hz (8.3 ms) panels, and without firing slow loops far ahead of their deadline.
const MAX_LOOP_DUE_SLACK: f64 = 0.005;

impl CyclePaint {
    /// Paint drew node `node`'s loop, one a loop-only step has to draw too: not one reduced
    /// motion holds still (`LoopTrack::held_still`), which records no slot and doesn't move.
    #[inline]
    pub(in crate::runtime::paint) fn note_drawn_loop(&mut self, node: usize) {
        self.drawn_loops.push(node);
    }

    #[inline]
    pub(in crate::runtime::paint) fn open_slide_owns(&self, node: usize) -> bool {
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
    pub(in crate::runtime::paint) fn begin_retained_capture(&mut self) {
        if self.open.is_some() || self.has_open_cycle() {
            self.retained_conflict = true;
        }
        self.retained_capture_counts = self.retained_slot_counts();
    }

    #[inline]
    pub(in crate::runtime::paint) fn end_retained_capture(&mut self) {
        if self.retained_slot_counts() != self.retained_capture_counts {
            self.retained_conflict = true;
        }
    }

    #[inline]
    pub(in crate::runtime::paint) fn mark_retained_conflict(&mut self) {
        self.retained_conflict = true;
    }

    /// Maps recorded base-stream slot indices into composited `RuntimeCore::instances` indices
    /// using `shifts` emitted by `finish_retained_paint()`.
    pub(in crate::runtime::paint) fn apply_retained_shifts(
        &mut self,
        shifts: &crate::present::CompositeShifts,
    ) {
        if shifts.entries.is_empty() {
            return;
        }
        let map = |idx: &mut usize| {
            *idx = shifts.offset_for(*idx as u32) as usize;
        };
        for s in &mut self.slots {
            match &mut s.kind {
                SlotKind::Rect { at, .. } => map(at),
                SlotKind::Layer { at, end, .. } => {
                    map(at);
                    map(end);
                }
                SlotKind::Instances(items) => {
                    for it in items {
                        map(&mut it.at);
                    }
                }
            }
        }
        for s in &mut self.dot_cycles {
            map(&mut s.first_inst);
        }
        for r in &mut self.rotations {
            map(&mut r.at);
        }
        for ic in &mut self.icons {
            map(&mut ic.at);
        }
        for ts in &mut self.track_slots {
            match &mut ts.kind {
                SlotKind::Rect { at, .. } => map(at),
                SlotKind::Layer { at, end, .. } => {
                    map(at);
                    map(end);
                }
                SlotKind::Instances(items) => {
                    for it in items {
                        map(&mut it.at);
                    }
                }
            }
        }
        if let Some(cp) = self.caret_pulse.as_mut() {
            for (at, _) in &mut cp.rects {
                map(at);
            }
        }
        for sl in &mut self.slides {
            let len = sl.instances.end.saturating_sub(sl.instances.start);
            if !shifts.range_is_contiguous(sl.instances.start, sl.instances.end) {
                self.retained_conflict = true;
                return;
            }
            let new_start = shifts.offset_for(sl.instances.start as u32) as usize;
            sl.instances = new_start..new_start + len;
        }
    }
}

impl RuntimeCore {
    /// The paint the instances come from, and the instances a loop-only step changes (ascending).
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn cycle_paint(&self) -> (u64, Vec<u32>) {
        let c = &self.paint.keep.cycles;
        let mut out = Vec::with_capacity(c.slots.len());
        for s in &c.slots {
            s.push_indices(&mut out);
        }
        for s in &c.dot_cycles {
            s.push_indices(&mut out);
        }
        out.sort_unstable();
        out.dedup();
        (c.paint, out)
    }

    /// Whether the last step spliced a passive `El::shape_with_rev` revision in place. Such an
    /// instance keeps its index, so the host cannot tell it changed from the slot list alone.
    #[cfg_attr(not(any(test, target_arch = "wasm32")), allow(dead_code))]
    pub(crate) fn cycle_shape_spliced(&self) -> bool {
        self.paint.keep.cycles.shape_spliced
    }

    /// The paint the instances come from.
    pub(crate) fn paint_count(&self) -> u64 {
        self.paint.keep.cycles.paint
    }

    /// Stamp uniquely identifying the current contents of `self.instances` across full `build()`
    /// passes, `El::shape_with_rev` in-place splices, retained-present recomposites, and `loop_step`.
    #[inline]
    pub(crate) fn instances_digest_key(&self) -> (u64, u64, u64, usize) {
        (self.tree.build_gen, self.paint_count(), self.paint.fast.loop_steps, self.instances.len())
    }

    #[cfg(test)]
    pub(crate) fn bump_loop_steps_for_test(&mut self) {
        self.paint.fast.loop_steps = self.paint.fast.loop_steps.wrapping_add(1);
    }

    /// Whether a paced loop or animated icon wake armed at `due` is due at wall clock `wall`,
    /// allowing bounded sub-frame jitter so display-link / `ambient_fps` ticks matching the
    /// loop's cadence take the loop-only fast path instead of falling back to a full paint.
    #[inline]
    fn loop_wake_due(&self, due: f64, wall: f64) -> bool {
        if wall >= due {
            return true;
        }
        let interval = (due - self.clock).max(0.0);
        let slack = (interval * 0.25).min(MAX_LOOP_DUE_SLACK);
        due - wall <= slack
    }

    /// A loop's wake on a window that otherwise rests: samples the cycles into their slots of
    /// the last paint, and nothing else runs. False, for an ordinary frame, when anything else
    /// is due: another deadline, the app's timer, input, a commit, a changed scene.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn paint_cycle_tick(&mut self) -> bool {
        let Some((due, _)) = self.motion.loop_wake() else { return false };
        let wall = self.now_clock();
        let keep = &self.paint.keep.cycles;
        if !self.loop_wake_due(due, wall) || keep.mixed || keep.retained_conflict || self.paint.has_busy_retained_layers()
            || !keep.icons.is_empty() || keep.generation != self.commit.commits
            // No slot, no tick: under reduced motion only an essential cycle or dot cycle has one.
            || (keep.slots.is_empty() && keep.dot_cycles.is_empty())
            || keep.slots.len() != keep.drawn_loops.len() || keep.dot_cycles.len() != keep.dot_cycle_count
            || self.time_scale <= 0.0
            || !self.live_visible() || !self.rests_except_loop() || self.tracing()
            || self.scene.store().running()
            || !self.motion.rewind_can_record_unchanged(self.viewport)
            || self.motion.rewind().is_some_and(|r| !r.is_paused() && keep.has_inexact_rewind_cycle)
            || self.poll_wake_deadline().is_some_and(|d| d <= wall)
        { return false; }
        if self.ambient.is_none() || !self.slots_hold() { return false; }
        if self.commit.virtual_fill.resuming(wall) || self.commit.virtual_items.fill_resuming(wall) { return false; }
        // A passive `El::shape_with_rev` bump splices in place as `loop_step` does, but `Rewind`
        // records a tick unchanged, so only an ordinary frame may move the tape.
        let shape_plan = if self.has_dirty_shape_for_mode() {
            if self.motion.rewind().is_some() { return false; }
            match self.plan_loop_shape_splices() {
                Ok(plan) => Some(plan),
                Err(_) => return false,
            }
        } else {
            None
        };
        // No poll: as on a window resting without a loop, the app's poll runs when its timers,
        // wakes or input ask, each of which takes an ordinary frame.
        self.clock = wall;
        let _ = self.text.mask_cache_frame(false);
        self.paint.fast.invalidate_upload_prefix();
        let mut patched = Vec::new();
        self.sample_cycle_slots(&mut patched);
        let spliced_shape = shape_plan.is_some();
        self.paint.keep.cycles.shape_spliced = spliced_shape;
        if let Some(plan) = shape_plan {
            self.apply_loop_shape_splices(plan);
        }
        for range in &self.paint.keep.cycles.spliced_shape_ranges {
            patched.extend(range.start..range.end);
        }
        if spliced_shape {
            // Advance `cycles.paint` so web `arm_cycle`'s `(paint, size)` cull cache never reuses
            // pre-splice runs on the next pure dot tick, and a skipped presentation fails closed
            // to `Damage::plan` via `held_instances`.
            self.paint.keep.cycles.bump_paint();
        }
        self.record_cycle_rewind();
        if !patched.is_empty() {
            self.paint.fast.loop_steps = self.paint.fast.loop_steps.wrapping_add(1);
        }
        if let Some(bridge) = self.paint.present.as_deref_mut()
            && bridge.has_active_layers()
            && !bridge.sync_base_instances_from_composited(&self.instances, &patched)
        {
            self.paint.keep.off_once = true;
        }
        if let (Some((due, phase)), Some(dt)) = (self.motion.loop_wake(), self.ambient.map(f64::from)) {
            self.motion.set_loop_wake((self.clock + dt, phase + (self.clock + dt - due) * f64::from(self.time_scale)));
        }
        true
    }

    /// A frame that only a window's loops asked for, `dt` seconds after the last: samples every
    /// loop and animated SVG icon into the instances it drew, and nothing else runs (no poll,
    /// view, layout or paint). Returns the instances it wrote (ascending), or why it takes an
    /// ordinary frame: anything else is due (input, a wake, a timer, a commit, other motion), a
    /// loop on screen is one a step can't draw, or a step would show or hide anything.
    pub(crate) fn loop_step(&mut self, dt: f64) -> Result<Vec<u32>, &'static str> {
        self.loop_step_with_check(dt, checking())
    }

    /// A loop-only step that only says what it would draw, for the ordinary frame that runs
    /// instead to be compared with (`loop_checked`), whether or not `RUNE_LOOP_CHECK` is set.
    pub(crate) fn loop_step_checked(&mut self, dt: f64) -> Result<Vec<u32>, &'static str> {
        self.loop_step_with_check(dt, true)
    }

    #[cfg(test)]
    pub(crate) fn set_loop_check_clock(&mut self, clock: f64) {
        self.paint.keep.cycles.check_clock = Some(clock);
    }

    #[inline]
    pub(crate) fn set_paint_keep_copies(&mut self, copies: bool) {
        self.paint.set_paint_keep_copies(copies);
    }

    #[cfg(test)]
    pub(in crate::runtime) fn set_paint_keep_force_copy(&mut self, on: bool) {
        self.paint.keep.force_copy = on;
    }

    pub(super) fn loop_step_with_check(&mut self, dt: f64, check: bool) -> Result<Vec<u32>, &'static str> {
        if self.paint.has_busy_retained_layers() || self.paint.keep.cycles.retained_conflict {
            return Err("retained present");
        }
        // Checked on the virtual clock (headless), the step is due where the frame will be.
        let virtual_check = check && self.wall_start.is_none();
        let wall = if virtual_check { self.clock + dt } else { self.now_clock() };
        let keep = &self.paint.keep.cycles;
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
        let has_caret_pulse_slot = keep.caret_pulse.is_some();
        let has_tracks = (self.motion.anim_sources & AnimSource::TRACKS) != 0 || self.scene.store().running();
        let external_live_wake = self.frame.live.waker().visible_pending();
        let live_src = (self.motion.anim_sources & AnimSource::LIVE) != 0;
        let has_live = !external_live_wake && self.frame.live.dirty() && live_src;
        let has_scroll = (self.motion.anim_sources & AnimSource::SCROLL) != 0;
        let has_caret_pulse = (self.motion.anim_sources & AnimSource::CARET_PULSE) != 0;
        let has_dirty_shapes = self.has_dirty_shape_for_mode();
        if has_scroll && self.paint.has_active_retained_layers() {
            return Err("retained present");
        }
        let max_dt = if !self.animating && let Some(step) = self.ambient {
            f64::from(step) + crate::frame::clock::MAX_GAP
        } else {
            crate::frame::clock::MAX_GAP
        };
        let waiting = match self.waiting_work() {
            Some("a live value") if has_live && has_live_slots => self.waiting_work_after_live(),
            other => other,
        };
        debug_assert!(keep.generation != self.commit.commits || (loops <= drawn_loops && keep.dot_cycles.len() <= keep.dot_cycle_count));
        let why = if keep.generation != self.commit.commits { "other motion or a commit" }
            else if !has_loops && !has_dot_cycles && !has_icons && !has_tracks && !live_src && !has_scroll && !has_caret_pulse { "no loop" }
            else if drawn_loops > 0 && loops != drawn_loops { self.loop_refusal() }
            else if has_dot_cycles && keep.dot_cycles.len() != keep.dot_cycle_count { "a dot cycle it can't step" }
            else if keep.mixed { "other motion or a commit" }
            // Reduced motion steps only for an essential loop or dot cycle, and not beside a
            // recorded animated icon: a window without one keeps ordinary frames.
            else if (self.wall_start.is_none() && !virtual_check) || (self.reduced_motion && (has_icons || !has_running_loops)) || self.time_scale <= 0.0 || !self.live_visible() || self.tracing() { "not live" }
            else if !dt.is_finite() || dt < 0.0 || ((self.animating || !has_icons) && dt > max_dt) { "late" }
            else if self.poll_wake_deadline().is_some_and(|d| d <= wall) { "timer due" }
            else if self.commit.virtual_fill.resuming(wall) || self.commit.virtual_items.fill_resuming(wall) { "a list filling" }
            else { waiting.unwrap_or_default() };
        if !why.is_empty() { return Err(why); }
        // Running, only loops / icons / recorded opacity tracks / linear live opacity tweens /
        // rigid scrolls / pulsing carets move; resting, a stepped cycle's or animated icon's wake is due.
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
        if !self.slots_hold() || (due && !has_icons && !has_tracks && !has_live && !has_scroll && !has_caret_pulse && self.ambient.is_none()) { return Err("a slot moved"); }
        if has_icons && !self.icon_slots_ready() { return Err("an animated icon needs an atlas slot"); }
        let rewind_active = if let Some(rewind) = self.motion.rewind() {
            if !rewind.can_record_unchanged(self.motion.rewind_writer_id(), self.viewport) {
                return Err("rewind: needs sync");
            }
            if self.paint.keep.cycles.slides.iter().any(|sl| !sl.can_update_drawn()) {
                return Err("rewind: slide");
            }
            let active = !rewind.is_paused();
            if active && self.paint.keep.cycles.has_inexact_rewind_cycle {
                return Err("rewind: keyed cycle");
            }
            active
        } else {
            false
        };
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
        let shape_plan = if has_dirty_shapes { Some(self.plan_loop_shape_splices()?) } else { None };
        if check {
            // What the step would draw, for the ordinary frame that runs instead (`loop_checked`).
            let mut predicted = self.instances.clone();
            for s in &self.paint.keep.cycles.slots {
                s.apply(s.curve.sample(wall), &mut predicted);
            }
            for s in &self.paint.keep.cycles.dot_cycles {
                s.apply(wall, self.reduced_motion, &mut predicted);
            }
            for (r, &turn) in self.paint.keep.cycles.rotations.iter().zip(&turns) {
                predicted[r.at].params[0] = turn;
            }
            self.paint.predict_slides(&mut predicted);
            if has_icons {
                self.predict_icon_slots(t, &mut predicted);
            }
            self.predict_opacity_plan(&opacity_plan, &mut predicted);
            self.predict_scroll_steps(&scroll_steps, &mut predicted);
            if let Some(cp) = caret_plan
                && let Some(slot) = &self.paint.keep.cycles.caret_pulse
            {
                slot.apply_fill(cp.fill, &mut predicted);
            }
            if let Some(sp) = shape_plan {
                self.predict_loop_shape_splices(sp, &mut predicted);
            }
            self.paint.keep.cycles.check = Some(predicted);
            self.paint.keep.cycles.check_clock = Some(wall);
            self.paint.keep.cycles.check_t = Some(t);
            return Err("checked against an ordinary frame");
        }
        self.clock = wall;
        self.t = t;
        self.scene.set_time(t);
        let _ = self.text.mask_cache_frame(false);
        self.paint.fast.invalidate_upload_prefix();
        let mut patched = Vec::new();
        self.sample_cycle_slots(&mut patched);
        self.apply_rotations(&turns, &mut patched);
        self.paint.apply_slides(&self.tree.nodes, &self.scene, &mut self.instances, &mut patched);
        let icon_wake = if has_icons { self.sample_icon_slots(&mut patched) } else { None };
        self.apply_opacity_plan(&opacity_plan, wall, &mut patched);
        if !scroll_steps.is_empty() {
            self.apply_scroll_steps(&scroll_steps, &mut patched);
        }
        if let Some(cp) = caret_plan {
            self.apply_caret_pulse(cp, wall, &mut patched);
        }
        if let Some(sp) = shape_plan {
            self.apply_loop_shape_splices(sp);
        }
        for range in &self.paint.keep.cycles.spliced_shape_ranges {
            patched.extend(range.start..range.end);
        }
        self.rearm_loop_wake(icon_wake);
        if rewind_active {
            self.record_loop_rewind(&opacity_plan);
        }
        patched.sort_unstable();
        patched.dedup();
        if !patched.is_empty() {
            self.paint.fast.loop_steps = self.paint.fast.loop_steps.wrapping_add(1);
        }
        if let Some(bridge) = self.paint.present.as_deref_mut()
            && bridge.has_active_layers()
            && !bridge.sync_base_instances_from_composited(&self.instances, &patched)
        {
            self.paint.keep.off_once = true;
        }
        Ok(patched)
    }

    /// `RUNE_LOOP_CHECK=1` is set (`checking`).
    pub(crate) fn loop_check_on(&self) -> bool { checking() }

    /// Why a loop on screen has no slot or window (`loop_step`'s answer): the first such loop's
    /// reason, from what paint read.
    fn loop_refusal(&self) -> &'static str {
        let c = &self.paint.keep.cycles;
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
                    return if inh.in_cache() || inh.skip_paint() || inh.turn != 0 || self.paint.inh_cold_of(&inh).blur != 0.0
                            || parent.in_cache() || parent.skip_paint() || parent.turn != 0 { "a cycle in a layer" }
                        else if !self.paint.seen.get(i).copied().unwrap_or(false) { "a cycle out of sight" }
                        else if !n.a11y.hidden { "a cycle screen readers see" }
                        else if n.vis.layer_opacity != 1.0 || n.vis.paint_alpha != 1.0 { "a cycle that fades itself" }
                        else if n.handlers.get().is_some() || n.focus.get().is_some() || n.vis_flags.hit() { "a cycle that takes input" }
                        else { "a cycle paint didn't record" };
                }
                Some(rune_motion::LoopKind::Rotation | rune_motion::LoopKind::RotationPaced { .. }) => {
                    let inh = self.paint.inh_scratch.get(i).copied().unwrap_or_default();
                    let parent = n.parent().map_or_else(|| self.root_inh(), |p| self.paint.inh_scratch[p]);
                    return if inh.in_cache() || inh.skip_paint() || inh.turn != 0 || parent.in_cache() || parent.skip_paint() || parent.turn != 0 { "a rotation in a layer" }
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
    pub(crate) fn loop_checked(&mut self) -> Option<(usize, f32)> {
        self.paint.keep.cycles.check_clock = None;
        self.paint.keep.cycles.check_t = None;
        let predicted = self.paint.keep.cycles.check.take()?;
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
        let c = &self.paint.keep.cycles;
        c.slots.iter().all(|s| s.holds(&self.instances))
            && c.dot_cycles.iter().all(|s| s.holds(&self.instances))
            && c.rotations.iter().all(|s| self.instances.get(s.at).is_some_and(|q| q.rect == s.rect && q.params[1] == KIND_GLYPH && q.uv == s.uv))
            && c.icons.iter().all(|s| self.instances.get(s.at).is_some_and(|q| q.rect == s.rect && q.params[1] == KIND_GLYPH))
            && c.track_slots.iter().all(|s| s.holds(&self.instances))
            && c.scrolls.iter().all(|s| s.holds(&self.instances))
            && c.caret_pulse.as_ref().is_none_or(|cp| cp.holds(&self.instances))
    }

    /// The angle (radians) each recorded rotation slot takes at animation time `t`, or why a step
    /// can't draw it.
    fn rotation_turns(&self, wall: f64, t: f64) -> Result<Vec<f32>, &'static str> {
        let rotations = &self.paint.keep.cycles.rotations;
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

    /// Writes each rotation slot's sampled angle into its `KIND_GLYPH` instance.
    fn apply_rotations(&mut self, turns: &[f32], patched: &mut Vec<u32>) {
        for (s, &turn) in self.paint.keep.cycles.rotations.iter().zip(turns) {
            self.instances[s.at].params[0] = turn;
            patched.push(s.at as u32);
        }
    }

    /// True when every recorded animated icon already has both double-buffered atlas slots on
    /// live (non-evicted) pages so `loop_step` never allocates or evicts a glyph page.
    fn icon_slots_ready(&self) -> bool {
        self.paint.keep.cycles.icons.iter().all(|s| {
            self.text.icon_anim_slots_ready_with_playback_source(&s.ic, s.sized, s.facing, s.stroke_scale, s.rate, s.playback, s.scope_id)
        })
    }

    /// Evaluates animated SVG icon slots at `t` into `predicted` for `RUNE_LOOP_CHECK=1`.
    /// Updates the in-place double-buffered atlas tiles without mutating stored playback clocks so
    /// the ordinary frame running immediately after advances identically and reuses the tile slot.
    fn predict_icon_slots(&mut self, t: f64, predicted: &mut [Instance]) {
        let count = self.paint.keep.cycles.icons.len();
        for idx in 0..count {
            let s = self.paint.keep.cycles.icons[idx].clone();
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
        if self.paint.keep.cycles.icons.is_empty() {
            return None;
        }
        let mut next_wake: Option<f64> = None;
        let mut any_live = false;
        let mut any_moving = false;
        let count = self.paint.keep.cycles.icons.len();
        for idx in 0..count {
            let s = self.paint.keep.cycles.icons[idx].clone();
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

    /// Re-arms `loop_wake` to the earlier of any stepped ambient loop wake and `icon_wake`.
    fn rearm_loop_wake(&mut self, icon_wake: Option<f64>) {
        self.motion.clear_loop_wake();
        if let Some(dt) = self.ambient.map(f64::from) {
            self.motion.arm_loop_wake(self.clock + dt, self.t + dt * f64::from(self.time_scale));
        }
        if let Some(at) = icon_wake && self.time_scale > 0.0 {
            let wake = self.clock + (at - self.t).max(0.0) / f64::from(self.time_scale);
            self.motion.arm_loop_wake(wake, at);
        }
    }

    /// Samples each cycle at the clock into its slot.
    fn sample_cycle_slots(&mut self, patched: &mut Vec<u32>) {
        for s in &self.paint.keep.cycles.slots {
            let v = s.curve.sample(self.clock);
            s.apply(v, &mut self.instances);
            let inh = &mut self.paint.inh_scratch[s.node];
            inh.opacity = v * s.opacity_scale;
            if let Some(ps) = s.paint_scale {
                inh.paint_opacity = v * ps;
            }
            inh.hit_opacity = v * s.hit_scale;
            for &(child, op_scale, hit_scale) in &s.descendants {
                let c_inh = &mut self.paint.inh_scratch[child];
                c_inh.opacity = v * op_scale;
                c_inh.hit_opacity = v * hit_scale;
            }
            // Every slot, moved or not: what the screen shows is the renderer's to know (a frame
            // that missed its drawable drew nothing), and `arm_loop` redraws only those that
            // differ from what it holds.
            s.push_indices(patched);
        }
        for s in &self.paint.keep.cycles.dot_cycles {
            s.apply(self.clock, self.reduced_motion, &mut self.instances);
            s.push_indices(patched);
        }
    }

    fn plan_caret_pulse(&self, wall: f64, has_caret_pulse: bool) -> Result<Option<CaretPulsePlan>, &'static str> {
        let Some(cp) = &self.paint.keep.cycles.caret_pulse else {
            return if has_caret_pulse { Err("motion: a pulsing caret") } else { Ok(None) };
        };
        if !has_caret_pulse || !self.caret_blink_eligible() || self.host.system_caret_blink.is_none() {
            return Err("motion: a pulsing caret (ineligible)");
        }
        if self.paint.keep.cycles.scrolls.iter().any(|sl| cp.rects.iter().any(|&(at, _)| sl.inst.contains(&at))) {
            return Err("motion: a pulsing caret (scroll overlap)");
        }
        let Some(n) = self.tree.nodes.get(cp.node).filter(|n| n.id == cp.node_id) else {
            return Err("motion: a pulsing caret (changed)");
        };
        match &n.input {
            Some(inp) => {
                if !inp.edit.focused || !inp.caret_blink || inp.edit.is_composing() || inp.edit.anchor != inp.edit.focus
                    || crate::runtime::selection::blink::CaretFingerprint::for_input(n.id, &inp.edit) != cp.target
                {
                    return Err("motion: a pulsing caret (changed)");
                }
            }
            None => {
                let Some((byte, aff)) = self.caret_browse_collapsed_on(cp.node) else {
                    return Err("motion: a pulsing caret (changed)");
                };
                if n.text().is_none_or(|sp| sp.flags.has(crate::el::TextFlags::NO_CARET_BLINK))
                    || crate::runtime::selection::blink::CaretFingerprint::for_browse(n.id, byte, aff) != cp.target
                {
                    return Err("motion: a pulsing caret (changed)");
                }
            }
        }
        let Some(alpha) = self.edit.caret_blink.peek_pulse_alpha(cp.target, cp.started, cp.period, wall) else {
            return Err("motion: a pulsing caret (idle)");
        };
        Ok(Some(CaretPulsePlan { fill: cp.fill_for(alpha) }))
    }

    fn apply_caret_pulse(&mut self, plan: CaretPulsePlan, wall: f64, patched: &mut Vec<u32>) {
        let (target, period, node, need_inval) = {
            let Some(cp) = self.paint.keep.cycles.caret_pulse.as_mut() else { return };
            cp.apply_fill(plan.fill, &mut self.instances);
            cp.push_indices(patched);
            let inval = !cp.invalidated_keep;
            cp.invalidated_keep = true;
            (cp.target, cp.period, cp.node, inval)
        };
        let effects = self.edit.caret_blink.step(crate::runtime::selection::blink::BlinkEvent::Observe {
            target,
            mode: crate::runtime::selection::blink::BlinkMode::Pulse { period },
            now: wall,
        });
        debug_assert!(effects.is_empty(), "BlinkMode::Pulse must not emit WakeAt effects");
        if need_inval {
            fast::invalidate_keep_chain(&self.tree.nodes, &mut self.paint.keep.recs, node, node + 1);
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    fn record_cycle_rewind(&mut self) {
        if self.motion.rewind().is_none_or(crate::rewind::Rewind::is_paused) {
            return;
        }
        if !self.paint.keep.cycles.has_keyed_cycle {
            self.motion.record_rewind_unchanged(self.clock, self.viewport, &self.tree.nodes, &self.paint);
            return;
        }
        let mut changed = std::mem::take(&mut self.paint.keep.cycles.rewind_changed);
        let mut deltas = std::mem::take(&mut self.paint.keep.cycles.rewind_deltas);
        changed.clear();
        for s in &self.paint.keep.cycles.slots {
            s.push_rewind_nodes(&self.tree.nodes, &mut changed);
        }
        changed.sort_unstable();
        changed.dedup();
        self.motion.record_rewind_slot_deltas(self.clock, self.viewport, &self.tree.nodes, &self.paint, &changed, &mut deltas);
        self.paint.keep.cycles.rewind_changed = changed;
        self.paint.keep.cycles.rewind_deltas = deltas;
    }

    fn record_loop_rewind(&mut self, opacity_plan: &fast::OpacityPlan) {
        let c = &self.paint.keep.cycles;
        let any_slide = c.slides.iter().any(|sl| sl.has_rewind_target);
        let any_track = opacity_plan.track_updates.iter().chain(&opacity_plan.live_updates)
            .any(|&(idx, _)| c.track_slots[idx].has_rewind_target);
        if !c.has_keyed_cycle && !any_slide && !any_track {
            self.motion.record_rewind_unchanged(self.clock, self.viewport, &self.tree.nodes, &self.paint);
            return;
        }
        let mut changed = std::mem::take(&mut self.paint.keep.cycles.rewind_changed);
        let mut deltas = std::mem::take(&mut self.paint.keep.cycles.rewind_deltas);
        changed.clear();
        let c = &self.paint.keep.cycles;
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
        changed.sort_unstable();
        changed.dedup();
        self.motion.record_rewind_slot_deltas(self.clock, self.viewport, &self.tree.nodes, &self.paint, &changed, &mut deltas);
        self.paint.keep.cycles.rewind_changed = changed;
        self.paint.keep.cycles.rewind_deltas = deltas;
    }
}

#[derive(Clone, Copy)]
struct CaretPulsePlan {
    fill: [f32; 4],
}

