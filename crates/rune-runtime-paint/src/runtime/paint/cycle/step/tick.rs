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
                instances.get(at).is_some_and(|q| q.rect == rect && q.params[1] == KIND_RECT)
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
            || self.edit.caret_blink.due().is_some_and(|(_, d)| wall + 1e-9 >= d || self.loop_wake_due(d, wall))
        { return false; }
        if self.ambient.is_none() || !self.slots_hold() { return false; }
        if self.commit.virtual_fill.resuming(wall) || self.commit.virtual_items.fill_resuming(wall) { return false; }
        // A passive `El::shape_with_rev` bump splices in place as `loop_step` does, but `Rewind`
        // records a tick unchanged, so only an ordinary frame may move the tape.
        let shape_plan = if self.has_dirty_shape_for_mode() {
            if self.motion.has_rewind() { return false; }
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
        if !patched.is_empty() {
            let fast = self.paint.fast.or_insert();
            fast.loop_steps = fast.loop_steps.wrapping_add(1);
        }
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
        let Some(n) = self.tree.nodes.get(cp.node).filter(|n| n.id == cp.node_id) else {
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
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintCycleStepTickCoreExt {
    fn loop_wake_due(&self, due: f64, wall: f64) -> bool;
    fn paint_cycle_tick(&mut self) -> bool;
    fn plan_caret_pulse(&self, wall: f64, has_caret_pulse: bool) -> Result<Option<CaretPulsePlan>, &'static str>;
    fn apply_caret_pulse(&mut self, plan: CaretPulsePlan, wall: f64, patched: &mut Vec<u32>);
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    fn record_cycle_rewind(&mut self);
}