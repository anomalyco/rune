//! In-place presentation of queued `LayoutAnim::INSTANT` / `land_frame` updates on lazy resting
//! nodes without promoting them into active `Scene::nodes` storage or allocating `prop::FRAME`
//! tracks in `AnimationStore`.

use std::collections::VecDeque;

use super::*;

struct RestingBfsItem {
    depth: u32,
    slot: u32,
    is_root: bool,
    parent_presented: bool,
    old_parent_ox: f64,
    old_parent_oy: f64,
    new_parent_ox: f64,
    new_parent_oy: f64,
    anc_parent_intent: u32,
}

impl RestingBfsItem {
    #[inline]
    const fn root(depth: u32, slot: u32) -> Self {
        Self {
            depth,
            slot,
            is_root: true,
            parent_presented: true,
            old_parent_ox: 0.0,
            old_parent_oy: 0.0,
            new_parent_ox: 0.0,
            new_parent_oy: 0.0,
            anc_parent_intent: 0,
        }
    }
}

impl Scene {
    /// Applies every queued resting frame update in place without emitting `Presented` records
    /// (used right before `emit_resting_on_scale_change`, which already emits every presented
    /// resting node in BFS tree order).
    pub(in crate::scene) fn apply_pending_resting_frames_only(&mut self) {
        if self.resting.pending_frames.is_empty() {
            return;
        }
        for (r, frame) in self.resting.pending_frames.drain() {
            let rn = &mut self.resting.nodes[r as usize];
            if rn.is_alive() {
                rn.frame = frame;
                rn.set_pending_frame(false);
            }
        }
    }

    /// Presents all queued resting frame updates (and their resting descendants) in exact BFS
    /// tree order when no active nodes are dirty.
    pub(in crate::scene) fn present_pending_resting(&mut self, scale: f32) {
        let roots = self.collect_pending_resting_roots();
        let mut root_idx = 0usize;
        let mut children: VecDeque<RestingBfsItem> = VecDeque::new();
        loop {
            let next_r = roots.get(root_idx).map(|&(d, _)| d);
            let next_c = children.front().map(|item| item.depth);
            let Some(depth) = [next_r, next_c].into_iter().flatten().min() else {
                break;
            };
            while root_idx < roots.len() && roots[root_idx].0 == depth {
                let slot = roots[root_idx].1;
                root_idx += 1;
                self.emit_resting_item(RestingBfsItem::root(depth, slot), scale, &[], &mut children);
            }
            while children.front().is_some_and(|item| item.depth == depth) {
                if let Some(item) = children.pop_front() {
                    self.emit_resting_item(item, scale, &[], &mut children);
                }
            }
        }
        debug_assert!(self.resting.pending_frames.is_empty());
    }

    /// Depth-merged presentation of sparse dirty active nodes (`self.dirty_slots`, already sorted
    /// by `order_pos`) interleaved with queued resting frame updates in BFS level order.
    pub(in crate::scene) fn present_mixed_sparse(&mut self, scale: f32, reduced: bool) {
        let roots = self.collect_pending_resting_roots();
        let mut dirty_list = core::mem::take(&mut self.dirty_slots);
        let mut active_idx = 0usize;
        let mut root_idx = 0usize;
        let mut children: VecDeque<RestingBfsItem> = VecDeque::new();
        let mut cascaded_active_parents: Vec<u32> = Vec::new();
        loop {
            let next_a = dirty_list.get(active_idx).map(|&s| self.active_depth(s as usize));
            let next_r = roots.get(root_idx).map(|&(d, _)| d);
            let next_c = children.front().map(|item| item.depth);
            let Some(depth) = [next_a, next_r, next_c].into_iter().flatten().min() else {
                break;
            };
            while active_idx < dirty_list.len() {
                let i = dirty_list[active_idx] as usize;
                if self.active_depth(i) != depth {
                    break;
                }
                active_idx += 1;
                let n = &mut self.nodes[i];
                let parent_dirty = n.cascades();
                let own = n.is_dirty() || n.is_paint_dirty();
                let cascades = n.is_dirty() || parent_dirty;
                let has_rest_ch = n.has_resting_children();
                n.clear_present_dirty();
                if cascades && has_rest_ch {
                    cascaded_active_parents.push(i as u32);
                }
                if own || parent_dirty {
                    self.present_node_inner(i, scale, reduced, own, parent_dirty, true);
                }
            }
            while root_idx < roots.len() && roots[root_idx].0 == depth {
                let slot = roots[root_idx].1;
                root_idx += 1;
                self.emit_resting_item(
                    RestingBfsItem::root(depth, slot),
                    scale,
                    &cascaded_active_parents,
                    &mut children,
                );
            }
            while children.front().is_some_and(|item| item.depth == depth) {
                if let Some(item) = children.pop_front() {
                    self.emit_resting_item(item, scale, &cascaded_active_parents, &mut children);
                }
            }
        }
        dirty_list.clear();
        self.dirty_slots.clear();
        if dirty_list.capacity() > self.dirty_slots.capacity() {
            self.dirty_slots = dirty_list;
        }
        debug_assert!(self.resting.pending_frames.is_empty());
    }

