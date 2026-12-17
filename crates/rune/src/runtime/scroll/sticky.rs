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
pub(in crate::runtime) const UNBOUNDED: [f32; 8] = [f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY];

/// Points of shift over which `El::stuck_shadow` fades in.
pub(in crate::runtime) const SHADOW_RAMP: f32 = 8.0;

mod index;
mod keeps;
mod virtual_stack;
pub(in crate::runtime) use index::StickyIndex;
pub(in crate::runtime) use keeps::{Hold, Keep, Reveal, keep_y};
use virtual_stack::{virtual_sticky_section, virtual_sticky_stack_inset};

/// The nearest vertical scroll viewport around node `i` of `nodes`.
pub(in crate::runtime) fn vertical_viewport(nodes: &[Node], i: usize) -> Option<usize> {
    std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent())
        .find(|&p| nodes[p].scroll.is_some() && nodes[p].scroll_axes.y())
}

/// Phase-A rigid-translation regime for a vertical `.sticky_top` header inside a vertical scroll
/// viewport (`PoseOnly` safe when `Unstuck` or `Pushed`, fails closed when `Clamped`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) enum StickyTopPhase {
    /// Strictly before sticking (`y < y_stick`): sticky shift is constantly `0.0`.
    Unstuck { y_stick: f64 },
    /// Actively clamped (`y_stick <= y <= y_push`): sticky shift varies with `y`.
    Clamped,
    /// Strictly past push-out (`y > y_push`): sticky shift is constantly `(B_0 - T_0 - h).max(0.0)`.
    Pushed { y_push: f64 },
}

/// Legacy scalar `ElementInfo::stuck` from `[dx, dy]`: vertical shift when non-zero,
/// otherwise horizontal shift.
#[inline]
pub(in crate::runtime) fn scalar_stuck([dx, dy]: [f32; 2]) -> f32 {
    if dy != 0.0 { dy } else { dx }
}

/// Peak magnitude of sticky shift across both axes, for `El::stuck_shadow` and
/// `El::stuck_reveal`.
#[inline]
pub(in crate::runtime) fn max_stuck([dx, dy]: [f32; 2]) -> f32 {
    dx.abs().max(dy.abs())
}

/// Resolve an authored horizontal sticky edge to its physical edge: mirrors `Left` <-> `Right`
/// when node `i` sits inside a `Flow::Rtl` parent unless `El::unmirrored` keeps it physical,
/// matching Rune's `El::pin` / child-placement mirroring rule.
#[inline]
pub(in crate::runtime) fn resolve_horizontal_edge(nodes: &[Node], i: usize, edge: StickyEdge) -> StickyEdge {
    let mirror = nodes[i].parent().is_some_and(|p| {
        nodes[p].flow() == crate::el::Flow::Rtl && nodes[i].pin() == crate::el::Pin::Flowing
    });
    if !mirror {
        return edge;
    }
    match edge {
        StickyEdge::Left => StickyEdge::Right,
        StickyEdge::Right => StickyEdge::Left,
        other => other,
    }
}

