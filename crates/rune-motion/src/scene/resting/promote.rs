//! Lazy promotion from [`super::RestingStore`] to active `Scene::nodes` storage, cascading
//! subtree presentation, motion-trace materialization, and rest-time resting compaction.

use std::collections::VecDeque;

use rune_alloc::SmallVec;

use super::*;

/// Queue entry for iterative BFS promotion in [`Scene::promote_and_present_resting_subtree`].
pub(in crate::scene) type PromoteWorkItem = (u32, u32, f64, f64, f64, f64, u32, bool);

impl RestingStore {
    /// Releases transient BFS and cascade scratch buffers back to zero capacity on compact/rest.
    pub(in crate::scene) fn trim_scratch(&mut self) {
        if self.cascaded_active_marks.capacity() > 0 {
            self.cascaded_active_marks = Vec::new();
            self.cascaded_active_gen = 0;
        }
        if self.bfs_queue.capacity() > 0 {
            self.bfs_queue = VecDeque::new();
        }
        if self.batch_queue.capacity() > 0 {
            self.batch_queue = Vec::new();
        }
        if self.pending_roots.capacity() > 0 {
            self.pending_roots = Vec::new();
        }
        if self.active_seeds.capacity() > 0 {
            self.active_seeds = Vec::new();
        }
        if self.promoted_active.capacity() > 0 {
            self.promoted_active = VecDeque::new();
        }
        if self.touched_active_parents.capacity() > 0 {
            self.touched_active_parents = Vec::new();
        }
        if self.promote_work.capacity() > 0 {
            self.promote_work = VecDeque::new();
        }
    }
}

impl Scene {
    /// Promotes resting slot `r` and all of its resting ancestors into full active `Scene::nodes`
    /// storage, preserving exact presented poses (`world`, `origin`, `rests`, `last`) and
    /// maintaining the closed active prefix invariant. Does not bump `mutation_gen`.
    pub(in crate::scene) fn promote_resting(&mut self, r: usize) -> usize {
        let mut chain: SmallVec<u32, 16> = SmallVec::new();
        let mut cur = r as u32;
        let mut active_parent = loop {
            chain.push(cur);
            match decode_slot(self.resting.nodes[cur as usize].parent) {
                None => break NONE,
                Some(SlotRef::Active(ap)) => break ap as u32,
                Some(SlotRef::Resting(pr)) => cur = pr as u32,
            }
        };
        for rs in chain.into_iter().rev() {
            let parent_presented =
                active_parent == NONE || self.nodes[active_parent as usize].last.is_presented();
            let (pox, poy, prx, pry, anc_intent) = if active_parent == NONE {
                (0.0, 0.0, 0.0, 0.0, 0)
            } else {
                let pr = &self.rests[active_parent as usize];
                let intent = self.nodes[active_parent as usize].last.cascaded_intent_bits();
                (pr.origin_x, pr.origin_y, pr.rest_x, pr.rest_y, intent)
            };
            let new_slot = self.promote_single_resting(
                rs,
                active_parent,
                pox,
                poy,
                prx,
                pry,
                anc_intent,
                parent_presented,
                true,
            );
            active_parent = new_slot;
        }
        active_parent as usize
    }

