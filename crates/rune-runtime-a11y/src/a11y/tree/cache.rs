//! Incremental accessibility walk cache: skips rehashing text and re-evaluating roles/fingerprints
//! for unchanged subtrees across non-scroll commits, `LiveText` ticks, focus moves, and
//! announcements while reusing scratch `Vec` buffers and maintaining bit-exact parity with a fresh
//! full-tree [`super::walk::walk`].

#![cfg_attr(not(feature = "text-edit"), allow(dead_code, unused_imports))]

use rune_a11y::NodeId as AkId;
use rune_motion::NodeId;

use super::super::key_index::NodeIx;
use super::walk::own_content_print;
use super::{Walk, WalkView, mix};
use crate::runtime::semantic::SemanticView;
use crate::runtime::{HashMap, Node};

#[doc(hidden)] pub mod buf;
#[doc(hidden)] pub mod hash;
#[doc(hidden)] pub mod incremental;
#[doc(hidden)] pub mod skip;

#[doc(hidden)] pub use buf::SpokenCache;
use buf::{CachedNode, WalkBuf, remap_slot};
#[doc(hidden)] pub use hash::input_focus_hash_impl;
#[doc(hidden)] pub use hash::{A11yGauge, is_hash_oversized, target_cap};
use hash::{InhState, clear_cap, input_focus_hash, live_geom_hash, shrink_vec, vec_bytes};

/// Minimum node/slot floor before 2x hysteresis or transient scratch release trims buffers.
pub(crate) const OVERSIZED_FLOOR: usize = 512;
#[doc(hidden)] pub use incremental::walk_cached;

const NONE: u32 = u32::MAX;
const F_EMITTED: u16 = 1 << 0;
const F_DYNAMIC: u16 = 1 << 1;
const F_HAS_RELATION: u16 = 1 << 2;
const F_CARET_BROWSE: u16 = 1 << 3;
const F_VIRTUAL_LIST: u16 = 1 << 4;
const F_VIRTUAL_ROW: u16 = 1 << 5;
const F_HAD_TAIL_CHILD: u16 = 1 << 6;
const F_SUBTREE_GONE: u16 = 1 << 7;
/// Subtree contains any input/help-cut/live-geometry watch or `F_DYNAMIC` node.
const F_SUB_WATCH_OR_DYN: u16 = 1 << 8;
/// Subtree contains any scroll container (`n.scroll.is_some()`).
const F_SUB_SCROLLER: u16 = 1 << 9;
/// Subtree contains any anchored/sticky node or `El::a11y_clip`.
const F_SUB_STICKY_OR_CLIP: u16 = 1 << 10;
/// Subtree contains any `F_HAS_RELATION` node.
const F_SUB_REL: u16 = 1 << 11;
/// Subtree contains any `F_CARET_BROWSE` node.
const F_SUB_CARET: u16 = 1 << 12;
/// Subtree contains any `F_VIRTUAL_LIST` or `F_VIRTUAL_ROW` node.
const F_SUB_VIRTUAL: u16 = 1 << 13;
/// Node itself is a transform-origin container (`is_tf`).
const F_IS_TF: u16 = 1 << 14;
/// Strict descendant is a transform-origin container (`is_tf`).
const F_SUB_INNER_TF: u16 = 1 << 15;
const F_SUB_MASK: u16 = F_SUB_WATCH_OR_DYN
    | F_SUB_SCROLLER
    | F_SUB_STICKY_OR_CLIP
    | F_SUB_REL
    | F_SUB_CARET
    | F_SUB_VIRTUAL;

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub use crate::runtime::semantic::hooks::A11yWalkStats;

#[doc(hidden)] pub struct A11yWalkOutcome {
    #[doc(hidden)] pub relations_dirty: bool,
    #[doc(hidden)] pub same_commits: bool,
    #[doc(hidden)] pub tree_changed: bool,
    #[doc(hidden)] pub caret_dirty: bool,
    #[doc(hidden)] pub modal_changed: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub stats: A11yWalkStats,
}

