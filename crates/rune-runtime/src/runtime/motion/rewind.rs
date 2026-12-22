//! Feeds an attached [`Rewind`](crate::rewind::Rewind) each frame: every keyed or trace-named
//! element on screen, its drawn rect and opacity (ancestors included).

#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
use std::mem::size_of;

#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
use rune_core::fx::{FxHashMap, FxHashSet};

use super::*;

#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
#[derive(Clone, Copy)]
enum RewindNodes<'a> { Tree(&'a types::TreeState), Slice(&'a [Node]) }

#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
impl<'a> RewindNodes<'a> {
    #[inline] fn len(self) -> usize { match self { Self::Tree(t) => t.live_len(), Self::Slice(n) => n.len() } }
    #[inline] fn ptr(self) -> usize { match self { Self::Tree(t) => t.storage_ptr(), Self::Slice(n) => n.as_ptr() as usize } }
    #[inline] fn node(self, i: usize) -> &'a Node { match self { Self::Tree(t) => t.node(i), Self::Slice(n) => &n[i] } }
    #[inline] fn fresh_lists(self) -> Option<(std::rc::Rc<crate::runtime::node_lists::NodeLists>, u64)> { match self { Self::Tree(t) => t.fresh_node_lists_with_gen(), Self::Slice(n) => crate::runtime::node_lists::lookup_fresh_node_lists(n) } }
    #[inline] fn rewind_targets<'b>(self, lists: &'b crate::runtime::node_lists::NodeLists) -> &'b [usize] { match self { Self::Tree(t) => lists.rewind_targets_tree(t), Self::Slice(n) => lists.rewind_targets(n) } }
    #[inline] fn for_each(self, mut f: impl FnMut(usize, &Node)) { match self { Self::Tree(t) => for (i, n) in t.walk_nodes() { f(i, n); }, Self::Slice(ns) => for (i, n) in ns.iter().enumerate() { f(i, n); } } }
}

#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
const UNRESOLVED_SLOT: u32 = u32::MAX;

#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
const CONSUMED_SLOT: u32 = u32::MAX;

#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
#[derive(Clone, Copy)]
struct RewindTargetSlot {
    node_idx: u32,
    tape_slot: u32,
    path_fx_hash: u32,
    path_len: u32,
    node_id: NodeId,
    #[doc(hidden)] pub key: crate::rewind::StableKey,
    last_drawn_bits: [u32; 4],
    last_opacity_bits: u32,
    #[doc(hidden)] pub was_seen: bool,
}

#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
#[derive(Default)]
#[doc(hidden)] pub struct RewindTargetCache {
    valid: bool,
    tape_id: u64,
    nodes_ptr: usize,
    nodes_len: usize,
    nodes_gen: u64,
    #[doc(hidden)] pub compaction_epoch: u64,
    baseline_synced: bool,
    synced_serial: u32,
    synced_delta_epoch: u64,
    has_duplicate_keys: bool,
    slots: Vec<RewindTargetSlot>,
    prev_slots: Vec<RewindTargetSlot>,
    prev_index: FxHashMap<NodeId, u32>,
    pending_deltas: Vec<(u32, crate::rewind::Q)>,
    seen_keys: FxHashSet<crate::rewind::StableKey>,
    #[cfg(any(test, feature = "test-helpers"))]
    hits: u64,
    #[cfg(any(test, feature = "test-helpers"))]
    rebuilds: u64,
    #[cfg(any(test, feature = "test-helpers"))]
    unchanged_fast_frames: u64,
    #[cfg(any(test, feature = "test-helpers"))]
    delta_fast_frames: u64,
    #[cfg(any(test, feature = "test-helpers"))]
    carried_slots: u64,
    #[cfg(any(test, feature = "test-helpers"))]
    lookup_slots: u64,
}

