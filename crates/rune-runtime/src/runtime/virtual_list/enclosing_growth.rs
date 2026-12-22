//! Enclosing-growth viewport projection for virtual lists mounted inside an ancestor
//! `.growth(...)` stack (for example, windowed Markdown blocks or GFM tables inside an animated
//! message row under a bottom-pinned scroll viewport).
//!
//! While an enclosing growth stack has not settled at its layout height, a bottom-pinned scroll
//! viewport tracks the stack's *presented* height rather than the virtual list's full laid-out
//! extent. Projecting the list's window against the presented vertical shift and unpinning the
//! list locally (`list_pinned = false`, while keeping the viewport `held = true`) keeps the
//! mounted rows aligned with the visible region on every frame without blank windows or anchor
//! drift.

use super::*;

mod ride;
use ride::GrowthNodes;
#[doc(hidden)] pub use ride::{
    EnclosingGrowth, GrowthLink, GrowthRowLink, OwnedGrowthLink, OwnedGrowthRowLink,
    OwnedRideBottomLink, RideBottomLink,
};

/// Projected shift and settlement state of enclosing `.growth(...)` stacks between a virtual list
/// and its vertical scroll viewport.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct EnclosingGrowthProjection {
    #[doc(hidden)] pub unsettled: bool,
    #[doc(hidden)] pub dy: f64,
}

/// Whether `nodes` passed to [`project_in_tree`] already reflect [`RuntimeCore::apply`] for
/// enclosing growth stacks, or are a freshly solved post-Taffy tree measured before `apply`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub enum TreeGrowthMode<'a> {
    Applied,
    PreApply {
        tx: Option<&'a Tx>,
        first: bool,
        reduced_motion: bool,
        viewport: (f32, f32),
        geom: types::NodeGeom<'a>,
    },
}

/// Read-only inputs to [`project_prelayout`] during `Measurement::window` (before Taffy layout).
#[doc(hidden)] pub struct PrelayoutInput<'a> {
    pub enclosing: EnclosingGrowth<'a>,
    pub list_path: &'a str,
    pub list_committed: Option<usize>,
    pub prev_scroll: Option<usize>,
    pub prior_list_extent: f64,
    pub trusts_estimates: bool,
    pub nodes: &'a [Node],
    pub geom: types::NodeGeom<'a>,
    pub path_ids: &'a HashMap<types::NodePath, NodeId>,
    pub node_index: &'a NodeIndex,
    pub motion: Option<&'a tracks::MotionState>,
    pub virtuals: &'a HashMap<String, crate::el::virtual_list::VirtualList>,
    pub v: &'a crate::el::virtual_list::VirtualList,
    pub raw_scroll: f64,
    pub held: bool,
    pub tx: &'a Tx,
    pub first: bool,
    pub reduced_motion: bool,
    pub viewport: (f32, f32),
}

#[inline]
fn path_is_under(candidate: &str, ancestor: &str) -> bool {
    candidate == ancestor
        || (candidate.len() > ancestor.len()
            && candidate.starts_with(ancestor)
            && candidate.as_bytes()[ancestor.len()] == b'/')
}

#[inline]
pub(super) fn under_fold_header(motion: &tracks::MotionState, row_id: NodeId, list_path: &str) -> bool {
    motion
        .fold_headers
        .get(&row_id)
        .is_some_and(|header| path_is_under(list_path, header.as_str()))
}

#[inline]
fn committed_node_in(nodes: &[Node], node_index: &NodeIndex, id: NodeId, path: &str) -> Option<usize> {
    node_index
        .get(&id)
        .copied()
        .filter(|&i| nodes.get(i).is_some_and(|n| n.id == id))
        .or_else(|| nodes.iter().position(|n| n.path == path))
}