    /// Depth-merged presentation of all active nodes (`self.order`, in BFS order) interleaved with
    /// queued resting frame updates in BFS level order.
    pub(in crate::scene) fn present_mixed_all(&mut self, scale: f32, reduced: bool) {
        let roots = self.collect_pending_resting_roots();
        let mut order_idx = 0usize;
        let mut root_idx = 0usize;
        let mut children: VecDeque<RestingBfsItem> = VecDeque::new();
        let mut cascaded_active_parents: Vec<u32> = Vec::new();
        loop {
            let next_a = self.order.get(order_idx).map(|&s| self.active_depth(s as usize));
            let next_r = roots.get(root_idx).map(|&(d, _)| d);
            let next_c = children.front().map(|item| item.depth);
            let Some(depth) = [next_a, next_r, next_c].into_iter().flatten().min() else {
                break;
            };
            while order_idx < self.order.len() {
                let i = self.order[order_idx] as usize;
                if self.active_depth(i) != depth {
                    break;
                }
                order_idx += 1;
                let parent = self.nodes[i].parent;
                let parent_dirty = parent != NONE && self.nodes[parent as usize].cascades();
                let n = &mut self.nodes[i];
                let own = n.is_dirty() || n.is_paint_dirty();
                let cascades = n.is_dirty() || parent_dirty;
                let has_rest_ch = n.has_resting_children();
                n.set_cascades(cascades);
                n.set_dirty(false);
                n.set_paint_dirty(false);
                if cascades && has_rest_ch {
                    cascaded_active_parents.push(i as u32);
                }
                if own || parent_dirty {
                    self.present_node_inner(i, scale, reduced, own, parent_dirty, true);
                }
            }
            while root_idx < roots.len() && roots[root_idx].0 == depth {
                let slot = roots[root_idx].1;
                root_idx += 1;
                self.emit_resting_item(
                    RestingBfsItem::root(depth, slot),
                    scale,
                    &cascaded_active_parents,
                    &mut children,
                );
            }
            while children.front().is_some_and(|item| item.depth == depth) {
                if let Some(item) = children.pop_front() {
                    self.emit_resting_item(item, scale, &cascaded_active_parents, &mut children);
                }
            }
        }
        debug_assert!(self.resting.pending_frames.is_empty());
    }

    #[inline]
    fn active_depth(&self, mut i: usize) -> u32 {
        let mut depth = 0u32;
        while self.nodes[i].parent != NONE {
            i = self.nodes[i].parent as usize;
            depth += 1;
        }
        depth
    }

    #[inline]
    fn resting_depth(&self, r: u32) -> u32 {
        let mut depth = 0u32;
        let mut parent = self.resting.nodes[r as usize].parent;
        while let Some(slot) = decode_slot(parent) {
            depth += 1;
            match slot {
                SlotRef::Resting(pr) => parent = self.resting.nodes[pr].parent,
                SlotRef::Active(ap) => return depth + self.active_depth(ap),
            }
        }
        depth
    }

    fn resting_has_cascaded_active_ancestor(&self, mut pr: usize, cascaded_active_parents: &[u32]) -> bool {
        loop {
            match decode_slot(self.resting.nodes[pr].parent) {
                None => return false,
                Some(SlotRef::Active(ap)) => return cascaded_active_parents.contains(&(ap as u32)),
                Some(SlotRef::Resting(next)) => pr = next,
            }
        }
    }

