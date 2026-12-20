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

/// Drops `keep.moved` entries belonging to opacity/offset slots just patched in place whose
/// `PaintRec` keep chain was already invalidated by `apply_single_{opacity,offset}_slot`.
#[inline]
pub(super) fn prune_patched_track_moved(
    keep: &mut PaintKeep,
    opacity_plan: &fast::OpacityPlan,
    offset_plan: &offset::OffsetPlan,
    in_span: impl Fn(NodeId, usize, usize) -> bool,
) {
    prune_patched_track_moved_dyn(keep, opacity_plan, offset_plan, &in_span);
}

#[inline(never)]
fn prune_patched_track_moved_dyn(
    keep: &mut PaintKeep, opacity_plan: &fast::OpacityPlan,
    offset_plan: &offset::OffsetPlan, in_span: &dyn Fn(NodeId, usize, usize) -> bool,
) {
    if keep.moved.is_empty() {
        return;
    }
    let has_op = !opacity_plan.track_updates.is_empty() || !opacity_plan.live_updates.is_empty();
    let has_fill = !opacity_plan.fill_updates.is_empty();
    let has_off = !offset_plan.is_empty();
    if !has_op && !has_fill && !has_off {
        return;
    }
    let slots = &keep.cycles.track_slots;
    let fill_slots = &keep.cycles.fill_slots;
    let offsets = &keep.cycles.offsets;
    keep.moved.retain(|&id| {
        if has_fill
            && opacity_plan.fill_updates.iter().any(|&(idx, _)| {
                let s = &fill_slots[idx];
                s.invalidated_keep && s.node_id == id
            })
        {
            return false;
        }
        if has_op
            && opacity_plan
                .track_updates
                .iter()
                .chain(&opacity_plan.live_updates)
                .any(|&(idx, _)| {
                    let s = &slots[idx];
                    s.invalidated_keep && (s.node_id == id || in_span(id, s.node, s.end))
                })
        {
            return false;
        }
        if has_off
            && offset_plan
                .track_updates
                .iter()
                .chain(&offset_plan.live_updates)
                .any(|st| {
                    let s = &offsets[st.slot_idx];
                    s.invalidated_keep && (s.node_id == id || in_span(id, s.node, s.end))
                })
        {
            return false;
        }
        true
    });
}

/// `last_latch_quiet_tracks` is appended while iterating ascending `NodeLists::live`, so entries
/// are non-decreasing by node index `.0` (with at most opacity/offset in either order per node).
#[inline]
fn live_list_has(live: &[(usize, NodeId, bool)], node: usize, id: NodeId, is_off: bool) -> bool {
    let lo = live.partition_point(|&(ni, _, _)| ni < node);
    live[lo..].iter().take_while(|&&(ni, _, _)| ni == node).any(|&(_, nid, off)| nid == id && off == is_off)
}

#[inline]
fn quiet_slot_owns_node(rt: &RuntimeCore, keep: &PaintKeep, id: NodeId) -> bool {
    let c = &keep.cycles;
    let nodes = &rt.tree.nodes;
    if c.slides.iter().any(|sl| sl.owns_subtree_id(nodes, id)) {
        return true;
    }
    if c.track_slots.is_empty() && c.offsets.is_empty() && c.fill_slots.is_empty() {
        return false;
    }
    let store = rt.scene.store();
    let live_ok =
        rt.frame.frame_quiet_track_live_candidate && !rt.frame.last_latch_quiet_tracks.is_empty();
    let live_list = &rt.frame.last_latch_quiet_tracks;
    let node_idx = rt.tree.node_index.get(&id).copied();
    let in_span = |root_id: NodeId, start: usize, end: usize| {
        root_id == id || node_idx.is_some_and(|i| i >= start && i < end)
    };
    for s in &c.fill_slots {
        if s.node_id == id && store.is_moving(s.node_id, crate::runtime::motion::props::P_FILL) {
            return true;
        }
    }
    for s in &c.track_slots {
        if !in_span(s.node_id, s.node, s.end) {
            continue;
        }
        let active = match s.source {
            fast::OpacitySource::Track => store.is_moving(s.node_id, rune_motion::prop::OPACITY),
            fast::OpacitySource::LiveTween => {
                live_ok && live_list_has(live_list, s.node, s.node_id, false)
            }
        };
        if active {
            return true;
        }
    }
    for s in &c.offsets {
        if !in_span(s.node_id, s.node, s.end) {
            continue;
        }
        let active = match s.source {
            offset::OffsetSource::Track => store.is_moving(s.node_id, rune_motion::prop::OFFSET),
            offset::OffsetSource::LiveTween => {
                live_ok && live_list_has(live_list, s.node, s.node_id, true)
            }
        };
        if active {
            return true;
        }
    }
    false
}

