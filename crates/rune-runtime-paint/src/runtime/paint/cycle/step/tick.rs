//! Ambient cycle tick (`paint_cycle_tick`), loop wake due-slack check, smooth caret pulse
//! planning/application (`plan_caret_pulse`, `apply_caret_pulse`), and rewind recording split
//! from `step.rs`.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::super::*;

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

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct CaretPulsePlan {
    #[doc(hidden)] pub fill: [f32; 4],
}

impl CaretPulseSlot {
    #[inline]
    #[doc(hidden)] pub fn is_pulse(&self) -> bool {
        matches!(self.mode, CaretSlotMode::Pulse { .. })
    }

    #[inline]
    #[doc(hidden)] pub fn is_hard(&self) -> bool {
        matches!(self.mode, CaretSlotMode::Hard { .. })
    }

    #[inline]
    #[doc(hidden)] pub fn holds(&self, instances: &[Instance]) -> bool {
        !self.rects.is_empty()
            && self.rects.iter().all(|&(at, rect)| {
                instances.get(at).is_some_and(|q| q.rect == rect && q.kind() == Some(crate::render::Kind::Rect))
            })
    }

    #[inline]
    #[doc(hidden)] pub fn fill_for(&self, alpha: f32) -> [f32; 4] {
        if alpha <= 0.0 {
            return [0.0; 4];
        }
        let cc = blend::premul(self.ink, self.opacity * alpha, self.srgb);
        if self.fold_scale == 1.0 { cc } else { cc.map(|c| c * self.fold_scale) }
    }

    #[inline]
    #[doc(hidden)] pub fn apply_fill(&self, fill: [f32; 4], instances: &mut [Instance]) {
        for &(at, _) in &self.rects {
            instances[at].fill = fill;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn apply_fill_changed(&self, fill: [f32; 4], instances: &mut [Instance]) -> bool {
        let bits = fill.map(f32::to_bits);
        let mut changed = false;
        for &(at, _) in &self.rects {
            let dst = &mut instances[at].fill;
            if dst.map(f32::to_bits) != bits {
                *dst = fill;
                changed = true;
            }
        }
        changed
    }

    #[inline]
    #[doc(hidden)] pub fn push_indices(&self, out: &mut Vec<u32>) {
        out.extend(self.rects.iter().map(|&(at, _)| at as u32));
    }
}

