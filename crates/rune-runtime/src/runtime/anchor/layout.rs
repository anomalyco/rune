//! Places anchored overlays during layout and constrains them to their boundary.

mod contents;
#[doc(hidden)] pub mod deferred;
#[doc(hidden)] pub mod incremental;
#[doc(hidden)] pub use deferred::PlaceScratch;

use super::{
    Align, Anchor, AnchorGeo, AnchorNodes, CompactStyle, HashMap, HashSet, LayoutEngine, MRect,
    Measurement, Node, NodeId, ScrollState, Side, Virtuals, anchor_bounds_tree,
    anchor_bounds_zoomed_tree, anchor_index_live_tree, boundary_index_live_tree,
    clean_viewport_bounds, inherited_zoom_tree, rect_all_finite, sanitize_zoom, sticky, types,
    zoomed_gap, zoomed_rect_tree,
};
use crate::el::{Flow, Pin};
use crate::runtime::commit::text_layout::needs_inline_placement;
use deferred::{UndoRecorder, ensure_node_index_for_solve};
use types::NodeGeomFlags as GF;

#[inline(always)] fn boxes_clean_since_apply(taffy: &LayoutEngine) -> bool { taffy.boxes_clean_since_apply() }
#[inline(always)] fn is_box_written(taffy: &LayoutEngine, slot: rune_layout::SlotId) -> bool { taffy.is_box_written(slot) }

#[inline(always)]
pub(super) fn origin_bits_eq(a: [f32; 2], b: [f32; 2]) -> bool {
    a[0].to_bits() == b[0].to_bits() && a[1].to_bits() == b[1].to_bits()
}

#[inline(always)]
pub(super) fn bit_get(bits: &[u64], slot: usize) -> bool {
    bits.get(slot >> 6).is_some_and(|&w| (w & (1u64 << (slot & 63))) != 0)
}

#[inline(always)]
pub(super) fn bit_set(bits: &mut [u64], slot: usize) {
    if let Some(w) = bits.get_mut(slot >> 6) {
        *w |= 1u64 << (slot & 63);
    }
}

/// First present (non-exiting) anchor target for `overlay`, matching pre-flip present-only scans.
#[inline]
pub(super) fn present_anchor_index(tree: &types::TreeState, overlay: usize, a: &Anchor) -> Option<usize> {
    anchor_index_live_tree(tree, overlay, a, |idx| !tree.is_present(idx))
        .filter(|&j| tree.is_present(j))
}

/// First present (non-exiting) `El::anchored_in` boundary target for `overlay`.
#[inline]
pub(super) fn present_boundary_index(tree: &types::TreeState, overlay: usize) -> Option<usize> {
    boundary_index_live_tree(tree, None, overlay, |idx| !tree.is_present(idx))
        .filter(|&b| tree.is_present(b))
}

#[inline(always)]
pub(super) fn first_visible_child(nodes: &[Node], topo: &[types::SlotTopo], cur: usize, present_only: bool) -> Option<usize> {
    let mut c = topo[cur].first_child;
    while c != types::TOPO_NONE {
        let s = c as usize;
        if !present_only || !nodes[s].geom_flags.is_exiting() { return Some(s); }
        c = topo[s].next_sibling;
    }
    None
}

#[inline(always)]
pub(super) fn next_skip_within(nodes: &[Node], topo: &[types::SlotTopo], root: usize, mut cur: usize, present_only: bool) -> Option<usize> {
    while cur != root {
        let mut sib = topo[cur].next_sibling;
        while sib != types::TOPO_NONE {
            let s = sib as usize;
            if !present_only || !nodes[s].geom_flags.is_exiting() { return Some(s); }
            sib = topo[s].next_sibling;
        }
        cur = nodes[cur].parent().filter(|&p| p != cur)?;
    }
    None
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub(super) fn next_preorder_within(nodes: &[Node], topo: &[types::SlotTopo], root: usize, cur: usize, present_only: bool) -> Option<usize> {
    let link = topo[cur];
    let mut c = link.first_child;
    while c != types::TOPO_NONE {
        let s = c as usize;
        if !present_only || !nodes[s].geom_flags.is_exiting() { return Some(s); }
        c = topo[s].next_sibling;
    }
    if cur == root { return None; }
    let mut sib = link.next_sibling;
    while sib != types::TOPO_NONE {
        let s = sib as usize;
        if !present_only || !nodes[s].geom_flags.is_exiting() { return Some(s); }
        sib = topo[s].next_sibling;
    }
    match nodes[cur].parent() {
        Some(p) if p != cur => next_skip_within(nodes, topo, root, p, present_only),
        _ => None,
    }
}

/// Summary collected during [`Measurement::place_for_solve`] so `solve_inner` skips empty
/// `fit_anchored` scans and clean text slot ranges in O(1).
#[doc(hidden)] pub struct PlaceSummary {
    #[doc(hidden)] pub has_above_fit: bool,
    #[doc(hidden)] pub has_span_y: bool,
    #[doc(hidden)] pub above_count: usize,
    #[doc(hidden)] pub clean_text_spans: Vec<(usize, usize)>,
}

#[inline(always)]
pub(crate) fn node_text_clean_for_skip(n: &Node, text_epoch: u64, scale_bits: u32) -> bool {
    if n.deferred_offscreen() { return true; }
    let Some(tn) = n.cold.text_ref() else { return true };
    let spec = &tn.spec;
    let layout_ok = tn.layout.as_ref().map_or(n.layout_released(), |l| !matches!(l, crate::text::TextLayout::Paragraphs(p) if p.waiting()));
    layout_ok
        && tn.epoch == text_epoch && !n.is_secure() && !n.in_secure()
        && n.input.is_none() && !spec.redacted
        && spec.cold.get().is_none_or(|c| c.live.is_none() && c.advance_in.is_none())
        && spec.shape().is_some_and(|(sb, _)| sb == scale_bits)
}

