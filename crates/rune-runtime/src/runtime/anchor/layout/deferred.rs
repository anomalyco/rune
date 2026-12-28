//! Deferred anchored-overlay placement, `NodeIndex` sync, and scratch pools for in-place layout.

use super::{
    LayoutEngine, MRect, Measurement, Node, NodeId, anchor_bounds_tree, anchor_bounds_zoomed_tree,
    anchor_position, anchor_position_finite, bit_get, bit_set, clean_viewport_bounds,
    clear_resolved_anchor_slot, inherited_zoom_tree, present_anchor_index, present_boundary_index,
    propagate_placed_subtree_undo, rect_all_finite, sanitize_zoom, sticky,
    store_resolved_anchor_slot, types, write_local_override_slot, write_origin_ref, zoomed_gap,
    zoomed_rect_tree,
};
use std::cell::{Cell, RefCell};

use crate::runtime::HashSet;
use crate::runtime::commit::apply::unkeyed::{PooledScratch, PooledScratchGuard, PooledScratchPool};

pub(super) type DeferredEntry = (usize, Option<usize>, Option<usize>);

/// Records changed pre-commit origins, overrides, and node payloads into [`types::CommitUndo`]
/// when `saved_valid` is active, deduplicating node clones via `skip_node`.
pub(super) struct UndoRecorder<'a> {
    undo: &'a mut types::CommitUndo,
    skip_node: &'a mut [u64],
}

impl<'a> UndoRecorder<'a> {
    #[inline(always)]
    pub(super) fn new(undo: &'a mut types::CommitUndo, skip_node: &'a mut [u64]) -> Option<Self> {
        undo.saved_valid.then_some(Self { undo, skip_node })
    }

    #[inline(always)]
    pub(super) fn record_origin(&mut self, slot: usize, prev: [f32; 2]) {
        if slot < self.undo.saved_slot_len {
            self.undo.record_origin(slot, prev);
        }
    }

    #[inline(always)]
    pub(super) fn record_override(&mut self, id: NodeId, prev: Option<MRect>) {
        self.undo.record_override(id, prev);
    }

    #[inline(always)]
    pub(super) fn record_node(&mut self, slot: usize, node: &Node) {
        if slot < self.undo.saved_slot_len && !bit_get(self.skip_node, slot) {
            self.undo.record_updated_node(slot, node.clone());
            bit_set(self.skip_node, slot);
        }
    }
}

/// Marks every slot `< undo.saved_slot_len` that is already newly inserted or recorded in
/// `undo.updated_nodes` so placement never overwrites tombstones or duplicates node snapshots.
pub(super) fn populate_skip_node_undo(buf: &mut Vec<u64>, undo: &types::CommitUndo, delta: &types::CommitDelta) {
    buf.clear();
    if !undo.saved_valid || undo.saved_slot_len == 0 { return; }
    buf.resize(undo.saved_slot_len.div_ceil(64), 0);
    for &s in delta.inserted.iter().chain(&undo.inserted).chain(&delta.updated) { bit_set(buf, s); }
    for (s, _) in &undo.updated_nodes { bit_set(buf, *s); }
}

/// Populates a dense slot bitset of all live slots mutated in `delta` or `undo`. Returns `false`
/// (leaving `buf` empty) when no slot was mutated.
pub(super) fn populate_dirty_bits(buf: &mut Vec<u64>, words: usize, tree: &types::TreeState, delta: &types::CommitDelta, undo: &types::CommitUndo) -> bool {
    let any = !delta.is_empty() || !undo.inserted.is_empty() || !undo.updated_nodes.is_empty() || !undo.exiting_changed.is_empty();
    if !any || words == 0 { return false; }
    buf.resize(words, 0);
    for &s in delta.inserted.iter().chain(&delta.updated).chain(&delta.topo_changed).chain(&delta.unparked).chain(&undo.inserted) {
        bit_set(buf, s);
    }
    for (s, prev) in &undo.updated_nodes {
        let dirty = match tree.get_node(*s) {
            Some(cur) => {
                prev.id != cur.id
                    || prev.parent() != cur.parent()
                    || prev.epoch != cur.epoch
                    || prev.deferred_offscreen() != cur.deferred_offscreen()
                    || prev.layout_released() != cur.layout_released()
                    || prev.geom_flags != cur.geom_flags
                    || prev.text_epoch() != cur.text_epoch()
                    || prev.text_layout().is_some() != cur.text_layout().is_some()
            }
            None => true,
        };
        if dirty { bit_set(buf, *s); }
    }
    for &(s, _) in &undo.exiting_changed { bit_set(buf, s); }
    true
}