/// How far a sticky box with edges `top`, `bottom`, `left` and `right` moves from where
/// scrolling put it, along the edge's axis. `frame` holds its viewport's top and bottom, then
/// its parent's content box top and bottom, then the same four for the horizontal axis.
pub(in crate::runtime) fn shift(edge: StickyEdge, inset: f32, [top, bottom, left, right]: [f32; 4], frame: [f32; 8]) -> f32 {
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
pub(in crate::runtime) fn anchored_target(
    nodes: &[Node],
    tables: &types::NodeTables,
    scrolls: &HashMap<NodeId, ScrollState>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    j: usize,
    viewport: (f32, f32),
    win: [f32; 4],
) -> [f32; 4] {
    anchored_target_inner(nodes, tables, scrolls, virtuals, j, viewport, win, 0)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn anchored_target_inner(
    nodes: &[Node],
    tables: &types::NodeTables,
    scrolls: &HashMap<NodeId, ScrollState>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    j: usize,
    viewport: (f32, f32),
    win: [f32; 4],
    depth: usize,
) -> [f32; 4] {
    let raw = nodes[j].target;
    let [sx, sy] = scrolled_delta_f64(nodes, scrolls, virtuals, j);
    let mut t = [
        (f64::from(raw[0]) + sx) as f32,
        (f64::from(raw[1]) + sy) as f32,
        (f64::from(raw[2]) + sx) as f32,
        (f64::from(raw[3]) + sy) as f32,
    ];
    let [mut dx, mut dy] = target_shift(nodes, tables, scrolls, virtuals, j);
    if depth < crate::runtime::anchor::MAX_ANCHOR_CHAIN
        && let Some(anc) = std::iter::successors(Some(j), |&p| nodes[p].parent()).find(|&p| nodes[p].above.is_some())
        && let Some(a) = &nodes[anc].above
    {
        let target = if a.rect.is_some() {
            a.explicit_target()
        } else {
            super::anchor_index(nodes, anc, a).map(|k| {
                anchored_target_inner(nodes, tables, scrolls, virtuals, k, viewport, win, depth + 1)
            })
        };
        if let Some(at) = target {
            let b = crate::runtime::anchor::boundary_index(nodes, anc);
            let anc_win = if a.backdrop { crate::runtime::anchor::clean_viewport_bounds(viewport) } else { win };
            let bounds = if a.rect.is_some() {
                crate::runtime::anchor::anchor_bounds_zoomed_depth(nodes, tables, scrolls, virtuals, b, viewport, anc_win, depth + 1)
            } else {
                crate::runtime::anchor::anchor_bounds_depth(nodes, tables, scrolls, virtuals, b, viewport, anc_win, depth + 1)
            };
            let (w, h) = (nodes[anc].target[2] - nodes[anc].target[0], nodes[anc].target[3] - nodes[anc].target[1]);
            if crate::runtime::anchor::rect_all_finite(at) && crate::runtime::anchor::rect_all_finite(bounds) && w.is_finite() && h.is_finite() {
                let clean_a;
                let a_base = if a.gap.is_finite() { a } else { clean_a = crate::runtime::anchor::zoomed_gap(a, 1.0); &clean_a };
                let (ax, ay, _, _) = super::anchor_position(a_base, at, (w, h), bounds);
                dx += ax - nodes[anc].target[0];
                dy += ay - nodes[anc].target[1];
            }
        }
    }
    t[0] += dx;
    t[2] += dx;
    t[1] += dy;
    t[3] += dy;
    t
}

fn ancestors_through(nodes: &[Node], start: usize, stop: usize) -> impl Iterator<Item = usize> + '_ {
    std::iter::successors(Some(start), |&u| nodes[u].parent())
        .take_while(move |&u| u != stop)
        .chain(std::iter::once(stop))
}

/// Viewport-relative horizontal `(left, right, band_w, dx)` for sticky node `a` (child of `p`,
/// inside horizontal scroll viewport `s`).
fn sticky_horizontal_axis(
    nodes: &[Node],
    tables: &types::NodeTables,
    scrolls: &HashMap<NodeId, ScrollState>,
    (a, p, s): (usize, usize, usize),
    (edge, inset): (StickyEdge, f32),
) -> (f32, f32, f32, f32) {
    let ox: f32 = ancestors_through(nodes, p, s)
        .filter_map(|u| scrolls.get(&nodes[u].id).map(|st| st.x.shift() as f32))
        .sum();
    let st_x = nodes[s].target[0];
    let band_w = nodes[s].target[2] - st_x;
    let (box_left, box_right) = if p == s {
        (f32::NEG_INFINITY, f32::INFINITY)
    } else {
        let pins = tables.node_inset(&nodes[p]);
        (nodes[p].target[0] - st_x - ox + pins[0], nodes[p].target[2] - st_x - ox - pins[2])
    };
    let left = nodes[a].target[0] - st_x - ox;
    let right = nodes[a].target[2] - st_x - ox;
    let frame = [f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, 0.0, band_w, box_left, box_right];
    (left, right, band_w, shift(edge, inset, [0.0, 0.0, left, right], frame))
}

/// Viewport-relative vertical `(top, bottom, band_h, dy)` for sticky node `a` (child of `p`,
/// inside vertical scroll viewport `s`).
fn sticky_vertical_axis(
    nodes: &[Node],
    tables: &types::NodeTables,
    scrolls: &HashMap<NodeId, ScrollState>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    (a, p, s): (usize, usize, usize),
    (edge, inset, tail): (StickyEdge, f32, bool),
    use_pinned: bool,
) -> (f32, f32, f32, f32) {
    let oy: f64 = ancestors_through(nodes, p, s)
        .filter_map(|u| {
            scrolls.get(&nodes[u].id).map(|st| if use_pinned && st.pinned() { st.max } else { st.offset })
        })
        .sum();
    let st_y = nodes[s].target[1];
    let band_h = nodes[s].target[3] - st_y;
    let p_origin = if p == s { 0.0 } else { virtual_layout_origin_between_in(nodes, virtuals, p, Some(s)) };
    let mut band_top = 0.0f32;
    let (box_top, box_bottom) = if p == s {
        (f32::NEG_INFINITY, f32::INFINITY)
    } else if let Some((v, row_idx, depth, sec_start, sec_end)) = virtual_sticky_section(nodes, virtuals, a, p, edge) {
        let pins = tables.node_inset(&nodes[p]);
        let base = f64::from(nodes[p].target[1] - st_y) + f64::from(pins[1] - v.taffy_before()) + p_origin;
        if depth > 0 {
            band_top = virtual_sticky_stack_inset(nodes, None, v, a, p, row_idx, depth, |an| nodes[an].local.h);
        }
        ((base + (sec_start - oy)) as f32, (base + (sec_end - oy)) as f32)
    } else {
        let pins = tables.node_inset(&nodes[p]);
        let p_extra = if nodes[p].virtual_list() {
            virtuals.get(nodes[p].path.as_str()).filter(|v| !v.horizontal).map_or(0.0, crate::el::virtual_list::VirtualList::layout_extent_correction)
        } else {
            0.0
        };
        (
            (f64::from(nodes[p].target[1] - st_y + pins[1]) + (p_origin - oy)) as f32,
            (f64::from(nodes[p].target[3] - st_y - pins[3]) + (p_origin + p_extra - oy)) as f32,
        )
    };
    let origin = p_origin + if nodes[p].virtual_list() { virtuals.get(nodes[p].path.as_str()).map_or(0.0, |v| v.layout_origin) } else { 0.0 };
    let top = (f64::from(nodes[a].target[1] - st_y) + (origin - oy)) as f32;
    let bottom = top + nodes[a].local.h;
    let frame = [band_top, band_h, box_top, box_bottom, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY];
    let dy = shift(edge, if tail { inset - (bottom - top) } else { inset }, [top, bottom, 0.0, 0.0], frame);
    (top, bottom, band_h, dy)
}

/// Total sticky shift `[dx, dy]` on node `j` and its ancestors from `nodes`'s laid-out rects and
/// `scrolls`.
pub(in crate::runtime) fn target_shift(
    nodes: &[Node],
    tables: &types::NodeTables,
    scrolls: &HashMap<NodeId, ScrollState>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    j: usize,
) -> [f32; 2] {
    let mut total = [0.0; 2];
    for a in std::iter::successors(Some(j), |&p| nodes[p].parent().filter(|_| nodes[p].above.is_none())) {
        let Some(st_spec) = nodes[a].sticky.as_ref() else { continue };
        let Some(p) = nodes[a].parent() else { continue };
        if let Some((raw_edge, inset)) = st_spec.horizontal()
            && let Some(s) = std::iter::successors(Some(p), |&u| nodes[u].parent())
                .find(|&u| nodes[u].scroll.is_some() && nodes[u].scroll_axes.x())
        {
            let edge = resolve_horizontal_edge(nodes, a, raw_edge);
            let (_, _, _, dx) = sticky_horizontal_axis(nodes, tables, scrolls, (a, p, s), (edge, inset));
            total[0] += dx;
        }
        if let Some((edge, inset, tail)) = st_spec.vertical()
            && let Some(s) = std::iter::successors(Some(p), |&u| nodes[u].parent())
                .find(|&u| nodes[u].scroll.is_some() && nodes[u].scroll_axes.y())
        {
            let (_, _, _, dy) = sticky_vertical_axis(nodes, tables, scrolls, virtuals, (a, p, s), (edge, inset, tail), false);
            total[1] += dy;
        }
    }
    total
}

impl requests::ScrollTables {
    /// Read prior scene targets before this commit applies new frames. A section borrows
    /// only the height it actually lost, never height lost by its siblings or ancestors.
    pub(in crate::runtime) fn capture_fold_sections(&mut self, nodes: &[Node], row: usize, prev_remaining: f32, scene: &Scene) {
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
            let old_h = scene.store().target(nodes[p].id, prop::FRAME)
                .or_else(|| scene.get(nodes[p].id, prop::FRAME)).map_or(nodes[p].local.h, |r| r.h);
            let lost = (old_h + prev - nodes[p].local.h).max(0.0);
            if lost > 0.5 {
                self.fold_sections.insert(key, lost);
            } else {
                self.fold_sections.remove(&key);
            }
        }
    }

    /// Node `i`, or the header holding it, if it's drawn stuck to the top of viewport `s`.
    pub(super) fn stuck_header(&self, nodes: &[Node], has_sticky: bool, i: usize, s: usize) -> Option<usize> {
        if !has_sticky || self.stuck.len() != nodes.len() { return None; }
        std::iter::successors(Some(i), |&p| nodes[p].parent())
            .take_while(|&p| p != s)
            .find(|&h| self.stuck[h][1] > 0.0 && self.sticky_y_of(nodes, h).is_some_and(|(edge, ..)| edge == StickyEdge::Top))
    }

    /// Node `i`'s vertical sticky constraint `(edge, inset, tail)`: a `Hold`'s, else its own.
    #[inline]
    pub(in crate::runtime) fn sticky_y_of(&self, nodes: &[Node], i: usize) -> Option<(StickyEdge, f32, bool)> {
        if let Some(h) = self.hold_of(&nodes[i].path) { return Some((StickyEdge::Top, h.inset, false)); }
        nodes[i].sticky.as_deref().and_then(crate::el::Sticky::vertical)
    }

    /// Node `i`'s resolved physical horizontal sticky constraint `(edge, inset)`, with
    /// `Direction::Rtl` mirroring applied unless `El::unmirrored` opts out.
    #[inline]
    pub(in crate::runtime) fn sticky_x_of(&self, nodes: &[Node], i: usize) -> Option<(StickyEdge, f32)> {
        let (edge, inset) = nodes[i].sticky.as_deref().and_then(crate::el::Sticky::horizontal)?;
        Some((resolve_horizontal_edge(nodes, i, edge), inset))
    }

    /// Node `i`'s primary sticky constraint (vertical if present, else horizontal), for callers
    /// checking whether a node is sticky on any axis.
    #[inline]
    pub(in crate::runtime) fn sticky_of(&self, nodes: &[Node], i: usize) -> Option<(StickyEdge, f32, bool)> {
        self.sticky_y_of(nodes, i).or_else(|| self.sticky_x_of(nodes, i).map(|(e, inset)| (e, inset, false)))
    }
}

