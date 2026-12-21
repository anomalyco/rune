//! Choose an unobstructed screen-space side for each visible self-loop, stack extras concentrically
//! when every side of a node is taken, and reserve per-node layout-axis margins.

use super::super::order::FlatLayers;
use super::{Graph, LNode};

/// Layout-axis face indices in `[neg_x, neg_y, pos_x, pos_y]`.
const NEG_X: usize = 0;
const NEG_Y: usize = 1;
const POS_X: usize = 2;
const POS_Y: usize = 3;

const BASE_OUT: f32 = 28.0;
const BASE_FLARE: f32 = 4.0;
/// `smooth` overshoots the 5-point loop's `±(span + 4)` shoulder by ~0.61 px; reserve `5.0` px.
const BASE_CROSS_PAD: f32 = 5.0;
const STACK_GAP: f32 = 10.0;
const RAIL_GAP: f32 = 8.0;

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

    fn layout_face(self, across: bool) -> usize {
        match (self, across) {
            (LoopSide::Left, false) | (LoopSide::Top, true) => NEG_X,
            (LoopSide::Top, false) | (LoopSide::Left, true) => NEG_Y,
            (LoopSide::Right, false) | (LoopSide::Bottom, true) => POS_X,
            (LoopSide::Bottom, false) | (LoopSide::Right, true) => POS_Y,
        }
    }

    fn label_gap(self) -> f32 {
        match self {
            LoopSide::Right | LoopSide::Left => 30.0,
            LoopSide::Top | LoopSide::Bottom => 28.0,
        }
    }
}

/// Assigned placement for one visible self-loop.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoopSlot {
    pub side: LoopSide,
    /// Outward offset past the node's face before the loop's base arc begins (`0.0` for the first
    /// loop on that face).
    pub offset: f32,
    /// Perpendicular distance from the node centre to the loop's outer rail (used when
    /// `offset > 0.0` so stacked loops arch cleanly around inner loops and their labels).
    pub rail: f32,
}

/// Half-distance between a self-loop's two attachment anchors along `side` (screen axes).
pub(crate) fn loop_span(side: LoopSide, size_scr: [f32; 2]) -> f32 {
    let face_len = match side {
        LoopSide::Right | LoopSide::Left => size_scr[1],
        LoopSide::Top | LoopSide::Bottom => size_scr[0],
    };
    (face_len / 4.0).min(18.0)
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

/// Assigns a [`LoopSlot`] to every visible self-loop and returns per-real-node layout-axis padding
/// `[neg_x, neg_y, pos_x, pos_y]` (empty when the graph has no visible self-loops).
pub(super) fn assign(
    g: &Graph,
    nodes: &[LNode],
    reversed: &[bool],
    layers: &FlatLayers,
    node_chains: &[&[usize]],
) -> (Vec<Option<LoopSlot>>, Vec<[f32; 4]>) {
    let mut slots = vec![None; g.edges.len()];
    if !g.edges.iter().any(|e| e.from == e.to && !e.invisible) {
        return (slots, Vec::new());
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
    let mut pad = vec![[0.0f32; 4]; n];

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
        let size_scr = to_scr(g.sizes[v]);
        let b_scr = e.label.map(to_scr);
        let span = loop_span(side, size_scr);
        let (offset, rail, curve_cross) = if count[v][si] == 0 {
            (0.0, span + BASE_FLARE, span + BASE_CROSS_PAD)
        } else {
            let rail = cross[v][si] + RAIL_GAP;
            (extent[v][si] + STACK_GAP, rail, rail)
        };
        let (b_out, b_cross, node_half_cross) = match side {
            LoopSide::Right | LoopSide::Left => (b_scr.map(|b| b[0]), b_scr.map_or(0.0, |b| b[1] / 2.0), size_scr[1] / 2.0),
            LoopSide::Top | LoopSide::Bottom => (b_scr.map(|b| b[1]), b_scr.map_or(0.0, |b| b[0] / 2.0), size_scr[0] / 2.0),
        };
        let reach = offset + b_out.map_or(BASE_OUT, |w| side.label_gap() + w);
        let half_cross = curve_cross.max(b_cross);
        let overhang = (half_cross - node_half_cross).max(0.0);
        let face = side.layout_face(g.across);
        pad[v][face] = pad[v][face].max(reach);
        pad[v][(face + 1) & 3] = pad[v][(face + 1) & 3].max(overhang);
        pad[v][(face + 3) & 3] = pad[v][(face + 3) & 3].max(overhang);
        count[v][si] += 1;
        extent[v][si] = reach;
        cross[v][si] = half_cross;
        slots[i] = Some(LoopSlot { side, offset, rail });
    }
    (slots, pad)
}
