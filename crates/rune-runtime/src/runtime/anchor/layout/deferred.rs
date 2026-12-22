//! Deferred anchored-overlay placement and `DEFERRED_OFFSCREEN` reused-span fast placement.

use super::{
    LayoutEngine, MRect, Measurement, Node, NodeId, anchor_bounds, anchor_bounds_zoomed,
    anchor_index, anchor_position, anchor_position_finite, boundary_index, clean_viewport_bounds,
    clear_resolved_anchor, inherited_zoom, propagate_placed_subtree_with, rect_all_finite,
    sanitize_zoom, sticky, store_resolved_anchor, types, zoomed_gap, zoomed_rect,
};
use crate::el::Flow;
use crate::runtime::HashSet;
use crate::runtime::anchor::in_subtree;
use crate::runtime::memo_reuse::ReusedSpan;

pub(super) type DeferredEntry = (usize, Option<usize>, Option<usize>);

/// Reusable scratch buffers for [`Measurement::place_in_place`].
#[derive(Default)]
#[doc(hidden)] pub struct PlaceScratch {
    #[doc(hidden)] pub clean_text_spans: Vec<(usize, usize)>,
    #[doc(hidden)] pub deferred: Vec<(usize, Option<usize>, Option<usize>)>,
    #[doc(hidden)] pub span_y: Vec<usize>,
    #[doc(hidden)] pub moved_roots: Vec<usize>,
}

impl PlaceScratch {
    /// Clears entries while retaining allocated capacity across consecutive in-place passes.
    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.clean_text_spans.clear();
        self.deferred.clear();
        self.span_y.clear();
        self.moved_roots.clear();
    }

    /// Clears and shrinks pooled buffers to bounded floors during rest and periodic trim.
    #[doc(hidden)] pub fn rest(&mut self) {
        crate::runtime::rest::shrink_clear(&mut self.clean_text_spans, 16);
        crate::runtime::rest::shrink_clear(&mut self.deferred, 8);
        crate::runtime::rest::shrink_clear(&mut self.span_y, 8);
        crate::runtime::rest::shrink_clear(&mut self.moved_roots, 8);
    }

    /// Heap capacity (bytes) currently retained across pooled placement buffers.
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.clean_text_spans
            .capacity()
            .saturating_mul(size_of::<(usize, usize)>())
            .saturating_add(
                self.deferred
                    .capacity()
                    .saturating_mul(size_of::<(usize, Option<usize>, Option<usize>)>()),
            )
            .saturating_add(self.span_y.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.moved_roots.capacity().saturating_mul(size_of::<usize>()))
    }
}

/// Whether `cur` or any of its `parent()` ancestors lies in `roots`, ignoring `skip` when `Some`.
///
/// Caps the walk at `nodes.len()` so post-apply `TreeState::nodes` walks stay cycle-safe.
#[inline]
pub(crate) fn has_ancestor_in(
    nodes: &[Node],
    roots: &HashSet<usize>,
    mut cur: usize,
    skip: Option<usize>,
) -> bool {
    if roots.is_empty() || cur >= nodes.len() {
        return false;
    }
    for _ in 0..nodes.len() {
        if skip != Some(cur) && roots.contains(&cur) {
            return true;
        }
        let Some(p) = nodes[cur].parent().filter(|&p| p < nodes.len() && p != cur) else {
            return false;
        };
        cur = p;
    }
    false
}

/// Whether `j` or `b` lies inside any deferred overlay subtree in `roots` other than `i`.
#[inline]
pub(crate) fn has_deferred_dep(
    nodes: &[Node],
    roots: &HashSet<usize>,
    i: usize,
    j: Option<usize>,
    b: Option<usize>,
) -> bool {
    if roots.is_empty() {
        return false;
    }
    j.is_some_and(|j| has_ancestor_in(nodes, roots, j, Some(i)))
        || b.is_some_and(|b| has_ancestor_in(nodes, roots, b, Some(i)))
}

