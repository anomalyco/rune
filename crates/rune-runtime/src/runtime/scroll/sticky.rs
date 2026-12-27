//! `El::sticky_top`, `El::sticky_bottom`, `El::sticky_left` and `El::sticky_right`: elements held to an edge of
//! their scroll viewport while their parent is in view (CSS `position: sticky`), and
//! `Tx::keep_on_screen`, which holds an element where it shows across a commit.
//!
//! The shift is worked out in the paint pass from the offsets that frame applies, so a stuck
//! header never trails a scroll. Layout is untouched: only drawing, hit testing and what tools
//! read move. A sticky element paints after its siblings (`update_layer_paint_order`).
use super::*;
use crate::el::StickyEdge;

/// No viewport band and no parent box: nothing to stick within.
#[doc(hidden)] pub const UNBOUNDED: [f32; 8] = [f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY];

/// Points of shift over which `El::stuck_shadow` fades in.
#[doc(hidden)] pub const SHADOW_RAMP: f32 = 8.0;

#[doc(hidden)] pub mod index;
#[doc(hidden)] pub mod keeps;
mod target;
#[doc(hidden)] pub mod virtual_stack;
#[doc(hidden)] pub use index::StickyIndex;
#[doc(hidden)] pub use keeps::{Hold, Keep, Reveal, keep_y};
#[doc(hidden)]
pub use target::{target_shift, target_shift_tree};
use target::{sticky_horizontal_axis_tree, sticky_vertical_axis_tree};
use virtual_stack::{virtual_sticky_section_tree, virtual_sticky_stack_inset_tree};

/// The nearest vertical scroll viewport around node `i` of `nodes`.
#[doc(hidden)] pub fn vertical_viewport(nodes: &[Node], i: usize) -> Option<usize> {
    std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent())
        .find(|&p| nodes[p].scroll.is_some() && nodes[p].scroll_axes.y())
}
/// `TreeState` counterpart of [`vertical_viewport`].
#[doc(hidden)] pub fn vertical_viewport_tree(tree: &types::TreeState, i: usize) -> Option<usize> {
    std::iter::successors(tree.parent_of(i), |&p| tree.parent_of(p))
        .find(|&p| { let n = tree.node(p); n.scroll.is_some() && n.scroll_axes.y() })
}

/// Rigid-translation / stationary regime for a vertical `.sticky_top` header inside a vertical
/// scroll viewport (`PoseOnly` safe when `Unstuck`, strictly `Clamped`, or `Pushed`; fails closed
/// on `ClampedBoundary`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum StickyTopPhase {
    /// Strictly before sticking (`y < y_stick`): sticky shift is constantly `0.0`.
    Unstuck { y_stick: f64 },
    /// Strictly clamped (`y_min <=/< y <=/< y_max`): `dy(y) = y - y_stick` cancels `-y` exactly,
    /// keeping the entire subtree 100% stationary in screen space (with any `stuck_shadow`
    /// saturated past `SHADOW_RAMP`).
    Clamped { y_stick: f64, y_min: f64, min_inclusive: bool, y_max: f64, max_inclusive: bool },
    /// Actively clamped on a boundary pixel, inside `SHADOW_RAMP`, nested (`depth > 0`), or under
    /// an intermediate clipping ancestor; fails closed while preserving same-gesture re-arm.
    ClampedBoundary,
    /// Strictly past push-out (`y > y_push`): sticky shift is constantly `(B_0 - T_0 - h).max(0.0)`.
    Pushed { y_push: f64 },
}

/// Legacy scalar `ElementInfo::stuck` from `[dx, dy]`: vertical shift when non-zero,
/// otherwise horizontal shift.
#[inline]
#[doc(hidden)] pub fn scalar_stuck([dx, dy]: [f32; 2]) -> f32 {
    if dy != 0.0 { dy } else { dx }
}

/// Peak magnitude of sticky shift across both axes, for `El::stuck_shadow` and
/// `El::stuck_reveal`.
#[inline]
#[doc(hidden)] pub fn max_stuck([dx, dy]: [f32; 2]) -> f32 {
    dx.abs().max(dy.abs())
}

/// Fade factor in `0.0..=1.0` for `El::stuck_shadow` from a sticky `[dx, dy]` shift.
#[inline]
#[doc(hidden)] pub fn shadow_alpha(stuck: [f32; 2]) -> f32 {
    (max_stuck(stuck) / SHADOW_RAMP).min(1.0)
}

/// Resolve an authored horizontal sticky edge to its physical edge: mirrors `Left` <-> `Right`
/// when node `i` sits inside a `Flow::Rtl` parent unless `El::unmirrored` keeps it physical,
/// matching Rune's `El::pin` / child-placement mirroring rule.
#[inline]
fn resolve_horizontal_edge_of(n: &Node, parent: Option<&Node>, edge: StickyEdge) -> StickyEdge {
    if !parent.is_some_and(|p| p.flow() == crate::el::Flow::Rtl && n.pin() == crate::el::Pin::Flowing) { return edge; }
    match edge { StickyEdge::Left => StickyEdge::Right, StickyEdge::Right => StickyEdge::Left, other => other }
}
#[inline] #[doc(hidden)] pub fn resolve_horizontal_edge(nodes: &[Node], i: usize, edge: StickyEdge) -> StickyEdge {
    resolve_horizontal_edge_of(&nodes[i], nodes[i].parent().map(|p| &nodes[p]), edge)
}
#[inline] #[doc(hidden)] pub fn resolve_horizontal_edge_tree(tree: &types::TreeState, i: usize, edge: StickyEdge) -> StickyEdge {
    let n = tree.node(i);
    resolve_horizontal_edge_of(n, n.parent().map(|p| tree.node(p)), edge)
}