#[allow(clippy::too_many_arguments)]
fn pre_apply_stack_shift(
    nodes: GrowthNodes<'_>, geom: types::NodeGeom<'_>, c: usize, r: usize, stack: &Stack,
    motion: &tracks::MotionState, instant: bool, explicit_instant: bool, cut: bool, resized: bool,
    asks_growth: bool,
) -> (f64, bool) {
    let mut dy = 0.0f64;
    nodes.for_each_child_before(c, r, |p, np| {
        if !np.in_flow() {
            return;
        }
        let pid = np.id;
        let pt = nodes.target(geom, p);
        let p_h = pt[3] - pt[1];
        if let Some(pg) = motion.grows.get(&pid) {
            let p_active_fold = pg.glide().is_some() && pg.moving();
            let p_row_instant = if p_active_fold { explicit_instant } else { instant };
            let p_snaps = (((p_row_instant && !asks_growth) || resized)
                && !np.streaming()
                && (p_h - pg.target).abs() > 1e-4)
                || (resized && p_active_fold);
            if !p_snaps {
                dy += f64::from(pg.h - geom.h(np))
                    + f64::from(stack.row_margin_delta(&pid, pg.h));
            }
        } else if !cut && !np.virtual_mount() {
            dy -= f64::from(geom.h(np));
        }
    });
    // Include both already-closing rows and rows removed in the current commit (still in
    // `stack.order` / `motion.grows`, absent from `c`'s new children, and not yet inserted into
    // `stack.closing` before `apply_growth_stack` runs).
    let mut has_closing_above = false;
    let can_newly_close = !nodes.node(c).virtual_list() && (!cut || asks_growth);
    if !stack.order.is_empty() && (!stack.closing.is_empty() || can_newly_close) {
        let c_end = nodes.subtree_end_slice(c);
        ride::for_each_closing_row(
            nodes, c, c_end, stack, motion, can_newly_close, Some(nodes.node(r).id),
            |old_id, eff_h| {
                let (mt, mb) = stack.row_margin(&old_id, eff_h);
                dy += f64::from(mt) + f64::from(eff_h) + f64::from(mb) + f64::from(stack.gap);
                has_closing_above = true;
            },
        );
    }
    (dy, has_closing_above)
}

pub(super) fn own_list_deficit_node(node: &Node, origin: [f32; 2], geom: types::NodeGeom<'_>, motion: &tracks::MotionState) -> f64 {
    if node.growth.is_none() { return 0.0; }
    let Some(ls) = motion.stacks.get(&node.id) else { return 0.0 };
    let lt = geom.target_of(node, origin);
    let layout_h = f64::from((lt[3] - lt[1]).max(0.0));
    let d = layout_h - tracks::MotionState::stack_presented_h(ls, &ls.order, &motion.grows);
    if d.abs() <= 1e-6 { 0.0 } else { d }
}

fn own_list_deficit(nodes: &[Node], geom: types::NodeGeom<'_>, motion: &tracks::MotionState, list_idx: usize) -> f64 {
    nodes.get(list_idx).map_or(0.0, |n| own_list_deficit_node(n, geom.origin(list_idx), geom, motion))
}

pub(super) fn stack_unsettled_header(rid: NodeId, stack: &Stack, motion: &tracks::MotionState) -> bool {
    if !stack.closing.is_empty() || !stack.pending_heights.is_empty() || stack.width_hold != types::WidthHold::Off
        || stack.handoff.row().is_some() || !stack.runs.is_empty() || stack.slides.has_other_row(rid)
    {
        return true;
    }
    stack.order.iter().copied().filter(|&oid| oid != rid).any(|oid| {
        stack.nested_deficits.get(&oid).is_some_and(|d| d.abs() > 0.5)
            || motion.grows.get(&oid).is_some_and(|og| og.moving() || stack.row_margin_unsettled(&oid, og.h))
    })
}

fn stack_unsettled_outside_row(
    nodes: &[Node], geom: types::NodeGeom<'_>, c: usize, rid: NodeId, stack: &Stack,
    motion: &tracks::MotionState,
) -> bool {
    if stack_unsettled_header(rid, stack, motion) {
        return true;
    }
    for (oi, node) in nodes.iter().enumerate().skip(c.saturating_add(1)) {
        if node.parent().is_none_or(|p| p < c) {
            break;
        }
        if node.parent() != Some(c) || !node.in_flow() || node.id == rid {
            continue;
        }
        if let Some(og) = motion.grows.get(&node.id) {
            let ot = geom.target(nodes, oi);
            let o_layout_h = ot[3] - ot[1];
            if (f64::from(og.h) - f64::from(o_layout_h)).abs() > 0.5 {
                return true;
            }
        }
    }
    false
}

/// Walks enclosing `.growth(...)` ancestors between `list_idx` and `scroll_idx` (stopping at any
/// `above.is_some()` overlay boundary) and computes their aggregate vertical shift `dy` and
/// whether any enclosing growth stack is unsettled.
#[allow(clippy::too_many_arguments)] #[doc(hidden)] pub fn project_in_tree(
    nodes: &[Node],
    geom: types::NodeGeom<'_>,
    list_idx: usize,
    scroll_idx: usize,
    motion: &tracks::MotionState,
    mode: TreeGrowthMode<'_>,
) -> EnclosingGrowthProjection {
    project_with(GrowthNodes::Slice(nodes), geom, list_idx, scroll_idx, motion, mode)
}

