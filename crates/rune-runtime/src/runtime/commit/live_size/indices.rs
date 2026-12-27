//! Bounded reusable scratch buffers and indexed text / `aspect_fit` / scroll / trailing scan
//! helpers for in-place [`super`] `live_size` and `live_text_reflow` passes.
//!
//! Static structural index lists are cached across consecutive passes sharing the same
//! `(commit_gen, nodes_gen)` and slice identity (never across commits), fall back to full-tree
//! scans on any membership mismatch, preserve exact ascending tree order where both `aspect_fit`
//! and text apply, and clear and shrink to bounded floors during `FrameState::rest()`
//! (`trim_unused` / `rest`).

use super::super::*;

/// Reads a node's resolved `(local, inset)` with a single `raw_box` lookup on the common
/// un-flagged, non-deferred fast path.
#[inline(always)]
#[doc(hidden)] pub fn read_local_inset(geom: types::NodeGeom<'_>, nodes: &[Node], n: &Node) -> (MRect, [f32; 4]) {
    if !n.deferred_offscreen() && n.geom_flags.is_empty() {
        let b = geom.raw_box(n);
        let mut ins = b.inset;
        if n.flow() == crate::el::Flow::Rtl {
            ins.swap(0, 2);
        }
        return (MRect::new(b.x, b.y, b.w, b.h), ins);
    }
    (geom.local_of(nodes, n), geom.inset(n))
}

#[inline(always)]
pub(crate) fn slot_is_present(nodes: &[Node], alive: &[u64], s: usize) -> bool {
    s < nodes.len()
        && alive.get(s >> 6).is_some_and(|&w| (w >> (s & 63)) & 1 != 0)
        && !nodes[s].geom_flags.is_exiting()
}

#[inline]
pub(crate) fn next_present_skip_in(nodes: &[Node], topo: &[types::SlotTopo], root: usize, mut cur: usize) -> Option<usize> {
    while cur != root {
        let mut s = topo[cur].next_sibling;
        while s != types::TOPO_NONE {
            let si = s as usize;
            if !nodes[si].geom_flags.is_exiting() { return Some(si); }
            s = topo[si].next_sibling;
        }
        cur = nodes[cur].parent()?;
    }
    None
}

#[inline]
pub(crate) fn next_present_in(nodes: &[Node], topo: &[types::SlotTopo], root: usize, cur: usize) -> Option<usize> {
    let mut c = topo.get(cur).map_or(types::TOPO_NONE, |t| t.first_child);
    while c != types::TOPO_NONE {
        let ci = c as usize;
        if !nodes[ci].geom_flags.is_exiting() { return Some(ci); }
        c = topo[ci].next_sibling;
    }
    next_present_skip_in(nodes, topo, root, cur)
}

#[inline(always)]
fn spec_needs_inline(spec: &crate::el::TextSpec) -> bool {
    spec.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| !r.inline_boxes.is_empty() || r.trailing_last_line.is_some() || r.ellipsis_el.is_some() || !r.line_widgets.is_empty())
}

/// Fast O(1) membership stamp recorded when [`LiveSizeScratch`] snapshots a slice so cached
/// indices reject length changes, cross-commit slices, `nodes_gen` bumps, pointer swaps, subtree
/// shifts, and same-length replacements whose boundary node IDs differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IndexStamp {
    commit_gen: u64,
    nodes_gen: u64,
    subroot: usize,
    slot_cap: usize,
    present_count: usize,
    nodes_ptr: usize,
    first_id: Option<NodeId>,
    last_id: Option<NodeId>,
}

impl IndexStamp {
    #[inline]
    fn for_tree(tree: &types::TreeState, commit_gen: u64, nodes_gen: u64) -> Self {
        let slot_cap = tree.slot_cap();
        let root = tree.root_slot();
        Self {
            commit_gen, nodes_gen, subroot: root.unwrap_or(usize::MAX),
            slot_cap, present_count: tree.present_count(), nodes_ptr: tree.storage_ptr(),
            first_id: root.and_then(|r| tree.get_node(r)).map(|n| n.id),
            last_id: slot_cap.checked_sub(1).and_then(|s| tree.get_node(s)).map(|n| n.id),
        }
    }

