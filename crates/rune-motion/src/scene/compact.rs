//! Rest-time and loop-safe compaction of dormant scene node slots, interned transitions,
//! presence slabs, cold tracks, animation-store tracks/lanes, and scratch buffers, plus heap
//! byte estimation.

use super::storage::{
    HOT_PROPS, HOT_TRACK_MASK, PresentedExtra, cold_track_key, split_cold_track_key,
};
use super::{
    Anim, Animatable, Color, FxMap, Handover, NONE, Node, NodeId, Path, Presented, PropId, Rect,
    Rest, Reveal, Scene, SceneIndex, SlotRef, TrackId, Vec2, decode_slot, encode_resting, lanes,
    prop,
};

const IDLE_OUT_CAP: usize = 256;

fn shrink_vec<T>(v: &mut Vec<T>, floor: usize) {
    let cap = (v.len().saturating_mul(2)).max(floor);
    if v.capacity() > cap {
        v.shrink_to(cap);
    }
}

fn shrink_map<K: Eq + core::hash::Hash, V>(m: &mut FxMap<K, V>, floor: usize) {
    if m.is_empty() {
        if m.capacity() > 0 {
            *m = FxMap::default();
        }
        return;
    }
    let target = (m.len().saturating_mul(2)).max(floor);
    if m.capacity() > target.saturating_mul(2) {
        m.shrink_to(target);
    }
}

fn remap_slot_map<V>(map: &mut FxMap<u32, V>, remap: &[u32]) {
    if map.is_empty() {
        return;
    }
    let mut next = FxMap::with_capacity_and_hasher(map.len(), Default::default());
    for (old_slot, val) in map.drain() {
        let mapped = remap.get(old_slot as usize).copied().unwrap_or(NONE);
        if mapped != NONE {
            next.insert(mapped, val);
        }
    }
    *map = next;
}

