//! Lazy `O(1)` external-slot side tables, slot-remap compaction, and subtree parking for [`Scene`].
//!
//! All storage vectors start at zero capacity (`0 B` heap when unused), keeping [`Node`] (`128 B`)
//! and [`RestingNode`] (`56 B`) unchanged. When populated, `slot_to_scene` maps caller-owned
//! [`ExternalSlot`] indices directly to raw tagged handles (`active_idx`, `resting_idx |
//! RESTING_BIT`, or [`SCENE_NONE`]), while `active_ext` and `resting_ext` hold the inverse mapping
//! so promotion, unmount, and internal compaction stay `O(1)` per moved node.

use rune_alloc::SmallVec;

use super::resting::{RestingNode, arena};
use super::*;

/// External dense slot index owned by a caller (for example `TreeState`) for `O(1)` direct-index
/// lookups into [`Scene`], bypassing [`Scene`]'s internal `NodeId` index.
///
/// [`SCENE_NONE`] (`u32::MAX`) is reserved as the absent/unmapped sentinel.
pub type ExternalSlot = u32;

/// Sentinel value in [`Scene`]'s external-slot table and raw tagged slot handles denoting an
/// absent or unmapped slot (`u32::MAX`).
pub const SCENE_NONE: u32 = NONE;

impl Scene {
    /// Returns the raw tagged scene handle currently bound to `slot` (`active_idx`,
    /// `resting_idx | RESTING_BIT`, or [`SCENE_NONE`] if unbound or out of bounds) in a single
    /// slice load.
    #[inline]
    pub fn slot_raw(&self, slot: ExternalSlot) -> u32 {
        self.slot_to_scene.get(slot as usize).copied().unwrap_or(SCENE_NONE)
    }

    /// Returns the [`ExternalSlot`] currently bound to `id`, or `None` if `id` is absent or has
    /// no external slot binding.
    #[inline]
    pub fn external_slot_of(&self, id: NodeId) -> Option<ExternalSlot> {
        let raw = self.index.get(&id.0).copied()?;
        let ext = self.reverse_external_slot(raw);
        (ext != SCENE_NONE).then_some(ext)
    }

    /// Binds external `slot` to `id` for `O(1)` direct-index queries and mutations.
    ///
    /// Any prior binding on `slot` (to another node) or on `id` (to another external slot) is
    /// replaced cleanly so the forward and reverse maps remain a bijection. If `id` is not
    /// currently mounted in `self`, clears `slot` (a zero-allocation no-op when already unbound).
    ///
    /// # Panics
    /// Panics if `slot == SCENE_NONE`.
    pub fn set_external_slot(&mut self, id: NodeId, slot: ExternalSlot) {
        assert_ne!(slot, SCENE_NONE, "external slot cannot be SCENE_NONE");
        let raw = self.index.get(&id.0).copied().unwrap_or(SCENE_NONE);
        if raw == SCENE_NONE {
            self.clear_external_slot(slot);
            return;
        }
        self.bind_raw_external_slot(raw, slot);
    }

    /// Removes any external-slot binding at `slot`. Zero-allocation no-op when `slot` is
    /// [`SCENE_NONE`], out of bounds, or already unbound.
    pub fn clear_external_slot(&mut self, slot: ExternalSlot) {
        if slot == SCENE_NONE {
            return;
        }
        let Some(entry) = self.slot_to_scene.get_mut(slot as usize) else {
            return;
        };
        let prev_raw = *entry;
        if prev_raw == SCENE_NONE {
            return;
        }
        *entry = SCENE_NONE;
        self.clear_reverse_external_slot(prev_raw);
    }

    /// Lazy fast-path mount identical to [`Self::insert_lazy_resting`], additionally binding the
    /// mounted node directly to `ext_slot` without a second `SceneIndex` lookup.
    ///
    /// # Panics
    /// Panics if `ext_slot == SCENE_NONE`.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_lazy_resting_with_slot(
        &mut self,
        ext_slot: ExternalSlot,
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
        assert_ne!(ext_slot, SCENE_NONE, "external slot cannot be SCENE_NONE");
        let raw = self.insert_lazy_resting(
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
        if raw != SCENE_NONE {
            self.bind_raw_external_slot(raw, ext_slot);
        }
        raw
    }

