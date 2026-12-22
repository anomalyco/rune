//! Where `El::anchored` overlays go, how long an `El::anchored_fit` one may be, and the zoom
//! one inherits from its anchor.

#[doc(hidden)] pub mod fit;
#[doc(hidden)] pub mod layout;

#[doc(hidden)] pub use layout::anchor_position;
#[doc(hidden)] pub use layout::{resolved_placement, resolved_placement_tree};

use super::*;
use crate::el::{Anchor, Side};
use super::key_index::KeyIndex;

/// Maximum depth of chained anchored overlays followed for zoom or target placement.
#[doc(hidden)] pub const MAX_ANCHOR_CHAIN: usize = 32;

/// Whether `candidate` is `root` or inside `root`'s subtree.
#[doc(hidden)] pub fn in_subtree(nodes: &[Node], mut candidate: usize, root: usize) -> bool {
    loop {
        if candidate == root { return true; }
        let Some(p) = nodes[candidate].parent() else { return false };
        candidate = p;
    }
}

/// The nodes keyed exactly `key`, in order: down `index`'s chain when it describes `nodes`,
/// else by scanning them.
#[doc(hidden)] pub fn keyed<'a>(nodes: &'a [Node], index: Option<&'a KeyIndex>, key: &'a str) -> impl Iterator<Item = usize> + 'a {
    let chain = index.map(|ix| ix.keyed(nodes, key));
    let scan = index.is_none().then(|| (0..nodes.len()).filter(move |&i| nodes[i].key.as_deref() == Some(key)));
    chain.into_iter().flatten().chain(scan.into_iter().flatten())
}

/// The first of `keyed` (in order) that isn't `overlay` or inside it, and isn't `exiting`;
/// else the first that's exiting.
fn pick(nodes: &[Node], overlay: usize, keyed: impl Iterator<Item = usize>, exiting: impl Fn(usize) -> bool) -> Option<usize> {
    let mut fallback = None;
    for idx in keyed {
        if idx == overlay || (idx > overlay && in_subtree(nodes, idx, overlay)) || nodes[idx].hidden() { continue; }
        if !exiting(idx) { return Some(idx); }
        fallback.get_or_insert(idx);
    }
    fallback
}

/// `pick` among the nodes keyed `key`, through `index` when it describes `nodes`.
fn pick_keyed(nodes: &[Node], index: Option<&KeyIndex>, overlay: usize, key: &str, exiting: impl Fn(usize) -> bool) -> Option<usize> {
    let found = pick(nodes, overlay, keyed(nodes, index, key), &exiting);
    #[cfg(any(test, feature = "test-helpers"))]
    if index.is_some() {
        assert_eq!(found, pick(nodes, overlay, keyed(nodes, None, key), &exiting), "the key index found another node keyed {key:?}");
    }
    found
}

/// The node an `El::above` / `El::anchored` anchor `a` names, preferring an earlier node and
/// falling back to a later one (for example a trigger inside a dialog mounted after its portal),
/// never matching `overlay` itself or any of its descendants.
#[doc(hidden)] pub fn anchor_index(nodes: &[Node], overlay: usize, a: &Anchor) -> Option<usize> {
    anchor_index_in(nodes, None, overlay, a)
}

/// [`anchor_index`] through the key index, when it describes `nodes`.
#[doc(hidden)] pub fn anchor_index_in(nodes: &[Node], index: Option<&KeyIndex>, overlay: usize, a: &Anchor) -> Option<usize> {
    if a.rect.is_some() || a.key.is_empty() {
        return None;
    }
    pick_keyed(nodes, index, overlay, &a.key, |_| false)
}

/// Like [`anchor_index`], preferring a live (non-exiting) anchor when both a live and an exiting
/// node share the key.
#[doc(hidden)] pub fn anchor_index_live(nodes: &[Node], overlay: usize, a: &Anchor, exiting: impl Fn(usize) -> bool) -> Option<usize> {
    anchor_index_live_in(nodes, None, overlay, a, exiting)
}

/// [`anchor_index_live`] through the key index, when it describes `nodes`.
#[doc(hidden)] pub fn anchor_index_live_in(nodes: &[Node], index: Option<&KeyIndex>, overlay: usize, a: &Anchor, exiting: impl Fn(usize) -> bool) -> Option<usize> {
    if a.rect.is_some() || a.key.is_empty() {
        return None;
    }
    pick_keyed(nodes, index, overlay, &a.key, exiting)
}

/// The live element whose modal scope and stacking layer anchored overlay `overlay` joins: its
/// target element for keyed anchors, or its [`crate::El::anchored_scope`] element for
/// explicit-rect anchors.
#[doc(hidden)] pub fn scope_index_live_in(nodes: &[Node], index: Option<&KeyIndex>, overlay: usize, a: &Anchor, exiting: impl Fn(usize) -> bool) -> Option<usize> {
    let key = a.scope_key()?;
    pick_keyed(nodes, index, overlay, key, exiting)
}

/// Where a walk from node `i` goes next: the node it is anchored above (excluding full-window
/// `El::anchored_backdrop` layers that do not track their anchor's rect), else its parent.
#[doc(hidden)] pub fn step_up(nodes: &[Node], i: usize) -> Option<usize> {
    nodes[i].above.as_ref().filter(|a| !a.backdrop).and_then(|a| anchor_index(nodes, i, a)).or(nodes[i].parent())
}

/// Walks upward from `start` via [`step_up`], stopping before any cycle.
#[doc(hidden)] pub fn anchor_ancestors(nodes: &[Node], start: usize) -> impl Iterator<Item = usize> + '_ {
    let limit = nodes.len();
    let mut count = 0usize;
    std::iter::successors(Some(start), move |&p| {
        count += 1;
        (count < limit).then(|| step_up(nodes, p)).flatten()
    })
}

