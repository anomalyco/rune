//! Lazy resting-node tier for [`super::Scene`]: compact 56-byte [`RestingNode`] storage for
//! plain static `Mount::Initial` nodes that hold no tracks, no screen paths, no active presence,
//! no custom anchor/reveal, and no edge-riding flags.
//!
//! Resting nodes answer read-only queries (`contains`, `phase`, `presented`, `exact_rect`,
//! `exact_x_f64`, `exact_y_f64`, `exact_scroll_pose`, `rest`, `world`, `anchor_frac`, `get`,
//! `is_resting_at`) directly without allocating full 128-byte [`Node`] + 48-byte [`Rest`] slots or
//! emitting 160-byte [`Presented`] records into `Scene::out` on initial mount. Any animation,
//! presence transition, track mutation, child materialization, cascading parent move, or motion
//! trace lazily promotes the affected node (and its ancestor chain, maintaining the closed active
//! prefix invariant) into `Scene::nodes` from its exact resting pose.

pub(super) mod arena;
mod batch;
mod present;
mod promote;
mod query;

pub use query::{AncestorPose, RigidChildPose};

use std::collections::VecDeque;

use super::*;

/// High bit tagging a lazy resting slot index inside [`Scene::index`] and [`RestingNode::parent`].
/// `NONE` (`u32::MAX`) also has bit 31 set, so always decode through [`decode_slot`].
pub(super) const RESTING_BIT: u32 = 1 << 31;
pub(super) const RESTING_MASK: u32 = !RESTING_BIT;

const REST_ALIVE: u16 = 1 << 0;
const REST_LANDED_IDENTITY: u16 = 1 << 1;
const REST_ANCESTOR_PRESENTED: u16 = 1 << 2;
const REST_PENDING_FRAME: u16 = 1 << 3;
const REST_SUBTREE_PENDING: u16 = 1 << 4;
const REST_EDGE_FRAME: u16 = 1 << 5;
const REST_PARKED: u16 = 1 << 6;

/// Decoded handle stored in [`Scene::index`] or [`RestingNode::parent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SlotRef {
    Active(usize),
    Resting(usize),
}

#[inline]
pub(super) const fn decode_slot(raw: u32) -> Option<SlotRef> {
    if raw == NONE {
        None
    } else if (raw & RESTING_BIT) != 0 {
        Some(SlotRef::Resting((raw & RESTING_MASK) as usize))
    } else {
        Some(SlotRef::Active(raw as usize))
    }
}

#[inline]
pub(super) const fn encode_resting(idx: usize) -> u32 {
    debug_assert!(idx < (RESTING_MASK as usize));
    (idx as u32) | RESTING_BIT
}

/// Compact 56-byte record for a plain resting `Phase::Present` node.
/// Sibling and child indices are un-tagged indices into [`RestingStore::nodes`] (or `NONE`),
/// because the closed active prefix invariant guarantees no active node has a resting parent.
#[derive(Clone, Copy)]
pub(super) struct RestingNode {
    pub(super) id: NodeId,
    pub(super) frame: Rect,
    /// `NONE`, an active slot index (`0..`), or an encoded resting slot (`idx | RESTING_BIT`).
    pub(super) parent: u32,
    pub(super) first_child: u32,
    pub(super) last_child: u32,
    pub(super) next_sibling: u32,
    pub(super) prev_sibling: u32,
    pub(super) opacity: f32,
    pub(super) transition: TransitionId,
    pub(super) visual: VisualId,
    /// Matches [`RestingStore::current_epoch`] while unpresented; differs once presented.
    pub(super) unpresented_epoch: u16,
    pub(super) flags: u16,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<RestingNode>() == 56);
const _: () = assert!(core::mem::size_of::<RestingNode>() <= 56);

impl RestingNode {
    #[inline]
    pub(super) const fn is_alive(&self) -> bool {
        (self.flags & REST_ALIVE) != 0
    }

    #[inline]
    pub(super) const fn landed_identity(&self) -> bool {
        (self.flags & REST_LANDED_IDENTITY) != 0
    }

    #[inline]
    pub(super) const fn ancestor_presented(&self) -> bool {
        (self.flags & REST_ANCESTOR_PRESENTED) != 0
    }

