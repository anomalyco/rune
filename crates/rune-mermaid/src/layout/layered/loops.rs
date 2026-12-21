//! Choose an unobstructed screen-space side for each visible self-loop, stack extras concentrically
//! when every side of a node is taken, relax cross-face collisions, and reserve per-node
//! layout-axis margins.

use super::super::order::FlatLayers;
use super::{Graph, LNode};

/// Layout-axis face indices in `[neg_x, neg_y, pos_x, pos_y]`.
const NEG_X: usize = 0;
const NEG_Y: usize = 1;
const POS_X: usize = 2;
const POS_Y: usize = 3;

const BASE_OUT: f32 = 28.0;
const CURVE_OUT: f32 = 26.0;
const BASE_FLARE: f32 = 4.0;
/// `smooth` overshoots the 5-point loop's `±(span + 4)` shoulder by ~0.61 px; reserve `5.0` px.
const BASE_CROSS_PAD: f32 = 5.0;
const STACK_GAP: f32 = 10.0;
const RAIL_GAP: f32 = 8.0;
const CLEAR_GAP: f32 = 4.0;

/// Screen-space side of a node to which a self-loop attaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopSide {
    Right,
    Left,
    Top,
    Bottom,
}

impl LoopSide {
    fn index(self) -> usize {
        match self {
            LoopSide::Right => 0,
            LoopSide::Left => 1,
            LoopSide::Top => 2,
            LoopSide::Bottom => 3,
        }
    }

    fn is_horiz(self) -> bool {
        matches!(self, LoopSide::Right | LoopSide::Left)
    }

    fn layout_face(self, across: bool) -> usize {
        match (self, across) {
            (LoopSide::Left, false) | (LoopSide::Top, true) => NEG_X,
            (LoopSide::Top, false) | (LoopSide::Left, true) => NEG_Y,
            (LoopSide::Right, false) | (LoopSide::Bottom, true) => POS_X,
            (LoopSide::Bottom, false) | (LoopSide::Right, true) => POS_Y,
        }
    }

    fn label_gap(self) -> f32 {
        if self.is_horiz() { 30.0 } else { 28.0 }
    }
}

/// Assigned placement for one visible self-loop.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoopSlot {
    pub side: LoopSide,
    /// Outward offset past the node's face before the loop's base arc begins (`0.0` for the first
    /// unbumped loop on that face).
    pub offset: f32,
    /// Perpendicular distance from the node centre to the loop's outer rail (used when
    /// `offset > 0.0` so stacked or shifted loops arch cleanly without overshoot).
    pub rail: f32,
}

/// Half-distance between a self-loop's two attachment anchors along `side` (screen axes).
/// `Right`/`Left` stay uncapped at `height / 4.0` to match the historical right-side anchor on tall
/// nodes; `Top`/`Bottom` cap at `18.0` so loops stay compact on wide nodes.
pub(crate) fn loop_span(side: LoopSide, size_scr: [f32; 2]) -> f32 {
    if side.is_horiz() { size_scr[1] / 4.0 } else { (size_scr[0] / 4.0).min(18.0) }
}

/// Screen-space centre of a self-loop's label box `b_scr = [width, height]`.
pub(crate) fn label_center(ctr_scr: [f32; 2], size_scr: [f32; 2], slot: LoopSlot, b_scr: [f32; 2]) -> [f32; 2] {
    let gap = slot.side.label_gap();
    match slot.side {
        LoopSide::Right => [ctr_scr[0] + size_scr[0] / 2.0 + slot.offset + gap + b_scr[0] / 2.0, ctr_scr[1]],
        LoopSide::Left => [ctr_scr[0] - size_scr[0] / 2.0 - slot.offset - gap - b_scr[0] / 2.0, ctr_scr[1]],
        LoopSide::Bottom => [ctr_scr[0], ctr_scr[1] + size_scr[1] / 2.0 + slot.offset + gap + b_scr[1] / 2.0],
        LoopSide::Top => [ctr_scr[0], ctr_scr[1] - size_scr[1] / 2.0 - slot.offset - gap - b_scr[1] / 2.0],
    }
}

struct Entry {
    edge: usize,
    side: LoopSide,
    b_scr: Option<[f32; 2]>,
    offset: f32,
    rail: f32,
    curve_cross: f32,
}

impl Entry {
    fn label_dims(&self) -> (Option<f32>, f32) {
        match (self.side.is_horiz(), self.b_scr) {
            (true, Some(b)) => (Some(b[0]), b[1] / 2.0),
            (false, Some(b)) => (Some(b[1]), b[0] / 2.0),
            (_, None) => (None, 0.0),
        }
    }

