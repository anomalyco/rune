//! `El::ride_bottom` spine links and shift helpers for [`super::enclosing_growth`].
//!
//! Mirrors [`crate::runtime::motion::growth_rows`] so projected virtual-list windows match the
//! exact `RowBottom::Move` translation applied during paint while staying out of the hot path
//! when no ancestor carries `ride_bottom`.

use super::*;
use crate::el::RowBottom;
use crate::runtime::commit::apply::growth::nested::{compute_nested_growth_deficit_with, compute_nested_growth_deficit_with_tree};
use crate::runtime::motion::growth_rows::ride_bottom_total_shift;

#[derive(Clone, Copy)]
pub(super) enum GrowthNodes<'a> {
    Slice(&'a [Node]),
    Tree(&'a types::TreeState),
}

impl<'a> GrowthNodes<'a> {
    #[inline] pub(super) fn is_alive(self, i: usize) -> bool { match self { Self::Slice(n) => i < n.len(), Self::Tree(t) => t.is_alive(i) } }
    #[inline] pub(super) fn live_len(self) -> usize { match self { Self::Slice(n) => n.len(), Self::Tree(t) => t.live_len() } }
    #[inline] pub(super) fn node(self, i: usize) -> &'a Node { match self { Self::Slice(n) => &n[i], Self::Tree(t) => t.node(i) } }
    #[inline] pub(super) fn target(self, geom: types::NodeGeom<'_>, i: usize) -> [f32; 4] { let n = self.node(i); geom.target_of(n, geom.origin(i)) }
    #[inline] pub(super) fn subtree_end_slice(self, c: usize) -> usize {
        match self {
            Self::Slice(n) => {
                let mut end = c + 1;
                while end < n.len() && n[end].parent().is_some_and(|par| par >= c) { end += 1; }
                end
            }
            Self::Tree(_) => 0,
        }
    }
    #[inline] pub(super) fn has_direct_child_id(self, c: usize, c_end: usize, id: NodeId) -> bool {
        match self {
            Self::Slice(n) => n[c + 1..c_end].iter().any(|m| m.parent() == Some(c) && m.id == id),
            Self::Tree(t) if t.topo_is_synced() => t.children(c).any(|p| t.node(p).id == id),
            Self::Tree(t) => t.walk_nodes().any(|(_, m)| m.parent() == Some(c) && m.id == id),
        }
    }
    #[inline] pub(super) fn for_each_child_before(self, c: usize, stop: usize, mut f: impl FnMut(usize, &'a Node)) {
        match self {
            Self::Slice(n) => for p in c + 1..stop { if n[p].parent() == Some(c) { f(p, &n[p]); } },
            Self::Tree(t) if t.topo_is_synced() => for p in t.children(c) { if p == stop { break; } f(p, t.node(p)); },
            Self::Tree(t) => for (p, m) in t.walk_nodes() { if p == stop { break; } if m.parent() == Some(c) { f(p, m); } },
        }
    }
    #[inline] pub(super) fn for_each_child(self, c: usize, mut f: impl FnMut(usize, &'a Node)) -> usize {
        match self {
            Self::Slice(n) => {
                let mut p = c + 1;
                while p < n.len() && n[p].parent().is_some_and(|par| par >= c) {
                    if n[p].parent() == Some(c) { f(p, &n[p]); }
                    p += 1;
                }
                p
            }
            Self::Tree(t) if t.topo_is_synced() => { for p in t.children(c) { f(p, t.node(p)); } 0 }
            Self::Tree(t) => { for (p, m) in t.walk_nodes() { if m.parent() == Some(c) { f(p, m); } } 0 }
        }
    }
}

/// One ancestor non-instant `.growth(...)` stack and direct in-flow row above a virtual list.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct GrowthRowLink<'a> {
    #[doc(hidden)] pub stack_path: &'a str,
    #[doc(hidden)] pub row_path: &'a str,
    #[doc(hidden)] pub virtual_mount: bool,
    #[doc(hidden)] pub is_ride_stop: bool,
}

/// Owned counterpart of [`GrowthRowLink`] stored inside [`OwnedGrowthLink`].
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct OwnedGrowthRowLink {
    #[doc(hidden)] pub stack_path: String,
    #[doc(hidden)] pub row_path: String,
    #[doc(hidden)] pub virtual_mount: bool,
    #[doc(hidden)] pub is_ride_stop: bool,
}