/// Reusable scratch buffers for [`Measurement::place_in_place`] and in-place placement passes.
#[derive(Default)]
#[doc(hidden)] pub struct PlaceScratch {
    #[doc(hidden)] pub clean_text_spans: Vec<(usize, usize)>,
    #[doc(hidden)] pub deferred: Vec<(usize, Option<usize>, Option<usize>)>,
    #[doc(hidden)] pub span_y: Vec<usize>,
    #[doc(hidden)] pub moved_roots: Vec<usize>,
    pub(super) visited: Vec<u64>,
    pub(super) dirty: Vec<u64>,
    pub(super) skip_node_undo: Vec<u64>,
    pub(super) parent_clean: Vec<u64>,
}

const PLACE_OVERSIZED_CAP: usize = 4096;

impl PooledScratch for PlaceScratch {
    #[inline]
    fn clear(&mut self) {
        PlaceScratch::clear(self);
    }

    #[inline]
    fn has_capacity(&self) -> bool {
        self.retained_bytes() > 0
    }

    fn cap(&mut self) -> bool {
        if self.clean_text_spans.capacity() > PLACE_OVERSIZED_CAP
            || self.deferred.capacity() > PLACE_OVERSIZED_CAP
            || self.span_y.capacity() > PLACE_OVERSIZED_CAP
            || self.moved_roots.capacity() > PLACE_OVERSIZED_CAP
            || self.visited.capacity() > PLACE_OVERSIZED_CAP
            || self.dirty.capacity() > PLACE_OVERSIZED_CAP
            || self.skip_node_undo.capacity() > PLACE_OVERSIZED_CAP
            || self.parent_clean.capacity() > PLACE_OVERSIZED_CAP
        {
            PlaceScratch::rest(self);
        } else {
            PlaceScratch::clear(self);
        }
        self.retained_bytes() > 0
    }

    fn trim(&mut self) -> bool {
        PlaceScratch::rest(self);
        self.retained_bytes() > 0
    }
}

rune_core::tls::thread_local! {
    static PLACE_SCRATCH: RefCell<Option<PlaceScratch>> = const { RefCell::new(None) };
    static PLACE_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static PLACE_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn trim_place_scratch() {
    place_pool().trim();
    super::incremental::clear_place_clean_cache();
}
fn release_place_scratch() {
    place_pool().release();
    super::incremental::clear_place_clean_cache();
}

#[inline(always)]
pub(super) fn ensure_place_hooks() {
    place_pool().ensure_hooks();
}

#[inline(always)]
fn place_pool() -> PooledScratchPool<PlaceScratch> {
    PooledScratchPool {
        slot: &PLACE_SCRATCH,
        epoch: &PLACE_REST_EPOCH,
        registered: &PLACE_HOOKS_REGISTERED,
        on_trim: trim_place_scratch,
        on_rest: release_place_scratch,
    }
}

#[inline]
pub(super) fn take_place_scratch() -> PooledScratchGuard<PlaceScratch> {
    place_pool().checkout()
}

#[inline]
pub(super) fn return_place_scratch(guard: PooledScratchGuard<PlaceScratch>) {
    drop(guard);
}

#[inline]
pub(crate) fn recycle_clean_text_spans(mut spans: Vec<(usize, usize)>) {
    spans.clear();
    if spans.capacity() > PLACE_OVERSIZED_CAP {
        spans.shrink_to(16);
    }
    if spans.capacity() == 0 {
        return;
    }
    place_pool().ensure_hooks();
    let mut incoming = Some(spans);
    let mut evicted = None;
    PLACE_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                match slot.as_mut() {
                    Some(s) => {
                        if let Some(buf) = incoming.as_ref()
                            && buf.capacity() > s.clean_text_spans.capacity()
                        {
                            evicted = incoming
                                .take()
                                .map(|b| std::mem::replace(&mut s.clean_text_spans, b));
                        }
                    }
                    None => {
                        if let Some(buf) = incoming.take() {
                            let mut fresh = PlaceScratch::new();
                            fresh.clean_text_spans = buf;
                            *slot = Some(fresh);
                        }
                    }
                }
            }
        })
        .ok();
    drop(evicted);
    drop(incoming);
}