/// The boundary node `El::anchored_in` names for `overlay`, preferring an earlier node and
/// falling back to a later one, never matching `overlay` itself or any of its descendants.
#[doc(hidden)] pub fn boundary_index(nodes: &[Node], overlay: usize) -> Option<usize> {
    pick_keyed(nodes, None, overlay, nodes[overlay].above_boundary.as_deref()?, |_| false)
}

/// Like [`boundary_index`], preferring a live (non-exiting) boundary node when both a live and
/// an exiting node share the key. Looks through `index` when it describes `nodes`.
#[doc(hidden)] pub fn boundary_index_live(nodes: &[Node], index: Option<&KeyIndex>, overlay: usize, exiting: impl Fn(usize) -> bool) -> Option<usize> {
    pick_keyed(nodes, index, overlay, nodes[overlay].above_boundary.as_deref()?, exiting)
}

#[doc(hidden)] pub fn in_subtree_tree(tree: &types::TreeState, mut candidate: usize, root: usize) -> bool {
    let mut limit = tree.live_len();
    loop {
        if candidate == root { return true; }
        let Some(p) = (limit > 0).then(|| tree.parent_of(candidate)).flatten() else { return false };
        candidate = p;
        limit -= 1;
    }
}

#[doc(hidden)] pub fn keyed_tree<'a>(tree: &'a types::TreeState, index: Option<&'a KeyIndex>, key: &'a str) -> impl Iterator<Item = usize> + 'a {
    let chain = index.map(|ix| ix.keyed_tree(tree, key));
    let scan = index.is_none().then(|| tree.walk_nodes().filter_map(move |(i, n)| (n.key.as_deref() == Some(key)).then_some(i)));
    chain.into_iter().flatten().chain(scan.into_iter().flatten())
}

fn pick_tree(tree: &types::TreeState, overlay: usize, keyed: impl Iterator<Item = usize>, exiting: impl Fn(usize) -> bool) -> Option<usize> {
    let mut fallback = None;
    for idx in keyed {
        if idx == overlay || in_subtree_tree(tree, idx, overlay) || tree.node(idx).hidden() { continue; }
        if !exiting(idx) { return Some(idx); }
        fallback.get_or_insert(idx);
    }
    fallback
}

fn pick_keyed_tree(tree: &types::TreeState, index: Option<&KeyIndex>, overlay: usize, key: &str, exiting: impl Fn(usize) -> bool) -> Option<usize> {
    let found = pick_tree(tree, overlay, keyed_tree(tree, index, key), &exiting);
    #[cfg(any(test, feature = "test-helpers"))]
    if index.is_some() { assert_eq!(found, pick_tree(tree, overlay, keyed_tree(tree, None, key), &exiting), "the key index found another node keyed {key:?}"); }
    found
}

#[doc(hidden)] pub fn anchor_index_tree(tree: &types::TreeState, overlay: usize, a: &Anchor) -> Option<usize> { anchor_index_in_tree(tree, None, overlay, a) }
#[doc(hidden)] pub fn anchor_index_in_tree(tree: &types::TreeState, index: Option<&KeyIndex>, overlay: usize, a: &Anchor) -> Option<usize> { (a.rect.is_none() && !a.key.is_empty()).then(|| pick_keyed_tree(tree, index, overlay, &a.key, |_| false)).flatten() }
#[doc(hidden)] pub fn anchor_index_live_tree(tree: &types::TreeState, overlay: usize, a: &Anchor, exiting: impl Fn(usize) -> bool) -> Option<usize> { anchor_index_live_in_tree(tree, None, overlay, a, exiting) }
#[doc(hidden)] pub fn anchor_index_live_in_tree(tree: &types::TreeState, index: Option<&KeyIndex>, overlay: usize, a: &Anchor, exiting: impl Fn(usize) -> bool) -> Option<usize> { (a.rect.is_none() && !a.key.is_empty()).then(|| pick_keyed_tree(tree, index, overlay, &a.key, exiting)).flatten() }
#[doc(hidden)] pub fn scope_index_live_in_tree(tree: &types::TreeState, index: Option<&KeyIndex>, overlay: usize, a: &Anchor, exiting: impl Fn(usize) -> bool) -> Option<usize> { pick_keyed_tree(tree, index, overlay, a.scope_key()?, exiting) }
#[doc(hidden)] pub fn step_up_tree(tree: &types::TreeState, i: usize) -> Option<usize> { let n = tree.node(i); n.above.as_ref().filter(|a| !a.backdrop).and_then(|a| anchor_index_tree(tree, i, a)).or(n.parent()) }
#[doc(hidden)] pub fn anchor_ancestors_tree(tree: &types::TreeState, start: usize) -> impl Iterator<Item = usize> + '_ { let (limit, mut count) = (tree.live_len(), 0usize); std::iter::successors(Some(start), move |&p| { count += 1; (count < limit).then(|| step_up_tree(tree, p)).flatten() }) }
#[doc(hidden)] pub fn boundary_index_tree(tree: &types::TreeState, overlay: usize) -> Option<usize> { pick_keyed_tree(tree, None, overlay, tree.node(overlay).above_boundary.as_deref()?, |_| false) }
#[doc(hidden)] pub fn boundary_index_live_tree(tree: &types::TreeState, index: Option<&KeyIndex>, overlay: usize, exiting: impl Fn(usize) -> bool) -> Option<usize> { pick_keyed_tree(tree, index, overlay, tree.node(overlay).above_boundary.as_deref()?, exiting) }