/// Double-buffered walk cache and reusable scratch storage owned by [`super::A11yTree`].
#[derive(Default)]
#[doc(hidden)] pub struct WalkCache {
    prev: WalkBuf,
    next: WalkBuf,
    long_fields: Vec<(usize, Walk, u64)>,
    focus: u64,
    proxy_focus: Option<AkId>,
    scale_bits: u32,
    web_focus: bool,
    prev_commits: u64,
    prev_live_text_gen: u64,
    prev_live_layout_gen: u64,
    prev_nodes_gen: u64,
    prev_presence_gen: u64,
    prev_drawn_gen: u64,
    prev_text_fill_gen: u64,
    prev_drawn: Vec<[f32; 4]>,
    prev_drawn_scale: Vec<f32>,
    skipped_ranges_scratch: Vec<(usize, usize)>,
    prev_caret_sel_hash: u64,
    prev_modal_active: bool,
    prev_has_exiting: bool,
    prev_has_non_contiguous: bool,
    scrolled_since_walk: bool,
    prev_focused: Option<NodeIx>,
    input_watch: Vec<(usize, u64)>,
    help_cut_watch: Vec<(u32, Option<NodeIx>)>,
    live_geom_watch: Vec<(usize, u32, u32, u64)>,
    old: Vec<u32>,
    end: Vec<u32>,
    own_clean: Vec<bool>,
    content_clean: Vec<bool>,
    walk_clean: Vec<bool>,
    tail_anc: Vec<bool>,
    geom_hashes: Vec<u64>,
    node_flags: Vec<u16>,
    child_shift: Vec<[f64; 2]>,
    step1_flags: Vec<u8>,
    open: Vec<usize>,
    by_id: HashMap<NodeId, u32>,
    content: Vec<u64>,
    own_content: Vec<u64>,
    content_stack: Vec<(usize, bool)>,
    kids_tmp: Vec<usize>,
    child_inh: Vec<InhState>,
    kid_prints: Vec<u64>,
    slot_is_new: Vec<bool>,
    spoken: SpokenCache,
}

