//! Places anchored overlays during layout and constrains them to their boundary.

use super::{
    Align, Anchor, HashMap, LayoutEngine, MIN_ZOOM, MRect, Measurement, Node, NodeId, ScrollState,
    Side, Virtuals, anchor_bounds, anchor_bounds_zoomed, anchor_index, boundary_index, in_subtree,
    inherited_zoom, sticky, types, zoomed_gap, zoomed_rect,
};
use crate::el::{Flow, Pin};
use crate::runtime::memo_reuse::ReusedSpan;

#[cfg(not(feature = "baseline-taffy"))]
#[inline(always)]
fn boxes_clean_since_apply(taffy: &LayoutEngine) -> bool {
    taffy.boxes_clean_since_apply()
}

#[cfg(feature = "baseline-taffy")]
#[inline(always)]
fn boxes_clean_since_apply(_taffy: &LayoutEngine) -> bool {
    false
}

#[cfg(not(feature = "baseline-taffy"))]
#[inline(always)]
fn is_box_written(taffy: &LayoutEngine, slot: rune_taffy::SlotId) -> bool {
    taffy.is_box_written(slot)
}

#[cfg(feature = "baseline-taffy")]
#[inline(always)]
fn is_box_written(_taffy: &LayoutEngine, _slot: rune_taffy::SlotId) -> bool {
    true
}

/// Summary collected during [`Measurement::place_with_reused_for_solve`] so `solve_inner` skips
/// empty `fit_anchored` scans and clean moved `ReusedSpan` text loops in O(1).
pub(in crate::runtime) struct PlaceSummary {
    pub(in crate::runtime) has_above_fit: bool,
    pub(in crate::runtime) clean_text_spans: Vec<(usize, usize)>,
}

#[inline(always)]
fn node_text_clean_for_skip(n: &Node, text_epoch: u64, scale_bits: u32) -> bool {
    if n.deferred_offscreen() { return true; }
    let Some(tn) = n.cold.text_ref() else { return true };
    let spec = &tn.spec;
    let Some(layout) = tn.layout.as_ref() else { return false };
    !matches!(layout, crate::text::TextLayout::Paragraphs(p) if p.waiting())
        && tn.epoch == text_epoch && !n.is_secure() && !n.in_secure()
        && n.input.is_none() && !spec.redacted && spec.cold.live.is_none()
        && spec.cold.advance_in.is_none() && spec.shape().is_some_and(|(sb, _)| sb == scale_bits)
}

#[inline]
fn rect_bits_eq(a: MRect, b: MRect) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.w.to_bits() == b.w.to_bits()
        && a.h.to_bits() == b.h.to_bits()
}

