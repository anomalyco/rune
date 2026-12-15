//! Fits `El::anchored_fit` / `El::anchored_rect_fit` overlays inside their bounds and verifies
//! exterior overlay invariance during `LayoutBoundary` remounts.

use super::{
    Anchor, CompactStyle, LayoutEngine, MIN_ZOOM, Measurement, Node, Side, anchor_bounds,
    anchor_bounds_zoomed, anchor_index, anchor_position, boundary_index, inherited_zoom, length,
    sticky, zoomed_gap, zoomed_rect,
};

/// The longest an `anchored_fit` overlay `len` long may be next to `t` inside `bounds`, or `None`
/// when it fits on its side or the other one as it is. The bound is the larger room (its own
/// side's on a tie), a little short of it so [`anchor_position`] puts the bounded overlay on
/// that side.
pub(in crate::runtime) fn fit_bound(a: &Anchor, t: [f32; 4], len: f32, bounds: [f32; 4]) -> Option<f32> {
    let margin = a.effective_margin();
    let (before, after) = match a.side {
        Side::Top | Side::Bottom => (t[1] - a.gap - (bounds[1] + margin), bounds[3] - margin - (t[3] + a.gap)),
        Side::Left | Side::Right => (t[0] - a.gap - (bounds[0] + margin), bounds[2] - margin - (t[2] + a.gap)),
    };
    let (own, other) = if matches!(a.side, Side::Top | Side::Left) { (before, after) } else { (after, before) };
    if len <= own || len <= other {
        return None;
    }
    Some((own.max(other) - 0.5).floor().max(0.0))
}

/// The longest an `anchored_fit` overlay `cross_len` long may be along the cross axis inside
/// `bounds`, or `None` when it already fits with the anchor's margin on both ends.
pub(in crate::runtime) fn cross_fit_bound(a: &Anchor, cross_len: f32, bounds: [f32; 4]) -> Option<f32> {
    let margin = a.effective_margin();
    let room = match a.side {
        Side::Top | Side::Bottom => bounds[2] - bounds[0] - 2.0 * margin,
        Side::Left | Side::Right => bounds[3] - bounds[1] - 2.0 * margin,
    };
    let room = room.max(0.0);
    if cross_len <= room {
        return None;
    }
    Some(room.floor().max(0.0))
}

/// Clamps `style`'s width ceiling to `max_w`, lowering any definite `min_width` above `max_w` so
/// CSS/Taffy min-over-max precedence does not let a floored surface escape its bounds.
fn clamp_max_width(style: &mut rune_taffy::CompactStyle, max_w: f32) {
    use taffy::util::MaybeResolve;
    style.set_max_width(length(max_w));
    if style.min_size().width.maybe_resolve(None, |_, _| 0.0).is_some_and(|min_w| min_w > max_w) {
        style.set_min_width(length(max_w));
    }
}

/// Clamps `style`'s height ceiling to `max_h`, lowering any definite `min_height` above `max_h` so
/// CSS/Taffy min-over-max precedence does not let a floored surface escape its bounds.
fn clamp_max_height(style: &mut rune_taffy::CompactStyle, max_h: f32) {
    use taffy::util::MaybeResolve;
    style.set_max_height(length(max_h));
    if style.min_size().height.maybe_resolve(None, |_, _| 0.0).is_some_and(|min_h| min_h > max_h) {
        style.set_min_height(length(max_h));
    }
}

fn is_suppressed(n: &Node) -> bool {
    n.local.x.to_bits() == 0.0_f32.to_bits()
        && n.local.y.to_bits() == 0.0_f32.to_bits()
        && n.target.map(f32::to_bits) == [0.0_f32.to_bits(); 4]
        && n.cold
            .get()
            .and_then(|c| c.rare.get())
            .is_none_or(|r| r.resolved_anchor.is_none())
}