    /// Converts one resting node `rs` (whose parent is already `NONE` or `Active(active_parent)`)
    /// into an active `Scene::nodes` slot, optionally unlinking it from its parent's resting list
    /// and transferring its direct resting children to `active_children[new_slot]`.
    #[allow(clippy::too_many_arguments)]
    fn promote_single_resting(
        &mut self,
        rs: u32,
        active_parent: u32,
        parent_ox: f64,
        parent_oy: f64,
        parent_rx: f64,
        parent_ry: f64,
        parent_anc_intent: u32,
        parent_presented: bool,
        unlink_from_parent: bool,
    ) -> u32 {
        let rn = self.resting.nodes[rs as usize];
        let was_parked = rn.is_parked();
        let birth = self.resting.births[rs as usize];
        let was_presented = self.resting.is_presented(&rn);
        if unlink_from_parent {
            self.unlink_resting_node(rs);
        }
        let disp = rn.display_frame();
        let (world, origin, rest, last, needs_dirty) = if was_presented && parent_presented {
            let ox = parent_ox + f64::from(disp.x);
            let oy = parent_oy + f64::from(disp.y);
            let rx = parent_rx + f64::from(disp.x);
            let ry = parent_ry + f64::from(disp.y);
            let shown = Rect::new(ox as f32, oy as f32, disp.w, disp.h);
            let rest_rect = Rect::new(rx as f32, ry as f32, disp.w, disp.h);
            (
                shown,
                Vec2::new(shown.x, shown.y),
                Rest {
                    origin_x: ox,
                    origin_y: oy,
                    rest_x: rx,
                    rest_y: ry,
                    w: disp.w,
                    h: disp.h,
                    moving: rest_rect != shown,
                },
                {
                    let fl = if rn.ancestor_presented() {
                        flags::ANCESTOR_ANIMATED | (parent_anc_intent << 16)
                    } else {
                        flags::ANIMATED
                    };
                    LastPose::from_presented_resting(rn.opacity.clamp(0.0, 1.0), fl)
                },
                false,
            )
        } else {
            (Rect::ZERO, Vec2::ZERO, REST_ZERO, LastPose::NONE, true)
        };
        let pending_frame = if rn.has_pending_frame() {
            self.resting.pending_frames.remove(&rs)
        } else {
            None
        };
        let needs_dirty = needs_dirty || pending_frame.is_some();
        let (node_frame, edge_frame) = match pending_frame {
            Some(pf) => (pf, !rect_edges_roundtrip_exact(pf)),
            None => (rn.frame, rn.has_edge_frame()),
        };
        let presence = if rn.landed_identity() {
            PresenceSlot::LandedIdentity
        } else {
            PresenceSlot::LandedTransition
        };
        let mut node = Node {
            id: rn.id,
            parent: active_parent,
            first_child: NONE,
            last_child: NONE,
            next_sibling: NONE,
            prev_sibling: NONE,
            frame: node_frame,
            opacity: rn.opacity,
            transition: rn.transition,
            visual: rn.visual,
            presence,
            generation: 0,
            hot_slot: NONE,
            track_mask: 0,
            node_flags: FLAG_ALIVE,
            world,
            origin,
            last,
        };
        if edge_frame {
            node.set_edge_frame(true);
        }
        if was_parked {
            debug_assert_eq!(active_parent, NONE);
            node.set_parked(true);
        }
        let i = match self.free.pop() {
            Some(slot) => {
                self.nodes[slot as usize] = node;
                self.rests[slot as usize] = rest;
                self.node_births[slot as usize] = birth;
                slot
            }
            None => {
                let slot = self.nodes.len() as u32;
                self.nodes.push(node);
                self.rests.push(rest);
                self.node_births.push(birth);
                slot
            }
        };
        if was_parked {
            self.parked_resting_count -= 1;
            self.parked_active_count += 1;
        } else {
            let tail = if active_parent == NONE {
                self.root_tail
            } else {
                self.nodes[active_parent as usize].last_child
            };
            self.nodes[i as usize].prev_sibling = tail;
            if tail == NONE {
                if active_parent == NONE {
                    self.root_head = i;
                } else {
                    self.nodes[active_parent as usize].first_child = i;
                }
            } else {
                self.active_order_unsorted |= birth < self.node_births[tail as usize];
                self.nodes[tail as usize].next_sibling = i;
            }
            if active_parent == NONE {
                self.root_tail = i;
            } else {
                self.nodes[active_parent as usize].last_child = i;
            }
        }
        if rn.first_child != NONE {
            let mut c = rn.first_child;
            while c != NONE {
                self.resting.nodes[c as usize].parent = i;
                c = self.resting.nodes[c as usize].next_sibling;
            }
            self.resting.active_children.insert(i, (rn.first_child, rn.last_child));
            self.nodes[i as usize].set_has_resting_children(true);
        }
        let dead = &mut self.resting.nodes[rs as usize];
        dead.flags = 0;
        dead.parent = NONE;
        dead.first_child = NONE;
        dead.last_child = NONE;
        dead.next_sibling = NONE;
        dead.prev_sibling = NONE;
        self.resting.free.push(rs);
        self.resting.live -= 1;
        if self.resting.live == 0 {
            self.resting.slots_reordered = false;
        }
        self.index.insert(rn.id.0, i);
        self.move_external_slot_resting_to_active(rs as usize, i);
        self.order_dirty = true;
        if needs_dirty {
            self.mark_dirty(i as usize);
        }
        self.bind_existing_store_tracks(i as usize);
        if self.parked_active_count > 0
            && self.is_active_in_parked_subtree(i as usize)
            && self.store.has_node_tracks(rn.id)
        {
            self.freeze_parked_node_clock(rn.id);
        }
        i
    }

