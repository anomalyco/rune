//! Fits `El::anchored_fit` / `El::anchored_rect_fit` overlays inside their bounds and verifies
//! exterior overlay invariance during `LayoutBoundary` remounts.

use super::layout::{anchor_position_finite, present_anchor_index, present_boundary_index};
use super::{
    Anchor, CompactStyle, LayoutEngine, Measurement, Node, Side, anchor_bounds_tree,
    anchor_bounds_zoomed_tree, anchor_position, clean_viewport_bounds, inherited_zoom_tree, length,
    rect_all_finite, sanitize_gap, sanitize_zoom, sticky, types, zoomed_gap, zoomed_rect_tree,
};

/// The longest an `anchored_fit` overlay `len` long may be next to `t` inside `bounds`, or `None`
/// when it fits on its side or the other one as it is. The bound is the larger room (its own
/// side's on a tie), a little short of it so [`anchor_position`] puts the bounded overlay on
/// that side.
#[doc(hidden)] pub fn fit_bound(a: &Anchor, t: [f32; 4], len: f32, bounds: [f32; 4]) -> Option<f32> {
    if !rect_all_finite(t) || !rect_all_finite(bounds) || len.is_nan() {
        return None;
    }
    let margin = a.effective_margin();
    let gap = sanitize_gap(a.gap);
    let (before, after) = match a.side {
        Side::Top | Side::Bottom => (t[1] - gap - (bounds[1] + margin), bounds[3] - margin - (t[3] + gap)),
        Side::Left | Side::Right => (t[0] - gap - (bounds[0] + margin), bounds[2] - margin - (t[2] + gap)),
    };
    let (own, other) = if matches!(a.side, Side::Top | Side::Left) { (before, after) } else { (after, before) };
    if own.is_nan() || len <= own || (a.flip && (other.is_nan() || len <= other)) {
        return None;
    }
    let room = if a.flip { own.max(other) } else { own };
    let bound = (room - 0.5).floor().max(0.0);
    (bound.is_finite() && len > bound).then_some(bound)
}

/// The longest an `anchored_fit` overlay `cross_len` long may be along the cross axis inside
/// `bounds`, or `None` when it already fits with the anchor's margin on both ends.
#[doc(hidden)] pub fn cross_fit_bound(a: &Anchor, cross_len: f32, bounds: [f32; 4]) -> Option<f32> {
    if !rect_all_finite(bounds) || cross_len.is_nan() {
        return None;
    }
    let margin = a.effective_margin();
    let room = match a.side {
        Side::Top | Side::Bottom => bounds[2] - bounds[0] - 2.0 * margin,
        Side::Left | Side::Right => bounds[3] - bounds[1] - 2.0 * margin,
    };
    if room.is_nan() {
        return None;
    }
    let room = room.max(0.0);
    if !room.is_finite() || cross_len <= room {
        return None;
    }
    let bound = room.floor().max(0.0);
    (cross_len > bound).then_some(bound)
}

/// Converts a window-space fit ceiling `bound` back into unzoomed layout points at zoom `k`,
/// stepping down by one ULP when division rounds up so `q * k <= bound` holds on later checks.
#[inline]
#[doc(hidden)] pub fn unzoom_fit_bound(bound: f32, k: f32) -> Option<f32> {
    if !bound.is_finite() || !k.is_finite() || k <= 0.0 {
        return None;
    }
    let mut q = bound / k;
    if !q.is_finite() {
        return None;
    }
    if q <= 0.0 {
        return Some(0.0);
    }
    if q * k > bound {
        q = q.next_down().max(0.0);
    }
    Some(q)
}

/// Clamps `style`'s width ceiling to `max_w`, lowering any definite `min_width` above `max_w` so
/// CSS/Taffy min-over-max precedence does not let a floored surface escape its bounds.
fn clamp_max_width(style: &mut rune_layout::CompactStyle, max_w: f32) {
    style.set_max_width(length(max_w));
    if style.min_size().width.resolve_to_option(None).is_some_and(|min_w| min_w > max_w) {
        style.set_min_width(length(max_w));
    }
}

/// Clamps `style`'s height ceiling to `max_h`, lowering any definite `min_height` above `max_h` so
/// CSS/Taffy min-over-max precedence does not let a floored surface escape its bounds.
fn clamp_max_height(style: &mut rune_layout::CompactStyle, max_h: f32) {
    style.set_max_height(length(max_h));
    if style.min_size().height.resolve_to_option(None).is_some_and(|min_h| min_h > max_h) {
        style.set_min_height(length(max_h));
    }
}

fn is_suppressed_with(n: &Node, lx: f32, ly: f32, target: [f32; 4]) -> bool {
    lx.to_bits() == 0.0_f32.to_bits()
        && ly.to_bits() == 0.0_f32.to_bits()
        && target.map(f32::to_bits) == [0.0_f32.to_bits(); 4]
        && n.cold
            .get()
            .and_then(|c| c.rare.get())
            .is_none_or(|r| r.resolved_anchor.is_none())
}