    #[inline]
    fn for_subtree(tree: &types::TreeState, subroot: usize, commit_gen: u64, sub_len: usize, last_slot: Option<usize>) -> Self {
        Self {
            commit_gen, nodes_gen: tree.nodes_gen(), subroot,
            slot_cap: tree.slot_cap(), present_count: sub_len, nodes_ptr: tree.storage_ptr(),
            first_id: tree.get_node(subroot).map(|n| n.id),
            last_id: last_slot.and_then(|s| tree.get_node(s)).map(|n| n.id),
        }
    }
}

/// Bounded reusable scratch buffers for in-place `live_size` and `live_text_reflow` passes.
#[derive(Default)]
#[doc(hidden)] pub struct LiveSizeScratch {
    #[doc(hidden)] pub prev: Vec<(MRect, [f32; 4])>,
    #[doc(hidden)] pub text_nodes: Vec<usize>,
    #[doc(hidden)] pub aspect_fit_nodes: Vec<usize>,
    #[doc(hidden)] pub scroll_nodes: Vec<usize>,
    #[doc(hidden)] pub trailing_nodes: Vec<usize>,
    #[doc(hidden)] pub trailing_sizes: Vec<(usize, [f32; 2])>,
    #[doc(hidden)] pub rows: Vec<usize>,
    #[doc(hidden)] pub resolved: Vec<(f32, f32)>,
    #[doc(hidden)] pub next_overrides: HashMap<NodeId, MRect>,
    #[doc(hidden)] pub next_origins: Vec<[f32; 2]>,
    #[doc(hidden)] pub place: crate::runtime::anchor::layout::PlaceScratch,
    #[doc(hidden)] pub measure: text_layout::MeasureScratch,
    #[doc(hidden)] pub released_text: text_layout::ReleasedTextMap,
    #[doc(hidden)] pub saved_flags: Vec<types::NodeGeomFlags>,
    #[doc(hidden)] pub saved_origins: Vec<[f32; 2]>,
    #[doc(hidden)] pub subtree_slots: Vec<usize>,
    #[doc(hidden)] pub subtree_text_pos: Vec<usize>,
    #[doc(hidden)] pub has_trailing: bool,
    #[doc(hidden)] pub has_auto_line_widgets: bool,
    #[doc(hidden)] pub has_fit_above: bool,
    #[doc(hidden)] pub has_inline: bool,
    stamp: Option<IndexStamp>,
    prev_valid: bool,
    prev_live_paint_text_gen: u64,
    prev_cull_gen: u64,
    prev_had_reflow_widths: bool,
    prev_has_zero_inline: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub force_full_scan: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub disable_text_layout_reuse: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub bump_epoch_once_in_relayout: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub retry_merge_runs: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub index_builds: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub index_hits: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub prev_reuses: usize,
}

impl LiveSizeScratch {
    #[inline]
    fn clear_transient(&mut self) {
        self.trailing_sizes.clear(); self.rows.clear(); self.resolved.clear();
        self.next_overrides.clear(); self.next_origins.clear(); self.place.clear(); self.measure.clear(); self.released_text.clear(); self.saved_flags.clear(); self.saved_origins.clear(); self.subtree_slots.clear(); self.subtree_text_pos.clear();
    }