#[cfg(test)]
pub(crate) fn take_place_scratch_for_test() -> PooledScratchGuard<PlaceScratch> {
    take_place_scratch()
}

#[cfg(test)]
pub(crate) fn seed_all_place_vecs_for_test(s: &mut PlaceScratch, cap: usize) {
    s.clean_text_spans.reserve(cap);
    s.clean_text_spans.push((1, 2));
    s.deferred.reserve(cap);
    s.deferred.push((1, None, None));
    s.span_y.reserve(cap);
    s.span_y.push(1);
    s.moved_roots.reserve(cap);
    s.moved_roots.push(1);
    s.visited.reserve(cap);
    s.visited.push(1);
    s.dirty.reserve(cap);
    s.dirty.push(1);
    s.skip_node_undo.reserve(cap);
    s.skip_node_undo.push(1);
    s.parent_clean.reserve(cap);
    s.parent_clean.push(1);
}

#[cfg(test)]
pub(crate) fn place_scratch_stats() -> Option<([usize; 8], [usize; 8])> {
    PLACE_SCRATCH
        .try_with(|cell| {
            let slot = cell.try_borrow().ok()?;
            let s = slot.as_ref()?;
            Some((
                [
                    s.clean_text_spans.len(), s.deferred.len(), s.span_y.len(), s.moved_roots.len(),
                    s.visited.len(), s.dirty.len(), s.skip_node_undo.len(), s.parent_clean.len(),
                ],
                [
                    s.clean_text_spans.capacity(), s.deferred.capacity(), s.span_y.capacity(),
                    s.moved_roots.capacity(), s.visited.capacity(), s.dirty.capacity(),
                    s.skip_node_undo.capacity(), s.parent_clean.capacity(),
                ],
            ))
        })
        .ok()
        .flatten()
}

#[cfg(test)]
pub(crate) fn place_rest_epoch() -> u64 {
    PLACE_REST_EPOCH.try_with(Cell::get).unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn park_place_scratch_for_test(scratch: PlaceScratch, expected_epoch: u64) {
    place_pool().park(scratch, expected_epoch);
}

#[cfg(test)]
pub(crate) fn with_place_scratch_borrowed_for_test<R>(f: impl FnOnce() -> R) -> Option<R> {
    PLACE_SCRATCH
        .try_with(|cell| {
            let _held = cell.try_borrow_mut().ok()?;
            Some(f())
        })
        .ok()
        .flatten()
}

impl PlaceScratch {
    /// Empty, zero-capacity scratch instance suitable for `const` TLS initialization.
    #[inline]
    pub const fn new() -> Self {
        Self {
            clean_text_spans: Vec::new(),
            deferred: Vec::new(),
            span_y: Vec::new(),
            moved_roots: Vec::new(),
            visited: Vec::new(),
            dirty: Vec::new(),
            skip_node_undo: Vec::new(),
            parent_clean: Vec::new(),
        }
    }

    /// Clears entries while retaining allocated capacity across consecutive in-place passes.
    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.clean_text_spans.clear();
        self.deferred.clear();
        self.span_y.clear();
        self.moved_roots.clear();
        self.visited.clear();
        self.dirty.clear();
        self.skip_node_undo.clear();
        self.parent_clean.clear();
    }

    /// Clears and shrinks pooled buffers to bounded floors during rest and periodic trim.
    #[doc(hidden)] pub fn rest(&mut self) {
        crate::runtime::rest::shrink_clear(&mut self.clean_text_spans, 16);
        crate::runtime::rest::shrink_clear(&mut self.deferred, 8);
        crate::runtime::rest::shrink_clear(&mut self.span_y, 8);
        crate::runtime::rest::shrink_clear(&mut self.moved_roots, 8);
        crate::runtime::rest::shrink_clear(&mut self.visited, 8);
        crate::runtime::rest::shrink_clear(&mut self.dirty, 8);
        crate::runtime::rest::shrink_clear(&mut self.skip_node_undo, 8);
        crate::runtime::rest::shrink_clear(&mut self.parent_clean, 8);
    }

    /// Heap capacity (bytes) currently retained across pooled placement buffers.
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.clean_text_spans.capacity().saturating_mul(size_of::<(usize, usize)>())
            .saturating_add(self.deferred.capacity().saturating_mul(size_of::<(usize, Option<usize>, Option<usize>)>()))
            .saturating_add(self.span_y.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.moved_roots.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(
                (self.visited.capacity() + self.dirty.capacity() + self.skip_node_undo.capacity() + self.parent_clean.capacity())
                    .saturating_mul(size_of::<u64>()),
            )
    }
}