/// How far a sticky box with edges `top`, `bottom`, `left` and `right` moves from where
/// scrolling put it, along the edge's axis. `frame` holds its viewport's top and bottom, then
/// its parent's content box top and bottom, then the same four for the horizontal axis.
#[doc(hidden)] pub fn shift(edge: StickyEdge, inset: f32, [top, bottom, left, right]: [f32; 4], frame: [f32; 8]) -> f32 {
    let [band_top, band_bottom, box_top, box_bottom, band_left, band_right, box_left, box_right] = frame;
    let d = match edge {
        StickyEdge::Left => (band_left + inset - left).min(box_right - right).max(0.0),
        StickyEdge::Right => (band_right - inset - right).max(box_left - left).min(0.0),
        StickyEdge::Top => (band_top + inset - top).min(box_bottom - bottom).max(0.0),
        StickyEdge::Bottom => (band_bottom - inset - bottom).max(box_top - top).min(0.0),
    };
    if !d.is_finite() || d == 0.0 { 0.0 } else { d }
}

/// Target rect of node `j` after its scroll viewports' offsets and any sticky shift on `j` or
/// its ancestors, for `El::anchored`.
#[doc(hidden)] pub fn anchored_target(
    nodes: &[Node],
    geom: types::NodeGeom<'_>,
    scrolls: &HashMap<NodeId, ScrollState>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    j: usize,
    viewport: (f32, f32),
    win: [f32; 4],
) -> [f32; 4] {
    anchored_target_inner(nodes, geom, scrolls, virtuals, j, viewport, win, 0)
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn anchored_target_inner(
    nodes: &[Node],
    geom: types::NodeGeom<'_>,
    scrolls: &HashMap<NodeId, ScrollState>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    j: usize,
    viewport: (f32, f32),
    win: [f32; 4],
    depth: usize,
) -> [f32; 4] {
    let raw = geom.target(nodes, j);
    let [sx, sy] = scrolled_delta_f64(nodes, scrolls, virtuals, j);
    let mut t = [
        (f64::from(raw[0]) + sx) as f32,
        (f64::from(raw[1]) + sy) as f32,
        (f64::from(raw[2]) + sx) as f32,
        (f64::from(raw[3]) + sy) as f32,
    ];
    let [mut dx, mut dy] = target_shift(nodes, geom, scrolls, virtuals, j);
    if depth < crate::runtime::anchor::MAX_ANCHOR_CHAIN
        && let Some(anc) = std::iter::successors(Some(j), |&p| nodes[p].parent()).find(|&p| nodes[p].above.is_some())
        && let Some(a) = &nodes[anc].above
    {
        let target = if a.rect.is_some() {
            a.explicit_target()
        } else {
            super::anchor_index(nodes, anc, a).map(|k| {
                anchored_target_inner(nodes, geom, scrolls, virtuals, k, viewport, win, depth + 1)
            })
        };
        if let Some(at) = target {
            let b = crate::runtime::anchor::boundary_index(nodes, anc);
            let anc_win = if a.backdrop { crate::runtime::anchor::clean_viewport_bounds(viewport) } else { win };
            let bounds = if a.rect.is_some() {
                crate::runtime::anchor::anchor_bounds_zoomed_depth(nodes, geom, scrolls, virtuals, b, viewport, anc_win, depth + 1)
            } else {
                crate::runtime::anchor::anchor_bounds_depth(nodes, geom, scrolls, virtuals, b, viewport, anc_win, depth + 1)
            };
            let ant = geom.target(nodes, anc);
            let (w, h) = (ant[2] - ant[0], ant[3] - ant[1]);
            if crate::runtime::anchor::rect_all_finite(at) && crate::runtime::anchor::rect_all_finite(bounds) && w.is_finite() && h.is_finite() {
                let clean_a;
                let a_base = if a.gap.is_finite() { a } else { clean_a = crate::runtime::anchor::zoomed_gap(a, 1.0); &clean_a };
                let (ax, ay, _, _) = super::anchor_position(a_base, at, (w, h), bounds);
                dx += ax - ant[0];
                dy += ay - ant[1];
            }
        }
    }
    t[0] += dx;
    t[2] += dx;
    t[1] += dy;
    t[3] += dy;
    t
}

/// `TreeState` counterpart of [`anchored_target`].
#[doc(hidden)] pub fn anchored_target_tree(tree: &types::TreeState, geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>, j: usize, viewport: (f32, f32), win: [f32; 4]) -> [f32; 4] {
    anchored_target_inner_tree(tree, geom, scrolls, virtuals, j, viewport, win, 0)
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn anchored_target_inner_tree(tree: &types::TreeState, geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>, j: usize, viewport: (f32, f32), win: [f32; 4], depth: usize) -> [f32; 4] {
    let raw = geom.target_of(tree.node(j), geom.origin(j));
    let [sx, sy] = crate::runtime::motion::tracks::scrolled_delta_f64_tree(tree, scrolls, virtuals, j);
    let t = [(f64::from(raw[0]) + sx) as f32, (f64::from(raw[1]) + sy) as f32, (f64::from(raw[2]) + sx) as f32, (f64::from(raw[3]) + sy) as f32];
    let [mut dx, mut dy] = target_shift_tree(tree, geom, scrolls, virtuals, j);
    if depth < crate::runtime::anchor::MAX_ANCHOR_CHAIN
        && let Some(anc) = std::iter::successors(Some(j), |&p| tree.parent_of(p)).find(|&p| tree.node(p).above.is_some())
        && let Some(a) = &tree.node(anc).above
    {
        let target = if a.rect.is_some() {
            a.explicit_target()
        } else {
            crate::runtime::anchor::anchor_index_tree(tree, anc, a).map(|k| anchored_target_inner_tree(tree, geom, scrolls, virtuals, k, viewport, win, depth + 1))
        };
        if let Some(at) = target {
            let b = crate::runtime::anchor::boundary_index_tree(tree, anc);
            let anc_win = if a.backdrop { crate::runtime::anchor::clean_viewport_bounds(viewport) } else { win };
            let bounds = if a.rect.is_some() {
                crate::runtime::anchor::anchor_bounds_zoomed_depth_tree(tree, geom, scrolls, virtuals, b, viewport, anc_win, depth + 1)
            } else {
                crate::runtime::anchor::anchor_bounds_depth_tree(tree, geom, scrolls, virtuals, b, viewport, anc_win, depth + 1)
            };
            let ant = geom.target_of(tree.node(anc), geom.origin(anc));
            let (w, h) = (ant[2] - ant[0], ant[3] - ant[1]);
            if crate::runtime::anchor::rect_all_finite(at) && crate::runtime::anchor::rect_all_finite(bounds) && w.is_finite() && h.is_finite() {
                let clean_a;
                let a_base = if a.gap.is_finite() { a } else { clean_a = crate::runtime::anchor::zoomed_gap(a, 1.0); &clean_a };
                let (ax, ay, _, _) = super::anchor_position(a_base, at, (w, h), bounds);
                dx += ax - ant[0];
                dy += ay - ant[1];
            }
        }
    }
    [t[0] + dx, t[1] + dy, t[2] + dx, t[3] + dy]
}


/// Maps slot `idx` in a subtree rooted at `s` to its prior slot when shifted to `old_s`.
#[inline]
pub(super) fn shifted_idx(old_s: usize, s: usize, idx: usize) -> usize {
    if old_s == s { idx } else { old_s + (idx - s) }
}

impl requests::ScrollTables {
    /// Read prior scene targets before this commit applies new frames. A section borrows
    /// only the height it actually lost, never height lost by its siblings or ancestors.
    // EG2-PR7A: pre-finalize_apply (called from `commit/apply/growth.rs` on uncommitted `nodes`).
    #[doc(hidden)] pub fn capture_fold_sections(&mut self, nodes: &[Node], geom: types::NodeGeom<'_>, row: usize, prev_remaining: f32, scene: &Scene) {
        let mut captured = HashSet::default();
        for i in (row + 1..nodes.len()).take_while(|&i| nodes[i].parent().is_some_and(|p| p >= row)) {
            if nodes[i].sticky.as_ref().is_none_or(|s| !s.is_top()) { continue; }
            let Some(p) = nodes[i].parent() else { continue };
            if !captured.insert(nodes[p].id) { continue; }
            let key = (nodes[row].id, nodes[p].id);
            // An unchanged scene target can still have uncollapsed height in flight.
            // Carry it once per section, and subtract any height this commit restores.
            let prev = if prev_remaining > 0.0 {
                self.fold_sections.get(&key).copied().unwrap_or(0.0).min(prev_remaining)
            } else { 0.0 };
            // Static sections may have no property track yet; their scene base is the
            // prior frame until the commit applies the new layout.
            let ph = geom.h(&nodes[p]);
            let old_h = scene.store().target(nodes[p].id, prop::FRAME)
                .or_else(|| scene.get(nodes[p].id, prop::FRAME)).map_or(ph, |r| r.h);
            let lost = (old_h + prev - ph).max(0.0);
            if lost > 0.5 {
                self.fold_sections.insert(key, lost);
            } else {
                self.fold_sections.remove(&key);
            }
        }
    }

    /// Node `i`, or the header holding it, if it's drawn stuck to the top of viewport `s`.
    #[doc(hidden)] pub fn stuck_header(&self, tree: &types::TreeState, has_sticky: bool, i: usize, s: usize) -> Option<usize> {
        if !has_sticky || self.stuck.len() != tree.slot_cap() { return None; }
        self.stuck_header_shifted(tree, i, s, s)
    }

    /// Like [`Self::stuck_header`] when `s`'s contiguous subtree starts at `old_s` in `self.stuck`.
    #[doc(hidden)] pub fn stuck_header_shifted(&self, tree: &types::TreeState, i: usize, s: usize, old_s: usize) -> Option<usize> {
        std::iter::successors(Some(i), |&p| tree.parent_of(p))
            .take_while(|&p| p != s)
            .find(|&h| {
                let oh = if old_s == s { Some(h) } else { h.checked_sub(s).and_then(|d| old_s.checked_add(d)) };
                oh.and_then(|oh| self.stuck.get(oh))
                    .is_some_and(|st| st[1] > 0.0)
                    && self.sticky_y_of_tree(tree, h).is_some_and(|(edge, ..)| edge == StickyEdge::Top)
            })
    }

    /// Node `i`'s vertical sticky constraint `(edge, inset, tail)`: a `Hold`'s, else its own.
    #[inline] #[doc(hidden)] pub fn sticky_y_of(&self, nodes: &[Node], i: usize) -> Option<(StickyEdge, f32, bool)> {
        if let Some(h) = self.hold_of(&nodes[i].path) { return Some((StickyEdge::Top, h.inset, false)); }
        nodes[i].sticky.as_deref().and_then(crate::el::Sticky::vertical)
    }
    /// `TreeState` counterpart of [`Self::sticky_y_of`].
    #[inline] #[doc(hidden)] pub fn sticky_y_of_tree(&self, tree: &types::TreeState, i: usize) -> Option<(StickyEdge, f32, bool)> {
        let n = tree.node(i);
        if let Some(h) = self.hold_of(&n.path) { return Some((StickyEdge::Top, h.inset, false)); }
        n.sticky.as_deref().and_then(crate::el::Sticky::vertical)
    }
    /// Node `i`'s resolved physical horizontal sticky constraint `(edge, inset)`, with RTL mirroring.
    #[inline] #[doc(hidden)] pub fn sticky_x_of(&self, tree: &types::TreeState, i: usize) -> Option<(StickyEdge, f32)> {
        let (edge, inset) = tree.node(i).sticky.as_deref().and_then(crate::el::Sticky::horizontal)?;
        Some((resolve_horizontal_edge_tree(tree, i, edge), inset))
    }
    /// Node `i`'s primary sticky constraint (vertical if present, else horizontal).
    #[inline] #[doc(hidden)] pub fn sticky_of(&self, tree: &types::TreeState, i: usize) -> Option<(StickyEdge, f32, bool)> {
        self.sticky_y_of_tree(tree, i).or_else(|| self.sticky_x_of(tree, i).map(|(e, inset)| (e, inset, false)))
    }
}