#[doc(hidden)] pub use crate::el::anchor::anchor_position;

/// Calls [`anchor_position`] and returns `None` when the unclamped resolved main-axis coordinate
/// exceeds `f32::MAX`, which `rune_el::el::anchor::anchor_position` computes in `f64` and
/// saturates to `f32::MAX`. Non-backdrop placement clamps the cross axis inside `bounds` and only
/// lower-bounds the main axis, so overflow occurs strictly above `f32::MAX` along the resolved
/// side; returning `None` lets layout suppress the overlay instead of storing a degenerate rect at
/// `f32::MAX`.
#[inline]
pub(super) fn anchor_position_finite(a: &Anchor, t: [f32; 4], size: (f32, f32), bounds: [f32; 4]) -> Option<(f32, f32, Side, Align)> {
    let (x, y, side, align) = anchor_position(a, t, size, bounds);
    if !a.backdrop {
        let main = match side { Side::Top | Side::Bottom => y, Side::Left | Side::Right => x };
        if !main.is_finite() || main >= f32::MAX {
            let gap = if a.gap.is_finite() { a.gap } else { 0.0 };
            let w = if size.0.is_finite() { size.0.max(0.0) } else { 0.0 };
            let h = if size.1.is_finite() { size.1.max(0.0) } else { 0.0 };
            let raw = match side {
                Side::Top => f64::from(t[1]) - f64::from(h) - f64::from(gap),
                Side::Bottom => f64::from(t[3]) + f64::from(gap),
                Side::Left => f64::from(t[0]) - f64::from(w) - f64::from(gap),
                Side::Right => f64::from(t[2]) + f64::from(gap),
            };
            if !raw.is_finite() || raw > f64::from(f32::MAX) { return None; }
        }
    }
    (x.is_finite() && y.is_finite()).then_some((x, y, side, align))
}

#[inline(always)]
pub(super) fn write_origin_ref(origin: &mut [f32; 2], slot: usize, next: [f32; 2], undo: Option<&mut UndoRecorder<'_>>) -> bool {
    let prev = *origin;
    if origin_bits_eq(prev, next) { return false; }
    if let Some(u) = undo { u.record_origin(slot, prev); }
    *origin = next;
    true
}

#[inline]
pub(super) fn write_local_override_slot(
    overrides: &mut HashMap<NodeId, MRect>, n: &mut Node, slot: usize,
    rect: MRect, zero_target: bool, mut undo: Option<&mut UndoRecorder<'_>>,
) {
    let set = if zero_target { GF::HAS_LOCAL_OVERRIDE | GF::ZERO_TARGET } else { GF::HAS_LOCAL_OVERRIDE };
    let clear = GF::ZERO_BOX | GF::RTL_MIRRORED_PARENT | GF::HIDDEN_BOX | GF::ZERO_TARGET;
    let target_flags = GF((n.geom_flags.0 & !clear) | set);
    if n.geom_flags != target_flags && let Some(u) = undo.as_deref_mut() { u.record_node(slot, n); }
    let prev = overrides.insert(n.id, rect);
    if let Some(u) = undo && !prev.is_some_and(|p| types::rect_bits_eq(p, rect)) {
        u.record_override(n.id, prev);
    }
    n.geom_flags = target_flags;
}

#[inline]
pub(super) fn write_plain_geom_slot(
    overrides: &mut HashMap<NodeId, MRect>, n: &mut Node, slot: usize,
    target: GF, mut undo: Option<&mut UndoRecorder<'_>>,
) {
    if n.geom_flags != target {
        if let Some(u) = undo.as_deref_mut() { u.record_node(slot, n); }
        if n.geom_flags.has_local_override()
            && let Some(prev) = overrides.remove(&n.id)
            && let Some(u) = undo
        {
            u.record_override(n.id, Some(prev));
        }
        n.geom_flags = target;
    }
}

#[inline]
fn write_placed_geom_slot(overrides: &mut HashMap<NodeId, MRect>, n: &mut Node, slot: usize, rtl_parent: bool, undo: Option<&mut UndoRecorder<'_>>) {
    let target = if rtl_parent { GF(GF::RTL_MIRRORED_PARENT) } else { GF::EMPTY };
    write_plain_geom_slot(overrides, n, slot, target, undo);
}

#[allow(clippy::too_many_arguments)]
fn write_anchor_slot(
    n: &mut Node, slot: usize, overrides: &mut HashMap<NodeId, MRect>, origin: &mut [f32; 2],
    rect: MRect, next_origin: [f32; 2], zero_target: bool,
    next_placement: Option<(Side, Align)>, mut undo: Option<&mut UndoRecorder<'_>>,
) {
    let cur = n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.resolved_anchor);
    let placement_changed = cur != next_placement;
    if placement_changed && let Some(u) = undo.as_deref_mut() { u.record_node(slot, n); }
    write_local_override_slot(overrides, n, slot, rect, zero_target, undo.as_deref_mut());
    write_origin_ref(origin, slot, next_origin, undo);
    if placement_changed {
        match next_placement {
            Some(p) => n.cold_mut().rare_mut().resolved_anchor = Some(p),
            None => if let Some(rare) = n.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()) {
                rare.resolved_anchor = None;
            },
        }
    }
}

/// Clears a node's anchored placement when its target, bounds, or size cannot be resolved finitely.
#[doc(hidden)] pub fn clear_resolved_anchor(n: &mut Node, taffy: &LayoutEngine, overrides: &mut HashMap<NodeId, MRect>, origin: &mut [f32; 2]) {
    clear_resolved_anchor_slot(n, 0, taffy, overrides, origin, None);
}