/// One ancestor `El::ride_bottom` (`RowBottom::Move`) element above a virtual list.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct RideBottomLink<'a> {
    #[doc(hidden)] pub path: &'a str,
    #[doc(hidden)] pub min_top_bits: u32,
}

/// Owned counterpart of [`RideBottomLink`] stored inside [`OwnedGrowthLink`].
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct OwnedRideBottomLink {
    #[doc(hidden)] pub path: String,
    #[doc(hidden)] pub min_top_bits: u32,
}

/// One ancestor growth-row and/or `RowBottom::Move` node between a vertical scroll viewport and
/// a descendant `El`, forming a stack-allocated linked list during windowing.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct GrowthLink<'a> {
    #[doc(hidden)] pub row: Option<GrowthRowLink<'a>>,
    #[doc(hidden)] pub ride: Option<RideBottomLink<'a>>,
    #[doc(hidden)] pub prev: EnclosingGrowth<'a>,
}

/// Owned counterpart of [`GrowthLink`] stored inside `OwnedScrollCtx` for memo-kept lists.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct OwnedGrowthLink {
    #[doc(hidden)] pub row: Option<OwnedGrowthRowLink>,
    #[doc(hidden)] pub ride: Option<OwnedRideBottomLink>,
}

/// Borrowed spine of enclosing non-instant `.growth(...)` rows and `RowBottom::Move` riders
/// between the vertical scroll viewport and the current `El`, ordered innermost-first.
#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub enum EnclosingGrowth<'a> {
    #[default]
    Empty,
    Linked(&'a GrowthLink<'a>),
    Slice(&'a [OwnedGrowthLink]),
}

impl<'a> EnclosingGrowth<'a> {
    #[inline]
    #[doc(hidden)] pub const fn is_empty(self) -> bool {
        match self {
            Self::Empty => true,
            Self::Linked(_) => false,
            Self::Slice(s) => s.is_empty(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn for_each(
        self,
        mut f: impl FnMut(Option<GrowthRowLink<'a>>, Option<RideBottomLink<'a>>),
    ) {
        let mut cur = self;
        loop {
            match cur {
                Self::Empty => break,
                Self::Linked(link) => {
                    f(link.row, link.ride);
                    cur = link.prev;
                }
                Self::Slice(slice) => {
                    for item in slice {
                        let row = item.row.as_ref().map(|r| GrowthRowLink {
                            stack_path: r.stack_path.as_str(),
                            row_path: r.row_path.as_str(),
                            virtual_mount: r.virtual_mount,
                            is_ride_stop: r.is_ride_stop,
                        });
                        let ride = item.ride.as_ref().map(|r| RideBottomLink {
                            path: r.path.as_str(),
                            min_top_bits: r.min_top_bits,
                        });
                        f(row, ride);
                    }
                    break;
                }
            }
        }
    }

    #[doc(hidden)] pub fn to_owned_vec(self) -> Vec<OwnedGrowthLink> {
        let mut out = Vec::new();
        self.for_each(|row, ride| {
            out.push(OwnedGrowthLink {
                row: row.map(|r| OwnedGrowthRowLink {
                    stack_path: r.stack_path.to_owned(),
                    row_path: r.row_path.to_owned(),
                    virtual_mount: r.virtual_mount,
                    is_ride_stop: r.is_ride_stop,
                }),
                ride: ride.map(|r| OwnedRideBottomLink {
                    path: r.path.to_owned(),
                    min_top_bits: r.min_top_bits,
                }),
            });
        });
        out
    }
}

/// Innermost unresolved `RowBottom::Move` encountered during a bottom-up tree walk.
#[derive(Clone, Copy)]
pub(super) struct PendingTreeRide {
    pub(super) ride_idx: usize,
    pub(super) min_top_bits: u32,
    pub(super) dy_before: f64,
}

/// Innermost unresolved `RowBottom::Move` encountered during a pre-layout spine walk.
#[derive(Clone, Copy)]
pub(super) struct PendingPrelayoutRide<'a> {
    pub(super) ride_path: &'a str,
    pub(super) min_top_bits: u32,
    pub(super) dy_before: f64,
    pub(super) outer_dy_before: f64,
    pub(super) had_base_before: bool,
}