impl WalkCache {
    #[doc(hidden)] pub fn allows_focus_only(
        &self,
        view: SemanticView<'_>,
        allow_dirty_live_geom: bool,
    ) -> bool {
        let is_input = |i: usize| view.get_node(i).is_some_and(|n| n.input.is_some());
        if self.prev_focused.is_some_and(|i| is_input(i.get()))
            || view.focused_index().is_some_and(is_input)
        {
            return false;
        }
        self.inputs_and_help_clean(view) && (allow_dirty_live_geom || self.live_geom_clean(view))
    }

    #[inline]
    fn inputs_and_help_clean(&self, view: SemanticView<'_>) -> bool {
        self.input_watch.iter().all(|&(i, prev)| {
            view.get_node(i).is_some_and(|n| input_focus_hash(view, n) == prev)
        }) && self.help_cut_watch.iter().all(|&(i, prev_len)| {
            view.node_help_text(i as usize)
                .and_then(|s| NodeIx::from_usize(s.len()))
                == prev_len
        })
    }

    /// Whether the cached walk's non-range inputs match `view` so an `O(dirty)` `RangeValueOnly`
    /// update can inspect individual cached leaf slots without walking the tree.
    pub(super) fn allows_range_value_only(
        &self,
        view: SemanticView<'_>,
        stamp: &super::Stamp,
    ) -> bool {
        !self.prev.nodes.is_empty()
            && self.prev.nodes.len() == view.nodes().len()
            && self.prev_commits == stamp.commits
            && self.prev_nodes_gen == stamp.nodes_gen
            && self.prev_presence_gen == stamp.presence_gen
            && self.prev_live_layout_gen == stamp.live_layout
            && self.prev_text_fill_gen == view.text_fill_gen()
            && self.prev_drawn_gen == view.drawn_gen()
            && self.scale_bits == view.scale().to_bits()
            && self.web_focus == view.web_focus()
            && self.prev.expand_static_text_runs == stamp.expand_static_text_runs
            && !self.prev_has_exiting
            && !self.prev_has_non_contiguous
            && self.prev_caret_sel_hash == stamp.caret_sel
            && self.inputs_and_help_clean(view)
    }

    /// Returns the cached `(slot_idx, slot, parent_role, content_print)` for an emitted childless
    /// element `i` matching `id` with no relations, virtual list metadata, or stale scroll shift.
    #[inline]
    pub(super) fn range_leaf_slot(
        &self,
        i: usize,
        id: NodeId,
    ) -> Option<(usize, super::Slot, rune_a11y::Role, u64)> {
        let rec = *self.prev.nodes.get(i)?;
        const BLOCK: u16 = F_HAS_RELATION
            | F_HAD_TAIL_CHILD
            | F_VIRTUAL_LIST
            | F_VIRTUAL_ROW
            | F_SUBTREE_GONE
            | F_CARET_BROWSE;
        if rec.id != id
            || (rec.flags & F_EMITTED) == 0
            || (rec.flags & BLOCK) != 0
            || rec.end as usize != i + 1
            || rec.slots.1 != rec.slots.0.checked_add(1)?
        {
            return None;
        }
        let slot_idx = rec.slots.0 as usize;
        let slot = *self.prev.slots.get(slot_idx)?;
        if slot.element != Some(i) || slot.id != super::element_id(id) {
            return None;
        }
        if self.scrolled_since_walk
            && (slot.walk.flags.has(super::WalkFlags::SCROLLED)
                || slot.walk.flags.has(super::WalkFlags::IN_STICKY)
                || slot.walk.clip.is_some())
        {
            return None;
        }
        let parent_role = self.prev.slots.get(slot.walk.slot)?.role;
        Some((slot_idx, slot, parent_role, rec.sub_content))
    }

    #[inline]
    pub(super) fn note_range_slot_print(&mut self, slot_idx: usize, print: u64) {
        if let Some(slot) = self.prev.slots.get_mut(slot_idx) {
            slot.print = print;
        }
    }

    #[inline]
    pub(super) fn note_range_value_only(&mut self, live_text_gen: u64) {
        self.prev_live_text_gen = live_text_gen;
    }

    #[inline]
    pub(super) fn note_scrolled(&mut self) {
        self.scrolled_since_walk = true;
    }

    #[inline]
    #[doc(hidden)] pub fn live_geom_clean(&self, view: SemanticView<'_>) -> bool {
        self.live_geom_watch
            .iter()
            .all(|&(i, s0, s1, prev)| live_geom_hash(view, i, s0, s1) == prev)
    }

    /// Single `O(watched)` pass returning `(live_geom_sig, live_geom_clean)` over
    /// `live_geom_watch`.
    #[inline]
    pub(crate) fn live_geom_state(&self, view: SemanticView<'_>) -> (u64, bool) {
        self.live_geom_watch
            .iter()
            .fold((0u64, true), |(h, clean), &(i, s0, s1, prev)| {
                let cur = live_geom_hash(view, i, s0, s1);
                (mix(h, cur), clean && cur == prev)
            })
    }

    /// Folds the hashes already stored in `live_geom_watch` (right after `walk_cached` refreshes
    /// them) without re-sampling node geometry.
    #[inline]
    pub(crate) fn stored_live_geom_sig(&self) -> u64 {
        self.live_geom_watch
            .iter()
            .fold(0u64, |h, &(_, _, _, hash)| mix(h, hash))
    }

    #[inline]
    #[doc(hidden)] pub fn note_focus_only(&mut self, focused: Option<usize>) {
        self.prev_focused = focused.and_then(NodeIx::from_usize);
    }
    #[inline]
    #[doc(hidden)] pub fn matches_nodes_gen(&self, nodes_gen: u64) -> bool {
        !self.prev.nodes.is_empty() && self.prev_nodes_gen == nodes_gen
    }

    #[inline]
    #[doc(hidden)] pub fn prev_nodes_gen(&self) -> u64 {
        self.prev_nodes_gen
    }
    #[inline] pub(super) fn prev_nodes_len(&self) -> usize { self.prev.nodes.len() }

    /// Slots produced by the walk immediately preceding the current `self.prev` (stored in
    /// `self.next.slots` after `walk_cached` swaps `prev` and `next`).
    #[inline]
    #[doc(hidden)] pub fn prev_walk_slots(&self) -> &[super::Slot] {
        &self.next.slots
    }

    /// Whether element `i` is semantically unchanged since the previous walk (so any fingerprint
    /// delta during active non-streaming motion is strictly geometry/bounds/transform churn).
    #[doc(hidden)] pub fn is_bounds_only_element(
        &self,
        view: SemanticView<'_>,
        i: usize,
        outcome: &A11yWalkOutcome,
    ) -> bool {
        let Some(&o) = self.old.get(i).filter(|&&o| o != NONE) else {
            return false;
        };
        if outcome.modal_changed
            || !self.own_clean.get(i).copied().unwrap_or(false)
            || !self.content_clean.get(i).copied().unwrap_or(false)
        {
            return false;
        }
        let Some(cur_r) = self.prev.nodes.get(i) else {
            return false;
        };
        let Some(prev_r) = self.next.nodes.get(o as usize) else {
            return false;
        };
        let combined = cur_r.flags | prev_r.flags;
        if cur_r.own_content != prev_r.own_content
            || cur_r.sub_content != prev_r.sub_content
            || (cur_r.flags & F_SUBTREE_GONE) != (prev_r.flags & F_SUBTREE_GONE)
            || (combined & F_DYNAMIC) != 0
            || (outcome.relations_dirty && (combined & F_HAS_RELATION) != 0)
            || (outcome.caret_dirty && (combined & F_CARET_BROWSE) != 0)
            || (outcome.tree_changed && (combined & (F_VIRTUAL_LIST | F_VIRTUAL_ROW)) != 0)
            || cur_r.child_s1 != prev_r.child_s1
        {
            return false;
        }
        if !outcome.same_commits && cur_r.inh_hash != prev_r.inh_hash {
            return false;
        }
        view.get_node(i).is_some_and(|n| n.vis.grid.is_none())
    }

    /// Reuses `CachedNode::own_content` from the last walk for non-input nodes inside a
    /// `same_path` `A11yReusedSpan` whose `id` and `epoch` still match.
    #[inline]
    #[doc(hidden)] pub fn cached_own_content(
        &self,
        idx: usize,
        n: &Node,
        reused: &[crate::runtime::memo_reuse::A11yReusedSpan],
        span_cursor: &mut usize,
    ) -> Option<u64> {
        if n.input.is_some() || self.prev.nodes.is_empty() || reused.is_empty() {
            return None;
        }
        while *span_cursor < reused.len()
            && (reused[*span_cursor].new_start + reused[*span_cursor].len) as usize <= idx
        {
            *span_cursor += 1;
        }
        let sp = reused.get(*span_cursor)?;
        if idx < sp.new_start as usize {
            return None;
        }
        let oi = sp.old_start as usize + (idx - sp.new_start as usize);
        let r = self.prev.nodes.get(oi)?;
        (r.id == n.id && r.epoch == n.epoch()).then_some(r.own_content)
    }

    #[doc(hidden)] pub fn as_view(&self) -> WalkView<'_> {
        WalkView {
            slots: &self.prev.slots,
            kids: &self.prev.kids,
            focus: AkId(self.focus),
            proxy_focus: self.proxy_focus,
            scrollers: &self.prev.scrollers,
            sticky_nodes: &self.prev.sticky,
            long_fields: &self.long_fields,
            modal_hidden_live: &self.prev.modal_live,
        }
    }

    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        self.prev.heap_bytes()
            + self.next.heap_bytes()
            + vec_bytes(&self.long_fields)
            + vec_bytes(&self.input_watch)
            + vec_bytes(&self.help_cut_watch)
            + vec_bytes(&self.live_geom_watch)
            + vec_bytes(&self.old)
            + vec_bytes(&self.end)
            + vec_bytes(&self.own_clean)
            + vec_bytes(&self.content_clean)
            + vec_bytes(&self.walk_clean)
            + vec_bytes(&self.tail_anc)
            + vec_bytes(&self.geom_hashes)
            + vec_bytes(&self.node_flags)
            + vec_bytes(&self.child_shift)
            + vec_bytes(&self.step1_flags)
            + vec_bytes(&self.open)
            + self.by_id.capacity() * std::mem::size_of::<(NodeId, u32)>()
            + vec_bytes(&self.content)
            + vec_bytes(&self.own_content)
            + vec_bytes(&self.content_stack)
            + vec_bytes(&self.kids_tmp)
            + vec_bytes(&self.child_inh)
            + vec_bytes(&self.kid_prints)
            + vec_bytes(&self.slot_is_new)
            + vec_bytes(&self.prev_drawn)
            + vec_bytes(&self.prev_drawn_scale)
            + vec_bytes(&self.skipped_ranges_scratch)
            + self.spoken.heap_bytes()
    }

    #[inline]
    #[doc(hidden)] pub fn is_oversized(&self) -> bool {
        let (n_len, s_len, k_len) = (self.prev.nodes.len(), self.prev.slots.len(), self.prev.kids.len());
        let n_thresh = n_len.saturating_mul(2).max(OVERSIZED_FLOOR);
        let s_thresh = s_len.saturating_mul(2).max(OVERSIZED_FLOOR);
        let k_thresh = k_len.saturating_mul(2).max(OVERSIZED_FLOOR);
        self.prev.nodes.capacity() > n_thresh
            || self.prev.slots.capacity() > s_thresh
            || self.prev.kids.capacity() > k_thresh
            || self.next.nodes.capacity() > n_thresh
            || self.next.slots.capacity() > s_thresh
            || self.next.kids.capacity() > k_thresh
            || self.child_inh.capacity() > n_thresh
            || self.geom_hashes.capacity() > n_thresh
            || is_hash_oversized(self.by_id.capacity(), n_len, 64)
            || self.prev_drawn.capacity() > n_thresh
            || self.prev_drawn_scale.capacity() > n_thresh
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline] #[doc(hidden)] pub fn nodes_capacity(&self) -> usize { self.prev.nodes.capacity() }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline] #[doc(hidden)] pub fn by_id_capacity(&self) -> usize { self.by_id.capacity() }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline] #[doc(hidden)] pub fn spoken_bytes_exact(&self) -> bool { self.spoken.has_exact_bytes() }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline] #[doc(hidden)] pub fn prev_lens(&self) -> (usize, usize, usize) {
        (self.prev.nodes.len(), self.prev.slots.len(), self.prev.kids.len())
    }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline] #[doc(hidden)] pub fn scratch_capacities(&self) -> [usize; 7] {
        [
            self.next.nodes.capacity(), self.next.slots.capacity(), self.next.kids.capacity(),
            self.geom_hashes.capacity(), self.child_inh.capacity(), self.kid_prints.capacity(),
            self.slot_is_new.capacity(),
        ]
    }

    fn release_scan_scratch(&mut self, max_n_cap: usize, max_s_cap: usize) {
        for v in [&mut self.old, &mut self.end] {
            clear_cap(v, max_n_cap);
        }
        for v in [
            &mut self.own_clean,
            &mut self.content_clean,
            &mut self.walk_clean,
            &mut self.tail_anc,
        ] {
            clear_cap(v, max_n_cap);
        }
        for v in [
            &mut self.geom_hashes,
            &mut self.content,
            &mut self.own_content,
        ] {
            clear_cap(v, max_n_cap);
        }
        clear_cap(&mut self.node_flags, max_n_cap);
        clear_cap(&mut self.child_shift, max_n_cap);
        clear_cap(&mut self.step1_flags, max_n_cap);
        clear_cap(&mut self.child_inh, max_n_cap);
        clear_cap(&mut self.open, 32);
        clear_cap(&mut self.content_stack, 32);
        clear_cap(&mut self.kids_tmp, 32);
        clear_cap(&mut self.kid_prints, max_s_cap);
        clear_cap(&mut self.slot_is_new, max_s_cap);
        clear_cap(&mut self.skipped_ranges_scratch, 32);
        self.by_id.clear();
        if self.by_id.capacity() > crate::runtime::hash_usable_cap(max_n_cap) {
            self.by_id.shrink_to(max_n_cap);
        }
        self.spoken.clear_and_cap(32);
    }

    /// Trims transient post-swap buffers (`next` and per-walk scan scratch) to `target_cap` when
    /// above 2x live length (floored at [`OVERSIZED_FLOOR`]). Full zero-release runs only in
    /// [`Self::rest`].
    #[doc(hidden)] pub fn release_oversized_scratch(&mut self) {
        let (n_len, s_len, k_len) = (self.prev.nodes.len(), self.prev.slots.len(), self.prev.kids.len());
        let n_thresh = n_len.saturating_mul(2).max(OVERSIZED_FLOOR);
        let s_thresh = s_len.saturating_mul(2).max(OVERSIZED_FLOOR);
        let k_thresh = k_len.saturating_mul(2).max(OVERSIZED_FLOOR);
        let (n_cap, s_cap, k_cap) = (target_cap(n_len, 64), target_cap(s_len, 64), target_cap(k_len, 64));
        if self.next.nodes.capacity() > n_thresh
            || self.next.node_shift.capacity() > n_thresh
            || self.next.slots.capacity() > s_thresh
            || self.next.kids.capacity() > k_thresh
        {
            self.next.shrink(true, n_cap, s_cap, k_cap);
        }
        if self.child_inh.capacity() > n_thresh
            || self.geom_hashes.capacity() > n_thresh
            || is_hash_oversized(self.by_id.capacity(), n_len, 64)
            || self.kid_prints.capacity() > s_thresh
            || self.slot_is_new.capacity() > s_thresh
        {
            self.release_scan_scratch(n_cap, s_cap);
        }
    }

    fn shrink_all(&mut self, release_zero: bool) {
        let (n_cap, s_cap, k_cap) = (
            target_cap(self.prev.nodes.len(), 64),
            target_cap(self.prev.slots.len(), 64),
            target_cap(self.prev.kids.len(), 64),
        );
        let (sn, ss, sk) = if release_zero { (0, 0, 0) } else { (n_cap, s_cap, k_cap) };
        self.prev.shrink(false, n_cap, s_cap, k_cap);
        self.next.shrink(true, sn, ss, sk);
        shrink_vec(&mut self.long_fields, 16);
        shrink_vec(&mut self.input_watch, 16);
        shrink_vec(&mut self.help_cut_watch, 16);
        shrink_vec(&mut self.live_geom_watch, 16);
        shrink_vec(&mut self.prev_drawn, 64);
        shrink_vec(&mut self.prev_drawn_scale, 16);
        self.release_scan_scratch(sn, ss);
    }

    pub(super) fn shrink_oversized(&mut self) { self.shrink_all(false); }
    #[doc(hidden)] pub fn rest(&mut self) { self.shrink_all(true); }

    fn reset_scan_scratch(&mut self, n: usize) {
        self.old.clear();
        self.old.resize(n, NONE);
        self.end.clear();
        self.end.resize(n, n as u32);
        for v in [
            &mut self.own_clean,
            &mut self.content_clean,
            &mut self.walk_clean,
            &mut self.tail_anc,
        ] {
            v.clear();
            v.resize(n, false);
        }
        self.geom_hashes.clear();
        self.geom_hashes.reserve(n);
        self.node_flags.clear();
        self.node_flags.reserve(n);
        self.child_shift.clear();
        self.child_shift.reserve(n);
        self.step1_flags.clear();
        self.step1_flags.reserve(n);
        self.open.clear();
        self.by_id.clear();
        self.input_watch.clear();
        self.help_cut_watch.clear();
        self.live_geom_watch.clear();
        self.skipped_ranges_scratch.clear();
    }

    /// Reuses a clean cached subtree rooted at `o` into `self.next` starting at `i`, remapping
    /// element and slot indices in place without visiting descendants (or bulk-`memcpy`ing when
    /// indices, slots, shifts, and output spans match with zero delta).
    fn copy_subtree(
        &mut self,
        i: usize,
        o: usize,
        len: usize,
        cur_slot: usize,
        root_up: u32,
        new_shift: [f64; 2],
    ) -> CachedNode {
        let r = self.prev.nodes[o];
        let old_shift = self.prev.node_shift[o];
        let shift_delta = [new_shift[0] - old_shift[0], new_shift[1] - old_shift[1]];
        let zero_shift = shift_delta[0] == 0.0 && shift_delta[1] == 0.0;
        let (outer, old_ss, new_ss) = (
            r.outer_slot as usize,
            r.slots.0 as usize,
            self.next.slots.len(),
        );
        let (new_ks, new_scs, new_sts, new_ms) = (
            self.next.kids.len() as u32,
            self.next.scrollers.len() as u32,
            self.next.sticky.len() as u32,
            self.next.modal_live.len() as u32,
        );
        let same_elem = i == o;
        let same_slots = old_ss == new_ss && outer == cur_slot;
        let slot_slice = &self.prev.slots[r.slots.range()];
        if same_elem && same_slots && zero_shift {
            self.next.slots.extend_from_slice(slot_slice);
            self.kid_prints.resize(self.kid_prints.len() + slot_slice.len(), 0);
            self.slot_is_new.resize(self.slot_is_new.len() + slot_slice.len(), false);
        } else {
            for s in slot_slice {
                let mut copied = *s;
                copied.element = copied.element.map(|oe| i + (oe - o));
                copied.walk.slot = remap_slot(copied.walk.slot, outer, old_ss, new_ss, cur_slot);
                copied.walk.shift = [
                    copied.walk.shift[0] + shift_delta[0],
                    copied.walk.shift[1] + shift_delta[1],
                ];
                if !zero_shift
                    && let Some(ref mut clip) = copied.walk.clip
                {
                    clip.x0 -= shift_delta[0];
                    clip.y0 -= shift_delta[1];
                    clip.x1 -= shift_delta[0];
                    clip.y1 -= shift_delta[1];
                }
                self.next.slots.push(copied);
                self.kid_prints.push(0);
                self.slot_is_new.push(false);
            }
        }
        let kid_slice = &self.prev.kids[r.kids.range()];
        if same_slots {
            self.next.kids.extend_from_slice(kid_slice);
            if self.slot_is_new[cur_slot] {
                for &(old_parent, kid_id) in kid_slice {
                    if old_parent == outer {
                        self.kid_prints[cur_slot] = mix(self.kid_prints[cur_slot], kid_id.0);
                    }
                }
            }
        } else {
            for &(old_parent, kid_id) in kid_slice {
                let new_parent = if old_parent == outer {
                    self.kid_prints[cur_slot] = mix(self.kid_prints[cur_slot], kid_id.0);
                    cur_slot
                } else {
                    new_ss + (old_parent - old_ss)
                };
                self.next.kids.push((new_parent, kid_id));
            }
        }
        let scroller_slice = &self.prev.scrollers[r.scrollers.range()];
        if same_elem && same_slots && zero_shift {
            self.next.scrollers.extend_from_slice(scroller_slice);
        } else {
            for &(old_elem, old_w) in scroller_slice {
                let mut copied_w = old_w;
                copied_w.slot = remap_slot(copied_w.slot, outer, old_ss, new_ss, cur_slot);
                copied_w.shift = [
                    copied_w.shift[0] + shift_delta[0],
                    copied_w.shift[1] + shift_delta[1],
                ];
                if !zero_shift
                    && let Some(ref mut clip) = copied_w.clip
                {
                    clip.x0 -= shift_delta[0];
                    clip.y0 -= shift_delta[1];
                    clip.x1 -= shift_delta[0];
                    clip.y1 -= shift_delta[1];
                }
                self.next.scrollers.push((i + (old_elem - o), copied_w));
            }
        }
        let sticky_slice = &self.prev.sticky[r.sticky.range()];
        if same_elem {
            self.next.sticky.extend_from_slice(sticky_slice);
        } else {
            for &(old_elem, origin) in sticky_slice {
                self.next.sticky.push((i + (old_elem - o), origin));
            }
        }
        self.next
            .modal_live
            .extend_from_slice(&self.prev.modal_live[r.modal_live.range()]);
        let new_ss_u32 = new_ss as u32;
        if same_elem
            && same_slots
            && zero_shift
            && r.kids.0 == new_ks
            && r.scrollers.0 == new_scs
            && r.sticky.0 == new_sts
            && r.modal_live.0 == new_ms
        {
            self.next.nodes[i..i + len].copy_from_slice(&self.prev.nodes[o..o + len]);
            self.next.nodes[i].up = root_up;
            self.next.node_shift[i..i + len].copy_from_slice(&self.prev.node_shift[o..o + len]);
        } else {
            for rel in 0..len {
                let mut rec = self.prev.nodes[o + rel];
                if rel == 0 {
                    rec.up = root_up;
                }
                rec.end = (i + (rec.end as usize - o)) as u32;
                rec.slots = rec.slots.rebase(r.slots.0, new_ss_u32);
                rec.kids = rec.kids.rebase(r.kids.0, new_ks);
                rec.scrollers = rec.scrollers.rebase(r.scrollers.0, new_scs);
                rec.sticky = rec.sticky.rebase(r.sticky.0, new_sts);
                rec.modal_live = rec.modal_live.rebase(r.modal_live.0, new_ms);
                rec.outer_slot =
                    remap_slot(rec.outer_slot as usize, outer, old_ss, new_ss, cur_slot) as u32;
                self.next.nodes[i + rel] = rec;
                let os = self.prev.node_shift[o + rel];
                self.next.node_shift[i + rel] = [os[0] + shift_delta[0], os[1] + shift_delta[1]];
            }
        }
        r
    }

    fn compute_content_prints(
        &mut self,
        view: SemanticView<'_>,
        has_non_contiguous: bool,
        #[cfg(any(test, feature = "test-helpers"))] stats: &mut A11yWalkStats,
    ) {
        let n = view.nodes().len();
        self.content.resize(n, 0);
        self.own_content.resize(n, 0);
        let (own_clean, old, prev_nodes) = (&self.own_clean, &self.old, &self.prev.nodes);
        if has_non_contiguous {
            // Non-contiguous exiting tail nodes fold into earlier present parents: run the exact
            // reverse walk while still reusing cached `own_content` for every clean node.
            let (content, own_content) = (&mut self.content, &mut self.own_content);
            content.fill(0);
            crate::a11y::for_each_rev_preorder_all(view, |j| {
                let own = resolve_own_content(view, own_clean, old, prev_nodes, j, #[cfg(any(test, feature = "test-helpers"))] stats);
                own_content[j] = own;
                content[j] = mix(content[j], own);
                if let Some(p) = view.node(j).parent() { content[p] = mix(content[p], content[j]); }
            });
            return;
        }
        self.content_stack.clear();
        if view.topo_is_synced() {
            let primary = view.root_slot();
            let roots = primary.into_iter().chain(
                view.exiting_slots().filter(|&e| primary != Some(e) && view.node(e).parent().is_none()),
            );
            for root in roots {
                if self.content_clean[root] { continue; }
                self.content_stack.push((root, false));
                while let Some((u, ready)) = self.content_stack.pop() {
                    if !ready {
                        self.content_stack.push((u, true));
                        for c in view.children(u) {
                            if !self.content_clean[c] { self.content_stack.push((c, false)); }
                        }
                        continue;
                    }
                    let mut acc = 0u64;
                    for c in view.children_rev(u) {
                        let sub = if self.content_clean[c] { prev_nodes[old[c] as usize].sub_content } else { self.content[c] };
                        acc = mix(acc, sub);
                    }
                    let own = resolve_own_content(view, own_clean, old, prev_nodes, u, #[cfg(any(test, feature = "test-helpers"))] stats);
                    self.own_content[u] = own;
                    self.content[u] = mix(acc, own);
                }
            }
            return;
        }
        let mut root = 0usize;
        while root < n {
            if !self.content_clean[root] {
                self.content_stack.push((root, false));
                while let Some((u, ready)) = self.content_stack.pop() {
                    let u_end = self.end[u] as usize;
                    if !ready {
                        self.content_stack.push((u, true));
                        let mut c = u + 1;
                        while c < u_end {
                            if !self.content_clean[c] { self.content_stack.push((c, false)); }
                            c = self.end[c] as usize;
                        }
                        continue;
                    }
                    self.kids_tmp.clear();
                    let mut c = u + 1;
                    while c < u_end { self.kids_tmp.push(c); c = self.end[c] as usize; }
                    let mut acc = 0u64;
                    for &c in self.kids_tmp.iter().rev() {
                        let sub = if self.content_clean[c] { prev_nodes[old[c] as usize].sub_content } else { self.content[c] };
                        acc = mix(acc, sub);
                    }
                    let own = resolve_own_content(view, own_clean, old, prev_nodes, u, #[cfg(any(test, feature = "test-helpers"))] stats);
                    self.own_content[u] = own;
                    self.content[u] = mix(acc, own);
                }
            }
            root = self.end[root] as usize;
        }
    }
}

#[inline]
fn resolve_own_content(
    view: SemanticView<'_>,
    own_clean: &[bool],
    old: &[u32],
    prev_nodes: &[CachedNode],
    idx: usize,
    #[cfg(any(test, feature = "test-helpers"))] stats: &mut A11yWalkStats,
) -> u64 {
    if own_clean[idx] {
        prev_nodes[old[idx] as usize].own_content
    } else {
        #[cfg(any(test, feature = "test-helpers"))]
        { stats.content_hashed += 1; }
        own_content_print(view.node(idx))
    }
}