    #[inline]
    pub(super) fn set_ancestor_presented(&mut self, on: bool) {
        if on {
            self.flags |= REST_ANCESTOR_PRESENTED;
        } else {
            self.flags &= !REST_ANCESTOR_PRESENTED;
        }
    }

    #[inline]
    pub(super) const fn has_pending_frame(&self) -> bool {
        (self.flags & REST_PENDING_FRAME) != 0
    }

    #[inline]
    pub(super) fn set_pending_frame(&mut self, on: bool) {
        if on {
            self.flags |= REST_PENDING_FRAME;
        } else {
            self.flags &= !REST_PENDING_FRAME;
        }
    }

    #[inline]
    pub(super) const fn has_subtree_pending(&self) -> bool {
        (self.flags & REST_SUBTREE_PENDING) != 0
    }

    #[inline]
    pub(super) fn set_subtree_pending(&mut self, on: bool) {
        if on {
            self.flags |= REST_SUBTREE_PENDING;
        } else {
            self.flags &= !REST_SUBTREE_PENDING;
        }
    }

    #[inline]
    pub(super) const fn has_edge_frame(&self) -> bool {
        (self.flags & REST_EDGE_FRAME) != 0
    }

    #[inline]
    pub(super) fn set_edge_frame(&mut self, on: bool) {
        if on {
            self.flags |= REST_EDGE_FRAME;
        } else {
            self.flags &= !REST_EDGE_FRAME;
        }
    }

    #[inline]
    pub(super) const fn is_parked(&self) -> bool {
        (self.flags & REST_PARKED) != 0
    }

    #[inline]
    pub(super) fn set_parked(&mut self, on: bool) {
        if on {
            self.flags |= REST_PARKED;
        } else {
            self.flags &= !REST_PARKED;
        }
    }

    #[inline]
    pub(super) fn display_frame(&self) -> Rect {
        if self.has_edge_frame() {
            Rect::read_lanes(&self.frame.edges())
        } else {
            self.frame
        }
    }
}

/// Side store owned by [`Scene`] holding all lazy resting nodes and their parent links.
pub(super) struct RestingStore {
    pub(super) nodes: Vec<RestingNode>,
    pub(super) births: Vec<u64>,
    pub(super) free: Vec<u32>,
    pub(super) root_head: u32,
    pub(super) root_tail: u32,
    /// For each active node carrying `FLAG_HAS_RESTING_CHILDREN`, its `(first_child, last_child)`
    /// doubly-linked list head/tail in `nodes`.
    pub(super) active_children: FxMap<u32, (u32, u32)>,
    /// Queued `LayoutAnim::INSTANT` / `land_frame` target rects for already-presented resting
    /// nodes, kept separate from `RestingNode::frame` until `frame()` / `present()` so pre-present
    /// pose queries and same-commit promotions still observe the last presented pose.
    pub(super) pending_frames: FxMap<u32, Rect>,
    /// O(1) generation-stamped active-slot marks for cascading active parents during mixed BFS.
    pub(super) cascaded_active_marks: Vec<u32>,
    pub(super) cascaded_active_gen: u32,
    /// Reusable BFS queue for `present_pending_resting` and `present_mixed_*`.
    pub(super) bfs_queue: VecDeque<present::RestingBfsItem>,
    /// Reusable parent-batched BFS queue for `present_pending_resting` fast paths 1-2.
    pub(super) batch_queue: Vec<batch::RestingBatch>,
    /// Reusable maximal pending-root buffer for `collect_maximal_pending_roots`.
    pub(super) pending_roots: Vec<u32>,
    /// Reusable `(depth, active_parent, resting_child)` seeds for `seed_marked_resting_bfs`.
    pub(super) active_seeds: Vec<(u32, u32, u32)>,
    /// Reusable `(depth, key, active_slot, had_pending)` queue for promoted resting children during
    /// mixed active/resting BFS presentation.
    pub(super) promoted_active: VecDeque<(u32, present::BfsKey, usize, bool)>,
    /// Reusable active-parent slot buffer for `seed_marked_resting_bfs`.
    pub(super) touched_active_parents: Vec<u32>,
    /// Reusable BFS queue for `promote_and_present_resting_subtree`.
    pub(super) promote_work: VecDeque<promote::PromoteWorkItem>,
    pub(super) live: usize,
    /// Non-zero epoch stamped on newly inserted resting nodes; bumped in O(1) on `frame()` /
    /// `present()` whenever `has_unpresented` is set.
    pub(super) current_epoch: u16,
    pub(super) has_unpresented: bool,
    /// True once a recycled slot linked out of increasing order inside any resting sibling list.
    pub(super) slots_reordered: bool,
}