#[inline]
fn put_quiet_plans(rt: &mut RuntimeCore, mut op: fast::OpacityPlan, mut off: offset::OffsetPlan) {
    let cap = op.track_updates.capacity() | op.live_updates.capacity() | op.fill_updates.capacity()
        | off.track_updates.capacity() | off.live_updates.capacity();
    if cap > 0 {
        op.clear(); off.track_updates.clear(); off.live_updates.clear();
        let c = &mut rt.paint.keep.or_insert().cycles;
        c.opacity_plan_scratch = op; c.offset_plan_scratch = off;
    }
}

/// Validates and populates the read-only update plans for active scene tracks and already-latched
/// unsmoothed `LiveTween` opacity/offset bindings in `try_patch_quiet_loops`.
fn plan_quiet_tracks(rt: &mut RuntimeCore, opacity: &mut fast::OpacityPlan, offsets: &mut offset::OffsetPlan) -> Option<()> {
    opacity.clear(); offsets.track_updates.clear(); offsets.live_updates.clear();
    let mut lookup = SlotLookup::take(&mut rt.paint.keep);
    let ok: Option<()> = (|| {
        let c = &rt.paint.keep.or_init().cycles;
        let (track_slots, offset_slots, fill_slots) = (&c.track_slots, &c.offsets, &c.fill_slots);
        let store = rt.scene.store();
        if store.has_pending_sets() { return None; }
        if store.running() {
            if rt.frame.live_size_springs || !rt.motion.flying.is_empty()
                || !rt.scene.exiting().is_empty() || store.waiting_until().is_some()
            { return None; }
            let multi = store.active_len() > 1;
            // `store.waiting_until()` returns `None` whenever *another* track is moving, so require
            // per-track `is_moving` to fail closed on any delayed, frozen, or pending-retirement track.
            for (node_id, prop_id) in store.active() {
                if prop_id == rune_motion::prop::OPACITY.id {
                    if !store.is_moving(node_id, rune_motion::prop::OPACITY) { return None; }
                    let idx = lookup.find(0, track_slots, multi, (0, node_id.0), |s| (s.source == fast::OpacitySource::Track).then_some((0, s.node_id.0)))?;
                    let v = rt.scene.get(node_id, rune_motion::prop::OPACITY)?.clamp(0.0, 1.0);
                    if !track_slots[idx].accepts(v) { return None; }
                    opacity.track_updates.push((idx, v));
                } else if prop_id == rune_motion::prop::OFFSET.id {
                    if !store.is_moving(node_id, rune_motion::prop::OFFSET) { return None; }
                    let idx = lookup.find(1, offset_slots, multi, (0, node_id.0), |s| (s.source == offset::OffsetSource::Track).then_some((0, s.node_id.0)))?;
                    let raw = rt.scene.get(node_id, rune_motion::prop::OFFSET)?;
                    offsets.track_updates.push(rt.plan_offset_step(idx, [raw.x, raw.y])?);
                } else if prop_id == crate::runtime::motion::props::P_FILL.id {
                    if !store.is_moving(node_id, crate::runtime::motion::props::P_FILL) { return None; }
                    let idx = lookup.find(2, fill_slots, multi, (0, node_id.0), |s| Some((0, s.node_id.0)))?;
                    let fs = &fill_slots[idx];
                    if fs.overlaps_host_dots(rt) { return None; }
                    let color = rt.scene.get(node_id, crate::runtime::motion::props::P_FILL)?;
                    opacity.fill_updates.push((idx, fs.plan_color(color, rt.paint.srgb_blend)?));
                } else { return None; }
            }
            if opacity.track_updates.is_empty() && offsets.track_updates.is_empty() && opacity.fill_updates.is_empty() { return None; }
        }
        if rt.frame.frame_quiet_track_live_candidate {
            if rt.frame.live.waker().visible_pending() || rt.tree.has_live_pixels
                || rt.tree.has_pixel_aspect || rt.frame.live_size_springs
                || !rt.motion.flying.is_empty() || !rt.scene.exiting().is_empty()
                || !rt.frame.last_latch_only_quiet_tracks
            { return None; }
            let multi = rt.frame.last_latch_quiet_tracks.len() > 1;
            for &(ni, node_id, is_offset) in &rt.frame.last_latch_quiet_tracks {
                if !is_offset {
                    let idx = lookup.find(3, track_slots, multi, (ni, node_id.0), |s| (s.source == fast::OpacitySource::LiveTween).then_some((s.node, s.node_id.0)))?;
                    let v = rt.scene.get(node_id, rune_motion::prop::OPACITY)?.clamp(0.0, 1.0);
                    if !track_slots[idx].accepts(v) { return None; }
                    opacity.live_updates.push((idx, v));
                } else {
                    let idx = lookup.find(4, offset_slots, multi, (ni, node_id.0), |s| (s.source == offset::OffsetSource::LiveTween).then_some((s.node, s.node_id.0)))?;
                    let raw = rt.scene.get(node_id, rune_motion::prop::OFFSET)?;
                    offsets.live_updates.push(rt.plan_offset_step(idx, [raw.x, raw.y])?);
                }
            }
            opacity.any_live_active = rt.frame.live.dirty();
        }
        let has_opacity = !opacity.track_updates.is_empty() || !opacity.live_updates.is_empty();
        if has_opacity && rt.motion.rewind_recording() {
            for &(idx, _) in opacity.track_updates.iter().chain(&opacity.live_updates) {
                if track_slots[idx].has_rewind_target && !track_slots[idx].rewind_exact { return None; }
            }
        }
        if has_opacity && rt.tree.has_drawn_layout() {
            let lists = rt.node_lists();
            if !lists.on_visible.is_empty() {
                let track_slots = &rt.paint.keep.or_init().cycles.track_slots;
                for &(idx, _) in opacity.track_updates.iter().chain(&opacity.live_updates) {
                    let s = &track_slots[idx];
                    if sorted_has_in_range(&lists.on_visible, s.node, s.end) { return None; }
                }
            }
        }
        Some(())
    })();
    lookup.restore(&mut rt.paint.keep);
    ok
}