impl RuntimeCore {
    /// Replay just one inherited fade edge without the nearest viewport's content-aware
    /// fade. Explicit clips inside it and fades outside it still apply. Recursion follows
    /// parents already painted this frame and needs no scratch allocation.
    pub(in crate::runtime) fn sticky_fade(&self, i: usize, viewport: usize, slot: usize, paint: bool) -> (f32, f32) {
        if i == viewport {
            let up = self.tree.nodes[i].parent().map_or(&InhCold::DEFAULT, |p| self.paint.inh_cold_of(&self.paint.inh_scratch[p]));
            return if paint { (up.paint_fade[slot], up.paint_fade_origin[slot]) }
                else { (up.fade[slot], up.fade_origin[slot]) };
        }
        let n = &self.tree.nodes[i];
        let (width, origin) = self.sticky_fade(n.parent().unwrap(), viewport, slot, paint);
        let mut widths = [0.0; 4];
        let mut origins = NO_CLIP;
        widths[slot] = width;
        origins[slot] = origin;
        let inh = &self.paint.inh_scratch[i];
        let active_clip = if paint { self.paint.inh_paint_clip_of(inh) } else { self.paint.inh_clip_of(inh) };
        let r = self.paint.drawn[i].map(|v| v * self.env.scale);
        let r = [r[0], r[1], r[0] + r[2], r[1] + r[3]];
        if let Some(clip) = n.vis.clip {
            let inh_scale = self.paint.inh_mod_of(inh).scale;
            let clip = self.motion_fade(i, clip, r, inh_scale * self.env.scale);
            let masked = n.clip_axes().unwrap_or(crate::el::ClipAxes::Both).mask_fade(clip);
            inherit_fade(&mut widths, &mut origins, active_clip, r, masked.map(|v| (v * inh_scale * self.env.scale).clamp(-65504.0, 65504.0)));
        }
        if self.paint.row_mask_at(i) >= 0.0 {
            inherit_fade(&mut widths, &mut origins, active_clip, r, [0.0, 0.0, 0.0, self.growth_feather(i)]);
        }
        // An isolation layer already consumed the parent's paint fade. Its descendants
        // must not apply that same fade a second time.
        if paint && self.paint.inh_cold_of(inh).paint_fade[slot] == 0.0 { return (0.0, NO_CLIP[slot]); }
        (widths[slot], origins[slot])
    }