/// Full-viewport bounds `[0.0, 0.0, w, h]`, clamping non-finite or non-positive axes to `0.0`.
#[inline]
#[doc(hidden)] pub fn clean_viewport_bounds(vp: (f32, f32)) -> [f32; 4] {
    let w = if vp.0.is_finite() && vp.0 > 0.0 { vp.0 } else { 0.0 };
    let h = if vp.1.is_finite() && vp.1 > 0.0 { vp.1 } else { 0.0 };
    [0.0, 0.0, w, h]
}

/// Whether all four components of `r` are finite.
#[inline]
#[doc(hidden)] pub fn rect_all_finite(r: [f32; 4]) -> bool {
    r[0].is_finite() && r[1].is_finite() && r[2].is_finite() && r[3].is_finite()
}

/// Clamps boundary rect `b` into usable window bounds `win` (`[x0, y0, x1, y1]`) so overlays
/// never escape the safe, unoccluded window area.
#[doc(hidden)] pub fn intersect_bounds(b: [f32; 4], win: [f32; 4]) -> [f32; 4] {
    if !rect_all_finite(win) {
        return win;
    }
    let wx1 = win[2].max(win[0]);
    let wy1 = win[3].max(win[1]);
    if !rect_all_finite(b) {
        return [win[0], win[1], wx1, wy1];
    }
    let x0 = b[0].clamp(win[0], wx1);
    let y0 = b[1].clamp(win[1], wy1);
    let x1 = b[2].clamp(x0, wx1);
    let y1 = b[3].clamp(y0, wy1);
    [x0, y0, x1, y1]
}

type Virtuals = HashMap<String, crate::el::virtual_list::VirtualList>;

#[derive(Clone, Copy)]
enum AnchorNodes<'a> { Slice(&'a [Node]), Tree(&'a types::TreeState) }

impl<'a> AnchorNodes<'a> {
    #[inline] fn len(self) -> usize { match self { Self::Slice(n) => n.len(), Self::Tree(t) => t.live_len() } }
    #[inline] fn node(self, i: usize) -> &'a Node { match self { Self::Slice(n) => &n[i], Self::Tree(t) => t.node(i) } }
    #[inline] fn inherited_zoom(self, i: usize, own: &impl Fn(&Node) -> f32) -> f32 { match self { Self::Slice(n) => inherited_zoom(n, i, own), Self::Tree(t) => inherited_zoom_tree(t, i, own) } }
}

/// Immutable geometry context shared across anchor bounds and zoom walks, avoiding 8-argument
/// plumbing across recursive helpers.
#[derive(Clone, Copy)]
struct AnchorGeo<'a> {
    nodes: AnchorNodes<'a>,
    geom: types::NodeGeom<'a>,
    scrolls: &'a HashMap<NodeId, ScrollState>,
    virtuals: &'a Virtuals,
    vp: (f32, f32),
    win: [f32; 4],
}

impl<'a> AnchorGeo<'a> {
    #[inline]
    fn anchored_target(self, idx: usize, depth: usize) -> [f32; 4] {
        match self.nodes {
            AnchorNodes::Slice(n) => sticky::anchored_target_inner(n, self.geom, self.scrolls, self.virtuals, idx, self.vp, self.win, depth),
            AnchorNodes::Tree(t) => sticky::anchored_target_inner_tree(t, self.geom, self.scrolls, self.virtuals, idx, self.vp, self.win, depth),
        }
    }

    fn bounds(self, b: Option<usize>, depth: usize) -> [f32; 4] {
        let Some(b) = b else { return self.win; };
        if depth >= MAX_ANCHOR_CHAIN { return self.win; }
        intersect_bounds(self.anchored_target(b, depth), self.win)
    }

    fn bounds_zoomed(self, b: Option<usize>, depth: usize) -> [f32; 4] {
        let Some(b) = b else { return self.win; };
        if depth >= MAX_ANCHOR_CHAIN { return self.win; }
        intersect_bounds(self.node_zoomed_rect(b, self.anchored_target(b, depth), depth), self.win)
    }

    /// Node `idx`'s rect after its own and its ancestors' static scales, with a zero-allocation
    /// fast path when unscaled.
    fn node_zoomed_rect(self, idx: usize, t: [f32; 4], depth: usize) -> [f32; 4] {
        let node = self.nodes.node(idx);
        let own = node.static_scale;
        let own_scaled = own.is_finite() && (own - 1.0).abs() > 1e-5;
        if !own_scaled && !has_ancestor_scale(self.nodes, node.parent()) {
            return t;
        }
        let mut r = self.zoomed_rect(idx, t, depth);
        if own_scaled && rect_all_finite(r) {
            let [ox, oy] = node.vis.origin.unwrap_or([0.5, 0.5]);
            let px = r[0] + ox * (r[2] - r[0]);
            let py = r[1] + oy * (r[3] - r[1]);
            let next = [px + (r[0] - px) * own, py + (r[1] - py) * own, px + (r[2] - px) * own, py + (r[3] - py) * own];
            if rect_all_finite(next) {
                r = next;
            } else {
                return t;
            }
        }
        if rect_all_finite(r) { r } else { t }
    }

