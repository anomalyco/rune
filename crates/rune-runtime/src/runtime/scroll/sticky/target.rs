//! Pre-paint sticky shift calculation along a node's ancestor chain.

use super::*;

fn ancestors_through(
    nodes: &[Node],
    start: usize,
    stop: usize,
) -> impl Iterator<Item = usize> + '_ {
    std::iter::successors(Some(start), |&u| nodes[u].parent())
        .take_while(move |&u| u != stop)
        .chain(std::iter::once(stop))
}

fn ancestors_through_tree(
    tree: &types::TreeState,
    start: usize,
    stop: usize,
) -> impl Iterator<Item = usize> + '_ {
    std::iter::successors(Some(start), |&u| tree.parent_of(u))
        .take_while(move |&u| u != stop)
        .chain(std::iter::once(stop))
}

#[inline]
fn target_of(tree: &types::TreeState, geom: types::NodeGeom<'_>, i: usize) -> [f32; 4] {
    geom.target_of(tree.node(i), geom.origin(i))
}

/// `TreeState` counterpart of [`sticky_horizontal_axis`].
pub(super) fn sticky_horizontal_axis_tree(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    scrolls: &HashMap<NodeId, ScrollState>,
    (a, p, s): (usize, usize, usize),
    (edge, inset): (StickyEdge, f32),
    anc_dx: f32,
) -> (f32, f32, f32, f32) {
    let ox: f32 = ancestors_through_tree(tree, p, s)
        .filter(|&u| tree.node(u).scroll.is_some())
        .filter_map(|u| scrolls.get(&tree.node(u).id).map(|st| st.x.shift() as f32))
        .sum::<f32>()
        - anc_dx;
    let st = target_of(tree, geom, s);
    let (st_x, band_w) = (st[0], st[2] - st[0]);
    let (box_left, box_right) = if p == s {
        (f32::NEG_INFINITY, f32::INFINITY)
    } else {
        let pins = geom.inset(tree.node(p));
        let pt = target_of(tree, geom, p);
        (pt[0] - st_x - ox + pins[0], pt[2] - st_x - ox - pins[2])
    };
    let at = target_of(tree, geom, a);
    let (left, right) = (at[0] - st_x - ox, at[2] - st_x - ox);
    let frame = [f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, 0.0, band_w, box_left, box_right];
    (left, right, band_w, shift(edge, inset, [0.0, 0.0, left, right], frame))
}

/// `TreeState` counterpart of [`sticky_vertical_axis`].
#[allow(clippy::too_many_arguments)]
pub(super) fn sticky_vertical_axis_tree(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    scrolls: &HashMap<NodeId, ScrollState>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    (a, p, s): (usize, usize, usize),
    (edge, inset, tail): (StickyEdge, f32, bool),
    (use_pinned, anc_dy): (bool, f32),
    p_origin: f64,
) -> (f32, f32, f32, f32) {
    let oy: f64 = ancestors_through_tree(tree, p, s)
        .filter(|&u| tree.node(u).scroll.is_some())
        .filter_map(|u| scrolls.get(&tree.node(u).id).map(|st| if use_pinned && st.pinned() { st.max } else { st.offset }))
        .sum::<f64>()
        - f64::from(anc_dy);
    let st = target_of(tree, geom, s);
    let (st_y, band_h) = (st[1], st[3] - st[1]);
    let mut band_top = 0.0f32;
    let pn = tree.node(p);
    let (box_top, box_bottom) = if p == s {
        (f32::NEG_INFINITY, f32::INFINITY)
    } else if let Some((v, row_idx, depth, sec_start, sec_end)) =
        virtual_sticky_section_tree(tree, virtuals, a, p, edge)
    {
        let pins = geom.inset(pn);
        let base = f64::from(target_of(tree, geom, p)[1] - st_y) + f64::from(pins[1] - v.taffy_before()) + p_origin;
        if depth > 0 {
            band_top = virtual_sticky_stack_inset_tree(tree, None, v, a, p, row_idx, depth, |an| geom.h(tree.node(an)));
        }
        ((base + (sec_start - oy)) as f32, (base + (sec_end - oy)) as f32)
    } else {
        let pins = geom.inset(pn);
        let p_extra = if pn.virtual_list() {
            virtuals.get(pn.path.as_str()).filter(|v| !v.horizontal).map_or(0.0, crate::el::virtual_list::VirtualList::layout_extent_correction)
        } else {
            0.0
        };
        let pt = target_of(tree, geom, p);
        ((f64::from(pt[1] - st_y + pins[1]) + (p_origin - oy)) as f32, (f64::from(pt[3] - st_y - pins[3]) + (p_origin + p_extra - oy)) as f32)
    };
    let origin = p_origin + if pn.virtual_list() {
        virtuals.get(pn.path.as_str()).map_or(0.0, |v| v.layout_origin)
    } else {
        0.0
    };
    let top = (f64::from(target_of(tree, geom, a)[1] - st_y) + (origin - oy)) as f32;
    let bottom = top + geom.h(tree.node(a));
    let frame = [band_top, band_h, box_top, box_bottom, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY];
    let dy = shift(edge, if tail { inset - (bottom - top) } else { inset }, [top, bottom, 0.0, 0.0], frame);
    (top, bottom, band_h, dy)
}