#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
impl RewindTargetCache {
    #[inline]
    #[doc(hidden)] pub fn invalidate(&mut self) {
        self.valid = false;
        self.baseline_synced = false;
        self.has_duplicate_keys = false;
        self.slots.clear();
        self.prev_slots.clear();
        self.prev_index.clear();
        self.pending_deltas.clear();
        self.seen_keys.clear();
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        self.invalidate();
        crate::runtime::rest::shrink_clear(&mut self.slots, 32);
        crate::runtime::rest::shrink_clear(&mut self.prev_slots, 32);
        crate::runtime::rest::shrink_map(&mut self.prev_index, 32);
        crate::runtime::rest::shrink_clear(&mut self.pending_deltas, 32);
        crate::runtime::rest::shrink_set(&mut self.seen_keys, 32);
    }

    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.slots
            .capacity()
            .saturating_add(self.prev_slots.capacity())
            .saturating_mul(size_of::<RewindTargetSlot>())
            .saturating_add(
                self.prev_index
                    .capacity()
                    .saturating_mul(size_of::<(NodeId, u32)>() + 1),
            )
            .saturating_add(
                self.pending_deltas
                    .capacity()
                    .saturating_mul(size_of::<(u32, crate::rewind::Q)>()),
            )
            .saturating_add(
                self.seen_keys
                    .capacity()
                    .saturating_mul(size_of::<crate::rewind::StableKey>() + 1),
            )
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn is_baseline_synced(&self) -> bool {
        self.baseline_synced
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn slot_for_node(
        &self,
        id: NodeId,
    ) -> Option<(u32, crate::rewind::StableKey, u32, [u32; 4], u32, bool)> {
        self.slots.iter().find(|s| s.node_id == id).map(|s| {
            (s.node_idx, s.key, s.tape_slot, s.last_drawn_bits, s.last_opacity_bits, s.was_seen)
        })
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn rebuild_for_test(
        &mut self,
        tape_id: u64,
        nodes: &[Node],
        nodes_gen: u64,
        compaction_epoch: u64,
        tape_serial: u32,
        tape_delta_epoch: u64,
        tape_synced: bool,
        has_secure_nodes: bool,
        targets: &[usize],
        lookup_slot: impl Fn(crate::rewind::StableKey) -> Option<u32>,
    ) -> bool {
        self.rebuild(tape_id, RewindNodes::Slice(nodes), nodes_gen, compaction_epoch, tape_serial, tape_delta_epoch, tape_synced, has_secure_nodes, targets, &lookup_slot);
        self.baseline_synced
    }

    #[inline]
    fn matches(
        &self,
        tape_id: u64,
        nodes_ptr: usize,
        nodes_len: usize,
        nodes_gen: u64,
        compaction_epoch: u64,
    ) -> bool {
        self.valid
            && self.tape_id == tape_id
            && self.nodes_ptr == nodes_ptr
            && self.nodes_len == nodes_len
            && self.nodes_gen == nodes_gen
            && self.compaction_epoch == compaction_epoch
    }

    /// Rebuilds the sparse target cache for `targets`, carrying surviving slots in O(|targets|)
    /// by `(NodeId, path_fx_hash, path_len)` when `tape_id` and `compaction_epoch` match (with no
    /// secure nodes or prior duplicate keys) without cloning `NodePath` or recomputing
    /// `StableKey::for_path` / `Tape::lookup_slot`.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn rebuild(
        &mut self,
        tape_id: u64,
        nodes: RewindNodes<'_>,
        nodes_gen: u64,
        compaction_epoch: u64,
        tape_serial: u32,
        tape_delta_epoch: u64,
        tape_synced: bool,
        has_secure_nodes: bool,
        targets: &[usize],
        lookup_slot: &dyn Fn(crate::rewind::StableKey) -> Option<u32>,
    ) {
        let can_carry = self.valid
            && self.tape_id == tape_id
            && self.compaction_epoch == compaction_epoch
            && !has_secure_nodes
            && !self.has_duplicate_keys;
        let mut can_keep_baseline = can_carry
            && self.baseline_synced
            && tape_synced
            && self.synced_serial == tape_serial
            && self.synced_delta_epoch == tape_delta_epoch;

        self.prev_slots.clear();
        self.prev_index.clear();
        if can_carry {
            std::mem::swap(&mut self.prev_slots, &mut self.slots);
        } else {
            self.slots.clear();
        }
        self.slots.reserve(targets.len());
        self.seen_keys.clear();

        let prev_len = self.prev_slots.len();
        let mut cursor = 0usize;
        let mut index_built = false;
        let mut matched_count = 0usize;
        let mut seen_active = !can_carry;
        let mut has_dup = false;

        for &i in targets {
            let n = nodes.node(i);
            let node_id = n.id;
            let path_fx_hash = n.path.fx_hash();
            let path_len = n.path.as_str().len() as u32;

            let matched = if can_carry && node_id != NodeId(0) {
                while cursor < prev_len && self.prev_slots[cursor].node_idx == CONSUMED_SLOT {
                    cursor += 1;
                }
                let hit = cursor < prev_len && {
                    let c = &self.prev_slots[cursor];
                    c.node_id == node_id
                        && c.path_fx_hash == path_fx_hash
                        && c.path_len == path_len
                };
                if hit {
                    let pi = cursor;
                    cursor += 1;
                    Some(pi)
                } else {
                    if !index_built && cursor < prev_len {
                        index_built = true;
                        self.prev_index.reserve(prev_len - cursor);
                        for (pi, ps) in self.prev_slots.iter().enumerate().skip(cursor) {
                            if ps.node_idx != CONSUMED_SLOT && ps.node_id != NodeId(0) {
                                self.prev_index.insert(ps.node_id, pi as u32);
                            }
                        }
                    }
                    self.prev_index.get(&node_id).copied().and_then(|pi_u32| {
                        let pi = pi_u32 as usize;
                        let ps = &self.prev_slots[pi];
                        (ps.node_idx != CONSUMED_SLOT
                            && ps.node_id == node_id
                            && ps.path_fx_hash == path_fx_hash
                            && ps.path_len == path_len)
                            .then_some(pi)
                    })
                }
            } else {
                None
            };

            if let Some(pi) = matched {
                let mut slot = self.prev_slots[pi];
                self.prev_slots[pi].node_idx = CONSUMED_SLOT;
                slot.node_idx = i as u32;
                matched_count += 1;
                if seen_active && !has_dup && !self.seen_keys.insert(slot.key) {
                    has_dup = true;
                }
                self.slots.push(slot);
                #[cfg(any(test, feature = "test-helpers"))]
                {
                    self.carried_slots += 1;
                }
            } else {
                let key = crate::rewind::StableKey::for_path(n.path.as_str(), node_id.0);
                if !seen_active {
                    seen_active = true;
                    self.seen_keys.reserve(targets.len());
                    for s in &self.slots {
                        self.seen_keys.insert(s.key);
                    }
                }
                if !has_dup && !self.seen_keys.insert(key) {
                    has_dup = true;
                }
                let tape_slot = lookup_slot(key).unwrap_or(UNRESOLVED_SLOT);
                self.slots.push(RewindTargetSlot {
                    node_idx: i as u32,
                    tape_slot,
                    path_fx_hash,
                    path_len,
                    node_id,
                    key,
                    last_drawn_bits: [0; 4],
                    last_opacity_bits: 0,
                    was_seen: false,
                });
                #[cfg(any(test, feature = "test-helpers"))]
                {
                    self.lookup_slots += 1;
                }
            }
        }

        if can_keep_baseline
            && (has_dup
                || (matched_count < prev_len
                    && self
                        .prev_slots
                        .iter()
                        .any(|s| s.node_idx != CONSUMED_SLOT && s.was_seen)))
        {
            can_keep_baseline = false;
        }

        self.prev_slots.clear();
        self.prev_index.clear();
        self.seen_keys.clear();
        self.valid = true;
        self.tape_id = tape_id;
        self.nodes_ptr = nodes.ptr();
        self.nodes_len = nodes.len();
        self.nodes_gen = nodes_gen;
        self.compaction_epoch = compaction_epoch;
        self.baseline_synced = can_keep_baseline;
        self.has_duplicate_keys = has_dup;
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.rebuilds += 1;
        }
    }
}