#[inline]
pub(super) fn node_ride_move(node: &Node) -> Option<u32> {
    match node.cold.get().and_then(|c| c.ride_bottom)? {
        RowBottom::Move { min_top_bits } => Some(min_top_bits),
        RowBottom::Stretch => None,
    }
}

/// Matches `growth_rows::cold::is_growth_row_stop` on node metadata (excluding `paint.row_h`).
#[inline]
pub(super) fn is_node_ride_stop(node: &Node) -> bool {
    node.growth.is_none()
        && !node.cold.get().is_some_and(|c| c.ride_bottom == Some(RowBottom::Stretch))
}

#[inline]
pub(super) fn ride_nested_deficit(
    nodes: &[Node],
    geom: types::NodeGeom<'_>,
    motion: &tracks::MotionState,
    ride_idx: usize,
    virtuals: Option<&HashMap<String, crate::el::virtual_list::VirtualList>>,
) -> f32 {
    if motion.stacks.len() <= 1 || ride_idx >= nodes.len() {
        return 0.0;
    }
    let stack_deficit = |idx: usize, stack: &Stack| {
        let t = geom.target(nodes, idx);
        f64::from((t[3] - t[1]).max(0.0))
            - tracks::MotionState::stack_presented_h(stack, &stack.order, &motion.grows)
    };
    compute_nested_growth_deficit_with(
        nodes,
        nodes.len(),
        geom,
        motion,
        |n| match virtuals {
            Some(vs) => n.virtual_list()
                && (n.growth.is_none()
                    || !vs.get(n.path.as_str()).is_some_and(crate::el::virtual_list::VirtualList::uses_growth_rows)),
            None => n.virtual_list() && !motion.stacks.contains_key(&n.id),
        },
        |n| n.geom_flags.is_exiting(),
        stack_deficit,
        ride_idx,
    )
    .0 as f32
}

/// Visits already-closing rows and rows removed in the current commit (still in `stack.order`
/// / `motion.grows`, absent from `c`'s new direct children, and not yet inserted into
/// `stack.closing` before `apply_growth_stack` runs), yielding `(old_id, eff_h)` with
/// `stack.nested_deficits` subtracted for newly closing rows to match `apply/growth.rs`.
#[inline]
pub(super) fn ride_nested_deficit_tree(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    motion: &tracks::MotionState,
    ride_idx: usize,
    virtuals: Option<&HashMap<String, crate::el::virtual_list::VirtualList>>,
) -> f32 {
    if motion.stacks.len() <= 1 || !tree.is_alive(ride_idx) {
        return 0.0;
    }
    compute_nested_growth_deficit_with_tree(
        tree,
        tree.slot_cap(),
        geom,
        motion,
        |n| match virtuals {
            Some(vs) => n.virtual_list()
                && (n.growth.is_none()
                    || !vs.get(n.path.as_str()).is_some_and(crate::el::virtual_list::VirtualList::uses_growth_rows)),
            None => n.virtual_list() && !motion.stacks.contains_key(&n.id),
        },
        |n| n.geom_flags.is_exiting(),
        |idx, stack| {
            let t = geom.target_of(tree.node(idx), geom.origin(idx));
            f64::from((t[3] - t[1]).max(0.0))
                - tracks::MotionState::stack_presented_h(stack, &stack.order, &motion.grows)
        },
        ride_idx,
    )
    .0 as f32
}

pub(super) fn stack_unsettled_outside_row_tree(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    c: usize,
    rid: NodeId,
    stack: &Stack,
    motion: &tracks::MotionState,
) -> bool {
    if super::stack_unsettled_header(rid, stack, motion) {
        return true;
    }
    let check_child = |oi: usize, node: &Node| -> bool {
        if !node.in_flow() || node.id == rid {
            return false;
        }
        motion.grows.get(&node.id).is_some_and(|og| {
            let ot = geom.target_of(node, geom.origin(oi));
            (f64::from(og.h) - f64::from(ot[3] - ot[1])).abs() > 0.5
        })
    };
    if tree.topo_is_synced() {
        tree.children(c).any(|oi| check_child(oi, tree.node(oi)))
    } else {
        tree.walk_nodes().any(|(oi, node)| node.parent() == Some(c) && check_child(oi, node))
    }
}

