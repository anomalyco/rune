//! A loop-only step: what a loop changes on screen, without the scene being built again. The
//! ordinary paint records the instances each eligible loop drew: a spinner's dot (a hidden,
//! decorative leaf with one plain fill and an opacity cycle, nothing else about it moving), a
//! turning icon leaf (`LoopKind::Rotation`, outside any cached, turned or self-isolated layer),
//! and a shimmer's sliding window (`slide.rs`). A step samples the loops into those instances, and
//! nothing else runs. Every paint starts the record again. The host draws only what changed
//! (`Renderer::arm_cycle` on the web, `Renderer::arm_loop` in a window).

use super::*;

#[derive(Default)]
pub(in crate::runtime) struct CyclePaint {
    /// Counts paints: a renderer told the instances are the same paint's as last frame's knows
    /// only the slots can differ.
    paint: u64,
    generation: u64,
    slots: Vec<Slot>,
    rotations: Vec<RotationSlot>,
    pub(super) slides: Vec<super::slide::Slide>,
    pub(super) icons: Vec<IconSlot>,
    mixed: bool,
    /// The node paint last reached, and how many instances it had drawn by then.
    pub(super) opened: (usize, usize),
    /// The sliding window whose subtree paints now.
    pub(super) open: Option<usize>,
    /// Why this paint recorded no window or rotation slot for a loop it drew, if it didn't.
    pub(super) missed: Option<&'static str>,
    /// What the last step would have drawn, while `RUNE_LOOP_CHECK=1` runs ordinary frames instead.
    check: Option<Vec<Instance>>,
    /// The clock and animation time the checked step sampled at: the ordinary frame that runs
    /// instead samples there too (`Runtime::frame`), so the two compare one instant.
    pub(in crate::runtime) check_clock: Option<f64>,
    pub(in crate::runtime) check_t: Option<f64>,
    /// Sliding windows' anchors from the last paint, those this paint posed from, and the one it
    /// posed last (`slide_anchor`).
    pub(super) anchors: Vec<super::slide::Anchor>,
    pub(super) next_anchors: Vec<super::slide::Anchor>,
    pub(super) anchor: Option<(usize, super::slide::Anchor)>,
}

struct Slot {
    node: usize,
    at: usize,
    curve: crate::Cycle,
    ink: [f32; 4],
    /// What else fades the drawn instance: its own and its ancestors' opacity besides the cycle,
    /// including any ancestor layer folded by `render::end_layer`.
    scale: f32,
    /// Its own and every ancestor's opacity besides the cycle (`effective_opacity / loop_value`),
    /// for `inh_scratch[node].opacity` and `hit_opacity`.
    opacity_scale: f32,
    /// Its unfolded `paint_opacity / loop_value`, for `inh_scratch[node].paint_opacity`.
    paint_scale: f32,
    rect: [f32; 4],
}

struct RotationSlot {
    node: usize,
    node_id: NodeId,
    at: usize,
    /// Resting `El::icon_rotation` (radians) added to the rotation loop's sampled angle.
    base_turn: f32,
    rect: [f32; 4],
    uv: [f32; 4],
}

#[derive(Clone, Copy)]
pub(in crate::runtime) struct IconSlot {
    pub(in crate::runtime) at: usize,
    pub(in crate::runtime) node_id: NodeId,
    pub(in crate::runtime) scope_id: u64,
    pub(in crate::runtime) ic: &'static crate::text::Icon,
    pub(in crate::runtime) sized: (u32, f32),
    pub(in crate::runtime) origin: [f32; 2],
    pub(in crate::runtime) draw_side: f32,
    pub(in crate::runtime) turn: f32,
    pub(in crate::runtime) facing: crate::text::Facing,
    pub(in crate::runtime) stroke_scale: f32,
    pub(in crate::runtime) rate: crate::AnimRate,
    pub(in crate::runtime) playback: crate::AnimPlayback,
    pub(in crate::runtime) rect: [f32; 4],
}

impl CyclePaint {
    pub(in crate::runtime) fn begin(&mut self, generation: u64) {
        self.paint += 1;
        self.generation = generation;
        self.slots.clear();
        self.rotations.clear();
        self.slides.clear();
        self.icons.clear();
        self.open = None;
        self.missed = None;
        self.opened = (usize::MAX, 0);
        self.mixed = false;
        self.anchors = std::mem::take(&mut self.next_anchors);
        self.anchor = None;
    }