impl RestingStore {
    pub(super) fn new() -> Self {
        Self {
            nodes: Vec::new(),
            births: Vec::new(),
            free: Vec::new(),
            root_head: NONE,
            root_tail: NONE,
            active_children: FxMap::default(),
            pending_frames: FxMap::default(),
            cascaded_active_marks: Vec::new(),
            cascaded_active_gen: 0,
            bfs_queue: VecDeque::new(),
            batch_queue: Vec::new(),
            pending_roots: Vec::new(),
            active_seeds: Vec::new(),
            promoted_active: VecDeque::new(),
            touched_active_parents: Vec::new(),
            promote_work: VecDeque::new(),
            live: 0,
            current_epoch: 1,
            has_unpresented: false,
            slots_reordered: false,
        }
    }

    #[inline]
    pub(super) const fn live_len(&self) -> usize {
        self.live
    }

    #[inline]
    pub(super) const fn is_presented(&self, rn: &RestingNode) -> bool {
        rn.unpresented_epoch != self.current_epoch
    }

    #[inline]
    pub(super) fn has_pending_frames(&self) -> bool {
        !self.pending_frames.is_empty()
    }

    /// Returns the resting node's current target frame (queued pending frame if any, else its
    /// last presented `frame`).
    #[inline]
    pub(super) fn target_frame(&self, r: usize) -> Rect {
        let rn = &self.nodes[r];
        if rn.has_pending_frame() {
            self.pending_frames.get(&(r as u32)).copied().unwrap_or(rn.frame)
        } else {
            rn.frame
        }
    }

    /// Queues an in-place instant frame update on an already-presented resting node without
    /// promoting it to active storage.
    #[inline]
    pub(super) fn queue_pending_frame(&mut self, r: usize, frame: Rect) {
        self.nodes[r].set_pending_frame(true);
        self.pending_frames.insert(r as u32, frame);
    }

    #[inline]
    pub(super) fn begin_cascaded_active_pass(&mut self) {
        if self.cascaded_active_gen == u32::MAX {
            self.cascaded_active_marks.fill(0);
            self.cascaded_active_gen = 1;
        } else {
            self.cascaded_active_gen += 1;
        }
    }

    #[inline]
    pub(super) fn mark_active_cascaded(&mut self, slot: usize) {
        if slot >= self.cascaded_active_marks.len() {
            self.cascaded_active_marks.resize(slot + 1, 0);
        }
        self.cascaded_active_marks[slot] = self.cascaded_active_gen;
    }

    #[inline]
    pub(super) fn is_active_cascaded(&self, slot: usize) -> bool {
        self.cascaded_active_marks.get(slot).copied() == Some(self.cascaded_active_gen)
    }