pub(super) fn clear_resolved_anchor_slot(
    n: &mut Node, slot: usize, taffy: &LayoutEngine, overrides: &mut HashMap<NodeId, MRect>,
    origin: &mut [f32; 2], undo: Option<&mut UndoRecorder<'_>>,
) {
    let (mut w, mut h) = types::NodeGeom::with_overrides(taffy, overrides).size(n);
    if !w.is_finite() { w = 0.0; }
    if !h.is_finite() { h = 0.0; }
    write_anchor_slot(n, slot, overrides, origin, MRect::new(0.0, 0.0, w, h), [0.0, 0.0], true, None, undo);
}

/// Stores a resolved anchored placement when its local offsets and all four target edges are
/// finite; otherwise clears the overlay via [`clear_resolved_anchor`] and returns `false`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn store_resolved_anchor(
    n: &mut Node, taffy: &LayoutEngine, overrides: &mut HashMap<NodeId, MRect>, origin: &mut [f32; 2],
    pos: (f32, f32), parent: (f32, f32), size: (f32, f32), placement: (Side, Align),
) -> bool {
    store_resolved_anchor_slot(n, 0, taffy, overrides, origin, pos, parent, size, placement, None)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn store_resolved_anchor_slot(
    n: &mut Node, slot: usize, taffy: &LayoutEngine, overrides: &mut HashMap<NodeId, MRect>,
    origin: &mut [f32; 2], (x, y): (f32, f32), (px, py): (f32, f32), (w, h): (f32, f32),
    placement: (Side, Align), undo: Option<&mut UndoRecorder<'_>>,
) -> bool {
    let (lx, ly) = (x - px, y - py);
    if !lx.is_finite() || !ly.is_finite() || !rect_all_finite([x, y, x + w, y + h]) {
        clear_resolved_anchor_slot(n, slot, taffy, overrides, origin, undo);
        return false;
    }
    let (cw, ch) = types::NodeGeom::with_overrides(taffy, overrides).size(n);
    write_anchor_slot(n, slot, overrides, origin, MRect::new(lx, ly, cw, ch), [x, y], false, Some(placement), undo);
    true
}

/// Recomputes every non-`above` present descendant's target rect under `root` from its updated
/// parent origin (`target[0..2]`) to 0 ULP via `topo`, skipping nested `above` subtrees.
/// Already-resolved nested `above` overlays keep their target rect while resyncing
/// `local = target - parent.target`; if `lx` or `ly` is non-finite, the overlay is cleared via
/// [`clear_resolved_anchor`], reported to `on_cleared`, and propagation continues into its
/// subtree. Callers moving a subtree after `Measurement::place_deferred` must re-resolve affected
/// overlays via `Measurement::re_resolve_moved_overlays`.
#[doc(hidden)] pub fn propagate_placed_subtree_with(
    nodes: &mut [Node], topo: &[types::SlotTopo], taffy: &LayoutEngine,
    overrides: &mut HashMap<NodeId, MRect>, origins: &mut [[f32; 2]], root: usize,
    on_cleared: &mut impl FnMut(usize),
) {
    propagate_placed_subtree_undo(nodes, topo, taffy, overrides, origins, root, None, on_cleared);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn propagate_placed_subtree_undo(
    nodes: &mut [Node], topo: &[types::SlotTopo], taffy: &LayoutEngine,
    overrides: &mut HashMap<NodeId, MRect>, origins: &mut [[f32; 2]], root: usize,
    mut undo: Option<&mut UndoRecorder<'_>>, on_cleared: &mut impl FnMut(usize),
) {
    if root >= nodes.len() || root >= topo.len() { return; }
    let mut cur = first_visible_child(nodes, topo, root, true);
    while let Some(c) = cur {
        let Some(p) = nodes[c].parent() else { break };
        let [px, py] = origins[p];
        if nodes[c].above.is_some() {
            let resolved = nodes[c].cold.get().and_then(|cold| cold.rare.get()).is_some_and(|r| r.resolved_anchor.is_some());
            if resolved {
                let (lx, ly) = (origins[c][0] - px, origins[c][1] - py);
                if lx.is_finite() && ly.is_finite() {
                    let (cw, ch) = types::NodeGeom::with_overrides(taffy, overrides).size(&nodes[c]);
                    write_local_override_slot(overrides, &mut nodes[c], c, MRect::new(lx, ly, cw, ch), false, undo.as_deref_mut());
                } else {
                    clear_resolved_anchor_slot(&mut nodes[c], c, taffy, overrides, &mut origins[c], undo.as_deref_mut());
                    on_cleared(c);
                    cur = next_preorder_within(nodes, topo, root, c, true);
                    continue;
                }
            }
            cur = next_skip_within(nodes, topo, root, c, true);
            continue;
        }
        let next_origin = if nodes[c].deferred_offscreen() {
            [px, py]
        } else {
            let l = types::NodeGeom::with_overrides(taffy, overrides).local(nodes, c);
            [px + l.x, py + l.y]
        };
        write_origin_ref(&mut origins[c], c, next_origin, undo.as_deref_mut());
        cur = next_preorder_within(nodes, topo, root, c, true);
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn propagate_placed_subtree(
    nodes: &mut [Node], topo: &[types::SlotTopo], taffy: &LayoutEngine,
    overrides: &mut HashMap<NodeId, MRect>, origins: &mut [[f32; 2]], root: usize,
) {
    propagate_placed_subtree_with(nodes, topo, taffy, overrides, origins, root, &mut |_| {});
}

/// Computes the usable window bounds `[x0, y0, x1, y1]` in view points for non-backdrop anchored
/// overlays, inset by `safe_area` (`[top, right, bottom, left]`) and any active `keyboard_inset`
/// or `visible` viewport band (using `safe_area[2].max(keyboard_inset)` so bottom safe-area and
/// keyboard occlusion never double-subtract).
///
/// When `safe_area == [0.0; 4]`, `keyboard_inset == 0.0`, and `visible` matches `window_size`,
/// returns `[0.0, 0.0, vp.0, vp.1]` unchanged.
#[doc(hidden)] pub fn inset_window_bounds(
    vp: (f32, f32), window_size: (f32, f32), visible: [f32; 4],
    safe_area: [f32; 4], keyboard_inset: f32, zoom: f32,
) -> [f32; 4] {
    let clean = |v: f32| if v.is_finite() && v > 0.0 { v } else { 0.0 };
    let (w, h) = (clean(vp.0), clean(vp.1));
    let k = if zoom.is_finite() && zoom > 1e-3 { zoom } else { 1.0 };
    let top = clean(safe_area[0]) / k;
    let right = clean(safe_area[1]) / k;
    let effective_bottom = clean(safe_area[2]).max(clean(keyboard_inset)) / k;
    let left = clean(safe_area[3]) / k;
    let (mut x0, mut y0) = (left.min(w), top.min(h));
    let (mut x1, mut y1) = ((w - right).clamp(x0, w), (h - effective_bottom).clamp(y0, h));
    if visible != [0.0, 0.0, clean(window_size.0), clean(window_size.1)] {
        let (vx0, vy0) = (clean(visible[0]).min(w), clean(visible[1]).min(h));
        let (vx1, vy1) = ((vx0 + clean(visible[2])).clamp(vx0, w), (vy0 + clean(visible[3])).clamp(vy0, h));
        (x0, y0) = (x0.max(vx0), y0.max(vy0));
        (x1, y1) = (x1.min(vx1).max(x0), y1.min(vy1).max(y0));
    }
    [x0, y0, x1, y1]
}

/// Resolved `(Side, Align)` of anchored overlay `i` against optional keyed anchor `j` (or
/// explicit rect on `a`) and optional boundary `b`, accounting for inherited zoom and safe-area /
/// keyboard window bounds `inset_win` when present.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolved_placement(nodes: &[Node], geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &Virtuals, i: usize, j: Option<usize>, b: Option<usize>, a: &Anchor, size: (f32, f32), vp: (f32, f32), inset_win: [f32; 4]) -> Option<(Side, Align)> {
    resolved_placement_with(AnchorNodes::Slice(nodes), geom, scrolls, virtuals, i, j, b, a, size, vp, inset_win)
}

/// `TreeState` counterpart of [`resolved_placement`].
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolved_placement_tree(tree: &types::TreeState, geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &Virtuals, i: usize, j: Option<usize>, b: Option<usize>, a: &Anchor, size: (f32, f32), vp: (f32, f32), inset_win: [f32; 4]) -> Option<(Side, Align)> {
    resolved_placement_with(AnchorNodes::Tree(tree), geom, scrolls, virtuals, i, j, b, a, size, vp, inset_win)
}

#[allow(clippy::too_many_arguments)]
fn resolved_placement_with(nodes: AnchorNodes<'_>, geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &Virtuals, i: usize, j: Option<usize>, b: Option<usize>, a: &Anchor, size: (f32, f32), vp: (f32, f32), inset_win: [f32; 4]) -> Option<(Side, Align)> {
    let win = if a.backdrop { clean_viewport_bounds(vp) } else { inset_win };
    let inset_geo = AnchorGeo { nodes, geom, scrolls, virtuals, vp, win: inset_win };
    let win_geo = AnchorGeo { nodes, geom, scrolls, virtuals, vp, win };
    let target = if a.rect.is_some() { a.explicit_target()? } else { inset_geo.anchored_target(j?, 0) };
    if !rect_all_finite(target) || !size.0.is_finite() || !size.1.is_finite() { return None; }
    let base_bounds = if a.rect.is_some() { win_geo.bounds_zoomed(b, 0) } else { win_geo.bounds(b, 0) };
    if !rect_all_finite(base_bounds) { return None; }
    let clean_a;
    let a_base = if a.gap.is_finite() { a } else { clean_a = zoomed_gap(a, 1.0); &clean_a };
    let (_, _, side, align) = anchor_position_finite(a_base, target, size, base_bounds)?;
    let k = if j.is_some() { sanitize_zoom(nodes.inherited_zoom(i, &|m: &Node| m.static_scale)) } else { 1.0 };
    let Some(j) = j.filter(|_| (k - 1.0).abs() > 1e-5) else { return Some((side, align)); };
    let target = inset_geo.zoomed_rect(j, target, 0);
    let bounds = win_geo.bounds_zoomed(b, 0);
    if !rect_all_finite(target) || !rect_all_finite(bounds) { return None; }
    let zoomed = zoomed_gap(a, k);
    let (zw, zh) = (size.0 * k, size.1 * k);
    let scaled = (if zw.is_finite() { zw.max(0.0) } else { 0.0 }, if zh.is_finite() { zh.max(0.0) } else { 0.0 });
    let (_, _, side, align) = anchor_position(&zoomed, target, scaled, bounds);
    Some((side, align))
}

impl Measurement<'_> {
    #[doc(hidden)] pub fn anchor_window_bounds(&self, backdrop: bool) -> [f32; 4] {
        if backdrop { return clean_viewport_bounds(self.viewport); }
        inset_window_bounds(self.viewport, self.window_size, self.viewport_metrics.visible, self.safe_area, self.keyboard_inset, self.zoom)
    }

    /// Places every present node of `self.tree` from `taffy`'s layout: ids, local and window
    /// rects, insets, and anchored overlays beside their anchors.
    #[doc(hidden)] pub fn place(&mut self, taffy: &LayoutEngine) {
        let mut scratch = deferred::take_place_scratch();
        let summary = self.place_inner(taffy, None, false, &mut scratch);
        scratch.clean_text_spans = summary.clean_text_spans;
        deferred::return_place_scratch(scratch);
    }

    /// Places every present node of `self.tree` from `taffy`'s layout, skipping `taffy.box_layout`
    /// and geometry writes on unchanged slots whose parent origin is bit-identical, and reporting
    /// `above.fit` presence and clean text slot ranges.
    #[doc(hidden)] pub fn place_for_solve(&mut self, taffy: &LayoutEngine, text_epoch: u64, scale_bits: u32) -> PlaceSummary {
        let mut scratch = deferred::take_place_scratch();
        let summary = self.place_inner(taffy, Some((text_epoch, scale_bits)), false, &mut scratch);
        deferred::return_place_scratch(scratch);
        summary
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn try_skip_clean_slot(
        &self, taffy: &LayoutEngine, i: usize, parent: Option<usize>,
        boxes_clean: bool, any_written: bool, text_check: Option<(u64, u32)>,
        no_span_y_yet: bool, clean_text_spans: &mut Vec<(usize, usize)>, clean_sorted: &mut bool,
    ) -> bool {
        let tree: &types::TreeState = &self.tree;
        let n = tree.node(i);
        if n.id == NodeId(0) || n.flow() == Flow::Rtl { return false; }
        if let Some(e) = n.cold.extra()
            && (e.text.as_ref().is_some_and(|tn| needs_inline_placement(&tn.spec))
                || e.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.above.is_some() || r.span_y_of.is_some() || r.contents))
        {
            return false;
        }
        let deferred_now = n.deferred_offscreen();
        if deferred_now {
            let parent_origin = parent.map_or([0.0, 0.0], |p| tree.root_origins[p]);
            if n.geom_flags != GF::ZERO || !origin_bits_eq(tree.root_origins[i], parent_origin) {
                return false;
            }
        } else if !boxes_clean || (any_written && is_box_written(taffy, n.taffy)) || n.geom_flags != GF::EMPTY {
            return false;
        }
        #[cfg(debug_assertions)]
        self.debug_assert_clean_slot(taffy, i, parent, deferred_now);
        if no_span_y_yet && let Some((te, sb)) = text_check && node_text_clean_for_skip(n, te, sb) {
            deferred::push_clean_text_slot(clean_text_spans, clean_sorted, i);
        }
        true
    }

    #[cfg(debug_assertions)]
    fn debug_assert_clean_slot(&self, taffy: &LayoutEngine, i: usize, parent: Option<usize>, deferred_now: bool) {
        let tree: &types::TreeState = &self.tree;
        let n = tree.node(i);
        debug_assert_eq!(tree.path_ids.get(n.path.as_str()).copied(), Some(n.id));
        let [px, py] = parent.map_or([0.0, 0.0], |p| tree.root_origins[p]);
        let cg = self.curr_geom(taffy);
        if deferred_now {
            debug_assert!(types::rect_bits_eq(cg.local_tree(tree, i), MRect::new(0.0, 0.0, 0.0, 0.0)));
            debug_assert_eq!(cg.target_tree(tree, i).map(f32::to_bits), [px, py, px, py].map(f32::to_bits));
            debug_assert_eq!(cg.inset(n).map(f32::to_bits), [0.0f32; 4].map(f32::to_bits));
        } else {
            let expected = taffy.box_layout(n.taffy);
            let [ex, ey] = [px + expected.x, py + expected.y];
            debug_assert!(types::rect_bits_eq(cg.local_tree(tree, i), MRect::new(expected.x, expected.y, expected.w, expected.h)), "clean slot local mismatch at node {i}");
            debug_assert_eq!(cg.target_tree(tree, i).map(f32::to_bits), [ex, ey, ex + expected.w, ey + expected.h].map(f32::to_bits), "clean slot target mismatch at node {i}");
            debug_assert_eq!(cg.inset(n).map(f32::to_bits), expected.inset.map(f32::to_bits), "clean slot inset mismatch at node {i}");
        }
    }

    pub(super) fn place_inner(
        &mut self, taffy: &LayoutEngine, text_check: Option<(u64, u32)>,
        preserve_index: bool, scratch: &mut PlaceScratch,
    ) -> PlaceSummary {
        let allow_skip = text_check.is_some();
        if !self.tree.topo_is_synced() { self.tree.sync_topo(); }
        ensure_node_index_for_solve(&mut self.tree, preserve_index);
        if text_check.is_none() { self.tree.node_index.clear_solve_meta(); }
        let cap = self.tree.slot_cap();
        let prev_origins_len = self.tree.root_origins.len();
        self.tree.ensure_origins();
        scratch.clear();
        let Some(root) = self.tree.root_slot().filter(|&r| self.tree.is_present(r)) else {
            if self.committing { incremental::invalidate_place_clean_stamp(&self.tree); }
            return PlaceSummary { has_above_fit: false, has_span_y: false, above_count: 0, clean_text_spans: Vec::new() };
        };
        let boxes_clean = allow_skip && boxes_clean_since_apply(taffy);
        if boxes_clean && let Some((te, sb)) = text_check {
            if let Some(summary) = incremental::try_place_incremental(self, taffy, root, cap, prev_origins_len, te, sb, scratch) {
                return summary;
            }
            scratch.clear();
        }
        if self.committing { incremental::invalidate_place_clean_stamp(&self.tree); }
        let any_written = !boxes_clean || taffy.has_any_box_written();
        let words = cap.div_ceil(64);
        let track_visited = !self.no_above_or_span_y && cap > 0;
        if track_visited { scratch.visited.resize(words, 0); }
        let has_dirty = allow_skip && deferred::populate_dirty_bits(&mut scratch.dirty, words, &self.tree, &self.delta, &self.undo);
        if allow_skip && prev_origins_len > 0 { scratch.parent_clean.resize(words, 0); }
        if self.undo.saved_valid && self.undo.saved_slot_len > 0 {
            deferred::populate_skip_node_undo(&mut scratch.skip_node_undo, &self.undo, &self.delta);
        }
        let mut deferred_roots: HashSet<usize> = HashSet::default();
        let mut contents_nodes: Vec<usize> = Vec::new();
        let (mut above_count, mut has_above_fit, mut clean_sorted) = (0usize, false, true);
        #[cfg(any(test, feature = "test-helpers"))]
        let mut deferred_fast_copies = 0u64;
        let clean_origin_limit = if self.undo.saved_valid {
            prev_origins_len.min(self.undo.saved_slot_len)
        } else {
            prev_origins_len
        };
        let mut can_stamp = allow_skip
            && self.committing
            && matches!(self.tree, crate::runtime::commit::measurement::MeasureTree::Borrowed(_))
            && !self.tree.has_exiting()
            && self.tree.present_count() == self.tree.live_len()
            && self.tree.local_overrides.is_empty()
            && self.tree.hidden_boxes.is_empty()
            && self.reflow_widths.is_none_or(|rw| rw.is_empty())
            && cap < (usize::MAX >> 1) && cap <= (u32::MAX as usize);
        let mut visited_count = 0usize;
        #[cfg(any(test, feature = "test-helpers"))]
        let mut total_deferred = 0u64;
        let (mut unplaced_root, mut unplaced_exit): (Option<usize>, Option<usize>) = (None, None);
        let mut cur = Some(root);
        while let Some(i) = cur {
            visited_count += 1;
            if unplaced_root.is_some() && Some(i) == unplaced_exit {
                (unplaced_root, unplaced_exit) = (None, None);
            }
            let parent = self.tree.node(i).parent();
            let next_i = next_preorder_within(self.tree.slots_slice(), self.tree.topo(), root, i, true);
            let is_dirty = has_dirty && bit_get(&scratch.dirty, i);
            let had_origin = i < clean_origin_limit;
            let parent_clean = allow_skip && prev_origins_len > 0 && parent.is_none_or(|p| bit_get(&scratch.parent_clean, p));
            if allow_skip && parent_clean && !is_dirty && had_origin && unplaced_root.is_none()
                && self.try_skip_clean_slot(taffy, i, parent, boxes_clean, any_written, text_check, scratch.span_y.is_empty(), &mut scratch.clean_text_spans, &mut clean_sorted)
            {
                if can_stamp { can_stamp = incremental::node_stamp_eligible(&self.tree, i, parent); }
                #[cfg(any(test, feature = "test-helpers"))]
                if self.tree.node(i).deferred_offscreen() {
                    deferred_fast_copies = deferred_fast_copies.wrapping_add(1);
                    total_deferred = total_deferred.wrapping_add(1);
                }
                bit_set(&mut scratch.parent_clean, i);
                if track_visited { bit_set(&mut scratch.visited, i); }
                cur = next_i;
                continue;
            }
            if self.tree.node(i).id == NodeId(0) {
                let rec_node = self.undo.saved_valid && i < self.undo.saved_slot_len && !bit_get(&scratch.skip_node_undo, i);
                deferred::assign_missing_node_id(&mut self.tree, &mut self.undo, i, rec_node);
                if rec_node { bit_set(&mut scratch.skip_node_undo, i); }
            } else {
                debug_assert_eq!(self.tree.path_ids.get(self.tree.node(i).path.as_str()).copied(), Some(self.tree.node(i).id));
            }
            let parent_origin = parent.map_or([0.0, 0.0], |p| self.tree.root_origins[p]);
            if self.tree.node(i).deferred_offscreen() {
                let has_above_here = self.tree.node(i).above.is_some();
                has_above_fit |= self.tree.node(i).above.as_ref().is_some_and(|a| a.fit);
                let (tree, undo) = (&mut *self.tree, &mut self.undo);
                let tl = tree.split_layout_mut();
                let mut rec = UndoRecorder::new(undo, &mut scratch.skip_node_undo);
                write_plain_geom_slot(tl.local_overrides, &mut tl.nodes[i], i, GF::ZERO, rec.as_mut());
                let changed = write_origin_ref(&mut tl.root_origins[i], i, parent_origin, rec.as_mut());
                if allow_skip && had_origin && !changed && tl.nodes[i].flow() != Flow::Rtl && !tl.nodes[i].text_spec().is_some_and(needs_inline_placement) {
                    bit_set(&mut scratch.parent_clean, i);
                }
                if allow_skip && scratch.span_y.is_empty() && unplaced_root.is_none() && !is_dirty && !has_above_here {
                    deferred::push_clean_text_slot(&mut scratch.clean_text_spans, &mut clean_sorted, i);
                }
                if can_stamp { can_stamp = incremental::node_stamp_eligible(&self.tree, i, parent); }
                #[cfg(any(test, feature = "test-helpers"))]
                { total_deferred = total_deferred.wrapping_add(1); }
                if track_visited { bit_set(&mut scratch.visited, i); }
                cur = next_i;
                continue;
            }
            if self.tree.node(i).is_contents_active() {
                contents::place_contents_placeholder(self, i, parent_origin, &mut scratch.skip_node_undo);
                contents_nodes.push(i);
                can_stamp = false;
                if track_visited { bit_set(&mut scratch.visited, i); }
                cur = next_i;
                continue;
            }
            let (mut l, layout_p, rtl_parent, node_flow, has_above, has_span_y_here, has_inline, has_text) = {
                let tree: &types::TreeState = &self.tree;
                let n = tree.node(i);
                let lp = parent.map(|p| contents::layout_parent(tree, p));
                let rtl_p = lp.is_some_and(|p| tree.node(p).flow() == Flow::Rtl && n.pin() == Pin::Flowing);
                (
                    taffy.box_layout(n.taffy), lp, rtl_p, n.flow(), n.above.is_some(),
                    n.cold.get().is_some_and(|c| c.span_y_of.is_some()),
                    n.text_spec().is_some_and(needs_inline_placement), n.cold.text_ref().is_some(),
                )
            };
            // Right to left: laid out left to right, then mirrored inside the parent (`El::dir`).
            if rtl_parent && let Some(p) = layout_p {
                let pw = types::NodeGeom::with_overrides(taffy, &self.tree.local_overrides).w(self.tree.node(p));
                l.x = pw - l.x - l.w;
            }
            {
                let (tree, undo) = (&mut *self.tree, &mut self.undo);
                let tl = tree.split_layout_mut();
                let mut rec = UndoRecorder::new(undo, &mut scratch.skip_node_undo);
                write_placed_geom_slot(tl.local_overrides, &mut tl.nodes[i], i, rtl_parent, rec.as_mut());
            }
            let (x, y) = (parent_origin[0] + l.x, parent_origin[1] + l.y);
            let prev_origin = self.tree.root_origins[i];
            let mut deferred_anchor = false;
            if has_above {
                above_count += 1;
                let target = {
                    let tree: &types::TreeState = &self.tree;
                    let a = tree.node(i).above.as_ref().expect("checked above");
                    has_above_fit |= a.fit;
                    if a.rect.is_some() { a.explicit_target().map(|_| None) } else { present_anchor_index(tree, i, a).map(Some) }
                };
                if let Some(j) = target {
                    let b = present_boundary_index(&self.tree, i);
                    let ready = unplaced_root.is_none()
                        && track_visited
                        && j.is_none_or(|j| bit_get(&scratch.visited, j))
                        && b.is_none_or(|b| bit_get(&scratch.visited, b))
                        && !deferred::has_deferred_dep_tree(&self.tree, &deferred_roots, i, j, b);
                    if ready {
                        let _ = self.place_ready_anchor(taffy, (i, j, b), parent_origin, (l.w, l.h), &mut scratch.skip_node_undo);
                    } else {
                        scratch.deferred.push((i, j, b));
                        deferred_roots.insert(i);
                        deferred_anchor = true;
                    }
                } else {
                    // Never leave an unresolved or invalid explicit-rect overlay at (0, 0) of the window.
                    let (tree, undo) = (&mut *self.tree, &mut self.undo);
                    let tl = tree.split_layout_mut();
                    let mut rec = UndoRecorder::new(undo, &mut scratch.skip_node_undo);
                    clear_resolved_anchor_slot(&mut tl.nodes[i], i, taffy, tl.local_overrides, &mut tl.root_origins[i], rec.as_mut());
                }
            }
            if !has_above || deferred_anchor {
                let mut origin = [x, y];
                let (tree, undo) = (&mut *self.tree, &mut self.undo);
                let tl = tree.split_layout_mut();
                let mut rec = UndoRecorder::new(undo, &mut scratch.skip_node_undo);
                if deferred_anchor {
                    if unplaced_root.is_none() {
                        unplaced_root = Some(i);
                        unplaced_exit = next_skip_within(tl.nodes, tl.topo, root, i, true);
                    }
                    if !rect_all_finite([x, y, x + l.w, y + l.h]) {
                        if !tl.nodes[i].geom_flags.is_zero_target() && let Some(u) = rec.as_mut() {
                            u.record_node(i, &tl.nodes[i]);
                        }
                        types::set_zero_target(&mut tl.nodes[i], &mut origin);
                    }
                }
                write_origin_ref(&mut tl.root_origins[i], i, origin, rec.as_mut());
            }
            if allow_skip {
                let origin_changed = !had_origin || !origin_bits_eq(self.tree.root_origins[i], prev_origin);
                if !origin_changed && node_flow != Flow::Rtl && !has_inline && !deferred_anchor && !has_span_y_here {
                    bit_set(&mut scratch.parent_clean, i);
                }
                if scratch.span_y.is_empty() && unplaced_root.is_none() && !is_dirty
                    && !has_above && !has_span_y_here && !has_inline && node_flow != Flow::Rtl
                    && (!has_text
                        || (boxes_clean && self.tree.node(i).geom_flags == GF::EMPTY
                            && (!any_written || !is_box_written(taffy, self.tree.node(i).taffy))
                            && text_check.is_some_and(|(te, sb)| node_text_clean_for_skip(self.tree.node(i), te, sb))))
                {
                    deferred::push_clean_text_slot(&mut scratch.clean_text_spans, &mut clean_sorted, i);
                }
            }
            if can_stamp {
                can_stamp = !has_above && !has_span_y_here && !has_inline && !deferred_anchor
                    && incremental::node_stamp_eligible(&self.tree, i, parent);
            }
            if has_span_y_here { scratch.span_y.push(i); }
            if track_visited { bit_set(&mut scratch.visited, i); }
            cur = next_i;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        if deferred_fast_copies > 0 { deferred::note_deferred_fast_copy(deferred_fast_copies); }
        if !clean_sorted { deferred::normalize_clean_text_spans(&mut scratch.clean_text_spans); }
        if !contents_nodes.is_empty() {
            contents::apply_contents_bounds(self, taffy, &contents_nodes, &mut scratch.skip_node_undo);
        }
        if !scratch.deferred.is_empty() {
            let mut deferred_next = Vec::new();
            self.place_deferred_with(taffy, &mut scratch.deferred, &mut deferred_next, &mut deferred_roots, &mut scratch.skip_node_undo, &mut |_| {});
        }
        let has_span_y = !scratch.span_y.is_empty();
        if has_span_y {
            for idx in 0..scratch.span_y.len() {
                let si = scratch.span_y[idx];
                self.apply_span_y(taffy, si, &mut scratch.moved_roots, &mut scratch.skip_node_undo);
            }
            if above_count > 0 && !scratch.moved_roots.is_empty() {
                self.re_resolve_moved_overlays_with(taffy, &scratch.moved_roots, &mut scratch.skip_node_undo);
            }
        }
        if can_stamp
            && let Some((te, sb)) = text_check
            && above_count == 0
            && !has_above_fit
            && !has_span_y
            && visited_count == self.tree.present_count()
            && self.tree.local_overrides.is_empty()
        {
            incremental::record_pending_stamp(
                self, root, te, sb,
                #[cfg(any(test, feature = "test-helpers"))] total_deferred,
            );
        }
        PlaceSummary { has_above_fit, has_span_y, above_count, clean_text_spans: std::mem::take(&mut scratch.clean_text_spans) }
    }

    /// Re-places only the out-of-flow `anchored_fit` subtrees clamped by `fit_anchored` (and any
    /// overlays transitively anchored to or bounded by them), returning the number of subtree
    /// nodes updated, or `None` when a nested overlay or non-out-of-flow clamped root requires a
    /// full `place` pass.
    #[doc(hidden)] pub fn place_fitted_overlays(&mut self, taffy: &LayoutEngine, fitted: &[(usize, CompactStyle)], above_count: usize) -> Option<usize> {
        if fitted.is_empty() { return None; }
        if !self.tree.topo_is_synced() { self.tree.sync_topo(); }
        self.tree.ensure_origins();
        let mut fit_roots = Vec::with_capacity(fitted.len());
        let mut placed = 0usize;
        {
            let tree: &types::TreeState = &self.tree;
            for &(fit_idx, _) in fitted {
                if !tree.is_present(fit_idx) || fit_roots.contains(&fit_idx) { return None; }
                let n = tree.node(fit_idx);
                if n.deferred_offscreen() || n.above.is_none() || !taffy.style(n.taffy).position().is_out_of_flow() {
                    return None;
                }
                for c in tree.walk_present_from(fit_idx) {
                    if (c != fit_idx && tree.node(c).above.is_some()) || tree.node(c).is_contents_active() { return None; }
                    placed += 1;
                }
                fit_roots.push(fit_idx);
            }
        }
        if self.committing { incremental::invalidate_place_clean_stamp(&self.tree); }
        self.tree.node_index.clear_solve_meta();
        let mut skip_node_undo = Vec::new();
        deferred::populate_skip_node_undo(&mut skip_node_undo, &self.undo, &self.delta);
        let mut deferred_list = Vec::with_capacity(fit_roots.len());
        for &fit_idx in &fit_roots {
            {
                let (tree, undo) = (&mut *self.tree, &mut self.undo);
                let tl = tree.split_layout_mut();
                let mut rec = UndoRecorder::new(undo, &mut skip_node_undo);
                write_placed_geom_slot(tl.local_overrides, &mut tl.nodes[fit_idx], fit_idx, false, rec.as_mut());
                let mut cur = first_visible_child(tl.nodes, tl.topo, fit_idx, true);
                while let Some(c) = cur {
                    if tl.nodes[c].deferred_offscreen() {
                        write_plain_geom_slot(tl.local_overrides, &mut tl.nodes[c], c, GF::ZERO, rec.as_mut());
                    } else {
                        let rtl_p = tl.nodes[c].parent().is_some_and(|p| tl.nodes[p].flow() == Flow::Rtl && tl.nodes[c].pin() == Pin::Flowing);
                        write_placed_geom_slot(tl.local_overrides, &mut tl.nodes[c], c, rtl_p, rec.as_mut());
                    }
                    cur = next_preorder_within(tl.nodes, tl.topo, fit_idx, c, true);
                }
            }
            let resolved = {
                let tree: &types::TreeState = &self.tree;
                let a = tree.node(fit_idx).above.as_ref().expect("validated above");
                if a.rect.is_some() {
                    a.explicit_target().map(|_| (None, present_boundary_index(tree, fit_idx)))
                } else {
                    present_anchor_index(tree, fit_idx, a).map(|j| (Some(j), present_boundary_index(tree, fit_idx)))
                }
            };
            if let Some((j, b)) = resolved {
                deferred_list.push((fit_idx, j, b));
            } else {
                let (tree, undo) = (&mut *self.tree, &mut self.undo);
                let tl = tree.split_layout_mut();
                let mut rec = UndoRecorder::new(undo, &mut skip_node_undo);
                clear_resolved_anchor_slot(&mut tl.nodes[fit_idx], fit_idx, taffy, tl.local_overrides, &mut tl.root_origins[fit_idx], rec.as_mut());
                propagate_placed_subtree_undo(tl.nodes, tl.topo, taffy, tl.local_overrides, tl.root_origins, fit_idx, rec.as_mut(), &mut |_| {});
            }
        }
        if !deferred_list.is_empty() {
            let (mut next, mut roots) = (Vec::new(), HashSet::default());
            self.place_deferred_with(taffy, &mut deferred_list, &mut next, &mut roots, &mut skip_node_undo, &mut |_| {});
        }
        if above_count > fit_roots.len() {
            self.re_resolve_moved_overlays_with(taffy, &fit_roots, &mut skip_node_undo);
        }
        Some(placed)
    }
}