/// Viewport-relative horizontal `(left, right, band_w, dx)` for sticky node `a` (child of `p`,
/// inside horizontal scroll viewport `s`), accounting for `anc_dx` accumulated from sticky
/// ancestors strictly below `s`.
pub(super) fn sticky_horizontal_axis(
    nodes: &[Node],
    geom: types::NodeGeom<'_>,
    scrolls: &HashMap<NodeId, ScrollState>,
    (a, p, s): (usize, usize, usize),
    (edge, inset): (StickyEdge, f32),
    anc_dx: f32,
) -> (f32, f32, f32, f32) {
    let ox: f32 = ancestors_through(nodes, p, s)
        .filter(|&u| nodes[u].scroll.is_some())
        .filter_map(|u| scrolls.get(&nodes[u].id).map(|st| st.x.shift() as f32))
        .sum::<f32>()
        - anc_dx;
    let st = geom.target(nodes, s);
    let st_x = st[0];
    let band_w = st[2] - st_x;
    let (box_left, box_right) = if p == s {
        (f32::NEG_INFINITY, f32::INFINITY)
    } else {
        let pins = geom.inset(&nodes[p]);
        let pt = geom.target(nodes, p);
        (
            pt[0] - st_x - ox + pins[0],
            pt[2] - st_x - ox - pins[2],
        )
    };
    let at = geom.target(nodes, a);
    let left = at[0] - st_x - ox;
    let right = at[2] - st_x - ox;
    let frame = [
        f32::NEG_INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::INFINITY,
        0.0,
        band_w,
        box_left,
        box_right,
    ];
    (
        left,
        right,
        band_w,
        shift(edge, inset, [0.0, 0.0, left, right], frame),
    )
}

/// Viewport-relative vertical `(top, bottom, band_h, dy)` for sticky node `a` (child of `p`,
/// inside vertical scroll viewport `s`), accounting for `anc_dy` accumulated from sticky ancestors
/// strictly below `s`.
pub(super) fn sticky_vertical_axis(
    nodes: &[Node],
    geom: types::NodeGeom<'_>,
    scrolls: &HashMap<NodeId, ScrollState>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    (a, p, s): (usize, usize, usize),
    (edge, inset, tail): (StickyEdge, f32, bool),
    (use_pinned, anc_dy): (bool, f32),
) -> (f32, f32, f32, f32) {
    let oy: f64 = ancestors_through(nodes, p, s)
        .filter(|&u| nodes[u].scroll.is_some())
        .filter_map(|u| {
            scrolls.get(&nodes[u].id).map(|st| {
                if use_pinned && st.pinned() {
                    st.max
                } else {
                    st.offset
                }
            })
        })
        .sum::<f64>()
        - f64::from(anc_dy);
    let st = geom.target(nodes, s);
    let st_y = st[1];
    let band_h = st[3] - st_y;
    let p_origin = if p == s {
        0.0
    } else {
        virtual_layout_origin_between_in(nodes, virtuals, p, Some(s))
    };
    let mut band_top = 0.0f32;
    let (box_top, box_bottom) = if p == s {
        (f32::NEG_INFINITY, f32::INFINITY)
    } else if let Some((v, row_idx, depth, sec_start, sec_end)) =
        super::virtual_stack::virtual_sticky_section(nodes, virtuals, a, p, edge)
    {
        let pins = geom.inset(&nodes[p]);
        let base =
            f64::from(geom.target(nodes, p)[1] - st_y) + f64::from(pins[1] - v.taffy_before()) + p_origin;
        if depth > 0 {
            band_top = super::virtual_stack::virtual_sticky_stack_inset(nodes, None, v, a, p, row_idx, depth, |an| {
                geom.h(&nodes[an])
            });
        }
        (
            (base + (sec_start - oy)) as f32,
            (base + (sec_end - oy)) as f32,
        )
    } else {
        let pins = geom.inset(&nodes[p]);
        let p_extra = if nodes[p].virtual_list() {
            virtuals
                .get(nodes[p].path.as_str())
                .filter(|v| !v.horizontal)
                .map_or(
                    0.0,
                    crate::el::virtual_list::VirtualList::layout_extent_correction,
                )
        } else {
            0.0
        };
        let pt = geom.target(nodes, p);
        (
            (f64::from(pt[1] - st_y + pins[1]) + (p_origin - oy)) as f32,
            (f64::from(pt[3] - st_y - pins[3]) + (p_origin + p_extra - oy)) as f32,
        )
    };
    let origin = p_origin
        + if nodes[p].virtual_list() {
            virtuals
                .get(nodes[p].path.as_str())
                .map_or(0.0, |v| v.layout_origin)
        } else {
            0.0
        };
    let top = (f64::from(geom.target(nodes, a)[1] - st_y) + (origin - oy)) as f32;
    let bottom = top + geom.h(&nodes[a]);
    let frame = [
        band_top,
        band_h,
        box_top,
        box_bottom,
        f32::NEG_INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::INFINITY,
    ];
    let dy = shift(
        edge,
        if tail { inset - (bottom - top) } else { inset },
        [top, bottom, 0.0, 0.0],
        frame,
    );
    (top, bottom, band_h, dy)
}