    /// Marks every unpresented resting node as presented in O(1) (with a rare `u16::MAX` wrap sweep).
    #[inline]
    pub(super) fn mark_all_presented(&mut self) {
        if !self.has_unpresented {
            return;
        }
        self.has_unpresented = false;
        if self.current_epoch == u16::MAX {
            for rn in &mut self.nodes {
                rn.unpresented_epoch = 0;
            }
            self.current_epoch = 1;
        } else {
            self.current_epoch += 1;
        }
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        self.nodes
            .capacity()
            .saturating_mul(size_of::<RestingNode>())
            .saturating_add(self.births.capacity().saturating_mul(size_of::<u64>()))
            .saturating_add(self.free.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(
                self.active_children
                    .capacity()
                    .saturating_mul(size_of::<(u32, (u32, u32))>() + 1),
            )
            .saturating_add(
                self.pending_frames
                    .capacity()
                    .saturating_mul(size_of::<(u32, Rect)>() + 1),
            )
            .saturating_add(
                self.cascaded_active_marks
                    .capacity()
                    .saturating_mul(size_of::<u32>()),
            )
            .saturating_add(
                self.bfs_queue
                    .capacity()
                    .saturating_mul(size_of::<present::RestingBfsItem>()),
            )
            .saturating_add(self.batch_queue.capacity().saturating_mul(size_of::<batch::RestingBatch>()))
            .saturating_add(self.pending_roots.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(
                self.active_seeds
                    .capacity()
                    .saturating_mul(size_of::<(u32, u32, u32)>()),
            )
            .saturating_add(
                self.promoted_active
                    .capacity()
                    .saturating_mul(size_of::<(u32, present::BfsKey, usize, bool)>()),
            )
            .saturating_add(self.touched_active_parents.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(
                self.promote_work
                    .capacity()
                    .saturating_mul(size_of::<promote::PromoteWorkItem>()),
            )
    }
}

/// Snapshot of an active parent's pose before `Scene::compute` updates it, used to detect whether
/// resting children must be promoted and to seed their previous pose for `same_paint_pose`.
#[derive(Clone, Copy)]
pub(super) struct PrevActivePose {
    pub(super) presented: bool,
    pub(super) origin_x: f64,
    pub(super) origin_y: f64,
    pub(super) rest_x: f64,
    pub(super) rest_y: f64,
    pub(super) origin_moving: bool,
    pub(super) parent_intent: u32,
}

/// Derived world-space pose of a presented resting node.
#[derive(Clone, Copy)]
pub(super) struct RestingPose {
    pub(super) origin_x64: f64,
    pub(super) origin_y64: f64,
    pub(super) rest_x64: f64,
    pub(super) rest_y64: f64,
    pub(super) moving: bool,
    pub(super) anc_moving: bool,
    pub(super) anc_parent_intent: u32,
}

impl Scene {
    /// Number of nodes materialized in full active `Scene::nodes` storage.
    #[inline]
    pub fn materialized_len(&self) -> usize {
        self.index.len().saturating_sub(self.resting.live_len())
    }

    /// Number of plain static nodes currently stored in lazy resting storage.
    #[inline]
    pub fn resting_len(&self) -> usize {
        self.resting.live_len()
    }

    /// Pre-reserves exact capacity in the lazy resting store and node index before a large initial
    /// static tree mount so bulk insertion avoids intermediate `Vec` doublings and hash rehashes.
    pub fn reserve_resting(&mut self, additional: usize) {
        if self.trace.is_some() || additional == 0 {
            return;
        }
        let need = self.resting.live_len().saturating_add(additional);
        if self.resting.nodes.capacity() < need {
            self.resting
                .nodes
                .reserve_exact(need.saturating_sub(self.resting.nodes.len()));
        }
        if self.resting.births.capacity() < need {
            self.resting.births.reserve_exact(need.saturating_sub(self.resting.births.len()));
        }
        let idx_need = self.index.len().saturating_add(additional);
        if self.index.capacity() < idx_need {
            self.index.reserve(idx_need.saturating_sub(self.index.len()));
        }
    }

    #[inline]
    pub(super) fn slot_ref(&self, id: NodeId) -> Option<SlotRef> {
        self.index.get(&id.0).copied().and_then(decode_slot)
    }

    /// Resolves `id` to its active `Scene::nodes` slot, promoting it (and its resting ancestors)
    /// if it currently lives in lazy resting storage.
    #[inline]
    pub(super) fn active_or_promote(&mut self, id: NodeId) -> Option<usize> {
        match self.slot_ref(id)? {
            SlotRef::Active(i) => Some(i),
            SlotRef::Resting(r) => Some(self.promote_resting(r)),
        }
    }

    /// Resolves `parent` (with optional `parent_slot` hint) to a validated active slot (`NONE` if
    /// root/missing), promoting a resting parent to preserve the closed active prefix invariant.
    pub(super) fn resolve_active_parent(&mut self, parent: Option<NodeId>, parent_slot: Option<u32>) -> u32 {
        let Some(pid) = parent else {
            return NONE;
        };
        if let Some(p) = parent_slot {
            match decode_slot(p) {
                Some(SlotRef::Active(ai))
                    if ai < self.nodes.len()
                        && self.nodes[ai].is_alive()
                        && self.nodes[ai].id == pid =>
                {
                    return p;
                }
                Some(SlotRef::Resting(ri))
                    if ri < self.resting.nodes.len()
                        && self.resting.nodes[ri].is_alive()
                        && self.resting.nodes[ri].id == pid =>
                {
                    return self.promote_resting(ri) as u32;
                }
                _ => {}
            }
        }
        match self.slot_ref(pid) {
            Some(SlotRef::Active(ai)) => ai as u32,
            Some(SlotRef::Resting(ri)) => self.promote_resting(ri) as u32,
            None => NONE,
        }
    }

    /// Resolves `parent` (with optional `parent_slot` hint) to a validated tagged handle
    /// (`NONE`, active slot, or encoded resting slot) without promoting a resting parent.
    fn resolve_any_parent(&self, parent: Option<NodeId>, parent_slot: Option<u32>) -> u32 {
        let Some(pid) = parent else {
            return NONE;
        };
        if let Some(p) = parent_slot {
            match decode_slot(p) {
                Some(SlotRef::Active(ai))
                    if ai < self.nodes.len()
                        && self.nodes[ai].is_alive()
                        && self.nodes[ai].id == pid =>
                {
                    return p;
                }
                Some(SlotRef::Resting(ri))
                    if ri < self.resting.nodes.len()
                        && self.resting.nodes[ri].is_alive()
                        && self.resting.nodes[ri].id == pid =>
                {
                    return p;
                }
                _ => {}
            }
        }
        self.index.get(&pid.0).copied().unwrap_or(NONE)
    }

    /// Lazy fast-path mount for a brand-new plain resting static node (`Mount::Initial`,
    /// `delay = 0.0`). Stores the node in compact 56-byte [`RestingNode`] storage without
    /// allocating a full `Scene::nodes` / `Scene::rests` slot or emitting into `Scene::out`.
    ///
    /// Falls back automatically to [`Self::insert_resting_child`] whenever motion tracing is
    /// active, the node rides a parent edge, has a custom transition anchor/reveal, mounts a
    /// custom transition while another presence transition is active, already holds a
    /// track in the animation store, or is already mounted in this scene.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_lazy_resting(
        &mut self,
        id: NodeId,
        parent: Option<NodeId>,
        parent_slot: Option<u32>,
        frame: Rect,
        opacity: f32,
        radius: Corners,
        fill: Color,
        transition: Option<Transition>,
        ride_trailing: bool,
        ride_vertical: f32,
    ) -> u32 {
        self.insert_resting_inner(
            id,
            parent,
            parent_slot,
            frame,
            opacity,
            radius,
            fill,
            transition,
            ride_trailing,
            ride_vertical,
            false,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert_resting_inner(
        &mut self,
        id: NodeId,
        parent: Option<NodeId>,
        parent_slot: Option<u32>,
        frame: Rect,
        opacity: f32,
        radius: Corners,
        fill: Color,
        transition: Option<Transition>,
        ride_trailing: bool,
        ride_vertical: f32,
        already_presented: bool,
        bump_gens: bool,
    ) -> u32 {
        if !bump_gens && let Some(&existing) = self.index.get(&id.0) {
            return existing;
        }
        let rv = if ride_vertical.is_finite() { ride_vertical.clamp(0.0, 1.0) } else { 0.0 };
        if self.trace.is_some()
            || ride_trailing
            || rv != 0.0
            || self.store.has_node_tracks(id)
        {
            return self.insert_resting_child(
                id,
                parent,
                parent_slot,
                frame,
                opacity,
                radius,
                fill,
                transition,
                ride_trailing,
                ride_vertical,
            );
        }
        if let Some(t) = transition {
            let ins = t.insertion.kit_rules(false);
            if self.presences.live_len() > 0
                || !is_default_anchor(ins.anchor)
                || ins.reveal.is_some()
            {
                return self.insert_resting_child(
                    id,
                    parent,
                    parent_slot,
                    frame,
                    opacity,
                    radius,
                    fill,
                    transition,
                    ride_trailing,
                    ride_vertical,
                );
            }
        }
        let parent_handle = self.resolve_any_parent(parent, parent_slot);
        let parent_cascades = match decode_slot(parent_handle) {
            None => false,
            Some(SlotRef::Active(ap)) => {
                let an = &self.nodes[ap];
                an.is_dirty() || an.cascades() || (!already_presented && !an.last.is_presented())
            }
            Some(SlotRef::Resting(pr)) => {
                if already_presented {
                    self.resting.nodes[pr].ancestor_presented()
                } else {
                    !self.resting.is_presented(&self.resting.nodes[pr])
                }
            }
        };
        let inserted = if self.index.contains_key(&id.0) {
            None
        } else {
            if bump_gens {
                self.mutation_gen = self.mutation_gen.wrapping_add(1);
                self.presence_gen = self.presence_gen.wrapping_add(1);
            }
            let (transition_id, landed_identity) = match transition {
                None => (self.transitions.intern_default_fresh(id), false),
                Some(t) => {
                    let tid = self.transitions.intern(id, t);
                    let ins = t.insertion.kit_rules(false);
                    let is_id = storage::fx_bits_eq(&phase::fx_of(&ins), &phase::FX_ID);
                    (tid, is_id)
                }
            };
            let visual = self.visuals.intern_fresh(id, radius, fill);
            let edge_flag = if !bump_gens && !rect_edges_roundtrip_exact(frame) {
                REST_EDGE_FRAME
            } else {
                0
            };
            let flags = REST_ALIVE
                | edge_flag
                | if landed_identity { REST_LANDED_IDENTITY } else { 0 }
                | if parent_cascades { REST_ANCESTOR_PRESENTED } else { 0 };
            debug_assert_ne!(self.resting.current_epoch, 0);
            let unpresented_epoch = if already_presented { 0 } else { self.resting.current_epoch };
            let rn = RestingNode {
                id,
                frame,
                parent: parent_handle,
                first_child: NONE,
                last_child: NONE,
                next_sibling: NONE,
                prev_sibling: NONE,
                opacity,
                transition: transition_id,
                visual,
                unpresented_epoch,
                flags,
            };
            let birth = self.alloc_birth();
            let r = match self.resting.free.pop() {
                Some(slot) => {
                    self.resting.nodes[slot as usize] = rn;
                    self.resting.births[slot as usize] = birth;
                    slot
                }
                None => {
                    let slot = self.resting.nodes.len() as u32;
                    arena::reserve_quarter_octave(&mut self.resting.nodes, 1);
                    arena::reserve_quarter_octave(&mut self.resting.births, 1);
                    self.resting.nodes.push(rn);
                    self.resting.births.push(birth);
                    slot
                }
            };
            self.resting.live += 1;
            if !already_presented {
                self.resting.has_unpresented = true;
            }
            let encoded = encode_resting(r as usize);
            debug_assert_eq!(self.resting_ext.get(r as usize).copied().unwrap_or(SCENE_NONE), SCENE_NONE);
            self.index.insert(id.0, encoded);
            Some((r, encoded))
        };
        let Some((r, encoded)) = inserted else {
            return self.insert_resting_child(
                id,
                parent,
                parent_slot,
                frame,
                opacity,
                radius,
                fill,
                transition,
                ride_trailing,
                ride_vertical,
            );
        };
        self.link_resting_child(r, parent_handle);
        encoded
    }

    pub(super) fn link_resting_child(&mut self, r: u32, parent_handle: u32) {
        match decode_slot(parent_handle) {
            None => {
                let tail = self.resting.root_tail;
                self.resting.nodes[r as usize].prev_sibling = tail;
                if tail == NONE {
                    self.resting.root_head = r;
                } else {
                    self.resting.slots_reordered |= r <= tail;
                    self.resting.nodes[tail as usize].next_sibling = r;
                }
                self.resting.root_tail = r;
            }
            Some(SlotRef::Resting(pr)) => {
                let tail = self.resting.nodes[pr].last_child;
                self.resting.nodes[r as usize].prev_sibling = tail;
                if tail == NONE {
                    self.resting.nodes[pr].first_child = r;
                } else {
                    self.resting.slots_reordered |= r <= tail;
                    self.resting.nodes[tail as usize].next_sibling = r;
                }
                self.resting.nodes[pr].last_child = r;
            }
            Some(SlotRef::Active(ap)) => {
                let ap_u32 = ap as u32;
                if let Some(&mut (_, ref mut tail)) = self.resting.active_children.get_mut(&ap_u32) {
                    let prev = *tail;
                    self.resting.slots_reordered |= r <= prev;
                    self.resting.nodes[r as usize].prev_sibling = prev;
                    self.resting.nodes[prev as usize].next_sibling = r;
                    *tail = r;
                } else {
                    self.resting.active_children.insert(ap_u32, (r, r));
                    self.nodes[ap].set_has_resting_children(true);
                }
            }
        }
    }

    pub(super) fn unlink_resting_node(&mut self, r: u32) {
        if self.resting.nodes[r as usize].is_parked() {
            debug_assert_eq!(self.resting.nodes[r as usize].parent, NONE);
            debug_assert_eq!(self.resting.nodes[r as usize].prev_sibling, NONE);
            debug_assert_eq!(self.resting.nodes[r as usize].next_sibling, NONE);
            return;
        }
        let parent_handle = self.resting.nodes[r as usize].parent;
        let prev = self.resting.nodes[r as usize].prev_sibling;
        let next = self.resting.nodes[r as usize].next_sibling;
        if prev != NONE {
            self.resting.nodes[prev as usize].next_sibling = next;
        }
        if next != NONE {
            self.resting.nodes[next as usize].prev_sibling = prev;
        }
        match decode_slot(parent_handle) {
            None => {
                if prev == NONE {
                    self.resting.root_head = next;
                }
                if next == NONE {
                    self.resting.root_tail = prev;
                }
            }
            Some(SlotRef::Resting(pr)) => {
                if prev == NONE {
                    self.resting.nodes[pr].first_child = next;
                }
                if next == NONE {
                    self.resting.nodes[pr].last_child = prev;
                }
            }
            Some(SlotRef::Active(ap)) => {
                let ap_u32 = ap as u32;
                if prev == NONE && next == NONE {
                    self.resting.active_children.remove(&ap_u32);
                    self.nodes[ap].set_has_resting_children(false);
                } else if let Some(pair) = self.resting.active_children.get_mut(&ap_u32) {
                    if prev == NONE {
                        pair.0 = next;
                    }
                    if next == NONE {
                        pair.1 = prev;
                    }
                }
            }
        }
        self.resting.nodes[r as usize].prev_sibling = NONE;
        self.resting.nodes[r as usize].next_sibling = NONE;
    }

    /// Unmounts a resting node and its entire resting subtree directly (no active promotion),
    /// reporting all removed IDs in `self.exited` (children before parents, matching `remove_now`).
    pub(super) fn remove_resting_node(&mut self, r: usize) {
        self.unlink_resting_node(r as u32);
        self.remove_resting_subtree_unlinked(r as u32);
    }

    /// Unmounts every direct resting child (and its resting subtree) of active node `i`.
    pub(super) fn remove_resting_children_of_active(&mut self, i: usize) {
        let Some((first, _last)) = self.resting.active_children.remove(&(i as u32)) else {
            self.nodes[i].set_has_resting_children(false);
            return;
        };
        self.nodes[i].set_has_resting_children(false);
        let mut c = first;
        while c != NONE {
            let next = self.resting.nodes[c as usize].next_sibling;
            self.remove_resting_subtree_unlinked(c);
            c = next;
        }
    }

    fn remove_resting_subtree_unlinked(&mut self, root: u32) {
        // Post-order iterative traversal so children are unmounted before their parents without
        // recursion depth risk on deep trees.
        let mut stack: Vec<(u32, bool)> = vec![(root, false)];
        while let Some((idx, visited)) = stack.pop() {
            if !visited {
                stack.push((idx, true));
                let mut c = self.resting.nodes[idx as usize].last_child;
                while c != NONE {
                    let prev = self.resting.nodes[c as usize].prev_sibling;
                    stack.push((c, false));
                    c = prev;
                }
                continue;
            }
            self.bump_mutation_gen();
            self.bump_presence_gen();
            let rn = self.resting.nodes[idx as usize];
            let id = rn.id;
            if rn.has_pending_frame() {
                self.resting.pending_frames.remove(&idx);
            }
            self.transitions.release(rn.transition, id);
            self.visuals.release(rn.visual, id);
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
            if rn.is_parked() {
                self.parked_resting_count -= 1;
            }
            self.unlink_resting_external_slot(idx as usize);
            self.index.remove(&id.0);
            let slot = &mut self.resting.nodes[idx as usize];
            slot.flags = 0;
            slot.parent = NONE;
            slot.first_child = NONE;
            slot.last_child = NONE;
            slot.next_sibling = NONE;
            slot.prev_sibling = NONE;
            self.resting.free.push(idx);
            self.resting.live -= 1;
            self.exited.push(id);
        }
        if self.resting.live == 0 {
            self.resting.slots_reordered = false;
        }
    }
}

#[cfg(test)]
#[path = "resting_tests.rs"]
mod tests;