impl PaintCycleStepTickCoreExt for RuntimeCore {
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
    fn paint_cycle_tick(&mut self) -> bool {
        let Some((due, _)) = self.motion.loop_wake() else { return false };
        let wall = self.now_clock();
        let keep = &self.paint.keep.or_init().cycles;
        if !self.loop_wake_due(due, wall) || keep.mixed || keep.retained_conflict || self.paint.has_busy_retained_layers()
            || !keep.icons.is_empty() || keep.generation != self.commit.commits
            // No slot, no tick: under reduced motion only an essential cycle or dot cycle has one.
            || (keep.slots.is_empty() && keep.dot_cycles.is_empty())
            || keep.slots.len() != keep.drawn_loops.len() || keep.dot_cycles.len() != keep.dot_cycle_count
            || self.time_scale <= 0.0
            || !self.live_visible() || self.animating || self.waiting_work_for_loop_step(false).is_some() || self.tracing()
            || self.scene.store().running()
            || !self.motion.rewind_can_record_unchanged(self.viewport)
            || (self.motion.rewind_recording() && keep.has_inexact_rewind_cycle)
            || self.poll_wake_deadline().is_some_and(|d| d <= wall)
            || self.motion.scroll_hold_wake().is_some_and(|(d, _)| wall >= d || self.loop_wake_due(d, wall))
            || (!self.paint.caret_offloaded() && self.edit.caret_blink.due().is_some_and(|(_, d)| wall + 1e-9 >= d || self.loop_wake_due(d, wall)))
        { return false; }
        if self.ambient.is_none() || !self.slots_hold() { return false; }
        if self.commit.virtual_fill.resuming(wall) || self.commit.virtual_items.fill_resuming(wall) { return false; }
        // A passive `El::shape_with_rev` bump splices in place as `loop_step` does; `Rewind`
        // records only `(x, y, w, h, opacity)` per keyed node, which a fixed-arity leaf splice
        // leaves unchanged (`rewind_can_record_unchanged` above, `record_cycle_rewind` below).
        let shape_plan = if self.has_dirty_shape_for_mode() {
            match crate::runtime::paint::hooks::plan_loop_shape_splices(self) {
                Ok(plan) => Some(plan),
                Err(_) => return false,
            }
        } else {
            None
        };
        // No poll: as on a window resting without a loop, the app's poll runs when its timers,
        // wakes or input ask, each of which takes an ordinary frame.
        let stamp_snap = self.idle_stamp_loop_snapshot();
        let spatial_patch = super::begin_loop_spatial_patch(self, &[], false, None, &[], shape_plan.as_ref());
        let (pre_paint, pre_len) = (self.paint_count(), self.instances.len());
        self.clock = wall;
        let _ = self.text.mask_cache_frame(false);
        let mut patched = std::mem::take(&mut self.paint.keep.or_insert().cycles.quiet_patched);
        patched.clear();
        self.sample_cycle_slots(&mut patched);
        let spliced_shape = shape_plan.is_some();
        self.paint.keep.or_insert().cycles.shape_spliced = spliced_shape;
        if let Some(plan) = shape_plan {
            crate::runtime::paint::hooks::apply_loop_shape_splices(self, plan);
        }
        for range in &self.paint.keep.or_init().cycles.spliced_shape_ranges {
            patched.extend(range.start..range.end);
        }
        if spliced_shape {
            // Advance `cycles.paint` so web `arm_cycle`'s `(paint, size)` cull cache never reuses
            // pre-splice runs on the next pure dot tick, and a skipped presentation fails closed
            // to `Damage::plan` via `held_instances`.
            self.paint.keep.or_insert().cycles.bump_paint();
        }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        self.record_cycle_rewind();
        rune_core::sort::sort_u32(&mut patched);
        patched.dedup();
        if !patched.is_empty() {
            let fast = self.paint.fast.or_insert();
            fast.loop_steps = fast.loop_steps.wrapping_add(1);
        }
        spatial_patch.finish(self, &patched);
        self.sync_loop_step_upload_prefix(&patched, spliced_shape.then_some((pre_paint, pre_len)));
        patched.clear();
        self.paint.keep.or_insert().cycles.quiet_patched = patched;
        self.sync_idle_stamp_after_loop_step(stamp_snap, false, spliced_shape);
        let ambient_dt = self.ambient.map(|a| self.paint.keep.or_init().cycles.ambient_period.unwrap_or_else(|| f64::from(a)));
        if let (Some((due, phase)), Some(dt)) = (self.motion.loop_wake(), ambient_dt) {
            self.motion.set_loop_wake((self.clock + dt, phase + (self.clock + dt - due) * f64::from(self.time_scale)));
        }
        if let Some((_, blink_due)) = self.edit.caret_blink.due() {
            self.wake_for_caret_blink(blink_due);
        }
        true
    }