impl Scene {
    /// Compacts dead node slots, interned transitions, presence slabs, settled at-base built-in
    /// tracks, animation-store lanes/tracks, and scratch buffers to match live nodes.
    ///
    /// Safe while animations are running (for example during a continuous streaming sheen loop):
    /// dead `Scene::nodes` slots, `PresenceSlab`, and sparse `AnimationStore` lane/extra/pending
    /// slabs compact without invalidating external `TrackId` handles or bumping
    /// [`Scene::mutation_gen`]. Full `AnimationStore` track-slot compaction runs once idle.
    /// Unread entries in [`Self::changed`] and [`Self::paint_changed`] are always preserved; when
    /// idle and empty, their capacity shrinks down to at most 256 entries. Idempotent: a second
    /// call allocates and moves nothing.
    pub fn shrink_to_live(&mut self) {
        let total_live = self.index.len();
        let active_live = self.materialized_len();
        let node_floor = if self.nodes.len() > active_live {
            active_live.saturating_add(active_live / 2).max(64)
        } else {
            active_live.saturating_mul(2).max(64)
        };

        // 1. Always safe even during active loops: trim overshot transient and side buffers
        //    without ever erasing unread `out`/`paint_changed` entries.
        let out_floor = active_live.clamp(16, IDLE_OUT_CAP);
        if !self.store.is_animating_any() {
            let out_target = self.out.len().max(out_floor);
            if self.out.capacity() > out_target {
                self.out.shrink_to(out_target);
            }
            let ids_target = self.changed_ids.len().max(out_floor);
            if self.changed_ids.capacity() > ids_target {
                self.changed_ids.shrink_to(ids_target);
            }
            let paint_target = self.paint_changed.len().max(out_floor);
            if self.paint_changed.capacity() > paint_target {
                self.paint_changed.shrink_to(paint_target);
            }
            let orig_target = self.origin_moved.len().max(out_floor);
            if self.origin_moved.capacity() > orig_target {
                self.origin_moved.shrink_to(orig_target);
            }
        } else {
            shrink_vec(&mut self.out, out_floor);
            shrink_vec(&mut self.changed_ids, out_floor);
            shrink_vec(&mut self.paint_changed, out_floor);
            shrink_vec(&mut self.origin_moved, 0);
        }
        shrink_vec(&mut self.late, 16);
        shrink_vec(&mut self.exiting, 16);
        self.exited.shrink();
        shrink_vec(&mut self.to_remove, 16);
        shrink_vec(&mut self.travelling, 16);
        shrink_vec(&mut self.intents, 16);
        shrink_vec(&mut self.handovers, 16);
        shrink_map(&mut self.transition_motion, 16);
        shrink_map(&mut self.transition_opacity_motion, 16);

        // 2. Compact dead `Scene::nodes` / `rests` slots when sparse. `AnimationStore` holds
        //    `NodeId`s and track indices (never scene slot indices), so active animations stay
        //    intact while slot links, `order`, `dirty_slots`, `to_remove`, `travelling`, `paths`,
        //    `reveals`, `anchors`, `ride_verticals`, `cold_tracks`, and `presented_extras` remap.
        let nodes_sparse = self.nodes.capacity() > node_floor
            || self.rests.capacity() > node_floor
            || self.node_births.capacity() > node_floor
            || self.free.capacity() > 64
            || self.order.capacity() > node_floor
            || self.order_pos.capacity() > node_floor
            || self.dirty_slots.capacity() > node_floor;

        if nodes_sparse {
            let old_len = self.nodes.len();
            let mut remap = vec![NONE; old_len];
            let mut new_nodes = Vec::with_capacity(active_live);
            let mut new_rests = Vec::with_capacity(active_live);
            let mut new_births = Vec::with_capacity(active_live);
            for (old_idx, ((node, rest), birth)) in
                self.nodes.drain(..).zip(self.rests.drain(..)).zip(self.node_births.drain(..)).enumerate()
            {
                if !node.is_alive() {
                    continue;
                }
                let new_idx = new_nodes.len() as u32;
                remap[old_idx] = new_idx;
                new_nodes.push(node);
                new_rests.push(rest);
                new_births.push(birth);
            }
            let map_slot = |slot: u32| -> u32 {
                if slot == NONE { NONE } else { remap[slot as usize] }
            };
            let dense_cap = SceneIndex::dense_cap_for(total_live);
            let mut max_dense_plus_one = 0usize;
            let mut sparse_count = 0usize;
            for node in &new_nodes {
                match usize::try_from(node.id.0) {
                    Ok(idx) if idx < dense_cap => max_dense_plus_one = max_dense_plus_one.max(idx + 1),
                    _ => sparse_count += 1,
                }
            }
            for rn in &self.resting.nodes {
                if rn.is_alive() {
                    match usize::try_from(rn.id.0) {
                        Ok(idx) if idx < dense_cap => max_dense_plus_one = max_dense_plus_one.max(idx + 1),
                        _ => sparse_count += 1,
                    }
                }
            }
            let mut new_index = SceneIndex::with_exact_parts(max_dense_plus_one, sparse_count);
            for (i, node) in new_nodes.iter_mut().enumerate() {
                node.parent = map_slot(node.parent);
                node.first_child = map_slot(node.first_child);
                node.last_child = map_slot(node.last_child);
                node.next_sibling = map_slot(node.next_sibling);
                node.prev_sibling = map_slot(node.prev_sibling);
                new_index.insert(node.id.0, i as u32);
            }
            for (ri, rn) in self.resting.nodes.iter().enumerate() {
                if rn.is_alive() {
                    new_index.insert(rn.id.0, encode_resting(ri));
                }
            }
            self.root_head = map_slot(self.root_head);
            self.root_tail = map_slot(self.root_tail);
            self.nodes = new_nodes;
            self.rests = new_rests;
            self.node_births = new_births;
            self.index = new_index;
            self.free = Vec::new();
            self.remap_active_external_slots(&remap);
            self.remap_resting_active_parents(&remap);
            let dense_floor = active_live.max(16);
            if self.order_dirty {
                self.order.clear();
                if self.order.capacity() > node_floor {
                    self.order.shrink_to(dense_floor);
                }
                self.order_pos.clear();
                if self.order_pos.capacity() > node_floor {
                    self.order_pos.shrink_to(dense_floor);
                }
            } else {
                // Keep `order` and `order_pos` valid after active compaction so immediate readers
                // such as `Scene::sampling_error` observe every surviving node.
                self.order.retain_mut(|slot| {
                    let mapped = map_slot(*slot);
                    *slot = mapped;
                    mapped != NONE
                });
                if self.order.capacity() > node_floor {
                    self.order.shrink_to(self.order.len().max(dense_floor));
                }
                self.order_pos.clear();
                if self.order_pos.capacity() > node_floor {
                    self.order_pos.shrink_to(dense_floor);
                }
                self.order_pos.resize(self.nodes.len(), NONE);
                for (pos, &slot) in self.order.iter().enumerate() {
                    self.order_pos[slot as usize] = pos as u32;
                }
            }
            self.dirty_slots.retain_mut(|slot| {
                let mapped = map_slot(*slot);
                *slot = mapped;
                mapped != NONE
            });
            if self.dirty_slots.capacity() > node_floor {
                self.dirty_slots.shrink_to(self.dirty_slots.len().max(dense_floor));
            }
            self.to_remove.retain_mut(|slot| {
                let mapped = map_slot(*slot);
                *slot = mapped;
                mapped != NONE
            });
            shrink_vec(&mut self.to_remove, 16);
            self.travelling.retain_mut(|slot| {
                let mapped = map_slot(*slot);
                *slot = mapped;
                mapped != NONE
            });
            shrink_vec(&mut self.travelling, 16);
            remap_slot_map(&mut self.paths, &remap);
            remap_slot_map(&mut self.reveals, &remap);
            remap_slot_map(&mut self.anchors, &remap);
            remap_slot_map(&mut self.ride_verticals, &remap);
            if !self.cold_tracks.is_empty() {
                let mut new_cold = FxMap::with_capacity_and_hasher(self.cold_tracks.len(), Default::default());
                for (old_key, tid) in self.cold_tracks.drain() {
                    let (old_slot, prop_id) = split_cold_track_key(old_key);
                    let mapped = map_slot(old_slot);
                    if mapped != NONE {
                        new_cold.insert(cold_track_key(mapped, prop_id), tid);
                    }
                }
                self.cold_tracks = new_cold;
            }
            remap_slot_map(&mut self.presented_extras, &remap);
        }
        shrink_map(&mut self.paths, 16);
        shrink_map(&mut self.reveals, 16);
        shrink_map(&mut self.anchors, 16);
        shrink_map(&mut self.ride_verticals, 16);
        shrink_map(&mut self.presented_extras, 16);

        // 2b. Compact lazy resting storage, trim sparse resting buffers, and shrink the hybrid
        //     node index (demoting any surviving high dense keys above dense_cap into sparse).
        self.compact_resting();
        self.index.shrink_to_live();
        self.shrink_external_slots();

        // 3. Compact interned transitions, base visuals, and dense active presence slab.
        self.transitions.compact_with_resting(&mut self.nodes, &mut self.resting.nodes);
        self.visuals.compact_with_resting(&mut self.nodes, &mut self.resting.nodes);
        self.presences.compact(&mut self.nodes);

        // 4. Drop any cached track handles (`hot_tracks`, `cold_tracks`, `presence_opacity_tracks`)
        //    invalidated directly via `Scene::store_mut()` (removed, generation-reused, or
        //    reassigned to another `(node, prop)` owner, e.g. after replacing the store) before
        //    retirement and store/slab compaction so stale handles never pin slots, retire a
        //    different track, or get re-stamped onto a new occupant during remap.
        self.prune_stale_cached_tracks();

        // 4b. Retire settled built-in tracks that have returned to each resting `Present` node's
        //     base value (when no live `set_touched` updates are pending) so the store compaction
        //     pass immediately below can reclaim their lane/track storage.
        if !self.store.has_live_pending_sets() {
            self.retire_settled_base_tracks();
        }

        // 5. Compact animation-store lanes/extra/pending/clocks while active or while external
        //    (`!scene_owned`) tracks are live (preserving their `TrackId`s), or full track+lane
        //    arrays once idle with only scene-owned tracks; otherwise trim transient buffers.
        if let Some(track_remap) = self.store.compact_with_remap() {
            for node in &mut self.nodes {
                if !node.is_alive() || node.hot_slot == NONE {
                    continue;
                }
                let hot_slot = node.hot_slot;
                for (h, slot) in self.hot_tracks.slot_mut(hot_slot).iter_mut().enumerate() {
                    if let Some(id) = slot {
                        if let Some(&new_idx) = track_remap.get(id.index_usize()) && new_idx != NONE {
                            *id = self.store.id_of(new_idx as usize);
                        } else {
                            *slot = None;
                            node.track_mask &= !(1u16 << HOT_PROPS[h].0);
                        }
                    }
                }
                if (node.track_mask & HOT_TRACK_MASK) == 0 {
                    self.hot_tracks.free(hot_slot);
                    node.hot_slot = NONE;
                }
            }
            if !self.cold_tracks.is_empty() {
                let nodes = &mut self.nodes;
                self.cold_tracks.retain(|&key, id| {
                    if let Some(&new_idx) = track_remap.get(id.index_usize()) && new_idx != NONE {
                        *id = self.store.id_of(new_idx as usize);
                        true
                    } else {
                        let (slot, prop_id) = split_cold_track_key(key);
                        if let Some(node) = nodes.get_mut(slot as usize) {
                            node.track_mask &= !(1u16 << prop_id.0);
                        }
                        false
                    }
                });
            }
            if !self.presence_opacity_tracks.is_empty() {
                self.presence_opacity_tracks.retain(|_, id| {
                    if let Some(&new_idx) = track_remap.get(id.index_usize()) && new_idx != NONE {
                        *id = self.store.id_of(new_idx as usize);
                        true
                    } else {
                        false
                    }
                });
            }
        } else {
            self.store.shrink_transient();
        }
        // Compact hot-track slab after base-track retirement and track-store compaction so newly
        // freed slots reclaim on the first `shrink_to_live()` call (even while animations run).
        self.hot_tracks.compact(&mut self.nodes);
        shrink_map(&mut self.cold_tracks, 16);
        shrink_map(&mut self.presence_opacity_tracks, 16);
    }