    /// The nearest vertical scroll viewport around node `i`.
    pub(in crate::runtime) fn viewport_of(&self, i: usize) -> Option<usize> {
        vertical_viewport(&self.tree.nodes, i)
    }

    /// Whether a `Tx::keep_on_screen` holds a stuck header (`Hold`).
    #[inline]
    pub(in crate::runtime) fn holding(&self) -> bool {
        self.scroll.holding()
    }

    /// Node `i`'s vertical sticky constraint: a `Hold`'s, else its own.
    #[inline]
    pub(in crate::runtime) fn sticky_y_of(&self, i: usize) -> Option<(StickyEdge, f32, bool)> {
        self.scroll.sticky_y_of(&self.tree.nodes, i)
    }

    /// Node `i`'s resolved physical horizontal sticky constraint.
    #[inline]
    pub(in crate::runtime) fn sticky_x_of(&self, i: usize) -> Option<(StickyEdge, f32)> {
        self.scroll.sticky_x_of(&self.tree.nodes, i)
    }

    /// Node `i`'s primary sticky constraint (vertical if present, else horizontal).
    #[inline]
    pub(crate) fn sticky_of(&self, i: usize) -> Option<(StickyEdge, f32, bool)> {
        self.scroll.sticky_of(&self.tree.nodes, i)
    }