#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
impl tracks::MotionState {
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn rewind_cache_stats(&self) -> (u64, u64, u64, u64) {
        let c = self.rewind_cache.borrow();
        (c.hits, c.rebuilds, c.unchanged_fast_frames, c.delta_fast_frames)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn rewind_cache_carry_stats(&self) -> (u64, u64) {
        let c = self.rewind_cache.borrow();
        (c.carried_slots, c.lookup_slots)
    }

    #[inline] #[doc(hidden)] pub fn record_rewind(&self, clock: f64, viewport: (f32, f32), nodes: &[Node], paint: &paint_state::PaintState) {
        if self.rewind.is_some() { self.record_rewind_cold(clock, viewport, RewindNodes::Slice(nodes), paint); }
    }
    #[inline] #[doc(hidden)] pub fn record_rewind_tree(&self, clock: f64, viewport: (f32, f32), tree: &types::TreeState, paint: &paint_state::PaintState) {
        if self.rewind.is_some() { self.record_rewind_cold(clock, viewport, RewindNodes::Tree(tree), paint); }
    }

    #[inline(always)]
    fn rewind_spatial_scale(paint: &paint_state::PaintState, viewport: (f32, f32)) -> f32 {
        if let Some(st) = paint.spatial.pure_scroll_stamp && st.scale > 0.0 && st.scale.is_finite() { return st.scale; }
        let vp = paint.spatial.frame_vp;
        let s = if viewport.0 > 0.0 && vp[2] > 0.0 { vp[2] / viewport.0 } else if viewport.1 > 0.0 && vp[3] > 0.0 { vp[3] / viewport.1 } else { 1.0 };
        if s > 0.0 && s.is_finite() { s } else { 1.0 }
    }

    #[cold]
    #[inline(never)]
    fn record_rewind_cold(
        &self,
        clock: f64,
        viewport: (f32, f32),
        nodes: RewindNodes<'_>,
        paint: &paint_state::PaintState,
    ) {
        let Some(rewind) = &self.rewind else { return };
        let mut tape = rewind.lock();
        if tape.is_paused() {
            return;
        }
        let writer_id = self.rewind_writer_id();
        if paint.drawn.len() == nodes.len() && paint.inh_scratch.len() == nodes.len() {
            let scale = if paint.spatial.is_active() { Self::rewind_spatial_scale(paint, viewport) } else { 1.0 };
            if !self.has_secure_nodes {
                if let Some((lists, nodes_gen)) = nodes.fresh_lists() {
                    let mut cache_guard = self.rewind_cache.borrow_mut();
                    let cache = &mut *cache_guard;
                    let (epoch, tape_id, nodes_ptr, nodes_len) = (tape.sync_compaction_epoch(), tape.tape_id(), nodes.ptr(), nodes.len());
                    let tape_synced = tape.can_record_unchanged(writer_id, viewport);
                    if !cache.matches(tape_id, nodes_ptr, nodes_len, nodes_gen, epoch) {
                        cache.rebuild(tape_id, nodes, nodes_gen, epoch, tape.serial(), tape.delta_epoch(), tape_synced, false, nodes.rewind_targets(&lists), &|key| tape.lookup_slot(key));
                    } else {
                        #[cfg(any(test, feature = "test-helpers"))]
                        {
                            cache.hits += 1;
                        }
                    }

                    if cache.baseline_synced
                        && cache.synced_serial == tape.serial()
                        && cache.synced_delta_epoch == tape.delta_epoch()
                        && !cache.has_duplicate_keys
                        && tape.can_record_unchanged(writer_id, viewport)
                    {
                        cache.pending_deltas.clear();
                        let mut need_full = false;
                        for slot in &mut cache.slots {
                            let i = slot.node_idx as usize;
                            let seen_now = paint.was_seen(i, true);
                            if seen_now != slot.was_seen {
                                need_full = true;
                                break;
                            }
                            if !seen_now {
                                continue;
                            }
                            let drawn = crate::runtime::elements::spatial_offset_xywh_from(paint, scale, i, paint.drawn[i]);
                            let opacity = paint.inh_scratch[i].opacity;
                            let drawn_bits = drawn.map(f32::to_bits);
                            let opacity_bits = opacity.to_bits();
                            if drawn_bits == slot.last_drawn_bits
                                && opacity_bits == slot.last_opacity_bits
                            {
                                continue;
                            }
                            let id = slot.tape_slot;
                            if !tape.is_present_slot_for_key(id, slot.key) {
                                need_full = true;
                                break;
                            }
                            let q = crate::rewind::quantize(drawn, opacity);
                            slot.last_drawn_bits = drawn_bits;
                            slot.last_opacity_bits = opacity_bits;
                            if q != tape.last_q(id) {
                                cache.pending_deltas.push((id, q));
                            }
                        }
                        if !need_full {
                            let is_unchanged = cache.pending_deltas.is_empty();
                            let recorded = if is_unchanged {
                                tape.record_unchanged(writer_id, clock, viewport)
                            } else {
                                tape.record_slot_q_deltas(
                                    writer_id,
                                    clock,
                                    viewport,
                                    &cache.pending_deltas,
                                )
                            };
                            cache.pending_deltas.clear();
                            let epoch_after = tape.sync_compaction_epoch();
                            if recorded && epoch_after == epoch {
                                #[cfg(any(test, feature = "test-helpers"))]
                                if is_unchanged {
                                    cache.unchanged_fast_frames += 1;
                                } else {
                                    cache.delta_fast_frames += 1;
                                }
                                return;
                            }
                            cache.invalidate();
                            if recorded {
                                return;
                            }
                        } else {
                            cache.pending_deltas.clear();
                        }
                    }

                    let epoch_before = tape.sync_compaction_epoch();
                    if !cache.matches(tape_id, nodes_ptr, nodes_len, nodes_gen, epoch_before) {
                        cache.rebuild(tape_id, nodes, nodes_gen, epoch_before, tape.serial(), tape.delta_epoch(), false, false, nodes.rewind_targets(&lists), &|key| tape.lookup_slot(key));
                    }
                    tape.begin(clock, viewport);
                    for slot in &mut cache.slots {
                        let i = slot.node_idx as usize;
                        let seen_now = paint.was_seen(i, true);
                        slot.was_seen = seen_now;
                        if !seen_now {
                            continue;
                        }
                        let drawn = crate::runtime::elements::spatial_offset_xywh_from(paint, scale, i, paint.drawn[i]);
                        let opacity = paint.inh_scratch[i].opacity;
                        slot.last_drawn_bits = drawn.map(f32::to_bits);
                        slot.last_opacity_bits = opacity.to_bits();
                        let q = crate::rewind::quantize(drawn, opacity);
                        let n = nodes.node(i);
                        slot.tape_slot = tape.sample_cached_slot(
                            slot.tape_slot,
                            slot.key,
                            q,
                            false,
                            n.trace_name,
                            || n.key.as_deref().unwrap_or(n.path.as_str()),
                        );
                    }
                    tape.end_for(writer_id);
                    let epoch_after = tape.sync_compaction_epoch();
                    if epoch_after == epoch_before && tape.can_record_unchanged(writer_id, viewport)
                    {
                        cache.baseline_synced = true;
                        cache.synced_serial = tape.serial();
                        cache.synced_delta_epoch = tape.delta_epoch();
                    } else if epoch_after != epoch_before {
                        cache.invalidate();
                    } else {
                        cache.baseline_synced = false;
                    }
                    return;
                }
                self.rewind_cache.borrow_mut().invalidate();
                tape.begin(clock, viewport);
                nodes.for_each(|i, n| {
                    if (n.key.is_none() && n.trace_name.is_none()) || !paint.was_seen(i, true) { return; }
                    let key = crate::rewind::StableKey::for_path(n.path.as_str(), n.id.0);
                    let drawn = crate::runtime::elements::spatial_offset_xywh_from(paint, scale, i, paint.drawn[i]);
                    let q = crate::rewind::quantize(drawn, paint.inh_scratch[i].opacity);
                    tape.sample_tagged_str(key, q, false, n.trace_name, || n.key.as_deref().unwrap_or(n.path.as_str()));
                });
                tape.end_for(writer_id);
                return;
            }
            self.rewind_cache.borrow_mut().invalidate();
            tape.begin(clock, viewport);
            nodes.for_each(|i, n| {
                let secure = n.in_secure() || n.is_secure();
                if (n.key.is_none() && n.trace_name.is_none()) || !paint.was_seen(i, true) {
                    if secure { tape.scrub_key_name(crate::rewind::StableKey::for_path(n.path.as_str(), n.id.0)); }
                    return;
                }
                let key = crate::rewind::StableKey::for_path(n.path.as_str(), n.id.0);
                let drawn = crate::runtime::elements::spatial_offset_xywh_from(paint, scale, i, paint.drawn[i]);
                let q = crate::rewind::quantize(drawn, paint.inh_scratch[i].opacity);
                tape.sample_tagged_str(key, q, secure, n.trace_name, || n.key.as_deref().unwrap_or(n.path.as_str()));
            });
            tape.end_for(writer_id);
            return;
        }
        self.rewind_cache.borrow_mut().invalidate();
        tape.begin(clock, viewport);
        tape.end_for(writer_id);
    }

    /// Whether the attached `Rewind` tape (if any) can append an unchanged frame for this
    /// window's writer ID and viewport without running a full sample pass.
    #[inline]
    #[doc(hidden)] pub fn rewind_can_record_unchanged(&self, viewport: (f32, f32)) -> bool {
        self.rewind
            .as_ref()
            .is_none_or(|r| r.can_record_unchanged(self.rewind_writer_id(), viewport))
    }

    /// Records an unchanged frame in O(1) when the attached `Rewind` tape is already synced,
    /// falling back to a full sample pass if another handle resumed or reset it concurrently.
    #[inline] #[doc(hidden)] pub fn record_rewind_unchanged(&self, clock: f64, viewport: (f32, f32), nodes: &[Node], paint: &paint_state::PaintState) {
        self.record_rewind_unchanged_with(clock, viewport, RewindNodes::Slice(nodes), paint);
    }
    #[inline] #[doc(hidden)] pub fn record_rewind_unchanged_tree(&self, clock: f64, viewport: (f32, f32), tree: &types::TreeState, paint: &paint_state::PaintState) {
        self.record_rewind_unchanged_with(clock, viewport, RewindNodes::Tree(tree), paint);
    }
    #[inline] fn record_rewind_unchanged_with(&self, clock: f64, viewport: (f32, f32), nodes: RewindNodes<'_>, paint: &paint_state::PaintState) {
        let Some(rewind) = &self.rewind else { return };
        if !rewind.record_unchanged(self.rewind_writer_id(), clock, viewport) { self.record_rewind_cold(clock, viewport, nodes, paint); }
    }

    /// Records an incremental O(changed_nodes * log K) frame for `changed_nodes` (node indices in
    /// ascending preorder order), reusing `deltas` to avoid per-frame allocations when the attached
    /// `Rewind` tape is synced and every target has a unique `StableKey`, falling back to a full
    /// sample pass if another handle resumed, reset, desynced it, or if duplicate keys exist.
    #[doc(hidden)] pub fn record_rewind_slot_deltas(&self, clock: f64, viewport: (f32, f32), nodes: &[Node], paint: &paint_state::PaintState, changed_nodes: &[usize], deltas: &mut Vec<(u64, crate::rewind::Q, bool)>) {
        self.record_rewind_slot_deltas_with(clock, viewport, RewindNodes::Slice(nodes), paint, changed_nodes, deltas);
    }
    /// `TreeState` counterpart of [`Self::record_rewind_slot_deltas`].
    #[doc(hidden)] pub fn record_rewind_slot_deltas_tree(&self, clock: f64, viewport: (f32, f32), tree: &types::TreeState, paint: &paint_state::PaintState, changed_nodes: &[usize], deltas: &mut Vec<(u64, crate::rewind::Q, bool)>) {
        self.record_rewind_slot_deltas_with(clock, viewport, RewindNodes::Tree(tree), paint, changed_nodes, deltas);
    }
    fn record_rewind_slot_deltas_with(&self, clock: f64, viewport: (f32, f32), nodes: RewindNodes<'_>, paint: &paint_state::PaintState, changed_nodes: &[usize], deltas: &mut Vec<(u64, crate::rewind::Q, bool)>) {
        let Some(rewind) = &self.rewind else { return };
        if changed_nodes.is_empty() {
            self.record_rewind_unchanged_with(clock, viewport, nodes, paint);
            return;
        }
        if paint.drawn.len() == nodes.len()
            && paint.inh_scratch.len() == nodes.len()
            && let Some((lists, nodes_gen)) = nodes.fresh_lists()
        {
            let mut tape = rewind.lock();
            if tape.is_paused() { return; }
            let writer_id = self.rewind_writer_id();
            if tape.can_record_unchanged(writer_id, viewport) {
                let (epoch, tape_id) = (tape.sync_compaction_epoch(), tape.tape_id());
                let mut cache_guard = self.rewind_cache.borrow_mut();
                let cache = &mut *cache_guard;
                if !cache.matches(tape_id, nodes.ptr(), nodes.len(), nodes_gen, epoch) {
                    cache.rebuild(tape_id, nodes, nodes_gen, epoch, tape.serial(), tape.delta_epoch(), true, self.has_secure_nodes, nodes.rewind_targets(&lists), &|key| tape.lookup_slot(key));
                }
                // Duplicate StableKeys follow first-sample-wins semantics in `Tape::record_sample`:
                // a changing second duplicate must never overwrite the first duplicate's slot.
                if !cache.has_duplicate_keys {
                    deltas.clear();
                    let has_secure = self.has_secure_nodes;
                    let mut all_known = true;
                    for &i in changed_nodes {
                        let n = nodes.node(i);
                        if (n.key.is_none() && n.trace_name.is_none()) || !paint.was_seen(i, true) {
                            continue;
                        }
                        let slot_id = u32::try_from(i)
                            .ok()
                            .and_then(|idx_u32| {
                                cache
                                    .slots
                                    .binary_search_by_key(&idx_u32, |s| s.node_idx)
                                    .ok()
                            })
                            .and_then(|pos| {
                                let slot = cache.slots[pos];
                                tape.is_present_slot_for_key(slot.tape_slot, slot.key)
                                    .then_some(slot.tape_slot)
                            })
                            .or_else(|| {
                                let key =
                                    crate::rewind::StableKey::for_path(n.path.as_str(), n.id.0);
                                tape.lookup_present_slot(key)
                            });
                        let Some(slot_id) = slot_id else {
                            all_known = false;
                            break;
                        };
                        let slot_u64 = u64::from(slot_id);
                        if deltas.iter().any(|&(id, _, _)| id == slot_u64) {
                            all_known = false;
                            break;
                        }
                        let scale = if paint.spatial.is_active() { Self::rewind_spatial_scale(paint, viewport) } else { 1.0 };
                        let drawn = crate::runtime::elements::spatial_offset_xywh_from(paint, scale, i, paint.drawn[i]);
                        let q = crate::rewind::quantize(drawn, paint.inh_scratch[i].opacity);
                        let secure = has_secure && (n.in_secure() || n.is_secure());
                        deltas.push((slot_u64, q, secure));
                    }
                    drop(cache_guard);
                    if all_known
                        && tape.record_resolved_slot_deltas(writer_id, clock, viewport, deltas)
                    {
                        return;
                    }
                } else {
                    drop(cache_guard);
                }
            }
            drop(tape);
        }
        self.record_rewind_cold(clock, viewport, nodes, paint);
    }

    /// The recorder attached with `Tx::record_rewind`, if any.
    #[inline]
    #[doc(hidden)] pub fn rewind(&self) -> Option<&crate::rewind::Rewind> {
        self.rewind.as_ref()
    }

    #[inline]
    #[doc(hidden)] pub fn has_rewind(&self) -> bool {
        self.rewind.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn rewind_recording(&self) -> bool {
        self.rewind.as_ref().is_some_and(|r| !r.is_paused())
    }

    #[inline]
    #[doc(hidden)] pub fn mark_rewind_needs_resync(&self) {
        if let Some(rewind) = &self.rewind {
            rewind.mark_needs_resync();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn rest_rewind(&self) {
        if let Some(rewind) = &self.rewind {
            rewind.rest();
        }
    }
}