/// `TreeState` counterpart of [`project_in_tree`].
#[allow(clippy::too_many_arguments)] #[doc(hidden)] pub fn project_in_tree_state(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    list_idx: usize,
    scroll_idx: usize,
    motion: &tracks::MotionState,
    mode: TreeGrowthMode<'_>,
) -> EnclosingGrowthProjection {
    match mode {
        TreeGrowthMode::Applied => ride::project_applied_tree(tree, geom, list_idx, scroll_idx, motion),
        TreeGrowthMode::PreApply { .. } => project_with(GrowthNodes::Tree(tree), geom, list_idx, scroll_idx, motion, mode),
    }
}

#[allow(clippy::too_many_arguments)]
fn project_with(
    nodes: GrowthNodes<'_>,
    geom: types::NodeGeom<'_>,
    list_idx: usize,
    scroll_idx: usize,
    motion: &tracks::MotionState,
    mode: TreeGrowthMode<'_>,
) -> EnclosingGrowthProjection {
    if motion.stacks.is_empty() || !nodes.is_alive(list_idx) || !nodes.is_alive(scroll_idx) {
        return EnclosingGrowthProjection::default();
    }
    match nodes {
        GrowthNodes::Slice(_) if list_idx <= scroll_idx => return EnclosingGrowthProjection::default(),
        GrowthNodes::Tree(t) if list_idx == scroll_idx || !t.contains_descendant(scroll_idx, list_idx) => {
            return EnclosingGrowthProjection::default();
        }
        _ => {}
    }
    let list_node = nodes.node(list_idx);
    let list_path = list_node.path.as_str();
    let list_own_d = own_list_deficit_node(list_node, geom.origin(list_idx), geom, motion);
    let limit = nodes.live_len();
    let mut r = list_idx;
    let mut steps = 0usize;
    let mut dy = 0.0f64;
    let mut unsettled = false;
    let mut pending_ride: Option<ride::PendingTreeRide> = None;
    while r != scroll_idx && steps <= limit {
        steps += 1;
        let node_r = nodes.node(r);
        if node_r.above.is_some() {
            break;
        }
        // `apply_ride_bottom_cold` stops at any `scroll.is_some()` ancestor (e.g. `.scroll_x()`).
        if r != list_idx && node_r.scroll.is_some() {
            pending_ride = None;
        }
        let Some(c) = node_r.parent() else {
            break;
        };
        if c == r {
            break;
        }
        let node_c = nodes.node(c);
        if node_c.growth.is_some()
            && node_r.in_flow()
            && let Some(stack) = motion.stacks.get(&node_c.id)
        {
            match mode {
                TreeGrowthMode::Applied => {
                    if node_c.instant_changes() {
                        ride::clear_tree_ride_stop(&mut pending_ride, node_r, r, &mut dy);
                        ride::record_tree_ride(&mut pending_ride, node_r, r, dy);
                    } else if let Some(g) = motion.grows.get(&node_r.id) {
                        let rt = nodes.target(geom, r);
                        let layout_h = rt[3] - rt[1];
                        let r_nested_d = stack.nested_deficits.get(&node_r.id).copied().unwrap_or(0.0);
                        let consumed_ride = ride::apply_tree_ride_stop(
                            &mut pending_ride, node_r, r, &mut dy, &mut unsettled,
                            |ride_idx, min_top_bits| {
                                let row_h = (f64::from(g.h) - r_nested_d).max(0.0) as f32;
                                let local_y = nodes.target(geom, ride_idx)[1] - rt[1];
                                let deficit = match nodes {
                                    GrowthNodes::Slice(ns) => ride::ride_nested_deficit(ns, geom, motion, ride_idx, None),
                                    GrowthNodes::Tree(tr) => ride::ride_nested_deficit_tree(tr, geom, motion, ride_idx),
                                };
                                ride::shift_for_row(row_h, layout_h, deficit, local_y, min_top_bits)
                            },
                        );
                        if !consumed_ride && r != list_idx && !under_fold_header(motion, node_r.id, list_path) {
                            dy -= f64::from(g.lift());
                        }
                        // Register `node_r`'s own ride after consuming any descendant ride and
                        // before adding `node_r`'s own stack-top shift (which `carried_dy` absorbs).
                        ride::record_tree_ride(&mut pending_ride, node_r, r, dy);
                        let top = stack
                            .tops
                            .get(&node_r.id)
                            .copied()
                            .unwrap_or_else(|| rt[1] - nodes.target(geom, c)[1]);
                        if let Some(pres_top) =
                            stack.presented_row_top(&stack.order, &motion.grows, node_r.id)
                        {
                            dy += pres_top - f64::from(top);
                        }
                        let outside_unsettled = match nodes {
                            GrowthNodes::Slice(ns) => stack_unsettled_outside_row(ns, geom, c, node_r.id, stack, motion),
                            GrowthNodes::Tree(tr) => ride::stack_unsettled_outside_row_tree(tr, geom, c, node_r.id, stack, motion),
                        };
                        if (f64::from(g.h) - f64::from(layout_h)).abs() > 0.5
                            || g.moving()
                            || stack.slides.has_row(node_r.id)
                            || outside_unsettled
                            || (r_nested_d - list_own_d).abs() > 0.5
                            || stack.row_margin_unsettled(&node_r.id, g.h)
                        {
                            unsettled = true;
                        }
                    }
                }
                TreeGrowthMode::PreApply {
                    tx,
                    first,
                    reduced_motion,
                    viewport,
                    geom,
                } => {
                    let lands = tx.is_some_and(|t| t.commit.lands());
                    let tx_snaps = tx.is_some_and(|t| t.commit.snaps());
                    let tx_unprompted = tx.is_some_and(|t| t.unprompted);
                    let instant = tx_snaps || first || node_c.instant_changes();
                    let explicit_instant = (tx_snaps
                        && !tx.is_some_and(|t| t.commit == Commit::Unprompted))
                        || first
                        || node_c.instant_changes();
                    let cut = instant || tx_unprompted;
                    let asks_growth = tx.is_some_and(|t| !t.growth_asked().is_empty());
                    let resized = stack.window != viewport;
                    if lands || first || reduced_motion || node_c.instant_changes() {
                        ride::clear_tree_ride_stop(&mut pending_ride, node_r, r, &mut dy);
                        ride::record_tree_ride(&mut pending_ride, node_r, r, dy);
                    } else {
                        let (stack_dy, has_closing_above) = pre_apply_stack_shift(
                            nodes, geom, c, r, stack, motion, instant, explicit_instant,
                            cut, resized, asks_growth,
                        );
                        if has_closing_above {
                            unsettled = true;
                        }
                        let rt = nodes.target(geom, r);
                        let layout_h = rt[3] - rt[1];
                        if let Some(g) = motion.grows.get(&node_r.id) {
                            let active_fold = g.glide().is_some() && g.moving();
                            let preserve_unprompted = active_fold
                                || (tx.is_none() && g.moving())
                                || (tx.is_some_and(|t| t.commit == Commit::Unprompted)
                                    && g.moving());
                            let row_instant = if preserve_unprompted { explicit_instant } else { instant };
                            let snap_change = ((row_instant && !asks_growth) || resized)
                                && !node_r.streaming()
                                && (layout_h - g.target).abs() > 1e-4;
                            let snap_resized_fold = resized && active_fold;
                            let r_nested_d = stack.nested_deficits.get(&node_r.id).copied().unwrap_or(0.0);
                            let consumed_ride = ride::apply_tree_ride_stop(
                                &mut pending_ride, node_r, r, &mut dy, &mut unsettled,
                                |ride_idx, min_top_bits| {
                                    if snap_change || snap_resized_fold {
                                        return 0.0;
                                    }
                                    let row_h = (f64::from(g.h) - r_nested_d).max(0.0) as f32;
                                    let local_y = nodes.target(geom, ride_idx)[1] - rt[1];
                                    let in_active_fold = active_fold || (node_r.glide.is_some() && (layout_h - g.h).abs() > 0.5);
                                    let deficit = ride::pre_apply_ride_nested_deficit(
                                        nodes, geom, motion, ride_idx, tx, first, reduced_motion, viewport, in_active_fold,
                                    );
                                    ride::shift_for_row(row_h, layout_h, deficit, local_y, min_top_bits)
                                },
                            );
                            if !consumed_ride && r != list_idx && !under_fold_header(motion, node_r.id, list_path) {
                                dy -= f64::from(g.lift());
                            }
                            ride::record_tree_ride(&mut pending_ride, node_r, r, dy);
                            dy += stack_dy;
                            if !(snap_change || snap_resized_fold)
                                && ((f64::from(g.h) - f64::from(layout_h)).abs() > 0.5
                                    || g.moving()
                                    || stack.moving
                                    || stack.growing
                                    || stack.row_margin_unsettled(&node_r.id, g.h))
                            {
                                unsettled = true;
                            }
                        } else if !cut && !node_r.virtual_mount() {
                            ride::apply_tree_ride_stop(
                                &mut pending_ride, node_r, r, &mut dy, &mut unsettled,
                                |ride_idx, min_top_bits| {
                                    let local_y = nodes.target(geom, ride_idx)[1] - rt[1];
                                    let deficit = ride::pre_apply_ride_nested_deficit(
                                        nodes, geom, motion, ride_idx, tx, first, reduced_motion, viewport, false,
                                    );
                                    ride::shift_for_row(0.0, layout_h, deficit, local_y, min_top_bits)
                                },
                            );
                            ride::record_tree_ride(&mut pending_ride, node_r, r, dy);
                            dy += stack_dy;
                            if layout_h > 0.5 || stack.moving || stack.growing {
                                unsettled = true;
                            }
                        } else {
                            ride::clear_tree_ride_stop(&mut pending_ride, node_r, r, &mut dy);
                            ride::record_tree_ride(&mut pending_ride, node_r, r, dy);
                            dy += stack_dy;
                            if !instant && !resized && (stack.moving || stack.growing) {
                                unsettled = true;
                            }
                        }
                    }
                }
            }
        }
        ride::record_tree_ride(&mut pending_ride, node_r, r, dy);
        r = c;
    }
    EnclosingGrowthProjection { unsettled, dy }
}