/// Where an anchored overlay of `size` goes next to `t` (x0, y0, x1, y1) inside `bounds`
/// (x0, y0, x1, y1), flipped to the opposite side and alignment when it doesn't fit, then kept
/// `a.margin` points (default 8) inside `bounds`. Returns `(x, y, resolved_side, resolved_align)`.
pub(crate) fn anchor_position(a: &Anchor, t: [f32; 4], size: (f32, f32), bounds: [f32; 4]) -> (f32, f32, Side, Align) {
    debug_assert!(t.iter().all(|v| v.is_finite()), "anchor_position called with non-finite target {t:?}");
    debug_assert!(bounds.iter().all(|v| v.is_finite()), "anchor_position called with non-finite bounds {bounds:?}");
    if a.backdrop {
        return (bounds[0], bounds[1], a.side, a.align);
    }
    let (w, h) = size;
    let margin = a.effective_margin();
    let mx = margin.min((bounds[2] - bounds[0]).max(0.0) * 0.5);
    let my = margin.min((bounds[3] - bounds[1]).max(0.0) * 0.5);
    let (left_min, top_min) = (bounds[0] + mx, bounds[1] + my);
    let (right_max, bottom_max) = (bounds[2] - mx, bounds[3] - my);
    let along = |lo: f32, hi: f32, len: f32| match a.align {
        Align::Start => lo,
        Align::Center => (lo + hi - len) * 0.5,
        Align::End => hi - len,
    };
    let (mut side, mut align) = (a.side, a.align);
    let (mut x, mut y) = match a.side {
        Side::Top => (along(t[0], t[2], w), t[1] - h - a.gap),
        Side::Bottom => (along(t[0], t[2], w), t[3] + a.gap),
        Side::Left => (t[0] - w - a.gap, along(t[1], t[3], h)),
        Side::Right => (t[2] + a.gap, along(t[1], t[3], h)),
    };
    // Flip the side when the other one fits (Floating UI's `flip`).
    match a.side {
        Side::Bottom if y + h > bottom_max && t[1] - h - a.gap >= top_min => {
            y = t[1] - h - a.gap;
            side = Side::Top;
        }
        Side::Top if y < top_min && t[3] + a.gap + h <= bottom_max => {
            y = t[3] + a.gap;
            side = Side::Bottom;
        }
        Side::Right if x + w > right_max && t[0] - w - a.gap >= left_min => {
            x = t[0] - w - a.gap;
            side = Side::Left;
        }
        Side::Left if x < left_min && t[2] + a.gap + w <= right_max => {
            x = t[2] + a.gap;
            side = Side::Right;
        }
        _ => {}
    }
    // Flip the alignment when it overflows and the other end fits, then shift along the side.
    let vertical = matches!(a.side, Side::Top | Side::Bottom);
    let (pos, lo, hi, len, b_lo, b_hi) = if vertical {
        (&mut x, t[0], t[2], w, left_min, right_max)
    } else {
        (&mut y, t[1], t[3], h, top_min, bottom_max)
    };
    match a.align {
        Align::End if *pos < b_lo && lo + len <= b_hi => {
            *pos = lo;
            align = Align::Start;
        }
        Align::Start if *pos + len > b_hi && hi - len >= b_lo => {
            *pos = hi - len;
            align = Align::End;
        }
        _ => {}
    }
    *pos = pos.clamp(b_lo, (b_hi - len).max(b_lo));
    // Along the main axis only keep the start edge inside; a long list may run off the far end
    // (`El::anchored_fit` bounds it instead).
    if vertical { y = y.max(top_min) } else { x = x.max(left_min) }
    if a.round {
        // `Math.round`: halves go up.
        return ((x + 0.5).floor(), (y + 0.5).floor(), side, align);
    }
    (x, y, side, align)
}

