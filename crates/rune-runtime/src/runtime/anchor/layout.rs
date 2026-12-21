//! Places anchored overlays during layout and constrains them to their boundary.

#[doc(hidden)] pub mod deferred;
#[doc(hidden)] pub use deferred::PlaceScratch;

use super::{
    Align, Anchor, CompactStyle, HashMap, LayoutEngine, MRect, Measurement, Node, NodeId,
    ScrollState, Side, Virtuals, anchor_bounds, anchor_bounds_zoomed, anchor_index, boundary_index,
    clean_viewport_bounds, in_subtree, inherited_zoom, rect_all_finite, sanitize_zoom, sticky,
    types, zoomed_gap, zoomed_rect,
};
use crate::el::{Flow, Pin};
use crate::runtime::memo_reuse::ReusedSpan;

#[inline(always)]
fn boxes_clean_since_apply(taffy: &LayoutEngine) -> bool {
    taffy.boxes_clean_since_apply()
}

#[inline(always)]
fn is_box_written(taffy: &LayoutEngine, slot: rune_layout::SlotId) -> bool {
    taffy.is_box_written(slot)
}

/// Summary collected during [`Measurement::place_with_reused_for_solve`] so `solve_inner` skips
/// empty `fit_anchored` scans and clean moved `ReusedSpan` text loops in O(1).
#[doc(hidden)] pub struct PlaceSummary {
    #[doc(hidden)] pub has_above_fit: bool,
    #[doc(hidden)] pub has_span_y: bool,
    #[doc(hidden)] pub above_count: usize,
    #[doc(hidden)] pub clean_text_spans: Vec<(usize, usize)>,
}

#[inline(always)]
fn node_text_clean_for_skip(n: &Node, text_epoch: u64, scale_bits: u32) -> bool {
    if n.deferred_offscreen() { return true; }
    let Some(tn) = n.cold.text_ref() else { return true };
    let spec = &tn.spec;
    let layout_ok = tn.layout.as_ref().map_or(n.layout_released(), |l| !matches!(l, crate::text::TextLayout::Paragraphs(p) if p.waiting()));
    layout_ok
        && tn.epoch == text_epoch && !n.is_secure() && !n.in_secure()
        && n.input.is_none() && !spec.redacted && spec.cold.live.is_none()
        && spec.cold.advance_in.is_none() && spec.shape().is_some_and(|(sb, _)| sb == scale_bits)
}

#[inline(always)]
fn can_copy_reused_interior(
    old: &Node,
    n: &Node,
    parent_ok: bool,
    deferred_now: bool,
) -> Option<bool> {
    let extra = n.cold.extra();
    let ok = n.id != NodeId(0)
        && deferred_now == old.deferred_offscreen()
        && n.id == old.id
        && n.taffy == old.taffy
        && n.flow() != Flow::Rtl
        && parent_ok
        && extra.is_none_or(|e| {
            e.text
                .as_ref()
                .is_none_or(|tn| !crate::runtime::commit::text_layout::needs_inline_placement(&tn.spec))
                && e.cold
                    .get()
                    .and_then(|c| c.rare.get())
                    .is_none_or(|r| r.above.is_none() && r.span_y_of.is_none())
        });
    ok.then(|| extra.is_some_and(|e| e.text.is_some()))
}

#[inline]
fn rect_bits_eq(a: MRect, b: MRect) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.w.to_bits() == b.w.to_bits()
        && a.h.to_bits() == b.h.to_bits()
}

#[doc(hidden)] pub use crate::el::anchor::anchor_position;

/// Calls [`anchor_position`] and returns `None` when the unclamped resolved main-axis coordinate
/// exceeds `f32::MAX`, which `rune_el::el::anchor::anchor_position` computes in `f64` and
/// saturates to `f32::MAX`. Non-backdrop placement clamps the cross axis inside `bounds` and only
/// lower-bounds the main axis, so overflow occurs strictly above `f32::MAX` along the resolved
/// side; returning `None` lets layout suppress the overlay instead of storing a degenerate rect at
/// `f32::MAX`.
#[inline]
pub(super) fn anchor_position_finite(
    a: &Anchor,
    t: [f32; 4],
    size: (f32, f32),
    bounds: [f32; 4],
) -> Option<(f32, f32, Side, Align)> {
    let (x, y, side, align) = anchor_position(a, t, size, bounds);
    if !a.backdrop {
        let main = match side {
            Side::Top | Side::Bottom => y,
            Side::Left | Side::Right => x,
        };
        if !main.is_finite() || main >= f32::MAX {
            let gap = if a.gap.is_finite() { a.gap } else { 0.0 };
            let (w, h) = (
                if size.0.is_finite() {
                    size.0.max(0.0)
                } else {
                    0.0
                },
                if size.1.is_finite() {
                    size.1.max(0.0)
                } else {
                    0.0
                },
            );
            let raw = match side {
                Side::Top => f64::from(t[1]) - f64::from(h) - f64::from(gap),
                Side::Bottom => f64::from(t[3]) + f64::from(gap),
                Side::Left => f64::from(t[0]) - f64::from(w) - f64::from(gap),
                Side::Right => f64::from(t[2]) + f64::from(gap),
            };
            if !raw.is_finite() || raw > f64::from(f32::MAX) {
                return None;
            }
        }
    }
    (x.is_finite() && y.is_finite()).then_some((x, y, side, align))
}