/// Projects `(raw_scroll, held)` for virtual list `v` at `list_idx` under `scroll_idx`.
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn at_in_tree(
    nodes: &[Node], geom: types::NodeGeom<'_>, list_idx: usize, scroll_idx: usize,
    motion: Option<&tracks::MotionState>, v: &crate::el::virtual_list::VirtualList,
    raw_scroll: f64, held: bool, mode: TreeGrowthMode<'_>,
) -> (f64, bool) {
    if v.horizontal {
        return v.at(raw_scroll, held);
    }
    let Some(motion) = motion.filter(|m| !m.stacks.is_empty()) else {
        return v.at(raw_scroll, held);
    };
    let proj = project_in_tree(nodes, geom, list_idx, scroll_idx, motion, mode);
    if proj.unsettled {
        let eff_top = v.top + proj.dy;
        ((raw_scroll - eff_top).max(0.0), false)
    } else {
        v.at(raw_scroll, held)
    }
}

/// `TreeState`-backed applied-mode variant of [`project_in_tree`] using `SlotTopo` traversal.
#[inline]
pub(super) fn project_applied_in_tree(
    tree: &types::TreeState, geom: types::NodeGeom<'_>, list_idx: usize, scroll_idx: usize,
    motion: &tracks::MotionState,
) -> EnclosingGrowthProjection {
    ride::project_applied_tree(tree, geom, list_idx, scroll_idx, motion)
}