/// `TreeState` counterpart of [`has_ancestor_in`].
#[cfg_attr(not(debug_assertions), allow(dead_code))]
#[inline]
pub(crate) fn has_ancestor_in_tree(
    tree: &types::TreeState,
    roots: &HashSet<usize>,
    mut cur: usize,
    skip: Option<usize>,
) -> bool {
    let len = tree.live_len();
    if roots.is_empty() || !tree.is_alive(cur) {
        return false;
    }
    for _ in 0..len {
        if skip != Some(cur) && roots.contains(&cur) {
            return true;
        }
        let Some(p) = tree.parent_of(cur).filter(|&p| tree.is_alive(p) && p != cur) else {
            return false;
        };
        cur = p;
    }
    false
}

/// `TreeState` counterpart of [`has_deferred_dep`].
#[cfg_attr(not(debug_assertions), allow(dead_code))]
#[inline]
pub(crate) fn has_deferred_dep_tree(
    tree: &types::TreeState,
    roots: &HashSet<usize>,
    i: usize,
    j: Option<usize>,
    b: Option<usize>,
) -> bool {
    if roots.is_empty() {
        return false;
    }
    j.is_some_and(|j| has_ancestor_in_tree(tree, roots, j, Some(i)))
        || b.is_some_and(|b| has_ancestor_in_tree(tree, roots, b, Some(i)))
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static DEFERRED_SPAN_FAST_COPIES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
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
#[doc(hidden)] pub fn push_clean_text_span(
    clean_text_spans: &mut Vec<(usize, usize)>,
    start: usize,
    end: usize,
) {
    if let Some(last) = clean_text_spans.last_mut()
        && last.1 == start
    {
        last.1 = end;
    } else {
        clean_text_spans.push((start, end));
    }
}