    /// Clears all cached and per-pass contents while keeping allocated capacity warm.
    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.prev.clear(); self.text_nodes.clear(); self.aspect_fit_nodes.clear();
        self.scroll_nodes.clear(); self.trailing_nodes.clear();
        self.clear_transient();
        (self.has_trailing, self.has_auto_line_widgets, self.has_fit_above, self.has_inline) = (false, false, false, false);
        (self.stamp, self.prev_valid, self.prev_has_zero_inline, self.prev_cull_gen) = (None, false, false, 0);
    }

    /// Finishes an in-place `live_size` pass, clearing per-pass scratch while optionally keeping
    /// stamped static indices (and incrementally updated `prev` bounds) warm for the next tick.
    #[inline]
    #[doc(hidden)] pub fn end_pass(&mut self, keep_indices: bool, keep_prev: bool, live_paint_text_gen: u64, had_reflow_widths: bool, has_zero_inline: bool, cull_gen: u64) {
        if !keep_indices { self.clear(); return; }
        self.clear_transient();
        if keep_prev {
            self.prev_valid = true;
            self.prev_live_paint_text_gen = live_paint_text_gen;
            self.prev_had_reflow_widths = had_reflow_widths;
            self.prev_has_zero_inline = has_zero_inline;
            self.prev_cull_gen = cull_gen;
        } else {
            self.prev.clear();
            (self.prev_valid, self.prev_has_zero_inline, self.prev_cull_gen) = (false, false, 0);
        }
    }

    #[inline] #[doc(hidden)] pub fn prev_had_zero_inline(&self) -> bool { self.prev_has_zero_inline }

    #[inline]
    #[doc(hidden)] pub fn reuse_text_layouts(&self) -> bool {
        #[cfg(any(test, feature = "test-helpers"))]
        {
            !self.disable_text_layout_reuse
        }
        #[cfg(not(any(test, feature = "test-helpers")))]
        {
            true
        }
    }

    #[inline]
    #[doc(hidden)] pub fn collect_indices(&self) -> bool {
        #[cfg(any(test, feature = "test-helpers"))]
        {
            !self.force_full_scan
        }
        #[cfg(not(any(test, feature = "test-helpers")))]
        {
            true
        }
    }

    /// Prepares `prev` bounds (indexed by `NodeSlot`) and static structural indices for `tree`,
    /// reusing cached index lists when `(commit_gen, nodes_gen)` and tree storage identity match,
    /// and skipping the `prev` scan when `allow_prev_reuse` holds, `cull_gen` matches the previous
    /// pass's `EagerScrollCullState::mutation_gen`, and no inline text layout mutated between
    /// passes. Returns `true` when `prev` was reused without rescanning.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn prepare(
        &mut self,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        commit_gen: u64,
        nodes_gen: u64,
        allow_prev_reuse: bool,
        live_paint_text_gen: u64,
        has_reflow_widths: bool,
        cull_gen: u64,
    ) -> bool {
        if !self.collect_indices() {
            self.snapshot_inner(tree, geom, commit_gen, nodes_gen, false);
            return false;
        }
        let slot_cap = tree.slot_cap();
        let want = IndexStamp::for_tree(tree, commit_gen, nodes_gen);
        if self.stamp == Some(want) {
            self.clear_transient();
            #[cfg(any(test, feature = "test-helpers"))]
            { self.index_hits += 1; }
            let prev_reused = self.prev_valid
                && self.prev.len() == slot_cap
                && allow_prev_reuse
                && self.prev_cull_gen == cull_gen
                && (!self.has_inline
                    || (self.prev_live_paint_text_gen == live_paint_text_gen
                        && !self.prev_had_reflow_widths
                        && !has_reflow_widths));
            let slots = tree.slots_slice();
            if prev_reused {
                #[cfg(debug_assertions)]
                for (i, n) in tree.walk_present_nodes() {
                    let (exp_r, exp_ins) = read_local_inset(geom, slots, n);
                    debug_assert!(
                        types::rect_bits_eq(self.prev[i].0, exp_r) && types::inset_bits_eq(self.prev[i].1, exp_ins),
                        "LiveSizeScratch::prev mismatch at node {i}: cached={:?} actual=({:?}, {:?})",
                        self.prev[i], exp_r, exp_ins,
                    );
                }
                #[cfg(any(test, feature = "test-helpers"))]
                { self.prev_reuses += 1; }
                return true;
            }
            self.prev.resize(slot_cap, (MRect::ZERO, [0.0; 4]));
            for (i, n) in tree.walk_present_nodes() {
                self.prev[i] = read_local_inset(geom, slots, n);
            }
            self.prev_valid = false;
            return false;
        }
        self.snapshot_inner(tree, geom, commit_gen, nodes_gen, true);
        #[cfg(any(test, feature = "test-helpers"))]
        { self.index_builds += 1; }
        false
    }

    fn snapshot_inner(&mut self, tree: &types::TreeState, geom: types::NodeGeom<'_>, commit_gen: u64, nodes_gen: u64, collect: bool) {
        self.clear();
        self.prev.resize(tree.slot_cap(), (MRect::ZERO, [0.0; 4]));
        let slots = tree.slots_slice();
        for (i, n) in tree.walk_present_nodes() {
            self.prev[i] = read_local_inset(geom, slots, n);
            if !collect { continue; }
            if let Some(spec) = n.text_spec() {
                self.text_nodes.push(i);
                if let Some(rare) = spec.cold.get().and_then(|c| c.rare.get()) {
                    if rare.trailing_last_line.is_some() {
                        (self.has_trailing, self.has_inline) = (true, true);
                        self.trailing_nodes.push(i);
                    } else if !rare.inline_boxes.is_empty() || !rare.line_widgets.is_empty() {
                        self.has_inline = true;
                    }
                    if rare.line_widgets.iter().any(|w| w.auto) { self.has_auto_line_widgets = true; }
                }
            }
            if let Some(cold) = n.cold.get() {
                if cold.scroll.is_some() { self.scroll_nodes.push(i); }
                if let Some(rare) = cold.rare.get() {
                    if rare.aspect_fit.is_some() { self.aspect_fit_nodes.push(i); }
                    if rare.above.as_ref().is_some_and(|a| a.fit) { self.has_fit_above = true; }
                }
            }
        }
        self.stamp = collect.then(|| IndexStamp::for_tree(tree, commit_gen, nodes_gen));
    }

    /// Snapshots `(local, inset)` for `tree` and collects present text, `aspect_fit`, scroll, and
    /// trailing slots in pre-order, stamped with `(commit_gen, 0)` and storage identity.
    #[doc(hidden)] pub fn snapshot(&mut self, tree: &types::TreeState, geom: types::NodeGeom<'_>, commit_gen: u64) {
        let collect = self.collect_indices();
        self.snapshot_inner(tree, geom, commit_gen, 0, collect);
    }

    #[inline]
    fn push_subtree_slot(&mut self, slots: &[Node], geom: types::NodeGeom<'_>, i: usize, collect: bool) {
        let pos = self.subtree_slots.len();
        self.subtree_slots.push(i);
        let n = &slots[i];
        self.prev.push((geom.local(slots, i), geom.inset(n)));
        if collect && let Some(spec) = n.text_spec() {
            self.text_nodes.push(i);
            self.subtree_text_pos.push(pos);
            if spec.cold.trailing_last_line.is_some() { self.has_trailing = true; }
            if inline::has_auto_line_widgets(spec) { self.has_auto_line_widgets = true; }
        }
    }

    /// Snapshots `(local, inset)` and `subtree_slots` for the present subtree rooted at `subroot`
    /// in pre-order, collecting present text slots into `text_nodes` (paired with `subtree_text_pos`).
    #[doc(hidden)] pub fn snapshot_subtree(&mut self, tree: &types::TreeState, geom: types::NodeGeom<'_>, subroot: usize, commit_gen: u64) {
        self.clear();
        if !tree.is_present(subroot) { return; }
        let collect = self.collect_indices();
        let slots = tree.slots_slice();
        if tree.topo_is_synced() {
            for i in tree.walk_present_from(subroot) { self.push_subtree_slot(slots, geom, i, collect); }
        } else {
            for (i, _) in tree.iter_present_slot_nodes() {
                if tree.contains_descendant(subroot, i) { self.push_subtree_slot(slots, geom, i, collect); }
            }
        }
        self.stamp = collect.then(|| {
            IndexStamp::for_subtree(tree, subroot, commit_gen, self.subtree_slots.len(), self.subtree_slots.last().copied())
        });
    }

    /// Whether the collected index lists match `tree` for `commit_gen` (`nodes_gen = 0`).
    #[inline]
    #[doc(hidden)] pub fn can_use_indices(&self, tree: &types::TreeState, commit_gen: u64) -> bool {
        self.can_use_indices_for_gen(tree, commit_gen, 0)
    }

    /// Whether the collected index lists match `tree` for `(commit_gen, nodes_gen)`.
    #[inline]
    #[doc(hidden)] pub fn can_use_indices_for_gen(&self, tree: &types::TreeState, commit_gen: u64, nodes_gen: u64) -> bool {
        self.collect_indices()
            && self.stamp == Some(IndexStamp::for_tree(tree, commit_gen, nodes_gen))
            && self.prev.len() == tree.slot_cap()
    }

    /// Whether the collected subtree index list matches `tree` at `(subroot, commit_gen)`.
    #[inline]
    #[doc(hidden)] pub fn can_use_subtree_indices(&self, tree: &types::TreeState, subroot: usize, commit_gen: u64) -> bool {
        self.collect_indices()
            && self.stamp == Some(IndexStamp::for_subtree(tree, subroot, commit_gen, self.subtree_slots.len(), self.subtree_slots.last().copied()))
            && self.prev.len() == self.subtree_slots.len()
            && self.text_nodes.len() == self.subtree_text_pos.len()
    }

    /// Heap capacity (bytes) currently retained across cached index lists and scratch buffers.
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.prev.capacity().saturating_mul(size_of::<(MRect, [f32; 4])>())
            .saturating_add(self.text_nodes.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.aspect_fit_nodes.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.scroll_nodes.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.trailing_nodes.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.trailing_sizes.capacity().saturating_mul(size_of::<(usize, [f32; 2])>()))
            .saturating_add(self.rows.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.resolved.capacity().saturating_mul(size_of::<(f32, f32)>()))
            .saturating_add(self.subtree_slots.capacity().saturating_add(self.subtree_text_pos.capacity()).saturating_mul(size_of::<usize>()))
            .saturating_add(self.saved_flags.capacity().saturating_mul(size_of::<types::NodeGeomFlags>()))
            .saturating_add(self.next_origins.capacity().saturating_add(self.saved_origins.capacity()).saturating_mul(size_of::<[f32; 2]>()))
            .saturating_add(self.next_overrides.capacity().saturating_mul(size_of::<(NodeId, MRect)>().saturating_add(1)))
            .saturating_add(self.released_text.capacity().saturating_mul(size_of::<(usize, text_layout::ReleasedText)>().saturating_add(1)))
            .saturating_add(self.place.retained_bytes())
            .saturating_add(self.measure.retained_bytes())
    }

    /// Clears and shrinks scratch buffers to bounded floors during rest and periodic trim.
    #[doc(hidden)] pub fn rest(&mut self) {
        use crate::runtime::rest::{shrink_clear, shrink_map};
        (self.has_trailing, self.has_auto_line_widgets, self.has_fit_above, self.has_inline) = (false, false, false, false);
        (self.stamp, self.prev_valid, self.prev_has_zero_inline, self.prev_cull_gen) = (None, false, false, 0);
        shrink_clear(&mut self.prev, 64); shrink_clear(&mut self.text_nodes, 64);
        shrink_clear(&mut self.aspect_fit_nodes, 16); shrink_clear(&mut self.scroll_nodes, 16);
        shrink_clear(&mut self.trailing_nodes, 16); shrink_clear(&mut self.trailing_sizes, 16);
        shrink_clear(&mut self.rows, 32); shrink_clear(&mut self.resolved, 32);
        shrink_clear(&mut self.saved_flags, 64);
        shrink_clear(&mut self.next_origins, 64);
        shrink_clear(&mut self.saved_origins, 64);
        shrink_clear(&mut self.subtree_slots, 64); shrink_clear(&mut self.subtree_text_pos, 64);
        self.next_overrides.clear(); shrink_map(&mut self.next_overrides, 16);
        self.place.rest();
        self.measure.rest();
        self.released_text.clear();
        if self.released_text.capacity() > 64 { self.released_text.shrink_to(64); }
    }
}