/// `TreeState`-backed applied-mode variant of [`at_in_tree`].
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn at_applied_in_tree(
    tree: &types::TreeState, geom: types::NodeGeom<'_>, list_idx: usize, scroll_idx: usize,
    motion: Option<&tracks::MotionState>, v: &crate::el::virtual_list::VirtualList,
    raw_scroll: f64, held: bool,
) -> (f64, bool) {
    if v.horizontal { return v.at(raw_scroll, held); }
    let Some(motion) = motion.filter(|m| !m.stacks.is_empty()) else { return v.at(raw_scroll, held) };
    let proj = project_applied_in_tree(tree, geom, list_idx, scroll_idx, motion);
    if proj.unsettled { ((raw_scroll - (v.top + proj.dy)).max(0.0), false) } else { v.at(raw_scroll, held) }
}

/// Like [`at_in_tree`], also updating `v.passed` when an enclosing growth stack is unsettled.
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn locate_in_tree(
    nodes: &[Node], geom: types::NodeGeom<'_>, list_idx: usize, scroll_idx: usize,
    motion: Option<&tracks::MotionState>, v: &mut crate::el::virtual_list::VirtualList,
    raw_scroll: f64, held: bool, mode: TreeGrowthMode<'_>,
) -> (f64, bool) {
    if v.horizontal {
        return v.locate(raw_scroll, held);
    }
    let Some(motion) = motion.filter(|m| !m.stacks.is_empty()) else {
        return v.locate(raw_scroll, held);
    };
    let proj = project_in_tree(nodes, geom, list_idx, scroll_idx, motion, mode);
    if proj.unsettled {
        let eff_top = v.top + proj.dy;
        let list_offset = (raw_scroll - eff_top).max(0.0);
        v.set_passed(v.passes_at(list_offset, false));
        (list_offset, false)
    } else {
        v.locate(raw_scroll, held)
    }
}