    /// `El::stuck_fade`: how much of node `i`'s children show, drawn with its top at `drawn`
    /// (a frame point, `dy` the offset its siblings draw at): whole until the next sticky-top
    /// sibling's top comes within `lead + span` of it, gone at `lead`.
    pub(in crate::runtime) fn stuck_fade(&self, i: usize, drawn: f32, dy: f32) -> f32 {
        let n = &self.tree.nodes[i];
        let Some([lead, span]) = n.sticky.as_ref().and_then(|s| s.fade) else { return 1.0 };
        let n_depth = n.sticky.as_deref().map_or(0, crate::el::Sticky::depth);
        let next = (i + 1..self.tree.nodes.len())
            .filter(|&j| self.tree.nodes[j].parent() == n.parent())
            .find(|&j| self.tree.nodes[j].sticky.as_deref().is_some_and(|s| s.is_top() && s.depth() <= n_depth));
        let Some(p) = next.and_then(|j| self.scene.presented(self.tree.nodes[j].id).map(|p| (j, p))) else { return 1.0 };
        let (j, p) = p;
        let own = self.scene.get(self.tree.nodes[j].id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
        let top = p.rect.y - own.y + dy + self.paint.row_dy_at(j) - self.paint.row_dy_at(i);
        ((top - drawn - lead) / span.max(1e-3)).clamp(0.0, 1.0)
    }

    /// The bands and box node `i` sticks within along `edge` (see `shift`), from its ancestors'
    /// drawn places this frame, and the viewport it sticks to.
    pub(in crate::runtime) fn sticky_frame_of(&self, i: usize, edge: StickyEdge) -> ([f32; 8], Option<usize>) {
        let n = &self.tree.nodes[i];
        let mut frame = n.parent().map_or(UNBOUNDED, |pr| self.scroll.sticky_frame[pr]);
        let horizontal = edge.is_horizontal();
        // A sticky section header in a virtual list sticks across its section (up to the next
        // header or the list's end) rather than the list's currently mounted window box.
        if let Some(p) = n.parent()
            && let Some((v, row_idx, depth, sec_start, sec_end)) = virtual_sticky_section(&self.tree.nodes, &self.commit.virtuals, i, p, edge)
        {
            // The list's drawn content top carries `virtual_growth_origin(p)` and its Taffy spacer.
            let origin = self.virtual_growth_origin(p);
            let base = f64::from(self.scroll.sticky_frame[p][2]) - f64::from(v.taffy_before());
            frame[2] = (base + (sec_start - origin)) as f32;
            frame[3] = (base + (sec_end - origin)) as f32;
            if depth > 0 && frame[0].is_finite() {
                frame[0] += virtual_sticky_stack_inset(&self.tree.nodes, Some(&self.scroll), v, i, p, row_idx, depth, |an| {
                    let rh = self.paint.row_h_at(an);
                    if rh >= 0.0 { rh } else { self.scene.presented(self.tree.nodes[an].id).map_or(self.tree.nodes[an].local.h, |pr| pr.rect.h) }
                });
            }
        }
        let mut ancestor = n.parent();
        let mut viewport = None;
        let mut growth_parent = true;
        while let Some(a) = ancestor {
            let nd = &self.tree.nodes[a];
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
                                && self.scroll.fold_sections.contains_key(&(nd.id, self.tree.nodes[p].id))))
                    {
                        let lost = self.scroll.fold_sections.get(&(nd.id, self.tree.nodes[p].id)).copied().unwrap_or(0.0);
                        let remaining = (row_h - (nd.target[3] - nd.target[1])).max(0.0);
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
            let r = std::iter::successors(Some(p), |&a| self.tree.nodes[a].parent())
                .take_while(|&a| Some(a) != viewport)
                .find(|&a| self.paint.row_h_at(a) >= 0.0)
                .unwrap_or(p);
            let content_bottom = |a: usize| self.tree.nodes[a].target[3] - self.tree.tables.node_inset(&self.tree.nodes[a])[3];
            frame[2] = f32::NEG_INFINITY;
            frame[3] = self.scroll.sticky_frame[r][3] - (content_bottom(r) - content_bottom(p));
        }
        (frame, viewport)
    }