    /// Transforms layout rect `t` of node `j` by its ancestors' `El::scale`s at rest. Uses a
    /// stack `[usize; MAX_ANCHOR_CHAIN]` chain (0 heap allocations for depths `<= 32`), spilling
    /// to a `Vec` only for deeper trees.
    #[doc(hidden)] pub fn zoomed_rect(self, j: usize, t: [f32; 4], depth: usize) -> [f32; 4] {
        let mut stack = [0usize; MAX_ANCHOR_CHAIN];
        let mut len = 0usize;
        let mut spill = Vec::new();
        let mut at = self.nodes.node(j).parent();
        while let Some(p) = at {
            if len < MAX_ANCHOR_CHAIN {
                stack[len] = p;
                len += 1;
            } else {
                if spill.is_empty() {
                    spill.reserve(MAX_ANCHOR_CHAIN * 2);
                    spill.extend_from_slice(&stack);
                }
                spill.push(p);
            }
            at = self.nodes.node(p).parent();
        }
        let chain: &[usize] = if spill.is_empty() { &stack[..len] } else { &spill };
        if !rect_all_finite(t) {
            return t;
        }
        // A point `x` draws at `to + (x - from) * k`, as `Inh` composes scales down the tree.
        let (mut k, mut from, mut to, mut halted) = (1.0f32, [0.0f32; 2], [0.0f32; 2], false);
        for &p in chain.iter().rev() {
            let n = self.nodes.node(p);
            if n.above.is_some() {
                // An overlay drops its ancestors' scales.
                (k, from, to, halted) = (1.0, [0.0; 2], [0.0; 2], false);
            }
            if halted {
                continue;
            }
            let own = n.static_scale * self.nodes.inherited_zoom(p, &|m: &Node| m.static_scale);
            if !own.is_finite() || (own - 1.0).abs() <= 1e-5 {
                continue;
            }
            let r = self.anchored_target(p, depth + 1);
            if !rect_all_finite(r) {
                halted = true;
                continue;
            }
            let [ox, oy] = match (n.above.is_some(), n.vis.origin) {
                (true, _) => [0.0, 0.0],
                (false, Some(o)) => o,
                (false, None) => [0.5, 0.5],
            };
            let pivot = [r[0] + ox * (r[2] - r[0]), r[1] + oy * (r[3] - r[1])];
            let next_to = [to[0] + (pivot[0] - from[0]) * k, to[1] + (pivot[1] - from[1]) * k];
            let next_k = k * own;
            if !pivot[0].is_finite() || !pivot[1].is_finite()
                || !next_to[0].is_finite() || !next_to[1].is_finite()
                || !next_k.is_finite()
            {
                halted = true;
                continue;
            }
            let probe = [
                next_to[0] + (t[0] - pivot[0]) * next_k,
                next_to[1] + (t[1] - pivot[1]) * next_k,
                next_to[0] + (t[2] - pivot[0]) * next_k,
                next_to[1] + (t[3] - pivot[1]) * next_k,
            ];
            if !rect_all_finite(probe) {
                halted = true;
                continue;
            }
            to = next_to;
            from = pivot;
            k = next_k;
        }
        let out = [to[0] + (t[0] - from[0]) * k, to[1] + (t[1] - from[1]) * k, to[0] + (t[2] - from[0]) * k, to[1] + (t[3] - from[1]) * k];
        if rect_all_finite(out) { out } else { t }
    }
}

/// The bounds rect `[x0, y0, x1, y1]` for boundary node `b`, intersected with `win`, or `win`
/// when `b` is `None`.
#[doc(hidden)] pub fn anchor_bounds(nodes: &[Node], geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &Virtuals, b: Option<usize>, vp: (f32, f32), win: [f32; 4]) -> [f32; 4] { AnchorGeo { nodes: AnchorNodes::Slice(nodes), geom, scrolls, virtuals, vp, win }.bounds(b, 0) }
#[doc(hidden)] pub fn anchor_bounds_tree(tree: &types::TreeState, geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &Virtuals, b: Option<usize>, vp: (f32, f32), win: [f32; 4]) -> [f32; 4] { AnchorGeo { nodes: AnchorNodes::Tree(tree), geom, scrolls, virtuals, vp, win }.bounds(b, 0) }
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn anchor_bounds_depth(nodes: &[Node], geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &Virtuals, b: Option<usize>, vp: (f32, f32), win: [f32; 4], depth: usize) -> [f32; 4] { AnchorGeo { nodes: AnchorNodes::Slice(nodes), geom, scrolls, virtuals, vp, win }.bounds(b, depth) }
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn anchor_bounds_depth_tree(tree: &types::TreeState, geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &Virtuals, b: Option<usize>, vp: (f32, f32), win: [f32; 4], depth: usize) -> [f32; 4] { AnchorGeo { nodes: AnchorNodes::Tree(tree), geom, scrolls, virtuals, vp, win }.bounds(b, depth) }

/// Whether any ancestor from `start` up to root carries a scale or anchor.
fn has_ancestor_scale(nodes: AnchorNodes<'_>, mut at: Option<usize>) -> bool {
    let mut limit = nodes.len();
    while let Some(p) = at {
        if limit == 0 { break; }
        limit -= 1;
        let n = nodes.node(p);
        if (n.static_scale - 1.0).abs() > 1e-5 || n.above.is_some() { return true; }
        at = n.parent();
    }
    false
}

/// Zoomed boundary rect intersected with `win`, for `fit_anchored`, explicit-rect overlays, and
/// zoomed placement.
#[doc(hidden)] pub fn anchor_bounds_zoomed(nodes: &[Node], geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &Virtuals, b: Option<usize>, vp: (f32, f32), win: [f32; 4]) -> [f32; 4] { AnchorGeo { nodes: AnchorNodes::Slice(nodes), geom, scrolls, virtuals, vp, win }.bounds_zoomed(b, 0) }
#[doc(hidden)] pub fn anchor_bounds_zoomed_tree(tree: &types::TreeState, geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &Virtuals, b: Option<usize>, vp: (f32, f32), win: [f32; 4]) -> [f32; 4] { AnchorGeo { nodes: AnchorNodes::Tree(tree), geom, scrolls, virtuals, vp, win }.bounds_zoomed(b, 0) }
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn anchor_bounds_zoomed_depth(nodes: &[Node], geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &Virtuals, b: Option<usize>, vp: (f32, f32), win: [f32; 4], depth: usize) -> [f32; 4] { AnchorGeo { nodes: AnchorNodes::Slice(nodes), geom, scrolls, virtuals, vp, win }.bounds_zoomed(b, depth) }
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn anchor_bounds_zoomed_depth_tree(tree: &types::TreeState, geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &Virtuals, b: Option<usize>, vp: (f32, f32), win: [f32; 4], depth: usize) -> [f32; 4] { AnchorGeo { nodes: AnchorNodes::Tree(tree), geom, scrolls, virtuals, vp, win }.bounds_zoomed(b, depth) }


