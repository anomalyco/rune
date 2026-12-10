//! Rest-time and loop-safe compaction of dormant scene node slots, interned transitions, and
//! scratch buffers, plus heap byte estimation.

use super::{Anim, FxMap, Handover, NONE, Node, NodeId, Path, Presented, Rest, Scene, TrackId};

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

impl Scene {
    /// Compacts dead node slots, interned transitions, animation tracks, and scratch buffers to
    /// match live nodes.
    ///
    /// Safe while animations are running (for example during a continuous streaming sheen loop):
    /// transient output/scratch buffers and dead `Scene::nodes` slots compact without invalidating
    /// active `TrackId` handles or bumping [`Scene::mutation_gen`]. Store track/lane compaction
    /// runs once idle (`!store.is_animating_any()`). Idempotent: a second call allocates and moves
    /// nothing.
    pub fn shrink_to_live(&mut self) {
        let live = self.index.len();
        let node_floor = (live.saturating_mul(2)).max(64);

        // 1. Always safe even during active loops: trim overshot transient and side buffers.
        shrink_vec(&mut self.out, live.max(16));
        shrink_vec(&mut self.paint_changed, live.max(16));
        shrink_vec(&mut self.late, 16);
        shrink_vec(&mut self.exiting, 16);
        self.exited.shrink();
        shrink_vec(&mut self.to_remove, 16);
        shrink_vec(&mut self.travelling, 16);
        shrink_vec(&mut self.intents, 16);
        shrink_vec(&mut self.handovers, 16);
        shrink_map(&mut self.paths, 16);
        shrink_map(&mut self.transition_motion, 16);
        shrink_map(&mut self.transition_opacity_motion, 16);
        shrink_map(&mut self.presence_opacity_tracks, 16);

        // 2. Compact dead `Scene::nodes` / `rests` slots when sparse. `AnimationStore` holds
        //    `NodeId`s and track indices (never scene slot indices), so active animations stay
        //    intact while slot links, `order`, `dirty_slots`, `to_remove`, `travelling`, and
        //    `paths` remap.
        let nodes_sparse = self.nodes.capacity() > node_floor
            || self.rests.capacity() > node_floor
            || self.free.capacity() > 64
            || self.index.capacity() > node_floor
            || self.order.capacity() > node_floor
            || self.order_pos.capacity() > node_floor
            || self.dirty_slots.capacity() > node_floor;

        if nodes_sparse {
            let old_len = self.nodes.len();
            let mut remap = vec![NONE; old_len];
            let mut new_nodes = Vec::with_capacity(live);
            let mut new_rests = Vec::with_capacity(live);
            for (old_idx, (node, rest)) in self.nodes.drain(..).zip(self.rests.drain(..)).enumerate() {
                if !node.alive {
                    continue;
                }
                let new_idx = new_nodes.len() as u32;
                remap[old_idx] = new_idx;
                new_nodes.push(node);
                new_rests.push(rest);
            }
            let map_slot = |slot: u32| -> u32 {
                if slot == NONE { NONE } else { remap[slot as usize] }
            };
            let mut new_index = FxMap::with_capacity_and_hasher(live, Default::default());
            for (i, node) in new_nodes.iter_mut().enumerate() {
                node.parent = map_slot(node.parent);
                node.first_child = map_slot(node.first_child);
                node.last_child = map_slot(node.last_child);
                node.next_sibling = map_slot(node.next_sibling);
                node.prev_sibling = map_slot(node.prev_sibling);
                new_index.insert(node.id.0, i as u32);
            }
            self.root_head = map_slot(self.root_head);
            self.root_tail = map_slot(self.root_tail);
            self.nodes = new_nodes;
            self.rests = new_rests;
            self.index = new_index;
            self.free = Vec::new();
            if self.order_dirty {
                self.order.clear();
                shrink_vec(&mut self.order, live.max(16));
                self.order_pos.clear();
                shrink_vec(&mut self.order_pos, live.max(16));
            } else {
                // Keep `order` and `order_pos` valid after active compaction so immediate readers
                // such as `Scene::sampling_error` observe every surviving node.
                self.order.retain_mut(|slot| {
                    let mapped = map_slot(*slot);
                    *slot = mapped;
                    mapped != NONE
                });
                shrink_vec(&mut self.order, live.max(16));
                self.order_pos.clear();
                shrink_vec(&mut self.order_pos, live.max(16));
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
            shrink_vec(&mut self.dirty_slots, live.max(16));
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
            if !self.paths.is_empty() {
                let mut new_paths = FxMap::with_capacity_and_hasher(self.paths.len(), Default::default());
                for (old_slot, path) in self.paths.drain() {
                    let mapped = map_slot(old_slot);
                    if mapped != NONE {
                        new_paths.insert(mapped, path);
                    }
                }
                self.paths = new_paths;
            }
        }

        self.transitions.compact(&mut self.nodes);

        // 3. Compact animation-store tracks/lanes when idle; otherwise only trim transient buffers.
        if self.store.is_animating_any() {
            self.store.shrink_transient();
        } else if let Some(track_remap) = self.store.compact_with_remap() {
            for node in &mut self.nodes {
                for slot in &mut node.tracks {
                    if let Some(id) = slot {
                        if let Some(&new_idx) = track_remap.get(id.index_usize()) && new_idx != NONE {
                            id.set_index(new_idx);
                        } else {
                            *slot = None;
                        }
                    }
                }
            }
            if !self.presence_opacity_tracks.is_empty() {
                self.presence_opacity_tracks.retain(|_, id| {
                    if let Some(&new_idx) = track_remap.get(id.index_usize()) && new_idx != NONE {
                        id.set_index(new_idx);
                        true
                    } else {
                        false
                    }
                });
            }
        }
    }

    /// Estimates heap bytes retained by this scene's node, rest, order, output, transition, and
    /// animation-store tables.
    pub fn estimated_bytes(&self) -> usize {
        [
            self.store.estimated_bytes(),
            self.nodes.capacity().saturating_mul(size_of::<Node>()),
            self.rests.capacity().saturating_mul(size_of::<Rest>()),
            self.free.capacity().saturating_mul(size_of::<u32>()),
            self.index.capacity().saturating_mul(size_of::<(u64, u32)>() + 1),
            self.order.capacity().saturating_mul(size_of::<u32>()),
            self.order_pos.capacity().saturating_mul(size_of::<u32>()),
            self.dirty_slots.capacity().saturating_mul(size_of::<u32>()),
            self.out.capacity().saturating_mul(size_of::<Presented>()),
            self.paint_changed.capacity().saturating_mul(size_of::<NodeId>()),
            self.late.capacity().saturating_mul(size_of::<Presented>()),
            self.exiting.capacity().saturating_mul(size_of::<NodeId>()),
            self.exited.capacity().saturating_mul(size_of::<NodeId>()),
            self.to_remove.capacity().saturating_mul(size_of::<u32>()),
            self.travelling.capacity().saturating_mul(size_of::<u32>()),
            self.paths.capacity().saturating_mul(size_of::<(u32, Path)>() + 1),
            self.transitions.estimated_bytes(),
            self.intents.capacity().saturating_mul(size_of::<(NodeId, u32, f32)>()),
            self.handovers.capacity().saturating_mul(size_of::<Handover>()),
            self.transition_motion.capacity().saturating_mul(size_of::<(u64, (Anim, Anim))>() + 1),
            self.transition_opacity_motion.capacity().saturating_mul(size_of::<(u64, (Anim, Anim))>() + 1),
            self.presence_opacity_tracks.capacity().saturating_mul(size_of::<(u64, TrackId)>() + 1),
        ]
        .into_iter()
        .fold(0usize, usize::saturating_add)
    }
}

#[cfg(test)]
#[path = "compact_tests.rs"]
mod tests;