    /// Promotes only the direct resting children of `active_parent` (in forward sibling order),
    /// transferring any resting grandchildren onto each promoted child's `active_children`, and
    /// enqueues them at `next_depth` for unified BFS presentation so descendants never emit ahead
    /// of active siblings at the same depth.
    pub(in crate::scene) fn promote_direct_resting_children(
        &mut self,
        active_parent: usize,
        prev: PrevActivePose,
        next_depth: u32,
        parent_key: present::BfsKey,
        promoted_active: &mut VecDeque<(u32, present::BfsKey, usize, bool)>,
        next_seq: &mut u32,
    ) {
        let Some((first, _last)) = self.resting.active_children.remove(&(active_parent as u32)) else {
            self.nodes[active_parent].set_has_resting_children(false);
            return;
        };
        self.nodes[active_parent].set_has_resting_children(false);
        let mut c = first;
        while c != NONE {
            let rn = self.resting.nodes[c as usize];
            let child_birth = self.resting.births[c as usize];
            let next_sib = rn.next_sibling;
            let had_pending = rn.has_pending_frame();
            let new_slot = self.promote_single_resting(
                c,
                active_parent as u32,
                prev.origin_x,
                prev.origin_y,
                prev.rest_x,
                prev.rest_y,
                prev.parent_intent,
                prev.presented,
                false,
            );
            self.nodes[new_slot as usize].clear_present_dirty();
            let seq = *next_seq;
            *next_seq += 1;
            promoted_active.push_back((next_depth, parent_key.child(child_birth, seq), new_slot as usize, had_pending));
            c = next_sib;
        }
    }

    /// Promotes the entire resting subtree hanging off `active_parent` in exact BFS order (seeding
    /// each promoted node's previous pose from `prev`), then immediately presents every promoted
    /// node in the current frame (used on `scale_changed` paths outside the unified BFS loop).
    pub(in crate::scene) fn promote_and_present_resting_subtree(
        &mut self,
        active_parent: usize,
        prev: PrevActivePose,
        scale: f32,
        reduced: bool,
    ) {
        let Some((first, _last)) = self.resting.active_children.remove(&(active_parent as u32)) else {
            self.nodes[active_parent].set_has_resting_children(false);
            return;
        };
        self.nodes[active_parent].set_has_resting_children(false);
        let mut promoted: SmallVec<(usize, bool), 16> = SmallVec::new();
        let mut work = core::mem::take(&mut self.resting.promote_work);
        work.clear();
        let mut c = first;
        while c != NONE {
            let next_sib = self.resting.nodes[c as usize].next_sibling;
            work.push_back((
                c,
                active_parent as u32,
                prev.origin_x,
                prev.origin_y,
                prev.rest_x,
                prev.rest_y,
                prev.parent_intent,
                prev.presented,
            ));
            c = next_sib;
        }
        while let Some((rs, ap, pox, poy, prx, pry, p_intent, p_pres)) = work.pop_front() {
            let rn = self.resting.nodes[rs as usize];
            let was_presented = self.resting.is_presented(&rn);
            let had_pending = rn.has_pending_frame();
            let child_first = rn.first_child;
            self.resting.nodes[rs as usize].first_child = NONE;
            self.resting.nodes[rs as usize].last_child = NONE;
            let new_slot = self.promote_single_resting(rs, ap, pox, poy, prx, pry, p_intent, p_pres, false);
            let child_pres = was_presented && p_pres;
            let (cox, coy, crx, cry) = if child_pres {
                let r = &self.rests[new_slot as usize];
                (r.origin_x, r.origin_y, r.rest_x, r.rest_y)
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };
            let child_intent = self.nodes[new_slot as usize].last.cascaded_intent_bits();
            let mut ch = child_first;
            while ch != NONE {
                let next_sib = self.resting.nodes[ch as usize].next_sibling;
                work.push_back((ch, new_slot, cox, coy, crx, cry, child_intent, child_pres));
                ch = next_sib;
            }
            promoted.push((new_slot as usize, had_pending));
        }
        work.clear();
        self.resting.promote_work = work;
        for (slot, had_pending) in promoted {
            self.nodes[slot].clear_present_dirty();
            self.present_node_inner(slot, scale, reduced, had_pending, true, true, false);
        }
    }