    fn reach(&self) -> f32 {
        self.offset + self.label_dims().0.map_or(BASE_OUT, |w| self.side.label_gap() + w)
    }

    fn half_cross(&self) -> f32 {
        self.curve_cross.max(self.label_dims().1)
    }

    fn curve_rect(&self, hw: f32, hh: f32) -> [f32; 4] {
        local_rect(self.side, hw, hh, 0.0, self.offset + CURVE_OUT, -self.curve_cross, self.curve_cross)
    }

    fn label_rect(&self, hw: f32, hh: f32) -> Option<[f32; 4]> {
        let (b_out, b_cross) = self.label_dims();
        let lo = self.offset + self.side.label_gap();
        Some(local_rect(self.side, hw, hh, lo, lo + b_out?, -b_cross, b_cross))
    }
}

fn local_rect(side: LoopSide, hw: f32, hh: f32, out_lo: f32, out_hi: f32, c_lo: f32, c_hi: f32) -> [f32; 4] {
    match side {
        LoopSide::Right => [hw + out_lo, c_lo, hw + out_hi, c_hi],
        LoopSide::Left => [-hw - out_hi, c_lo, -hw - out_lo, c_hi],
        LoopSide::Bottom => [c_lo, hh + out_lo, c_hi, hh + out_hi],
        LoopSide::Top => [c_lo, -hh - out_hi, c_hi, -hh - out_lo],
    }
}

fn rects_touch(a: [f32; 4], b: [f32; 4], gap: f32) -> bool {
    a[0] < b[2] + gap - 1e-3 && a[2] > b[0] - gap + 1e-3 && a[1] < b[3] + gap - 1e-3 && a[3] > b[1] - gap + 1e-3
}

fn shift_past(side: LoopSide, r: [f32; 4], obs: [f32; 4], gap: f32) -> f32 {
    match side {
        LoopSide::Right => obs[2] + gap - r[0],
        LoopSide::Left => r[2] - (obs[0] - gap),
        LoopSide::Bottom => obs[3] + gap - r[1],
        LoopSide::Top => r[3] - (obs[1] - gap),
    }
}

