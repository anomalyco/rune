//! In-place BFS presentation of queued `LayoutAnim::INSTANT` / `land_frame` updates and mixed
//! active/resting cascades without promoting unaffected resting nodes or allocating `prop::FRAME`
//! tracks in `AnimationStore`.

use std::collections::VecDeque;

use super::*;

pub(in crate::scene) struct RestingBfsItem {
    depth: u32,
    slot: u32,
    /// `true` when parent origin/intent must be resolved lazily from `slot`'s parent.
    is_root: bool,
    /// `true` when an ancestor was dirty/cascading (so this node emits even if `!has_pending_frame`).
    cascading: bool,
    parent_presented: bool,
    old_parent_ox: f64,
    old_parent_oy: f64,
    new_parent_ox: f64,
    new_parent_oy: f64,
    anc_parent_intent: u32,
}

impl RestingBfsItem {
    #[inline]
    const fn pending_root(depth: u32, slot: u32) -> Self {
        Self {
            depth,
            slot,
            is_root: true,
            cascading: false,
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
                rn.set_edge_frame(!rect_edges_roundtrip_exact(frame));
            }
        }
    }

    /// Presents all queued resting frame updates (and their resting descendants) in strict BFS
    /// tree order when no active nodes are dirty.
    pub(in crate::scene) fn present_pending_resting(&mut self, scale: f32) {
        let mut roots = core::mem::take(&mut self.resting.pending_roots);
        self.collect_maximal_pending_roots(&mut roots);
        if roots.is_empty() {
            self.resting.pending_roots = roots;
            return;
        }
        let mut queue = core::mem::take(&mut self.resting.bfs_queue);
        queue.clear();
        if roots.len() == 1 {
            // Fast path 1: single maximal dirty resting root — direct single-queue BFS.
            queue.push_back(RestingBfsItem::pending_root(0, roots[0]));
            while let Some(item) = queue.pop_front() {
                self.emit_or_traverse_resting_item(item, scale, &mut queue);
            }
        } else {
            // Fast path 2: all maximal dirty resting roots share one parent — sort slot indices in
            // O(K log K) while sibling lists stay strictly increasing, or walk the sibling list
            // once when recycled slots broke monotonicity.
            let p0 = self.resting.nodes[roots[0] as usize].parent;
            if roots.iter().all(|&r| self.resting.nodes[r as usize].parent == p0) {
                if !self.resting.slots_reordered {
                    roots.sort_unstable();
                    roots.dedup();
                    if queue.capacity() < roots.len() {
                        queue.reserve(roots.len());
                    }
                    for &r in &roots {
                        queue.push_back(RestingBfsItem::pending_root(0, r));
                    }
                } else {
                    let first = match decode_slot(p0) {
                        None => self.resting.root_head,
                        Some(SlotRef::Resting(pr)) => self.resting.nodes[pr].first_child,
                        Some(SlotRef::Active(ap)) => self
                            .resting
                            .active_children
                            .get(&(ap as u32))
                            .map_or(NONE, |&(f, _)| f),
                    };
                    if queue.capacity() < roots.len() {
                        queue.reserve(roots.len());
                    }
                    let mut c = first;
                    while c != NONE {
                        if self.resting.nodes[c as usize].has_pending_frame() {
                            queue.push_back(RestingBfsItem::pending_root(0, c));
                        }
                        c = self.resting.nodes[c as usize].next_sibling;
                    }
                }
                while let Some(item) = queue.pop_front() {
                    self.emit_or_traverse_resting_item(item, scale, &mut queue);
                }
            } else {
                // General path: mark resting ancestors of maximal roots with `REST_SUBTREE_PENDING`
                // and run a single unified level-order BFS so cousins at the same depth (e.g.
                // `left.leaf` and `right.leaf`) always emit in exact tree order.
                let mut active_seeds = core::mem::take(&mut self.resting.active_seeds);
                self.seed_marked_resting_bfs(&roots, &mut queue, &mut active_seeds);
                let mut seed_idx = 0usize;
                loop {
                    let next_s = active_seeds.get(seed_idx).map(|&(d, _, _)| d);
                    let next_q = queue.front().map(|item| item.depth);
                    let Some(depth) = [next_s, next_q].into_iter().flatten().min() else {
                        break;
                    };
                    while seed_idx < active_seeds.len() && active_seeds[seed_idx].0 == depth {
                        let slot = active_seeds[seed_idx].2;
                        seed_idx += 1;
                        self.emit_or_traverse_resting_item(
                            RestingBfsItem::pending_root(depth, slot),
                            scale,
                            &mut queue,
                        );
                    }
                    while queue.front().is_some_and(|item| item.depth == depth) {
                        if let Some(item) = queue.pop_front() {
                            self.emit_or_traverse_resting_item(item, scale, &mut queue);
                        }
                    }
                }
                active_seeds.clear();
                self.resting.active_seeds = active_seeds;
            }
        }
        roots.clear();
        self.resting.pending_roots = roots;
        queue.clear();
        self.resting.bfs_queue = queue;
        debug_assert!(self.resting.pending_frames.is_empty());
    }

    /// Unified depth-ordered BFS presentation of sparse dirty active nodes (`self.dirty_slots`,
    /// already sorted by `order_pos`) interleaved with promoted resting children, size-only active
    /// cascades, and queued resting frame updates.
    pub(in crate::scene) fn present_mixed_sparse(&mut self, scale: f32, reduced: bool) {
        self.resting.begin_cascaded_active_pass();
        let mut resting_queue = core::mem::take(&mut self.resting.bfs_queue);
        resting_queue.clear();
        let mut active_seeds = core::mem::take(&mut self.resting.active_seeds);
        active_seeds.clear();
        if self.resting.has_pending_frames() {
            let mut roots = core::mem::take(&mut self.resting.pending_roots);
            self.collect_maximal_pending_roots(&mut roots);
            self.seed_marked_resting_bfs(&roots, &mut resting_queue, &mut active_seeds);
            roots.clear();
            self.resting.pending_roots = roots;
        }
        let mut dirty_list = core::mem::take(&mut self.dirty_slots);
        let mut promoted_active = core::mem::take(&mut self.resting.promoted_active);
        promoted_active.clear();
        let mut active_idx = 0usize;
        let mut seed_idx = 0usize;
        loop {
            let next_a = dirty_list.get(active_idx).map(|&s| self.active_depth(s as usize));
            let next_p = promoted_active.front().map(|&(d, _, _)| d);
            let next_s = active_seeds.get(seed_idx).map(|&(d, _, _)| d);
            let next_r = resting_queue.front().map(|item| item.depth);
            let Some(depth) = [next_a, next_p, next_s, next_r].into_iter().flatten().min() else {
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
                n.clear_present_dirty();
                if own || parent_dirty {
                    self.present_active_in_bfs(
                        i,
                        depth,
                        scale,
                        reduced,
                        own,
                        parent_dirty,
                        cascades,
                        &mut promoted_active,
                        &mut resting_queue,
                    );
                }
            }
            while promoted_active.front().is_some_and(|&(d, _, _)| d == depth) {
                if let Some((_, slot, had_pending)) = promoted_active.pop_front() {
                    self.present_active_in_bfs(
                        slot,
                        depth,
                        scale,
                        reduced,
                        had_pending,
                        true,
                        true,
                        &mut promoted_active,
                        &mut resting_queue,
                    );
                }
            }
            while seed_idx < active_seeds.len() && active_seeds[seed_idx].0 == depth {
                let (_, ap, slot) = active_seeds[seed_idx];
                seed_idx += 1;
                if !self.resting.is_active_cascaded(ap as usize) {
                    self.emit_or_traverse_resting_item(
                        RestingBfsItem::pending_root(depth, slot),
                        scale,
                        &mut resting_queue,
                    );
                }
            }
            while resting_queue.front().is_some_and(|item| item.depth == depth) {
                if let Some(item) = resting_queue.pop_front() {
                    self.emit_or_traverse_resting_item(item, scale, &mut resting_queue);
                }
            }
        }
        dirty_list.clear();
        self.dirty_slots.clear();
        if dirty_list.capacity() > self.dirty_slots.capacity() {
            self.dirty_slots = dirty_list;
        }
        promoted_active.clear();
        self.resting.promoted_active = promoted_active;
        active_seeds.clear();
        self.resting.active_seeds = active_seeds;
        resting_queue.clear();
        self.resting.bfs_queue = resting_queue;
        debug_assert!(self.resting.pending_frames.is_empty());
    }

    /// Unified depth-ordered BFS presentation of all active nodes (`self.order`, in BFS order)
    /// interleaved with promoted resting children, size-only active cascades, and queued resting
    /// frame updates.
    pub(in crate::scene) fn present_mixed_all(&mut self, scale: f32, reduced: bool) {
        self.resting.begin_cascaded_active_pass();
        let mut resting_queue = core::mem::take(&mut self.resting.bfs_queue);
        resting_queue.clear();
        let mut active_seeds = core::mem::take(&mut self.resting.active_seeds);
        active_seeds.clear();
        if self.resting.has_pending_frames() {
            let mut roots = core::mem::take(&mut self.resting.pending_roots);
            self.collect_maximal_pending_roots(&mut roots);
            self.seed_marked_resting_bfs(&roots, &mut resting_queue, &mut active_seeds);
            roots.clear();
            self.resting.pending_roots = roots;
        }
        let mut promoted_active = core::mem::take(&mut self.resting.promoted_active);
        promoted_active.clear();
        let mut order_idx = 0usize;
        let mut seed_idx = 0usize;
        loop {
            let next_a = self.order.get(order_idx).map(|&s| self.active_depth(s as usize));
            let next_p = promoted_active.front().map(|&(d, _, _)| d);
            let next_s = active_seeds.get(seed_idx).map(|&(d, _, _)| d);
            let next_r = resting_queue.front().map(|item| item.depth);
            let Some(depth) = [next_a, next_p, next_s, next_r].into_iter().flatten().min() else {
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
                n.set_cascades(cascades);
                n.set_dirty(false);
                n.set_paint_dirty(false);
                if own || parent_dirty {
                    self.present_active_in_bfs(
                        i,
                        depth,
                        scale,
                        reduced,
                        own,
                        parent_dirty,
                        cascades,
                        &mut promoted_active,
                        &mut resting_queue,
                    );
                }
            }
            while promoted_active.front().is_some_and(|&(d, _, _)| d == depth) {
                if let Some((_, slot, had_pending)) = promoted_active.pop_front() {
                    self.present_active_in_bfs(
                        slot,
                        depth,
                        scale,
                        reduced,
                        had_pending,
                        true,
                        true,
                        &mut promoted_active,
                        &mut resting_queue,
                    );
                }
            }
            while seed_idx < active_seeds.len() && active_seeds[seed_idx].0 == depth {
                let (_, ap, slot) = active_seeds[seed_idx];
                seed_idx += 1;
                if !self.resting.is_active_cascaded(ap as usize) {
                    self.emit_or_traverse_resting_item(
                        RestingBfsItem::pending_root(depth, slot),
                        scale,
                        &mut resting_queue,
                    );
                }
            }
            while resting_queue.front().is_some_and(|item| item.depth == depth) {
                if let Some(item) = resting_queue.pop_front() {
                    self.emit_or_traverse_resting_item(item, scale, &mut resting_queue);
                }
            }
        }
        promoted_active.clear();
        self.resting.promoted_active = promoted_active;
        active_seeds.clear();
        self.resting.active_seeds = active_seeds;
        resting_queue.clear();
        self.resting.bfs_queue = resting_queue;
        debug_assert!(self.resting.pending_frames.is_empty());
    }

    #[allow(clippy::too_many_arguments)]
    fn present_active_in_bfs(
        &mut self,
        i: usize,
        depth: u32,
        scale: f32,
        reduced: bool,
        own: bool,
        parent_dirty: bool,
        cascades: bool,
        promoted_active: &mut VecDeque<(u32, usize, bool)>,
        resting_queue: &mut VecDeque<RestingBfsItem>,
    ) {
        let Some((prev_pose, needs_promote)) =
            self.present_node_capture_resting(i, scale, reduced, own, parent_dirty, cascades, true)
        else {
            return;
        };
        if needs_promote {
            self.resting.mark_active_cascaded(i);
            self.promote_direct_resting_children(i, prev_pose, depth + 1, promoted_active);
        } else if cascades && prev_pose.presented {
            self.resting.mark_active_cascaded(i);
            let Some(&(first, _)) = self.resting.active_children.get(&(i as u32)) else {
                return;
            };
            let ar = &self.rests[i];
            let anc_intent = self.nodes[i].last.cascaded_intent_bits();
            let mut ch = first;
            while ch != NONE {
                resting_queue.push_back(RestingBfsItem {
                    depth: depth + 1,
                    slot: ch,
                    is_root: false,
                    cascading: true,
                    parent_presented: true,
                    old_parent_ox: ar.origin_x,
                    old_parent_oy: ar.origin_y,
                    new_parent_ox: ar.origin_x,
                    new_parent_oy: ar.origin_y,
                    anc_parent_intent: anc_intent,
                });
                ch = self.resting.nodes[ch as usize].next_sibling;
            }
        }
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

    /// Collects all maximal pending resting roots (pending resting nodes with no pending resting
    /// ancestor) into `roots` (cleared first).
    fn collect_maximal_pending_roots(&self, roots: &mut Vec<u32>) {
        roots.clear();
        if self.resting.pending_frames.is_empty() {
            return;
        }
        // O(1) short-circuit when a single resting root owns the entire resting forest (no
        // detached sibling roots and no active-parented resting subtrees) and that root is pending:
        // every other live pending resting node descends from it.
        if self.resting.active_children.is_empty() {
            let r0 = self.resting.root_head;
            if r0 != NONE
                && r0 == self.resting.root_tail
                && self.resting.nodes[r0 as usize].is_alive()
                && self.resting.nodes[r0 as usize].has_pending_frame()
            {
                roots.push(r0);
                return;
            }
        }
        if self.resting.pending_frames.len() == 1 {
            if let Some(&r) = self.resting.pending_frames.keys().next()
                && self.resting.nodes[r as usize].is_alive()
            {
                roots.push(r);
            }
            return;
        }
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
    }

    /// Marks resting ancestors of `roots` with `REST_SUBTREE_PENDING` and populates:
    /// - `queue`: depth-0 resting roots (`resting.root_head..`) in sibling order, and
    /// - `active_seeds`: `(depth, active_parent, resting_child)` seeds for marked direct resting
    ///   children of active nodes in `self.order` BFS order.
    fn seed_marked_resting_bfs(
        &mut self,
        roots: &[u32],
        queue: &mut VecDeque<RestingBfsItem>,
        active_seeds: &mut Vec<(u32, u32, u32)>,
    ) {
        queue.clear();
        active_seeds.clear();
        let mut touched_active = core::mem::take(&mut self.resting.touched_active_parents);
        touched_active.clear();
        let mut has_resting_roots = false;
        for &r in roots {
            let mut cur = self.resting.nodes[r as usize].parent;
            loop {
                match decode_slot(cur) {
                    None => {
                        has_resting_roots = true;
                        break;
                    }
                    Some(SlotRef::Active(ap)) => {
                        touched_active.push(ap as u32);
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
        if has_resting_roots {
            let mut r = self.resting.root_head;
            while r != NONE {
                let rn = &self.resting.nodes[r as usize];
                if rn.has_pending_frame() || rn.has_subtree_pending() {
                    queue.push_back(RestingBfsItem::pending_root(0, r));
                }
                r = rn.next_sibling;
            }
        }
        if !touched_active.is_empty() && !self.resting.active_children.is_empty() {
            touched_active.sort_unstable_by_key(|&ap| self.order_pos[ap as usize]);
            touched_active.dedup();
            for &ap in &touched_active {
                if let Some(&(first, _)) = self.resting.active_children.get(&ap) {
                    let mut c = first;
                    let mut d_opt: Option<u32> = None;
                    while c != NONE {
                        let rn = &self.resting.nodes[c as usize];
                        if rn.has_pending_frame() || rn.has_subtree_pending() {
                            let d = *d_opt.get_or_insert_with(|| self.active_depth(ap as usize) + 1);
                            active_seeds.push((d, ap, c));
                        }
                        c = rn.next_sibling;
                    }
                }
            }
        }
        touched_active.clear();
        self.resting.touched_active_parents = touched_active;
    }

    fn emit_or_traverse_resting_item(
        &mut self,
        item: RestingBfsItem,
        scale: f32,
        queue: &mut VecDeque<RestingBfsItem>,
    ) {
        let r = item.slot;
        let rn_copy = self.resting.nodes[r as usize];
        if !rn_copy.is_alive() {
            return;
        }
        if rn_copy.has_subtree_pending() {
            self.resting.nodes[r as usize].set_subtree_pending(false);
        }
        // Traversal-only clean resting ancestor: do not emit, only descend into marked children.
        if !item.cascading && !rn_copy.has_pending_frame() {
            let mut ch = rn_copy.first_child;
            while ch != NONE {
                let crn = &self.resting.nodes[ch as usize];
                if crn.has_pending_frame() || crn.has_subtree_pending() {
                    queue.push_back(RestingBfsItem::pending_root(item.depth + 1, ch));
                }
                ch = crn.next_sibling;
            }
            return;
        }
        let (old_pox, old_poy, new_pox, new_poy, parent_dirty, anc_intent, parent_presented) =
            if item.is_root {
                match decode_slot(rn_copy.parent) {
                    None => (0.0, 0.0, 0.0, 0.0, false, 0, true),
                    Some(SlotRef::Active(ap)) => {
                        let an = &self.nodes[ap];
                        if !an.last.is_presented() {
                            (0.0, 0.0, 0.0, 0.0, false, 0, false)
                        } else {
                            let ar = &self.rests[ap];
                            (
                                ar.origin_x,
                                ar.origin_y,
                                ar.origin_x,
                                ar.origin_y,
                                false,
                                0,
                                true,
                            )
                        }
                    }
                    Some(SlotRef::Resting(pr)) => {
                        if let Some(pose) = self.resting_world_pose(pr) {
                            (
                                pose.origin_x64,
                                pose.origin_y64,
                                pose.origin_x64,
                                pose.origin_y64,
                                false,
                                0,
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
            slot.set_edge_frame(!rect_edges_roundtrip_exact(next));
            (true, next)
        } else {
            (false, old_frame)
        };
        if !parent_presented {
            let mut ch = rn_copy.first_child;
            while ch != NONE {
                queue.push_back(RestingBfsItem {
                    depth: item.depth + 1,
                    slot: ch,
                    is_root: false,
                    cascading: true,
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
        let disp = self.resting.nodes[r as usize].display_frame();
        let shown = Rect::new(new_ox as f32, new_oy as f32, disp.w, disp.h);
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
            queue.push_back(RestingBfsItem {
                depth: item.depth + 1,
                slot: ch,
                is_root: false,
                cascading: true,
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

    /// Emits every previously-presented resting node in parent-before-child order into
    /// `self.out` (`changed`) and `self.paint_changed` when `pixel_scale` changes, matching eager
    /// `Scene::mark_all_dirty()` without promoting resting nodes to active storage.
    pub(in crate::scene) fn emit_resting_on_scale_change(&mut self) {
        if self.resting.live_len() == 0 {
            return;
        }
        // BFS traversal matching `Scene::rebuild_order` so parents always precede children and
        // sibling order matches an eagerly materialized tree.
        let mut queue = Vec::with_capacity(self.resting.live_len());
        let mut r = self.resting.root_head;
        while r != NONE {
            queue.push(r);
            r = self.resting.nodes[r as usize].next_sibling;
        }
        if !self.resting.active_children.is_empty() {
            for &slot in &self.order {
                if let Some(&(first, _)) = self.resting.active_children.get(&slot) {
                    let mut ch = first;
                    while ch != NONE {
                        queue.push(ch);
                        ch = self.resting.nodes[ch as usize].next_sibling;
                    }
                }
            }
        }
        let mut k = 0usize;
        while k < queue.len() {
            let rs = queue[k];
            k += 1;
            let rn = self.resting.nodes[rs as usize];
            let mut ch = rn.first_child;
            while ch != NONE {
                queue.push(ch);
                ch = self.resting.nodes[ch as usize].next_sibling;
            }
            if !self.resting.is_presented(&rn) {
                continue;
            }
            self.resting.nodes[rs as usize].set_ancestor_presented(rn.parent != NONE);
            if let Some(p) = self.presented_resting(rs as usize) {
                self.paint_changed.push(p.node);
                self.out.push(p);
            }
        }
    }
}