/// Total sticky shift `[dx, dy]` on node `j` and its ancestors (up to any `El::above` boundary)
/// from `nodes`'s laid-out rects and `scrolls`, evaluated top-down so nested sticky ancestors
/// within the same scroll viewport compose without double-counting.
#[doc(hidden)]
pub fn target_shift(
    nodes: &[Node],
    geom: types::NodeGeom<'_>,
    scrolls: &HashMap<NodeId, ScrollState>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    j: usize,
) -> [f32; 2] {
    let up = std::iter::successors(Some(j), |&p| {
        nodes[p].parent().filter(|_| nodes[p].above.is_none())
    });
    if !up.clone().any(|a| nodes[a].sticky.is_some()) {
        return [0.0; 2];
    }
    let mut chain: Vec<(usize, [f32; 2])> = up.map(|a| (a, [0.0; 2])).collect();
    chain.reverse();
    let mut cur = [0.0; 2];
    for idx in 1..chain.len() {
        let (a, p, p_shift) = (chain[idx].0, chain[idx - 1].0, cur);
        if let Some(st) = nodes[a].sticky.as_ref() {
            if let Some((raw, inset)) = st.horizontal()
                && let Some(si) = (0..idx).rev().find(|&k| {
                    let u = chain[k].0;
                    nodes[u].scroll.is_some() && nodes[u].scroll_axes.x()
                })
            {
                let edge = resolve_horizontal_edge(nodes, a, raw);
                let anc_dx = p_shift[0] - chain[si].1[0];
                cur[0] += sticky_horizontal_axis(
                    nodes,
                    geom,
                    scrolls,
                    (a, p, chain[si].0),
                    (edge, inset),
                    anc_dx,
                )
                .3;
            }
            if let Some((edge, inset, tail)) = st.vertical()
                && let Some(si) = (0..idx).rev().find(|&k| {
                    let u = chain[k].0;
                    nodes[u].scroll.is_some() && nodes[u].scroll_axes.y()
                })
            {
                let anc_dy = p_shift[1] - chain[si].1[1];
                cur[1] += sticky_vertical_axis(
                    nodes,
                    geom,
                    scrolls,
                    virtuals,
                    (a, p, chain[si].0),
                    (edge, inset, tail),
                    (false, anc_dy),
                )
                .3;
            }
        }
        chain[idx].1 = cur;
    }
    cur
}

/// `TreeState` counterpart of [`target_shift`].
#[doc(hidden)]
pub fn target_shift_tree(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    scrolls: &HashMap<NodeId, ScrollState>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    j: usize,
) -> [f32; 2] {
    let up = std::iter::successors(Some(j), |&p| {
        let n = tree.node(p);
        n.parent().filter(|_| n.above.is_none())
    });
    if !up.clone().any(|a| tree.node(a).sticky.is_some()) {
        return [0.0; 2];
    }
    let mut chain: Vec<(usize, [f32; 2])> = up.map(|a| (a, [0.0; 2])).collect();
    chain.reverse();
    let mut cur = [0.0; 2];
    for idx in 1..chain.len() {
        let (a, p, p_shift) = (chain[idx].0, chain[idx - 1].0, cur);
        if let Some(st) = tree.node(a).sticky.as_ref() {
            if let Some((raw, inset)) = st.horizontal()
                && let Some(si) = (0..idx).rev().find(|&k| {
                    let u = tree.node(chain[k].0);
                    u.scroll.is_some() && u.scroll_axes.x()
                })
            {
                let edge = resolve_horizontal_edge_tree(tree, a, raw);
                let anc_dx = p_shift[0] - chain[si].1[0];
                cur[0] += sticky_horizontal_axis_tree(tree, geom, scrolls, (a, p, chain[si].0), (edge, inset), anc_dx).3;
            }
            if let Some((edge, inset, tail)) = st.vertical()
                && let Some(si) = (0..idx).rev().find(|&k| {
                    let u = tree.node(chain[k].0);
                    u.scroll.is_some() && u.scroll_axes.y()
                })
            {
                let s = chain[si].0;
                let anc_dy = p_shift[1] - chain[si].1[1];
                let p_origin = if p == s {
                    0.0
                } else {
                    crate::runtime::motion::tracks::virtual_layout_origin_between_tree(tree, virtuals, p, Some(s))
                };
                cur[1] += sticky_vertical_axis_tree(tree, geom, scrolls, virtuals, (a, p, s), (edge, inset, tail), (false, anc_dy), p_origin).3;
            }
        }
        chain[idx].1 = cur;
    }
    cur
}
