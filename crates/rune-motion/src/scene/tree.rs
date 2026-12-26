//! Scene tree queries, dirty propagation, subtree removal and presentation order.

use super::*;

/// A change to `p` shows on its node alone: the fill, corner radius, and custom properties
/// (`id >= 64`, never read by `Scene::compute` or `Scene`'s built-in intent/coordinate cascade)
/// are read by no descendant through `Scene`'s presented values. (The renderer clips children to
/// a rounded parent and applies custom props through its own inherited state and `scene.get`.)
fn self_only(p: PropId) -> bool {
    p == prop::FILL.id || p == prop::RADIUS.id || p.0 >= 64
}

impl Scene {
    pub fn contains(&self, id: NodeId) -> bool {
        self.index.contains_key(&id.0)
    }
    /// Direct-index [`Self::contains`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    pub fn contains_by_slot(&self, slot: ExternalSlot) -> bool {
        self.slot_raw(slot) != SCENE_NONE
    }
    pub fn phase(&self, id: NodeId) -> Option<Phase> {
        Some(self.phase_slot(self.slot_ref(id)?))
    }
    /// Direct-index [`Self::phase`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    pub fn phase_by_slot(&self, slot: ExternalSlot) -> Option<Phase> {
        Some(self.phase_slot(self.slot_ref_by_ext(slot)?))
    }
    #[inline]
    fn phase_slot(&self, slot: SlotRef) -> Phase {
        match slot {
            SlotRef::Active(i) => self.presence_public(i),
            SlotRef::Resting(_) => Phase::Present,
        }
    }
    /// Whether `id`'s active presence looks scale the node (false under Reduce Motion, where
    /// `sample_fx` clamps scale to `1.0`).
    pub fn presence_scales(&self, id: NodeId) -> bool {
        if self.store.reduced_motion() {
            return false;
        }
        match self.slot_ref(id) {
            Some(SlotRef::Active(i)) => {
                let (at0, at1) = self.presence_pair(i);
                (at0[1] - 1.0).abs() > 1e-5 || (at1[1] - 1.0).abs() > 1e-5
            }
            Some(SlotRef::Resting(r)) => self.resting_presence_scales(r),
            None => false,
        }
    }
    /// Maximum blur sigma (points) carried by `id`'s active `Entering`/`Exiting` presence
    /// transition (including delayed nodes still waiting at `opacity == 0`), or `0.0` when
    /// settled, under Reduce Motion, or without presence blur.
    pub fn active_presence_blur(&self, id: NodeId) -> f32 {
        if self.store.reduced_motion() {
            return 0.0;
        }
        let Some(i) = self.slot(id) else { return 0.0 };
        if !matches!(self.presence_public(i), Phase::Entering | Phase::Exiting { .. }) {
            return 0.0;
        }
        let (at0, at1) = self.presence_pair(i);
        at0[6].max(at1[6]).max(0.0)
    }
    /// Nodes currently in [`Phase::Exiting`], in no fixed order.
    pub fn exiting(&self) -> &[NodeId] {
        &self.exiting
    }
    /// The last presented snapshot (hit-test against what the user sees). Not tracked.
    pub fn presented(&self, id: NodeId) -> Option<Presented> {
        self.presented_slot_ref(self.slot_ref(id)?)
    }
    /// Direct-index [`Self::presented`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    pub fn presented_by_slot(&self, slot: ExternalSlot) -> Option<Presented> {
        self.presented_slot_ref(self.slot_ref_by_ext(slot)?)
    }
    #[inline]
    fn presented_slot_ref(&self, slot: SlotRef) -> Option<Presented> {
        match slot {
            SlotRef::Active(i) => self.presented_slot(i),
            SlotRef::Resting(r) => self.presented_resting(r),
        }
    }
    /// Whether `id` currently has a presented snapshot, matching `self.presented(id).is_some()`
    /// without constructing a `Presented` struct or accumulating world coordinates.
    #[inline]
    #[doc(hidden)]
    pub fn is_presented(&self, id: NodeId) -> bool {
        self.slot_ref(id).is_some_and(|slot| self.is_presented_slot(slot))
    }
    /// Direct-index [`Self::is_presented`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    #[doc(hidden)]
    pub fn is_presented_by_slot(&self, slot: ExternalSlot) -> bool {
        self.slot_ref_by_ext(slot).is_some_and(|s| self.is_presented_slot(s))
    }
    #[inline]
    fn is_presented_slot(&self, slot: SlotRef) -> bool {
        match slot {
            SlotRef::Active(i) => self.nodes[i].last.is_presented(),
            SlotRef::Resting(r) => self.resting_is_presented(r),
        }
    }
    /// The last presented rect in root-space points before 1/64 device-px snapping
    /// (for subtrees opting out of pixel snapping). Returns `None` before the first present.
    pub fn exact_rect(&self, id: NodeId) -> Option<Rect> {
        self.exact_rect_slot(self.slot_ref(id)?)
    }
    /// Direct-index [`Self::exact_rect`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    pub fn exact_rect_by_slot(&self, slot: ExternalSlot) -> Option<Rect> {
        self.exact_rect_slot(self.slot_ref_by_ext(slot)?)
    }
    #[inline]
    fn exact_rect_slot(&self, slot: SlotRef) -> Option<Rect> {
        match slot {
            SlotRef::Active(i) => {
                let n = &self.nodes[i];
                n.last.is_presented().then(|| Rect::new(n.origin.x, n.origin.y, n.world.w, n.world.h))
            }
            SlotRef::Resting(r) => self.resting_exact_rect(r),
        }
    }
    /// The rect the node comes to rest at once every track (its own and its ancestors') reaches
    /// its target, snapped like [`Presented::rect`], while that differs from where it is: the
    /// difference from [`presented`](Self::presented) is the motion still in flight. Only a
    /// node whose [`Presented::flags`] has `ANIMATED` or `ANCESTOR_ANIMATED` can be moving.
    pub fn rest(&self, id: NodeId) -> Option<Rect> {
        self.rest_slot(self.slot_ref(id)?)
    }
    /// Direct-index [`Self::rest`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    pub fn rest_by_slot(&self, slot: ExternalSlot) -> Option<Rect> {
        self.rest_slot(self.slot_ref_by_ext(slot)?)
    }
    #[inline]
    fn rest_slot(&self, slot: SlotRef) -> Option<Rect> {
        match slot {
            SlotRef::Active(i) => {
                let r = &self.rests[i];
                if !r.moving {
                    return None;
                }
                let n = &self.nodes[i];
                let shown = Rect::new(n.origin.x, n.origin.y, n.world.w, n.world.h);
                let target = self.presented_snap.snap_rect(r.rect());
                (target != self.presented_snap.snap_rect(shown)).then_some(target)
            }
            SlotRef::Resting(r) => self.resting_rest(r),
        }
    }
    /// Unquantized root-space presented horizontal origin (points) accumulated in `f64`.
    pub fn exact_x_f64(&self, id: NodeId) -> Option<f64> {
        self.exact_x_f64_slot(self.slot_ref(id)?)
    }
    /// Direct-index [`Self::exact_x_f64`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    pub fn exact_x_f64_by_slot(&self, slot: ExternalSlot) -> Option<f64> {
        self.exact_x_f64_slot(self.slot_ref_by_ext(slot)?)
    }
    #[inline]
    fn exact_x_f64_slot(&self, slot: SlotRef) -> Option<f64> {
        match slot {
            SlotRef::Active(i) => self.nodes[i].last.is_presented().then(|| self.rests[i].origin_x),
            SlotRef::Resting(r) => self.resting_exact_origin_f64(r).map(|(x, _)| x),
        }
    }
    /// Unquantized root-space presented vertical origin (points) accumulated in `f64`.
    pub fn exact_y_f64(&self, id: NodeId) -> Option<f64> {
        self.exact_y_f64_slot(self.slot_ref(id)?)
    }
    /// Direct-index [`Self::exact_y_f64`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    pub fn exact_y_f64_by_slot(&self, slot: ExternalSlot) -> Option<f64> {
        self.exact_y_f64_slot(self.slot_ref_by_ext(slot)?)
    }
    #[inline]
    fn exact_y_f64_slot(&self, slot: SlotRef) -> Option<f64> {
        match slot {
            SlotRef::Active(i) => self.nodes[i].last.is_presented().then(|| self.rests[i].origin_y),
            SlotRef::Resting(r) => self.resting_exact_origin_f64(r).map(|(_, y)| y),
        }
    }
    /// Unquantized resting rect matching [`Self::rest`] (before 1/64 device-px snapping).
    pub fn exact_rest(&self, id: NodeId) -> Option<Rect> {
        match self.slot_ref(id)? {
            SlotRef::Active(i) => {
                let r = &self.rests[i];
                r.moving.then(|| r.rect())
            }
            SlotRef::Resting(r) => self.resting_exact_rest(r).map(|(rect, _)| rect),
        }
    }
    /// Unquantized root-space resting vertical origin (points) accumulated in `f64`.
    pub fn exact_rest_y_f64(&self, id: NodeId) -> Option<f64> {
        match self.slot_ref(id)? {
            SlotRef::Active(i) => {
                let r = &self.rests[i];
                r.moving.then_some(r.rest_y)
            }
            SlotRef::Resting(r) => self.resting_exact_rest(r).map(|(_, y)| y),
        }
    }
    /// Single-lookup bundle `(exact_rest, exact_rest_y_f64)` for a moving node `id`.
    #[inline]
    pub fn exact_rest_with_y_f64(&self, id: NodeId) -> Option<(Rect, f64)> {
        match self.slot_ref(id)? {
            SlotRef::Active(i) => {
                let r = &self.rests[i];
                r.moving.then(|| (r.rect(), r.rest_y))
            }
            SlotRef::Resting(r) => self.resting_exact_rest(r),
        }
    }
    /// Single-lookup bundle `(exact_rect, exact_y_f64, anchor_frac.y)` for a presented node `id`,
    /// avoiding repeated `Scene::slot(id)` hash lookups during scroll paint geometry resolution.
    #[inline]
    pub fn exact_scroll_pose(&self, id: NodeId) -> Option<(Rect, f64, f32)> {
        match self.slot_ref(id)? {
            SlotRef::Active(i) => {
                let n = &self.nodes[i];
                n.last.is_presented().then(|| {
                    (
                        Rect::new(n.origin.x, n.origin.y, n.world.w, n.world.h),
                        self.rests[i].origin_y,
                        self.node_anchor(i).y,
                    )
                })
            }
            SlotRef::Resting(r) => self.resting_exact_scroll_pose(r),
        }
    }
    /// Single-lookup scroll pose `(exact_rect, exact_y_f64, anchor_frac.y)` using an already-known
    /// presented parent's unquantized root-space origin `(exact_x_f64, exact_y_f64)` to resolve a
    /// lazy resting child in O(1) without walking its ancestor chain.
    ///
    /// Falls back to [`Self::exact_scroll_pose`] whenever `id` is materialized in active storage
    /// or its parent link does not match `parent_id`.
    #[inline]
    pub fn resting_child_world_pose(
        &self,
        id: NodeId,
        parent_id: Option<NodeId>,
        parent_world_origin: (f64, f64),
    ) -> Option<(Rect, f64, f32)> {
        match self.slot_ref(id)? {
            SlotRef::Resting(r) => {
                let rn = &self.resting.nodes[r];
                if !self.resting.is_presented(rn) {
                    return None;
                }
                match (decode_slot(rn.parent), parent_id) {
                    (None, _) => {
                        let f = rn.display_frame();
                        let ox = 0.0 + f64::from(f.x);
                        let oy = 0.0 + f64::from(f.y);
                        return Some((Rect::new(ox as f32, oy as f32, f.w, f.h), oy, 0.5));
                    }
                    (Some(SlotRef::Active(ap)), Some(pid)) => {
                        let an = &self.nodes[ap];
                        if an.id == pid {
                            if !an.last.is_presented() {
                                return None;
                            }
                            let f = rn.display_frame();
                            let ox = parent_world_origin.0 + f64::from(f.x);
                            let oy = parent_world_origin.1 + f64::from(f.y);
                            return Some((Rect::new(ox as f32, oy as f32, f.w, f.h), oy, 0.5));
                        }
                    }
                    (Some(SlotRef::Resting(pr)), Some(pid)) => {
                        let prn = &self.resting.nodes[pr];
                        if prn.id == pid {
                            if !self.resting.is_presented(prn) {
                                return None;
                            }
                            let f = rn.display_frame();
                            let ox = parent_world_origin.0 + f64::from(f.x);
                            let oy = parent_world_origin.1 + f64::from(f.y);
                            return Some((Rect::new(ox as f32, oy as f32, f.w, f.h), oy, 0.5));
                        }
                    }
                    _ => {}
                }
                self.resting_exact_scroll_pose(r)
            }
            SlotRef::Active(i) => {
                let n = &self.nodes[i];
                n.last.is_presented().then(|| {
                    (
                        Rect::new(n.origin.x, n.origin.y, n.world.w, n.world.h),
                        self.rests[i].origin_y,
                        self.node_anchor(i).y,
                    )
                })
            }
        }
    }
    /// Normalized transform anchor fraction `(ax, ay)` of node `id`.
    pub fn anchor_frac(&self, id: NodeId) -> Option<Vec2> {
        match self.slot_ref(id)? {
            SlotRef::Active(i) => Some(self.node_anchor(i)),
            SlotRef::Resting(_) => Some(Vec2::new(0.5, 0.5)),
        }
    }
    /// Root-space layout rect this frame (without this node's own offset or presence offset),
    /// snapped to the same 1/64 device-px grid as [`Presented::rect`].
    pub fn world(&self, id: NodeId) -> Option<Rect> {
        match self.slot_ref(id)? {
            SlotRef::Active(i) => Some(snap_rect(self.nodes[i].world, self.store.pixel_scale())),
            SlotRef::Resting(r) => Some(self.resting_world(r)),
        }
    }
    pub fn len(&self) -> usize {
        self.index.len()
    }
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// Monotonic counter bumped whenever a node is inserted, removed, unmounted, or re-entered.
    #[inline]
    pub fn mutation_gen(&self) -> u64 {
        self.mutation_gen
    }

    #[inline]
    pub(crate) fn bump_mutation_gen(&mut self) {
        self.mutation_gen = self.mutation_gen.wrapping_add(1);
    }

    /// Monotonic counter bumped whenever a node is inserted, unmounted/removed, or changes
    /// presence phase (`Present` / `Entering` / `Exiting`).
    #[inline]
    pub fn presence_gen(&self) -> u64 {
        self.presence_gen
    }

    #[inline]
    pub(crate) fn bump_presence_gen(&mut self) {
        self.presence_gen = self.presence_gen.wrapping_add(1);
    }

    /// Monotonic counter bumped on every [`Self::frame`] and [`Self::present`] (never `u64::MAX`).
    #[inline]
    #[doc(hidden)]
    pub fn present_gen(&self) -> u64 {
        self.present_gen
    }

    /// Monotonic counter bumped on direct frame writes (`land_frame`, `set_frame`,
    /// `translate_root_y`, and flushed resting pending frames), catching updates that bypass
    /// `AnimationStore::touch_seq`.
    #[inline]
    #[doc(hidden)]
    pub fn frame_land_gen(&self) -> u64 {
        self.frame_land_gen
    }

    #[inline]
    pub(crate) fn bump_frame_land_gen(&mut self) {
        self.frame_land_gen = self.frame_land_gen.wrapping_add(1);
    }

    #[inline]
    pub(super) fn alloc_birth(&mut self) -> u64 {
        let birth = self.next_birth;
        self.next_birth = birth.checked_add(1).expect("scene node insertion counter overflow");
        birth
    }

    #[inline]
    pub(super) fn slot(&self, id: NodeId) -> Option<usize> {
        match self.slot_ref(id) {
            Some(SlotRef::Active(i)) => Some(i),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn mark_dirty(&mut self, i: usize) {
        let n = &mut self.nodes[i];
        if !n.is_alive() {
            return;
        }
        if !self.dirty_all && !n.is_dirty() && !n.is_paint_dirty() {
            self.dirty_slots.push(i as u32);
        }
        n.set_dirty(true);
    }

    #[inline]
    pub(crate) fn mark_changed(&mut self, i: usize, p: PropId) {
        Self::push_changed(&mut self.nodes, &mut self.dirty_slots, self.dirty_all, i, p);
    }

    #[inline]
    pub(crate) fn push_changed(nodes: &mut [Node], dirty_slots: &mut Vec<u32>, dirty_all: bool, i: usize, p: PropId) {
        let n = &mut nodes[i];
        if !n.is_alive() {
            return;
        }
        if !dirty_all && !n.is_dirty() && !n.is_paint_dirty() {
            dirty_slots.push(i as u32);
        }
        if self_only(p) {
            n.set_paint_dirty(true);
        } else {
            n.set_dirty(true);
        }
    }

    pub(super) fn mark_all_dirty(&mut self) {
        let mut any = false;
        for node in self.nodes.iter_mut().filter(|n| n.is_alive()) {
            node.set_dirty(true);
            any = true;
        }
        self.dirty_slots.clear();
        self.dirty_all = any;
    }

    /// Unmounts a node and its subtree now (no exit), reporting them in `exited`.
    pub(super) fn remove_now(&mut self, root: usize) {
        if self.nodes[root].first_child == NONE {
            self.remove_now_node(root);
            return;
        }
        // Post-order iterative traversal so active children unmount before their parents in exact
        // `first_child` -> `next_sibling` order with O(1) call-stack depth (matching
        // `remove_resting_subtree_unlinked`).
        let mut stack: Vec<(u32, bool)> = vec![(root as u32, false)];
        while let Some((idx, visited)) = stack.pop() {
            let i = idx as usize;
            if !visited {
                stack.push((idx, true));
                let mut c = self.nodes[i].last_child;
                while c != NONE {
                    let prev = self.nodes[c as usize].prev_sibling;
                    stack.push((c, false));
                    c = prev;
                }
                continue;
            }
            self.remove_now_node(i);
        }
    }

    pub(super) fn unlink_active_node(&mut self, i: usize) {
        let parent = self.nodes[i].parent;
        let next = self.nodes[i].next_sibling;
        let prev = self.nodes[i].prev_sibling;
        if prev == NONE {
            if parent == NONE {
                self.root_head = next;
            } else {
                self.nodes[parent as usize].first_child = next;
            }
        } else {
            self.nodes[prev as usize].next_sibling = next;
        }
        if next == NONE {
            if parent == NONE {
                self.root_tail = prev;
            } else {
                self.nodes[parent as usize].last_child = prev;
            }
        } else {
            self.nodes[next as usize].prev_sibling = prev;
        }
        let n = &mut self.nodes[i];
        n.parent = NONE;
        n.prev_sibling = NONE;
        n.next_sibling = NONE;
    }

    pub(super) fn link_active_child(&mut self, i: u32, parent: u32) {
        let tail = if parent == NONE {
            self.root_tail
        } else {
            self.nodes[parent as usize].last_child
        };
        let n = &mut self.nodes[i as usize];
        n.parent = parent;
        n.prev_sibling = tail;
        n.next_sibling = NONE;
        if tail == NONE {
            if parent == NONE {
                self.root_head = i;
            } else {
                self.nodes[parent as usize].first_child = i;
            }
        } else {
            self.nodes[tail as usize].next_sibling = i;
        }
        if parent == NONE {
            self.root_tail = i;
        } else {
            self.nodes[parent as usize].last_child = i;
        }
    }

    fn remove_now_node(&mut self, i: usize) {
        self.bump_mutation_gen();
        self.bump_presence_gen();
        if self.nodes[i].has_resting_children() {
            self.remove_resting_children_of_active(i);
        }
        let id = self.nodes[i].id;
        // Unlink from the parent's (or root) child list; parked roots are already detached and
        // must not overwrite `root_head` / `root_tail`.
        if self.nodes[i].is_parked() {
            debug_assert_eq!(self.nodes[i].parent, NONE);
            debug_assert_eq!(self.nodes[i].prev_sibling, NONE);
            debug_assert_eq!(self.nodes[i].next_sibling, NONE);
            self.parked_active_count -= 1;
        } else {
            self.unlink_active_node(i);
        }
        if self.presence_exiting(i) {
            if let Some(k) = self.exiting.iter().position(|&x| x == id) {
                self.exiting.swap_remove(k);
            } else if !self.parked_exiting.is_empty()
                && let Some(k) = self.parked_exiting.iter().position(|&x| x == id)
            {
                self.parked_exiting.swap_remove(k);
            }
        }
        if self.nodes[i].has_path() {
            self.travelling.retain(|&x| x as usize != i);
            self.paths.remove(&(i as u32));
        }
        if self.nodes[i].has_reveal() {
            self.reveals.remove(&(i as u32));
        }
        if self.nodes[i].has_anchor() {
            self.anchors.remove(&(i as u32));
        }
        if self.nodes[i].has_ride_vertical() {
            self.ride_verticals.remove(&(i as u32));
        }
        self.release_presence_slot(i);
        self.clear_all_node_tracks(i);
        if self.nodes[i].last.has_extra() {
            self.presented_extras.remove(&(i as u32));
        }
        self.transitions.release(self.nodes[i].transition, id);
        self.visuals.release(self.nodes[i].visual, id);
        self.store.remove_node(id);
        if !self.transition_motion.is_empty() {
            self.transition_motion.remove(&id.0);
        }
        if !self.transition_opacity_motion.is_empty() {
            self.transition_opacity_motion.remove(&id.0);
        }
        if !self.presence_opacity_tracks.is_empty() {
            self.presence_opacity_tracks.remove(&id.0);
        }
        if !self.parked_clocks.is_empty() {
            self.parked_clocks.remove(&id.0);
        }
        self.unlink_active_external_slot(i);
        self.index.remove(&id.0);
        let n = &mut self.nodes[i];
        n.presence = PresenceSlot::LandedIdentity;
        n.visual = VisualId::DEFAULT;
        n.node_flags = 0;
        n.first_child = NONE;
        n.last_child = NONE;
        n.next_sibling = NONE;
        n.prev_sibling = NONE;
        n.last = LastPose::NONE;
        self.free.push(i as u32);
        self.exited.push(id);
        self.order_dirty = true;
    }

    pub(super) fn rebuild_order(&mut self) {
        self.order.clear();
        self.order.reserve(self.materialized_len());
        let sort_siblings = self.active_order_unsorted;
        self.active_order_unsorted = false;
        let mut r = self.root_head;
        while r != NONE {
            self.order.push(r);
            r = self.nodes[r as usize].next_sibling;
        }
        if sort_siblings {
            self.sort_and_relink_siblings(NONE, 0);
        }
        let mut k = 0;
        while k < self.order.len() {
            let parent = self.order[k];
            let start = self.order.len();
            let mut c = self.nodes[parent as usize].first_child;
            while c != NONE {
                self.order.push(c);
                c = self.nodes[c as usize].next_sibling;
            }
            if sort_siblings {
                self.sort_and_relink_siblings(parent, start);
            }
            k += 1;
        }
        self.order_pos.clear();
        self.order_pos.resize(self.nodes.len(), NONE);
        for (pos, &slot) in self.order.iter().enumerate() {
            self.order_pos[slot as usize] = pos as u32;
        }
        let need = self.nodes.len().max(8);
        if self.dirty_slots.capacity() < need {
            self.dirty_slots.reserve(need - self.dirty_slots.capacity());
        }
        self.order_dirty = false;
    }

    fn sort_and_relink_siblings(&mut self, parent: u32, start: usize) {
        let slice = &mut self.order[start..];
        let births = &self.node_births;
        if slice.len() < 2 || slice.is_sorted_by_key(|&s| births[s as usize]) {
            return;
        }
        super::sparse::sort_slots_by_u64_keys(slice, births);
        for (idx, &s) in slice.iter().enumerate() {
            let n = &mut self.nodes[s as usize];
            n.prev_sibling = if idx == 0 { NONE } else { slice[idx - 1] };
            n.next_sibling = if idx + 1 == slice.len() { NONE } else { slice[idx + 1] };
        }
        let (first, last) = (slice[0], slice[slice.len() - 1]);
        if parent == NONE {
            self.root_head = first;
            self.root_tail = last;
        } else {
            let p = &mut self.nodes[parent as usize];
            p.first_child = first;
            p.last_child = last;
        }
    }

    pub(super) fn is_active_descendant_of(&self, mut cur: usize, ancestor: usize) -> bool {
        while self.nodes[cur].parent != NONE {
            let p = self.nodes[cur].parent as usize;
            if p == ancestor {
                return true;
            }
            cur = p;
        }
        false
    }

    pub(super) fn is_resting_descendant_of_active(&self, mut cur: usize, ancestor: usize) -> bool {
        loop {
            match decode_slot(self.resting.nodes[cur].parent) {
                None => return false,
                Some(SlotRef::Resting(pr)) => cur = pr,
                Some(SlotRef::Active(ap)) => return ap == ancestor || self.is_active_descendant_of(ap, ancestor),
            }
        }
    }

    pub(super) fn is_resting_descendant_of_resting(&self, mut cur: usize, ancestor: usize) -> bool {
        while let Some(SlotRef::Resting(pr)) = decode_slot(self.resting.nodes[cur].parent) {
            if pr == ancestor {
                return true;
            }
            cur = pr;
        }
        false
    }

    pub(super) fn is_slot_descendant_of(&self, child: SlotRef, ancestor: SlotRef) -> bool {
        match (child, ancestor) {
            (SlotRef::Active(c), SlotRef::Active(a)) => self.is_active_descendant_of(c, a),
            (SlotRef::Resting(c), SlotRef::Active(a)) => self.is_resting_descendant_of_active(c, a),
            (SlotRef::Resting(c), SlotRef::Resting(a)) => self.is_resting_descendant_of_resting(c, a),
            // Closed active prefix invariant: an active node never has a resting ancestor.
            (SlotRef::Active(_), SlotRef::Resting(_)) => false,
        }
    }
}