    pub(in crate::runtime) fn other_deadline(&mut self) { self.mixed = true; }

    pub(in crate::runtime) fn record(&mut self, node: usize, at: usize, curve: crate::Cycle, (ink, scale, opacity_scale): ([f32; 4], f32, f32), rect: [f32; 4]) {
        self.slots.push(Slot { node, at, curve, ink, scale, opacity_scale, paint_scale: scale, rect });
    }

    pub(in crate::runtime) fn record_rotation(&mut self, node: usize, node_id: NodeId, at: usize, base_turn: f32, rect: [f32; 4], uv: [f32; 4]) {
        self.rotations.push(RotationSlot { node, node_id, at, base_turn, rect, uv });
    }

    /// A scope opened at instance `start` with layer opacity `opacity` folded into its one
    /// primitive (`render::end_layer`), removing the marker and shifting the primitive at
    /// `start + 1` down to `start` (and scaling its opacity by `opacity`).
    pub(in crate::runtime) fn layer_folded(&mut self, start: usize, opacity: f32) {
        if let Some(slot) = self.slots.last_mut() && slot.at == start + 1 {
            slot.at = start;
            slot.scale *= opacity;
        }
        if let Some(slot) = self.rotations.last_mut() && slot.at == start + 1 {
            slot.at = start;
        }
        if let Some(slot) = self.icons.last_mut() && slot.at == start + 1 {
            slot.at = start;
        }
        for (k, sl) in self.slides.iter_mut().enumerate() {
            if sl.instances.start > start {
                sl.instances.start -= 1;
            }
            if self.open != Some(k) && sl.instances.end > start {
                sl.instances.end -= 1;
            }
        }
        debug_assert!(self.slots.iter().all(|s| s.at != start + 1));
        debug_assert!(self.rotations.iter().all(|s| s.at != start + 1));
        debug_assert!(self.icons.iter().all(|s| s.at != start + 1));
    }

    pub(in crate::runtime) fn note_missed(&mut self, why: &'static str) {
        self.missed.get_or_insert(why);
    }

    pub(in crate::runtime) fn record_icon(&mut self, slot: IconSlot) {
        self.icons.push(slot);
    }

    /// A glyph at `quad` (x0, y0, x1, y1), drawn or left out: a sliding window over it notes it.
    pub(in crate::runtime) fn glyph(&mut self, quad: [f32; 4], drawn: bool) {
        if let Some(k) = self.open { self.slides[k].glyphs.push((quad, drawn)); }
    }
}

/// `RUNE_LOOP_CHECK=1`: a frame a loop-only step could draw runs as an ordinary one, and the
/// two are compared (`loop_checked`). A headless run (`--frames`, on the virtual clock) asks
/// too, before every frame no script event reached (`tooling::headless`), on any platform.
/// `RUNE_LOOP_CHECK_DETAIL=1`: `loop_checked` prints each differing instance.
fn detail() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUNE_LOOP_CHECK_DETAIL").is_some())
}

pub(crate) fn checking() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUNE_LOOP_CHECK").is_some_and(|v| v == "1"))
}

impl RuntimeCore {
    /// The paint the instances come from, and the instances a loop-only step changes (ascending).
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn cycle_paint(&self) -> (u64, Vec<u32>) {
        let c = &self.paint.keep.cycles;
        (c.paint, c.slots.iter().map(|s| s.at as u32).collect())
    }

    /// The paint the instances come from.
    pub(crate) fn paint_count(&self) -> u64 {
        self.paint.keep.cycles.paint
    }