/// Clears a node's anchored placement when its target, bounds, or size cannot be resolved finitely.
#[doc(hidden)] pub fn clear_resolved_anchor(
    n: &mut Node,
    taffy: &LayoutEngine,
    overrides: &mut HashMap<NodeId, MRect>,
    origin: &mut [f32; 2],
) {
    let (mut w, mut h) = types::NodeGeom::with_overrides(taffy, overrides).size(n);
    if !w.is_finite() { w = 0.0; }
    if !h.is_finite() { h = 0.0; }
    types::set_local_override(overrides, n, MRect::new(0.0, 0.0, w, h));
    types::set_zero_target(n, origin);
    if let Some(rare) = n
        .cold
        .get_mut_if_some()
        .and_then(|c| c.rare.get_mut_if_some())
        && rare.resolved_anchor.is_some()
    {
        rare.resolved_anchor = None;
    }
}

/// Stores a resolved anchored placement when its local offsets and all four target edges are
/// finite; otherwise clears the overlay via [`clear_resolved_anchor`] and returns `false`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn store_resolved_anchor(
    n: &mut Node,
    taffy: &LayoutEngine,
    overrides: &mut HashMap<NodeId, MRect>,
    origin: &mut [f32; 2],
    (x, y): (f32, f32),
    (px, py): (f32, f32),
    (w, h): (f32, f32),
    placement: (Side, Align),
) -> bool {
    let (lx, ly) = (x - px, y - py);
    let target = [x, y, x + w, y + h];
    if !lx.is_finite() || !ly.is_finite() || !rect_all_finite(target) {
        clear_resolved_anchor(n, taffy, overrides, origin);
        return false;
    }
    let (cw, ch) = types::NodeGeom::with_overrides(taffy, overrides).size(n);
    types::set_local_override(overrides, n, MRect::new(lx, ly, cw, ch));
    *origin = [x, y];
    n.cold_mut().rare_mut().resolved_anchor = Some(placement);
    true
}