/// `TreeState` counterpart of [`at_in_tree`].
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn at_in_tree_state(
    tree: &types::TreeState, geom: types::NodeGeom<'_>, list_idx: usize, scroll_idx: usize,
    motion: Option<&tracks::MotionState>, v: &crate::el::virtual_list::VirtualList,
    raw_scroll: f64, held: bool, mode: TreeGrowthMode<'_>,
) -> (f64, bool) {
    if v.horizontal {
        return v.at(raw_scroll, held);
    }
    let Some(motion) = motion.filter(|m| !m.stacks.is_empty()) else {
        return v.at(raw_scroll, held);
    };
    let proj = project_in_tree_state(tree, geom, list_idx, scroll_idx, motion, mode);
    if proj.unsettled { ((raw_scroll - (v.top + proj.dy)).max(0.0), false) } else { v.at(raw_scroll, held) }
}

/// `TreeState` counterpart of [`locate_in_tree`].
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn locate_in_tree_state(
    tree: &types::TreeState, geom: types::NodeGeom<'_>, list_idx: usize, scroll_idx: usize,
    motion: Option<&tracks::MotionState>, v: &mut crate::el::virtual_list::VirtualList,
    raw_scroll: f64, held: bool, mode: TreeGrowthMode<'_>,
) -> (f64, bool) {
    if v.horizontal {
        return v.locate(raw_scroll, held);
    }
    let Some(motion) = motion.filter(|m| !m.stacks.is_empty()) else {
        return v.locate(raw_scroll, held);
    };
    let proj = project_in_tree_state(tree, geom, list_idx, scroll_idx, motion, mode);
    if proj.unsettled {
        let list_offset = (raw_scroll - (v.top + proj.dy)).max(0.0);
        v.set_passed(v.passes_at(list_offset, false));
        (list_offset, false)
    } else {
        v.locate(raw_scroll, held)
    }
}

#[inline]
fn stack_logical_top(
    nodes: &[Node], geom: types::NodeGeom<'_>, virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    ci: usize, si: usize, stack_path: &str,
) -> f64 {
    let origin_above = virtual_layout_origin_between_in(nodes, virtuals, ci, Some(si));
    let own_origin = if nodes[ci].virtual_list() {
        virtuals.get(stack_path).map_or(0.0, |v| v.layout_origin)
    } else { 0.0 };
    (f64::from(geom.target(nodes, ci)[1] - geom.target(nodes, si)[1]) + origin_above + own_origin).max(0.0)
}