/// Whether `cur` or any of its live `parent()` ancestors lies in `roots`, ignoring `skip` when
/// `Some`. Caps the walk at `tree.live_len()` so post-apply walks stay cycle-safe.
#[inline]
pub(crate) fn has_ancestor_in_tree(tree: &types::TreeState, roots: &HashSet<usize>, mut cur: usize, skip: Option<usize>) -> bool {
    let len = tree.live_len();
    if roots.is_empty() || !tree.is_alive(cur) { return false; }
    for _ in 0..len {
        if skip != Some(cur) && roots.contains(&cur) { return true; }
        let Some(p) = tree.parent_of(cur).filter(|&p| tree.is_alive(p) && p != cur) else { return false };
        cur = p;
    }
    false
}

/// Whether `j` or `b` lies inside any deferred overlay subtree in `roots` other than `i`.
#[inline]
pub(crate) fn has_deferred_dep_tree(tree: &types::TreeState, roots: &HashSet<usize>, i: usize, j: Option<usize>, b: Option<usize>) -> bool {
    if roots.is_empty() { return false; }
    j.is_some_and(|j| has_ancestor_in_tree(tree, roots, j, Some(i)))
        || b.is_some_and(|b| has_ancestor_in_tree(tree, roots, b, Some(i)))
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static DEFERRED_SPAN_FAST_COPIES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
#[inline(always)]
pub(super) fn note_deferred_fast_copy(count: u64) {
    DEFERRED_SPAN_FAST_COPIES.with(|c| c.set(c.get().wrapping_add(count)));
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn deferred_span_fast_copies() -> u64 {
    DEFERRED_SPAN_FAST_COPIES.with(std::cell::Cell::get)
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn reset_deferred_span_fast_copies() {
    DEFERRED_SPAN_FAST_COPIES.with(|c| c.set(0));
}

/// Appends `(start, end)` to `clean_text_spans`, coalescing contiguous ranges so adjacent
/// offscreen rows collapse into a single O(1) skip span.
#[inline]
#[doc(hidden)] pub fn push_clean_text_span(clean_text_spans: &mut Vec<(usize, usize)>, start: usize, end: usize) {
    if let Some(last) = clean_text_spans.last_mut() && last.1 == start {
        last.1 = end;
    } else {
        clean_text_spans.push((start, end));
    }
}

/// Appends a single verified clean-text `slot`, coalescing ascending contiguous runs in O(1) and
/// flagging `sorted = false` if sparse pre-order yields a non-monotonic slot.
#[inline(always)]
pub(super) fn push_clean_text_slot(spans: &mut Vec<(usize, usize)>, sorted: &mut bool, slot: usize) {
    if let Some(last) = spans.last_mut() {
        if last.1 == slot { last.1 = slot + 1; return; }
        if slot < last.1 { *sorted = false; }
    }
    spans.push((slot, slot + 1));
}

/// Sorts and merges overlapping or adjacent clean-text slot spans after a sparse non-monotonic walk.
#[cold]
#[inline(never)]
pub(super) fn normalize_clean_text_spans(spans: &mut Vec<(usize, usize)>) {
    if spans.len() <= 1 { return; }
    spans.sort_unstable_by_key(|&(s, _)| s);
    let mut write = 0usize;
    for read in 1..spans.len() {
        let (s, e) = spans[read];
        if s <= spans[write].1 {
            spans[write].1 = spans[write].1.max(e);
        } else {
            write += 1;
            spans[write] = (s, e);
        }
    }
    spans.truncate(write + 1);
}

/// Ensures `tree.node_index` covers every live node with a non-zero `NodeId`.
///
/// In-place flatten keeps `tree.node_index` current; this only rebuilds from `iter_slot_nodes()`
/// when `preserve_index` is `false` and `node_index.is_synced_len(tree.live_len())` does not hold.
pub(super) fn ensure_node_index_for_solve(tree: &mut types::TreeState, preserve_index: bool) {
    if preserve_index {
        debug_assert!(tree.node_index.len() >= tree.present_count());
        #[cfg(debug_assertions)]
        for (j, n) in tree.iter_present_slot_nodes() {
            debug_assert!(
                n.id != NodeId(0) && tree.node_index.get(&n.id) == Some(j),
                "place_in_place node_index mismatch at node {j}"
            );
        }
        return;
    }
    let live = tree.live_len();
    if (live == 0 && tree.node_index.len() == 0) || tree.node_index.is_synced_len(live) { return; }
    let mut idx = std::mem::take(&mut tree.node_index);
    idx.rebuild(live);
    for (s, n) in tree.iter_slot_nodes() {
        if n.id != NodeId(0) { idx.insert(n.id, s); }
    }
    tree.node_index = idx;
}

/// Resolves or mints a `NodeId` for a slot whose `id` is still `NodeId(0)`, recording the index
/// entry (and node snapshot when `record_node` is `true`).
#[cold]
#[inline(never)]
pub(super) fn assign_missing_node_id(tree: &mut types::TreeState, undo: &mut types::CommitUndo, slot: usize, record_node: bool) {
    let id = if let Some(id) = tree.path_ids.get(tree.node(slot).path.as_str()).copied() {
        id
    } else {
        let path = tree.node(slot).path.clone();
        let id = NodeId(tree.next_id);
        tree.next_id += 1;
        tree.path_ids.insert(path, id);
        id
    };
    if record_node { tree.record_node_mutation(slot, undo, None); }
    let old_id = tree.node(slot).id;
    tree.node_mut(slot).id = id;
    tree.record_built_id_change(slot, old_id, id, undo.saved_valid.then_some(undo));
    if tree.slot_of_id(id) != Some(slot) {
        if undo.saved_valid { tree.insert_index(id, slot, undo); } else { tree.node_index.insert(id, slot); }
    }
}

impl Measurement<'_> {
    /// Places `self.tree`'s present nodes in place using caller-pooled `scratch` buffers. When
    /// `preserve_index` is `true`, keeps `self.tree.node_index` intact (skipping `rebuild` and
    /// preserving any exiting entries) while still clearing per-solve metadata. Returns whether
    /// any present node carries an `above.fit` overlay.
    #[doc(hidden)] pub fn place_in_place(&mut self, taffy: &LayoutEngine, preserve_index: bool, scratch: &mut PlaceScratch) -> bool {
        let summary = self.place_inner(taffy, None, preserve_index, scratch);
        scratch.clean_text_spans = summary.clean_text_spans;
        scratch.clear();
        summary.has_above_fit
    }

    /// Resolves and stores a single ready anchored overlay `(i, j, b)` without cloning `Anchor`,
    /// writing into `self.tree.root_origins[i]` and returning the stored origin.
    pub(super) fn place_ready_anchor(
        &mut self, taffy: &LayoutEngine, entry: DeferredEntry,
        parent_origin: [f32; 2], size: (f32, f32), skip_node_undo: &mut [u64],
    ) -> [f32; 2] {
        let (i, j, b) = entry;
        let resolved = {
            let this: &Self = self;
            let tree: &types::TreeState = &this.tree;
            let geom = this.curr_geom(taffy);
            tree.node(i).above.as_ref().and_then(|a| {
                let inset_win = this.anchor_window_bounds(false);
                let win = if a.backdrop { clean_viewport_bounds(this.viewport) } else { inset_win };
                let target = match j {
                    // Anchors inside scroll viewports sit where they are scrolled (and stuck) to.
                    Some(j) => sticky::anchored_target_tree(tree, geom, this.scrolls, this.virtuals, j, this.viewport, inset_win),
                    None => a.explicit_target()?,
                };
                let bounds = if j.is_none() {
                    anchor_bounds_zoomed_tree(tree, geom, this.scrolls, this.virtuals, b, this.viewport, win)
                } else {
                    anchor_bounds_tree(tree, geom, this.scrolls, this.virtuals, b, this.viewport, win)
                };
                let (w, h) = size;
                if !rect_all_finite(target) || !rect_all_finite(bounds) || !w.is_finite() || !h.is_finite() { return None; }
                let clean_a;
                let a_base = if a.gap.is_finite() { a } else { clean_a = zoomed_gap(a, 1.0); &clean_a };
                let (x, y, mut side, mut align) = anchor_position_finite(a_base, target, (w, h), bounds)?;
                if let Some(j) = j {
                    let k = sanitize_zoom(inherited_zoom_tree(tree, i, &|m: &Node| m.static_scale));
                    if (k - 1.0).abs() > 1e-5 {
                        let zt = zoomed_rect_tree(tree, geom, this.scrolls, this.virtuals, j, target, this.viewport, inset_win);
                        let zb = anchor_bounds_zoomed_tree(tree, geom, this.scrolls, this.virtuals, b, this.viewport, win);
                        if rect_all_finite(zt) && rect_all_finite(zb) {
                            let za = zoomed_gap(a, k);
                            let (zw, zh) = (w * k, h * k);
                            let scaled = (if zw.is_finite() { zw.max(0.0) } else { 0.0 }, if zh.is_finite() { zh.max(0.0) } else { 0.0 });
                            (_, _, side, align) = anchor_position(&za, zt, scaled, zb);
                        }
                    }
                }
                Some((x, y, side, align))
            })
        };
        let (tree, undo) = (&mut *self.tree, &mut self.undo);
        let tl = tree.split_layout_mut();
        let mut rec = UndoRecorder::new(undo, skip_node_undo);
        if let Some((x, y, side, align)) = resolved {
            store_resolved_anchor_slot(&mut tl.nodes[i], i, taffy, tl.local_overrides, &mut tl.root_origins[i], (x, y), (parent_origin[0], parent_origin[1]), size, (side, align), rec.as_mut());
        } else {
            clear_resolved_anchor_slot(&mut tl.nodes[i], i, taffy, tl.local_overrides, &mut tl.root_origins[i], rec.as_mut());
        }
        tl.root_origins[i]
    }

    /// Places anchored overlays whose anchor or boundary appeared later in pre-order (or inside
    /// another deferred overlay), then updates their descendants' target rects to match. Cyclic
    /// overlays that never resolve are suppressed at `[0.0; 4]`.
    #[doc(hidden)] pub fn place_deferred(&mut self, taffy: &LayoutEngine, deferred: &mut Vec<(usize, Option<usize>, Option<usize>)>) {
        if !self.tree.topo_is_synced() { self.tree.sync_topo(); }
        self.tree.ensure_origins();
        let mut skip_node_undo = Vec::new();
        populate_skip_node_undo(&mut skip_node_undo, &self.undo, &self.delta);
        let (mut next, mut roots) = (Vec::new(), HashSet::default());
        self.place_deferred_with(taffy, deferred, &mut next, &mut roots, &mut skip_node_undo, &mut |_| {});
    }

    pub(super) fn place_deferred_with(
        &mut self, taffy: &LayoutEngine, deferred: &mut Vec<DeferredEntry>,
        next: &mut Vec<DeferredEntry>, roots: &mut HashSet<usize>,
        skip_node_undo: &mut [u64], on_cleared: &mut impl FnMut(usize),
    ) {
        next.clear();
        roots.clear();
        if deferred.is_empty() { return; }
        roots.extend(deferred.iter().map(|&(k, _, _)| k));
        let mut remaining = std::mem::take(deferred);
        while !remaining.is_empty() {
            next.clear();
            let mut progressed = false;
            for &(i, j, b) in &remaining {
                if has_deferred_dep_tree(&self.tree, roots, i, j, b) {
                    next.push((i, j, b));
                    continue;
                }
                let parent_origin = self.tree.parent_of(i).map_or([0.0, 0.0], |p| self.tree.root_origins[p]);
                let size = self.curr_geom(taffy).size(self.tree.node(i));
                let _ = self.place_ready_anchor(taffy, (i, j, b), parent_origin, size, skip_node_undo);
                let (tree, undo) = (&mut *self.tree, &mut self.undo);
                let tl = tree.split_layout_mut();
                let mut rec = UndoRecorder::new(undo, skip_node_undo);
                propagate_placed_subtree_undo(tl.nodes, tl.topo, taffy, tl.local_overrides, tl.root_origins, i, rec.as_mut(), on_cleared);
                progressed = true;
            }
            if !progressed {
                let (tree, undo) = (&mut *self.tree, &mut self.undo);
                let tl = tree.split_layout_mut();
                let mut rec = UndoRecorder::new(undo, skip_node_undo);
                for &(i, _, _) in next.iter() {
                    clear_resolved_anchor_slot(&mut tl.nodes[i], i, taffy, tl.local_overrides, &mut tl.root_origins[i], rec.as_mut());
                    propagate_placed_subtree_undo(tl.nodes, tl.topo, taffy, tl.local_overrides, tl.root_origins, i, rec.as_mut(), on_cleared);
                }
                next.clear();
                remaining.clear();
                break;
            }
            if next.is_empty() {
                remaining.clear();
                break;
            }
            roots.clear();
            roots.extend(next.iter().map(|&(k, _, _)| k));
            std::mem::swap(&mut remaining, next);
        }
        roots.clear();
        *deferred = remaining;
    }

    /// Re-resolves every non-offscreen `above` overlay (nested or detached, and transitively any
    /// overlay anchored to or bounded by one) whose trigger or boundary lies inside a subtree
    /// rooted in `moved_roots`, leaving independent overlays and subtrees beneath unmoved `above`
    /// overlays untouched. Each overlay is queued at most once; cycles stay bounded and suppressed
    /// via `place_deferred_with`.
    #[doc(hidden)] pub fn re_resolve_moved_overlays(&mut self, taffy: &LayoutEngine, moved_roots: &[usize]) {
        if !self.tree.topo_is_synced() { self.tree.sync_topo(); }
        self.tree.ensure_origins();
        let mut skip_node_undo = Vec::new();
        populate_skip_node_undo(&mut skip_node_undo, &self.undo, &self.delta);
        self.re_resolve_moved_overlays_with(taffy, moved_roots, &mut skip_node_undo);
    }

    pub(super) fn re_resolve_moved_overlays_with(&mut self, taffy: &LayoutEngine, moved_roots: &[usize], skip_node_undo: &mut [u64]) {
        let mut candidates = Vec::new();
        {
            let tree: &types::TreeState = &self.tree;
            for (i, n) in tree.walk_present_nodes() {
                if n.deferred_offscreen() { continue; }
                let Some(a) = n.above.as_ref() else { continue };
                let j = if a.rect.is_some() {
                    if a.explicit_target().is_none() { continue; }
                    None
                } else {
                    let Some(j) = present_anchor_index(tree, i, a) else { continue };
                    Some(j)
                };
                candidates.push((i, j, present_boundary_index(tree, i)));
            }
        }
        if candidates.is_empty() { return; }
        let mut moved = vec![false; self.tree.slot_cap()];
        let mut has_new_roots = false;
        for &r in moved_roots {
            if r < moved.len() && !moved[r] {
                moved[r] = true;
                has_new_roots = true;
            }
        }
        let mut queued = vec![false; candidates.len()];
        let (mut batch, mut next, mut roots) = (Vec::new(), Vec::new(), HashSet::default());
        while has_new_roots {
            has_new_roots = false;
            loop {
                let mut added = false;
                for (ci, &(i, j, b)) in candidates.iter().enumerate() {
                    if queued[ci] { continue; }
                    if j.is_some_and(|j| in_moved_subtree_tree(&self.tree, &moved, j))
                        || b.is_some_and(|b| in_moved_subtree_tree(&self.tree, &moved, b))
                    {
                        queued[ci] = true;
                        moved[i] = true;
                        batch.push((i, j, b));
                        added = true;
                    }
                }
                if !added { break; }
            }
            if batch.is_empty() { break; }
            self.place_deferred_with(taffy, &mut batch, &mut next, &mut roots, skip_node_undo, &mut |cleared| {
                if cleared < moved.len() && !moved[cleared] {
                    moved[cleared] = true;
                    has_new_roots = true;
                }
            });
        }
    }

    pub(super) fn apply_span_y(&mut self, taffy: &LayoutEngine, i: usize, moved_roots: &mut Vec<usize>, skip_node_undo: &mut [u64]) {
        let Some(parent) = self.tree.parent_of(i) else { return };
        let found = {
            let tree: &types::TreeState = &self.tree;
            let Some(key) = tree.node(i).cold.get().and_then(|c| c.span_y_of.as_deref()) else { return };
            let mut hit = None;
            let mut cursor = tree.walk_present_from_skip(parent);
            while let Some(j) = cursor.next() {
                if j == parent { continue; }
                if j == i { cursor.skip_subtree(i); continue; }
                if tree.node(j).key.as_deref() == Some(key) { hit = Some(j); break; }
            }
            hit
        };
        let Some(j) = found else { return };
        let py = self.tree.root_origins[parent][1];
        let [_, y0, _, y1] = self.curr_geom(taffy).target_tree(&self.tree, j);
        if !py.is_finite() || !y0.is_finite() || !y1.is_finite() { return; }
        let (h, ly) = ((y1 - y0).max(0.0), y0 - py);
        let ny1 = y0 + h;
        if !h.is_finite() || !ly.is_finite() || !ny1.is_finite() { return; }
        let [_, prev_y0, _, prev_y1] = self.curr_geom(taffy).target_tree(&self.tree, i);
        let (prev_y0_bits, prev_y1_bits) = (prev_y0.to_bits(), prev_y1.to_bits());
        let (tree, undo) = (&mut *self.tree, &mut self.undo);
        let tl = tree.split_layout_mut();
        let mut rec = UndoRecorder::new(undo, skip_node_undo);
        let cur = types::NodeGeom::with_overrides(taffy, tl.local_overrides).local(tl.nodes, i);
        write_local_override_slot(tl.local_overrides, &mut tl.nodes[i], i, MRect::new(cur.x, ly, cur.w, h), false, rec.as_mut());
        let next_origin = [tl.root_origins[i][0], y0];
        write_origin_ref(&mut tl.root_origins[i], i, next_origin, rec.as_mut());
        let y0_changed = y0.to_bits() != prev_y0_bits;
        let y1_changed = ny1.to_bits() != prev_y1_bits;
        if y0_changed {
            propagate_placed_subtree_undo(tl.nodes, tl.topo, taffy, tl.local_overrides, tl.root_origins, i, rec.as_mut(), &mut |cleared| moved_roots.push(cleared));
        }
        if y0_changed || y1_changed { moved_roots.push(i); }
    }
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn place_span_y(&mut self, taffy: &LayoutEngine, i: usize) {
        if !self.tree.topo_is_synced() { self.tree.sync_topo(); }
        self.tree.ensure_origins();
        let mut skip_node_undo = Vec::new();
        populate_skip_node_undo(&mut skip_node_undo, &self.undo, &self.delta);
        let mut moved_roots = Vec::new();
        self.apply_span_y(taffy, i, &mut moved_roots, &mut skip_node_undo);
        if !moved_roots.is_empty() {
            self.re_resolve_moved_overlays_with(taffy, &moved_roots, &mut skip_node_undo);
        }
    }
}

/// Whether `cur` is in `moved` or descends from a node in `moved` without crossing an unmoved
/// `above` overlay (whose subtree is skipped by propagation).
fn in_moved_subtree_tree(tree: &types::TreeState, moved: &[bool], mut cur: usize) -> bool {
    let mut limit = tree.live_len();
    while limit > 0 {
        limit -= 1;
        if moved.get(cur).copied().unwrap_or(false) { return true; }
        let Some(n) = tree.get_node(cur) else { return false };
        if n.above.is_some() { return false; }
        let Some(p) = n.parent().filter(|&p| p != cur) else { return false };
        cur = p;
    }
    false
}
