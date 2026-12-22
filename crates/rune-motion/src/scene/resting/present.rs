//! In-place BFS presentation of queued `LayoutAnim::INSTANT` / `land_frame` updates and mixed
//! active/resting cascades without promoting unaffected resting nodes or allocating `prop::FRAME`
//! tracks in `AnimationStore`.

use std::collections::VecDeque;

use super::batch::PendingCounter;
use super::*;
use crate::scene::sparse;
use crate::snap::SnapScale;

/// Total-order BFS rank within one depth for merging active, promoted, seeded, and resting items.
/// `branch_birth == 0` marks a pre-active node in `Scene::order`; otherwise it holds the insertion
/// rank of the first rest-origin node beneath `anc` (or the resting root when `anc == NONE`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::scene) struct BfsKey {
    anc: u32,
    anc_depth: u32,
    seq: u32,
    branch_birth: u64,
}

impl BfsKey {
    #[inline]
    pub(in crate::scene) const fn active(slot: usize, depth: u32) -> Self {
        Self { anc: slot as u32, anc_depth: depth, seq: 0, branch_birth: 0 }
    }
    #[inline]
    pub(in crate::scene) const fn resting(anc: usize, anc_depth: u32, branch_birth: u64, seq: u32) -> Self {
        Self { anc: anc as u32, anc_depth, seq, branch_birth }
    }
    #[inline]
    pub(in crate::scene) const fn detached(branch_birth: u64, seq: u32) -> Self {
        Self { anc: NONE, anc_depth: u32::MAX, seq, branch_birth }
    }
    #[inline]
    pub(in crate::scene) const fn child(self, child_birth: u64, seq: u32) -> Self {
        Self { branch_birth: if self.branch_birth == 0 { child_birth } else { self.branch_birth }, seq, ..self }
    }
    #[inline]
    pub(in crate::scene) const fn with_seq(self, seq: u32) -> Self {
        Self { seq, ..self }
    }
}

pub(in crate::scene) struct RestingBfsItem {
    pub(super) depth: u32,
    pub(super) key: BfsKey,
    pub(super) slot: u32,
    /// `true` when parent origin/intent must be resolved lazily from `slot`'s parent.
    pub(super) is_root: bool,
    /// `true` when an ancestor was dirty/cascading (so this node emits even if `!has_pending_frame`).
    pub(super) cascading: bool,
    pub(super) parent_presented: bool,
    pub(super) old_parent_ox: f64,
    pub(super) old_parent_oy: f64,
    pub(super) new_parent_ox: f64,
    pub(super) new_parent_oy: f64,
    pub(super) anc_parent_intent: u32,
}