/// Computes the usable window bounds `[x0, y0, x1, y1]` in view points for non-backdrop anchored
/// overlays, inset by `safe_area` (`[top, right, bottom, left]`) and any active `keyboard_inset`
/// or `visible` viewport band (using `safe_area[2].max(keyboard_inset)` so bottom safe-area and
/// keyboard occlusion never double-subtract).
///
/// When `safe_area == [0.0; 4]`, `keyboard_inset == 0.0`, and `visible` matches `window_size`,
/// returns `[0.0, 0.0, vp.0, vp.1]` unchanged.
pub(super) fn inset_window_bounds(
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
pub(in crate::runtime) fn resolved_placement(
    nodes: &[Node],
    tables: &types::NodeTables,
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
    let win = if a.backdrop { [0.0, 0.0, vp.0, vp.1] } else { inset_win };
    let target = if a.rect.is_some() {
        a.explicit_target()?
    } else {
        sticky::anchored_target(nodes, tables, scrolls, virtuals, j?, vp, inset_win)
    };
    let k = if j.is_some() {
        inherited_zoom(nodes, i, &|m: &Node| m.static_scale).max(MIN_ZOOM)
    } else {
        1.0
    };
    let Some(j) = j.filter(|_| (k - 1.0).abs() > 1e-5) else {
        let bounds = if a.rect.is_some() {
            anchor_bounds_zoomed(nodes, tables, scrolls, virtuals, b, vp, win)
        } else {
            anchor_bounds(nodes, tables, scrolls, virtuals, b, vp, win)
        };
        let (_, _, side, align) = anchor_position(a, target, size, bounds);
        return Some((side, align));
    };
    let target = zoomed_rect(nodes, tables, scrolls, virtuals, j, target, vp, inset_win);
    let bounds = anchor_bounds_zoomed(nodes, tables, scrolls, virtuals, b, vp, win);
    let zoomed = zoomed_gap(a, k);
    let (_, _, side, align) = anchor_position(&zoomed, target, (size.0 * k, size.1 * k), bounds);
    Some((side, align))
}

impl Measurement<'_> {
    pub(super) fn anchor_window_bounds(&self, backdrop: bool) -> [f32; 4] {
        if backdrop {
            return [0.0, 0.0, self.viewport.0, self.viewport.1];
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
    pub(in crate::runtime) fn place(&mut self, taffy: &LayoutEngine, nodes: &mut [Node]) {
        let _ = self.place_with_reused_inner(taffy, nodes, &[], None);
    }

    /// Places every node from `taffy`'s layout, skipping `taffy.box_layout` and
    /// `tables.set_node_inset` on unchanged `same_path` [`ReusedSpan`] interiors/siblings whose
    /// geometry/inset is bit-identical, and reporting `above.fit` presence and clean text spans.
    pub(in crate::runtime) fn place_with_reused_for_solve(&mut self, taffy: &LayoutEngine, nodes: &mut [Node], reused: &[ReusedSpan], text_epoch: u64, scale_bits: u32) -> PlaceSummary {
        self.place_with_reused_inner(taffy, nodes, reused, Some((text_epoch, scale_bits)))
    }

    fn place_with_reused_inner(&mut self, taffy: &LayoutEngine, nodes: &mut [Node], reused: &[ReusedSpan], text_check: Option<(u64, u32)>) -> PlaceSummary {
        let reuse_index = {
            let (node_index, old_nodes, path_ids, next_id) = (&*self.node_index, &*self.nodes, &mut *self.path_ids, &mut *self.next_id);
            node_index.reuse_if_same_ids(old_nodes, nodes, reused, |path| {
                if let Some(&id) = path_ids.get(path) { return id; }
                let id = NodeId(*next_id);
                *next_id += 1;
                path_ids.insert(types::NodePath::from(path), id);
                id
            })
        };
        if text_check.is_none() { self.node_index.clear_solve_meta(); }
        if !reuse_index { self.node_index.rebuild(nodes.len()); }
        let mut has_above_fit = false;
        let mut clean_text_spans = Vec::new();
        let mut deferred = Vec::new();
        let mut span_y = Vec::new();
        let mut span_idx = 0usize;
        let mut i = 0usize;
        while i < nodes.len() {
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
                nodes[i].local = MRect::new(0.0, 0.0, 0.0, 0.0);
                let (px, py) = nodes[i]
                    .parent()
                    .map_or((0.0, 0.0), |p| (nodes[p].target[0], nodes[p].target[1]));
                nodes[i].target = [px, py, px, py];
                nodes[i].clear_inset();
                i += 1;
                continue;
            }
            let mut l = taffy.box_layout(nodes[i].taffy);
            // Right to left: laid out left to right, then mirrored inside the parent (`El::dir`).
            if let Some(p) = nodes[i].parent().filter(|&p| nodes[p].flow() == Flow::Rtl && nodes[i].pin() == Pin::Flowing) {
                l.x = nodes[p].local.w - l.x - l.w;
            }
            if nodes[i].flow() == Flow::Rtl {
                l.inset.swap(0, 2);
            }
            nodes[i].local = MRect::new(l.x, l.y, l.w, l.h);
            let (px, py) = nodes[i].parent().map_or((0.0, 0.0), |p| (nodes[p].target[0], nodes[p].target[1]));
            let mut x = px + l.x;
            let mut y = py + l.y;
            let mut resolved = true;
            if let Some(a) = &nodes[i].above {
                has_above_fit |= a.fit;
                if a.rect.is_some() {
                    if let Some(target) = a.explicit_target() {
                        let b = boundary_index(nodes, i);
                        if b.is_none_or(|b| b < i) && deferred.is_empty() {
                            let inset_win = self.anchor_window_bounds(false);
                            let win = if a.backdrop { [0.0, 0.0, self.viewport.0, self.viewport.1] } else { inset_win };
                            let bounds = anchor_bounds_zoomed(nodes, self.tables, self.scrolls, self.virtuals, b, self.viewport, win);
                            let (ax, ay, side, align) = anchor_position(a, target, (l.w, l.h), bounds);
                            (x, y) = (ax, ay);
                            nodes[i].local.x = x - px;
                            nodes[i].local.y = y - py;
                            nodes[i].cold_mut().rare_mut().resolved_anchor = Some((side, align));
                        } else {
                            deferred.push((i, None, b));
                        }
                    } else {
                        // Never leave an invalid explicit-rect overlay at (0, 0) of the window.
                        nodes[i].local.x = 0.0;
                        nodes[i].local.y = 0.0;
                        if let Some(rare) = nodes[i].cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
                            && rare.resolved_anchor.is_some()
                        {
                            rare.resolved_anchor = None;
                        }
                        resolved = false;
                    }
                } else if let Some(j) = anchor_index(nodes, i, a) {
                    let b = boundary_index(nodes, i);
                    if j < i && b.is_none_or(|b| b < i) && deferred.is_empty() {
                        // Anchors inside scroll viewports sit where they are scrolled (and stuck) to.
                        let inset_win = self.anchor_window_bounds(false);
                        let win = if a.backdrop { [0.0, 0.0, self.viewport.0, self.viewport.1] } else { inset_win };
                        let target = sticky::anchored_target(nodes, self.tables, self.scrolls, self.virtuals, j, self.viewport, inset_win);
                        let bounds = anchor_bounds(nodes, self.tables, self.scrolls, self.virtuals, b, self.viewport, win);
                        let (ax, ay, mut side, mut align) = anchor_position(a, target, (l.w, l.h), bounds);
                        let k = inherited_zoom(nodes, i, &|m: &Node| m.static_scale).max(MIN_ZOOM);
                        if (k - 1.0).abs() > 1e-5 {
                            let zt = zoomed_rect(nodes, self.tables, self.scrolls, self.virtuals, j, target, self.viewport, inset_win);
                            let zb = anchor_bounds_zoomed(nodes, self.tables, self.scrolls, self.virtuals, b, self.viewport, win);
                            let za = zoomed_gap(a, k);
                            (_, _, side, align) = anchor_position(&za, zt, (l.w * k, l.h * k), zb);
                        }
                        (x, y) = (ax, ay);
                        nodes[i].local.x = x - px;
                        nodes[i].local.y = y - py;
                        nodes[i].cold_mut().rare_mut().resolved_anchor = Some((side, align));
                    } else {
                        deferred.push((i, Some(j), b));
                    }
                } else {
                    // Never leave an unresolved anchored overlay at (0, 0) of the window.
                    nodes[i].local.x = 0.0;
                    nodes[i].local.y = 0.0;
                    if let Some(rare) = nodes[i].cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
                        && rare.resolved_anchor.is_some()
                    {
                        rare.resolved_anchor = None;
                    }
                    resolved = false;
                }
            }
            nodes[i].target = if resolved { [x, y, x + l.w, y + l.h] } else { [0.0; 4] };
            self.tables.set_node_inset(&mut nodes[i], l.inset);
            if nodes[i].cold.get().is_some_and(|c| c.span_y_of.is_some()) {
                span_y.push(i);
            }

            while span_idx < reused.len() && reused[span_idx].new_start < i {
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
                && boxes_clean_since_apply(taffy)
                && nodes[i].above.is_none()
                && nodes[i].flow() != Flow::Rtl
                && nodes[i].local.w > 0.0
                && nodes[i].local.h > 0.0
                && !nodes[i]
                    .text_spec()
                    .is_some_and(crate::runtime::commit::text_layout::needs_inline_placement)
                && {
                    let r_old = &self.nodes[span.old_start];
                    nodes[i].id == r_old.id
                        && nodes[i].taffy == r_old.taffy
                        && rect_bits_eq(nodes[i].local, r_old.local)
                        && nodes[i].target.map(f32::to_bits) == r_old.target.map(f32::to_bits)
                        && nodes[i].same_inset_bits(r_old)
                }
            {
                let (span_root, span_parent, r_old_parent) = (i, nodes[i].parent(), self.nodes[span.old_start].parent());
                let sibling_parent_ok = span_parent.is_some_and(|p| {
                    nodes[p].flow() != Flow::Rtl && r_old_parent.and_then(|op| self.nodes.get(op)).is_some_and(|old_p| {
                        old_p.id == nodes[p].id && old_p.flow() != Flow::Rtl
                            && old_p.target[0].to_bits() == nodes[p].target[0].to_bits()
                            && old_p.target[1].to_bits() == nodes[p].target[1].to_bits()
                    })
                });
                let track_text = span.moved.then_some(text_check).flatten();
                let root_text_clean = track_text.is_some_and(|(te, sb)| node_text_clean_for_skip(&nodes[span_root], te, sb));
                let mut interior_text_clean = track_text.is_some();
                let mut k = 1usize;
                while k < span.len {
                    let (ni, oi) = (span_root + k, span.old_start + k);
                    let (old, n) = (&self.nodes[oi], &nodes[ni]);
                    let is_sibling = sibling_parent_ok && n.parent() == span_parent && old.parent() == r_old_parent;
                    let parent_ok = n.parent().is_some_and(|p| p >= span_root && p < ni) || is_sibling;
                    let deferred_now = n.deferred_offscreen();
                    let can_copy = n.id != NodeId(0) && deferred_now == old.deferred_offscreen()
                        && n.id == old.id && n.taffy == old.taffy && n.flow() != Flow::Rtl && parent_ok
                        && !n.text_spec().is_some_and(crate::runtime::commit::text_layout::needs_inline_placement)
                        && n.cold.get().and_then(|c| c.rare.get()).is_none_or(|r| r.above.is_none() && r.span_y_of.is_none());
                    if !can_copy { break; }
                    if !deferred_now && is_box_written(taffy, n.taffy) {
                        if !is_sibling { break; }
                        let l = taffy.box_layout(n.taffy);
                        let p = span_parent.expect("is_sibling implies Some(span_parent)");
                        let (px, py) = (nodes[p].target[0], nodes[p].target[1]);
                        let target = [px + l.x, py + l.y, px + l.x + l.w, py + l.y + l.h];
                        if !rect_bits_eq(MRect::new(l.x, l.y, l.w, l.h), old.local)
                            || target.map(f32::to_bits) != old.target.map(f32::to_bits)
                            || l.inset.map(f32::to_bits) != self.tables.node_inset(old).map(f32::to_bits)
                        {
                            break;
                        }
                    }
                    if interior_text_clean && let Some((te, sb)) = track_text && !node_text_clean_for_skip(n, te, sb) {
                        interior_text_clean = false;
                    }
                    let id = n.id;
                    debug_assert_eq!(self.path_ids.get(n.path.as_str()).copied(), Some(id));
                    if deferred_now {
                        let (px, py) = nodes[ni]
                            .parent()
                            .map_or((0.0, 0.0), |p| (nodes[p].target[0], nodes[p].target[1]));
                        nodes[ni].local = MRect::new(0.0, 0.0, 0.0, 0.0);
                        nodes[ni].target = [px, py, px, py];
                        nodes[ni].clear_inset();
                    } else {
                        nodes[ni].local = old.local;
                        nodes[ni].target = old.target;
                        nodes[ni].copy_inset_from(old);
                    }
                    if !reuse_index {
                        self.node_index.insert(id, ni);
                    }
                    #[cfg(debug_assertions)]
                    if deferred_now {
                        let p = nodes[ni].parent().unwrap();
                        let (px, py) = (nodes[p].target[0], nodes[p].target[1]);
                        debug_assert!(rect_bits_eq(nodes[ni].local, MRect::new(0.0, 0.0, 0.0, 0.0)));
                        debug_assert_eq!(nodes[ni].target.map(f32::to_bits), [px, py, px, py].map(f32::to_bits));
                        debug_assert_eq!(self.tables.node_inset(&nodes[ni]).map(f32::to_bits), [0.0f32; 4].map(f32::to_bits));
                    } else {
                        let expected = taffy.box_layout(nodes[ni].taffy);
                        debug_assert!(
                            rect_bits_eq(nodes[ni].local, MRect::new(expected.x, expected.y, expected.w, expected.h)),
                            "reused span interior local mismatch at node {ni}"
                        );
                        let p = nodes[ni].parent().unwrap();
                        let (ex, ey) = (nodes[p].target[0] + expected.x, nodes[p].target[1] + expected.y);
                        debug_assert_eq!(
                            nodes[ni].target.map(f32::to_bits),
                            [ex, ey, ex + expected.w, ey + expected.h].map(f32::to_bits),
                            "reused span interior target mismatch at node {ni}"
                        );
                        debug_assert_eq!(
                            self.tables.node_inset(&nodes[ni]).map(f32::to_bits),
                            expected.inset.map(f32::to_bits),
                            "reused span interior inset mismatch at node {ni}"
                        );
                    }
                    k += 1;
                }
                if interior_text_clean && k > 1 {
                    let start = if root_text_clean { span_root } else { span_root + 1 };
                    clean_text_spans.push((start, span_root + k));
                }
                i = span_root + k;
                span_idx += 1;
                continue;
            }
            i += 1;
        }
        if !deferred.is_empty() {
            self.place_deferred(nodes, &mut deferred);
        }
        for i in span_y {
            self.place_span_y(nodes, i);
        }
        PlaceSummary {
            has_above_fit,
            clean_text_spans,
        }
    }

    fn place_span_y(&self, nodes: &mut [Node], i: usize) {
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
        let py = nodes[parent].target[1];
        let y0 = nodes[j].target[1];
        let h = (nodes[j].target[3] - y0).max(0.0);
        let dy = y0 - nodes[i].target[1];
        nodes[i].local.y = y0 - py;
        nodes[i].local.h = h;
        nodes[i].target[1] = y0;
        nodes[i].target[3] = y0 + h;
        if dy != 0.0 {
            let mut k = i + 1;
            while k < nodes.len() && nodes[k].parent().is_some_and(|p| p >= i) {
                nodes[k].target[1] += dy;
                nodes[k].target[3] += dy;
                k += 1;
            }
        }
    }

    /// Places anchored overlays whose anchor or boundary appeared later in `nodes` (or inside
    /// another deferred overlay), then updates their descendants' target rects to match. Cyclic
    /// overlays that never resolve are suppressed at `[0.0; 4]`.
    fn place_deferred(&self, nodes: &mut [Node], deferred: &mut Vec<(usize, Option<usize>, Option<usize>)>) {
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
                let win = if a.backdrop { [0.0, 0.0, self.viewport.0, self.viewport.1] } else { inset_win };
                let Some(target) = (match j {
                    Some(j) => Some(sticky::anchored_target(nodes, self.tables, self.scrolls, self.virtuals, j, self.viewport, inset_win)),
                    None => a.explicit_target(),
                }) else {
                    nodes[i].local.x = 0.0;
                    nodes[i].local.y = 0.0;
                    nodes[i].target = [0.0; 4];
                    if let Some(rare) = nodes[i].cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
                        && rare.resolved_anchor.is_some()
                    {
                        rare.resolved_anchor = None;
                    }
                    progressed = true;
                    continue;
                };
                let bounds = if j.is_none() {
                    anchor_bounds_zoomed(nodes, self.tables, self.scrolls, self.virtuals, b, self.viewport, win)
                } else {
                    anchor_bounds(nodes, self.tables, self.scrolls, self.virtuals, b, self.viewport, win)
                };
                let (w, h) = (nodes[i].local.w, nodes[i].local.h);
                let (x, y, mut side, mut align) = anchor_position(&a, target, (w, h), bounds);
                if let Some(j) = j {
                    let k = inherited_zoom(nodes, i, &|m: &Node| m.static_scale).max(MIN_ZOOM);
                    if (k - 1.0).abs() > 1e-5 {
                        let zt = zoomed_rect(nodes, self.tables, self.scrolls, self.virtuals, j, target, self.viewport, inset_win);
                        let zb = anchor_bounds_zoomed(nodes, self.tables, self.scrolls, self.virtuals, b, self.viewport, win);
                        let za = zoomed_gap(&a, k);
                        (_, _, side, align) = anchor_position(&za, zt, (w * k, h * k), zb);
                    }
                }
                let (px, py) = nodes[i].parent().map_or((0.0, 0.0), |p| (nodes[p].target[0], nodes[p].target[1]));
                nodes[i].local.x = x - px;
                nodes[i].local.y = y - py;
                nodes[i].target = [x, y, x + w, y + h];
                nodes[i].cold_mut().rare_mut().resolved_anchor = Some((side, align));
                for c in i + 1..nodes.len() {
                    let Some(p) = nodes[c].parent() else { break };
                    if p < i { break; }
                    if nodes[c].above.is_some() { continue; }
                    let (cpx, cpy) = (nodes[p].target[0], nodes[p].target[1]);
                    let cx = cpx + nodes[c].local.x;
                    let cy = cpy + nodes[c].local.y;
                    nodes[c].target = [cx, cy, cx + nodes[c].local.w, cy + nodes[c].local.h];
                }
                progressed = true;
            }
            if !progressed {
                for (i, _, _) in next {
                    nodes[i].local.x = 0.0;
                    nodes[i].local.y = 0.0;
                    nodes[i].target = [0.0; 4];
                    if let Some(rare) = nodes[i].cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
                        && rare.resolved_anchor.is_some()
                    {
                        rare.resolved_anchor = None;
                    }
                }
                break;
            }
            remaining = next;
        }
    }
}
