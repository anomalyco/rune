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
use rune_core::fx::FxHashSet;
use super::*;

const CARET_BLINK_EPS: f64 = 1e-9;
const SLOT_INDEX_THRESHOLD: usize = 16;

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

/// `last_latch_quiet_tracks` is appended in DFS pre-order (`NodeLists::live`, not sorted by
/// `SlotId` on sparse trees) and capped at `MAX_DIRECT_FILL_PATCHES` (32), so scan linearly.
#[inline]
fn live_list_has(live: &[(usize, NodeId, bool)], node: usize, id: NodeId, is_off: bool) -> bool {
    live.contains(&(node, id, is_off))
}

#[inline]
fn disjoint_span_idx<T>(slots: &[T], i: usize, span: impl Fn(&T) -> (usize, usize)) -> Option<usize> {
    let k = slots.partition_point(|s| span(s).0 <= i).checked_sub(1)?;
    if i < span(&slots[k]).1 { Some(k) } else { None }
}

fn sort_merge_spans(spans: &mut Vec<(usize, usize)>) {
    if spans.len() <= 1 { return; }
    rune_core::sort::small_sort_unstable_by(spans, |a, b| a < b);
    let mut w = 0usize;
    for r in 1..spans.len() {
        if spans[r].0 <= spans[w].1 { spans[w].1 = spans[w].1.max(spans[r].1); } else { w += 1; spans[w] = spans[r]; }
    }
    spans.truncate(w + 1);
}

#[inline]
fn span_set_contains<T>(
    slots: &[T], i: usize, (ordered, multi): (bool, bool), merged: &mut Option<Vec<(usize, usize)>>,
    span: impl Fn(&T) -> (usize, usize), active: impl Fn(&T) -> bool,
) -> bool {
    if ordered { return disjoint_span_idx(slots, i, span).is_some_and(|k| active(&slots[k])); }
    if multi && slots.len() > SLOT_INDEX_THRESHOLD {
        let sp = merged.get_or_insert_with(|| {
            let mut v: Vec<(usize, usize)> = slots.iter().filter_map(|s| {
                let r = span(s);
                if r.0 < r.1 && active(s) { Some(r) } else { None }
            }).collect();
            sort_merge_spans(&mut v); v
        });
        return disjoint_span_idx(sp.as_slice(), i, |&r| r).is_some();
    }
    slots.iter().any(|s| { let r = span(s); (r.0..r.1).contains(&i) && active(s) })
}

#[inline]
fn slot_has_key<T, K: Eq + std::hash::Hash + Copy>(
    slots: &[T], (ordered, multi): (bool, bool), node: Option<usize>, key: K,
    cache: &mut Option<FxHashSet<K>>, node_of: impl Fn(&T) -> usize, key_of: impl Fn(&T) -> Option<K>,
) -> bool {
    if ordered && let Some(i) = node {
        return slots.binary_search_by_key(&i, node_of).is_ok_and(|k| key_of(&slots[k]) == Some(key));
    }
    if multi && slots.len() > SLOT_INDEX_THRESHOLD {
        return cache.get_or_insert_with(|| slots.iter().filter_map(key_of).collect()).contains(&key);
    }
    slots.iter().any(|s| key_of(s) == Some(key))
}

/// Highest-index entry in DFS pre-order `items` (non-decreasing start, nested spans) matching
/// `contains`, walking only the ancestor chain from the last entry with `starts_le`.
#[inline]
fn find_monotone_owner<T>(
    items: &[T], starts_le: impl Fn(&T) -> bool, contains: impl Fn(&T) -> bool, parent_of: impl Fn(usize) -> Option<usize>,
) -> Option<usize> {
    let mut cur = items.partition_point(starts_le).checked_sub(1);
    while let Some(i) = cur {
        if contains(&items[i]) { return Some(i); }
        cur = parent_of(i).filter(|&p| p < i);
    }
    None
}

#[inline]
fn find_owner_checked<T>(
    items: &[T], mono: bool, starts_le: impl Fn(&T) -> bool, contains: impl Fn(&T) -> bool,
    parent_of: impl Fn(usize) -> Option<usize>, mut rev_slots: impl Iterator<Item = usize>,
) -> Option<usize> {
    if mono { return find_monotone_owner(items, starts_le, contains, parent_of); }
    rev_slots.find(|&i| items.get(i).is_some_and(&contains))
}