    /// What a reveal of row `key` (within `scope`, when given) in viewport `path` must leave to
    /// stuck headers: `None` when the row is, or is inside, a header stuck in view (it shows
    /// already), else the height stuck headers cover at the viewport's top, which the reveal keeps
    /// the row clear of.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::runtime) fn stuck_cover(&self, path: &str, scope: Option<&str>, key: &str) -> Option<f64> {
        self.stuck_cover_for(path, scope, key, None)
    }

    /// Like [`Self::stuck_cover`], also matching an optional `TextHighlight` key inside `key`.
    pub(in crate::runtime) fn stuck_cover_for(&self, path: &str, scope: Option<&str>, key: &str, highlight: Option<&str>) -> Option<f64> {
        if !self.tree.has_sticky || self.scroll.stuck.len() != self.tree.nodes.len() || self.paint.drawn.len() != self.tree.nodes.len() { return Some(0.0) }
        let Some(s) = self.tree.find_path(path, |_| true) else { return Some(0.0) };
        let view = self.paint.drawn[s];
        let row = self.resolve_reveal_target(scope, key, highlight).map(|(i, _, _)| i).filter(|&r| self.viewport_of(r) == Some(s));
        let holder = row.and_then(|r| std::iter::successors(Some(r), |&p| self.tree.nodes[p].parent()).take_while(|&p| p != s).find(|&p| self.scroll.stuck[p][1] != 0.0));
        if let (Some(r), Some(_)) = (row, holder) {
            let d = self.paint.drawn[r];
            if d[1] >= view[1] - 0.5 && d[1] + d[3] <= view[1] + view[3] + 0.5 { return None; }
        }
        let mut cover = 0.0f32;
        self.for_each_painted_stuck_y(|j| {
            if self.scroll.stuck[j][1] > 0.0 && Some(j) != holder && self.viewport_of(j) == Some(s) {
                cover = cover.max(self.paint.drawn[j][1] + self.paint.drawn[j][3] - view[1]);
            }
        });
        #[cfg(test)]
        debug_assert_eq!(
            cover,
            (0..self.tree.nodes.len())
                .filter(|&j| self.scroll.stuck[j][1] > 0.0 && Some(j) != holder && self.viewport_of(j) == Some(s))
                .map(|j| self.paint.drawn[j][1] + self.paint.drawn[j][3] - view[1])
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
    #[cfg_attr(not(any(feature = "virtual-list", test)), allow(dead_code))]
    pub(in crate::runtime) fn sticky_cover_in_viewport(
        &self,
        scroll_idx: usize,
        list_idx: usize,
        horizontal: bool,
    ) -> (f64, f64) {
        if !self.tree.has_sticky {
            return (0.0, 0.0);
        }
        let nodes = &self.tree.nodes;
        let tables = &self.tree.tables;
        let scrolls = &self.scroll.scrolls;
        let virtuals = &self.commit.virtuals;
        let s = scroll_idx;
        let list_t = nodes[list_idx].target;
        let (list_cross_lo, list_cross_hi) = if horizontal { (list_t[1], list_t[3]) } else { (list_t[0], list_t[2]) };
        let check_cross = list_cross_hi > list_cross_lo;
        let (mut leading, mut trailing) = (0.0_f64, 0.0_f64);
        self.for_each_sticky_candidate(Some(s), |a| {
            if horizontal {
                let Some((edge, inset)) = self.scroll.sticky_x_of(nodes, a) else { return };
                if nodes[a].hidden() || self.subtree_exiting(a) { return; }
                let Some(p) = nodes[a].parent() else { return };
                let Some(vp) = std::iter::successors(Some(p), |&u| nodes[u].parent())
                    .find(|&u| nodes[u].scroll.is_some() && nodes[u].scroll_axes.x())
                else { return };
                if vp != s { return; }
                if check_cross
                    && nodes[a].target[3] > nodes[a].target[1]
                    && (nodes[a].target[3] <= list_cross_lo || nodes[a].target[1] >= list_cross_hi)
                {
                    return;
                }
                let (left, right, band_w, dx) = sticky_horizontal_axis(nodes, tables, scrolls, (a, p, s), (edge, inset));
                if edge == StickyEdge::Left && dx > 0.0 {
                    leading = leading.max(f64::from((right + dx).max(0.0)));
                } else if edge == StickyEdge::Right && dx < 0.0 {
                    trailing = trailing.max(f64::from((band_w - (left + dx)).max(0.0)));
                }
            } else {
                let Some((edge, inset, tail)) = self.scroll.sticky_y_of(nodes, a) else { return };
                if nodes[a].hidden() || self.subtree_exiting(a) { return; }
                let Some(p) = nodes[a].parent() else { return };
                if vertical_viewport(nodes, a) != Some(s) { return; }
                if check_cross
                    && nodes[a].target[2] > nodes[a].target[0]
                    && (nodes[a].target[2] <= list_cross_lo || nodes[a].target[0] >= list_cross_hi)
                {
                    return;
                }
                let (top, bottom, band_h, dy) = sticky_vertical_axis(nodes, tables, scrolls, virtuals, (a, p, s), (edge, inset, tail), true);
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
    pub(in crate::runtime) fn is_phase_a_sticky_top_candidate(
        &self,
        viewport_idx: usize,
        node_idx: usize,
    ) -> bool {
        if node_idx <= viewport_idx {
            return false;
        }
        let Some(vp) = self.tree.nodes.get(viewport_idx) else {
            return false;
        };
        if vp.scroll.is_none() || !vp.scroll_axes.y() || vp.scroll_axes.x() {
            return false;
        }
        let Some(sticky) = self.tree.nodes.get(node_idx).and_then(|n| n.sticky.as_deref()) else {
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
    pub(in crate::runtime) fn sticky_top_phase_for_node(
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
        let nodes = &self.tree.nodes;
        let node = &nodes[node_idx];
        let Some((StickyEdge::Top, inset, tail)) = node.sticky.as_deref().and_then(crate::el::Sticky::vertical)
        else {
            return Err(());
        };
        if !inset.is_finite()
            || self.scroll.hold_of(&node.path).is_some()
            || self.motion.fold_headers.values().any(|p| p == &node.path)
        {
            return Err(());
        }
        let Some(p) = node.parent() else {
            return Err(());
        };
        if super::edge::sticky_band_for(&self.scroll.sticky_bands, p).is_some()
            || vertical_viewport(nodes, node_idx) != Some(viewport_idx)
        {
            return Err(());
        }
        let mut cur = node_idx;
        while cur != viewport_idx {
            let cn = &nodes[cur];
            if cur != node_idx && cn.sticky.is_some() {
                return Err(());
            }
            if self.paint.row_dy_at(cur).abs() > 1e-3 {
                return Err(());
            }
            let row_h = self.paint.row_h_at(cur);
            if row_h >= 0.0 && (row_h - (cn.target[3] - cn.target[1])).abs() > 1e-3 {
                return Err(());
            }
            if self.motion.grows.get(&cn.id).is_some_and(|g| g.moving() || g.shutting_fold()) {
                return Err(());
            }
            if self.scene.get(cn.id, prop::OFFSET).is_some_and(|o| o.y != 0.0)
                || self.scene.get(cn.id, prop::SCALE).is_some_and(|s| (s - 1.0).abs() > 1e-4)
            {
                return Err(());
            }
            cur = cn.parent().ok_or(())?;
        }

        let st_y = f64::from(nodes[viewport_idx].target[1]);
        let p_origin = if p == viewport_idx {
            0.0
        } else {
            virtual_layout_origin_between_in(nodes, &self.commit.virtuals, p, Some(viewport_idx))
        };
        let origin = p_origin
            + if nodes[p].virtual_list() {
                self.commit
                    .virtuals
                    .get(nodes[p].path.as_str())
                    .map_or(0.0, |v| v.layout_origin)
            } else {
                0.0
            };
        let t0 = f64::from(node.target[1]) - st_y + origin;
        let h = f64::from(node.local.h);
        if !t0.is_finite() || !h.is_finite() || h < 0.0 {
            return Err(());
        }
        let mut stack_inset = 0.0f64;
        let mut b0 = if p == viewport_idx {
            f64::INFINITY
        } else if let Some((v, row_idx, depth, _, sec_end)) =
            virtual_sticky_section(nodes, &self.commit.virtuals, node_idx, p, StickyEdge::Top)
        {
            if depth > 0 {
                stack_inset = f64::from(virtual_sticky_stack_inset(
                    nodes, Some(&self.scroll), v, node_idx, p, row_idx, depth, |an| nodes[an].local.h,
                ));
                if !stack_inset.is_finite() { return Err(()); }
            }
            let pins = self.tree.tables.node_inset(&nodes[p]);
            f64::from(nodes[p].target[1]) - st_y + f64::from(pins[1] - v.taffy_before())
                + p_origin
                + sec_end
        } else {
            let pins = self.tree.tables.node_inset(&nodes[p]);
            let p_extra = if nodes[p].virtual_list() {
                self.commit
                    .virtuals
                    .get(nodes[p].path.as_str())
                    .filter(|v| !v.horizontal)
                    .map_or(0.0, crate::el::virtual_list::VirtualList::layout_extent_correction)
            } else {
                0.0
            };
            f64::from(nodes[p].target[3]) - st_y - f64::from(pins[3]) + p_origin + p_extra
        };
        let mut anc = (p != viewport_idx).then(|| nodes[p].parent()).flatten();
        while let Some(a) = anc {
            if a == viewport_idx {
                break;
            }
            if self.paint.row_h_at(a) >= 0.0 {
                let a_origin = virtual_layout_origin_between_in(
                    nodes,
                    &self.commit.virtuals,
                    a,
                    Some(viewport_idx),
                );
                let a_pins = self.tree.tables.node_inset(&nodes[a]);
                let a_bot = f64::from(nodes[a].target[3]) - st_y - f64::from(a_pins[3]) + a_origin;
                b0 = b0.min(a_bot);
            }
            anc = nodes[a].parent();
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
        Ok(StickyTopPhase::Clamped)
    }
}

#[cfg(test)]
#[path = "sticky_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "sticky_virtual_tests.rs"]
mod virtual_tests;