/// Pushes self-loops on one node outward until no pair of orthogonal labels or curves/labels
/// overlap within [`CLEAR_GAP`] and every same-face stacked loop stays past its inner neighbour.
fn relax(list: &mut [(usize, Entry)], size_scr: [f32; 2]) {
    let (hw, hh) = (size_scr[0] / 2.0, size_scr[1] / 2.0);
    let max_passes = (list.len() * 4 + 8).min(64);
    for _ in 0..max_passes {
        let mut changed = false;
        for i in 0..list.len() {
            let (head, tail) = list.split_at_mut(i + 1);
            let a = &mut head[i].1;
            for (_, b) in tail {
                if a.side == b.side {
                    let need = a.reach() + STACK_GAP;
                    if b.offset < need - 1e-3 {
                        b.offset = need;
                        changed = true;
                    }
                    continue;
                }
                if a.side.is_horiz() == b.side.is_horiz() {
                    continue;
                }
                if let (Some(la), Some(lb)) = (a.label_rect(hw, hh), b.label_rect(hw, hh))
                    && rects_touch(la, lb, CLEAR_GAP)
                {
                    let da = shift_past(a.side, la, lb, CLEAR_GAP);
                    let db = shift_past(b.side, lb, la, CLEAR_GAP);
                    if da < db {
                        a.offset += da;
                    } else {
                        b.offset += db;
                    }
                    changed = true;
                }
                let ca = a.curve_rect(hw, hh);
                if let Some(lb) = b.label_rect(hw, hh)
                    && rects_touch(ca, lb, CLEAR_GAP)
                {
                    b.offset += shift_past(b.side, lb, ca, CLEAR_GAP);
                    changed = true;
                }
                let cb = b.curve_rect(hw, hh);
                if let Some(la) = a.label_rect(hw, hh)
                    && rects_touch(la, cb, CLEAR_GAP)
                {
                    a.offset += shift_past(a.side, la, cb, CLEAR_GAP);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
}

/// Assigns a [`LoopSlot`] to every visible self-loop and returns per-real-node layout-axis padding
/// `[neg_x, neg_y, pos_x, pos_y]` (both empty, with zero allocation, when the graph has no visible
/// self-loops).
pub(super) fn assign(
    g: &Graph,
    nodes: &[LNode],
    reversed: &[bool],
    layers: &FlatLayers,
    node_chains: &[&[usize]],
) -> (Vec<Option<LoopSlot>>, Vec<[f32; 4]>) {
    let loop_count = g.edges.iter().filter(|e| e.from == e.to && !e.invisible).count();
    if loop_count == 0 {
        return (Vec::new(), Vec::new());
    }
    let n = g.sizes.len();
    let ranks = layers.len();
    let mut pos = vec![0usize; n];
    for layer in layers.iter() {
        for (i, &v) in layer.iter().enumerate() {
            if v < n {
                pos[v] = i;
            }
        }
    }
    let mut ports = vec![[0usize; 4]; n];
    for (i, e) in g.edges.iter().enumerate() {
        if e.from == e.to || e.invisible {
            continue;
        }
        let ((top, top_c), (bot, bot_c)) = if reversed[i] {
            ((e.to, e.on_cluster[1]), (e.from, e.on_cluster[0]))
        } else {
            ((e.from, e.on_cluster[0]), (e.to, e.on_cluster[1]))
        };
        if !top_c {
            ports[top][POS_Y] += 1;
        }
        if !bot_c {
            ports[bot][NEG_Y] += 1;
        }
    }
    let prefs = if g.across && g.flip {
        [LoopSide::Left, LoopSide::Right, LoopSide::Top, LoopSide::Bottom]
    } else {
        [LoopSide::Right, LoopSide::Left, LoopSide::Top, LoopSide::Bottom]
    };
    let to_scr = |s: [f32; 2]| if g.across { [s[1], s[0]] } else { s };
    let mut count = vec![[0usize; 4]; n];
    let mut extent = vec![[0.0f32; 4]; n];
    let mut cross = vec![[0.0f32; 4]; n];
    let mut entries: Vec<(usize, Entry)> = Vec::with_capacity(loop_count);

    for (i, e) in g.edges.iter().enumerate() {
        if e.from != e.to || e.invisible {
            continue;
        }
        let v = e.from;
        let r = nodes[v].rank;
        let lead_x = node_chains[v].iter().any(|&c| g.clusters[c].lead[0] > 0.0);
        let lead_y = node_chains[v].iter().any(|&c| g.clusters[c].lead[1] > 0.0);
        let crowded = [
            usize::from(pos[v] > 0 || lead_x),
            usize::from(r > 0 || lead_y),
            usize::from(pos[v] + 1 < layers[r].len()),
            usize::from(r + 1 < ranks),
        ];
        let side = prefs
            .iter()
            .copied()
            .enumerate()
            .min_by_key(|&(pref_idx, s)| {
                let face = s.layout_face(g.across);
                (ports[v][face], count[v][s.index()], crowded[face], pref_idx)
            })
            .expect("prefs is non-empty")
            .1;
        let si = side.index();
        let span = loop_span(side, to_scr(g.sizes[v]));
        let (offset, rail, curve_cross) = if count[v][si] == 0 {
            (0.0, span + BASE_FLARE, span + BASE_CROSS_PAD)
        } else {
            let rail = cross[v][si] + RAIL_GAP;
            (extent[v][si] + STACK_GAP, rail, rail)
        };
        let entry = Entry { edge: i, side, b_scr: e.label.map(to_scr), offset, rail, curve_cross };
        count[v][si] += 1;
        extent[v][si] = entry.reach();
        cross[v][si] = entry.half_cross();
        entries.push((v, entry));
    }

    if entries.len() > 1 && !entries.windows(2).all(|w| (w[0].0, w[0].1.edge) < (w[1].0, w[1].1.edge)) {
        crate::sort::small_sort_unstable_by(&mut entries, |a, b| (a.0, a.1.edge) < (b.0, b.1.edge));
    }

    let mut slots = vec![None; g.edges.len()];
    let mut pad = vec![[0.0f32; 4]; n];
    for group in entries.chunk_by_mut(|a, b| a.0 == b.0) {
        let v = group[0].0;
        let size_scr = to_scr(g.sizes[v]);
        if group.len() > 1 {
            relax(group, size_scr);
        }
        for (_, e) in group.iter() {
            let node_half_cross = if e.side.is_horiz() { size_scr[1] / 2.0 } else { size_scr[0] / 2.0 };
            let overhang = (e.half_cross() - node_half_cross).max(0.0);
            let face = e.side.layout_face(g.across);
            pad[v][face] = pad[v][face].max(e.reach());
            pad[v][(face + 1) & 3] = pad[v][(face + 1) & 3].max(overhang);
            pad[v][(face + 3) & 3] = pad[v][(face + 3) & 3].max(overhang);
            slots[e.edge] = Some(LoopSlot { side: e.side, offset: e.offset, rail: e.rail });
        }
    }
    (slots, pad)
}