    /// Returns all maximal dirty resting roots (pending resting nodes with no pending resting
    /// ancestor) in deterministic BFS tree order as `(depth, resting_slot)` pairs.
    fn collect_pending_resting_roots(&mut self) -> Vec<(u32, u32)> {
        let mut roots: Vec<u32> = Vec::new();
        for &r in self.resting.pending_frames.keys() {
            if !self.resting.nodes[r as usize].is_alive() {
                continue;
            }
            let mut has_pending_anc = false;
            let mut cur = self.resting.nodes[r as usize].parent;
            while let Some(SlotRef::Resting(pr)) = decode_slot(cur) {
                if self.resting.nodes[pr].has_pending_frame() {
                    has_pending_anc = true;
                    break;
                }
                cur = self.resting.nodes[pr].parent;
            }
            if !has_pending_anc {
                roots.push(r);
            }
        }
        if roots.is_empty() {
            return Vec::new();
        }
        if roots.len() == 1 {
            let r = roots[0];
            return vec![(self.resting_depth(r), r)];
        }
        // Fast path: all maximal dirty resting roots share one parent — walk its sibling list once
        // for exact sibling order with zero sorting.
        let p0 = self.resting.nodes[roots[0] as usize].parent;
        if roots.iter().all(|&r| self.resting.nodes[r as usize].parent == p0) {
            let d = self.resting_depth(roots[0]);
            let first = match decode_slot(p0) {
                None => self.resting.root_head,
                Some(SlotRef::Resting(pr)) => self.resting.nodes[pr].first_child,
                Some(SlotRef::Active(ap)) => self
                    .resting
                    .active_children
                    .get(&(ap as u32))
                    .map_or(NONE, |&(f, _)| f),
            };
            let mut ordered = Vec::with_capacity(roots.len());
            let mut c = first;
            while c != NONE {
                if self.resting.nodes[c as usize].has_pending_frame() {
                    ordered.push((d, c));
                }
                c = self.resting.nodes[c as usize].next_sibling;
            }
            return ordered;
        }
        // General path: mark resting ancestors of maximal roots with `REST_SUBTREE_PENDING`, then
        // run a pruned BFS over marked branches so sibling and cross-branch order matches `order`.
        let mut has_active_parents = false;
        for &r in &roots {
            let mut cur = self.resting.nodes[r as usize].parent;
            loop {
                match decode_slot(cur) {
                    None => break,
                    Some(SlotRef::Active(_)) => {
                        has_active_parents = true;
                        break;
                    }
                    Some(SlotRef::Resting(pr)) => {
                        if self.resting.nodes[pr].has_subtree_pending() {
                            break;
                        }
                        self.resting.nodes[pr].set_subtree_pending(true);
                        cur = self.resting.nodes[pr].parent;
                    }
                }
            }
        }
        let mut scan: Vec<(u32, u32)> = Vec::with_capacity(roots.len());
        let mut r = self.resting.root_head;
        while r != NONE {
            let rn = &self.resting.nodes[r as usize];
            if rn.has_pending_frame() || rn.has_subtree_pending() {
                scan.push((0, r));
            }
            r = rn.next_sibling;
        }
        if has_active_parents && !self.resting.active_children.is_empty() {
            for &ap in &self.order {
                if let Some(&(first, _)) = self.resting.active_children.get(&ap) {
                    let mut c = first;
                    let mut d_opt: Option<u32> = None;
                    while c != NONE {
                        let rn = &self.resting.nodes[c as usize];
                        if rn.has_pending_frame() || rn.has_subtree_pending() {
                            let d = *d_opt.get_or_insert_with(|| self.active_depth(ap as usize) + 1);
                            scan.push((d, c));
                        }
                        c = rn.next_sibling;
                    }
                }
            }
        }
        let mut ordered = Vec::with_capacity(roots.len());
        let mut k = 0usize;
        while k < scan.len() {
            let (d, slot) = scan[k];
            k += 1;
            let rn = self.resting.nodes[slot as usize];
            if rn.has_subtree_pending() {
                self.resting.nodes[slot as usize].set_subtree_pending(false);
            }
            if rn.has_pending_frame() {
                ordered.push((d, slot));
            } else {
                let mut ch = rn.first_child;
                while ch != NONE {
                    let crn = &self.resting.nodes[ch as usize];
                    if crn.has_pending_frame() || crn.has_subtree_pending() {
                        scan.push((d + 1, ch));
                    }
                    ch = crn.next_sibling;
                }
            }
        }
        ordered.sort_by_key(|&(d, _)| d);
        ordered
    }