    /// Materializes every lazy resting node into `Scene::nodes` (used when motion tracing turns on).
    pub(in crate::scene) fn materialize_all_resting(&mut self) {
        if self.resting.live_len() == 0 {
            return;
        }
        let mut work = Vec::with_capacity(self.resting.live_len());
        let active_entries: Vec<(u32, u32)> = self
            .resting
            .active_children
            .drain()
            .map(|(ap, (_, last))| (ap, last))
            .collect();
        for (ap, last) in active_entries {
            self.nodes[ap as usize].set_has_resting_children(false);
            let an = &self.nodes[ap as usize];
            let p_pres = an.last.is_presented();
            let p_intent = an.last.cascaded_intent_bits();
            let pr = self.rests[ap as usize];
            let mut c = last;
            while c != NONE {
                let prev_sib = self.resting.nodes[c as usize].prev_sibling;
                work.push((c, ap, pr.origin_x, pr.origin_y, pr.rest_x, pr.rest_y, p_intent, p_pres));
                c = prev_sib;
            }
        }
        let mut r = self.resting.root_tail;
        self.resting.root_head = NONE;
        self.resting.root_tail = NONE;
        while r != NONE {
            let prev_sib = self.resting.nodes[r as usize].prev_sibling;
            work.push((r, NONE, 0.0, 0.0, 0.0, 0.0, 0, true));
            r = prev_sib;
        }
        if self.parked_resting_count > 0 {
            for (ri, rn) in self.resting.nodes.iter().enumerate() {
                if rn.is_alive() && rn.is_parked() {
                    debug_assert_eq!(rn.parent, NONE);
                    work.push((ri as u32, NONE, 0.0, 0.0, 0.0, 0.0, 0, true));
                }
            }
        }
        while let Some((rs, ap, pox, poy, prx, pry, p_intent, p_pres)) = work.pop() {
            let rn = self.resting.nodes[rs as usize];
            let was_presented = self.resting.is_presented(&rn);
            let child_last = rn.last_child;
            self.resting.nodes[rs as usize].first_child = NONE;
            self.resting.nodes[rs as usize].last_child = NONE;
            let new_slot = self.promote_single_resting(rs, ap, pox, poy, prx, pry, p_intent, p_pres, false);
            let child_pres = was_presented && p_pres;
            let (cox, coy, crx, cry) = if child_pres {
                let rr = &self.rests[new_slot as usize];
                (rr.origin_x, rr.origin_y, rr.rest_x, rr.rest_y)
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };
            let child_intent = self.nodes[new_slot as usize].last.cascaded_intent_bits();
            let mut ch = child_last;
            while ch != NONE {
                let prev_sib = self.resting.nodes[ch as usize].prev_sibling;
                work.push((ch, new_slot, cox, coy, crx, cry, child_intent, child_pres));
                ch = prev_sib;
            }
        }
        debug_assert_eq!(self.resting.live_len(), 0);
        debug_assert_eq!(self.parked_resting_count, 0);
        debug_assert!(self.resting.pending_frames.is_empty());
    }

    /// Remaps active parent indices stored in `resting.active_children` and direct resting
    /// children's `parent` links after `Scene::nodes` compacts.
    pub(in crate::scene) fn remap_resting_active_parents(&mut self, remap: &[u32]) {
        if self.resting.active_children.is_empty() {
            return;
        }
        let mut next = FxMap::with_capacity_and_hasher(
            self.resting.active_children.len(),
            Default::default(),
        );
        for (old_ap, pair) in self.resting.active_children.drain() {
            let mapped = remap.get(old_ap as usize).copied().unwrap_or(NONE);
            if mapped != NONE {
                let mut c = pair.0;
                while c != NONE {
                    self.resting.nodes[c as usize].parent = mapped;
                    c = self.resting.nodes[c as usize].next_sibling;
                }
                next.insert(mapped, pair);
            }
        }
        self.resting.active_children = next;
    }