/// Pre-layout enclosing-growth projection for `Measurement::window` (and parked-list probes).
/// Returns `Some(eff_top)` when any enclosing non-instant `.growth(...)` stack is unsettled or
/// will grow/open on this commit, or `None` when settled.
#[doc(hidden)] pub fn project_prelayout(input: PrelayoutInput<'_>) -> Option<f64> {
    if input.v.horizontal
        || input.first
        || input.reduced_motion
        || input.tx.commit.lands()
        || input.enclosing.is_empty()
    {
        return None;
    }
    let motion = input.motion.filter(|m| !m.stacks.is_empty())?;
    let tx_snaps = input.tx.commit.snaps();
    let explicit_instant = tx_snaps && input.tx.commit != Commit::Unprompted;
    let cut = tx_snaps || input.tx.unprompted;
    let asks_growth = !input.tx.growth_asked().is_empty();
    let list_extent = input.v.extent();
    let has_known_top = input.list_committed.is_some() || !input.trusts_estimates;
    let list_own_d = input
        .list_committed
        .map_or(0.0, |li| own_list_deficit(input.nodes, input.geom, motion, li));

    let mut unsettled = false;
    let mut non_height_diff_unsettled = false;
    let mut dy = 0.0f64;
    let mut brand_new_base_top: Option<f64> = None;
    let mut outer_dy_above_base = 0.0f64;
    let mut pending_ride: Option<ride::PendingPrelayoutRide<'_>> = None;

    input.enclosing.for_each(|row, ride_link| {
        let Some(GrowthRowLink { stack_path, row_path, virtual_mount, is_ride_stop }) = row else {
            ride::record_prelayout_ride(&mut pending_ride, ride_link, dy, outer_dy_above_base, brand_new_base_top.is_some());
            return;
        };
        let Some(&cid) = input.path_ids.get(stack_path) else {
            ride::record_prelayout_ride(&mut pending_ride, ride_link, dy, outer_dy_above_base, brand_new_base_top.is_some());
            return;
        };
        let stack_node = committed_node_in(input.nodes, input.node_index, cid, stack_path);
        if stack_node.is_some_and(|ci| input.nodes[ci].instant_changes()) {
            if let Some(p) = pending_ride.filter(|p| is_ride_stop && p.ride_path != row_path) {
                pending_ride = None;
                ride::clear_prelayout_ride(p, has_known_top, &mut dy, &mut brand_new_base_top, &mut outer_dy_above_base);
            }
            ride::record_prelayout_ride(&mut pending_ride, ride_link, dy, outer_dy_above_base, brand_new_base_top.is_some());
            return;
        }
        let Some(stack) = motion.stacks.get(&cid) else {
            ride::record_prelayout_ride(&mut pending_ride, ride_link, dy, outer_dy_above_base, brand_new_base_top.is_some());
            return;
        };
        let resized = stack.window != input.viewport;
        let rid = input.path_ids.get(row_path).copied();
        let g = rid.and_then(|id| motion.grows.get(&id));
        let stop_ride = if is_ride_stop && pending_ride.is_some_and(|p| p.ride_path != row_path) {
            pending_ride.take()
        } else {
            None
        };
        if let (Some(rid), Some(g)) = (rid, g) {
            let active_fold = g.glide().is_some() && g.moving();
            let preserve_unprompted =
                active_fold || (input.tx.commit == Commit::Unprompted && g.moving());
            let row_instant = if preserve_unprompted { explicit_instant } else { tx_snaps };
            let row_node = committed_node_in(input.nodes, input.node_index, rid, row_path);
            let projected_row_h = match (row_node, input.list_committed) {
                (Some(ri), Some(li)) => {
                    let rt = input.geom.target(input.nodes, ri);
                    let lt = input.geom.target(input.nodes, li);
                    f64::from((lt[1] - rt[1]).max(0.0)) + list_extent + f64::from((rt[3] - lt[3]).max(0.0))
                }
                (Some(ri), None) if !input.trusts_estimates => {
                    let rt = input.geom.target(input.nodes, ri);
                    let row_scroll_top = input.prev_scroll.map_or(0.0, |si| {
                        let origin = virtual_layout_origin_between_in(input.nodes, input.virtuals, ri, Some(si));
                        (f64::from(rt[1] - input.geom.target(input.nodes, si)[1]) + origin).max(0.0)
                    });
                    (input.v.top - row_scroll_top).max(0.0) + list_extent
                }
                _ => list_extent,
            };
            let list_grew = list_extent > input.prior_list_extent + 0.5;
            let target_changed = (projected_row_h - f64::from(g.target)).abs() > 0.5
                || (input.list_committed.is_none() && list_grew);
            let row_height_diff = if input.list_committed.is_some() || !input.trusts_estimates {
                (f64::from(g.h) - projected_row_h).abs() > 0.5
            } else {
                f64::from(g.h) + 0.5 < projected_row_h || list_grew
            };
            let snap_change = ((row_instant && !asks_growth) || resized) && !g.streaming && target_changed;
            let snap_resized_fold = resized && active_fold;
            let r_nested_d = stack.nested_deficits.get(&rid).copied().unwrap_or(0.0);
            let outer_other_unsettled = stack_node.map_or(
                stack.moving || stack.growing,
                |ci| stack_unsettled_outside_row(input.nodes, input.geom, ci, rid, stack, motion),
            ) || (r_nested_d - list_own_d).abs() > 0.5
                || stack.row_margin_unsettled(&rid, g.h);
            if !(snap_change || snap_resized_fold) {
                if g.moving() || stack.slides.has_row(rid) || outer_other_unsettled {
                    unsettled = true;
                    non_height_diff_unsettled = true;
                } else if row_height_diff {
                    unsettled = true;
                }
            }
            let top = stack.tops.get(&rid).copied().unwrap_or(0.0);
            let pres_top = stack.presented_row_top(&stack.order, &motion.grows, rid);
            let link_top_dy = pres_top.map_or(0.0, |pt| pt - f64::from(top));
            let row_layout_base = || {
                let (ci, si) = (stack_node?, input.prev_scroll?);
                Some(stack_logical_top(input.nodes, input.geom, input.virtuals, ci, si, stack_path) + f64::from(top))
            };
            if let Some(p) = stop_ride {
                let shift = if snap_change || snap_resized_fold {
                    0.0
                } else {
                    let ride_node = input.path_ids.get(p.ride_path).copied()
                        .and_then(|id| committed_node_in(input.nodes, input.node_index, id, p.ride_path));
                    let row_h = (f64::from(g.h) - r_nested_d).max(0.0) as f32;
                    let local_y = ride::prelayout_local_y(input.nodes, input.geom, ride_node, row_node);
                    let deficit = ride_node.map_or(0.0, |rn| {
                        ride::ride_nested_deficit(input.nodes, input.geom, motion, rn, Some(input.virtuals))
                    });
                    ride::shift_for_row(row_h, projected_row_h as f32, deficit, local_y, p.min_top_bits)
                };
                if shift.abs() > 0.5 {
                    unsettled = true;
                    non_height_diff_unsettled = true;
                }
                ride::apply_prelayout_ride(
                    p, shift, has_known_top, &mut dy, &mut brand_new_base_top, &mut outer_dy_above_base,
                    row_layout_base,
                );
            } else {
                let lift = if row_path != input.list_path && !under_fold_header(motion, rid, input.list_path) {
                    f64::from(g.lift())
                } else {
                    0.0
                };
                if has_known_top {
                    dy -= lift;
                } else if brand_new_base_top.is_none() {
                    if let Some(base) = row_layout_base() {
                        brand_new_base_top = Some(base - lift);
                    } else {
                        dy -= lift;
                    }
                } else {
                    outer_dy_above_base -= lift;
                }
            }
            ride::record_prelayout_ride(&mut pending_ride, ride_link, dy, outer_dy_above_base, brand_new_base_top.is_some());
            ride::add_prelayout_row_top_dy(link_top_dy, has_known_top, &mut dy, brand_new_base_top, &mut outer_dy_above_base);
        } else {
            if !cut && !virtual_mount {
                if list_extent > 0.5 || stack.moving || stack.growing {
                    unsettled = true;
                    non_height_diff_unsettled = true;
                }
            } else if !tx_snaps && !resized && (stack.moving || stack.growing) {
                unsettled = true;
                non_height_diff_unsettled = true;
            }
            let stack_end_base = || {
                let (ci, si) = (committed_node_in(input.nodes, input.node_index, cid, stack_path)?, input.prev_scroll?);
                let stack_top = stack_logical_top(input.nodes, input.geom, input.virtuals, ci, si, stack_path);
                let stack_end = (tracks::MotionState::stack_presented_h(stack, &stack.order, &motion.grows)
                    - f64::from(stack.pad_bottom))
                .max(0.0);
                Some((stack_top + stack_end).max(0.0))
            };
            if let Some(p) = stop_ride {
                let shift = if !cut && !virtual_mount {
                    ride::shift_for_row(0.0, list_extent as f32, 0.0, 0.0, p.min_top_bits)
                } else {
                    0.0
                };
                if shift.abs() > 0.5 {
                    unsettled = true;
                    non_height_diff_unsettled = true;
                }
                ride::apply_prelayout_ride(
                    p, shift, has_known_top, &mut dy, &mut brand_new_base_top, &mut outer_dy_above_base,
                    stack_end_base,
                );
            } else if !has_known_top && brand_new_base_top.is_none() {
                brand_new_base_top = stack_end_base();
            }
            ride::record_prelayout_ride(&mut pending_ride, ride_link, dy, outer_dy_above_base, brand_new_base_top.is_some());
        }
    });

    if !unsettled {
        return None;
    }
    let eff_top = if let Some(base) = brand_new_base_top {
        base + outer_dy_above_base
    } else {
        input.v.top + dy
    };
    if input.held && !non_height_diff_unsettled && list_own_d > 0.5 {
        let lo = (input.raw_scroll - eff_top).max(0.0);
        if input.v.overscan(lo).1 >= input.v.row_count() {
            return None;
        }
    }
    Some(eff_top)
}