#[inline]
fn reset_aspect_fit_node(taffy: &mut LayoutEngine, nodes: &[Node], i: usize) {
    if let Some(fit) = nodes[i].cold.get().and_then(|c| c.aspect_fit.as_deref()) {
        let parent_row = nodes[i].parent().is_some_and(|p| {
            matches!(
                taffy.style(nodes[p].taffy).flex_direction(),
                FlexDirection::Row | FlexDirection::RowReverse
            )
        });
        taffy.set_style_and_mark_ancestors(
            nodes[i].taffy,
            fit_room(&fit.1, parent_row),
            std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
        );
    }
}

#[inline]
fn mark_dirty_with_ancestors(taffy: &mut LayoutEngine, nodes: &[Node], n: &Node) {
    taffy.mark_dirty_and_ancestors(n.taffy, std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy));
}

#[doc(hidden)] pub fn reset_aspect_fit_nodes(taffy: &mut LayoutEngine, tree: &types::TreeState, aspect_fit_nodes: Option<&[usize]>) {
    let nodes = tree.slots_slice();
    if let Some(indices) = aspect_fit_nodes {
        for &i in indices { reset_aspect_fit_node(taffy, nodes, i); }
    } else {
        for (i, _) in tree.walk_present_nodes() { reset_aspect_fit_node(taffy, nodes, i); }
    }
}

