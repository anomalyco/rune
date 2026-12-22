//! Reusable per-update scratch buffers owned by [`super::A11yTree`] for changed-slot
//! classification, flat child-CSR construction in `walk::build_with_scratch`, temporary text-node
//! staging, delta/scroll `live_slots` lookup, `modal_keep` retention, and `remove_stack` traversal.

#![forbid(unsafe_code)]

use rune_a11y::{Node as AkNode, NodeId as AkId};
use rune_core::fx::FxHashSet;

use super::cache::OVERSIZED_FLOOR;
use super::cache::hash::{clear_cap, is_hash_oversized, target_cap, vec_bytes};

/// Persistent reusable scratch buffers owned by [`super::A11yTree`].
///
/// Every collection stays at `len() == 0` between updates while retaining backing capacity under
/// the same `2x` hysteresis (floored at [`OVERSIZED_FLOOR`] / `hash_usable_cap`) used by
/// `WalkCache` and `KeyIndexCache`, and releases all capacity in [`Self::rest`].
#[derive(Default)]
#[doc(hidden)]
pub struct BuildScratch {
    pub(super) slot_bucket: Vec<u32>,
    pub(super) child_offsets: Vec<u32>,
    pub(super) child_cursor: Vec<u32>,
    pub(super) child_ids: Vec<AkId>,
    pub(super) elem_kids: Vec<(u64, u32)>,
    pub(super) text_out: Vec<(AkId, AkNode)>,
    pub(super) live_slots: FxHashSet<u64>,
    pub(super) modal_keep: FxHashSet<u64>,
    pub(super) remove_stack: Vec<AkId>,
}

impl BuildScratch {
    #[inline]
    pub(super) fn clear_build(&mut self) {
        self.slot_bucket.clear();
        self.child_offsets.clear();
        self.child_cursor.clear();
        self.child_ids.clear();
        self.text_out.clear();
    }

    /// Approximate Rust heap bytes currently owned by these retained scratch buffers.
    #[inline]
    #[doc(hidden)]
    pub fn heap_bytes(&self) -> usize {
        vec_bytes(&self.slot_bucket)
            + vec_bytes(&self.child_offsets)
            + vec_bytes(&self.child_cursor)
            + vec_bytes(&self.child_ids)
            + vec_bytes(&self.elem_kids)
            + vec_bytes(&self.text_out)
            + self.live_slots.capacity().saturating_mul(std::mem::size_of::<u64>())
            + self.modal_keep.capacity().saturating_mul(std::mem::size_of::<u64>())
            + vec_bytes(&self.remove_stack)
    }

    #[inline]
    pub(super) fn is_oversized(&self, live_slots: usize, live_kids: usize, live_modal: usize) -> bool {
        let s_thresh = live_slots.saturating_mul(2).max(OVERSIZED_FLOOR);
        let k_thresh = live_kids.saturating_mul(2).max(OVERSIZED_FLOOR);
        self.slot_bucket.capacity() > s_thresh
            || self.child_offsets.capacity() > s_thresh
            || self.child_cursor.capacity() > s_thresh
            || self.child_ids.capacity() > k_thresh
            || self.elem_kids.capacity() > s_thresh
            || self.remove_stack.capacity() > k_thresh
            || is_hash_oversized(self.live_slots.capacity(), live_slots, 64)
            || is_hash_oversized(self.modal_keep.capacity(), live_modal, 16)
    }

    /// Trims the transient `text_out` staging buffer independently so a single multi-line text
    /// node never triggers `A11yTree::shrink_buffers` and flushes `line_cache`.
    #[inline]
    pub(super) fn trim_text_out(&mut self) {
        self.text_out.clear();
        if self.text_out.capacity() > 64 {
            self.text_out.shrink_to(32);
        }
    }

    pub(super) fn shrink_oversized(&mut self, live_slots: usize, live_kids: usize, live_modal: usize) {
        let s_cap = target_cap(live_slots.saturating_add(1), 64);
        let k_cap = target_cap(live_kids, 64);
        clear_cap(&mut self.slot_bucket, s_cap);
        clear_cap(&mut self.child_offsets, s_cap);
        clear_cap(&mut self.child_cursor, s_cap);
        clear_cap(&mut self.child_ids, k_cap);
        clear_cap(&mut self.elem_kids, s_cap);
        clear_cap(&mut self.remove_stack, k_cap);
        self.trim_text_out();
        let ls_cap = target_cap(live_slots, 64);
        self.live_slots.clear();
        if self.live_slots.capacity() > crate::runtime::hash_usable_cap(ls_cap) {
            self.live_slots.shrink_to(ls_cap);
        }
        let mk_cap = target_cap(live_modal, 16);
        self.modal_keep.clear();
        if self.modal_keep.capacity() > crate::runtime::hash_usable_cap(mk_cap) {
            self.modal_keep.shrink_to(mk_cap);
        }
    }

    /// Releases all retained scratch capacity back to the allocator.
    #[doc(hidden)]
    pub fn rest(&mut self) {
        clear_cap(&mut self.slot_bucket, 0);
        clear_cap(&mut self.child_offsets, 0);
        clear_cap(&mut self.child_cursor, 0);
        clear_cap(&mut self.child_ids, 0);
        clear_cap(&mut self.elem_kids, 0);
        clear_cap(&mut self.text_out, 0);
        self.live_slots.clear();
        self.live_slots.shrink_to_fit();
        self.modal_keep.clear();
        self.modal_keep.shrink_to_fit();
        clear_cap(&mut self.remove_stack, 0);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn capacities(&self) -> [usize; 7] {
        [
            self.slot_bucket.capacity(),
            self.child_offsets.capacity(),
            self.child_cursor.capacity(),
            self.child_ids.capacity(),
            self.elem_kids.capacity(),
            self.text_out.capacity(),
            self.live_slots.capacity(),
        ]
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn reserve_text_out(&mut self, additional: usize) {
        self.text_out.reserve(additional);
    }
}

#[cfg(test)]
#[path = "tree_update_fast_tests.rs"]
mod fast_tests;