#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))))]
impl tracks::MotionState {
    #[inline(always)] #[doc(hidden)] pub fn record_rewind(&self, _clock: f64, _viewport: (f32, f32), _nodes: &[Node], _paint: &paint_state::PaintState) {}
    #[inline(always)] #[doc(hidden)] pub fn record_rewind_tree(&self, _clock: f64, _viewport: (f32, f32), _tree: &types::TreeState, _paint: &paint_state::PaintState) {}
    #[inline(always)] #[doc(hidden)] pub fn rewind_can_record_unchanged(&self, _viewport: (f32, f32)) -> bool { true }
    #[inline(always)] #[doc(hidden)] pub fn record_rewind_unchanged(&self, _clock: f64, _viewport: (f32, f32), _nodes: &[Node], _paint: &paint_state::PaintState) {}
    #[inline(always)] #[doc(hidden)] pub fn record_rewind_unchanged_tree(&self, _clock: f64, _viewport: (f32, f32), _tree: &types::TreeState, _paint: &paint_state::PaintState) {}

    #[inline(always)]
    #[doc(hidden)] pub fn has_rewind(&self) -> bool {
        false
    }

    #[inline(always)]
    #[doc(hidden)] pub fn rewind_recording(&self) -> bool {
        false
    }

    #[inline(always)]
    #[doc(hidden)] pub fn mark_rewind_needs_resync(&self) {}

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    #[doc(hidden)] pub fn rest_rewind(&self) {}
}