    /// A loop's wake on a window that otherwise rests: samples the cycles into their slots of
    /// the last paint, and nothing else runs. False, for an ordinary frame, when anything else
    /// is due: another deadline, the app's timer, input, a commit, a changed scene.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn paint_cycle_tick(&mut self) -> bool {
        let Some((due, _)) = self.motion.loop_wake() else { return false };
        let wall = self.now_clock();
        let keep = &self.paint.keep.cycles;
        if wall < due || keep.mixed || !keep.icons.is_empty() || keep.generation != self.commit.commits || keep.slots.is_empty()
            || keep.slots.len() != self.motion.loops_len() || self.reduced_motion || self.time_scale <= 0.0
            || !self.live_visible() || !self.rests_except_loop() || self.tracing()
            || self.scene.store().running()
            || self.poll_wake_deadline().is_some_and(|d| d <= wall)
        { return false; }
        if self.ambient.is_none() || !self.slots_hold() { return false; }
        if self.commit.virtual_fill.resuming(wall) || self.commit.virtual_items.fill_resuming(wall) { return false; }
        // No poll: as on a window resting without a loop, the app's poll runs when its timers,
        // wakes or input ask, each of which takes an ordinary frame.
        self.clock = wall;
        let _ = self.text.mask_cache_frame(false);
        self.sample_cycle_slots(&mut Vec::new());
        if let (Some((due, phase)), Some(dt)) = (self.motion.loop_wake(), self.ambient.map(f64::from)) && self.clock >= due {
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

    #[cfg(test)]
    pub(in crate::runtime) fn loop_step_checked(&mut self, dt: f64) -> Result<Vec<u32>, &'static str> {
        self.loop_step_with_check(dt, true)
    }