fn all_quiet_owned(rt: &RuntimeCore, keep: &PaintKeep, a: &[NodeId], b: &[NodeId]) -> bool {
    let queries = a.len().saturating_add(b.len());
    if queries == 0 { return true; }
    let (c, tree, store) = (&keep.cycles, &rt.tree, rt.scene.store());
    let has_tracks = !c.track_slots.is_empty() || !c.offsets.is_empty() || !c.fill_slots.is_empty();
    if c.slides.is_empty() && !has_tracks { return false; }
    // `offsets` are always ascending/disjoint; `slides` and `track_slots` are too unless the prior
    // build walked `layer_paint_order`, in which case larger multi-query calls merge sorted spans.
    let mode = (keep.cur_dense_preorder && rt.paint.fast.get().is_some_and(|f| !f.last_build_tree_order), queries > 1);
    let same_tree = keep.cur_nodes_gen == Some(rt.tree.nodes_gen()) && c.generation == rt.commit.commits;
    let live_ok = rt.frame.frame_quiet_track_live_candidate && !rt.frame.last_latch_quiet_tracks.is_empty();
    let live = &rt.frame.last_latch_quiet_tracks;
    let track_active = |s: &fast::OpacityTrackSlot| match s.source {
        fast::OpacitySource::Track => store.is_moving(s.node_id, rune_motion::prop::OPACITY),
        fast::OpacitySource::LiveTween => live_ok && live_list_has(live, s.node, s.node_id, false),
    };
    let off_active = |s: &offset::OffsetTrackSlot| match s.source {
        offset::OffsetSource::Track => store.is_moving(s.node_id, rune_motion::prop::OFFSET),
        offset::OffsetSource::LiveTween => live_ok && live_list_has(live, s.node, s.node_id, true),
    };
    let (mut slide_spans, mut track_spans) = (None, None);
    a.iter().chain(b).all(|&id| {
        let idx = tree.slot_of_id(id);
        let mounted = if same_tree { idx.filter(|&i| tree.get_node(i).is_some_and(|n| n.id == id)) } else { None };
        let in_raw = |root_id: NodeId, s: usize, e: usize| root_id == id || idx.is_some_and(|i| (s..e).contains(&i));
        if !c.slides.is_empty() && mounted.map_or_else(
            || c.slides.iter().any(|sl| sl.owns_subtree_id(tree, id)),
            |i| span_set_contains(&c.slides, i, mode, &mut slide_spans, |sl| (sl.window, sl.end), |sl| sl.end <= tree.slot_cap()),
        ) { return true; }
        if !has_tracks { return false; }
        if !c.fill_slots.is_empty()
            && c.fill_slots.binary_search_by_key(&id.0, |s| s.node_id.0).is_ok()
            && store.is_moving(id, crate::runtime::motion::props::P_FILL)
        { return true; }
        if !c.track_slots.is_empty() && mounted.map_or_else(
            || c.track_slots.iter().any(|s| in_raw(s.node_id, s.node, s.end) && track_active(s)),
            |i| span_set_contains(&c.track_slots, i, mode, &mut track_spans, |s| (s.node, s.end), &track_active),
        ) { return true; }
        !c.offsets.is_empty() && mounted.map_or_else(
            || c.offsets.iter().any(|s| in_raw(s.node_id, s.node, s.end) && off_active(s)),
            |i| disjoint_span_idx(&c.offsets, i, |s| (s.node, s.end)).is_some_and(|k| off_active(&c.offsets[k])),
        )
    })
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
                    let v = rt.scene_get(node_id, rune_motion::prop::OPACITY)?.clamp(0.0, 1.0);
                    if !track_slots[idx].accepts(v) { return None; }
                    opacity.track_updates.push((idx, v));
                } else if prop_id == rune_motion::prop::OFFSET.id {
                    if !store.is_moving(node_id, rune_motion::prop::OFFSET) { return None; }
                    let idx = lookup.find(1, offset_slots, multi, (0, node_id.0), |s| (s.source == offset::OffsetSource::Track).then_some((0, s.node_id.0)))?;
                    let raw = rt.scene_get(node_id, rune_motion::prop::OFFSET)?;
                    offsets.track_updates.push(rt.plan_offset_step(idx, [raw.x, raw.y])?);
                } else if prop_id == crate::runtime::motion::props::P_FILL.id {
                    if !store.is_moving(node_id, crate::runtime::motion::props::P_FILL) { return None; }
                    let idx = lookup.find(2, fill_slots, multi, (0, node_id.0), |s| Some((0, s.node_id.0)))?;
                    let fs = &fill_slots[idx];
                    if fs.overlaps_host_dots(rt) { return None; }
                    let color = rt.scene_get(node_id, crate::runtime::motion::props::P_FILL)?;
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
                    let v = rt.scene_get(node_id, rune_motion::prop::OPACITY)?.clamp(0.0, 1.0);
                    if !track_slots[idx].accepts(v) { return None; }
                    opacity.live_updates.push((idx, v));
                } else {
                    let idx = lookup.find(4, offset_slots, multi, (ni, node_id.0), |s| (s.source == offset::OffsetSource::LiveTween).then_some((s.node, s.node_id.0)))?;
                    let raw = rt.scene_get(node_id, rune_motion::prop::OFFSET)?;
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
                let keep = rt.paint.keep.or_init();
                let (dense, track_slots) = (keep.cur_dense_preorder, &keep.cycles.track_slots);
                for &(idx, _) in opacity.track_updates.iter().chain(&opacity.live_updates) {
                    let s = &track_slots[idx];
                    if layers::list_has_in_range(&lists.on_visible, dense, s.node, s.end) { return None; }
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
        let Some(keep) = self.paint.keep.get() else { return self.scene.changed().is_empty(); };
        let c = &keep.cycles;
        if c.slides.is_empty() && c.track_slots.is_empty() && c.offsets.is_empty() && c.fill_slots.is_empty() {
            return self.scene.changed().is_empty() && keep.moved.is_empty();
        }
        all_quiet_owned(self, keep, self.scene.changed_ids(), &keep.moved)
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
        let keep = self.paint.keep.or_init();
        let c = &keep.cycles;
        let (track_slots, offsets, fill_slots) = (&c.track_slots, &c.offsets, &c.fill_slots);
        let store = self.scene.store();
        if store.has_pending_sets() { return true; }
        let ordered = keep.cur_dense_preorder && self.paint.fast.get().is_some_and(|f| !f.last_build_tree_order);
        let same_tree = keep.cur_nodes_gen == Some(self.tree.nodes_gen()) && c.generation == self.commit.commits;
        if store.running() {
            let active_len = store.active_len();
            if active_len == 0 || self.frame.live_size_springs || !self.motion.flying.is_empty()
                || !self.scene.exiting().is_empty() || store.waiting_until().is_some()
                || (track_slots.is_empty() && offsets.is_empty() && fill_slots.is_empty())
            { return true; }
            let mounted_of = |nid: NodeId| {
                if same_tree { self.tree.slot_of_id(nid).filter(|&i| self.tree.get_node(i).is_some_and(|n| n.id == nid)) }
                else { None }
            };
            let (mut track_ids, mut off_ids, multi) = (None, None, active_len > 1);
            for (nid, pid) in store.active() {
                let covered = if pid == rune_motion::prop::OPACITY.id {
                    store.is_moving(nid, rune_motion::prop::OPACITY) && slot_has_key(
                        track_slots, (ordered, multi), mounted_of(nid), nid.0, &mut track_ids,
                        |s| s.node, |s| if s.source == fast::OpacitySource::Track { Some(s.node_id.0) } else { None },
                    )
                } else if pid == rune_motion::prop::OFFSET.id {
                    store.is_moving(nid, rune_motion::prop::OFFSET) && slot_has_key(
                        offsets, (true, multi), mounted_of(nid), nid.0, &mut off_ids,
                        |s| s.node, |s| if s.source == offset::OffsetSource::Track { Some(s.node_id.0) } else { None },
                    )
                } else if pid == crate::runtime::motion::props::P_FILL.id {
                    store.is_moving(nid, crate::runtime::motion::props::P_FILL)
                        && fill_slots.binary_search_by_key(&nid.0, |s| s.node_id.0).is_ok()
                } else { false };
                if !covered { return true; }
            }
        }
        if self.frame.live.dirty() || self.live_pending() {
            let live = &self.frame.last_latch_quiet_tracks;
            let (mut live_tracks, multi) = (None, live.len() > 1);
            if !self.frame.last_latch_only_quiet_tracks || self.frame.live.waker().visible_pending()
                || self.tree.has_live_pixels || self.tree.has_pixel_aspect
                || self.frame.live_size_springs || !self.motion.flying.is_empty()
                || !self.scene.exiting().is_empty()
                || !live.iter().all(|&(ni, nid, is_off)| if is_off {
                    offsets.binary_search_by_key(&ni, |s| s.node).is_ok_and(|k| offsets[k].node_id == nid && offsets[k].source == offset::OffsetSource::LiveTween)
                } else {
                    slot_has_key(track_slots, (ordered, multi), Some(ni), (ni, nid.0), &mut live_tracks,
                        |s| s.node, |s| if s.source == fast::OpacitySource::LiveTween { Some((s.node, s.node_id.0)) } else { None })
                })
            { return true; }
        }
        false
    }

    /// Whether `self.paint.keep.moved` contains no nodes outside the currently recorded
    /// `CyclePaint::slides` or active/latched opacity/offset slot subtrees (always true when empty).
    #[inline]
    fn quiet_moved_clean(&self) -> bool {
        self.paint.keep.get().is_none_or(|keep| all_quiet_owned(self, keep, &keep.moved, &[]))
    }

    /// Whether any painted [`crate::render::ElementShaderDraw`] lacks a unique owning mounted
    /// settled (non-clock, non-texture, unchanged/settled `Live` uniforms) `El::shader` node or
    /// fails marker/spec verification.
    fn has_dynamic_or_unowned_element_shader(&self) -> bool {
        let draws = self.paint.element_shaders();
        if draws.is_empty() { return false; }
        let keep = self.paint.keep.or_init();
        let (recs, extras, tree) = (&keep.recs, &keep.rec_extras, &self.tree);
        if !keep.is_recording() || recs.len() != tree.slot_cap() || !tree.topo_is_synced() {
            return true;
        }
        // Only use `partition_point` when `draws.len() > 2`, slots are dense live DFS pre-order,
        // structural guards exclude lifted/cached shrinking, and `recs` is verified non-decreasing
        // by `inst_start` (empty scroll-fade-blur layers closed before a sticky child skip
        // `unmark_after`, leaving e.g. `[0, 0, 1, 0]`).
        let mono_recs = draws.len() > 2
            && keep.cur_dense_preorder
            && tree.live_len() == recs.len()
            && keep.cur_nodes_gen == Some(self.tree.nodes_gen())
            && self.paint.fast.get().is_some_and(|f| !f.last_build_tree_order)
            && !keep.has_lifted && !self.tree.has_raise && !self.paint.has_lifted_anchors()
            && !self.tree.has_cache
            && self.motion.flying.is_empty()
            && recs.is_sorted_by_key(|r| r.inst_start);
        let (mut seen_layers, mut prev_layer, mut sorted_draws) = (None::<FxHashSet<u32>>, 0u32, true);
        for (draw_idx, draw) in draws.iter().enumerate() {
            let layer_idx = draw.layer_instance;
            let dup = if let Some(set) = seen_layers.as_mut() { !set.insert(layer_idx) }
                else if draw_idx == 0 { prev_layer = layer_idx; false }
                else if sorted_draws && layer_idx >= prev_layer { let eq = layer_idx == prev_layer; prev_layer = layer_idx; eq }
                else if draws.len() > SLOT_INDEX_THRESHOLD {
                    let mut set = FxHashSet::with_capacity_and_hasher(draws.len(), Default::default());
                    set.extend(draws[..draw_idx].iter().map(|d| d.layer_instance));
                    !seen_layers.insert(set).insert(layer_idx)
                } else { sorted_draws = false; draws[..draw_idx].iter().any(|p| p.layer_instance == layer_idx) };
            let Some(inst) = (!dup).then(|| self.instances.get(layer_idx as usize)).flatten() else { return true; };
            if inst.kind() != Some(crate::render::Kind::Layer) || inst.params[3] != crate::render::LAYER_SHADER_PARAM
                || inst.uv != crate::render::pack_u64_f32(draw.state_hash) { return true; }
            let Some(owner) = find_owner_checked(
                recs, mono_recs, |r| r.inst_start <= layer_idx,
                |r| r.capture_slot() == 0 && (r.inst_start..r.inst_end(extras)).contains(&layer_idx),
                |i| tree.parent_of(i),
                tree.walk_nodes_rev().map(|(i, _)| i),
            ) else { return true; };
            let Some(node) = self.tree.get_node(owner) else { return true; };
            if recs[owner].id != node.id || node.hidden() { return true; }
            let Some(shader) = node.vis.cold.get().and_then(|vc| vc.shader.as_ref()) else { return true; };
            if shader.has_textures() || shader.uses_clock()
                || draw.time != 0.0 || shader.spec().content_hash() != draw.spec.content_hash()
                || (shader.has_live()
                    && crate::runtime::paint::content::shader::live_uniforms_dynamic(self, node.id, &node.live, shader, draw))
            { return true; }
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
            || keep.generation != self.commit.commits
            || self.has_active_quiet_track_conflict()
            || ((!keep.scrolls.is_empty()
                || keep.slides.iter().any(|sl| sl.spatial_scroll().is_some()))
                && ((self.motion.anim_sources() & AnimSource::SCROLL) != 0
                    || self.has_active_scroll_coast()))
        {
            return false;
        }
        let has_caret_pulse = self.edit.caret_blink.is_pulsing();
        if has_caret_pulse
            && (!has_caret_pulse_slot
                || !self.caret_blink_eligible()
                || self.reduced_motion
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
                &self.tree,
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
            &self.tree,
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
            let tree = &self.tree;
            prune_patched_track_moved(
                self.paint.keep.or_insert(),
                &opacity_plan,
                &offset_plan,
                |id, start, end| tree.slot_of_id(id).is_some_and(|i| i >= start && i < end),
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
        self.sync_quiet_idle_upload_prefix(&patched, pre);
        patched.clear();
        self.paint.keep.or_insert().cycles.quiet_patched = patched;
        put_quiet_plans(self, opacity_plan, offset_plan);
        self.paint.record_idle_skip_hits(self.tree.live_len());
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

#[cfg(test)]
mod tests {
    use super::{disjoint_span_idx, find_monotone_owner, find_owner_checked, sort_merge_spans};

    #[test]
    fn disjoint_and_merged_spans_match_linear_scan() {
        let empty: &[(usize, usize)] = &[];
        assert_eq!(disjoint_span_idx(empty, 0, |&r| r), None);
        let mut none_vec = Vec::new();
        sort_merge_spans(&mut none_vec);
        assert!(none_vec.is_empty());

        let raw = [(3, 5), (2, 10), (10, 12), (15, 18), (4, 4)];
        let mut merged = raw.to_vec();
        sort_merge_spans(&mut merged);
        assert_eq!(merged, vec![(2, 12), (15, 18)]);
        for q in 0..=20 {
            let want = raw.iter().any(|&(a, b)| (a..b).contains(&q));
            assert_eq!(disjoint_span_idx(&merged, q, |&r| r).is_some(), want, "q={q}");
        }
        assert_eq!(disjoint_span_idx(&[(2, 5), (7, 9)], 5, |&r| r), None);
        assert_eq!(disjoint_span_idx(&[(2, 5), (7, 9)], 7, |&r| r), Some(1));
    }

    #[test]
    fn find_monotone_owner_handles_nested_empty_and_captured_spans() {
        // `(parent, capture_slot, start, end)` in DFS pre-order.
        let recs: &[(Option<usize>, u8, u32, u32)] = &[
            (None, 0, 0, 12),
            (Some(0), 0, 0, 2),
            (Some(0), 0, 2, 10),
            (Some(2), 0, 3, 5),
            (Some(2), 0, 5, 5),
            (Some(2), 1, 6, 8),
            (Some(0), 0, 10, 10),
            (Some(0), 0, 10, 12),
        ];
        for layer in 0..=14 {
            let got = find_monotone_owner(
                recs,
                |r| r.2 <= layer,
                |r| r.1 == 0 && (r.2..r.3).contains(&layer),
                |i| recs[i].0,
            );
            let want = recs.iter().enumerate().rev().find_map(|(i, r)| {
                if r.1 == 0 && (r.2..r.3).contains(&layer) { Some(i) } else { None }
            });
            assert_eq!(got, want, "layer={layer}");
        }
        // Nested enclosing `2..10` + `3..5` plus captured `6..8` (falls back to outer `2`).
        assert_eq!(find_monotone_owner(recs, |r| r.2 <= 4, |r| r.1 == 0 && (r.2..r.3).contains(&4), |i| recs[i].0), Some(3));
        assert_eq!(find_monotone_owner(recs, |r| r.2 <= 7, |r| r.1 == 0 && (r.2..r.3).contains(&7), |i| recs[i].0), Some(2));
        // Cyclic parent pointers (`p >= i`) terminate cleanly.
        let cyclic: &[(Option<usize>, u32, u32)] = &[(Some(0), 0, 0)];
        assert_eq!(find_monotone_owner(cyclic, |r| r.1 == 0, |r| (r.1..r.2).contains(&0), |i| cyclic[i].0), None);
    }

    #[test]
    fn find_owner_checked_falls_back_on_scroll_fade_blur_inst_start_inversion() {
        // Empty scroll-fade-blur closed before a direct sticky child leaves the preceding empty
        // sibling at `L + 1` while the sticky shader starts at `L` (`[0, 0, 1, 0]`).
        let recs: &[(Option<usize>, u8, u32, u32)] = &[
            (None, 0, 0, 2),
            (Some(0), 0, 0, 2),
            (Some(1), 0, 1, 1),
            (Some(1), 0, 0, 2),
        ];
        let sorted = recs.is_sorted_by_key(|r| r.2);
        assert!(!sorted);
        for &(layer, want) in &[(0u32, Some(3)), (1, Some(3)), (2, None)] {
            assert_eq!(
                find_owner_checked(
                    recs, sorted, |r| r.2 <= layer,
                    |r| r.1 == 0 && (r.2..r.3).contains(&layer), |i| recs[i].0,
                    (0..recs.len()).rev(),
                ),
                want,
                "layer={layer}",
            );
        }
    }

    #[test]
    fn find_owner_checked_skips_dead_slots_and_prefers_recycled_lower_descendant() {
        // Slot 0: root (0..4), slot 1: recycled child of slot 2 (1..3), slot 2: parent (0..4),
        // slot 3: dead slot holding a stale matching span (0..4).
        let recs: &[(Option<usize>, u8, u32, u32)] = &[
            (None, 0, 0, 4),
            (Some(2), 0, 1, 3),
            (Some(0), 0, 0, 4),
            (None, 0, 0, 4),
        ];
        // Reverse live DFS pre-order: child 1 -> parent 2 -> root 0 (dead slot 3 omitted).
        let rev_live = [1usize, 2, 0];
        assert_eq!(
            find_owner_checked(
                recs, false, |r| r.2 <= 1, |r| r.1 == 0 && (r.2..r.3).contains(&1),
                |i| recs[i].0, rev_live.iter().copied(),
            ),
            Some(1),
        );
        assert_eq!(
            find_owner_checked(
                recs, false, |r| r.2 == 0, |r| r.1 == 0 && (r.2..r.3).contains(&0),
                |i| recs[i].0, rev_live.iter().copied(),
            ),
            Some(2),
        );
    }

    #[test]
    fn live_list_has_matches_unsorted_dfs_slots() {
        use super::{NodeId, live_list_has};
        // DFS pre-order on a sparse tree can place a higher SlotId before a lower one.
        let live = [(5, NodeId(50), false), (2, NodeId(20), true), (2, NodeId(20), false)];
        assert!(live_list_has(&live, 5, NodeId(50), false));
        assert!(live_list_has(&live, 2, NodeId(20), true));
        assert!(live_list_has(&live, 2, NodeId(20), false));
        assert!(!live_list_has(&live, 5, NodeId(50), true));
        assert!(!live_list_has(&live, 2, NodeId(99), false));
        assert!(!live_list_has(&live, 3, NodeId(30), false));
    }
}