impl PaintCycleQuietCoreExt for RuntimeCore {
    /// Whether `self.scene.changed()` and `self.paint.keep.moved` contain no nodes outside the
    /// currently recorded `CyclePaint::slides` or active/latched opacity/offset slot subtrees.
    #[inline]
    fn quiet_scene_and_moved_clean(&self) -> bool {
        let Some(keep) = self.paint.keep.get() else {
            return self.scene.changed().is_empty();
        };
        let c = &keep.cycles;
        if c.slides.is_empty()
            && c.track_slots.is_empty()
            && c.offsets.is_empty()
            && c.fill_slots.is_empty()
        {
            return self.scene.changed().is_empty() && keep.moved.is_empty();
        }
        self.scene
            .changed_ids()
            .iter()
            .all(|&id| quiet_slot_owns_node(self, keep, id))
            && keep
                .moved
                .iter()
                .copied()
                .all(|id| quiet_slot_owns_node(self, keep, id))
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
    /// held-still loops), or holds an unrebuilt recorded `SequenceSlot` that must still pass
    /// through `try_patch_quiet_loops` (so newly expired or newly started paced sequences run
    /// their terminal/start `build()` instead of taking an ordinary idle skip).
    #[inline]
    fn has_running_painted_loop(&self) -> bool {
        if self.paint.fast.get().is_none_or(|fast| !fast.had_painted_loop) {
            return false;
        }
        let Some(paint_keep) = self.paint.keep.get() else {
            return self.motion.loops_active();
        };
        let keep = &paint_keep.cycles;
        if self.motion.loops_active() || keep.dot_cycle_count > 0 || !keep.sequences.is_empty() {
            return true;
        }
        let store = self.scene.store();
        keep.drawn_loops.iter().any(|&i| {
            self.tree.get_node(i).is_some_and(|n| {
                let node_t = store.node_time(n.id);
                self.motion.loop_runs(n.id, node_t, self.reduced_motion)
                    || self.motion.loop_track(n.id).is_some_and(|tr| {
                        !tr.held(self.reduced_motion) && tr.pending_start(node_t).is_some()
                    })
            })
        })
    }

    /// Whether any active scene track or dirty live binding conflicts with quiet loop patching.
    ///
    /// Active scene tracks are permitted only when every entry in `store.active()` is actively
    /// moving (`is_moving`, rejecting delayed/frozen/pending-retirement tracks even when another
    /// track keeps `waiting_until() == None`) and covered by a recorded `OpacityTrackSlot` or
    /// `OffsetTrackSlot`. Dirty live bindings are permitted only when `latch_live` touched solely
    /// active unsmoothed opacity/offset `Tween` bindings matching recorded `LiveTween` slots.
    #[inline]
    fn has_active_quiet_track_conflict(&self) -> bool {
        let c = &self.paint.keep.or_init().cycles;
        let (track_slots, offsets, fill_slots) = (&c.track_slots, &c.offsets, &c.fill_slots);
        let store = self.scene.store();
        if store.has_pending_sets() {
            return true;
        }
        if store.running() {
            if self.frame.live_size_springs
                || !self.motion.flying.is_empty()
                || !self.scene.exiting().is_empty()
                || store.waiting_until().is_some()
                || (track_slots.is_empty() && offsets.is_empty() && fill_slots.is_empty())
            {
                return true;
            }
            let mut any = false;
            for (nid, pid) in store.active() {
                any = true;
                let covered = if pid == rune_motion::prop::OPACITY.id {
                    store.is_moving(nid, rune_motion::prop::OPACITY)
                        && track_slots
                            .iter()
                            .any(|s| s.node_id == nid && s.source == fast::OpacitySource::Track)
                } else if pid == rune_motion::prop::OFFSET.id {
                    store.is_moving(nid, rune_motion::prop::OFFSET)
                        && offsets
                            .iter()
                            .any(|s| s.node_id == nid && s.source == offset::OffsetSource::Track)
                } else if pid == crate::runtime::motion::props::P_FILL.id {
                    store.is_moving(nid, crate::runtime::motion::props::P_FILL)
                        && fill_slots.iter().any(|s| s.node_id == nid)
                } else {
                    false
                };
                if !covered {
                    return true;
                }
            }
            if !any {
                return true;
            }
        }
        if self.frame.live.dirty() || self.live_pending() {
            let live_ok = self.frame.last_latch_only_quiet_tracks
                && !self.frame.live.waker().visible_pending()
                && !self.tree.has_live_pixels
                && !self.tree.has_pixel_aspect
                && !self.frame.live_size_springs
                && self.motion.flying.is_empty()
                && self.scene.exiting().is_empty()
                && self.frame.last_latch_quiet_tracks.iter().all(|&(ni, nid, is_off)| {
                    if is_off {
                        offsets.iter().any(|s| {
                            s.node == ni && s.node_id == nid && s.source == offset::OffsetSource::LiveTween
                        })
                    } else {
                        track_slots.iter().any(|s| {
                            s.node == ni && s.node_id == nid && s.source == fast::OpacitySource::LiveTween
                        })
                    }
                });
            if !live_ok {
                return true;
            }
        }
        false
    }

    /// Whether `self.paint.keep.moved` contains no nodes outside the currently recorded
    /// `CyclePaint::slides` or active/latched opacity/offset slot subtrees (always true when empty).
    #[inline]
    fn quiet_moved_clean(&self) -> bool {
        let Some(keep) = self.paint.keep.get() else {
            return true;
        };
        if keep.moved.is_empty() {
            return true;
        }
        keep.moved
            .iter()
            .copied()
            .all(|id| quiet_slot_owns_node(self, keep, id))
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
            let node = self.tree.node(owner);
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
            || keep.check.is_some()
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
            + keep.sequences.len()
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
        let has_live_quiet_work = (self.frame.frame_quiet_track_live_candidate
            || self.frame.last_latch_only_quiet_tracks)
            && (!self.frame.last_latch_quiet_tracks.is_empty()
                || self.has_live_opacity_slots()
                || self.has_live_offset_slots());
        let has_quiet_track_work = self.scene.store().running() || has_live_quiet_work;
        if !has_running_loops && !has_icons && !has_caret && !has_quiet_track_work {
            return false;
        }
        if drawn_loops != loops || keep.dot_cycles.len() != keep.dot_cycle_count {
            return false;
        }
        if self.reduced_motion
            && (has_icons || has_caret || has_quiet_track_work || !has_running_loops)
        {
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
                self.tree.geom(&self.commit.layout),
                &self.motion,
                &self.scene,
                &self.instances,
                t,
                self.reduced_motion,
                rewind_active,
                t,
            )
            .ok()?;
        let (mut seq_vals, mut opacity_plan, mut offset_plan) = self.paint.keep.get_mut().map_or_else(
            || (Vec::new(), fast::OpacityPlan::default(), offset::OffsetPlan::default()),
            |k| (std::mem::take(&mut k.cycles.seq_vals_scratch), std::mem::take(&mut k.cycles.opacity_plan_scratch), std::mem::take(&mut k.cycles.offset_plan_scratch)),
        );
        let planned = (|| {
            sequence::plan_opacities_into(self, t, &mut seq_vals).ok()?;
            let turns = self.rotation_turns(wall, t).ok()?;
            let caret_plan = self.plan_caret_pulse(wall, has_caret_pulse).ok()?;
            let shape_plan = if has_dirty_shapes {
                Some(crate::runtime::paint::hooks::plan_loop_shape_splices(self).ok()?)
            } else {
                None
            };
            plan_quiet_tracks(self, &mut opacity_plan, &mut offset_plan)?;
            Some((turns, caret_plan, shape_plan))
        })();
        let Some((turns, caret_plan, shape_plan)) = planned else {
            if seq_vals.capacity() > 0 {
                seq_vals.clear();
                self.paint.keep.or_insert().cycles.seq_vals_scratch = seq_vals;
            }
            put_quiet_plans(self, opacity_plan, offset_plan);
            return None;
        };
        let has_track_or_offset = !opacity_plan.track_updates.is_empty()
            || !opacity_plan.live_updates.is_empty()
            || !opacity_plan.fill_updates.is_empty()
            || !offset_plan.is_empty();

        let pre = (self.paint_count(), self.instances.len());
        let spatial_patch = step::begin_loop_spatial_patch(
            self,
            &turns,
            true,
            Some(&offset_plan),
            &[],
            shape_plan.as_ref(),
        );
        if let Some(after) = self.text.mask_cache_frame(false) {
            self.schedule_wakes([after]);
        }
        let mut patched = std::mem::take(&mut self.paint.keep.or_insert().cycles.quiet_patched);
        patched.clear();
        self.sample_cycle_slots_with(&mut patched, false);
        sequence::apply_opacities(self, &seq_vals, &mut patched, false);
        if seq_vals.capacity() > 0 {
            seq_vals.clear();
            self.paint.keep.or_insert().cycles.seq_vals_scratch = seq_vals;
        }
        self.apply_rotations_with(&turns, &mut patched, false);
        self.paint.apply_slides(
            &self.tree.nodes,
            self.tree.geom(&self.commit.layout),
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
        for &(idx, v) in opacity_plan
            .track_updates
            .iter()
            .chain(&opacity_plan.live_updates)
        {
            self.apply_single_opacity_slot(idx, v, &mut patched);
        }
        for &(idx, fill) in &opacity_plan.fill_updates {
            fill::apply_single(self, idx, fill, &mut patched, false);
        }
        for &step in offset_plan
            .track_updates
            .iter()
            .chain(&offset_plan.live_updates)
        {
            self.apply_single_offset_slot(step, &mut patched);
        }
        if has_track_or_offset {
            let node_index = &self.tree.node_index;
            prune_patched_track_moved(
                self.paint.keep.or_insert(),
                &opacity_plan,
                &offset_plan,
                |id, start, end| node_index.get(&id).is_some_and(|&i| i >= start && i < end),
            );
        }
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
            self.record_loop_rewind(&opacity_plan, &offset_plan, &[]);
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
        spatial_patch.finish(self, &patched);
        if self.paint.has_active_retained_layers() && !patched.is_empty() {
            self.sync_loop_step_upload_prefix(&patched, None);
        } else {
            self.sync_quiet_idle_upload_prefix(&patched, pre);
        }
        patched.clear();
        self.paint.keep.or_insert().cycles.quiet_patched = patched;
        put_quiet_plans(self, opacity_plan, offset_plan);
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
        if self.scene.store().running() && self.scene.store().waiting_until().is_none() {
            sources |= AnimSource::TRACKS;
        }
        if self.frame.frame_quiet_track_live_candidate && self.frame.live.dirty() {
            sources |= AnimSource::LIVE;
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