/// Recomputes every non-`above` descendant's target rect under `root` from its updated parent
/// origin (`target[0..2]`) to 0 ULP, skipping nested `above` subtrees. Already-resolved nested
/// `above` overlays keep their target rect while resyncing `local = target - parent.target`; if
/// `lx` or `ly` is non-finite, the overlay is cleared via [`clear_resolved_anchor`], reported to
/// `on_cleared`, and propagation continues into its subtree. Callers moving a subtree after
/// `Measurement::place_deferred` must re-resolve affected overlays via
/// `Measurement::re_resolve_moved_overlays`.
#[doc(hidden)] pub fn propagate_placed_subtree_with(
    nodes: &mut [Node],
    taffy: &LayoutEngine,
    overrides: &mut HashMap<NodeId, MRect>,
    origins: &mut [[f32; 2]],
    root: usize,
    on_cleared: &mut impl FnMut(usize),
) {
    let mut c = root + 1;
    while c < nodes.len() {
        let Some(p) = nodes[c].parent() else { break };
        if p < root {
            break;
        }
        let [px, py] = origins[p];
        if nodes[c].above.is_some() {
            let resolved = nodes[c]
                .cold
                .get()
                .and_then(|cold| cold.rare.get())
                .is_some_and(|r| r.resolved_anchor.is_some());
            if resolved {
                let [co_x, co_y] = origins[c];
                let (lx, ly) = (co_x - px, co_y - py);
                if lx.is_finite() && ly.is_finite() {
                    let (cw, ch) = types::NodeGeom::with_overrides(taffy, overrides).size(&nodes[c]);
                    types::set_local_override(overrides, &mut nodes[c], MRect::new(lx, ly, cw, ch));
                } else {
                    clear_resolved_anchor(&mut nodes[c], taffy, overrides, &mut origins[c]);
                    on_cleared(c);
                    c += 1;
                    continue;
                }
            }
            let skip = c;
            c += 1;
            while c < nodes.len() && nodes[c].parent().is_some_and(|np| np >= skip) {
                c += 1;
            }
            continue;
        }
        if nodes[c].deferred_offscreen() {
            origins[c] = [px, py];
        } else {
            let l = types::NodeGeom::with_overrides(taffy, overrides).local(nodes, c);
            origins[c] = [px + l.x, py + l.y];
        }
        c += 1;
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn propagate_placed_subtree(nodes: &mut [Node], taffy: &LayoutEngine, overrides: &mut HashMap<NodeId, MRect>, origins: &mut [[f32; 2]], root: usize) {
    propagate_placed_subtree_with(nodes, taffy, overrides, origins, root, &mut |_| {});
}

/// Computes the usable window bounds `[x0, y0, x1, y1]` in view points for non-backdrop anchored
/// overlays, inset by `safe_area` (`[top, right, bottom, left]`) and any active `keyboard_inset`
/// or `visible` viewport band (using `safe_area[2].max(keyboard_inset)` so bottom safe-area and
/// keyboard occlusion never double-subtract).
///
/// When `safe_area == [0.0; 4]`, `keyboard_inset == 0.0`, and `visible` matches `window_size`,
/// returns `[0.0, 0.0, vp.0, vp.1]` unchanged.
#[doc(hidden)] pub fn inset_window_bounds(
    vp: (f32, f32),
    window_size: (f32, f32),
    visible: [f32; 4],
    safe_area: [f32; 4],
    keyboard_inset: f32,
    zoom: f32,
) -> [f32; 4] {
    let clean = |v: f32| if v.is_finite() && v > 0.0 { v } else { 0.0 };
    let (w, h) = (clean(vp.0), clean(vp.1));
    let k = if zoom.is_finite() && zoom > 1e-3 { zoom } else { 1.0 };
    let top = clean(safe_area[0]) / k;
    let right = clean(safe_area[1]) / k;
    let effective_bottom = clean(safe_area[2]).max(clean(keyboard_inset)) / k;
    let left = clean(safe_area[3]) / k;
    let mut x0 = left.min(w);
    let mut x1 = (w - right).clamp(x0, w);
    let mut y0 = top.min(h);
    let mut y1 = (h - effective_bottom).clamp(y0, h);
    let full_window = [0.0, 0.0, clean(window_size.0), clean(window_size.1)];
    if visible != full_window {
        let vx0 = clean(visible[0]).min(w);
        let vy0 = clean(visible[1]).min(h);
        let vx1 = (vx0 + clean(visible[2])).clamp(vx0, w);
        let vy1 = (vy0 + clean(visible[3])).clamp(vy0, h);
        x0 = x0.max(vx0);
        x1 = x1.min(vx1).max(x0);
        y0 = y0.max(vy0);
        y1 = y1.min(vy1).max(y0);
    }
    [x0, y0, x1, y1]
}

/// Resolved `(Side, Align)` of anchored overlay `i` against optional keyed anchor `j` (or
/// explicit rect on `a`) and optional boundary `b`, accounting for inherited zoom and safe-area /
/// keyboard window bounds `inset_win` when present.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolved_placement(
    nodes: &[Node],
    geom: types::NodeGeom<'_>,
    scrolls: &HashMap<NodeId, ScrollState>,
    virtuals: &Virtuals,
    i: usize,
    j: Option<usize>,
    b: Option<usize>,
    a: &Anchor,
    size: (f32, f32),
    vp: (f32, f32),
    inset_win: [f32; 4],
) -> Option<(Side, Align)> {
    let win = if a.backdrop { clean_viewport_bounds(vp) } else { inset_win };
    let target = if a.rect.is_some() {
        a.explicit_target()?
    } else {
        sticky::anchored_target(nodes, geom, scrolls, virtuals, j?, vp, inset_win)
    };
    if !rect_all_finite(target) || !size.0.is_finite() || !size.1.is_finite() {
        return None;
    }
    let base_bounds = if a.rect.is_some() {
        anchor_bounds_zoomed(nodes, geom, scrolls, virtuals, b, vp, win)
    } else {
        anchor_bounds(nodes, geom, scrolls, virtuals, b, vp, win)
    };
    if !rect_all_finite(base_bounds) {
        return None;
    }
    let clean_a;
    let a_base = if a.gap.is_finite() { a } else { clean_a = zoomed_gap(a, 1.0); &clean_a };
    let (_, _, side, align) = anchor_position_finite(a_base, target, size, base_bounds)?;
    let k = if j.is_some() {
        sanitize_zoom(inherited_zoom(nodes, i, &|m: &Node| m.static_scale))
    } else {
        1.0
    };
    let Some(j) = j.filter(|_| (k - 1.0).abs() > 1e-5) else {
        return Some((side, align));
    };
    let target = zoomed_rect(nodes, geom, scrolls, virtuals, j, target, vp, inset_win);
    let bounds = anchor_bounds_zoomed(nodes, geom, scrolls, virtuals, b, vp, win);
    if !rect_all_finite(target) || !rect_all_finite(bounds) {
        return None;
    }
    let zoomed = zoomed_gap(a, k);
    let (zw, zh) = (size.0 * k, size.1 * k);
    let scaled = (
        if zw.is_finite() { zw.max(0.0) } else { 0.0 },
        if zh.is_finite() { zh.max(0.0) } else { 0.0 },
    );
    let (_, _, side, align) = anchor_position(&zoomed, target, scaled, bounds);
    Some((side, align))
}