    fn loop_step_with_check(&mut self, dt: f64, check: bool) -> Result<Vec<u32>, &'static str> {
        // Checked on the virtual clock (headless), the step is due where the frame will be.
        let virtual_check = check && self.wall_start.is_none();
        let wall = if virtual_check { self.clock + dt } else { self.now_clock() };
        let keep = &self.paint.keep.cycles;
        let loops = keep.slots.len() + keep.rotations.len() + 2 * keep.slides.len();
        let has_icons = !keep.icons.is_empty();
        let has_loops = !self.motion.loops_is_empty();
        let max_dt = if !self.animating && keep.slides.is_empty() && let Some(step) = self.ambient {
            f64::from(step) + crate::frame::clock::MAX_GAP
        } else {
            crate::frame::clock::MAX_GAP
        };
        let why = if !has_loops && !has_icons { "no loop" }
            else if loops != self.motion.loops_len() { self.loop_refusal() }
            else if keep.mixed || keep.generation != self.commit.commits { "other motion or a commit" }
            else if (self.wall_start.is_none() && !virtual_check) || self.reduced_motion || self.time_scale <= 0.0 || !self.live_visible() || self.tracing() { "not live" }
            else if !dt.is_finite() || dt < 0.0 || ((self.animating || !has_icons) && dt > max_dt) { "late" }
            else if self.poll_wake_deadline().is_some_and(|d| d <= wall) { "timer due" }
            else if self.commit.virtual_fill.resuming(wall) || self.commit.virtual_items.fill_resuming(wall) { "a list filling" }
            else { self.waiting_work().unwrap_or_default() };
        if !why.is_empty() { return Err(why); }
        // Running, only loops move; resting, a stepped cycle's or animated icon's wake is due.
        let due = self.motion.loop_wake().is_some_and(|(due, _)| wall >= due);
        let allowed = if has_icons { AnimSource::LOOP | AnimSource::ICON_ANIM } else { AnimSource::LOOP };
        if self.animating && (self.motion.anim_sources & !allowed) != 0 {
            let other = [(AnimSource::TRACKS, "motion: a track"), (AnimSource::GROWTH, "motion: growth"), (AnimSource::SCROLL, "motion: a scroll"),
                (AnimSource::REVEAL, "motion: a reveal"), (AnimSource::LIVE, "motion: a live value"), (AnimSource::TEXT_FILL, "motion: text filling"),
                (AnimSource::VIRTUAL_FILL, "motion: a list filling"), (AnimSource::SCALE_SETTLE, "motion: a scale settling"),
                (AnimSource::VIDEO, "motion: a video"), (AnimSource::TEXT_FLIGHT, "motion: a text flight"),
                (AnimSource::ICON_ANIM, "motion: an animated icon"), (AnimSource::SHADER_CLOCK, "motion: a shader clock")];
            return Err(other.iter().find(|(bit, _)| self.motion.anim_sources & bit != 0).map_or("motion: unknown", |o| o.1));
        }
        if self.scene.store().running() { return Err("motion: a track"); }
        if !self.animating && !due { return Err("no loop due"); }
        if !self.slots_hold() || (due && !has_icons && self.ambient.is_none()) { return Err("a slot moved"); }
        if has_icons && !self.icon_slots_ready() { return Err("an animated icon needs an atlas slot"); }
        let mut t = self.t + dt * f64::from(self.time_scale);
        if !self.animating && let Some((deadline, animation_time)) = self.motion.loop_wake() {
            let elapsed = animation_time - (deadline - wall).max(0.0) * f64::from(self.time_scale);
            t = t.max(elapsed);
        }
        let poses = self.paint.slide_poses(&self.tree.nodes, &self.motion, &self.scene, &self.instances, self.t, self.reduced_motion, t)?;
        let turns = self.rotation_turns(wall, t)?;
        if check {
            // What the step would draw, for the ordinary frame that runs instead (`loop_checked`).
            let mut predicted = self.instances.clone();
            for s in &self.paint.keep.cycles.slots {
                let a = s.curve.sample(wall) * s.scale;
                predicted[s.at].fill = s.ink.map(|v| v * a);
                predicted[s.at].params[3] = a;
            }
            for (r, &turn) in self.paint.keep.cycles.rotations.iter().zip(&turns) {
                predicted[r.at].params[0] = turn;
            }
            for (sl, &(clip, fade)) in self.paint.keep.cycles.slides.iter().zip(&poses) {
                for q in &mut predicted[sl.instances.clone()] { q.clip = clip; q.fade = fade; }
            }
            if has_icons {
                self.predict_icon_slots(t, &mut predicted);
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
        let mut patched = Vec::new();
        self.sample_cycle_slots(&mut patched);
        self.apply_rotations(&turns, &mut patched);
        self.paint.apply_slides(&poses, &mut self.instances, &mut patched);
        let icon_wake = if has_icons { self.sample_icon_slots(&mut patched) } else { None };
        self.rearm_loop_wake(icon_wake);
        patched.sort_unstable();
        patched.dedup();
        Ok(patched)
    }

    /// `RUNE_LOOP_CHECK=1` is set (`checking`).
    pub(crate) fn loop_check_on(&self) -> bool { checking() }

    /// Why a loop on screen has no slot or window (`loop_step`'s answer): the first such loop's
    /// reason, from what paint read.
    fn loop_refusal(&self) -> &'static str {
        let c = &self.paint.keep.cycles;
        if let Some(why) = c.missed { return why; }
        for id in self.motion.loop_ids() {
            let Some(&i) = self.tree.node_index.get(&id) else { continue };
            if c.slots.iter().any(|s| s.node == i)
                || c.rotations.iter().any(|s| s.node == i)
                || c.slides.iter().any(|s| s.window == i || s.counter == i)
            {
                continue;
            }
            let n = &self.tree.nodes[i];
            match n.looping.as_ref().map(|l| l.kind) {
                Some(rune_motion::LoopKind::OpacityCycle(_)) => {
                    let parent = n.parent.map_or_else(|| self.root_inh(), |p| self.paint.inh_scratch[p]);
                    return if !self.paint.seen.get(i).copied().unwrap_or(false) { "a cycle out of sight" }
                        else if !n.a11y.hidden { "a cycle screen readers see" }
                        else if self.tree.nodes.get(i + 1).is_some_and(|m| m.parent == Some(i)) { "a cycle with children" }
                        else if n.vis.layer_opacity != 1.0 || n.vis.paint_alpha != 1.0 { "a cycle that fades itself" }
                        else if parent.in_cache() || parent.skip_paint() || parent.turn != 0 { "a cycle in a layer" }
                        else if n.handlers.get().is_some() || n.focus.get().is_some() || n.vis_flags.hit() { "a cycle that takes input" }
                        else { "a cycle paint didn't record" };
                }
                Some(rune_motion::LoopKind::Rotation | rune_motion::LoopKind::RotationPaced { .. }) => {
                    let inh = self.paint.inh_scratch.get(i).copied().unwrap_or_default();
                    let parent = n.parent.map_or_else(|| self.root_inh(), |p| self.paint.inh_scratch[p]);
                    return if !self.paint.seen.get(i).copied().unwrap_or(false) { "a rotation out of sight" }
                        else if self.tree.nodes.get(i + 1).is_some_and(|m| m.parent == Some(i)) { "a rotation with children" }
                        else if inh.in_cache() || inh.skip_paint() || inh.turn != 0 || parent.in_cache() || parent.skip_paint() || parent.turn != 0 { "a rotation in a layer" }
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
        self.paint.keep.cycles.slots.iter().all(|s| self.instances.get(s.at).is_some_and(|q| q.rect == s.rect && q.params[1] == KIND_RECT))
            && self.paint.keep.cycles.rotations.iter().all(|s| self.instances.get(s.at).is_some_and(|q| q.rect == s.rect && q.params[1] == KIND_GLYPH && q.uv == s.uv))
            && self.paint.keep.cycles.icons.iter().all(|s| self.instances.get(s.at).is_some_and(|q| q.rect == s.rect && q.params[1] == KIND_GLYPH))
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
            self.text.icon_anim_slots_ready_with_playback(s.ic, s.sized, s.facing, s.stroke_scale, s.rate, s.playback, s.scope_id)
        })
    }

    /// Evaluates animated SVG icon slots at `t` into `predicted` for `RUNE_LOOP_CHECK=1`.
    /// Updates the in-place double-buffered atlas tiles without mutating stored playback clocks so
    /// the ordinary frame running immediately after advances identically and reuses the tile slot.
    fn predict_icon_slots(&mut self, t: f64, predicted: &mut [Instance]) {
        let count = self.paint.keep.cycles.icons.len();
        for idx in 0..count {
            let s = self.paint.keep.cycles.icons[idx];
            let Some((dur, is_indef)) = self.text.icon_anim_clip_info(s.ic) else { continue };
            let ic_ptr = s.ic as *const crate::text::Icon as usize;
            let mut clock = self.paint.icon_playback_clock(s.node_id, s.scope_id, ic_ptr);
            let sample = clock.advance(s.playback, dur, is_indef, t, self.reduced_motion);
            let mount_t = if s.playback.is_auto() && !is_indef { t - sample.sample_t } else { 0.0 };
            let input = crate::text::PlaybackInput { playback: s.playback, clock, reduced_motion: self.reduced_motion };
            let Some(anim) = self.text.animated_icon_quad_in_place_with_playback(s.ic, s.sized, s.origin, s.facing, s.stroke_scale, s.rate, t, mount_t, input, s.scope_id) else {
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
            let s = self.paint.keep.cycles.icons[idx];
            let Some((dur, is_indef)) = self.text.icon_anim_clip_info(s.ic) else { continue };
            let ic_ptr = s.ic as *const crate::text::Icon as usize;
            let (mount_t, clock_snap) = if s.playback.is_auto() && is_indef && !self.paint.has_icon_playback_clock(s.node_id, s.scope_id, ic_ptr) {
                (0.0, crate::PlaybackClock::new())
            } else {
                let clock = self.paint.icon_playback_clock_mut(s.node_id, s.scope_id, ic_ptr);
                let sample = clock.advance(s.playback, dur, is_indef, self.t, self.reduced_motion);
                let mt = if s.playback.is_auto() && !is_indef { self.t - sample.sample_t } else { 0.0 };
                (mt, *clock)
            };
            let input = crate::text::PlaybackInput { playback: s.playback, clock: clock_snap, reduced_motion: self.reduced_motion };
            let Some(anim) = self.text.animated_icon_quad_in_place_with_playback(s.ic, s.sized, s.origin, s.facing, s.stroke_scale, s.rate, self.t, mount_t, input, s.scope_id) else {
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
            let a = v * s.scale;
            let q = &mut self.instances[s.at];
            q.fill = s.ink.map(|c| c * a);
            q.params[3] = a;
            let inh = &mut self.paint.inh_scratch[s.node];
            inh.opacity = v * s.opacity_scale;
            inh.paint_opacity = v * s.paint_scale;
            inh.hit_opacity = v * s.opacity_scale;
            // Every dot, moved or not: what the screen shows is the renderer's to know (a frame
            // that missed its drawable drew nothing), and `arm_loop` redraws only those that
            // differ from what it holds.
            patched.push(s.at as u32);
        }
    }
}

#[cfg(test)]
#[path = "cycle_tests.rs"]
mod tests;