/// The smallest zoom an anchored overlay is placed at, so placing it never divides by zero.
#[doc(hidden)] pub const MIN_ZOOM: f32 = 1e-3;

/// The largest zoom an anchored overlay is placed at, avoiding overflow during placement and paint.
#[doc(hidden)] pub const MAX_ZOOM: f32 = 1e6;

/// Clamps finite zoom `k` to `[MIN_ZOOM, MAX_ZOOM]`, falling back to `1.0` when non-finite.
#[inline]
#[doc(hidden)] pub fn sanitize_zoom(k: f32) -> f32 {
    if k.is_finite() { k.clamp(MIN_ZOOM, MAX_ZOOM) } else { 1.0 }
}

/// Returns finite anchor `gap` unchanged, or `0.0` when non-finite.
#[inline]
#[doc(hidden)] pub fn sanitize_gap(gap: f32) -> f32 {
    if gap.is_finite() { gap } else { 0.0 }
}

/// The zoom anchored overlay `i` draws at: its anchor's, the product of the `El::scale`s on the
/// anchor's ancestors (through any anchored overlay the anchor is in). It is 1 when the overlay
/// opts out with `El::anchored_unscaled`, or scales itself with `El::scale`, as an app that
/// already zooms its popovers by hand does. `own` reads a node's own `El::scale`.
#[inline]
#[doc(hidden)] pub fn inherited_zoom(nodes: &[Node], i: usize, own: &impl Fn(&Node) -> f32) -> f32 {
    inherited_zoom_inner(nodes, None, i, own, 0)
}

#[inline]
#[doc(hidden)] pub fn inherited_zoom_tree(tree: &types::TreeState, i: usize, own: &impl Fn(&Node) -> f32) -> f32 {
    inherited_zoom_inner_tree(tree, None, i, own, 0)
}

#[inline(never)]
fn inherited_zoom_inner_tree(tree: &types::TreeState, index: Option<&KeyIndex>, i: usize, own: &dyn Fn(&Node) -> f32, depth: usize) -> f32 {
    let k = inherited_zoom_f64_tree(tree, index, i, own, depth);
    if k == 0.0 { 0.0 } else if k.is_nan() { 1.0 } else { k.clamp(f64::from(MIN_ZOOM), f64::from(MAX_ZOOM)) as f32 }
}

#[inline(never)]
fn inherited_zoom_f64_tree(tree: &types::TreeState, index: Option<&KeyIndex>, i: usize, own: &dyn Fn(&Node) -> f32, depth: usize) -> f64 {
    if depth >= MAX_ANCHOR_CHAIN { return 1.0; }
    let n = tree.node(i);
    let Some(a) = n.above.as_ref().filter(|a| !a.unscaled && a.rect.is_none()) else { return 1.0 };
    if n.scale_track() || n.static_scale != 1.0 { return 1.0; }
    let Some(j) = anchor_index_in_tree(tree, index, i, a) else { return 1.0 };
    let (mut k, mut at) = (1.0_f64, tree.parent_of(j));
    while let Some(p) = at {
        let pn = tree.node(p);
        let s = own(pn);
        if s == 0.0 { return 0.0; }
        if s.is_finite() && s > 0.0 { k *= f64::from(s); }
        if pn.above.is_some() {
            if k == 0.0 { return 0.0; }
            let pk = inherited_zoom_f64_tree(tree, index, p, own, depth + 1);
            return if pk == 0.0 { 0.0 } else if pk > 0.0 { k * pk } else { k };
        }
        at = pn.parent();
    }
    k
}

#[inline(never)]
fn inherited_zoom_inner(nodes: &[Node], index: Option<&KeyIndex>, i: usize, own: &dyn Fn(&Node) -> f32, depth: usize) -> f32 {
    let k = inherited_zoom_f64(nodes, index, i, own, depth);
    if k == 0.0 {
        0.0
    } else if k.is_nan() {
        1.0
    } else {
        k.clamp(f64::from(MIN_ZOOM), f64::from(MAX_ZOOM)) as f32
    }
}

#[inline(never)]
fn inherited_zoom_f64(nodes: &[Node], index: Option<&KeyIndex>, i: usize, own: &dyn Fn(&Node) -> f32, depth: usize) -> f64 {
    if depth >= MAX_ANCHOR_CHAIN { return 1.0; }
    let n = &nodes[i];
    let Some(a) = n.above.as_ref().filter(|a| !a.unscaled && a.rect.is_none()) else { return 1.0 };
    if n.scale_track() || n.static_scale != 1.0 {
        return 1.0;
    }
    let Some(j) = anchor_index_in(nodes, index, i, a) else { return 1.0 };
    let mut k = 1.0_f64;
    let mut at = nodes[j].parent();
    while let Some(p) = at {
        let s = own(&nodes[p]);
        if s == 0.0 {
            return 0.0;
        }
        if s.is_finite() && s > 0.0 {
            k *= f64::from(s);
        }
        if nodes[p].above.is_some() {
            if k == 0.0 {
                return 0.0;
            }
            let parent_k = inherited_zoom_f64(nodes, index, p, own, depth + 1);
            if parent_k == 0.0 {
                return 0.0;
            }
            if parent_k > 0.0 {
                k *= parent_k;
            }
            return k;
        }
        at = nodes[p].parent();
    }
    k
}