impl Measurement<'_> {
    /// Places `nodes` in place using caller-pooled `scratch` buffers. When `preserve_index` is
    /// `true`, keeps `self.node_index` intact (skipping `rebuild` and per-node inserts, and
    /// preserving any trailing exiting entries past `nodes.len()`) while still clearing per-solve
    /// metadata. Returns whether any node in `nodes` carries an `above.fit` overlay.
    #[doc(hidden)] pub fn place_in_place(
        &mut self,
        taffy: &LayoutEngine,
        nodes: &mut [Node],
        preserve_index: bool,
        scratch: &mut PlaceScratch,
    ) -> bool {
        let summary = self.place_with_reused_inner(taffy, nodes, &[], None, preserve_index, scratch);
        scratch.clean_text_spans = summary.clean_text_spans;
        scratch.clear();
        summary.has_above_fit
    }

    pub(super) fn resolve_reuse_index(
        &mut self,
        nodes: &mut [Node],
        reused: &[ReusedSpan],
        preserve_index: bool,
    ) -> bool {
        if preserve_index {
            debug_assert!(self.node_index.len() >= nodes.len());
            #[cfg(debug_assertions)]
            for (j, n) in nodes.iter().enumerate() {
                debug_assert!(
                    n.id != NodeId(0) && self.node_index.get(&n.id).copied() == Some(j),
                    "place_in_place node_index mismatch at node {j}"
                );
            }
            return true;
        }
        let (node_index, old_nodes, path_ids, next_id) =
            (&*self.node_index, &*self.nodes, &mut *self.path_ids, &mut *self.next_id);
        node_index.reuse_if_same_ids(old_nodes, nodes, reused, |path| {
            if let Some(&id) = path_ids.get(path) {
                return id;
            }
            let id = NodeId(*next_id);
            *next_id += 1;
            path_ids.insert(types::NodePath::from(path), id);
            id
        })
    }

    /// Fast-copies contiguous `DEFERRED_OFFSCREEN` descendants under `root_i` inside a
    /// `same_path` `moved` [`ReusedSpan`] when `root_i` kept its origin (`target[0..2]`) while
    /// changing `(w, h)` (e.g. a width resize over culled eager scroll rows). Returns the number
    /// of nodes covered (including `root_i`) and records clean deferred tails in
    /// `clean_text_spans`.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn copy_deferred_span_children(
        &mut self,
        taffy: &LayoutEngine,
        nodes: &mut [Node],
        span: ReusedSpan,
        root_i: usize,
        reuse_index: bool,
        track_text: bool,
        clean_text_spans: &mut Vec<(usize, usize)>,
    ) -> usize {
        let span_end = span.new_start + span.len;
        debug_assert_eq!(self.next_origins.len(), root_i + 1);
        let old_root = span.old_start + (root_i - span.new_start);
        let identity_reused =
            reuse_index && span.same_path && span.moved && span.new_start == span.old_start;
        let no_overlay_or_span = self.no_above_or_span_y;
        let root_origin = self.next_origins[root_i];
        let root_origin_bits = root_origin.map(f32::to_bits);
        let coalesce_parent = if identity_reused
            && no_overlay_or_span
            && self.prev_overrides.is_empty()
            && span_end <= self.prev_origins.len()
            && let Some(rp) = nodes[root_i].parent()
            && rp < span.new_start
            && nodes[rp].flow() != Flow::Rtl
            && self.prev_origins[rp].map(f32::to_bits) == self.next_origins[rp].map(f32::to_bits)
        {
            Some((rp, self.next_origins[rp]))
        } else {
            None
        };
        let mut row0_prev_ok = coalesce_parent.is_some();
        let mut k = 1usize;
        while root_i + k < span_end {
            let ni = root_i + k;
            let n = &nodes[ni];
            if !n.deferred_offscreen() || !n.parent().is_some_and(|p| p >= root_i && p < ni) {
                break;
            }
            if identity_reused {
                debug_assert!(n.id != NodeId(0) && n.id == self.nodes[ni].id);
            } else {
                let old = &self.nodes[old_root + k];
                if n.id == NodeId(0) || n.id != old.id || n.taffy != old.taffy {
                    break;
                }
            }
            if no_overlay_or_span {
                debug_assert!(
                    n.cold
                        .get()
                        .and_then(|c| c.rare.get())
                        .is_none_or(|r| r.above.is_none() && r.span_y_of.is_none())
                );
            } else if n
                .cold
                .get()
                .and_then(|c| c.rare.get())
                .is_some_and(|r| r.above.is_some() || r.span_y_of.is_some())
            {
                break;
            }
            let id = n.id;
            debug_assert_eq!(self.path_ids.get(n.path.as_str()).copied(), Some(id));
            if row0_prev_ok && self.prev_origins[ni].map(f32::to_bits) != root_origin_bits {
                row0_prev_ok = false;
            }
            if nodes[ni].geom_flags != types::NodeGeomFlags::ZERO {
                types::set_zero_geom(&mut self.next_overrides, &mut nodes[ni]);
            }
            if !reuse_index {
                self.node_index.insert(id, ni);
            }
            k += 1;
        }
        if k == 1 {
            return 1;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        let mut fast_copies = (k - 1) as u64;
        if let Some((row_parent, [px, py])) = coalesce_parent
            && row0_prev_ok
        {
            while root_i + k < span_end {
                let nr = root_i + k;
                let nr_node = &nodes[nr];
                if nr_node.parent() != Some(row_parent)
                    || nr_node.deferred_offscreen()
                    || nr_node.flow() == Flow::Rtl
                    || nr_node.cold.text_ref().is_some()
                {
                    break;
                }
                let l = taffy.box_layout(nr_node.taffy);
                if !(l.w > 0.0 && l.h > 0.0) {
                    break;
                }
                let row_origin_bits = [px + l.x, py + l.y].map(f32::to_bits);
                if self.prev_origins[nr].map(f32::to_bits) != row_origin_bits {
                    break;
                }
                debug_assert!(nr_node.id != NodeId(0) && nr_node.id == self.nodes[nr].id);
                debug_assert_eq!(self.path_ids.get(nr_node.path.as_str()).copied(), Some(nr_node.id));
                debug_assert!(
                    nr_node
                        .cold
                        .get()
                        .and_then(|c| c.rare.get())
                        .is_none_or(|r| r.above.is_none() && r.span_y_of.is_none())
                );
                if nodes[nr].geom_flags != types::NodeGeomFlags::EMPTY {
                    types::set_placed_geom(&mut self.next_overrides, &mut nodes[nr], false);
                }
                let mut ck = 1usize;
                while nr + ck < span_end {
                    let ni = nr + ck;
                    let n = &nodes[ni];
                    if !n.deferred_offscreen()
                        || !n.parent().is_some_and(|p| p >= nr && p < ni)
                        || self.prev_origins[ni].map(f32::to_bits) != row_origin_bits
                    {
                        break;
                    }
                    debug_assert!(n.id != NodeId(0) && n.id == self.nodes[ni].id);
                    debug_assert_eq!(self.path_ids.get(n.path.as_str()).copied(), Some(n.id));
                    debug_assert!(
                        n.cold
                            .get()
                            .and_then(|c| c.rare.get())
                            .is_none_or(|r| r.above.is_none() && r.span_y_of.is_none())
                    );
                    if nodes[ni].geom_flags != types::NodeGeomFlags::ZERO {
                        types::set_zero_geom(&mut self.next_overrides, &mut nodes[ni]);
                    }
                    ck += 1;
                }
                #[cfg(any(test, feature = "test-helpers"))]
                {
                    fast_copies = fast_copies.wrapping_add((ck - 1) as u64);
                }
                k += ck;
            }
            self.next_origins.extend_from_slice(&self.prev_origins[root_i + 1..root_i + k]);
        } else {
            self.next_origins.resize(root_i + k, root_origin);
        }
        #[cfg(any(test, feature = "test-helpers"))]
        DEFERRED_SPAN_FAST_COPIES.with(|c| c.set(c.get().wrapping_add(fast_copies)));
        if track_text {
            // Only skip `root_i` in the text pass when it carries no text of its own (its width
            // or height changed on this commit). Every coalesced sibling row above already verified
            // `cold.text_ref().is_none()`, and every coalesced child is `deferred_offscreen()`.
            let start = if nodes[root_i].cold.text_ref().is_none() {
                root_i
            } else {
                root_i + 1
            };
            push_clean_text_span(clean_text_spans, start, root_i + k);
        }
        k
    }

    /// Resolves and stores a single ready anchored overlay `(i, j, b)` without cloning `Anchor`,
    /// returning its new window origin (or `[0.0, 0.0]` after clearing when non-finite).
    pub(super) fn place_ready_anchor(
        &mut self,
        taffy: &LayoutEngine,
        nodes: &mut [Node],
        entry: DeferredEntry,
        parent_origin: [f32; 2],
        size: (f32, f32),
    ) -> [f32; 2] {
        let (i, j, b) = entry;
        let resolved = {
            let this: &Self = self;
            let nodes_ref: &[Node] = nodes;
            nodes_ref[i].above.as_ref().and_then(|a| {
                let inset_win = this.anchor_window_bounds(false);
                let win = if a.backdrop { clean_viewport_bounds(this.viewport) } else { inset_win };
                let target = match j {
                    // Anchors inside scroll viewports sit where they are scrolled (and stuck) to.
                    Some(j) => sticky::anchored_target(
                        nodes_ref, this.curr_geom(taffy), this.scrolls, this.virtuals, j, this.viewport, inset_win,
                    ),
                    None => a.explicit_target()?,
                };
                let bounds = if j.is_none() {
                    anchor_bounds_zoomed(
                        nodes_ref, this.curr_geom(taffy), this.scrolls, this.virtuals, b, this.viewport, win,
                    )
                } else {
                    anchor_bounds(
                        nodes_ref, this.curr_geom(taffy), this.scrolls, this.virtuals, b, this.viewport, win,
                    )
                };
                let (w, h) = size;
                if !rect_all_finite(target) || !rect_all_finite(bounds) || !w.is_finite() || !h.is_finite() {
                    return None;
                }
                let clean_a;
                let a_base = if a.gap.is_finite() { a } else { clean_a = zoomed_gap(a, 1.0); &clean_a };
                let (x, y, mut side, mut align) = anchor_position_finite(a_base, target, (w, h), bounds)?;
                if let Some(j) = j {
                    let k = sanitize_zoom(inherited_zoom(nodes_ref, i, &|m: &Node| m.static_scale));
                    if (k - 1.0).abs() > 1e-5 {
                        let zt = zoomed_rect(
                            nodes_ref, this.curr_geom(taffy), this.scrolls, this.virtuals, j, target, this.viewport, inset_win,
                        );
                        let zb = anchor_bounds_zoomed(
                            nodes_ref, this.curr_geom(taffy), this.scrolls, this.virtuals, b, this.viewport, win,
                        );
                        if rect_all_finite(zt) && rect_all_finite(zb) {
                            let za = zoomed_gap(a, k);
                            let (zw, zh) = (w * k, h * k);
                            let scaled = (
                                if zw.is_finite() { zw.max(0.0) } else { 0.0 },
                                if zh.is_finite() { zh.max(0.0) } else { 0.0 },
                            );
                            (_, _, side, align) = anchor_position(&za, zt, scaled, zb);
                        }
                    }
                }
                Some((x, y, side, align))
            })
        };
        let mut origin = [0.0; 2];
        if let Some((x, y, side, align)) = resolved {
            store_resolved_anchor(
                &mut nodes[i],
                taffy,
                &mut self.next_overrides,
                &mut origin,
                (x, y),
                (parent_origin[0], parent_origin[1]),
                size,
                (side, align),
            );
        } else {
            clear_resolved_anchor(&mut nodes[i], taffy, &mut self.next_overrides, &mut origin);
        }
        origin
    }

    /// Places anchored overlays whose anchor or boundary appeared later in `nodes` (or inside
    /// another deferred overlay), then updates their descendants' target rects to match. Cyclic
    /// overlays that never resolve are suppressed at `[0.0; 4]`.
    #[doc(hidden)] pub fn place_deferred(
        &mut self,
        taffy: &LayoutEngine,
        nodes: &mut [Node],
        deferred: &mut Vec<(usize, Option<usize>, Option<usize>)>,
    ) {
        let mut next = Vec::new();
        let mut roots = HashSet::default();
        self.place_deferred_with(taffy, nodes, deferred, &mut next, &mut roots, &mut |_| {});
    }

    pub(super) fn place_deferred_with(
        &mut self,
        taffy: &LayoutEngine,
        nodes: &mut [Node],
        deferred: &mut Vec<DeferredEntry>,
        next: &mut Vec<DeferredEntry>,
        roots: &mut HashSet<usize>,
        on_cleared: &mut impl FnMut(usize),
    ) {
        next.clear();
        roots.clear();
        if deferred.is_empty() {
            return;
        }
        roots.extend(deferred.iter().map(|&(k, _, _)| k));
        let mut remaining = std::mem::take(deferred);
        while !remaining.is_empty() {
            next.clear();
            let mut progressed = false;
            for &(i, j, b) in &remaining {
                if has_deferred_dep(nodes, roots, i, j, b) {
                    next.push((i, j, b));
                    continue;
                }
                let parent_origin = nodes[i].parent().map_or([0.0, 0.0], |p| self.next_origins[p]);
                let size = self.curr_geom(taffy).size(&nodes[i]);
                self.next_origins[i] = self.place_ready_anchor(taffy, nodes, (i, j, b), parent_origin, size);
                propagate_placed_subtree_with(
                    nodes, taffy, &mut self.next_overrides, &mut self.next_origins, i, on_cleared,
                );
                progressed = true;
            }
            if !progressed {
                for &(i, _, _) in next.iter() {
                    clear_resolved_anchor(&mut nodes[i], taffy, &mut self.next_overrides, &mut self.next_origins[i]);
                    propagate_placed_subtree_with(
                        nodes, taffy, &mut self.next_overrides, &mut self.next_origins, i, on_cleared,
                    );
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
    #[doc(hidden)] pub fn re_resolve_moved_overlays(&mut self, taffy: &LayoutEngine, nodes: &mut [Node], moved_roots: &[usize]) {
        let mut candidates = Vec::new();
        for i in 0..nodes.len() {
            if nodes[i].deferred_offscreen() {
                continue;
            }
            let Some(a) = nodes[i].above.as_ref() else { continue };
            let j = if a.rect.is_some() {
                if a.explicit_target().is_none() {
                    continue;
                }
                None
            } else {
                let Some(j) = anchor_index(nodes, i, a) else {
                    continue;
                };
                Some(j)
            };
            candidates.push((i, j, boundary_index(nodes, i)));
        }
        if candidates.is_empty() {
            return;
        }
        let mut moved = vec![false; nodes.len()];
        let mut has_new_roots = false;
        for &r in moved_roots {
            if !moved[r] {
                moved[r] = true;
                has_new_roots = true;
            }
        }
        let mut queued = vec![false; candidates.len()];
        let mut batch = Vec::new();
        let mut next = Vec::new();
        let mut roots = HashSet::default();
        while has_new_roots {
            has_new_roots = false;
            loop {
                let mut added = false;
                for (ci, &(i, j, b)) in candidates.iter().enumerate() {
                    if queued[ci] {
                        continue;
                    }
                    if j.is_some_and(|j| in_moved_subtree(nodes, &moved, j))
                        || b.is_some_and(|b| in_moved_subtree(nodes, &moved, b))
                    {
                        queued[ci] = true;
                        moved[i] = true;
                        batch.push((i, j, b));
                        added = true;
                    }
                }
                if !added {
                    break;
                }
            }
            if batch.is_empty() {
                break;
            }
            self.place_deferred_with(taffy, nodes, &mut batch, &mut next, &mut roots, &mut |cleared| {
                if !moved[cleared] {
                    moved[cleared] = true;
                    has_new_roots = true;
                }
            });
        }
    }

    pub(super) fn apply_span_y(
        &mut self,
        taffy: &LayoutEngine,
        nodes: &mut [Node],
        i: usize,
        moved_roots: &mut Vec<usize>,
    ) {
        let Some(parent) = nodes[i].parent() else { return };
        let Some(key) = nodes[i].cold.get().and_then(|c| c.span_y_of.as_deref()) else { return };
        let mut found = None;
        let mut j = parent + 1;
        while j < nodes.len() && nodes[j].parent().is_some_and(|p| p >= parent) {
            if j != i && !in_subtree(nodes, j, i) && nodes[j].key.as_deref() == Some(key) {
                found = Some(j);
                break;
            }
            j += 1;
        }
        let Some(j) = found else { return };
        let py = self.next_origins[parent][1];
        let [_, y0, _, y1] = self.curr_geom(taffy).target(nodes, j);
        if !py.is_finite() || !y0.is_finite() || !y1.is_finite() {
            return;
        }
        let h = (y1 - y0).max(0.0);
        let ly = y0 - py;
        let ny1 = y0 + h;
        if !h.is_finite() || !ly.is_finite() || !ny1.is_finite() {
            return;
        }
        let [_, prev_y0, _, prev_y1] = self.curr_geom(taffy).target(nodes, i);
        let (prev_y0_bits, prev_y1_bits) = (prev_y0.to_bits(), prev_y1.to_bits());
        let cur = types::NodeGeom::with_overrides(taffy, &self.next_overrides).local(nodes, i);
        types::set_local_override(&mut self.next_overrides, &mut nodes[i], MRect::new(cur.x, ly, cur.w, h));
        self.next_origins[i][1] = y0;
        let y0_changed = y0.to_bits() != prev_y0_bits;
        let y1_changed = ny1.to_bits() != prev_y1_bits;
        if y0_changed {
            propagate_placed_subtree_with(
                nodes, taffy, &mut self.next_overrides, &mut self.next_origins, i, &mut |cleared| moved_roots.push(cleared),
            );
        }
        if y0_changed || y1_changed {
            moved_roots.push(i);
        }
    }
}

/// Whether `cur` is in `moved` or descends from a node in `moved` without crossing an unmoved
/// `above` overlay (whose subtree is skipped by propagation).
fn in_moved_subtree(nodes: &[Node], moved: &[bool], mut cur: usize) -> bool {
    loop {
        if moved[cur] {
            return true;
        }
        if nodes[cur].above.is_some() {
            return false;
        }
        let Some(p) = nodes[cur].parent() else {
            return false;
        };
        cur = p;
    }
}
