//! Deferred anchored-overlay placement and `DEFERRED_OFFSCREEN` reused-span fast placement.

use super::{
    LayoutEngine, MRect, Measurement, Node, NodeId, anchor_bounds, anchor_bounds_zoomed, anchor_index,
    anchor_position, anchor_position_finite, boundary_index, clean_viewport_bounds,
    clear_resolved_anchor, in_subtree, inherited_zoom, propagate_placed_subtree_with,
    rect_all_finite, sanitize_zoom, sticky, store_resolved_anchor, zoomed_gap, zoomed_rect,
};
use crate::runtime::memo_reuse::ReusedSpan;

#[cfg(any(test, feature = "test-helpers"))]
thread_local! {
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
    /// Fast-copies contiguous `DEFERRED_OFFSCREEN` descendants under `root_i` inside a
    /// `same_path` `moved` [`ReusedSpan`] when `root_i` kept its origin (`target[0..2]`) while
    /// changing `(w, h)` (e.g. a width resize over culled eager scroll rows). Returns the number
    /// of nodes covered (including `root_i`) and records clean deferred tails in
    /// `clean_text_spans`.
    #[inline]
    #[doc(hidden)] pub fn copy_deferred_span_children(
        &mut self,
        nodes: &mut [Node],
        span: ReusedSpan,
        root_i: usize,
        reuse_index: bool,
        track_text: bool,
        clean_text_spans: &mut Vec<(usize, usize)>,
    ) -> usize {
        let span_end = span.new_start + span.len;
        let old_root = span.old_start + (root_i - span.new_start);
        let mut k = 1usize;
        while root_i + k < span_end {
            let (ni, oi) = (root_i + k, old_root + k);
            let (old, n) = (&self.nodes[oi], &nodes[ni]);
            let can_copy = n.deferred_offscreen()
                && n.id != NodeId(0)
                && n.id == old.id
                && n.taffy == old.taffy
                && n.parent().is_some_and(|p| p >= root_i && p < ni)
                && n.cold
                    .get()
                    .and_then(|c| c.rare.get())
                    .is_none_or(|r| r.above.is_none() && r.span_y_of.is_none());
            if !can_copy {
                break;
            }
            let id = n.id;
            debug_assert_eq!(self.path_ids.get(n.path.as_str()).copied(), Some(id));
            let p = nodes[ni].parent().expect("can_copy requires Some(parent)");
            let (px, py) = (nodes[p].target[0], nodes[p].target[1]);
            let target = [px, py, px, py];
            crate::runtime::types::set_zero_geom(&mut self.next_overrides, &mut nodes[ni]);
            if nodes[ni].target.map(f32::to_bits) != target.map(f32::to_bits) {
                nodes[ni].target = target;
            }
            if !reuse_index {
                self.node_index.insert(id, ni);
            }
            #[cfg(any(test, feature = "test-helpers"))]
            DEFERRED_SPAN_FAST_COPIES.with(|c| c.set(c.get().wrapping_add(1)));
            k += 1;
        }
        if track_text && k > 1 {
            // Only skip `root_i` in the text pass when it carries no text of its own (its width
            // or height changed on this commit).
            let start = if nodes[root_i].cold.text_ref().is_none() {
                root_i
            } else {
                root_i + 1
            };
            push_clean_text_span(clean_text_spans, start, root_i + k);
        }
        k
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
        self.place_deferred_with(taffy, nodes, deferred, &mut |_| {});
    }

    fn place_deferred_with(
        &mut self,
        taffy: &LayoutEngine,
        nodes: &mut [Node],
        deferred: &mut Vec<(usize, Option<usize>, Option<usize>)>,
        on_cleared: &mut impl FnMut(usize),
    ) {
        let mut remaining = std::mem::take(deferred);
        while !remaining.is_empty() {
            let mut next = Vec::new();
            let mut progressed = false;
            for &(i, j, b) in &remaining {
                if remaining.iter().any(|&(k, _, _)| {
                    k != i
                        && (j.is_some_and(|j| in_subtree(nodes, j, k))
                            || b.is_some_and(|b| in_subtree(nodes, b, k)))
                }) {
                    next.push((i, j, b));
                    continue;
                }
                let a = nodes[i].above.as_ref().unwrap().clone();
                let inset_win = self.anchor_window_bounds(false);
                let win = if a.backdrop {
                    clean_viewport_bounds(self.viewport)
                } else {
                    inset_win
                };
                let Some(target) = (match j {
                    Some(j) => Some(sticky::anchored_target(
                        nodes,
                        self.curr_geom(taffy),
                        self.scrolls,
                        self.virtuals,
                        j,
                        self.viewport,
                        inset_win,
                    )),
                    None => a.explicit_target(),
                }) else {
                    clear_resolved_anchor(&mut nodes[i], taffy, &mut self.next_overrides);
                    propagate_placed_subtree_with(nodes, taffy, &mut self.next_overrides, i, on_cleared);
                    progressed = true;
                    continue;
                };
                let bounds = if j.is_none() {
                    anchor_bounds_zoomed(
                        nodes,
                        self.curr_geom(taffy),
                        self.scrolls,
                        self.virtuals,
                        b,
                        self.viewport,
                        win,
                    )
                } else {
                    anchor_bounds(
                        nodes,
                        self.curr_geom(taffy),
                        self.scrolls,
                        self.virtuals,
                        b,
                        self.viewport,
                        win,
                    )
                };
                let (w, h) = self.curr_geom(taffy).size(&nodes[i]);
                if !rect_all_finite(target) || !rect_all_finite(bounds) || !w.is_finite() || !h.is_finite() {
                    clear_resolved_anchor(&mut nodes[i], taffy, &mut self.next_overrides);
                    propagate_placed_subtree_with(nodes, taffy, &mut self.next_overrides, i, on_cleared);
                    progressed = true;
                    continue;
                }
                let clean_a;
                let a_base = if a.gap.is_finite() {
                    &a
                } else {
                    clean_a = zoomed_gap(&a, 1.0);
                    &clean_a
                };
                let Some((x, y, mut side, mut align)) =
                    anchor_position_finite(a_base, target, (w, h), bounds)
                else {
                    clear_resolved_anchor(&mut nodes[i], taffy, &mut self.next_overrides);
                    propagate_placed_subtree_with(nodes, taffy, &mut self.next_overrides, i, on_cleared);
                    progressed = true;
                    continue;
                };
                if let Some(j) = j {
                    let k = sanitize_zoom(inherited_zoom(nodes, i, &|m: &Node| m.static_scale));
                    if (k - 1.0).abs() > 1e-5 {
                        let zt = zoomed_rect(
                            nodes,
                            self.curr_geom(taffy),
                            self.scrolls,
                            self.virtuals,
                            j,
                            target,
                            self.viewport,
                            inset_win,
                        );
                        let zb = anchor_bounds_zoomed(
                            nodes,
                            self.curr_geom(taffy),
                            self.scrolls,
                            self.virtuals,
                            b,
                            self.viewport,
                            win,
                        );
                        if rect_all_finite(zt) && rect_all_finite(zb) {
                            let za = zoomed_gap(&a, k);
                            let (zw, zh) = (w * k, h * k);
                            let scaled = (
                                if zw.is_finite() { zw.max(0.0) } else { 0.0 },
                                if zh.is_finite() { zh.max(0.0) } else { 0.0 },
                            );
                            (_, _, side, align) = anchor_position(&za, zt, scaled, zb);
                        }
                    }
                }
                let (px, py) = nodes[i]
                    .parent()
                    .map_or((0.0, 0.0), |p| (nodes[p].target[0], nodes[p].target[1]));
                let _ = store_resolved_anchor(&mut nodes[i], taffy, &mut self.next_overrides, (x, y), (px, py), (w, h), (side, align));
                propagate_placed_subtree_with(nodes, taffy, &mut self.next_overrides, i, on_cleared);
                progressed = true;
            }
            if !progressed {
                for (i, _, _) in next {
                    clear_resolved_anchor(&mut nodes[i], taffy, &mut self.next_overrides);
                    propagate_placed_subtree_with(nodes, taffy, &mut self.next_overrides, i, on_cleared);
                }
                break;
            }
            remaining = next;
        }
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
            self.place_deferred_with(taffy, nodes, &mut batch, &mut |cleared| {
                if !moved[cleared] {
                    moved[cleared] = true;
                    has_new_roots = true;
                }
            });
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