/// `t`, node `j`'s layout rect, where its ancestors' `El::scale`s draw it at rest. An anchored
/// ancestor zooms about its own top-left corner.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn zoomed_rect(nodes: &[Node], geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &Virtuals, j: usize, t: [f32; 4], vp: (f32, f32), win: [f32; 4]) -> [f32; 4] { AnchorGeo { nodes: AnchorNodes::Slice(nodes), geom, scrolls, virtuals, vp, win }.zoomed_rect(j, t, 0) }
/// `TreeState` counterpart of [`zoomed_rect`].
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn zoomed_rect_tree(tree: &types::TreeState, geom: types::NodeGeom<'_>, scrolls: &HashMap<NodeId, ScrollState>, virtuals: &Virtuals, j: usize, t: [f32; 4], vp: (f32, f32), win: [f32; 4]) -> [f32; 4] { AnchorGeo { nodes: AnchorNodes::Tree(tree), geom, scrolls, virtuals, vp, win }.zoomed_rect(j, t, 0) }

/// `a` with its gap at zoom `k`; the window margin stays in window points. Placing reads no
/// key, so it has none.
#[doc(hidden)] pub fn zoomed_gap(a: &Anchor, k: f32) -> Anchor {
    let g = sanitize_gap(a.gap) * sanitize_zoom(k);
    Anchor { key: String::new(), gap: sanitize_gap(g), ..*a }
}

/// The point on drawn box `d` that touches its anchor `t`: the middle of the edge facing the
/// anchor, moved along it to the end `a.align` names. The overlay zooms about it, so it grows
/// away from its anchor.
fn attach_point(a: &Anchor, t: [f32; 4], d: [f32; 4]) -> [f32; 2] {
    let along = |lo: f32, hi: f32| match a.align {
        Align::Start => lo,
        Align::Center => (lo + hi) * 0.5,
        Align::End => hi,
    };
    let facing = |lo: f32, hi: f32, t_lo: f32, t_hi: f32| if lo + hi > t_lo + t_hi { lo } else { hi };
    match a.side {
        Side::Top | Side::Bottom => [along(d[0], d[2]), facing(d[1], d[3], t[1], t[3])],
        Side::Left | Side::Right => [facing(d[0], d[2], t[0], t[2]), along(d[1], d[3])],
    }
}