impl RestingBfsItem {
    #[inline]
    const fn pending_root(depth: u32, slot: u32, key: BfsKey) -> Self {
        Self {
            depth,
            key,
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
        let mut changed = false;
        if self.parked_active_count == 0 && self.parked_resting_count == 0 {
            for (r, frame) in self.resting.pending_frames.drain() {
                let rn = &mut self.resting.nodes[r as usize];
                if rn.is_alive() {
                    changed |= rn.frame != frame;
                    rn.frame = frame;
                    rn.set_pending_frame(false);
                    rn.set_edge_frame(!rect_edges_roundtrip_exact(frame));
                }
            }
        } else {
            let mut pending = core::mem::take(&mut self.resting.pending_frames);
            pending.retain(|&r, &mut frame| {
                let ri = r as usize;
                if !self.resting.nodes[ri].is_alive() {
                    return false;
                }
                if self.is_resting_in_parked_subtree(ri) {
                    return true;
                }
                let rn = &mut self.resting.nodes[ri];
                changed |= rn.frame != frame;
                rn.frame = frame;
                rn.set_pending_frame(false);
                rn.set_edge_frame(!rect_edges_roundtrip_exact(frame));
                false
            });
            self.resting.pending_frames = pending;
        }
        if changed {
            self.bump_frame_land_gen();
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
        let pending_len = self.resting.pending_frames.len();
        self.reserve_changed(pending_len);
        self.paint_changed.reserve(pending_len);
        let mut consumed = PendingCounter::default();
        let p0 = self.resting.nodes[roots[0] as usize].parent;
        if roots.len() == 1 {
            // Fast path 1: single maximal dirty resting root — parent-batched flat BFS.
            self.present_pending_resting_batch(p0, Some(&roots), scale, &mut consumed);
        } else if roots.iter().all(|&r| self.resting.nodes[r as usize].parent == p0) {
            // Fast path 2: all maximal dirty resting roots share one parent — sort slot indices in
            // O(K log K) while sibling lists stay strictly increasing, or walk the sibling list
            // once when recycled slots broke monotonicity.
            let ordered = if !self.resting.slots_reordered {
                sparse::sort_u32(&mut roots);
                roots.dedup();
                Some(roots.as_slice())
            } else {
                None
            };
            self.present_pending_resting_batch(p0, ordered, scale, &mut consumed);
        } else {
            // General path: mark resting ancestors of maximal roots with `REST_SUBTREE_PENDING`
            // and merge `active_seeds` with `queue` in exact `(depth, BfsKey)` tree order.
            let mut queue = core::mem::take(&mut self.resting.bfs_queue);
            queue.clear();
            let mut active_seeds = core::mem::take(&mut self.resting.active_seeds);
            self.seed_marked_resting_bfs(&roots, &mut queue, &mut active_seeds);
            let mut next_seq = queue.len() as u32;
            let mut seed_idx = 0usize;
            let mut non_cascading = queue.len();
            let snap_scale = SnapScale::new(scale);
            loop {
                let take_seed = match (active_seeds.get(seed_idx), queue.front()) {
                    (None, None) => break,
                    (Some(_), None) => true,
                    (None, Some(_)) => false,
                    (Some(&(ds, ap, slot)), Some(item)) => {
                        let sk = BfsKey::resting(ap as usize, ds - 1, self.resting.births[slot as usize], seed_idx as u32);
                        ds < item.depth || (ds == item.depth && self.cmp_bfs_key(sk, item.key).is_lt())
                    }
                };
                if take_seed {
                    let (depth, ap, slot) = active_seeds[seed_idx];
                    seed_idx += 1;
                    let key = BfsKey::resting(ap as usize, depth - 1, self.resting.births[slot as usize], next_seq);
                    next_seq += 1;
                    self.emit_or_traverse_resting_item(
                        RestingBfsItem::pending_root(depth, slot, key),
                        snap_scale,
                        false,
                        &mut queue,
                        &mut next_seq,
                        &mut non_cascading,
                        &mut consumed,
                    );
                } else if let Some(item) = queue.pop_front() {
                    if !item.cascading || item.is_root { non_cascading -= 1; }
                    self.emit_or_traverse_resting_item(
                        item,
                        snap_scale,
                        false,
                        &mut queue,
                        &mut next_seq,
                        &mut non_cascading,
                        &mut consumed,
                    );
                }
            }
            active_seeds.clear();
            self.resting.active_seeds = active_seeds;
            queue.clear();
            self.resting.bfs_queue = queue;
        }
        roots.clear();
        self.resting.pending_roots = roots;
        self.finish_pending_resting_frames(consumed);
    }

    /// Unified BFS presentation of sparse dirty active nodes (`self.dirty_slots`, sorted by
    /// `order_pos`) interleaved with promoted resting children, cascades, and pending frames.
    pub(in crate::scene) fn present_mixed_sparse(&mut self, scale: f32, reduced: bool) {
        self.present_mixed(scale, reduced, false, false);
    }

    /// Unified BFS presentation of all active nodes (`self.order`, in BFS order) interleaved with
    /// promoted resting children, cascades, and pending or scale-invalidated resting nodes.
    pub(in crate::scene) fn present_mixed_all(&mut self, scale: f32, reduced: bool, scale_changed: bool) {
        self.present_mixed(scale, reduced, scale_changed, true);
    }

    fn present_mixed(&mut self, scale: f32, reduced: bool, scale_changed: bool, use_all: bool) {
        self.resting.begin_cascaded_active_pass();
        let pending_len = self.resting.pending_frames.len();
        if pending_len > 0 {
            self.reserve_changed(pending_len);
            self.paint_changed.reserve(pending_len);
        }
        let snap_scale = SnapScale::new(scale);
        let mut consumed = PendingCounter::default();
        let mut resting_queue = core::mem::take(&mut self.resting.bfs_queue);
        resting_queue.clear();
        let mut active_seeds = core::mem::take(&mut self.resting.active_seeds);
        active_seeds.clear();
        let mut next_seq = 0u32;
        let mut non_cascading = 0usize;
        if scale_changed {
            let mut r = self.resting.root_head;
            while r != NONE {
                let rn = &self.resting.nodes[r as usize];
                if self.resting.is_presented(rn) {
                    let mut item = RestingBfsItem::pending_root(0, r, BfsKey::detached(self.resting.births[r as usize], next_seq));
                    item.cascading = true;
                    next_seq += 1;
                    resting_queue.push_back(item);
                }
                r = rn.next_sibling;
            }
            non_cascading = resting_queue.len();
        } else if self.resting.has_pending_frames() {
            let mut roots = core::mem::take(&mut self.resting.pending_roots);
            self.collect_maximal_pending_roots(&mut roots);
            self.seed_marked_resting_bfs(&roots, &mut resting_queue, &mut active_seeds);
            next_seq = resting_queue.len() as u32;
            non_cascading = resting_queue.len();
            roots.clear();
            self.resting.pending_roots = roots;
        }
        let mut dirty_list = if use_all { Vec::new() } else { core::mem::take(&mut self.dirty_slots) };
        let mut promoted_active = core::mem::take(&mut self.resting.promoted_active);
        promoted_active.clear();
        let mut active_idx = 0usize;
        let mut seed_idx = 0usize;
        loop {
            while seed_idx < active_seeds.len()
                && self.resting.is_active_cascaded(active_seeds[seed_idx].1 as usize)
            {
                seed_idx += 1;
            }
            let next_a = if use_all { self.order.get(active_idx) } else { dirty_list.get(active_idx) }.copied();
            if !scale_changed && non_cascading == 0 && next_a.is_none() && promoted_active.is_empty() && seed_idx == active_seeds.len() {
                if !resting_queue.is_empty() {
                    self.drain_mixed_resting_tail(&mut resting_queue, snap_scale, &mut consumed);
                }
                break;
            }
            let mut best = next_a.map(|s| {
                let d = self.active_depth(s as usize);
                (d, BfsKey::active(s as usize, d), 0u8)
            });
            if let Some(&(d, k, _, _)) = promoted_active.front()
                && best.is_none_or(|(bd, bk, _)| d < bd || (d == bd && self.cmp_bfs_key(k, bk).is_lt()))
            {
                best = Some((d, k, 1));
            }
            if let Some(&(d, ap, slot)) = active_seeds.get(seed_idx) {
                let k = BfsKey::resting(ap as usize, d - 1, self.resting.births[slot as usize], seed_idx as u32);
                if best.is_none_or(|(bd, bk, _)| d < bd || (d == bd && self.cmp_bfs_key(k, bk).is_lt())) {
                    best = Some((d, k, 2));
                }
            }
            if let Some(item) = resting_queue.front()
                && best.is_none_or(|(bd, bk, _)| {
                    item.depth < bd || (item.depth == bd && self.cmp_bfs_key(item.key, bk).is_lt())
                })
            {
                best = Some((item.depth, item.key, 3));
            }
            let Some((depth, _, src)) = best else {
                break;
            };
            match src {
                0 => {
                    let i = next_a.unwrap() as usize;
                    active_idx += 1;
                    let (own, parent_dirty, cascades) = if use_all {
                        let parent = self.nodes[i].parent;
                        let parent_dirty = parent != NONE && self.nodes[parent as usize].cascades();
                        let n = &mut self.nodes[i];
                        let own = n.is_dirty() || n.is_paint_dirty();
                        let cascades = n.is_dirty() || parent_dirty;
                        n.set_cascades(cascades);
                        n.set_dirty(false);
                        n.set_paint_dirty(false);
                        (own, parent_dirty, cascades)
                    } else {
                        let n = &mut self.nodes[i];
                        let parent_dirty = n.cascades();
                        let own = n.is_dirty() || n.is_paint_dirty();
                        let cascades = n.is_dirty() || parent_dirty;
                        n.clear_present_dirty();
                        (own, parent_dirty, cascades)
                    };
                    if own || parent_dirty {
                        self.present_active_in_bfs(
                            i, depth, BfsKey::active(i, depth), scale, reduced, own, parent_dirty, cascades,
                            &mut promoted_active, &mut resting_queue, &mut next_seq,
                        );
                    }
                }
                1 => {
                    if let Some((_, key, slot, had_pending)) = promoted_active.pop_front() {
                        self.present_active_in_bfs(
                            slot, depth, key, scale, reduced, had_pending || scale_changed, true, true,
                            &mut promoted_active, &mut resting_queue, &mut next_seq,
                        );
                    }
                }
                2 => {
                    let (_, ap, slot) = active_seeds[seed_idx];
                    seed_idx += 1;
                    let key = BfsKey::resting(ap as usize, depth - 1, self.resting.births[slot as usize], next_seq);
                    next_seq += 1;
                    self.emit_or_traverse_resting_item(
                        RestingBfsItem::pending_root(depth, slot, key),
                        snap_scale, scale_changed, &mut resting_queue, &mut next_seq, &mut non_cascading, &mut consumed,
                    );
                }
                _ => {
                    if let Some(item) = resting_queue.pop_front() {
                        if !item.cascading || item.is_root { non_cascading -= 1; }
                        self.emit_or_traverse_resting_item(
                            item, snap_scale, scale_changed, &mut resting_queue, &mut next_seq,
                            &mut non_cascading, &mut consumed,
                        );
                    }
                }
            }
        }
        if !use_all {
            dirty_list.clear();
            self.dirty_slots.clear();
            if dirty_list.capacity() > self.dirty_slots.capacity() {
                self.dirty_slots = dirty_list;
            }
        }
        promoted_active.clear();
        self.resting.promoted_active = promoted_active;
        active_seeds.clear();
        self.resting.active_seeds = active_seeds;
        debug_assert_eq!(non_cascading, 0);
        resting_queue.clear();
        self.resting.bfs_queue = resting_queue;
        self.finish_pending_resting_frames(consumed);
    }

    fn finish_pending_resting_frames(&mut self, consumed: PendingCounter) {
        if self.parked_resting_count == 0 && self.parked_active_count == 0 {
            consumed.assert_eq(self.resting.pending_frames.len());
            self.resting.pending_frames.clear();
            return;
        }
        let before = self.resting.pending_frames.len();
        let nodes = &self.resting.nodes;
        self.resting.pending_frames.retain(|&r, _| {
            let rn = &nodes[r as usize];
            rn.is_alive() && rn.has_pending_frame()
        });
        consumed.assert_eq(before - self.resting.pending_frames.len());
        debug_assert!(
            self.resting
                .pending_frames
                .keys()
                .all(|&r| self.is_resting_in_parked_subtree(r as usize))
        );
    }

    #[inline]
    fn cmp_bfs_key(&self, a: BfsKey, b: BfsKey) -> core::cmp::Ordering {
        if a.anc == b.anc {
            return a.branch_birth.cmp(&b.branch_birth).then_with(|| a.seq.cmp(&b.seq));
        }
        if a.anc == NONE {
            return a.branch_birth.cmp(&self.active_root_birth(b.anc));
        }
        if b.anc == NONE {
            return self.active_root_birth(a.anc).cmp(&b.branch_birth);
        }
        let (mut ua, mut da, mut ca) = (a.anc, a.anc_depth, a.anc);
        let (mut ub, mut db, mut cb) = (b.anc, b.anc_depth, b.anc);
        while da > db {
            ca = ua;
            ua = self.nodes[ua as usize].parent;
            da -= 1;
        }
        while db > da {
            cb = ub;
            ub = self.nodes[ub as usize].parent;
            db -= 1;
        }
        if ua != ub {
            self.order_pos[ua as usize].cmp(&self.order_pos[ub as usize])
        } else if a.anc_depth > b.anc_depth {
            self.node_births[ca as usize].cmp(&b.branch_birth)
        } else {
            a.branch_birth.cmp(&self.node_births[cb as usize])
        }
    }

    #[inline]
    fn active_root_birth(&self, mut slot: u32) -> u64 {
        while self.nodes[slot as usize].parent != NONE {
            slot = self.nodes[slot as usize].parent;
        }
        self.node_births[slot as usize]
    }

    #[allow(clippy::too_many_arguments)]
    fn present_active_in_bfs(
        &mut self,
        i: usize,
        depth: u32,
        key: BfsKey,
        scale: f32,
        reduced: bool,
        own: bool,
        parent_dirty: bool,
        cascades: bool,
        promoted_active: &mut VecDeque<(u32, BfsKey, usize, bool)>,
        resting_queue: &mut VecDeque<RestingBfsItem>,
        next_seq: &mut u32,
    ) {
        let Some((prev_pose, needs_promote)) =
            self.present_node_capture_resting(i, scale, reduced, own, parent_dirty, cascades, true)
        else {
            return;
        };
        if needs_promote {
            self.resting.mark_active_cascaded(i);
            self.promote_direct_resting_children(i, prev_pose, depth + 1, key, promoted_active, next_seq);
        } else if cascades && prev_pose.presented {
            self.resting.mark_active_cascaded(i);
            let Some(&(first, _)) = self.resting.active_children.get(&(i as u32)) else {
                return;
            };
            let old_origin = (prev_pose.origin_x, prev_pose.origin_y);
            let origin = (self.rests[i].origin_x, self.rests[i].origin_y);
            let anc_intent = self.nodes[i].last.cascaded_intent_bits();
            self.enqueue_presented_children(
                first, depth + 1, key, true, true, old_origin, origin, anc_intent, resting_queue, next_seq,
            );
        }
    }

    /// Enqueues already-presented direct resting children for cascading presentation, skipping
    /// newly mounted (unpresented) subtrees whose initial pose is adopted in O(1) by
    /// `RestingStore::mark_all_presented`. Sets `REST_ANCESTOR_PRESENTED` on direct skipped
    /// children when `parent_presented` (deeper new descendants already carry it).
    #[allow(clippy::too_many_arguments)]
    fn enqueue_presented_children(
        &mut self, mut ch: u32, depth: u32, base_key: BfsKey, from_active: bool,
        parent_presented: bool, old: (f64, f64), new: (f64, f64), anc_parent_intent: u32,
        queue: &mut VecDeque<RestingBfsItem>, next_seq: &mut u32,
    ) {
        while ch != NONE {
            let next = self.resting.nodes[ch as usize].next_sibling;
            if !self.resting.is_presented(&self.resting.nodes[ch as usize]) {
                let child = &mut self.resting.nodes[ch as usize];
                debug_assert!(!child.has_pending_frame() && !child.has_subtree_pending());
                if parent_presented && !child.ancestor_presented() { child.set_ancestor_presented(true); }
                ch = next;
                continue;
            }
            let seq = *next_seq;
            *next_seq += 1;
            let key = if from_active { base_key.child(self.resting.births[ch as usize], seq) } else { base_key.with_seq(seq) };
            queue.push_back(RestingBfsItem {
                depth, key, slot: ch, is_root: false, cascading: true, parent_presented,
                old_parent_ox: old.0, old_parent_oy: old.1, new_parent_ox: new.0, new_parent_oy: new.1,
                anc_parent_intent,
            });
            ch = next;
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
        let has_parked = self.parked_resting_count > 0 || self.parked_active_count > 0;
        // O(1) short-circuit when a single resting root owns the entire resting forest (no
        // detached sibling roots, no active-parented resting subtrees, and no parked subtrees)
        // and that root is pending: every other live pending resting node descends from it.
        if !has_parked && self.resting.active_children.is_empty() {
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
                && (!has_parked || !self.is_resting_in_parked_subtree(r as usize))
            {
                roots.push(r);
            }
            return;
        }
        for &r in self.resting.pending_frames.keys() {
            let rn = &self.resting.nodes[r as usize];
            if !rn.is_alive() || (has_parked && rn.is_parked()) {
                continue;
            }
            let mut skip = false;
            let mut cur = rn.parent;
            loop {
                match decode_slot(cur) {
                    None => break,
                    Some(SlotRef::Active(ap)) => {
                        if self.parked_active_count > 0 && self.is_active_in_parked_subtree(ap) {
                            skip = true;
                        }
                        break;
                    }
                    Some(SlotRef::Resting(pr)) => {
                        let prn = &self.resting.nodes[pr];
                        if prn.has_pending_frame() || (has_parked && prn.is_parked()) {
                            skip = true;
                            break;
                        }
                        cur = prn.parent;
                    }
                }
            }
            if !skip {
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
            let mut seq = 0u32;
            while r != NONE {
                let rn = &self.resting.nodes[r as usize];
                if rn.has_pending_frame() || rn.has_subtree_pending() {
                    queue.push_back(RestingBfsItem::pending_root(0, r, BfsKey::detached(self.resting.births[r as usize], seq)));
                    seq += 1;
                }
                r = rn.next_sibling;
            }
        }
        if !touched_active.is_empty() && !self.resting.active_children.is_empty() {
            sparse::sort_slots_by_order(&mut touched_active, &self.order_pos, &self.order);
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

    #[allow(clippy::too_many_arguments)]
    fn emit_or_traverse_resting_item(
        &mut self,
        item: RestingBfsItem,
        snap_scale: SnapScale,
        scale_changed: bool,
        queue: &mut VecDeque<RestingBfsItem>,
        next_seq: &mut u32,
        non_cascading: &mut usize,
        consumed: &mut PendingCounter,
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
                    let seq = *next_seq;
                    *next_seq += 1;
                    queue.push_back(RestingBfsItem::pending_root(item.depth + 1, ch, item.key.with_seq(seq)));
                    *non_cascading += 1;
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
        debug_assert!(self.resting.is_presented(&rn_copy));
        let old_frame = rn_copy.frame;
        let (own_dirty, new_frame, own_disp) = if rn_copy.has_pending_frame() {
            let (next, disp) = self.apply_pending_resting_frame(r, old_frame, consumed);
            (true, next, Some(disp))
        } else {
            (false, old_frame, None)
        };
        if !parent_presented {
            if rn_copy.first_child != NONE {
                self.enqueue_presented_children(
                    rn_copy.first_child, item.depth + 1, item.key, false, false, (0.0, 0.0), (0.0, 0.0), 0, queue, next_seq,
                );
            }
            return;
        }
        let old_ox = old_pox + f64::from(old_frame.x);
        let old_oy = old_poy + f64::from(old_frame.y);
        let new_ox = new_pox + f64::from(new_frame.x);
        let new_oy = new_poy + f64::from(new_frame.y);
        if rn_copy.ancestor_presented() != parent_dirty {
            self.resting.nodes[r as usize].set_ancestor_presented(parent_dirty);
        }
        if self.wants_changed_snapshot() {
            let disp = own_disp.unwrap_or_else(|| rn_copy.display_frame());
            let parent_id = match decode_slot(rn_copy.parent) {
                None => None,
                Some(SlotRef::Active(ap)) => Some(self.nodes[ap].id),
                Some(SlotRef::Resting(pr)) => Some(self.resting.nodes[pr].id),
            };
            let mut fl = 0u32;
            if (own_dirty || scale_changed) && !parent_dirty {
                fl |= flags::ANIMATED;
            }
            if parent_dirty {
                fl |= flags::ANCESTOR_ANIMATED | (anc_intent << 16);
            }
            self.emit_resting_snapshot(&rn_copy, parent_id, disp, new_ox, new_oy, fl, snap_scale);
        } else {
            self.record_changed_id_only(rn_copy.id);
        }
        let orig_changed = old_ox.to_bits() != new_ox.to_bits() || old_oy.to_bits() != new_oy.to_bits();
        let paint_dirty = own_dirty || scale_changed || orig_changed;
        if paint_dirty {
            self.paint_changed.push(rn_copy.id);
        }
        if orig_changed && !self.slot_to_scene.is_empty() {
            self.origin_moved.push(rn_copy.id);
        }
        if rn_copy.first_child != NONE {
            self.enqueue_presented_children(
                rn_copy.first_child, item.depth + 1, item.key, false, true, (old_ox, old_oy), (new_ox, new_oy), anc_intent, queue, next_seq,
            );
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
            let anc_pres = rn.parent != NONE;
            if rn.ancestor_presented() != anc_pres {
                self.resting.nodes[rs as usize].set_ancestor_presented(anc_pres);
            }
            if self.wants_changed_snapshot() {
                if let Some(p) = self.presented_resting(rs as usize) {
                    self.paint_changed.push(p.node);
                    self.push_changed_snapshot(p);
                }
            } else if self.resting_world_pose(rs as usize).is_some() {
                self.paint_changed.push(rn.id);
                self.record_changed_id_only(rn.id);
            }
        }
    }
}

#[cfg(test)]
#[path = "present_tests.rs"]
mod present_tests;