impl Measurement<'_> {
    /// Bounds each placed `anchored_fit` / `anchored_rect_fit` overlay that overflows its bounds
    /// on the main axis (neither side of its anchor fits) or the cross axis (wider/taller than the
    /// bounds minus margins), through its style. Records each clamped node's unclamped style in
    /// `saved` so a later `Relayout` can restore it before re-fitting. True when any changed.
    pub(in crate::runtime) fn fit_anchored(&self, taffy: &mut LayoutEngine, nodes: &[Node], saved: &mut Vec<(usize, CompactStyle)>) -> bool {
        let mut changed = false;
        for (i, n) in nodes.iter().enumerate() {
            let Some(a) = n.above.as_ref().filter(|a| a.fit) else { continue };
            let inset_win = self.anchor_window_bounds(false);
            let win = if a.backdrop { [0.0, 0.0, self.viewport.0, self.viewport.1] } else { inset_win };
            let (target, k) = if a.rect.is_some() {
                let Some(t) = a.explicit_target() else { continue };
                (t, 1.0)
            } else {
                let Some(j) = anchor_index(nodes, i, a) else { continue };
                let raw = sticky::anchored_target(nodes, self.tables, self.scrolls, self.virtuals, j, self.viewport, inset_win);
                // It draws `k` times its layout size beside where the anchor draws.
                let k = inherited_zoom(nodes, i, &|m: &Node| m.static_scale).max(MIN_ZOOM);
                let target = if k == 1.0 { raw } else { zoomed_rect(nodes, self.tables, self.scrolls, self.virtuals, j, raw, self.viewport, inset_win) };
                (target, k)
            };
            let b = boundary_index(nodes, i);
            let bounds = anchor_bounds_zoomed(nodes, self.tables, self.scrolls, self.virtuals, b, self.viewport, win);
            let zoomed;
            let a = if k == 1.0 { a } else { zoomed = zoomed_gap(a, k); &zoomed };
            let vertical = matches!(a.side, Side::Top | Side::Bottom);
            let (main_len, cross_len) = if vertical { (n.local.h, n.local.w) } else { (n.local.w, n.local.h) };
            let main_bound = fit_bound(a, target, main_len * k, bounds);
            let cross_bound = cross_fit_bound(a, cross_len * k, bounds);
            if main_bound.is_none() && cross_bound.is_none() { continue; }
            let mut style = taffy.style(n.taffy).clone();
            saved.push((i, style.clone()));
            if let Some(bound) = main_bound {
                if vertical {
                    clamp_max_height(&mut style, bound / k);
                } else {
                    clamp_max_width(&mut style, bound / k);
                }
            }
            if let Some(bound) = cross_bound {
                if vertical {
                    clamp_max_width(&mut style, bound / k);
                } else {
                    clamp_max_height(&mut style, bound / k);
                }
            }
            taffy.set_style_and_mark_ancestors(
                n.taffy,
                style,
                std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
            );
            changed = true;
        }
        changed
    }

    /// Whether anchored overlay `i`'s current `local` / `target` / `resolved_anchor` match what
    /// `place` would compute from `nodes`, and (when `a.fit` is set) `fit_anchored` would not
    /// clamp `i` further. Used by `LayoutBoundary` remounts to prove an exterior overlay is
    /// invariant without re-running full-root `place` / `fit_anchored`.
    pub(in crate::runtime) fn above_placement_and_fit_unchanged(
        &self,
        nodes: &[Node],
        i: usize,
        a: &Anchor,
        j: Option<usize>,
        b: Option<usize>,
    ) -> bool {
        let n = &nodes[i];
        let inset_win = self.anchor_window_bounds(false);
        let win = if a.backdrop {
            [0.0, 0.0, self.viewport.0, self.viewport.1]
        } else {
            inset_win
        };
        let (target, key_j) = if a.rect.is_some() {
            let Some(t) = a.explicit_target() else {
                return is_suppressed(n);
            };
            (t, None)
        } else {
            let Some(j) = j else {
                return is_suppressed(n);
            };
            let t = sticky::anchored_target(
                nodes,
                self.tables,
                self.scrolls,
                self.virtuals,
                j,
                self.viewport,
                inset_win,
            );
            (t, Some(j))
        };
        let bounds = if key_j.is_none() {
            anchor_bounds_zoomed(
                nodes,
                self.tables,
                self.scrolls,
                self.virtuals,
                b,
                self.viewport,
                win,
            )
        } else {
            anchor_bounds(
                nodes,
                self.tables,
                self.scrolls,
                self.virtuals,
                b,
                self.viewport,
                win,
            )
        };
        let (w, h) = (n.local.w, n.local.h);
        let (ax, ay, mut side, mut align) = anchor_position(a, target, (w, h), bounds);
        let k = if key_j.is_some() {
            inherited_zoom(nodes, i, &|m: &Node| m.static_scale).max(MIN_ZOOM)
        } else {
            1.0
        };
        if let Some(j) = key_j && (k - 1.0).abs() > 1e-5 {
            let zt = zoomed_rect(
                nodes,
                self.tables,
                self.scrolls,
                self.virtuals,
                j,
                target,
                self.viewport,
                inset_win,
            );
            let zb = anchor_bounds_zoomed(
                nodes,
                self.tables,
                self.scrolls,
                self.virtuals,
                b,
                self.viewport,
                win,
            );
            let za = zoomed_gap(a, k);
            (_, _, side, align) = anchor_position(&za, zt, (w * k, h * k), zb);
        }
        let (px, py) = n
            .parent()
            .map_or((0.0, 0.0), |p| (nodes[p].target[0], nodes[p].target[1]));
        let lx = ax - px;
        let ly = ay - py;
        let resolved_ok = n.local.x.to_bits() == lx.to_bits()
            && n.local.y.to_bits() == ly.to_bits()
            && n.target[0].to_bits() == ax.to_bits()
            && n.target[1].to_bits() == ay.to_bits()
            && n.target[2].to_bits() == (ax + w).to_bits()
            && n.target[3].to_bits() == (ay + h).to_bits()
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
                Some(j) if k != 1.0 => zoomed_rect(
                    nodes,
                    self.tables,
                    self.scrolls,
                    self.virtuals,
                    j,
                    target,
                    self.viewport,
                    inset_win,
                ),
                _ => target,
            };
            let fit_bounds = anchor_bounds_zoomed(
                nodes,
                self.tables,
                self.scrolls,
                self.virtuals,
                b,
                self.viewport,
                win,
            );
            let zoomed;
            let fa = if k == 1.0 {
                a
            } else {
                zoomed = zoomed_gap(a, k);
                &zoomed
            };
            let vertical = matches!(fa.side, Side::Top | Side::Bottom);
            let (main_len, cross_len) = if vertical { (h, w) } else { (w, h) };
            if fit_bound(fa, fit_target, main_len * k, fit_bounds).is_some()
                || cross_fit_bound(fa, cross_len * k, fit_bounds).is_some()
            {
                return false;
            }
        }
        true
    }
}