#[doc(hidden)] pub fn mark_stale_text_dirty(taffy: &mut LayoutEngine, tree: &types::TreeState, text_nodes: Option<&[usize]>, text_epoch: u64) {
    let nodes = tree.slots_slice();
    let mark = |taffy: &mut LayoutEngine, n: &Node| {
        if n.text().is_some_and(|t| t.redacted || n.text_epoch() != text_epoch) {
            mark_dirty_with_ancestors(taffy, nodes, n);
        }
    };
    if let Some(indices) = text_nodes {
        for &i in indices { mark(taffy, &nodes[i]); }
    } else {
        for (_, n) in tree.walk_present_nodes() { mark(taffy, n); }
    }
}

#[doc(hidden)] pub fn mark_all_text_dirty(taffy: &mut LayoutEngine, tree: &types::TreeState, text_nodes: Option<&[usize]>) {
    let nodes = tree.slots_slice();
    let mark = |taffy: &mut LayoutEngine, n: &Node| {
        if n.has_text() { mark_dirty_with_ancestors(taffy, nodes, n); }
    };
    if let Some(indices) = text_nodes {
        for &i in indices { mark(taffy, &nodes[i]); }
    } else {
        for (_, n) in tree.walk_present_nodes() { mark(taffy, n); }
    }
}