pub(super) fn project_applied_tree(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    list_idx: usize,
    scroll_idx: usize,
    motion: &tracks::MotionState,
) -> super::EnclosingGrowthProjection {
    let len = tree.live_len();
    if motion.stacks.is_empty()
        || list_idx == scroll_idx
        || !tree.is_alive(list_idx)
        || !tree.is_alive(scroll_idx)
        || !tree.contains_descendant(scroll_idx, list_idx)
    {
        return super::EnclosingGrowthProjection::default();
    }
    let list_node = tree.node(list_idx);
    let list_path = list_node.path.as_str();
    let list_own_d = super::own_list_deficit_node(list_node, geom.origin(list_idx), geom, motion);
    let mut r = list_idx;
    let mut steps = 0usize;
    let mut dy = 0.0f64;
    let mut unsettled = false;
    let mut pending_ride: Option<PendingTreeRide> = None;
    while r != scroll_idx && steps <= len {
        steps += 1;
        let node_r = tree.node(r);
        if node_r.above.is_some() {
            break;
        }
        if r != list_idx && node_r.scroll.is_some() {
            pending_ride = None;
        }
        let Some(c) = tree.parent_of(r) else {
            break;
        };
        if c == r {
            break;
        }
        let node_c = tree.node(c);
        if node_c.growth.is_some()
            && node_r.in_flow()
            && let Some(stack) = motion.stacks.get(&node_c.id)
        {
            if node_c.instant_changes() {
                clear_tree_ride_stop(&mut pending_ride, node_r, r, &mut dy);
                record_tree_ride(&mut pending_ride, node_r, r, dy);
            } else if let Some(g) = motion.grows.get(&node_r.id) {
                let rt = geom.target_of(node_r, geom.origin(r));
                let layout_h = rt[3] - rt[1];
                let r_nested_d = stack.nested_deficits.get(&node_r.id).copied().unwrap_or(0.0);
                let consumed_ride = apply_tree_ride_stop(
                    &mut pending_ride, node_r, r, &mut dy, &mut unsettled,
                    |ride_idx, min_top_bits| {
                        let row_h = (f64::from(g.h) - r_nested_d).max(0.0) as f32;
                        let local_y = geom.target_of(tree.node(ride_idx), geom.origin(ride_idx))[1] - rt[1];
                        let deficit = ride_nested_deficit_tree(tree, geom, motion, ride_idx, None);
                        shift_for_row(row_h, layout_h, deficit, local_y, min_top_bits)
                    },
                );
                if !consumed_ride && r != list_idx && !super::under_fold_header(motion, node_r.id, list_path) {
                    dy -= f64::from(g.lift());
                }
                record_tree_ride(&mut pending_ride, node_r, r, dy);
                let top = stack
                    .tops
                    .get(&node_r.id)
                    .copied()
                    .unwrap_or_else(|| rt[1] - geom.target_of(node_c, geom.origin(c))[1]);
                if let Some(pres_top) = stack.presented_row_top(&stack.order, &motion.grows, node_r.id) {
                    dy += pres_top - f64::from(top);
                }
                if (f64::from(g.h) - f64::from(layout_h)).abs() > 0.5
                    || g.moving()
                    || stack.slides.has_row(node_r.id)
                    || stack_unsettled_outside_row_tree(tree, geom, c, node_r.id, stack, motion)
                    || (r_nested_d - list_own_d).abs() > 0.5
                    || stack.row_margin_unsettled(&node_r.id, g.h)
                {
                    unsettled = true;
                }
            }
        }
        record_tree_ride(&mut pending_ride, node_r, r, dy);
        r = c;
    }
    super::EnclosingGrowthProjection { unsettled, dy }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn for_each_closing_row(
    nodes: GrowthNodes<'_>,
    c: usize,
    c_end: usize,
    stack: &Stack,
    motion: &tracks::MotionState,
    can_newly_close: bool,
    stop_before: Option<NodeId>,
    mut f: impl FnMut(NodeId, f32),
) {
    if stack.order.is_empty() || (stack.closing.is_empty() && !can_newly_close) {
        return;
    }
    for &old_id in &stack.order {
        if stop_before == Some(old_id) {
            break;
        }
        let already_closing = stack.closing.contains_key(&old_id);
        if !already_closing && !can_newly_close {
            continue;
        }
        if nodes.has_direct_child_id(c, c_end, old_id) {
            continue;
        }
        let Some(pg) = motion.grows.get(&old_id) else {
            continue;
        };
        let prev_d = if already_closing || stack.nested_deficits.is_empty() {
            0.0
        } else {
            stack.nested_deficits.get(&old_id).copied().unwrap_or(0.0)
        };
        let eff_h = (f64::from(pg.h) - prev_d).max(0.0) as f32;
        if eff_h > 0.01 {
            f(old_id, eff_h);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn pre_apply_ride_nested_deficit(
    nodes: GrowthNodes<'_>,
    geom: types::NodeGeom<'_>,
    motion: &tracks::MotionState,
    ride_idx: usize,
    tx: Option<&Tx>,
    first: bool,
    reduced_motion: bool,
    viewport: (f32, f32),
    in_active_fold: bool,
) -> f32 {
    let lands = tx.is_some_and(|t| t.commit.lands());
    let tx_snaps = tx.is_some_and(|t| t.commit.snaps());
    let explicit_instant =
        (tx_snaps && !tx.is_some_and(|t| t.commit == Commit::Unprompted)) || first;
    if motion.stacks.len() <= 1
        || !nodes.is_alive(ride_idx)
        || lands
        || first
        || reduced_motion
        || explicit_instant
    {
        return 0.0;
    }
    let cut = tx_snaps || tx.is_some_and(|t| t.unprompted);
    let asks_growth = tx.is_some_and(|t| !t.growth_asked().is_empty());
    let stack_deficit = |c: usize, stack: &Stack| {
        let nc = nodes.node(c);
        if nc.instant_changes() || stack.window != viewport {
            return 0.0;
        }
        let mut deficit = 0.0f64;
        let mut live_count = 0usize;
        let c_end = nodes.for_each_child(c, |p, np| {
            if !np.in_flow() || np.geom_flags.is_exiting() {
                return;
            }
            live_count += 1;
            let pid = np.id;
            let pt = nodes.target(geom, p);
            let p_h = (pt[3] - pt[1]).max(0.0);
            if let Some(pg) = motion.grows.get(&pid) {
                let p_nested_d = stack.nested_deficits.get(&pid).copied().unwrap_or(0.0);
                let preserve = (pg.glide().is_some() && (pg.moving() || in_active_fold))
                    || (in_active_fold && pg.moving())
                    || p_nested_d.abs() > 1e-4
                    || (tx.is_none() && pg.moving());
                let p_snaps = !preserve
                    && tx_snaps
                    && !asks_growth
                    && !np.streaming()
                    && (p_h - pg.target).abs() > 1e-4;
                if !p_snaps {
                    let pres_h = (f64::from(pg.h) - p_nested_d).max(0.0);
                    deficit += f64::from(p_h)
                        - pres_h
                        - f64::from(stack.row_margin_delta(&pid, pg.h));
                }
            } else if (!cut || in_active_fold) && !np.virtual_mount() {
                deficit += f64::from(p_h);
            }
        });
        let can_newly_close = !nc.virtual_list() && (!cut || asks_growth);
        let mut seen_closing = 0usize;
        for_each_closing_row(nodes, c, c_end, stack, motion, can_newly_close, None, |old_id, eff_h| {
            let (mt, mb) = stack.row_margin(&old_id, eff_h);
            let gap = if live_count > 0 || seen_closing > 0 { f64::from(stack.gap) } else { 0.0 };
            deficit -= f64::from(mt) + f64::from(eff_h) + f64::from(mb) + gap;
            seen_closing += 1;
        });
        deficit
    };
    match nodes {
        GrowthNodes::Slice(ns) => compute_nested_growth_deficit_with(
            ns,
            ns.len(),
            geom,
            motion,
            |n| n.virtual_list() && !motion.stacks.contains_key(&n.id),
            |n| n.geom_flags.is_exiting(),
            stack_deficit,
            ride_idx,
        )
        .0 as f32,
        GrowthNodes::Tree(tr) => compute_nested_growth_deficit_with_tree(
            tr,
            tr.slot_cap(),
            geom,
            motion,
            |n| n.virtual_list() && !motion.stacks.contains_key(&n.id),
            |n| n.geom_flags.is_exiting(),
            stack_deficit,
            ride_idx,
        )
        .0 as f32,
    }
}

#[inline]
pub(super) fn record_tree_ride(
    pending: &mut Option<PendingTreeRide>,
    node_r: &Node,
    r: usize,
    dy_before: f64,
) {
    if pending.is_none()
        && !node_r.geom_flags.is_exiting()
        && let Some(min_top_bits) = node_ride_move(node_r)
    {
        *pending = Some(PendingTreeRide { ride_idx: r, min_top_bits, dy_before });
    }
}

#[inline]
pub(super) fn record_prelayout_ride<'a>(
    pending: &mut Option<PendingPrelayoutRide<'a>>,
    ride_link: Option<RideBottomLink<'a>>,
    dy_before: f64,
    outer_dy_before: f64,
    had_base_before: bool,
) {
    if pending.is_none()
        && let Some(rl) = ride_link
    {
        *pending = Some(PendingPrelayoutRide {
            ride_path: rl.path,
            min_top_bits: rl.min_top_bits,
            dy_before,
            outer_dy_before,
            had_base_before,
        });
    }
}

#[inline]
pub(super) fn apply_tree_ride_stop(
    pending: &mut Option<PendingTreeRide>,
    node_r: &Node,
    r: usize,
    dy: &mut f64,
    unsettled: &mut bool,
    compute_shift: impl FnOnce(usize, u32) -> f64,
) -> bool {
    let Some(p) = *pending else { return false };
    if p.ride_idx == r || !is_node_ride_stop(node_r) {
        return false;
    }
    *pending = None;
    let shift = compute_shift(p.ride_idx, p.min_top_bits);
    *dy = p.dy_before + shift;
    if shift.abs() > 0.5 {
        *unsettled = true;
    }
    true
}

#[inline]
pub(super) fn clear_tree_ride_stop(
    pending: &mut Option<PendingTreeRide>,
    node_r: &Node,
    r: usize,
    dy: &mut f64,
) {
    if let Some(p) = pending.filter(|p| p.ride_idx != r && is_node_ride_stop(node_r)) {
        *pending = None;
        *dy = p.dy_before;
    }
}

#[inline]
pub(super) fn shift_for_row(row_h: f32, layout_h: f32, deficit: f32, local_y: f32, min_top_bits: u32) -> f64 {
    ride_bottom_total_shift(row_h, layout_h, deficit, local_y, min_top_bits)
}

#[inline]
pub(super) fn prelayout_local_y(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    ride_node: Option<usize>,
    row_node: Option<usize>,
) -> f32 {
    match (ride_node, row_node) {
        (Some(ri), Some(ai)) => {
            geom.target_of(tree.node(ri), geom.origin(ri))[1]
                - geom.target_of(tree.node(ai), geom.origin(ai))[1]
        }
        _ => 0.0,
    }
}

#[inline]
pub(super) fn apply_prelayout_ride(
    p: PendingPrelayoutRide<'_>,
    shift: f64,
    has_known_top: bool,
    dy: &mut f64,
    brand_new_base_top: &mut Option<f64>,
    outer_dy_above_base: &mut f64,
    base_top: impl FnOnce() -> Option<f64>,
) {
    if has_known_top {
        *dy = p.dy_before + shift;
    } else if !p.had_base_before {
        if let Some(base) = base_top() {
            *brand_new_base_top = Some(base + shift);
            *outer_dy_above_base = 0.0;
        } else {
            *dy = p.dy_before + shift;
        }
    } else {
        *outer_dy_above_base = p.outer_dy_before + shift;
    }
}

#[inline]
pub(super) fn add_prelayout_row_top_dy(
    link_top_dy: f64,
    has_known_top: bool,
    dy: &mut f64,
    brand_new_base_top: Option<f64>,
    outer_dy_above_base: &mut f64,
) {
    if has_known_top || brand_new_base_top.is_none() {
        *dy += link_top_dy;
    } else {
        *outer_dy_above_base += link_top_dy;
    }
}

#[inline]
pub(super) fn clear_prelayout_ride(
    p: PendingPrelayoutRide<'_>,
    has_known_top: bool,
    dy: &mut f64,
    brand_new_base_top: &mut Option<f64>,
    outer_dy_above_base: &mut f64,
) {
    if has_known_top {
        *dy = p.dy_before;
    } else if p.had_base_before {
        *outer_dy_above_base = p.outer_dy_before;
    } else {
        *brand_new_base_top = None;
        *outer_dy_above_base = 0.0;
    }
}