    fn emit_resting_item(
        &mut self,
        item: RestingBfsItem,
        scale: f32,
        cascaded_active_parents: &[u32],
        children: &mut VecDeque<RestingBfsItem>,
    ) {
        let r = item.slot;
        let rn_copy = self.resting.nodes[r as usize];
        if !rn_copy.is_alive() {
            return;
        }
        let (old_pox, old_poy, new_pox, new_poy, parent_dirty, anc_intent, parent_presented) = if item.is_root {
            match decode_slot(rn_copy.parent) {
                None => (0.0, 0.0, 0.0, 0.0, false, 0, true),
                Some(SlotRef::Active(ap)) => {
                    let an = &self.nodes[ap];
                    if !an.last.is_presented() {
                        (0.0, 0.0, 0.0, 0.0, false, 0, false)
                    } else {
                        let ar = &self.rests[ap];
                        let p_dirty = cascaded_active_parents.contains(&(ap as u32));
                        (
                            ar.origin_x,
                            ar.origin_y,
                            ar.origin_x,
                            ar.origin_y,
                            p_dirty,
                            an.last.parent_intent_bits(),
                            true,
                        )
                    }
                }
                Some(SlotRef::Resting(pr)) => {
                    if let Some(pose) = self.resting_world_pose(pr) {
                        let p_dirty = !cascaded_active_parents.is_empty()
                            && self.resting_has_cascaded_active_ancestor(pr, cascaded_active_parents);
                        (
                            pose.origin_x64,
                            pose.origin_y64,
                            pose.origin_x64,
                            pose.origin_y64,
                            p_dirty,
                            pose.anc_parent_intent,
                            true,
                        )
                    } else {
                        (0.0, 0.0, 0.0, 0.0, false, 0, false)
                    }
                }
            }
        } else {
            (
                item.old_parent_ox,
                item.old_parent_oy,
                item.new_parent_ox,
                item.new_parent_oy,
                true,
                item.anc_parent_intent,
                item.parent_presented,
            )
        };
        let was_presented = self.resting.is_presented(&rn_copy);
        let old_frame = rn_copy.frame;
        let (own_dirty, new_frame) = if rn_copy.has_pending_frame() {
            let next = self.resting.pending_frames.remove(&r).unwrap_or(old_frame);
            let slot = &mut self.resting.nodes[r as usize];
            slot.frame = next;
            slot.set_pending_frame(false);
            (true, next)
        } else {
            (false, old_frame)
        };
        if !parent_presented {
            let mut ch = rn_copy.first_child;
            while ch != NONE {
                children.push_back(RestingBfsItem {
                    depth: item.depth + 1,
                    slot: ch,
                    is_root: false,
                    parent_presented: false,
                    old_parent_ox: 0.0,
                    old_parent_oy: 0.0,
                    new_parent_ox: 0.0,
                    new_parent_oy: 0.0,
                    anc_parent_intent: 0,
                });
                ch = self.resting.nodes[ch as usize].next_sibling;
            }
            return;
        }
        let old_ox = old_pox + f64::from(old_frame.x);
        let old_oy = old_poy + f64::from(old_frame.y);
        let new_ox = new_pox + f64::from(new_frame.x);
        let new_oy = new_poy + f64::from(new_frame.y);
        let shown = Rect::new(new_ox as f32, new_oy as f32, new_frame.w, new_frame.h);
        let (radius, fill) = self.visuals.get(rn_copy.visual, rn_copy.id);
        let parent_id = match decode_slot(rn_copy.parent) {
            None => None,
            Some(SlotRef::Active(ap)) => Some(self.nodes[ap].id),
            Some(SlotRef::Resting(pr)) => Some(self.resting.nodes[pr].id),
        };
        let mut fl = 0u32;
        if own_dirty && !parent_dirty {
            fl |= flags::ANIMATED;
        }
        if parent_dirty {
            fl |= flags::ANCESTOR_ANIMATED | (anc_intent << 16);
        }
        self.resting.nodes[r as usize].set_ancestor_presented(parent_dirty);
        let p = Presented {
            node: rn_copy.id,
            parent: parent_id,
            rect: snap_rect(shown, scale),
            opacity: rn_copy.opacity.clamp(0.0, 1.0),
            transform: Transform {
                translate: Vec2::ZERO,
                scale: Vec2::new(1.0, 1.0),
                rotate: 0.0,
            },
            anchor: Vec2::new(shown.x + 0.5 * shown.w, shown.y + 0.5 * shown.h),
            blur: 0.0,
            radius,
            fill,
            mask: Mask::default(),
            phase: Phase::Present,
            in_flow: true,
            flags: fl,
            draw: 1.0,
        };
        self.out.push(p);
        let paint_dirty = own_dirty
            || !was_presented
            || old_ox.to_bits() != new_ox.to_bits()
            || old_oy.to_bits() != new_oy.to_bits();
        if paint_dirty {
            self.paint_changed.push(p.node);
        }
        let mut ch = rn_copy.first_child;
        while ch != NONE {
            children.push_back(RestingBfsItem {
                depth: item.depth + 1,
                slot: ch,
                is_root: false,
                parent_presented: true,
                old_parent_ox: old_ox,
                old_parent_oy: old_oy,
                new_parent_ox: new_ox,
                new_parent_oy: new_oy,
                anc_parent_intent: anc_intent,
            });
            ch = self.resting.nodes[ch as usize].next_sibling;
        }
    }
}