#[doc(hidden)] pub fn fit_aspect_fit_nodes(taffy: &mut LayoutEngine, tree: &types::TreeState, aspect_fit_nodes: Option<&[usize]>) -> bool {
    let nodes = tree.slots_slice();
    let mut fit_one = |n: &Node| -> bool {
        let Some(fit) = n.cold.get().and_then(|c| c.aspect_fit.as_deref()) else { return false; };
        let style = fitted(fit.0, &fit.1, taffy.box_layout(n.taffy).size());
        taffy.set_style_and_mark_ancestors(n.taffy, style, std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy));
        true
    };
    let mut refit = false;
    if let Some(indices) = aspect_fit_nodes {
        for &i in indices { refit |= fit_one(&nodes[i]); }
    } else {
        for (_, n) in tree.walk_present_nodes() { refit |= fit_one(n); }
    }
    refit
}

fn nth_direct_child(nodes: &[Node], topo: &[types::SlotTopo], parent_idx: usize, ord: usize) -> Option<usize> {
    let (mut cur, mut c) = (0usize, topo.get(parent_idx).map_or(types::TOPO_NONE, |t| t.first_child));
    while c != types::TOPO_NONE {
        let ci = c as usize;
        if !nodes[ci].geom_flags.is_exiting() {
            if cur == ord { return Some(ci); }
            cur += 1;
        }
        c = topo[ci].next_sibling;
    }
    None
}