    fn plan_caret_pulse(
        &self,
        wall: f64,
        has_caret_pulse: bool,
    ) -> Result<Option<CaretPulsePlan>, &'static str> {
        let Some(cp) = &self.paint.keep.or_init().cycles.caret_pulse else {
            return if has_caret_pulse { Err("motion: a pulsing caret") } else { Ok(None) };
        };
        let err_ineligible = if cp.is_pulse() { "motion: a pulsing caret (ineligible)" } else { "caret blink due" };
        let err_overlap = if cp.is_pulse() { "motion: a pulsing caret (scroll overlap)" } else { "caret blink due" };
        let err_changed = if cp.is_pulse() { "motion: a pulsing caret (changed)" } else { "caret blink due" };
        if !self.caret_blink_eligible() {
            return Err(err_ineligible);
        }
        match cp.mode {
            CaretSlotMode::Pulse { .. } => {
                if !has_caret_pulse || self.host.system_caret_blink.is_none() {
                    return Err(err_ineligible);
                }
            }
            CaretSlotMode::Hard { timing, .. } => {
                if has_caret_pulse || self.host.system_caret_blink != Some(timing) {
                    return Err(err_ineligible);
                }
            }
        }
        if self.paint.keep.or_init().cycles.scrolls.iter().any(|sl| cp.rects.iter().any(|&(at, _)| sl.inst.contains(&at))) {
            return Err(err_overlap);
        }
        let Some(n) = self.tree.get_node(cp.node).filter(|n| n.id == cp.node_id) else {
            return Err(err_changed);
        };
        match &n.input {
            Some(inp) => {
                if !inp.edit.focused || !inp.caret_blink || inp.edit.is_composing() || inp.edit.anchor != inp.edit.focus
                    || crate::runtime::selection::blink::CaretFingerprint::for_input(n.id, &inp.edit) != cp.target
                {
                    return Err(err_changed);
                }
            }
            None => {
                let Some((byte, aff)) = self.caret_browse_collapsed_on(cp.node) else {
                    return Err(err_changed);
                };
                if n.text().is_none_or(|sp| sp.flags.has(crate::el::TextFlags::NO_CARET_BLINK))
                    || crate::runtime::selection::blink::CaretFingerprint::for_browse(n.id, byte, aff) != cp.target
                {
                    return Err(err_changed);
                }
            }
        }
        let alpha = match cp.mode {
            CaretSlotMode::Pulse { started, period } => {
                let Some(a) = self.edit.caret_blink.peek_pulse_alpha(cp.target, started, period, wall) else {
                    return Err("motion: a pulsing caret (idle)");
                };
                a
            }
            CaretSlotMode::Hard { started, timing } => {
                let Some((a, _)) = self.edit.caret_blink.peek_hard_step(cp.target, started, timing, wall) else {
                    return Err("caret blink due");
                };
                a
            }
        };
        Ok(Some(CaretPulsePlan { fill: cp.fill_for(alpha) }))
    }

    fn apply_caret_pulse(
        &mut self,
        plan: CaretPulsePlan,
        wall: f64,
        patched: &mut Vec<u32>,
    ) {
        let (target, mode, node, need_inval) = {
            let Some(cp) = self.paint.keep.or_insert().cycles.caret_pulse.as_mut() else { return };
            match cp.mode {
                CaretSlotMode::Pulse { period, .. } => {
                    cp.apply_fill(plan.fill, &mut self.instances);
                    cp.push_indices(patched);
                    let inval = !cp.invalidated_keep;
                    cp.invalidated_keep = true;
                    (
                        cp.target,
                        crate::runtime::selection::blink::BlinkMode::Pulse { period },
                        cp.node,
                        inval,
                    )
                }
                CaretSlotMode::Hard { timing, .. } => {
                    let changed = cp.apply_fill_changed(plan.fill, &mut self.instances);
                    if changed || cp.invalidated_keep {
                        cp.push_indices(patched);
                    }
                    let inval = changed && !cp.invalidated_keep;
                    if changed {
                        cp.invalidated_keep = true;
                    }
                    (
                        cp.target,
                        crate::runtime::selection::blink::BlinkMode::Hard(timing),
                        cp.node,
                        inval,
                    )
                }
            }
        };
        let effects = self.edit.caret_blink.step(crate::runtime::selection::blink::BlinkEvent::Observe {
            target,
            mode,
            now: wall,
        });
        if matches!(mode, crate::runtime::selection::blink::BlinkMode::Pulse { .. }) {
            debug_assert!(effects.is_empty(), "BlinkMode::Pulse must not emit WakeAt effects");
        }
        // `rearm_loop_wake` arms `self.edit.caret_blink.due()` immediately after `apply_caret_pulse`.
        let _ = effects;
        if need_inval {
            fast::invalidate_keep_chain(&self.tree.nodes, &mut self.paint.keep.or_insert().recs, node, node + 1);
        }
    }

    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    fn record_cycle_rewind(&mut self) {
        if self.motion.rewind().is_none_or(crate::rewind::Rewind::is_paused) {
            return;
        }
        if !self.paint.keep.or_init().cycles.has_keyed_cycle {
            self.motion.record_rewind_unchanged(self.clock, self.viewport, &self.tree.nodes, &self.paint);
            return;
        }
        let mut changed = std::mem::take(&mut self.paint.keep.or_insert().cycles.rewind_changed);
        let mut deltas = std::mem::take(&mut self.paint.keep.or_insert().cycles.rewind_deltas);
        changed.clear();
        for s in &self.paint.keep.or_init().cycles.slots {
            s.push_rewind_nodes(&self.tree.nodes, &mut changed);
        }
        rune_core::sort::sort_usize(&mut changed);
        changed.dedup();
        self.motion.record_rewind_slot_deltas(self.clock, self.viewport, &self.tree.nodes, &self.paint, &changed, &mut deltas);
        self.paint.keep.or_insert().cycles.rewind_changed = changed;
        self.paint.keep.or_insert().cycles.rewind_deltas = deltas;
    }

    /// Why a loop on screen has no slot or window (`loop_step`'s answer): the first such loop's
    /// reason, from what paint read.
    fn loop_refusal(&self) -> &'static str {
        let c = &self.paint.keep.or_init().cycles;
        if let Some(why) = c.missed { return why; }
        for &i in &c.drawn_loops {
            if c.slots.iter().any(|s| s.node == i)
                || c.sequences.iter().any(|s| s.node == i)
                || c.rotations.iter().any(|s| s.node == i)
                || c.slides.iter().any(|s| s.owns_node(i))
            {
                continue;
            }
            let n = self.tree.node(i);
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
                        else if crate::runtime::paint::helpers::tree_has_child(&self.tree, i) { "a rotation with children" }
                        else if n.handlers.get().is_some() || n.focus.get().is_some() || n.vis_flags.hit() { "a rotation that takes input" }
                        else if n.vis.icon.is_none() { "a rotation without an icon" }
                        else { "a rotation paint didn't record" };
                }
                Some(rune_motion::LoopKind::Sequence(seq)) => {
                    let node_t = self.scene.store().node_time(n.id);
                    let track = self.motion.loop_track(n.id);
                    return if seq.moves() { "a sequence that moves" }
                        else if track.is_none_or(|tr| !tr.active(node_t) && tr.pending_start(node_t).is_none()) { "a sequence stopped" }
                        else if !n.a11y.hidden { "a sequence screen readers see" }
                        else if track.and_then(|tr| tr.pose(node_t, self.reduced_motion)).is_some_and(|p| p.scale != 1.0) { "a sequence that scales" }
                        else { "a sequence paint didn't record" };
                }
                _ => return "a loop that isn't a cycle, a rotation or a window",
            }
        }
        "a loop it can't draw"
    }

    /// The angle (radians) each recorded rotation slot takes at animation time `t`, or why a step
    /// can't draw it.
    fn rotation_turns(&self, wall: f64, t: f64) -> Result<Vec<f32>, &'static str> {
        let mut turns = Vec::new();
        self.rotation_turns_into(wall, t, &mut turns)?;
        Ok(turns)
    }

    /// Like `rotation_turns`, reusing caller-owned `out` storage.
    fn rotation_turns_into(&self, wall: f64, t: f64, out: &mut Vec<f32>) -> Result<(), &'static str> {
        out.clear();
        let rotations = &self.paint.keep.or_init().cycles.rotations;
        if rotations.is_empty() {
            return Ok(());
        }
        let store = self.scene.store();
        out.reserve(rotations.len());
        for s in rotations {
            let track = self.motion.loop_track(s.node_id).ok_or("a rotation stopped")?;
            let time = store.node_time(s.node_id) + (t - self.t) * f64::from(store.node_time_scale(s.node_id));
            if !track.active(time) {
                return Err("a rotation stopped");
            }
            out.push(s.base_turn + track.sample_at(time, wall, self.reduced_motion));
        }
        Ok(())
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

    /// Re-arms `loop_wake` to the earlier of any quantized GPU `DotCycle` boundary, any stepped
    /// ambient loop wake, and `icon_wake`.
    fn rearm_loop_wake(&mut self, icon_wake: Option<f64>) {
        let prev_scroll_hold = self.motion.scroll_hold_wake();
        self.motion.clear_loop_wake();
        let c = &self.paint.keep.or_init().cycles;
        let has_other_loops = !c.slots.is_empty()
            || c.sequences.iter().any(|s| !s.was_pending)
            || !c.rotations.is_empty()
            || !c.slides.is_empty();
        let store = self.scene.store();
        for s in &c.dot_cycles {
            let node_time_scale = self
                .tree
                .get_node(s.node)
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
        if self.time_scale > 0.0 {
            for s in &c.sequences {
                if !s.pending_wake {
                    continue;
                }
                let node_k = f64::from(store.node_time_scale(s.node_id));
                if node_k <= 0.0 {
                    continue;
                }
                let node_t = store.node_time(s.node_id);
                let Some(start) = self
                    .motion
                    .loop_track(s.node_id)
                    .filter(|tr| !tr.held(self.reduced_motion))
                    .and_then(|tr| tr.pending_start(node_t))
                else {
                    continue;
                };
                let window_start = self.t + (start - node_t) / node_k;
                let wake = self.clock + (window_start - self.t) / f64::from(self.time_scale);
                if wake.is_finite() && window_start.is_finite() {
                    self.motion.arm_loop_wake(wake, window_start);
                }
            }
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

    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    fn record_loop_rewind(
        &mut self,
        opacity_plan: &fast::OpacityPlan,
        offset_plan: &offset::OffsetPlan,
        scroll_steps: &[scroll::ScrollStep],
    ) {
        let c = &self.paint.keep.or_init().cycles;
        let any_slide = c.slides.iter().any(|sl| sl.has_rewind_target);
        let any_track = opacity_plan.track_updates.iter().chain(&opacity_plan.live_updates)
            .any(|&(idx, _)| c.track_slots[idx].has_rewind_target);
        let any_offset = offset_plan.track_updates.iter().chain(&offset_plan.live_updates)
            .any(|step| c.offsets[step.slot_idx].has_rewind_target);
        let any_scroll = scroll_steps.iter()
            .any(|st| st.moved_drawn() && c.scrolls[st.slot_idx()].has_rewind_target);
        if !c.has_keyed_cycle && !any_slide && !any_track && !any_offset && !any_scroll {
            self.motion.record_rewind_unchanged(self.clock, self.viewport, &self.tree.nodes, &self.paint);
            return;
        }
        let mut changed = std::mem::take(&mut self.paint.keep.or_insert().cycles.rewind_changed);
        let mut deltas = std::mem::take(&mut self.paint.keep.or_insert().cycles.rewind_deltas);
        changed.clear();
        let c = &self.paint.keep.or_init().cycles;
        if c.has_keyed_cycle {
            for s in &c.slots { s.push_rewind_nodes(&self.tree.nodes, &mut changed); }
            for s in &c.sequences { s.push_rewind_nodes(&self.tree.nodes, &mut changed); }
        }
        if any_slide {
            for sl in &c.slides { sl.push_rewind_nodes(&self.tree.nodes, &mut changed); }
        }
        if any_track {
            for &(idx, _) in opacity_plan.track_updates.iter().chain(&opacity_plan.live_updates) {
                c.track_slots[idx].push_rewind_nodes(&self.tree.nodes, &mut changed);
            }
        }
        if any_offset {
            for step in offset_plan.track_updates.iter().chain(&offset_plan.live_updates) {
                c.offsets[step.slot_idx].push_rewind_nodes(&self.tree.nodes, &mut changed);
            }
        }
        if any_scroll {
            for st in scroll_steps {
                if st.moved_drawn() {
                    c.scrolls[st.slot_idx()].push_rewind_nodes(&self.tree.nodes, &mut changed);
                }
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
#[doc(hidden)] pub trait PaintCycleStepTickCoreExt {
    fn loop_wake_due(&self, due: f64, wall: f64) -> bool;
    fn paint_cycle_tick(&mut self) -> bool;
    fn plan_caret_pulse(&self, wall: f64, has_caret_pulse: bool) -> Result<Option<CaretPulsePlan>, &'static str>;
    fn apply_caret_pulse(&mut self, plan: CaretPulsePlan, wall: f64, patched: &mut Vec<u32>);
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    fn record_cycle_rewind(&mut self);
    fn loop_refusal(&self) -> &'static str;
    fn rotation_turns(&self, wall: f64, t: f64) -> Result<Vec<f32>, &'static str>;
    fn rotation_turns_into(&self, wall: f64, t: f64, out: &mut Vec<f32>) -> Result<(), &'static str>;
    fn apply_rotations(&mut self, turns: &[f32], patched: &mut Vec<u32>);
    fn apply_rotations_with(&mut self, turns: &[f32], patched: &mut Vec<u32>, include_prior_dirty: bool);
    fn rearm_loop_wake(&mut self, icon_wake: Option<f64>);
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    fn record_loop_rewind(
        &mut self,
        opacity_plan: &fast::OpacityPlan,
        offset_plan: &offset::OffsetPlan,
        scroll_steps: &[scroll::ScrollStep],
    );
}