impl Measurement<'_> {
    #[doc(hidden)] pub fn anchor_window_bounds(&self, backdrop: bool) -> [f32; 4] {
        if backdrop {
            return clean_viewport_bounds(self.viewport);
        }
        inset_window_bounds(
            self.viewport,
            self.window_size,
            self.viewport_metrics.visible,
            self.safe_area,
            self.keyboard_inset,
            self.zoom,
        )
    }

    /// Places every node from `taffy`'s layout: ids, local and window rects, insets, and
    /// anchored overlays beside their anchors.
    // EG2-PR7A: pre-finalize_apply (operates on uncommitted `nodes: &mut [Node]` during `commit/`).
    #[doc(hidden)] pub fn place(&mut self, taffy: &LayoutEngine, nodes: &mut [Node]) {
        let _ = self.place_with_reused_inner(taffy, nodes, &[], None, false, &mut PlaceScratch::default());
    }

    /// Places every node from `taffy`'s layout, skipping `taffy.box_layout` and
    /// `geom_flags` / override updates on unchanged `same_path` [`ReusedSpan`] interiors/siblings whose
    /// geometry/inset is bit-identical, and reporting `above.fit` presence and clean text spans.
    #[doc(hidden)] pub fn place_with_reused_for_solve(&mut self, taffy: &LayoutEngine, nodes: &mut [Node], reused: &[ReusedSpan], text_epoch: u64, scale_bits: u32) -> PlaceSummary {
        self.place_with_reused_inner(taffy, nodes, reused, Some((text_epoch, scale_bits)), false, &mut PlaceScratch::default())
    }

    #[cfg(debug_assertions)]
    fn debug_assert_reused_interior(
        &self,
        taffy: &LayoutEngine,
        nodes: &[Node],
        ni: usize,
        deferred_now: bool,
    ) {
        if deferred_now {
            let p = nodes[ni].parent().unwrap();
            let [px, py] = self.next_origins[p];
            let cg = self.curr_geom(taffy);
            debug_assert!(rect_bits_eq(cg.local(nodes, ni), MRect::new(0.0, 0.0, 0.0, 0.0)));
            debug_assert_eq!(
                cg.target(nodes, ni).map(f32::to_bits),
                [px, py, px, py].map(f32::to_bits)
            );
            debug_assert_eq!(cg.inset(&nodes[ni]).map(f32::to_bits), [0.0f32; 4].map(f32::to_bits));
        } else {
            let expected = taffy.box_layout(nodes[ni].taffy);
            let cg = self.curr_geom(taffy);
            debug_assert!(
                rect_bits_eq(
                    cg.local(nodes, ni),
                    MRect::new(expected.x, expected.y, expected.w, expected.h)
                ),
                "reused span interior local mismatch at node {ni}"
            );
            let p = nodes[ni].parent().unwrap();
            let [ex, ey] = [self.next_origins[p][0] + expected.x, self.next_origins[p][1] + expected.y];
            debug_assert_eq!(
                cg.target(nodes, ni).map(f32::to_bits),
                [ex, ey, ex + expected.w, ey + expected.h].map(f32::to_bits),
                "reused span interior target mismatch at node {ni}"
            );
            debug_assert_eq!(
                cg.inset(&nodes[ni]).map(f32::to_bits),
                expected.inset.map(f32::to_bits),
                "reused span interior inset mismatch at node {ni}"
            );
        }
    }

    fn place_with_reused_inner(&mut self, taffy: &LayoutEngine, nodes: &mut [Node], reused: &[ReusedSpan], text_check: Option<(u64, u32)>, preserve_index: bool, scratch: &mut PlaceScratch) -> PlaceSummary {
        let reuse_index = self.resolve_reuse_index(nodes, reused, preserve_index);
        if text_check.is_none() { self.node_index.clear_solve_meta(); }
        if !reuse_index { self.node_index.rebuild(nodes.len()); }
        self.next_overrides.clear();
        self.next_origins.clear();
        self.next_origins.reserve(nodes.len());
        let boxes_clean = !reused.is_empty() && boxes_clean_since_apply(taffy);
        let any_written = !boxes_clean || taffy.has_any_box_written();
        scratch.clear();
        let PlaceScratch { clean_text_spans, deferred, span_y, moved_roots } = scratch;
        let (mut above_count, mut has_above_fit, mut span_idx, mut i) = (0usize, false, 0usize, 0usize);
        while i < nodes.len() {
            debug_assert_eq!(self.next_origins.len(), i);
            let id = if nodes[i].id != NodeId(0) {
                debug_assert_eq!(self.path_ids.get(nodes[i].path.as_str()).copied(), Some(nodes[i].id));
                nodes[i].id
            } else {
                self.node_id(&nodes[i].path)
            };
            nodes[i].id = id;
            if !reuse_index {
                self.node_index.insert(id, i);
            }
            if nodes[i].deferred_offscreen() {
                has_above_fit |= nodes[i].above.as_ref().is_some_and(|a| a.fit);
                types::set_zero_geom(&mut self.next_overrides, &mut nodes[i]);
                let origin = nodes[i].parent().map_or([0.0, 0.0], |p| self.next_origins[p]);
                self.next_origins.push(origin);
                i += 1;
                continue;
            }
            let mut l = taffy.box_layout(nodes[i].taffy);
            // Right to left: laid out left to right, then mirrored inside the parent (`El::dir`).
            let rtl_parent = nodes[i].parent().is_some_and(|p| nodes[p].flow() == Flow::Rtl && nodes[i].pin() == Pin::Flowing);
            if rtl_parent && let Some(p) = nodes[i].parent() {
                let pw = types::NodeGeom::with_overrides(taffy, &self.next_overrides).w(&nodes[p]);
                l.x = pw - l.x - l.w;
            }
            if nodes[i].flow() == Flow::Rtl {
                l.inset.swap(0, 2);
            }
            types::set_placed_geom(&mut self.next_overrides, &mut nodes[i], rtl_parent);
            let [px, py] = nodes[i].parent().map_or([0.0, 0.0], |p| self.next_origins[p]);
            let (x, y) = (px + l.x, py + l.y);
            let mut origin = [x, y];
            let mut deferred_anchor = false;
            if let Some(a) = &nodes[i].above {
                above_count += 1;
                has_above_fit |= a.fit;
                if a.rect.is_some() {
                    if let Some(target) = a.explicit_target() {
                        let b = boundary_index(nodes, i);
                        if b.is_none_or(|b| b < i) && deferred.is_empty() {
                            let inset_win = self.anchor_window_bounds(false);
                            let win = if a.backdrop { clean_viewport_bounds(self.viewport) } else { inset_win };
                            let bounds = anchor_bounds_zoomed(nodes, self.curr_geom(taffy), self.scrolls, self.virtuals, b, self.viewport, win);
                            if !rect_all_finite(target) || !rect_all_finite(bounds) || !l.w.is_finite() || !l.h.is_finite() {
                                clear_resolved_anchor(&mut nodes[i], taffy, &mut self.next_overrides, &mut origin);
                            } else {
                                let clean_a;
                                let a_base = if a.gap.is_finite() { a } else { clean_a = zoomed_gap(a, 1.0); &clean_a };
                                if let Some((ax, ay, side, align)) = anchor_position_finite(a_base, target, (l.w, l.h), bounds) {
                                    store_resolved_anchor(&mut nodes[i], taffy, &mut self.next_overrides, &mut origin, (ax, ay), (px, py), (l.w, l.h), (side, align));
                                } else {
                                    clear_resolved_anchor(&mut nodes[i], taffy, &mut self.next_overrides, &mut origin);
                                }
                            }
                        } else {
                            deferred.push((i, None, b));
                            deferred_anchor = true;
                        }
                    } else {
                        // Never leave an invalid explicit-rect overlay at (0, 0) of the window.
                        clear_resolved_anchor(&mut nodes[i], taffy, &mut self.next_overrides, &mut origin);
                    }
                } else if let Some(j) = anchor_index(nodes, i, a) {
                    let b = boundary_index(nodes, i);
                    if j < i && b.is_none_or(|b| b < i) && deferred.is_empty() {
                        // Anchors inside scroll viewports sit where they are scrolled (and stuck) to.
                        let inset_win = self.anchor_window_bounds(false);
                        let win = if a.backdrop { clean_viewport_bounds(self.viewport) } else { inset_win };
                        let target = sticky::anchored_target(nodes, self.curr_geom(taffy), self.scrolls, self.virtuals, j, self.viewport, inset_win);
                        let bounds = anchor_bounds(nodes, self.curr_geom(taffy), self.scrolls, self.virtuals, b, self.viewport, win);
                        if !rect_all_finite(target) || !rect_all_finite(bounds) || !l.w.is_finite() || !l.h.is_finite() {
                            clear_resolved_anchor(&mut nodes[i], taffy, &mut self.next_overrides, &mut origin);
                        } else {
                            let clean_a;
                            let a_base = if a.gap.is_finite() { a } else { clean_a = zoomed_gap(a, 1.0); &clean_a };
                            if let Some((ax, ay, mut side, mut align)) = anchor_position_finite(a_base, target, (l.w, l.h), bounds) {
                                let k = sanitize_zoom(inherited_zoom(nodes, i, &|m: &Node| m.static_scale));
                                if (k - 1.0).abs() > 1e-5 {
                                    let zt = zoomed_rect(nodes, self.curr_geom(taffy), self.scrolls, self.virtuals, j, target, self.viewport, inset_win);
                                    let zb = anchor_bounds_zoomed(nodes, self.curr_geom(taffy), self.scrolls, self.virtuals, b, self.viewport, win);
                                    if rect_all_finite(zt) && rect_all_finite(zb) {
                                        let za = zoomed_gap(a, k);
                                        let (zw, zh) = (l.w * k, l.h * k);
                                        let scaled = (
                                            if zw.is_finite() { zw.max(0.0) } else { 0.0 },
                                            if zh.is_finite() { zh.max(0.0) } else { 0.0 },
                                        );
                                        (_, _, side, align) = anchor_position(&za, zt, scaled, zb);
                                    }
                                }
                                store_resolved_anchor(&mut nodes[i], taffy, &mut self.next_overrides, &mut origin, (ax, ay), (px, py), (l.w, l.h), (side, align));
                            } else {
                                clear_resolved_anchor(&mut nodes[i], taffy, &mut self.next_overrides, &mut origin);
                            }
                        }
                    } else {
                        deferred.push((i, Some(j), b));
                        deferred_anchor = true;
                    }
                } else {
                    // Never leave an unresolved anchored overlay at (0, 0) of the window.
                    clear_resolved_anchor(&mut nodes[i], taffy, &mut self.next_overrides, &mut origin);
                }
            }
            if deferred_anchor && !rect_all_finite([x, y, x + l.w, y + l.h]) {
                types::set_zero_target(&mut nodes[i], &mut origin);
            }
            self.next_origins.push(origin);
            if nodes[i].cold.get().is_some_and(|c| c.span_y_of.is_some()) {
                span_y.push(i);
            }

            while span_idx < reused.len()
                && reused[span_idx].new_start + reused[span_idx].len <= i
            {
                span_idx += 1;
            }
            if let Some(span) = reused.get(span_idx)
                && span.new_start == i
                && span.same_path
                && span.len > 1
                && span.old_start + span.len <= self.nodes.len()
                && span.new_start + span.len <= nodes.len()
                && deferred.is_empty()
                && span_y.is_empty()
                && boxes_clean
                && nodes[i].above.is_none()
                && nodes[i].flow() != Flow::Rtl
                && l.w > 0.0
                && l.h > 0.0
                && !nodes[i]
                    .text_spec()
                    .is_some_and(crate::runtime::commit::text_layout::needs_inline_placement)
                && {
                    let r_old = &self.nodes[span.old_start];
                    let old_g = self.prev_geom(taffy);
                    let new_g = self.curr_geom(taffy);
                    nodes[i].id == r_old.id
                        && nodes[i].taffy == r_old.taffy
                        && rect_bits_eq(new_g.local(nodes, i), old_g.local(self.nodes, span.old_start))
                        && new_g.target(nodes, i).map(f32::to_bits) == old_g.target(self.nodes, span.old_start).map(f32::to_bits)
                        && types::inset_bits_eq(new_g.inset(&nodes[i]), old_g.inset(r_old))
                }
            {
                let (span_root, span_parent, r_old_parent) = (i, nodes[i].parent(), self.nodes[span.old_start].parent());
                let sibling_parent_ok = span_parent.is_some_and(|p| {
                    nodes[p].flow() != Flow::Rtl && r_old_parent.and_then(|op| self.nodes.get(op).map(|old_p| (op, old_p))).is_some_and(|(op, old_p)| {
                        old_p.id == nodes[p].id && old_p.flow() != Flow::Rtl
                            && self.prev_origins[op].map(f32::to_bits) == self.next_origins[p].map(f32::to_bits)
                    })
                });
                let track_text = span.moved.then_some(text_check).flatten();
                let root_text_clean = track_text.is_some_and(|(te, sb)| node_text_clean_for_skip(&nodes[span_root], te, sb));
                let mut interior_text_clean = track_text.is_some();
                let mut k = 1usize;
                let bulk_copy = reuse_index
                    && self.prev_overrides.is_empty()
                    && !any_written
                    && span.moved
                    && span.old_start + span.len <= self.prev_origins.len();
                let mut bulk_stopped_at_deferred = false;
                if bulk_copy {
                    while k < span.len {
                        let (ni, oi) = (span_root + k, span.old_start + k);
                        let (old, n) = (&self.nodes[oi], &nodes[ni]);
                        let is_sibling = sibling_parent_ok && n.parent() == span_parent && old.parent() == r_old_parent;
                        let parent_ok = n.parent().is_some_and(|p| p >= span_root && p < ni) || is_sibling;
                        if n.deferred_offscreen() {
                            bulk_stopped_at_deferred = true;
                            break;
                        }
                        let Some(has_text) = can_copy_reused_interior(old, n, parent_ok, false) else {
                            break;
                        };
                        if has_text && interior_text_clean && let Some((te, sb)) = track_text && !node_text_clean_for_skip(n, te, sb) {
                            interior_text_clean = false;
                        }
                        debug_assert_eq!(self.path_ids.get(n.path.as_str()).copied(), Some(n.id));
                        debug_assert!(!self.next_overrides.contains_key(&n.id));
                        let old_gf = old.geom_flags;
                        if n.geom_flags != old_gf {
                            nodes[ni].geom_flags = old_gf;
                        }
                        k += 1;
                    }
                    if k > 1 {
                        self.next_origins.extend_from_slice(&self.prev_origins[span.old_start + 1..span.old_start + k]);
                        #[cfg(debug_assertions)]
                        for kk in 1..k {
                            self.debug_assert_reused_interior(taffy, nodes, span_root + kk, false);
                        }
                    }
                }
                if !bulk_copy || bulk_stopped_at_deferred {
                    while k < span.len {
                        let (ni, oi) = (span_root + k, span.old_start + k);
                        let (old, n) = (&self.nodes[oi], &nodes[ni]);
                        let is_sibling = sibling_parent_ok && n.parent() == span_parent && old.parent() == r_old_parent;
                        let parent_ok = n.parent().is_some_and(|p| p >= span_root && p < ni) || is_sibling;
                        let deferred_now = n.deferred_offscreen();
                        let Some(has_text) = can_copy_reused_interior(old, n, parent_ok, deferred_now) else {
                            break;
                        };
                        if any_written && !deferred_now && is_box_written(taffy, n.taffy) {
                            if !is_sibling { break; }
                            let sl = taffy.box_layout(n.taffy);
                            let p = span_parent.expect("is_sibling implies Some(span_parent)");
                            let [px, py] = self.next_origins[p];
                            let target = [px + sl.x, py + sl.y, px + sl.x + sl.w, py + sl.y + sl.h];
                            let old_g = self.prev_geom(taffy);
                            if !rect_bits_eq(MRect::new(sl.x, sl.y, sl.w, sl.h), old_g.local(self.nodes, oi))
                                || target.map(f32::to_bits) != old_g.target(self.nodes, oi).map(f32::to_bits)
                                || sl.inset.map(f32::to_bits) != old_g.inset(old).map(f32::to_bits)
                            {
                                break;
                            }
                        }
                        if !deferred_now && has_text && interior_text_clean && let Some((te, sb)) = track_text && !node_text_clean_for_skip(n, te, sb) {
                            interior_text_clean = false;
                        }
                        let id = n.id;
                        debug_assert_eq!(self.path_ids.get(n.path.as_str()).copied(), Some(id));
                        if deferred_now {
                            let origin = n.parent().map_or([0.0, 0.0], |p| self.next_origins[p]);
                            types::set_zero_geom(&mut self.next_overrides, &mut nodes[ni]);
                            self.next_origins.push(origin);
                        } else {
                            types::copy_geom_from(&mut self.next_overrides, self.prev_overrides, &mut nodes[ni], old);
                            self.next_origins.push(self.prev_origins[oi]);
                        }
                        if !reuse_index {
                            self.node_index.insert(id, ni);
                        }
                        #[cfg(debug_assertions)]
                        self.debug_assert_reused_interior(taffy, nodes, ni, deferred_now);
                        k += 1;
                    }
                }
                if interior_text_clean && k > 1 {
                    let start = if root_text_clean { span_root } else { span_root + 1 };
                    deferred::push_clean_text_span(clean_text_spans, start, span_root + k);
                }
                i = span_root + k;
                if i >= span.new_start + span.len {
                    span_idx += 1;
                }
                continue;
            } else if let Some(&span) = reused.get(span_idx)
                && span.same_path
                && span.moved
                && i >= span.new_start
                && i + 1 < span.new_start + span.len
                && span.old_start + span.len <= self.nodes.len()
                && span.new_start + span.len <= nodes.len()
                && deferred.is_empty()
                && span_y.is_empty()
                && nodes[i].above.is_none()
                && nodes[i].flow() != Flow::Rtl
                && l.w > 0.0
                && l.h > 0.0
                && nodes[i + 1].deferred_offscreen()
                && !nodes[i]
                    .text_spec()
                    .is_some_and(crate::runtime::commit::text_layout::needs_inline_placement)
                && {
                    let oi = span.old_start + (i - span.new_start);
                    let r_old = &self.nodes[oi];
                    nodes[i].id == r_old.id
                        && nodes[i].taffy == r_old.taffy
                        && self.next_origins[i].map(f32::to_bits) == self.prev_origins[oi].map(f32::to_bits)
                }
            {
                let k = self.copy_deferred_span_children(
                    taffy, nodes,
                    span,
                    i,
                    reuse_index,
                    text_check.is_some(),
                    clean_text_spans,
                );
                i += k;
                if i >= span.new_start + span.len {
                    span_idx += 1;
                }
                continue;
            }
            i += 1;
        }
        debug_assert_eq!(self.next_origins.len(), nodes.len());
        if !deferred.is_empty() {
            self.place_deferred(taffy, nodes, deferred);
        }
        let has_span_y = !span_y.is_empty();
        if has_span_y {
            for &i in span_y.iter() {
                self.apply_span_y(taffy, nodes, i, moved_roots);
            }
            if above_count > 0 && !moved_roots.is_empty() {
                self.re_resolve_moved_overlays(taffy, nodes, moved_roots);
            }
        }
        debug_assert_eq!(self.next_origins.len(), nodes.len());
        PlaceSummary {
            has_above_fit,
            has_span_y,
            above_count,
            clean_text_spans: std::mem::take(clean_text_spans),
        }
    }

    /// Re-places only the out-of-flow `anchored_fit` subtrees clamped by `fit_anchored` (and any
    /// overlays transitively anchored to or bounded by them), returning the number of subtree
    /// nodes updated, or `None` when a nested overlay or non-out-of-flow clamped root requires a
    /// full `place` pass.
    #[doc(hidden)] pub fn place_fitted_overlays(
        &mut self,
        taffy: &LayoutEngine,
        nodes: &mut [Node],
        fitted: &[(usize, CompactStyle)],
        above_count: usize,
    ) -> Option<usize> {
        if fitted.is_empty() {
            return None;
        }
        let len = nodes.len();
        let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(fitted.len());
        let mut prev_end = 0usize;
        let mut placed = 0usize;
        for &(fit_idx, _) in fitted {
            if fit_idx < prev_end || fit_idx >= len {
                return None;
            }
            let n = &nodes[fit_idx];
            if n.deferred_offscreen()
                || n.above.is_none()
                || !taffy.style(n.taffy).position().is_out_of_flow()
            {
                return None;
            }
            let mut sub_end = fit_idx + 1;
            while sub_end < len && nodes[sub_end].parent().is_some_and(|p| p >= fit_idx) {
                if nodes[sub_end].above.is_some() {
                    return None;
                }
                sub_end += 1;
            }
            ranges.push((fit_idx, sub_end));
            placed += sub_end - fit_idx;
            prev_end = sub_end;
        }
        self.node_index.clear_solve_meta();
        let mut deferred = Vec::with_capacity(ranges.len());
        for &(fit_idx, sub_end) in &ranges {
            types::set_placed_geom(&mut self.next_overrides, &mut nodes[fit_idx], false);
            for c in (fit_idx + 1)..sub_end {
                if nodes[c].deferred_offscreen() {
                    types::set_zero_geom(&mut self.next_overrides, &mut nodes[c]);
                    continue;
                }
                let rtl_parent = nodes[c]
                    .parent()
                    .is_some_and(|p| nodes[p].flow() == Flow::Rtl && nodes[c].pin() == Pin::Flowing);
                types::set_placed_geom(&mut self.next_overrides, &mut nodes[c], rtl_parent);
            }
            let resolved = {
                let a = nodes[fit_idx].above.as_ref().expect("validated above");
                if a.rect.is_some() {
                    a.explicit_target().map(|_| (None, boundary_index(nodes, fit_idx)))
                } else {
                    anchor_index(nodes, fit_idx, a).map(|j| (Some(j), boundary_index(nodes, fit_idx)))
                }
            };
            if let Some((j, b)) = resolved {
                deferred.push((fit_idx, j, b));
            } else {
                clear_resolved_anchor(&mut nodes[fit_idx], taffy, &mut self.next_overrides, &mut self.next_origins[fit_idx]);
                propagate_placed_subtree_with(nodes, taffy, &mut self.next_overrides, &mut self.next_origins, fit_idx, &mut |_| {});
            }
        }
        if !deferred.is_empty() {
            self.place_deferred(taffy, nodes, &mut deferred);
        }
        if above_count > ranges.len() {
            let moved_roots: Vec<usize> = ranges.iter().map(|&(r, _)| r).collect();
            self.re_resolve_moved_overlays(taffy, nodes, &moved_roots);
        }
        Some(placed)
    }

    fn apply_span_y(&mut self, taffy: &LayoutEngine, nodes: &mut [Node], i: usize, moved_roots: &mut Vec<usize>) {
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
            propagate_placed_subtree_with(nodes, taffy, &mut self.next_overrides, &mut self.next_origins, i, &mut |cleared| moved_roots.push(cleared));
        }
        if y0_changed || y1_changed {
            moved_roots.push(i);
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn place_span_y(&mut self, taffy: &LayoutEngine, nodes: &mut [Node], i: usize) {
        let mut moved_roots = Vec::new();
        self.apply_span_y(taffy, nodes, i, &mut moved_roots);
        if !moved_roots.is_empty() {
            self.re_resolve_moved_overlays(taffy, nodes, &moved_roots);
        }
    }

}