/// Measures `trailing_on_last_line` children into caller-pooled `out` (kept sorted ascending by
/// `NodeSlot` for binary search while measuring in reverse pre-order), iterating cached
/// `trailing_nodes` when available instead of scanning `tree`.
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn measure_trailing_into(
    taffy: &mut LayoutEngine, tree: &mut types::TreeState, text: &mut TextSystem, scale: f32,
    released: &mut text_layout::ReleasedTextMap, reuse_text: bool,
    trailing_nodes: Option<&[usize]>, out: &mut Vec<(usize, [f32; 2])>,
) {
    out.clear();
    let root_slot = tree.root_slot().filter(|&r| tree.is_present(r));
    let types::TreeLayoutMut { nodes, topo, alive, tables, local_overrides, .. } = tree.split_layout_mut();
    let Some(indices) = trailing_nodes else {
        *out = if reuse_text {
            inline::measure_trailing_children_recording(taffy, nodes, topo, root_slot, tables, local_overrides, text, scale, released)
        } else {
            inline::measure_trailing_children(taffy, nodes, topo, root_slot, tables, text, scale)
        };
        return;
    };
    if indices.is_empty() { return; }
    let trailing_of = |n: &Node| n.text_spec().and_then(|t| t.cold.get()?.rare.get()?.trailing_last_line);
    let room = Size { width: AvailableSpace::MaxContent, height: AvailableSpace::MaxContent };
    for &parent_idx in indices.iter().rev() {
        let Some(trailing) = trailing_of(&nodes[parent_idx]) else { continue };
        let sz = if let Some(child_idx) = nth_direct_child(nodes, topo, parent_idx, trailing.child as usize) {
            let child_taffy = nodes[child_idx].taffy;
            if reuse_text {
                text_layout::compute_layout_with_trailing_live(taffy, child_taffy, room, false, nodes, tables, local_overrides, topo, alive, Some(child_idx), text, scale, out, released);
            } else {
                text_layout::compute_layout_with_trailing(taffy, child_taffy, room, nodes, tables, text, scale, out);
            }
            let l = taffy.box_layout(child_taffy);
            [l.w.max(0.0), l.h.max(0.0)]
        } else { [0.0, 0.0] };
        let pos = out.partition_point(|&(k, _)| k < parent_idx);
        out.insert(pos, (parent_idx, sz));
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn measure_auto_line_widgets(
    taffy: &mut LayoutEngine, tree: &mut types::TreeState, text: &mut TextSystem, scale: f32,
    trailing_sizes: &[(usize, [f32; 2])], released: &mut text_layout::ReleasedTextMap, reuse_text: bool,
) -> bool {
    let root_slot = tree.root_slot().filter(|&r| tree.is_present(r));
    let types::TreeLayoutMut { nodes, topo, tables, local_overrides, .. } = tree.split_layout_mut();
    if reuse_text {
        inline::measure_auto_line_widgets_recording(taffy, nodes, topo, root_slot, tables, local_overrides, text, scale, trailing_sizes, released)
    } else {
        inline::measure_auto_line_widgets_mut(taffy, nodes, topo, root_slot, tables, text, scale, trailing_sizes, None)
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn compute_layout(
    taffy: &mut LayoutEngine, root: SlotId, room: Size<AvailableSpace>, subtree: bool,
    tree: &mut types::TreeState, root_slot: Option<usize>, text_nodes: Option<&[usize]>,
    text: &mut TextSystem, scale: f32, trailing_sizes: &[(usize, [f32; 2])],
    released: &mut text_layout::ReleasedTextMap, measure: &mut text_layout::MeasureScratch, reuse_text: bool,
) {
    let types::TreeLayoutMut { nodes, topo, alive, tables, local_overrides, .. } = tree.split_layout_mut();
    if reuse_text {
        text_layout::compute_layout_with_trailing_live_scratch(
            taffy, root, room, subtree, nodes, tables, local_overrides, topo, alive, root_slot, text_nodes, text, scale, trailing_sizes, released, measure,
        );
    } else if subtree {
        text_layout::compute_subtree_layout_with_trailing(taffy, root, room, nodes, tables, text, scale, trailing_sizes);
    } else {
        text_layout::compute_layout_with_trailing(taffy, root, room, nodes, tables, text, scale, trailing_sizes);
    }
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn relayout_text_nodes(
    taffy: &mut LayoutEngine, text: &mut TextSystem, tree: &mut types::TreeState,
    prev_overrides: &HashMap<NodeId, MRect>, prev: &[(MRect, [f32; 4])],
    text_nodes: Option<&[usize]>, allow_fast_skip: bool, has_inline: bool,
    mut released_text: Option<&mut text_layout::ReleasedTextMap>, cur_epoch: u64, scale: f32,
) -> bool {
    let root = tree.root_slot().filter(|&r| tree.is_present(r));
    let types::TreeLayoutMut { nodes, topo, tables, local_overrides, root_origins, .. } = tree.split_layout_mut();
    let mut any_kept = false;
    if let Some(indices) = text_nodes {
        let fast_skip = allow_fast_skip && taffy.boxes_clean_since_apply();
        let no_prev_ov = prev_overrides.is_empty();
        for &i in indices {
            let n = &nodes[i];
            if !n.has_text() { continue; }
            if fast_skip
                && !n.deferred_offscreen()
                && !n.geom_flags.has_non_raw_size()
                && !taffy.is_box_written(n.taffy)
                && (no_prev_ov || !prev_overrides.contains_key(&n.id))
                && !released_text.as_deref().is_some_and(|m| !m.is_empty() && m.contains_key(&i))
                && let Some(tn) = n.cold.text_ref()
                && tn.epoch == cur_epoch
                && let Some(layout) = tn.layout.as_ref()
                && !matches!(layout, crate::text::TextLayout::Paragraphs(_))
                && (!has_inline || !spec_needs_inline(&tn.spec))
            {
                #[cfg(debug_assertions)]
                if let Some(&(old_local, old_inset)) = prev.get(i) {
                    let g = types::NodeGeom::with_overrides(taffy, local_overrides);
                    let (nw, nh) = g.size(n);
                    let ni = g.inset(n);
                    debug_assert_eq!(nw.to_bits(), old_local.w.to_bits(), "fast text skip width mismatch at {i}");
                    debug_assert_eq!(nh.to_bits(), old_local.h.to_bits(), "fast text skip height mismatch at {i}");
                    debug_assert!(types::inset_bits_eq(ni, old_inset), "fast text skip inset mismatch at {i}");
                }
                any_kept = true;
                continue;
            }
            let (old_local, old_inset) = prev.get(i).copied().unwrap_or((MRect::ZERO, [0.0; 4]));
            any_kept |= super::reflow::relayout_text_node(
                taffy, text, nodes, topo, tables, local_overrides, root_origins, i, old_local, old_inset, released_text.as_deref_mut(), cur_epoch, scale,
            );
        }
    } else if let Some(root) = root {
        let mut cur = Some(root);
        while let Some(i) = cur {
            cur = next_present_in(nodes, topo, root, i);
            if nodes[i].has_text() {
                let (old_local, old_inset) = prev.get(i).copied().unwrap_or((MRect::ZERO, [0.0; 4]));
                any_kept |= super::reflow::relayout_text_node(
                    taffy, text, nodes, topo, tables, local_overrides, root_origins, i, old_local, old_inset, released_text.as_deref_mut(), cur_epoch, scale,
                );
            }
        }
    }
    any_kept
}

/// Resolves a growth-row virtual-list parent and whether its `scene_before` spacer changed since
/// before the current `live_size` pass. Callers gate on `parent.virtual_list()` and cache the
/// last parent index to avoid per-row string hash lookups.
#[inline]
#[doc(hidden)] pub fn lookup_growth_virtual<'a>(
    parent: &Node,
    virtuals: &'a HashMap<String, crate::el::virtual_list::VirtualList>,
    prev_inline: &[(NodeId, f64)],
    prev_extra: &[(NodeId, f64)],
) -> Option<(&'a crate::el::virtual_list::VirtualList, bool)> {
    let v = virtuals.get(parent.path.as_str())?;
    if !v.uses_growth_rows() {
        return None;
    }
    let tb = v.scene_before();
    let pid = parent.id;
    let prev_b = prev_inline
        .iter()
        .chain(prev_extra)
        .find(|&&(id, _)| id == pid)
        .map(|&(_, b)| b);
    Some((v, prev_b.is_none_or(|old_b| old_b.to_bits() != tb.to_bits())))
}

/// Lands bottom-follow slack on each scroll viewport whose own box or direct child rect moved.
#[doc(hidden)] pub fn land_moved_scroll_slack(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    prev: &[(MRect, [f32; 4])],
    scroll_nodes: Option<&[usize]>,
    scrolls: &mut HashMap<NodeId, types::ScrollState>,
    viewport: (f32, f32),
) {
    if scrolls.is_empty() { return; }
    let synced = tree.topo_is_synced();
    let mut check = |i: usize| {
        if !tree.is_present(i) || tree.node(i).scroll.is_none() { return; }
        let Some(st) = scrolls.get_mut(&tree.node(i).id) else { return; };
        let child_moved = if synced {
            tree.children(i).any(|j| tree.is_present(j) && geom.local_tree(tree, j) != prev[j].0)
        } else {
            tree.iter_present_slot_nodes().any(|(j, n)| n.parent() == Some(i) && geom.local_tree(tree, j) != prev[j].0)
        };
        if geom.local_tree(tree, i) != prev[i].0 || child_moved {
            st.slack = scroll_bottom::Slack::landed(viewport);
        }
    };
    if let Some(indices) = scroll_nodes {
        for &i in indices { check(i); }
    } else {
        for (i, _) in tree.walk_present_nodes() { check(i); }
    }
}

/// Resets `aspect_fit` nodes and marks text nodes dirty for a font-epoch retry pass, running
/// `aspect_fit` before `text` so any node carrying both matches the full-tree retry state.
#[doc(hidden)] pub fn reset_aspect_fit_and_mark_text_dirty(
    taffy: &mut LayoutEngine,
    tree: &types::TreeState,
    indices: Option<(&[usize], &[usize])>,
) {
    let nodes = tree.slots_slice();
    if let Some((aspect_fit_nodes, text_nodes)) = indices {
        for &i in aspect_fit_nodes { reset_aspect_fit_node(taffy, nodes, i); }
        for &i in text_nodes {
            if nodes[i].has_text() { mark_dirty_with_ancestors(taffy, nodes, &nodes[i]); }
        }
    } else {
        for (i, n) in tree.walk_present_nodes() {
            reset_aspect_fit_node(taffy, nodes, i);
            if n.has_text() { mark_dirty_with_ancestors(taffy, nodes, n); }
        }
    }
}