    /// Compacts dead resting slots and trims idle/sparse resting buffers during `shrink_to_live`.
    pub(in crate::scene) fn compact_resting(&mut self) {
        self.resting.trim_scratch();
        let live = self.resting.live_len();
        if live == 0 {
            if self.resting.nodes.capacity() > 0 {
                self.resting.nodes = Vec::new();
            }
            if self.resting.births.capacity() > 0 {
                self.resting.births = Vec::new();
            }
            if self.resting.free.capacity() > 0 {
                self.resting.free = Vec::new();
            }
            if self.resting.active_children.capacity() > 0 {
                self.resting.active_children = FxMap::default();
            }
            if self.resting.pending_frames.capacity() > 0 {
                self.resting.pending_frames = FxMap::default();
            }
            if self.resting_ext.capacity() > 0 {
                self.resting_ext = Vec::new();
            }
            self.resting.root_head = NONE;
            self.resting.root_tail = NONE;
            self.resting.slots_reordered = false;
            return;
        }
        let floor = if self.resting.nodes.len() > live {
            live.saturating_add(live / 2).max(64)
        } else {
            live.saturating_mul(2).max(64)
        };
        let sparse = self.resting.nodes.capacity() > floor
            || self.resting.births.capacity() > floor
            || self.resting.free.capacity() > 64
            || (!self.resting.free.is_empty() && live.saturating_mul(2) <= self.resting.nodes.len());
        if sparse {
            let old_len = self.resting.nodes.len();
            let mut remap = vec![NONE; old_len];
            let mut new_nodes = Vec::with_capacity(live);
            let mut new_births = Vec::with_capacity(live);
            for (old_idx, (rn, birth)) in self.resting.nodes.drain(..).zip(self.resting.births.drain(..)).enumerate() {
                if !rn.is_alive() {
                    continue;
                }
                let new_idx = new_nodes.len() as u32;
                remap[old_idx] = new_idx;
                new_nodes.push(rn);
                new_births.push(birth);
            }
            let map_rest = |s: u32| -> u32 {
                if s == NONE { NONE } else { remap[s as usize] }
            };
            let mut reordered = false;
            for (i, rn) in new_nodes.iter_mut().enumerate() {
                if let Some(SlotRef::Resting(pr)) = decode_slot(rn.parent) {
                    let mapped = remap[pr];
                    rn.parent = if mapped == NONE { NONE } else { encode_resting(mapped as usize) };
                }
                rn.first_child = map_rest(rn.first_child);
                rn.last_child = map_rest(rn.last_child);
                rn.next_sibling = map_rest(rn.next_sibling);
                rn.prev_sibling = map_rest(rn.prev_sibling);
                reordered |= rn.next_sibling != NONE && rn.next_sibling <= i as u32;
                self.index.insert(rn.id.0, encode_resting(i));
            }
            self.resting.root_head = map_rest(self.resting.root_head);
            self.resting.root_tail = map_rest(self.resting.root_tail);
            for pair in self.resting.active_children.values_mut() {
                pair.0 = map_rest(pair.0);
                pair.1 = map_rest(pair.1);
            }
            if !self.resting.pending_frames.is_empty() {
                let mut next_pending = FxMap::with_capacity_and_hasher(
                    self.resting.pending_frames.len(),
                    Default::default(),
                );
                for (old_r, rect) in self.resting.pending_frames.drain() {
                    let mapped = remap[old_r as usize];
                    if mapped != NONE {
                        next_pending.insert(mapped, rect);
                    }
                }
                self.resting.pending_frames = next_pending;
            }
            self.resting.nodes = new_nodes;
            self.resting.births = new_births;
            self.resting.free = Vec::new();
            self.resting.slots_reordered = reordered;
            self.remap_resting_external_slots(&remap);
        }
        if self.resting.active_children.is_empty() {
            if self.resting.active_children.capacity() > 0 {
                self.resting.active_children = FxMap::default();
            }
        } else {
            let ac_target = (self.resting.active_children.len().saturating_mul(2)).max(16);
            if self.resting.active_children.capacity() > ac_target.saturating_mul(2) {
                self.resting.active_children.shrink_to(ac_target);
            }
        }
        if self.resting.pending_frames.is_empty() {
            if self.resting.pending_frames.capacity() > 0 {
                self.resting.pending_frames = FxMap::default();
            }
        } else {
            let pf_target = (self.resting.pending_frames.len().saturating_mul(2)).max(16);
            if self.resting.pending_frames.capacity() > pf_target.saturating_mul(2) {
                self.resting.pending_frames.shrink_to(pf_target);
            }
        }
    }

    /// Updates a resting node's transition, preserving its prior insertion look identically to
    /// [`Scene::set_node_transition`]. Stays resting when the node has `LandedIdentity` or when
    /// the new transition shares the same insertion effect; promotes to active when a
    /// `LandedTransition` node replaces its insertion look with a different one.
    pub(in crate::scene) fn set_resting_transition(&mut self, r: usize, transition: Transition) {
        let rn = self.resting.nodes[r];
        let id = rn.id;
        let old_tid = rn.transition;
        let old_trans = self.transitions.get(old_tid, id);
        if old_trans == transition {
            return;
        }
        if !rn.landed_identity() {
            let old_fx = phase::fx_of(&old_trans.insertion.kit_rules(false));
            let new_fx = phase::fx_of(&transition.insertion.kit_rules(false));
            if !storage::fx_bits_eq(&old_fx, &new_fx) {
                let i = self.promote_resting(r);
                self.set_node_transition(i, transition);
                return;
            }
        }
        let new_tid = self.transitions.intern(id, transition);
        if old_tid != new_tid {
            self.transitions.release(old_tid, id);
            self.resting.nodes[r].transition = new_tid;
        }
    }
}

#[cfg(test)]
#[path = "promote_tests.rs"]
mod promote_tests;