/// Convenience wrapper around [`project_prelayout`] that updates `v.passed` and falls back to
/// `v.locate(raw_scroll, held)` when enclosing growth is settled.
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn locate_prelayout(
    enclosing: EnclosingGrowth<'_>, list_path: &str, list_committed: Option<usize>,
    prev_scroll: Option<usize>, prior_list_extent: f64, trusts_estimates: bool,
    nodes: &[Node], geom: types::NodeGeom<'_>, path_ids: &HashMap<types::NodePath, NodeId>, node_index: &NodeIndex,
    motion: Option<&tracks::MotionState>, virtuals: &mut HashMap<String, crate::el::virtual_list::VirtualList>,
    raw_scroll: f64, held: bool, tx: &Tx, first: bool, reduced_motion: bool, viewport: (f32, f32),
) -> (f64, bool) {
    let eff_top = {
        let v = &virtuals[list_path];
        project_prelayout(PrelayoutInput {
            enclosing, list_path, list_committed, prev_scroll, prior_list_extent, trusts_estimates,
            nodes, geom, path_ids, node_index, motion, virtuals, v, raw_scroll, held, tx, first,
            reduced_motion, viewport,
        })
    };
    let v = virtuals.get_mut(list_path).expect("virtual list");
    if let Some(eff_top) = eff_top {
        let lo = (raw_scroll - eff_top).max(0.0);
        v.set_passed(v.passes_at(lo, false));
        (lo, false)
    } else {
        v.locate(raw_scroll, held)
    }
}
