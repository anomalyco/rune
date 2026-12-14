//! Lazy promotion from [`super::RestingStore`] to active `Scene::nodes` storage, cascading
//! subtree presentation, motion-trace materialization, and rest-time resting compaction.

use super::*;

impl Scene {
    /// Promotes resting slot `r` and all of its resting ancestors into full active `Scene::nodes`
    /// storage, preserving exact presented poses (`world`, `origin`, `rests`, `last`) and
    /// maintaining the closed active prefix invariant. Does not bump `mutation_gen`.
    pub(in crate::scene) fn promote_resting(&mut self, r: usize) -> usize {
        let mut chain = Vec::new();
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
            let (pox, poy, prx, pry) = if active_parent == NONE {
                (0.0, 0.0, 0.0, 0.0)
            } else {
                let pr = &self.rests[active_parent as usize];
                (pr.origin_x, pr.origin_y, pr.rest_x, pr.rest_y)
            };
            let new_slot = self.promote_single_resting(
                rs,
                active_parent,
                pox,
                poy,
                prx,
                pry,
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
        parent_presented: bool,
        unlink_from_parent: bool,
    ) -> u32 {
        let rn = self.resting.nodes[rs as usize];
        let was_presented = self.resting.is_presented(&rn);
        if unlink_from_parent {
            self.unlink_resting_node(rs);
        }
        let (world, origin, rest, last, needs_dirty) = if was_presented && parent_presented {
            let ox = parent_ox + f64::from(rn.frame.x);
            let oy = parent_oy + f64::from(rn.frame.y);
            let rx = parent_rx + f64::from(rn.frame.x);
            let ry = parent_ry + f64::from(rn.frame.y);
            let shown = Rect::new(ox as f32, oy as f32, rn.frame.w, rn.frame.h);
            let rest_rect = Rect::new(rx as f32, ry as f32, rn.frame.w, rn.frame.h);
            (
                shown,
                Vec2::new(shown.x, shown.y),
                Rest {
                    origin_x: ox,
                    origin_y: oy,
                    rest_x: rx,
                    rest_y: ry,
                    w: rn.frame.w,
                    h: rn.frame.h,
                    moving: rest_rect != shown,
                },
                {
                    let anc_intent = if active_parent == NONE {
                        0
                    } else {
                        self.nodes[active_parent as usize].last.parent_intent_bits()
                    };
                    let fl = if rn.ancestor_presented() || anc_intent != 0 {
                        flags::ANCESTOR_ANIMATED | (anc_intent << 16)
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
        let presence = if rn.landed_identity() {
            PresenceSlot::LandedIdentity
        } else {
            PresenceSlot::LandedTransition
        };
        let node = Node {
            id: rn.id,
            parent: active_parent,
            first_child: NONE,
            last_child: NONE,
            next_sibling: NONE,
            prev_sibling: NONE,
            frame: pending_frame.unwrap_or(rn.frame),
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
        let i = match self.free.pop() {
            Some(slot) => {
                self.nodes[slot as usize] = node;
                self.rests[slot as usize] = rest;
                slot
            }
            None => {
                let slot = self.nodes.len() as u32;
                self.nodes.push(node);
                self.rests.push(rest);
                slot
            }
        };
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
            self.nodes[tail as usize].next_sibling = i;
        }
        if active_parent == NONE {
            self.root_tail = i;
        } else {
            self.nodes[active_parent as usize].last_child = i;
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
        self.index.insert(rn.id.0, i);
        self.order_dirty = true;
        if needs_dirty {
            self.mark_dirty(i as usize);
        }
        i
    }

    /// Promotes the entire resting subtree hanging off `active_parent` in exact preorder (seeding
    /// each promoted node's previous pose from `prev`), then immediately presents every promoted
    /// node in the current frame so `out`, `paint_changed`, `ANCESTOR_ANIMATED`, and `rest()` stay
    /// bit-identical to an eagerly materialized tree.
    pub(in crate::scene) fn promote_and_present_resting_subtree(
        &mut self,
        active_parent: usize,
        prev: PrevActivePose,
        scale: f32,
        reduced: bool,
    ) {
        let Some((_first, last)) = self.resting.active_children.remove(&(active_parent as u32)) else {
            self.nodes[active_parent].set_has_resting_children(false);
            return;
        };
        self.nodes[active_parent].set_has_resting_children(false);
        let mut promoted = Vec::new();
        let mut work = Vec::new();
        let mut c = last;
        while c != NONE {
            let prev_sib = self.resting.nodes[c as usize].prev_sibling;
            work.push((
                c,
                active_parent as u32,
                prev.origin_x,
                prev.origin_y,
                prev.rest_x,
                prev.rest_y,
                prev.presented,
            ));
            c = prev_sib;
        }
        while let Some((rs, ap, pox, poy, prx, pry, p_pres)) = work.pop() {
            let rn = self.resting.nodes[rs as usize];
            let was_presented = self.resting.is_presented(&rn);
            let had_pending = rn.has_pending_frame();
            let child_last = rn.last_child;
            self.resting.nodes[rs as usize].first_child = NONE;
            self.resting.nodes[rs as usize].last_child = NONE;
            let new_slot = self.promote_single_resting(rs, ap, pox, poy, prx, pry, p_pres, false);
            let child_pres = was_presented && p_pres;
            let (cox, coy, crx, cry) = if child_pres {
                let r = &self.rests[new_slot as usize];
                (r.origin_x, r.origin_y, r.rest_x, r.rest_y)
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };
            let mut ch = child_last;
            while ch != NONE {
                let prev_sib = self.resting.nodes[ch as usize].prev_sibling;
                work.push((ch, new_slot, cox, coy, crx, cry, child_pres));
                ch = prev_sib;
            }
            promoted.push((new_slot as usize, had_pending));
        }
        for (slot, had_pending) in promoted {
            self.nodes[slot].clear_present_dirty();
            self.present_node_inner(slot, scale, reduced, had_pending, true, false);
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
            let p_pres = self.nodes[ap as usize].last.is_presented();
            let pr = self.rests[ap as usize];
            let mut c = last;
            while c != NONE {
                let prev_sib = self.resting.nodes[c as usize].prev_sibling;
                work.push((c, ap, pr.origin_x, pr.origin_y, pr.rest_x, pr.rest_y, p_pres));
                c = prev_sib;
            }
        }
        let mut r = self.resting.root_tail;
        self.resting.root_head = NONE;
        self.resting.root_tail = NONE;
        while r != NONE {
            let prev_sib = self.resting.nodes[r as usize].prev_sibling;
            work.push((r, NONE, 0.0, 0.0, 0.0, 0.0, true));
            r = prev_sib;
        }
        while let Some((rs, ap, pox, poy, prx, pry, p_pres)) = work.pop() {
            let rn = self.resting.nodes[rs as usize];
            let was_presented = self.resting.is_presented(&rn);
            let child_last = rn.last_child;
            self.resting.nodes[rs as usize].first_child = NONE;
            self.resting.nodes[rs as usize].last_child = NONE;
            let new_slot = self.promote_single_resting(rs, ap, pox, poy, prx, pry, p_pres, false);
            let child_pres = was_presented && p_pres;
            let (cox, coy, crx, cry) = if child_pres {
                let rr = &self.rests[new_slot as usize];
                (rr.origin_x, rr.origin_y, rr.rest_x, rr.rest_y)
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };
            let mut ch = child_last;
            while ch != NONE {
                let prev_sib = self.resting.nodes[ch as usize].prev_sibling;
                work.push((ch, new_slot, cox, coy, crx, cry, child_pres));
                ch = prev_sib;
            }
        }
        debug_assert_eq!(self.resting.live_len(), 0);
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
        let live = self.resting.live_len();
        if live == 0 {
            if self.resting.nodes.capacity() > 0 {
                self.resting.nodes = Vec::new();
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
            self.resting.root_head = NONE;
            self.resting.root_tail = NONE;
            return;
        }
        let floor = if self.resting.nodes.len() > live {
            live.saturating_add(live / 2).max(64)
        } else {
            live.saturating_mul(2).max(64)
        };
        let sparse = self.resting.nodes.capacity() > floor || self.resting.free.capacity() > 64;
        if sparse {
            let old_len = self.resting.nodes.len();
            let mut remap = vec![NONE; old_len];
            let mut new_nodes = Vec::with_capacity(live);
            for (old_idx, rn) in self.resting.nodes.drain(..).enumerate() {
                if !rn.is_alive() {
                    continue;
                }
                let new_idx = new_nodes.len() as u32;
                remap[old_idx] = new_idx;
                new_nodes.push(rn);
            }
            let map_rest = |s: u32| -> u32 {
                if s == NONE { NONE } else { remap[s as usize] }
            };
            for (i, rn) in new_nodes.iter_mut().enumerate() {
                if let Some(SlotRef::Resting(pr)) = decode_slot(rn.parent) {
                    let mapped = remap[pr];
                    rn.parent = if mapped == NONE { NONE } else { encode_resting(mapped as usize) };
                }
                rn.first_child = map_rest(rn.first_child);
                rn.last_child = map_rest(rn.last_child);
                rn.next_sibling = map_rest(rn.next_sibling);
                rn.prev_sibling = map_rest(rn.prev_sibling);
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
            self.resting.free = Vec::new();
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
}