impl RuntimeCore {
    #[inline]
    fn anchor_geo(&self, win: [f32; 4]) -> AnchorGeo<'_> {
        AnchorGeo {
            nodes: AnchorNodes::Tree(&self.tree),
            geom: self.geom(),
            scrolls: &self.scroll.scrolls,
            virtuals: &self.commit.virtuals,
            vp: self.viewport,
            win,
        }
    }

    /// Whether node `i` carries an `El::above` / `El::anchored` anchor.
    #[doc(hidden)] pub fn has_anchor(&self, i: usize) -> bool {
        self.tree.get_node(i).is_some_and(|n| n.above.is_some())
    }

    /// The live anchor element `overlay`'s `El::above` / `El::anchored` points to, if any.
    #[doc(hidden)] pub fn anchor_of(&self, overlay: usize) -> Option<usize> {
        let a = self.tree.get_node(overlay)?.above.as_ref()?;
        anchor_index_live_in_tree(&self.tree, self.key_index(), overlay, a, |j| self.subtree_exiting(j))
    }

    /// Usable window bounds `[x0, y0, x1, y1]` in view points for anchored overlays: full
    /// viewport for `El::anchored_backdrop`, otherwise inset by `safe_area` and any active
    /// `keyboard_inset` or `visible_viewport` band.
    #[doc(hidden)] pub fn anchor_window_bounds(&self, backdrop: bool) -> [f32; 4] {
        if backdrop {
            return clean_viewport_bounds(self.viewport);
        }
        layout::inset_window_bounds(
            self.viewport,
            self.cx_window_size(),
            self.cx_viewport_metrics().visible,
            self.safe_area(),
            self.keyboard_inset(),
            self.host.zoom(),
        )
    }

    /// Resolved boundary rect `[x0, y0, x1, y1]` for anchored overlay `i` during paint,
    /// intersected with the usable window bounds, or those bounds when no boundary is set/found.
    #[doc(hidden)] pub fn anchored_bounds_drawn(&self, i: usize, backdrop: bool) -> [f32; 4] {
        let inset_win = self.anchor_window_bounds(false);
        let win = if backdrop { clean_viewport_bounds(self.viewport) } else { inset_win };
        let Some(b) = boundary_index_live_tree(&self.tree, self.key_index(), i, |idx| self.subtree_exiting(idx)) else {
            return win;
        };
        let d = self.paint.drawn[b];
        let raw = if d != [0.0; 4] {
            let d = self.spatial_offset_xywh(b, d);
            [d[0], d[1], d[0] + d[2], d[1] + d[3]]
        } else {
            let geo = self.anchor_geo(inset_win);
            let t = geo.anchored_target(b, 0);
            let mut r = geo.node_zoomed_rect(b, t, 0);
            let dy = self.root_y_offset();
            r[1] += dy;
            r[3] += dy;
            r
        };
        intersect_bounds(raw, win)
    }

    /// Sets up anchored overlay `i`'s inherited paint state beside anchor `j`: at the anchor's
    /// zoom (see [`inherited_zoom`]), placed and flipped by its zoomed size where the anchor was
    /// drawn, and zooming about the point it attaches at. Its own `prop::OFFSET` and transition
    /// still apply on top; its ancestors' positions and scales don't. Returns
    /// `(target, zoom, bounds)` so an exiting overlay can hold its last valid position if its
    /// anchor unmounts.
    #[doc(hidden)] pub fn anchored_inh(&self, i: usize, j: usize, a: &Anchor, p: &rune_motion::Presented, pinh: &mut Inh, pcold: &mut InhCold) -> ([f32; 4], f32, [f32; 4]) {
        let tracked = |m: &Node| if m.scale_track() { self.scene.get(m.id, P_SCALE).unwrap_or(m.static_scale) } else { m.static_scale };
        let k = sanitize_zoom(inherited_zoom_inner_tree(&self.tree, self.key_index(), i, &tracked, 0));
        let inset_win = self.anchor_window_bounds(false);
        let d = self.paint.drawn[j];
        let target = if d != [0.0; 4] {
            let d = self.spatial_offset_xywh(j, d);
            [d[0], d[1], d[0] + d[2], d[1] + d[3]]
        } else {
            let geo = self.anchor_geo(inset_win);
            let t = geo.anchored_target(j, 0);
            let mut r = if k == 1.0 { t } else { geo.zoomed_rect(j, t, 0) };
            let dy = self.root_y_offset();
            r[1] += dy;
            r[3] += dy;
            r
        };
        let bounds = self.anchored_bounds_drawn(i, a.backdrop);
        let motion = self.tree.node(j).parent().and_then(|jp| self.paint.inh_scratch.get(jp)).map_or(ScaleMotion::Still, |h| h.scale_motion);
        self.anchored_inh_at(i, a, target, k, bounds, motion, p, pinh, pcold);
        (target, k, bounds)
    }

    /// Variant of [`Self::anchored_inh`] for isolated scaled paint passes where `drawn` holds
    /// geometry scaled by `scale_ratio = target_scale / self.env.scale`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn anchored_inh_scaled(&self, i: usize, j: usize, a: &Anchor, p: &rune_motion::Presented, scale_ratio: f32, pinh: &mut Inh, pcold: &mut InhCold) -> f32 {
        let sr = if scale_ratio.is_finite() && scale_ratio > 0.0 { scale_ratio } else { 1.0 };
        let tracked = |m: &Node| if m.scale_track() { self.scene.get(m.id, P_SCALE).unwrap_or(m.static_scale) } else { m.static_scale };
        let base_k = sanitize_zoom(inherited_zoom_inner_tree(&self.tree, self.key_index(), i, &tracked, 0));
        let inset_win = self.anchor_window_bounds(false);
        let d = self.paint.drawn[j];
        let target = if d != [0.0; 4] { [d[0], d[1], d[0] + d[2], d[1] + d[3]] } else {
            let geo = self.anchor_geo(inset_win);
            let t = geo.anchored_target(j, 0);
            let mut r = if base_k == 1.0 { t } else { geo.zoomed_rect(j, t, 0) };
            let dy = self.root_y_offset();
            r[1] += dy;
            r[3] += dy;
            r.map(|v| v * sr)
        };
        let bounds = self.anchored_bounds_drawn_scaled(i, a.backdrop, inset_win, sr);
        let k = sanitize_zoom((base_k * sr).min(MAX_ZOOM));
        self.anchored_inh_at(i, a, target, k, bounds, ScaleMotion::Still, p, pinh, pcold);
        k
    }

    #[doc(hidden)] pub fn anchored_bounds_drawn_scaled(&self, i: usize, backdrop: bool, inset_win: [f32; 4], scale_ratio: f32) -> [f32; 4] {
        let sr = if scale_ratio.is_finite() && scale_ratio > 0.0 { scale_ratio } else { 1.0 };
        let win = (if backdrop { clean_viewport_bounds(self.viewport) } else { inset_win }).map(|v| v * sr);
        match boundary_index_live_tree(&self.tree, self.key_index(), i, |idx| self.subtree_exiting(idx)) {
            None => win,
            Some(b) => {
                let bd = self.paint.drawn[b];
                let raw = if bd != [0.0; 4] { [bd[0], bd[1], bd[0] + bd[2], bd[1] + bd[3]] } else {
                    let geo = self.anchor_geo(inset_win);
                    let t = geo.anchored_target(b, 0);
                    let mut r = geo.node_zoomed_rect(b, t, 0);
                    let dy = self.root_y_offset();
                    r[1] += dy;
                    r[3] += dy;
                    r.map(|v| v * sr)
                };
                intersect_bounds(raw, win)
            }
        }
    }

    /// Variant of [`Self::anchored_inh`] for an explicit-rect anchor (`El::anchored_rect`), placed
    /// at window scale (`k = 1.0`, `ScaleMotion::Still`) against `raw_target` shifted by
    /// `root_y_offset()`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn anchored_inh_rect(&self, i: usize, a: &Anchor, raw_target: [f32; 4], p: &rune_motion::Presented, pinh: &mut Inh, pcold: &mut InhCold) -> ([f32; 4], f32, [f32; 4]) {
        let dy = self.root_y_offset();
        let target = [raw_target[0], raw_target[1] + dy, raw_target[2], raw_target[3] + dy];
        let bounds = self.anchored_bounds_drawn(i, a.backdrop);
        self.anchored_inh_at(i, a, target, 1.0, bounds, ScaleMotion::Still, p, pinh, pcold);
        (target, 1.0, bounds)
    }

    /// Variant of [`Self::anchored_inh_scaled`] for an explicit-rect anchor (`El::anchored_rect`).
    /// Scales `margin` alongside target, bounds, and gap, and returns `None` if scaling overflows
    /// finite bounds so callers suppress the overlay cleanly.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn anchored_inh_rect_scaled(&self, i: usize, a: &Anchor, raw_target: [f32; 4], p: &rune_motion::Presented, scale_ratio: f32, pinh: &mut Inh, pcold: &mut InhCold) -> Option<f32> {
        if !scale_ratio.is_finite() || scale_ratio <= 0.0 {
            return None;
        }
        let inset_win = self.anchor_window_bounds(false);
        let dy = self.root_y_offset();
        let target = [raw_target[0], raw_target[1] + dy, raw_target[2], raw_target[3] + dy].map(|v| v * scale_ratio);
        if !rect_all_finite(target) {
            return None;
        }
        let bounds = self.anchored_bounds_drawn_scaled(i, a.backdrop, inset_win, scale_ratio);
        if !rect_all_finite(bounds) {
            return None;
        }
        let scaled_margin = a.effective_margin() * scale_ratio;
        let scaled_a = Anchor {
            key: String::new(),
            margin: if scaled_margin.is_finite() { scaled_margin } else { Anchor::DEFAULT_MARGIN },
            ..*a
        };
        let k = sanitize_zoom(scale_ratio);
        self.anchored_inh_at(i, &scaled_a, target, k, bounds, ScaleMotion::Still, p, pinh, pcold);
        Some(k)
    }

    /// Places anchored overlay `i` against a resolved `(target, k, bounds)` rect, zoom and bounds.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn anchored_inh_at(&self, i: usize, a: &Anchor, target: [f32; 4], k: f32, bounds: [f32; 4], motion: ScaleMotion, p: &rune_motion::Presented, pinh: &mut Inh, pcold: &mut InhCold) {
        let k = sanitize_zoom(k);
        let zoomed;
        let a = if k == 1.0 && a.gap.is_finite() { a } else { zoomed = zoomed_gap(a, k); &zoomed };
        let bounds = if rect_all_finite(bounds) { bounds } else { self.anchor_window_bounds(a.backdrop) };
        let target = if rect_all_finite(target) { target } else { [bounds[0], bounds[1], bounds[0], bounds[1]] };
        let w_raw = p.rect.w * k;
        let h_raw = p.rect.h * k;
        let w = if w_raw.is_finite() { w_raw.max(0.0) } else { 0.0 };
        let h = if h_raw.is_finite() { h_raw.max(0.0) } else { 0.0 };
        let (ax, ay, _, _) = anchor_position(a, target, (w, h), bounds);
        let s = self.env.scale;
        let (ax, ay) = if ax.is_finite() && ay.is_finite() && s > 0.0 && s.is_finite() {
            let (gx, gy) = (grid(ax, s), grid(ay, s));
            if gx.is_finite() && gy.is_finite() { (gx, gy) } else { (ax, ay) }
        } else {
            (ax, ay)
        };
        let (ax, ay) = (
            if ax.is_finite() { ax } else { bounds[0] },
            if ay.is_finite() { ay } else { bounds[1] },
        );
        let pivot = attach_point(a, target, [ax, ay, ax + w, ay + h]);
        let pivot = if pivot[0].is_finite() && pivot[1].is_finite() { pivot } else { [ax, ay] };
        let world = self.scene.world(self.tree.node(i).id).unwrap_or(p.rect);
        let (wx, wy) = (
            if world.x.is_finite() { world.x } else { 0.0 },
            if world.y.is_finite() { world.y } else { 0.0 },
        );
        (pinh.rigid, pcold.snap_steady, pcold.snap_contain, pcold.snap_offset, pcold.snap_layer, pcold.snap_parent) = ([0.0; 2], [0.0; 2], [0.0; 2], [0.0; 2], 0, None);
        pcold.clear_scroll_snap();
        // Snap the anchored overlay and its subtree as one rigid unit at (ax, ay) (for both k == 1
        // and scaled anchors) so its box, icons, shapes, and text baselines move by one shared
        // round([ax, ay] * s) shift across scroll, resize, zoom settle, and re-commits.
        pinh.rigid = [ax, ay];
        if k == 1.0 {
            let dx = ax - wx;
            let dy = ay - wy;
            (pinh.dx, pinh.dy) = (if dx.is_finite() { dx } else { 0.0 }, if dy.is_finite() { dy } else { 0.0 });
            (pcold.anchor, pcold.anchor_to) = ([0.0; 2], [0.0; 2]);
            pcold.still = (1.0, [0.0; 2], [0.0; 2]);
            pcold.held = (1.0, [0.0; 2], [0.0; 2]);
            pinh.set_held_moving(false);
            pcold.scale_target = 1.0;
            pcold.scale_lands_at_one = true;
            pinh.set_scale_tracked(false);
            return;
        }
        let dx = pivot[0] + (ax - pivot[0]) / k - wx;
        let dy = pivot[1] + (ay - pivot[1]) / k - wy;
        pinh.dx = if dx.is_finite() { dx } else { 0.0 };
        pinh.dy = if dy.is_finite() { dy } else { 0.0 };
        (pcold.anchor, pcold.anchor_to) = (pivot, pivot);
        // Text rasterizes as the anchor's does: crisp at the zoom once it rests.
        pinh.scale_motion = pinh.scale_motion.max(motion);
        pcold.still = if pinh.scale_motion == ScaleMotion::Still { (k, pivot, pivot) } else { (1.0, [0.0; 2], [0.0; 2]) };
        pcold.held = if pinh.scale_motion != ScaleMotion::Moving { (k, pivot, pivot) } else { (1.0, [0.0; 2], [0.0; 2]) };
        pinh.set_held_moving(pinh.scale_motion == ScaleMotion::Moving);
        pcold.scale_target = k;
        pcold.scale_lands_at_one = false;
        pinh.set_scale_tracked(false);
    }
}