    /// Base lane values matching [`Scene::base`] for built-in properties that can be retired once
    /// settled on a resting `Present` node without an active travel path. Returns `None` for
    /// properties without a node-stored base (`SCROLL`, `TRAVEL`) or when `Rect`/`Color` lane
    /// round-trip would differ by any bit from `n.frame`/base fill.
    fn base_lanes(&self, i: usize, p: PropId) -> Option<([f32; 4], usize)> {
        let n = &self.nodes[i];
        match p {
            x if x == prop::OPACITY.id => Some(([n.opacity, 0.0, 0.0, 0.0], 1)),
            x if x == prop::FRAME.id => {
                let e = n.frame.edges();
                let roundtrip = Rect::read_lanes(&e);
                if roundtrip.x.to_bits() == n.frame.x.to_bits()
                    && roundtrip.y.to_bits() == n.frame.y.to_bits()
                    && roundtrip.w.to_bits() == n.frame.w.to_bits()
                    && roundtrip.h.to_bits() == n.frame.h.to_bits()
                {
                    Some((e, 4))
                } else {
                    None
                }
            }
            x if x == prop::OFFSET.id => Some(([0.0; 4], 2)),
            x if x == prop::SCALE.id => Some(([1.0, 0.0, 0.0, 0.0], 1)),
            x if x == prop::ROTATION.id => Some(([0.0; 4], 1)),
            x if x == prop::BLUR.id => Some(([0.0; 4], 1)),
            x if x == prop::RADIUS.id => Some((self.node_visual(i).0.0, 4)),
            x if x == prop::FILL.id => {
                let fill = self.node_visual(i).1;
                let l = lanes(&fill);
                let fill_lanes = [l[0], l[1], l[2], l[3]];
                let roundtrip = Color::read_lanes(&fill_lanes);
                if roundtrip.r.to_bits() == fill.r.to_bits()
                    && roundtrip.g.to_bits() == fill.g.to_bits()
                    && roundtrip.b.to_bits() == fill.b.to_bits()
                    && roundtrip.a.to_bits() == fill.a.to_bits()
                {
                    Some((fill_lanes, 4))
                } else {
                    None
                }
            }
            x if x == prop::MASK.id => Some(([0.0; 4], 4)),
            x if x == prop::PRESENCE.id || x == prop::PRESENCE_OPACITY.id => Some(([1.0, 0.0, 0.0, 0.0], 1)),
            _ => None,
        }
    }