impl RuntimeCore {
    /// Replay just one inherited fade edge without the nearest viewport's content-aware
    /// fade. Explicit clips inside it and fades outside it still apply.
    #[doc(hidden)] pub fn sticky_fade(&self, i: usize, viewport: usize, slot: usize, paint: bool) -> (f32, f32) {
        let (mut chain, mut cur) = (Vec::new(), i);
        while cur != viewport {
            let Some(p) = self.tree.node(cur).parent() else { break };
            chain.push(cur);
            cur = p;
        }
        let up = self.tree.node(cur).parent().map_or(&InhCold::DEFAULT, |p| self.paint.inh_cold_of(&self.paint.inh_scratch[p]));
        let (mut width, mut origin) = if paint { (up.paint_fade[slot], up.paint_fade_origin[slot]) } else { (up.fade[slot], up.fade_origin[slot]) };
        for &node in chain.iter().rev() {
            let n = self.tree.node(node);
            let (mut widths, mut origins) = ([0.0; 4], NO_CLIP);
            widths[slot] = width;
            origins[slot] = origin;
            let inh = &self.paint.inh_scratch[node];
            let active_clip = if paint { self.paint.inh_paint_clip_of(inh) } else { self.paint.inh_clip_of(inh) };
            let r = self.paint.drawn[node].map(|v| v * self.env.scale);
            let r = [r[0], r[1], r[0] + r[2], r[1] + r[3]];
            if let Some(clip) = n.vis.clip {
                let inh_scale = self.paint.inh_mod_of(inh).scale;
                let clip = self.motion_fade(node, clip, r, inh_scale * self.env.scale);
                let masked = n.clip_axes().unwrap_or(crate::el::ClipAxes::Both).mask_fade(clip);
                inherit_fade(&mut widths, &mut origins, active_clip, r, masked.map(|v| (v * inh_scale * self.env.scale).clamp(-65504.0, 65504.0)));
            }
            if self.paint.row_mask_at(node) >= 0.0 {
                inherit_fade(&mut widths, &mut origins, active_clip, r, [0.0, 0.0, 0.0, self.growth_feather(node)]);
            }
            // An isolation layer already consumed the parent's paint fade; don't apply it twice.
            (width, origin) = if paint && self.paint.inh_cold_of(inh).paint_fade[slot] == 0.0 { (0.0, NO_CLIP[slot]) } else { (widths[slot], origins[slot]) };
        }
        (width, origin)
    }

    /// The nearest vertical scroll viewport around node `i`.
    #[doc(hidden)] pub fn viewport_of(&self, i: usize) -> Option<usize> {
        vertical_viewport_tree(&self.tree, i)
    }

    /// Whether a `Tx::keep_on_screen` holds a stuck header (`Hold`).
    #[inline]
    #[doc(hidden)] pub fn holding(&self) -> bool {
        self.scroll.holding()
    }

    /// Node `i`'s vertical sticky constraint: a `Hold`'s, else its own.
    #[inline]
    #[doc(hidden)] pub fn sticky_y_of(&self, i: usize) -> Option<(StickyEdge, f32, bool)> {
        self.scroll.sticky_y_of_tree(&self.tree, i)
    }

    /// Node `i`'s resolved physical horizontal sticky constraint.
    #[inline]
    #[doc(hidden)] pub fn sticky_x_of(&self, i: usize) -> Option<(StickyEdge, f32)> {
        self.scroll.sticky_x_of(&self.tree, i)
    }

    /// Node `i`'s primary sticky constraint (vertical if present, else horizontal).
    #[inline]
    #[doc(hidden)] pub fn sticky_of(&self, i: usize) -> Option<(StickyEdge, f32, bool)> {
        self.scroll.sticky_of(&self.tree, i)
    }

    /// `El::stuck_fade`: how much of node `i`'s children show, drawn with its top at `drawn`
    /// (a frame point, `dy` the offset its siblings draw at): whole until the next sticky-top
    /// sibling's top comes within `lead + span` of it, gone at `lead`.
    #[doc(hidden)] pub fn stuck_fade(&self, i: usize, drawn: f32, dy: f32) -> f32 {
        let n = self.tree.node(i);
        let Some([lead, span]) = n.sticky.as_ref().and_then(|s| s.fade) else { return 1.0 };
        let n_depth = n.sticky.as_deref().map_or(0, crate::el::Sticky::depth);
        let next = std::iter::successors(self.tree.next_sibling(i), |&j| self.tree.next_sibling(j))
            .find(|&j| self.tree.node(j).sticky.as_deref().is_some_and(|s| s.is_top() && s.depth() <= n_depth));
        let Some(p) = next.and_then(|j| self.scene_presented_at(j, self.tree.node(j).id).map(|p| (j, p))) else { return 1.0 };
        let (j, p) = p;
        let own = self.scene_get_at(j, self.tree.node(j).id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
        let top = p.rect.y - own.y + dy + self.paint.row_dy_at(j) - self.paint.row_dy_at(i);
        ((top - drawn - lead) / span.max(1e-3)).clamp(0.0, 1.0)
    }

    /// The bands and box node `i` sticks within along `edge` (see `shift`), from its ancestors'
    /// drawn places this frame, and the viewport it sticks to.
    #[doc(hidden)] pub fn sticky_frame_of(&self, i: usize, edge: StickyEdge) -> ([f32; 8], Option<usize>) {
        let n = self.tree.node(i);
        let mut frame = n.parent().map_or(UNBOUNDED, |pr| self.scroll.sticky_frame[pr]);
        let horizontal = edge.is_horizontal();
        // A sticky section header in a virtual list sticks across its section (up to the next
        // header or the list's end) rather than the list's currently mounted window box.
        if let Some(p) = n.parent()
            && let Some((v, row_idx, depth, sec_start, sec_end)) = virtual_sticky_section_tree(&self.tree, &self.commit.virtuals, i, p, edge)
        {
            // The list's drawn content top carries `virtual_growth_origin(p)` and its Taffy spacer.
            let origin = self.virtual_growth_origin(p);
            let base = f64::from(self.scroll.sticky_frame[p][2]) - f64::from(v.taffy_before());
            frame[2] = (base + (sec_start - origin)) as f32;
            frame[3] = (base + (sec_end - origin)) as f32;
            if depth > 0 && frame[0].is_finite() {
                frame[0] += virtual_sticky_stack_inset_tree(&self.tree, Some(&self.scroll), v, i, p, row_idx, depth, |an| {
                    let rh = self.paint.row_h_at(an);
                    if rh >= 0.0 { rh } else { self.scene_presented_at(an, self.tree.node(an).id).map_or_else(|| self.node_h(self.tree.node(an)), |pr| pr.rect.h) }
                });
            }
        }
        let mut ancestor = n.parent();
        let mut viewport = None;
        let mut growth_parent = true;
        while let Some(a) = ancestor {
            let nd = self.tree.node(a);
            if nd.scroll.is_some() && if horizontal { nd.scroll_axes.x() } else { nd.scroll_axes.y() } {
                viewport = Some(a);
                break;
            }
            // A section nested inside a growth row must stop at that row's presented
            // bottom, not its descendants' final layout height. Only sticky nodes
            // need this ancestor walk; ordinary painting keeps its existing fast path.
            let row_h = self.paint.row_h_at(a);
            if !horizontal && row_h >= 0.0 {
                // A closing fold lays its contents out at their final (short) height while
                // its row still presents the old height. The nearest row owns that missing
                // space: bound its sticky descendants by the presented bottom, otherwise
                // their parent's final box ejects them above the viewport on the press frame.
                if growth_parent {
                    if nd.growth.is_none()
                        && let Some(p) = n.parent()
                        && let Some(g) = self.motion.grows.get(&nd.id)
                        && (g.shutting_fold()
                            || (nd.glide.is_some()
                                && self.scroll.fold_sections.contains_key(&(nd.id, self.tree.node(p).id))))
                    {
                        let lost = self.scroll.fold_sections.get(&(nd.id, self.tree.node(p).id)).copied().unwrap_or(0.0);
                        let ndt = self.node_target(a);
                        let remaining = (row_h - (ndt[3] - ndt[1])).max(0.0);
                        if remaining > 0.0 {
                            frame[3] += lost.min(remaining);
                        }
                    }
                    // A stack owns its section bounds too; never borrow an outer fold's
                    // remaining height after reaching a virtual list or growth stack.
                    growth_parent = false;
                }
                frame[2] = frame[2].max(self.scroll.sticky_frame[a][2]);
                frame[3] = frame[3].min(self.scroll.sticky_frame[a][3]);
            }
            ancestor = nd.parent();
        }
        // A held or lifted fold header's parent may have shrunk (or been shifted by `-lift` in
        // `place_growth_rows`) while the growth row it's drawn in folds: stop it at that row's
        // drawn bottom, less what the row lays out below the parent, so `-lift` on the parent
        // never corrupts `frame[3]` or ejects the header upward, and it rests where its parent
        // ends once the row settles.
        let held_or_lifted_fold_hdr = self.scroll.hold_of(&n.path).is_some()
            || self.motion.fold_headers.values().any(|path| path == &n.path);
        if !horizontal && held_or_lifted_fold_hdr && let Some(p) = n.parent() {
            let r = std::iter::successors(Some(p), |&a| self.tree.node(a).parent())
                .take_while(|&a| Some(a) != viewport)
                .find(|&a| self.paint.row_h_at(a) >= 0.0)
                .unwrap_or(p);
            let content_bottom = |a: usize| self.node_target(a)[3] - self.node_inset(self.tree.node(a))[3];
            frame[2] = f32::NEG_INFINITY;
            frame[3] = self.scroll.sticky_frame[r][3] - (content_bottom(r) - content_bottom(p));
        }
        (frame, viewport)
    }

    /// What a reveal of row `key` (within `scope`, when given) in viewport `path` must leave to
    /// stuck headers: `None` when the row is, or is inside, a header stuck in view (it shows
    /// already), else the height stuck headers cover at the viewport's top, which the reveal keeps
    /// the row clear of.
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)] pub fn stuck_cover(&self, path: &str, scope: Option<&str>, key: &str) -> Option<f64> {
        self.stuck_cover_for(path, scope, key, None)
    }

    /// Like [`Self::stuck_cover`], also matching an optional `TextHighlight` key inside `key`.
    #[doc(hidden)] pub fn stuck_cover_for(&self, path: &str, scope: Option<&str>, key: &str, highlight: Option<&str>) -> Option<f64> {
        if !self.tree.has_sticky || self.scroll.stuck.len() != self.tree.slot_cap() || self.paint.drawn.len() != self.tree.slot_cap() { return Some(0.0) }
        let Some(s) = self.tree.find_path(path, |_| true) else { return Some(0.0) };
        let view = self.spatial_offset_xywh(s, self.paint.drawn[s]);
        let row = self.resolve_reveal_target(scope, key, highlight).map(|(i, _, _)| i).filter(|&r| self.viewport_of(r) == Some(s));
        let holder = row.and_then(|r| std::iter::successors(Some(r), |&p| self.tree.node(p).parent()).take_while(|&p| p != s).find(|&p| self.scroll.stuck[p][1] != 0.0));
        if let (Some(r), Some(_)) = (row, holder) {
            let d = self.spatial_offset_xywh(r, self.paint.drawn[r]);
            if d[1] >= view[1] - 0.5 && d[1] + d[3] <= view[1] + view[3] + 0.5 { return None; }
        }
        let mut cover = 0.0f32;
        self.for_each_painted_stuck_y(|j| {
            if self.scroll.stuck[j][1] > 0.0 && Some(j) != holder && self.viewport_of(j) == Some(s) {
                let d = self.spatial_offset_xywh(j, self.paint.drawn[j]);
                cover = cover.max(d[1] + d[3] - view[1]);
            }
        });
        #[cfg(any(test, feature = "test-helpers"))]
        debug_assert_eq!(
            cover,
            self.tree.walk_nodes().map(|(j, _)| j)
                .filter(|&j| self.scroll.stuck[j][1] > 0.0 && Some(j) != holder && self.viewport_of(j) == Some(s))
                .map(|j| { let d = self.spatial_offset_xywh(j, self.paint.drawn[j]); d[1] + d[3] - view[1] })
                .fold(0.0f32, f32::max),
            "stuck_cover_for sticky_nodes index diverged from full-tree scan"
        );
        Some(f64::from(cover))
    }

    /// Pre-paint `(leading, trailing)` occlusion in points produced by sticky elements actively
    /// stuck inside scroll viewport `scroll_idx` along `horizontal`'s axis and overlapping
    /// `list_idx` on the cross axis. Computed directly from laid-out rects, live `ScrollState`
    /// offsets, and virtual section bounds so `on_fully_visible_rows` / `on_visible_rows_detail`
    /// reflect stuck headers on the same frame before paint runs.
    #[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn sticky_cover_in_viewport(
        &self,
        scroll_idx: usize,
        list_idx: usize,
        horizontal: bool,
    ) -> (f64, f64) {
        if !self.tree.has_sticky {
            return (0.0, 0.0);
        }
        let tree = &self.tree;
        let geom = tree.geom(&self.commit.layout);
        let scrolls = &self.scroll.scrolls;
        let virtuals = &self.commit.virtuals;
        let s = scroll_idx;
        let list_t = geom.target_of(tree.node(list_idx), geom.origin(list_idx));
        let (list_cross_lo, list_cross_hi) = if horizontal { (list_t[1], list_t[3]) } else { (list_t[0], list_t[2]) };
        let check_cross = list_cross_hi > list_cross_lo;
        let (mut leading, mut trailing) = (0.0_f64, 0.0_f64);
        self.for_each_sticky_candidate(Some(s), |a| {
            if horizontal {
                let Some((edge, inset)) = self.scroll.sticky_x_of(tree, a) else { return };
                let na = tree.node(a);
                if na.hidden() || self.subtree_exiting(a) { return; }
                let Some(p) = tree.parent_of(a) else { return };
                let Some(vp) = std::iter::successors(Some(p), |&u| tree.parent_of(u))
                    .find(|&u| tree.node(u).scroll.is_some() && tree.node(u).scroll_axes.x())
                else { return };
                if vp != s { return; }
                let at = geom.target_of(na, geom.origin(a));
                if check_cross && at[3] > at[1] && (at[3] <= list_cross_lo || at[1] >= list_cross_hi) { return; }
                let (left, right, band_w, dx) = sticky_horizontal_axis_tree(tree, geom, scrolls, (a, p, s), (edge, inset), 0.0);
                if edge == StickyEdge::Left && dx > 0.0 {
                    leading = leading.max(f64::from((right + dx).max(0.0)));
                } else if edge == StickyEdge::Right && dx < 0.0 {
                    trailing = trailing.max(f64::from((band_w - (left + dx)).max(0.0)));
                }
            } else {
                let Some((edge, inset, tail)) = self.scroll.sticky_y_of_tree(tree, a) else { return };
                let na = tree.node(a);
                if na.hidden() || self.subtree_exiting(a) { return; }
                let Some(p) = tree.parent_of(a) else { return };
                if vertical_viewport_tree(tree, a) != Some(s) { return; }
                let at = geom.target_of(na, geom.origin(a));
                if check_cross && at[2] > at[0] && (at[2] <= list_cross_lo || at[0] >= list_cross_hi) { return; }
                let p_origin = if p == s { 0.0 } else { self.virtual_layout_origin_between(p, s) };
                let (top, bottom, band_h, dy) = sticky_vertical_axis_tree(tree, geom, scrolls, virtuals, (a, p, s), (edge, inset, tail), (true, 0.0), p_origin);
                if edge == StickyEdge::Top && dy > 0.0 {
                    leading = leading.max(f64::from((bottom + dy).max(0.0)));
                } else if edge == StickyEdge::Bottom && dy < 0.0 {
                    trailing = trailing.max(f64::from((band_h - (top + dy)).max(0.0)));
                }
            }
        });
        (leading, trailing)
    }

    /// Whether descendant `node_idx` inside `viewport_idx` is a Phase-A vertical `.sticky_top`
    /// candidate (vertical-only scrollport, `StickyEdge::Top` only, and no `sticky_x`,
    /// `stuck_fade`, or `stuck_reveal`). `stuck_shadow` is admitted because its shadow alpha is
    /// constantly `0.0` while `Unstuck` and constant while `Pushed`, and fails closed once
    /// `Clamped` with `ScrollThresholdBounds` clamping travel strictly before `y_stick`.
    #[inline]
    #[doc(hidden)] pub fn is_phase_a_sticky_top_candidate(
        &self,
        viewport_idx: usize,
        node_idx: usize,
    ) -> bool {
        if node_idx <= viewport_idx {
            return false;
        }
        let Some(vp) = self.tree.get_node(viewport_idx) else {
            return false;
        };
        if vp.scroll.is_none() || !vp.scroll_axes.y() || vp.scroll_axes.x() {
            return false;
        }
        let Some(sticky) = self.tree.get_node(node_idx).and_then(|n| n.sticky.as_deref()) else {
            return false;
        };
        matches!(sticky.vertical(), Some((StickyEdge::Top, _, _)))
            && sticky.x.is_none()
            && sticky.fade.is_none()
            && sticky.reveal.is_none()
    }

    /// Classifies a Phase-A vertical `.sticky_top` header `node_idx` inside vertical scroll
    /// viewport `viewport_idx` at logical offset `ref_y` (and optional baked `drawn_y`), returning
    /// its exact DPI-grid-safe rigid-translation interval or `Err(())` when ineligible.
    #[doc(hidden)] pub fn sticky_top_phase_for_node(
        &self,
        viewport_idx: usize,
        node_idx: usize,
        ref_y: f64,
        drawn_y: Option<f64>,
    ) -> Result<StickyTopPhase, ()> {
        if !self.is_phase_a_sticky_top_candidate(viewport_idx, node_idx)
            || !ref_y.is_finite()
            || drawn_y.is_some_and(|d| !d.is_finite())
        {
            return Err(());
        }
        let node = self.tree.node(node_idx);
        let Some(sticky) = node.sticky.as_deref() else {
            return Err(());
        };
        let Some((StickyEdge::Top, inset, tail)) = sticky.vertical() else {
            return Err(());
        };
        let mut depth_zero = sticky.depth() == 0;
        if !inset.is_finite()
            || self.scroll.hold_of(&node.path).is_some()
            || self.motion.fold_headers.values().any(|p| p == &node.path)
        {
            return Err(());
        }
        let Some(p) = node.parent() else {
            return Err(());
        };
        if super::edge::sticky_band_for(&self.scroll.sticky_bands, p)
            .is_some_and(|b| p != viewport_idx || b.left.is_some() || b.right.is_some())
            || vertical_viewport_tree(&self.tree, node_idx) != Some(viewport_idx)
        {
            return Err(());
        }
        let mut ancestor_clips = false;
        let mut cur = node_idx;
        while cur != viewport_idx {
            let cn = self.tree.node(cur);
            if cur != node_idx {
                if cn.sticky.is_some() {
                    return Err(());
                }
                if cn.clip_axes().is_some()
                    || cn.collapsing()
                    || cn.vis.clip_radius.is_some()
                    || cn.vis.clip_corners.is_some()
                    || cn.vis.clip.is_some()
                    || self.paint.row_mask_at(cur) >= 0.0
                {
                    ancestor_clips = true;
                }
            }
            if self.paint.row_dy_at(cur).abs() > 1e-3 {
                return Err(());
            }
            let row_h = self.paint.row_h_at(cur);
            let cnt = self.node_target(cur);
            if row_h >= 0.0 && (row_h - (cnt[3] - cnt[1])).abs() > 1e-3 {
                return Err(());
            }
            if self.motion.grows.get(&cn.id).is_some_and(|g| g.moving() || g.shutting_fold()) {
                return Err(());
            }
            if self.scene_get_at(cur, cn.id, prop::OFFSET).is_some_and(|o| o.y != 0.0)
                || self.scene_get_at(cur, cn.id, prop::SCALE).is_some_and(|s| (s - 1.0).abs() > 1e-4)
            {
                return Err(());
            }
            cur = cn.parent().ok_or(())?;
        }

        let st_y = f64::from(self.node_target(viewport_idx)[1]);
        let p_origin = if p == viewport_idx {
            0.0
        } else {
            self.virtual_layout_origin_between(p, viewport_idx)
        };
        let origin = p_origin
            + if self.tree.node(p).virtual_list() {
                self.commit
                    .virtuals
                    .get(self.tree.node(p).path.as_str())
                    .map_or(0.0, |v| v.layout_origin)
            } else {
                0.0
            };
        let t0 = f64::from(self.node_target(node_idx)[1]) - st_y + origin;
        let h = f64::from(self.node_h(node));
        if !t0.is_finite() || !h.is_finite() || h < 0.0 {
            return Err(());
        }
        let mut stack_inset = 0.0f64;
        let mut b0 = if p == viewport_idx {
            f64::INFINITY
        } else if let Some((v, row_idx, depth, _, sec_end)) =
            virtual_sticky_section_tree(&self.tree, &self.commit.virtuals, node_idx, p, StickyEdge::Top)
        {
            if depth > 0 {
                depth_zero = false;
                stack_inset = f64::from(virtual_sticky_stack_inset_tree(
                    &self.tree, Some(&self.scroll), v, node_idx, p, row_idx, depth, |an| self.node_h(self.tree.node(an)),
                ));
                if !stack_inset.is_finite() { return Err(()); }
            }
            let pins = self.node_inset(self.tree.node(p));
            f64::from(self.node_target(p)[1]) - st_y + f64::from(pins[1] - v.taffy_before())
                + p_origin
                + sec_end
        } else {
            let pins = self.node_inset(self.tree.node(p));
            let p_extra = if self.tree.node(p).virtual_list() {
                self.commit
                    .virtuals
                    .get(self.tree.node(p).path.as_str())
                    .filter(|v| !v.horizontal)
                    .map_or(0.0, crate::el::virtual_list::VirtualList::layout_extent_correction)
            } else {
                0.0
            };
            f64::from(self.node_target(p)[3]) - st_y - f64::from(pins[3]) + p_origin + p_extra
        };
        let mut anc = (p != viewport_idx).then(|| self.tree.parent_of(p)).flatten();
        while let Some(a) = anc {
            if a == viewport_idx {
                break;
            }
            if self.paint.row_h_at(a) >= 0.0 {
                let a_origin = self.virtual_layout_origin_between(a, viewport_idx);
                let a_pins = self.node_inset(self.tree.node(a));
                let a_bot = f64::from(self.node_target(a)[3]) - st_y - f64::from(a_pins[3]) + a_origin;
                b0 = b0.min(a_bot);
            }
            anc = self.tree.parent_of(a);
        }
        if b0.is_nan() || b0 == f64::NEG_INFINITY {
            return Err(());
        }

        let eff_inset = (if tail { f64::from(inset) - h } else { f64::from(inset) }) + stack_inset;
        let y_stick = t0 - eff_inset;
        if !y_stick.is_finite() {
            return Err(());
        }
        let y_push = if b0.is_infinite() {
            f64::INFINITY
        } else {
            (b0 - h - eff_inset).max(y_stick)
        };
        let scale = f64::from(if self.env.scale.is_finite() && self.env.scale > 0.0 {
            self.env.scale
        } else {
            1.0
        });
        let safe_y_stick = (y_stick * scale).floor() / scale;
        let safe_y_push = if y_push.is_infinite() {
            f64::INFINITY
        } else {
            (y_push * scale).ceil() / scale
        };
        if ref_y < safe_y_stick && drawn_y.is_none_or(|d| d < y_stick - 1e-3) {
            return Ok(StickyTopPhase::Unstuck { y_stick: safe_y_stick });
        }
        if safe_y_push.is_finite() && ref_y > safe_y_push && drawn_y.is_none_or(|d| d > y_push + 1e-3)
        {
            return Ok(StickyTopPhase::Pushed { y_push: safe_y_push });
        }
        if ancestor_clips || !depth_zero {
            return Ok(StickyTopPhase::ClampedBoundary);
        }
        let has_shadows = !sticky.shadows.is_empty();
        let (y_min, min_inclusive, lo_ok) = if !has_shadows && y_stick <= 0.0 && b0 > t0 + h + 1e-3
        {
            (0.0, true, ref_y >= 0.0 && drawn_y.is_none_or(|d| d >= -1e-3))
        } else {
            let y_lo_raw = if has_shadows { y_stick + f64::from(SHADOW_RAMP) } else { y_stick };
            // Pad inward by 2 whole device pixels past `ceil`/`floor` so the interior guard stays
            // strictly `>= 1.0` full device pixel even after `f32`/`f64` rounding at fractional DPI.
            let y_min = ((y_lo_raw * scale).ceil() + 2.0) / scale;
            (
                y_min,
                false,
                y_min.is_finite() && ref_y > y_min && drawn_y.is_none_or(|d| d > y_lo_raw + 1e-3),
            )
        };
        let (y_max, max_inclusive, hi_ok) = if y_push.is_infinite() {
            (f64::INFINITY, true, true)
        } else {
            let y_max = ((y_push * scale).floor() - 2.0) / scale;
            (
                y_max,
                false,
                y_max.is_finite() && ref_y < y_max && drawn_y.is_none_or(|d| d < y_push - 1e-3),
            )
        };
        if lo_ok && hi_ok && (y_min < y_max || (y_min == y_max && min_inclusive && max_inclusive)) {
            Ok(StickyTopPhase::Clamped { y_stick, y_min, min_inclusive, y_max, max_inclusive })
        } else {
            Ok(StickyTopPhase::ClampedBoundary)
        }
    }
}