#[doc(hidden)] pub fn is_suppressed(i: usize, nodes: &[Node], geom: types::NodeGeom<'_>) -> bool {
    let n = &nodes[i];
    let l = geom.local_of(nodes, n);
    is_suppressed_with(n, l.x, l.y, geom.target(nodes, i))
}

/// `TreeState` counterpart of [`is_suppressed`].
#[doc(hidden)] pub fn is_suppressed_tree(i: usize, tree: &types::TreeState, geom: types::NodeGeom<'_>) -> bool {
    let n = tree.node(i);
    let l = geom.local_with_parent(n, n.parent().and_then(|p| tree.get_node(p)));
    is_suppressed_with(n, l.x, l.y, geom.target_of(n, geom.origin(i)))
}

impl Measurement<'_> {
    /// Bounds each placed `anchored_fit` / `anchored_rect_fit` overlay that overflows its bounds
    /// on the main axis (neither side of its anchor fits) or the cross axis (wider/taller than the
    /// bounds minus margins), through its style. Records each clamped node's slot and unclamped
    /// style in `saved` so a later `Relayout` can restore it before re-fitting. True when any
    /// changed.
    #[doc(hidden)] pub fn fit_anchored(&self, taffy: &mut LayoutEngine, saved: &mut Vec<(usize, CompactStyle)>) -> bool {
        let tree: &types::TreeState = &self.tree;
        let mut changed = false;
        for (i, n) in tree.walk_present_nodes() {
            let Some(a) = n.above.as_ref().filter(|a| a.fit) else { continue };
            let inset_win = self.anchor_window_bounds(false);
            let win = if a.backdrop { clean_viewport_bounds(self.viewport) } else { inset_win };
            let (target, k) = if a.rect.is_some() {
                let Some(t) = a.explicit_target() else { continue };
                (t, 1.0)
            } else {
                let Some(j) = present_anchor_index(tree, i, a) else { continue };
                let geom = self.curr_geom(taffy);
                let raw = sticky::anchored_target_tree(tree, geom, self.scrolls, self.virtuals, j, self.viewport, inset_win);
                // It draws `k` times its layout size beside where the anchor draws.
                let k = sanitize_zoom(inherited_zoom_tree(tree, i, &|m: &Node| m.static_scale));
                let target = if k == 1.0 {
                    raw
                } else {
                    zoomed_rect_tree(tree, geom, self.scrolls, self.virtuals, j, raw, self.viewport, inset_win)
                };
                (target, k)
            };
            if !rect_all_finite(target) { continue; }
            let b = present_boundary_index(tree, i);
            let geom = self.curr_geom(taffy);
            let bounds = anchor_bounds_zoomed_tree(tree, geom, self.scrolls, self.virtuals, b, self.viewport, win);
            if !rect_all_finite(bounds) { continue; }
            let zoomed;
            let a = if k == 1.0 && a.gap.is_finite() { a } else { zoomed = zoomed_gap(a, k); &zoomed };
            let vertical = matches!(a.side, Side::Top | Side::Bottom);
            let (nw, nh) = geom.size(n);
            let (main_len, cross_len) = if vertical { (nh, nw) } else { (nw, nh) };
            if !main_len.is_finite() || !cross_len.is_finite() { continue; }
            let main_bound = fit_bound(a, target, main_len * k, bounds)
                .and_then(|bound| unzoom_fit_bound(bound, k));
            let cross_bound = cross_fit_bound(a, cross_len * k, bounds)
                .and_then(|bound| unzoom_fit_bound(bound, k));
            if main_bound.is_none() && cross_bound.is_none() { continue; }
            let orig = taffy.style(n.taffy);
            let mut style = orig.clone();
            if let Some(bound) = main_bound {
                if vertical {
                    clamp_max_height(&mut style, bound);
                } else {
                    clamp_max_width(&mut style, bound);
                }
            }
            if let Some(bound) = cross_bound {
                if vertical {
                    clamp_max_width(&mut style, bound);
                } else {
                    clamp_max_height(&mut style, bound);
                }
            }
            if style == *orig { continue; }
            saved.push((i, orig.clone()));
            taffy.set_style_and_mark_ancestors(
                n.taffy,
                style,
                std::iter::successors(
                    n.parent().filter(|&p| tree.is_alive(p)),
                    |&p| tree.parent_of(p).filter(|&pp| tree.is_alive(pp)),
                )
                .map(|p| tree.node(p).taffy),
            );
            changed = true;
        }
        changed
    }

    /// Whether anchored overlay `i`'s current `local` / `target` / `resolved_anchor` match what
    /// `place` would compute from `self.tree`, and (when `a.fit` is set) `fit_anchored` would not
    /// clamp `i` further. Used by `LayoutBoundary` remounts to prove an exterior overlay is
    /// invariant without re-running full-root `place` / `fit_anchored`.
    #[doc(hidden)] pub fn above_placement_and_fit_unchanged(
        &self,
        geom: types::NodeGeom<'_>,
        i: usize,
        a: &Anchor,
        j: Option<usize>,
        b: Option<usize>,
    ) -> bool {
        let tree: &types::TreeState = &self.tree;
        let n = tree.node(i);
        let inset_win = self.anchor_window_bounds(false);
        let win = if a.backdrop {
            clean_viewport_bounds(self.viewport)
        } else {
            inset_win
        };
        let (target, key_j) = if a.rect.is_some() {
            let Some(t) = a.explicit_target() else {
                return is_suppressed_tree(i, tree, geom);
            };
            (t, None)
        } else {
            let Some(j) = j else {
                return is_suppressed_tree(i, tree, geom);
            };
            let t = sticky::anchored_target_tree(
                tree,
                geom,
                self.scrolls,
                self.virtuals,
                j,
                self.viewport,
                inset_win,
            );
            (t, Some(j))
        };
        let bounds = if key_j.is_none() {
            anchor_bounds_zoomed_tree(
                tree,
                geom,
                self.scrolls,
                self.virtuals,
                b,
                self.viewport,
                win,
            )
        } else {
            anchor_bounds_tree(
                tree,
                geom,
                self.scrolls,
                self.virtuals,
                b,
                self.viewport,
                win,
            )
        };
        let nl = geom.local_tree(tree, i);
        let (w, h) = (nl.w, nl.h);
        if !rect_all_finite(target) || !rect_all_finite(bounds) || !w.is_finite() || !h.is_finite() {
            return is_suppressed_tree(i, tree, geom);
        }
        let clean_a;
        let a_base = if a.gap.is_finite() {
            a
        } else {
            clean_a = zoomed_gap(a, 1.0);
            &clean_a
        };
        let Some((ax, ay, mut side, mut align)) =
            anchor_position_finite(a_base, target, (w, h), bounds)
        else {
            return is_suppressed_tree(i, tree, geom);
        };
        let k = if key_j.is_some() {
            sanitize_zoom(inherited_zoom_tree(tree, i, &|m: &Node| m.static_scale))
        } else {
            1.0
        };
        if let Some(j) = key_j && (k - 1.0).abs() > 1e-5 {
            let zt = zoomed_rect_tree(
                tree,
                geom,
                self.scrolls,
                self.virtuals,
                j,
                target,
                self.viewport,
                inset_win,
            );
            let zb = anchor_bounds_zoomed_tree(
                tree,
                geom,
                self.scrolls,
                self.virtuals,
                b,
                self.viewport,
                win,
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
        let [px, py] = n.parent().map_or([0.0, 0.0], |p| geom.origin(p));
        let lx = ax - px;
        let ly = ay - py;
        let expected_target = [ax, ay, ax + w, ay + h];
        if !lx.is_finite() || !ly.is_finite() || !rect_all_finite(expected_target) {
            return is_suppressed_tree(i, tree, geom);
        }
        let resolved_ok = nl.x.to_bits() == lx.to_bits()
            && nl.y.to_bits() == ly.to_bits()
            && geom.target_tree(tree, i).map(f32::to_bits) == expected_target.map(f32::to_bits)
            && n.cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.resolved_anchor)
                == Some((side, align));
        if !resolved_ok {
            return false;
        }
        if a.fit {
            let fit_target = match key_j {
                Some(j) if k != 1.0 => zoomed_rect_tree(
                    tree,
                    geom,
                    self.scrolls,
                    self.virtuals,
                    j,
                    target,
                    self.viewport,
                    inset_win,
                ),
                _ => target,
            };
            let fit_bounds = anchor_bounds_zoomed_tree(
                tree,
                geom,
                self.scrolls,
                self.virtuals,
                b,
                self.viewport,
                win,
            );
            if !rect_all_finite(fit_target) || !rect_all_finite(fit_bounds) {
                return true;
            }
            let zoomed;
            let fa = if k == 1.0 && a.gap.is_finite() {
                a
            } else {
                zoomed = zoomed_gap(a, k);
                &zoomed
            };
            let vertical = matches!(fa.side, Side::Top | Side::Bottom);
            let (main_len, cross_len) = if vertical { (h, w) } else { (w, h) };
            if fit_bound(fa, fit_target, main_len * k, fit_bounds)
                .is_some_and(|bound| unzoom_fit_bound(bound, k).is_some())
                || cross_fit_bound(fa, cross_len * k, fit_bounds)
                    .is_some_and(|bound| unzoom_fit_bound(bound, k).is_some())
            {
                return false;
            }
        }
        true
    }
}