    fn prune_stale_cached_tracks(&mut self) {
        if self.hot_tracks.live_len() != 0 {
            for i in 0..self.nodes.len() {
                if !self.nodes[i].is_alive() || self.nodes[i].hot_slot == NONE {
                    continue;
                }
                let node_id = self.nodes[i].id;
                let hot_slot = self.nodes[i].hot_slot;
                for (h, slot) in self.hot_tracks.slot_mut(hot_slot).iter_mut().enumerate() {
                    let prop_id = HOT_PROPS[h];
                    if let Some(id) = *slot
                        && self.store.owner(id) != Some((node_id, prop_id))
                    {
                        *slot = None;
                        self.nodes[i].track_mask &= !(1u16 << prop_id.0);
                        Self::push_changed(&mut self.nodes, &mut self.dirty_slots, self.dirty_all, i, prop_id);
                    }
                }
                if (self.nodes[i].track_mask & HOT_TRACK_MASK) == 0 {
                    self.hot_tracks.free(hot_slot);
                    self.nodes[i].hot_slot = NONE;
                }
            }
        }
        if !self.cold_tracks.is_empty() {
            let store = &self.store;
            let nodes = &mut self.nodes;
            let dirty_slots = &mut self.dirty_slots;
            let dirty_all = self.dirty_all;
            self.cold_tracks.retain(|&key, id| {
                let (slot, prop_id) = split_cold_track_key(key);
                let i = slot as usize;
                let Some(node) = nodes.get_mut(i) else {
                    return false;
                };
                if node.is_alive() && store.owner(*id) == Some((node.id, prop_id)) {
                    true
                } else {
                    node.track_mask &= !(1u16 << prop_id.0);
                    Self::push_changed(nodes, dirty_slots, dirty_all, i, prop_id);
                    false
                }
            });
        }
        if !self.presence_opacity_tracks.is_empty() {
            let store = &self.store;
            let index = &self.index;
            let nodes = &mut self.nodes;
            let dirty_slots = &mut self.dirty_slots;
            let dirty_all = self.dirty_all;
            self.presence_opacity_tracks.retain(|&node_key, id| {
                if store.owner(*id) == Some((NodeId(node_key), prop::PRESENCE_OPACITY.id)) {
                    true
                } else {
                    if let Some(SlotRef::Active(i)) = index.get(&node_key).copied().and_then(decode_slot) {
                        Self::push_changed(nodes, dirty_slots, dirty_all, i, prop::PRESENCE_OPACITY.id);
                    }
                    false
                }
            });
        }
    }