    /// Materializes a previously implicit-static node directly into compact [`RestingNode`]
    /// storage as **already presented**, binding it to `ext_slot` without bumping `presence_gen`
    /// or `mutation_gen` and without queueing a `pending_frames` entry.
    ///
    /// # Panics
    /// Panics if `ext_slot == SCENE_NONE`.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_presented_resting_with_slot(
        &mut self,
        ext_slot: ExternalSlot,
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
        assert_ne!(ext_slot, SCENE_NONE, "external slot cannot be SCENE_NONE");
        self.insert_implicit_resting(
            Some(ext_slot),
            true,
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
        )
    }

    /// Quietly materializes an implicit-static node into [`RestingNode`] storage without bumping
    /// `presence_gen` or `mutation_gen`. When `already_presented` is `true`, marks the node
    /// presented (`unpresented_epoch != current_epoch`); when `ext_slot` is `Some`, binds it.
    /// Idempotent when `id` is already mounted in `self`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn insert_implicit_resting(
        &mut self,
        ext_slot: Option<ExternalSlot>,
        already_presented: bool,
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
        if let Some(slot) = ext_slot {
            assert_ne!(slot, SCENE_NONE, "external slot cannot be SCENE_NONE");
        }
        let raw = self.insert_resting_inner(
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
            already_presented,
            false,
        );
        if raw != SCENE_NONE
            && let Some(slot) = ext_slot
        {
            self.bind_raw_external_slot(raw, slot);
        }
        raw
    }

    /// Remaps all bound external slots according to `remap` (`old_slot -> new_slot`), matching
    /// `TreeState::apply_slot_remap_table` semantics: entries equal to `u32::MAX` or `>= new_len`
    /// are dropped (clearing the node's reverse mapping without unmounting the node from `Scene`).
    ///
    /// Handles arbitrary swaps, chains, and cycles without aliasing. Zero-allocation no-op when
    /// no external slots are bound or when `remap` is an identity mapping covering all bound slots.
    pub fn remap_external_slots(&mut self, remap: &[u32], new_len: usize) {
        if self.slot_to_scene.is_empty() {
            return;
        }
        let old_len = self.slot_to_scene.len();
        if remap.is_empty() && new_len >= old_len {
            return;
        }
        let is_identity = remap.len() >= old_len
            && new_len >= old_len
            && remap[..old_len]
                .iter()
                .enumerate()
                .all(|(i, &r)| u32::try_from(i).is_ok_and(|u| r == u));
        if is_identity {
            return;
        }
        let mut next_len = 0usize;
        if new_len > 0 {
            for (old, &raw) in self.slot_to_scene.iter().enumerate() {
                if raw == SCENE_NONE {
                    continue;
                }
                if let Some(&new) = remap.get(old)
                    && new != SCENE_NONE
                    && (new as usize) < new_len
                {
                    next_len = next_len.max(new as usize + 1);
                }
            }
        }
        let old_slots = core::mem::take(&mut self.slot_to_scene);
        if next_len == 0 {
            if self.active_ext.capacity() > 0 {
                self.active_ext = Vec::new();
            }
            if self.resting_ext.capacity() > 0 {
                self.resting_ext = Vec::new();
            }
            return;
        }
        let mut next = vec![SCENE_NONE; next_len];
        for (old, raw) in old_slots.into_iter().enumerate() {
            if raw == SCENE_NONE {
                continue;
            }
            if let Some(&new) = remap.get(old)
                && new != SCENE_NONE
                && (new as usize) < new_len
            {
                let evicted = next[new as usize];
                debug_assert_eq!(
                    evicted, SCENE_NONE,
                    "remap_external_slots target slot {new} collision"
                );
                if evicted != SCENE_NONE {
                    self.clear_reverse_external_slot(evicted);
                }
                next[new as usize] = raw;
                self.set_reverse_external_slot(raw, new);
            } else {
                self.clear_reverse_external_slot(raw);
            }
        }
        self.slot_to_scene = next;
    }

    /// Returns `true` when any active or resting subtree is currently parked in `self`.
    #[inline]
    #[doc(hidden)]
    pub const fn has_parked(&self) -> bool {
        self.parked_active_count != 0 || self.parked_resting_count != 0
    }

    /// Returns the `NodeId` currently bound to `slot`, or `None` when unbound.
    #[inline]
    #[doc(hidden)]
    pub fn external_slot_id(&self, slot: ExternalSlot) -> Option<NodeId> {
        Some(self.node_id_of_slot_ref(self.slot_ref_by_ext(slot)?))
    }

    /// Returns `true` when `id` is live in `self` and belongs to a parked subtree.
    #[inline]
    #[doc(hidden)]
    pub fn is_parked_id(&self, id: NodeId) -> bool {
        if !self.has_parked() {
            return false;
        }
        match self.slot_ref(id) {
            Some(SlotRef::Active(i)) => self.is_active_in_parked_subtree(i),
            Some(SlotRef::Resting(r)) => self.is_resting_in_parked_subtree(r),
            None => false,
        }
    }

    /// Unmounts the parked subtree node bound to `slot` if `slot` is currently parked, returning `true`.
    #[inline]
    #[doc(hidden)]
    pub fn unmount_parked_slot(&mut self, slot: ExternalSlot) -> bool {
        if !self.is_parked_slot(slot) {
            return false;
        }
        if let Some(id) = self.external_slot_id(slot) {
            self.unmount(id);
            return true;
        }
        false
    }

    /// Unmounts `id` if `id` is currently inside a parked subtree, returning `true`.
    #[inline]
    #[doc(hidden)]
    pub fn unmount_parked_id(&mut self, id: NodeId) -> bool {
        if !self.is_parked_id(id) {
            return false;
        }
        self.unmount(id);
        true
    }

    /// Returns `true` when `slot` is bound to a live node that is either a parked subtree root or
    /// descends from one.
    #[inline]
    pub fn is_parked_slot(&self, slot: ExternalSlot) -> bool {
        if self.parked_active_count == 0 && self.parked_resting_count == 0 {
            return false;
        }
        match self.slot_ref_by_ext(slot) {
            Some(SlotRef::Active(i)) => self.is_active_in_parked_subtree(i),
            Some(SlotRef::Resting(r)) => self.is_resting_in_parked_subtree(r),
            None => false,
        }
    }

    /// Detaches the subtree rooted at `root_slot` from active root/child lists and presentation
    /// without unmounting its nodes, preserving them for [`Self::unpark_subtree`].
    ///
    /// Returns `false` (no-op) when `root_slot` is unbound ([`SCENE_NONE`]) or already inside a
    /// parked subtree. For active subtrees with live tracks or `Phase::Exiting` descendants,
    /// freezes per-node clocks at `0.0` (saving prior scales) and hides exiting IDs from
    /// [`Self::exiting`] until unparked.
    pub fn park_subtree(&mut self, root_slot: ExternalSlot) -> bool {
        match self.slot_ref_by_ext(root_slot) {
            None => false,
            Some(SlotRef::Active(i)) => {
                if !self.nodes[i].is_alive() || self.is_active_in_parked_subtree(i) {
                    return false;
                }
                self.unlink_active_node(i);
                self.nodes[i].set_parked(true);
                self.parked_active_count += 1;
                self.order_dirty = true;
                if self.store.track_len() > 0 || !self.exiting.is_empty() {
                    self.suspend_active_subtree(i);
                }
                true
            }
            Some(SlotRef::Resting(r)) => {
                if !self.resting.nodes[r].is_alive() || self.is_resting_in_parked_subtree(r) {
                    return false;
                }
                self.unlink_resting_node(r as u32);
                let rn = &mut self.resting.nodes[r];
                rn.parent = NONE;
                rn.set_parked(true);
                self.parked_resting_count += 1;
                true
            }
        }
    }

    /// Re-attaches a parked subtree root at `root_slot` under `parent_slot` (or as a scene root
    /// when `parent_slot` is `None` or unbound), restoring frozen clocks/exiting entries and
    /// marking the root dirty so the next [`Self::frame`] or [`Self::present`] refreshes poses.
    ///
    /// When unparking an active root beneath a resting parent, promotes the resting parent (and
    /// its resting ancestors) to preserve the closed active prefix invariant. Returns `false`
    /// when `root_slot` is unbound, is not a parked root, or `parent_slot` would introduce a cycle.
    pub fn unpark_subtree(&mut self, root_slot: ExternalSlot, parent_slot: Option<ExternalSlot>) -> bool {
        match self.slot_ref_by_ext(root_slot) {
            None => false,
            Some(SlotRef::Active(i)) => {
                if !self.nodes[i].is_alive() || !self.nodes[i].is_parked() {
                    return false;
                }
                let active_parent = match parent_slot.and_then(|ps| self.slot_ref_by_ext(ps)) {
                    None => NONE,
                    Some(SlotRef::Active(ap)) => {
                        if !self.nodes[ap].is_alive() || ap == i || self.is_active_descendant_of(ap, i) {
                            return false;
                        }
                        ap as u32
                    }
                    Some(SlotRef::Resting(pr)) => {
                        if !self.resting.nodes[pr].is_alive() || self.is_resting_descendant_of_active(pr, i) {
                            return false;
                        }
                        self.promote_resting(pr) as u32
                    }
                };
                self.nodes[i].set_parked(false);
                self.parked_active_count -= 1;
                self.link_active_child(i as u32, active_parent);
                self.order_dirty = true;
                self.active_order_unsorted = true;
                let still_parked = self.is_active_in_parked_subtree(i);
                self.resume_active_subtree(i, still_parked);
                true
            }
            Some(SlotRef::Resting(r)) => {
                if !self.resting.nodes[r].is_alive() || !self.resting.nodes[r].is_parked() {
                    return false;
                }
                let (parent_handle, parent_presented) = match parent_slot.and_then(|ps| self.slot_ref_by_ext(ps)) {
                    None => (NONE, true),
                    Some(SlotRef::Active(ap)) => {
                        if !self.nodes[ap].is_alive() {
                            return false;
                        }
                        (ap as u32, self.nodes[ap].last.is_presented())
                    }
                    Some(SlotRef::Resting(pr)) => {
                        if !self.resting.nodes[pr].is_alive()
                            || pr == r
                            || self.is_resting_descendant_of_resting(pr, r)
                        {
                            return false;
                        }
                        (encode_resting(pr), self.resting_is_presented(pr))
                    }
                };
                let rn = &mut self.resting.nodes[r];
                rn.set_parked(false);
                rn.parent = parent_handle;
                rn.prev_sibling = NONE;
                rn.next_sibling = NONE;
                self.parked_resting_count -= 1;
                self.link_resting_child(r as u32, parent_handle);
                self.resting.slots_reordered = true;
                if parent_presented {
                    if self.resting.is_presented(&self.resting.nodes[r])
                        && !self.resting.nodes[r].has_pending_frame()
                    {
                        let frame = self.resting.nodes[r].frame;
                        self.resting.queue_pending_frame(r, frame);
                    }
                } else {
                    self.land_resting_subtree_unpresented(r);
                }
                true
            }
        }
    }

    #[inline]
    pub(in crate::scene) fn slot_ref_by_ext(&self, slot: ExternalSlot) -> Option<SlotRef> {
        decode_slot(self.slot_raw(slot))
    }

    #[inline]
    pub(in crate::scene) fn node_id_of_slot_ref(&self, slot: SlotRef) -> NodeId {
        match slot {
            SlotRef::Active(i) => self.nodes[i].id,
            SlotRef::Resting(r) => self.resting.nodes[r].id,
        }
    }

    #[inline]
    fn reverse_external_slot(&self, raw: u32) -> u32 {
        match decode_slot(raw) {
            Some(SlotRef::Active(i)) => self.active_ext.get(i).copied().unwrap_or(SCENE_NONE),
            Some(SlotRef::Resting(r)) => self.resting_ext.get(r).copied().unwrap_or(SCENE_NONE),
            None => SCENE_NONE,
        }
    }

    #[inline]
    fn set_reverse_external_slot(&mut self, raw: u32, slot: ExternalSlot) {
        match decode_slot(raw) {
            Some(SlotRef::Active(i)) => {
                if i >= self.active_ext.len() {
                    let add = (i + 1) - self.active_ext.len();
                    arena::reserve_quarter_octave(&mut self.active_ext, add);
                    self.active_ext.resize(i + 1, SCENE_NONE);
                }
                self.active_ext[i] = slot;
            }
            Some(SlotRef::Resting(r)) => {
                if r >= self.resting_ext.len() {
                    let add = (r + 1) - self.resting_ext.len();
                    arena::reserve_quarter_octave(&mut self.resting_ext, add);
                    self.resting_ext.resize(r + 1, SCENE_NONE);
                }
                self.resting_ext[r] = slot;
            }
            None => {}
        }
    }

    #[inline]
    fn clear_reverse_external_slot(&mut self, raw: u32) {
        match decode_slot(raw) {
            Some(SlotRef::Active(i)) => {
                if let Some(entry) = self.active_ext.get_mut(i) {
                    *entry = SCENE_NONE;
                }
            }
            Some(SlotRef::Resting(r)) => {
                if let Some(entry) = self.resting_ext.get_mut(r) {
                    *entry = SCENE_NONE;
                }
            }
            None => {}
        }
    }

    fn bind_raw_external_slot(&mut self, raw: u32, slot: ExternalSlot) {
        let ext = slot as usize;
        if self.slot_to_scene.get(ext).copied() == Some(raw) {
            return;
        }
        if let Some(entry) = self.slot_to_scene.get_mut(ext) {
            let prev_raw = *entry;
            if prev_raw != SCENE_NONE {
                *entry = SCENE_NONE;
                self.clear_reverse_external_slot(prev_raw);
            }
        }
        let prev_ext = self.reverse_external_slot(raw);
        if prev_ext != SCENE_NONE {
            debug_assert_ne!(prev_ext, slot);
            if let Some(prev_entry) = self.slot_to_scene.get_mut(prev_ext as usize) {
                *prev_entry = SCENE_NONE;
            }
        }
        if ext >= self.slot_to_scene.len() {
            let add = (ext + 1) - self.slot_to_scene.len();
            arena::reserve_quarter_octave(&mut self.slot_to_scene, add);
            self.slot_to_scene.resize(ext + 1, SCENE_NONE);
        }
        self.slot_to_scene[ext] = raw;
        self.set_reverse_external_slot(raw, slot);
    }

    #[inline]
    pub(in crate::scene) fn unlink_active_external_slot(&mut self, i: usize) {
        if self.active_ext.is_empty() {
            return;
        }
        let Some(entry) = self.active_ext.get_mut(i) else {
            return;
        };
        let ext = *entry;
        if ext == SCENE_NONE {
            return;
        }
        *entry = SCENE_NONE;
        if let Some(slot_entry) = self.slot_to_scene.get_mut(ext as usize) {
            *slot_entry = SCENE_NONE;
        }
    }

    #[inline]
    pub(in crate::scene) fn unlink_resting_external_slot(&mut self, r: usize) {
        if self.resting_ext.is_empty() {
            return;
        }
        let Some(entry) = self.resting_ext.get_mut(r) else {
            return;
        };
        let ext = *entry;
        if ext == SCENE_NONE {
            return;
        }
        *entry = SCENE_NONE;
        if let Some(slot_entry) = self.slot_to_scene.get_mut(ext as usize) {
            *slot_entry = SCENE_NONE;
        }
    }

    #[inline]
    pub(in crate::scene) fn move_external_slot_resting_to_active(&mut self, r: usize, active_slot: u32) {
        if self.resting_ext.is_empty() {
            return;
        }
        let Some(entry) = self.resting_ext.get_mut(r) else {
            return;
        };
        let ext = *entry;
        if ext == SCENE_NONE {
            return;
        }
        *entry = SCENE_NONE;
        let i = active_slot as usize;
        if i >= self.active_ext.len() {
            let add = (i + 1) - self.active_ext.len();
            arena::reserve_quarter_octave(&mut self.active_ext, add);
            self.active_ext.resize(i + 1, SCENE_NONE);
        }
        debug_assert_eq!(self.active_ext[i], SCENE_NONE);
        self.active_ext[i] = ext;
        self.slot_to_scene[ext as usize] = active_slot;
    }

    pub(in crate::scene) fn remap_active_external_slots(&mut self, remap: &[u32]) {
        if self.active_ext.is_empty() {
            return;
        }
        let old_ext = core::mem::take(&mut self.active_ext);
        let mut max_plus_one = 0usize;
        for (old_i, &ext) in old_ext.iter().enumerate() {
            if ext != SCENE_NONE
                && let Some(&new_i) = remap.get(old_i)
                && new_i != NONE
            {
                max_plus_one = max_plus_one.max(new_i as usize + 1);
            }
        }
        if max_plus_one == 0 {
            return;
        }
        let mut next = vec![SCENE_NONE; max_plus_one];
        for (old_i, ext) in old_ext.into_iter().enumerate() {
            if ext != SCENE_NONE
                && let Some(&new_i) = remap.get(old_i)
                && new_i != NONE
            {
                debug_assert!((new_i as usize) < self.nodes.len());
                next[new_i as usize] = ext;
                self.slot_to_scene[ext as usize] = new_i;
            }
        }
        self.active_ext = next;
    }

    pub(in crate::scene) fn remap_resting_external_slots(&mut self, remap: &[u32]) {
        if self.resting_ext.is_empty() {
            return;
        }
        let old_ext = core::mem::take(&mut self.resting_ext);
        let mut max_plus_one = 0usize;
        for (old_r, &ext) in old_ext.iter().enumerate() {
            if ext != SCENE_NONE
                && let Some(&new_r) = remap.get(old_r)
                && new_r != NONE
            {
                max_plus_one = max_plus_one.max(new_r as usize + 1);
            }
        }
        if max_plus_one == 0 {
            return;
        }
        let mut next = vec![SCENE_NONE; max_plus_one];
        for (old_r, ext) in old_ext.into_iter().enumerate() {
            if ext != SCENE_NONE
                && let Some(&new_r) = remap.get(old_r)
                && new_r != NONE
            {
                debug_assert!((new_r as usize) < self.resting.nodes.len());
                next[new_r as usize] = ext;
                self.slot_to_scene[ext as usize] = encode_resting(new_r as usize);
            }
        }
        self.resting_ext = next;
    }

    pub(in crate::scene) fn shrink_external_slots(&mut self) {
        trim_ext_vec(&mut self.slot_to_scene);
        if self.slot_to_scene.is_empty() {
            if self.active_ext.capacity() > 0 {
                self.active_ext = Vec::new();
            }
            if self.resting_ext.capacity() > 0 {
                self.resting_ext = Vec::new();
            }
        } else {
            trim_ext_vec(&mut self.active_ext);
            trim_ext_vec(&mut self.resting_ext);
        }
        if self.parked_exiting.is_empty() {
            if self.parked_exiting.capacity() > 0 {
                self.parked_exiting = Vec::new();
            }
        } else {
            let cap = self.parked_exiting.len().saturating_mul(2).max(16);
            if self.parked_exiting.capacity() > cap {
                self.parked_exiting.shrink_to(cap);
            }
        }
        if self.parked_clocks.is_empty() {
            if self.parked_clocks.capacity() > 0 {
                self.parked_clocks = FxMap::default();
            }
        } else {
            let target = self.parked_clocks.len().saturating_mul(2).max(16);
            if self.parked_clocks.capacity() > target.saturating_mul(2) {
                self.parked_clocks.shrink_to(target);
            }
        }
    }

    #[inline]
    pub(in crate::scene) fn is_active_in_parked_subtree_parts(nodes: &[Node], mut i: usize) -> bool {
        loop {
            let n = &nodes[i];
            if n.is_parked() {
                return true;
            }
            if n.parent == NONE {
                return false;
            }
            i = n.parent as usize;
        }
    }

    #[inline]
    pub(in crate::scene) fn is_active_in_parked_subtree(&self, i: usize) -> bool {
        self.parked_active_count > 0 && Self::is_active_in_parked_subtree_parts(&self.nodes, i)
    }

    #[inline]
    pub(in crate::scene) fn is_resting_in_parked_subtree_parts(
        nodes: &[Node],
        resting_nodes: &[RestingNode],
        parked_active_count: u32,
        mut r: usize,
    ) -> bool {
        loop {
            let rn = &resting_nodes[r];
            if rn.is_parked() {
                return true;
            }
            match decode_slot(rn.parent) {
                None => return false,
                Some(SlotRef::Resting(pr)) => r = pr,
                Some(SlotRef::Active(ap)) => {
                    return parked_active_count > 0 && Self::is_active_in_parked_subtree_parts(nodes, ap);
                }
            }
        }
    }

    #[inline]
    pub(in crate::scene) fn is_resting_in_parked_subtree(&self, r: usize) -> bool {
        (self.parked_resting_count > 0 || self.parked_active_count > 0)
            && Self::is_resting_in_parked_subtree_parts(
                &self.nodes,
                &self.resting.nodes,
                self.parked_active_count,
                r,
            )
    }

    #[inline]
    pub(in crate::scene) fn has_unparked_pending_resting_frames(&self) -> bool {
        if !self.resting.has_pending_frames() {
            return false;
        }
        if self.parked_resting_count == 0 && self.parked_active_count == 0 {
            return true;
        }
        self.resting.pending_frames.keys().any(|&r| {
            let ri = r as usize;
            self.resting.nodes[ri].is_alive() && !self.is_resting_in_parked_subtree(ri)
        })
    }

    #[inline]
    pub(in crate::scene) fn freeze_parked_node_clock(&mut self, id: NodeId) {
        let prev = self.store.node_time_scale(id);
        if prev != 0.0 {
            self.parked_clocks.entry(id.0).or_insert(prev);
            self.store.set_node_time_scale(id, 0.0);
        }
    }

    fn suspend_active_subtree(&mut self, root: usize) {
        let mut stack: SmallVec<u32, 32> = SmallVec::new();
        stack.push(root as u32);
        while let Some(slot) = stack.pop() {
            let i = slot as usize;
            let id = self.nodes[i].id;
            if self.store.has_node_tracks(id) {
                self.freeze_parked_node_clock(id);
            }
            if !self.exiting.is_empty()
                && self.presence_exiting(i)
                && let Some(k) = self.exiting.iter().position(|&x| x == id)
            {
                self.exiting.swap_remove(k);
                self.parked_exiting.push(id);
            }
            let mut c = self.nodes[i].first_child;
            while c != NONE {
                stack.push(c);
                c = self.nodes[c as usize].next_sibling;
            }
        }
    }

    fn resume_active_subtree(&mut self, root: usize, still_parked: bool) {
        let mut stack: SmallVec<u32, 32> = SmallVec::new();
        stack.push(root as u32);
        while let Some(slot) = stack.pop() {
            let i = slot as usize;
            let id = self.nodes[i].id;
            if !still_parked {
                if !self.parked_clocks.is_empty()
                    && let Some(prev) = self.parked_clocks.remove(&id.0)
                {
                    self.store.set_node_time_scale(id, prev);
                }
                if !self.parked_exiting.is_empty()
                    && self.presence_exiting(i)
                    && let Some(k) = self.parked_exiting.iter().position(|&x| x == id)
                {
                    self.parked_exiting.swap_remove(k);
                    self.exiting.push(id);
                }
            }
            let was_dirty = self.nodes[i].is_dirty();
            let was_paint = self.nodes[i].is_paint_dirty();
            self.nodes[i].clear_present_dirty();
            if still_parked {
                if i == root || was_dirty {
                    self.nodes[i].set_dirty(true);
                } else if was_paint {
                    self.nodes[i].set_paint_dirty(true);
                }
            } else if i == root || was_dirty {
                self.mark_dirty(i);
            } else if was_paint {
                self.mark_changed(i, prop::FILL.id);
            }
            let mut c = self.nodes[i].first_child;
            while c != NONE {
                stack.push(c);
                c = self.nodes[c as usize].next_sibling;
            }
        }
    }

    fn is_active_descendant_of(&self, mut cur: usize, ancestor: usize) -> bool {
        while self.nodes[cur].parent != NONE {
            let p = self.nodes[cur].parent as usize;
            if p == ancestor {
                return true;
            }
            cur = p;
        }
        false
    }

    fn is_resting_descendant_of_active(&self, mut cur: usize, ancestor: usize) -> bool {
        loop {
            match decode_slot(self.resting.nodes[cur].parent) {
                None => return false,
                Some(SlotRef::Resting(pr)) => cur = pr,
                Some(SlotRef::Active(ap)) => return ap == ancestor || self.is_active_descendant_of(ap, ancestor),
            }
        }
    }

    fn is_resting_descendant_of_resting(&self, mut cur: usize, ancestor: usize) -> bool {
        while let Some(SlotRef::Resting(pr)) = decode_slot(self.resting.nodes[cur].parent) {
            if pr == ancestor {
                return true;
            }
            cur = pr;
        }
        false
    }

    fn land_resting_subtree_unpresented(&mut self, root: usize) {
        let current_epoch = self.resting.current_epoch;
        debug_assert_ne!(current_epoch, 0);
        let mut stack: SmallVec<u32, 32> = SmallVec::new();
        stack.push(root as u32);
        let mut changed = false;
        while let Some(slot) = stack.pop() {
            let ri = slot as usize;
            if self.resting.nodes[ri].has_pending_frame() {
                if let Some(pf) = self.resting.pending_frames.remove(&slot) {
                    let rn = &mut self.resting.nodes[ri];
                    changed |= rn.frame != pf;
                    rn.frame = pf;
                    rn.set_edge_frame(!rect_edges_roundtrip_exact(pf));
                }
                self.resting.nodes[ri].set_pending_frame(false);
            }
            let rn = &mut self.resting.nodes[ri];
            rn.set_subtree_pending(false);
            rn.set_ancestor_presented(true);
            rn.unpresented_epoch = current_epoch;
            let mut c = rn.first_child;
            while c != NONE {
                stack.push(c);
                c = self.resting.nodes[c as usize].next_sibling;
            }
        }
        self.resting.has_unpresented = true;
        if changed {
            self.bump_frame_land_gen();
        }
    }
}

fn trim_ext_vec(v: &mut Vec<u32>) {
    if v.is_empty() && v.capacity() == 0 {
        return;
    }
    let new_len = v.iter().rposition(|&x| x != SCENE_NONE).map_or(0, |last| last + 1);
    v.truncate(new_len);
    if new_len == 0 {
        if v.capacity() > 0 {
            *v = Vec::new();
        }
    } else if v.capacity() > new_len {
        v.shrink_to_fit();
    }
}