    fn retire_settled_base_tracks(&mut self) {
        for i in 0..self.nodes.len() {
            if !self.nodes[i].is_alive() || self.nodes[i].has_path() || !self.presence_resting(i) {
                continue;
            }
            let mut mask = self.nodes[i].track_mask;
            while mask != 0 {
                let k = mask.trailing_zeros() as u16;
                mask &= mask - 1;
                let prop_id = PropId(k);
                let Some(tid) = self.node_track(i, prop_id) else {
                    self.nodes[i].track_mask &= !(1u16 << k);
                    if (self.nodes[i].track_mask & HOT_TRACK_MASK) == 0 && self.nodes[i].hot_slot != NONE {
                        let slot = self.nodes[i].hot_slot;
                        self.hot_tracks.free(slot);
                        self.nodes[i].hot_slot = NONE;
                    }
                    continue;
                };
                let Some((base, len)) = self.base_lanes(i, prop_id) else {
                    continue;
                };
                if self.store.is_scene_owned(tid) && self.store.is_track_at_rest_on_bits(tid, &base[..len]) {
                    self.store.remove_track_id(tid);
                    self.clear_node_track(i, prop_id);
                }
            }
            if !self.presence_opacity_tracks.is_empty()
                && self.node_track(i, prop::PRESENCE.id).is_none()
                && let Some(tid) = self.presence_opacity_track(i)
                && self.store.is_scene_owned(tid)
                && self.store.is_track_at_rest_on_bits(tid, &[1.0])
            {
                self.store.remove_track_id(tid);
                let node_key = self.nodes[i].id.0;
                self.presence_opacity_tracks.remove(&node_key);
            }
        }
    }

    /// Estimates heap bytes retained by this scene's node, rest, order, output, transition,
    /// visual, presence-slab, hot-track-slab, sparse attribute, cold-track, presented-extra, and
    /// animation-store tables.
    pub fn estimated_bytes(&self) -> usize {
        [
            self.store.estimated_bytes(),
            self.nodes.capacity().saturating_mul(size_of::<Node>()),
            self.rests.capacity().saturating_mul(size_of::<Rest>()),
            self.node_births.capacity().saturating_mul(size_of::<u64>()),
            self.free.capacity().saturating_mul(size_of::<u32>()),
            self.index.estimated_bytes(),
            self.order.capacity().saturating_mul(size_of::<u32>()),
            self.order_pos.capacity().saturating_mul(size_of::<u32>()),
            self.dirty_slots.capacity().saturating_mul(size_of::<u32>()),
            self.out.capacity().saturating_mul(size_of::<Presented>()),
            self.changed_ids.capacity().saturating_mul(size_of::<NodeId>()),
            self.paint_changed.capacity().saturating_mul(size_of::<NodeId>()),
            self.origin_moved.capacity().saturating_mul(size_of::<NodeId>()),
            self.late.capacity().saturating_mul(size_of::<Presented>()),
            self.exiting.capacity().saturating_mul(size_of::<NodeId>()),
            self.exited.capacity().saturating_mul(size_of::<NodeId>()),
            self.to_remove.capacity().saturating_mul(size_of::<u32>()),
            self.travelling.capacity().saturating_mul(size_of::<u32>()),
            self.paths.capacity().saturating_mul(size_of::<(u32, Path)>() + 1),
            self.reveals.capacity().saturating_mul(size_of::<(u32, Reveal)>() + 1),
            self.anchors.capacity().saturating_mul(size_of::<(u32, Vec2)>() + 1),
            self.ride_verticals.capacity().saturating_mul(size_of::<(u32, f32)>() + 1),
            self.transitions.estimated_bytes(),
            self.visuals.estimated_bytes(),
            self.presences.estimated_bytes(),
            self.hot_tracks.estimated_bytes(),
            self.cold_tracks.capacity().saturating_mul(size_of::<(u64, TrackId)>() + 1),
            self.presented_extras.capacity().saturating_mul(size_of::<(u32, PresentedExtra)>() + 1),
            self.intents.capacity().saturating_mul(size_of::<(NodeId, u32, f32)>()),
            self.handovers.capacity().saturating_mul(size_of::<Handover>()),
            self.transition_motion.capacity().saturating_mul(size_of::<(u64, (Anim, Anim))>() + 1),
            self.transition_opacity_motion.capacity().saturating_mul(size_of::<(u64, (Anim, Anim))>() + 1),
            self.presence_opacity_tracks.capacity().saturating_mul(size_of::<(u64, TrackId)>() + 1),
            self.resting.estimated_bytes(),
            self.slot_to_scene.capacity().saturating_mul(size_of::<u32>()),
            self.active_ext.capacity().saturating_mul(size_of::<u32>()),
            self.resting_ext.capacity().saturating_mul(size_of::<u32>()),
            self.parked_exiting.capacity().saturating_mul(size_of::<NodeId>()),
            self.parked_clocks.capacity().saturating_mul(size_of::<(u64, f32)>() + 1),
        ]
        .into_iter()
        .fold(0usize, usize::saturating_add)
    }
}

#[cfg(test)]
#[path = "compact_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "compact_edge_tests.rs"]
mod edge_tests;
