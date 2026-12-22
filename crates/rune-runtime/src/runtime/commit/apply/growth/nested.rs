//! Bottom-up nested growth-deficit aggregation across descendant `.growth(...)` stacks and
//! vertical growth-row virtual lists (`VirtualList::uses_growth_rows`).
use super::*;

/// Returns whether `node` stacks children vertically, reading its live mounted Taffy style when
/// still mounted and falling back to the flatten-time `NodeLayoutFlags` snapshot for retired,
/// compacted, recycled, or released nodes.
#[inline]
#[doc(hidden)] pub fn node_stacks_vertically(taffy: &LayoutEngine, node: &Node) -> bool {
    taffy.mounted_style(node.id.0, node.taffy).map_or_else(
        || node.stacks_vertically(),
        |style| types::NodeLayoutFlags::from_style(style).stacks_vertically(),
    )
}

/// Returns whether `node` stacks children top-to-bottom in tree order (`FlexDirection::Column`
/// or `Display::Block`, excluding `ColumnReverse`), reading its live mounted Taffy style when
/// mounted and falling back to `NodeLayoutFlags` otherwise.
#[inline]
#[doc(hidden)] pub fn node_stacks_forward_vertically(taffy: &LayoutEngine, node: &Node) -> bool {
    taffy.mounted_style(node.id.0, node.taffy).map_or_else(
        || node.stacks_forward_vertically(),
        |style| types::NodeLayoutFlags::from_style(style).stacks_forward_vertically(),
    )
}

#[inline]
fn skip_subtree(nodes: &[Node], idx: usize, limit: usize) -> usize {
    let mut end = idx + 1;
    while end < limit && nodes[end].parent().is_some_and(|p| p >= idx) {
        end += 1;
    }
    end
}

#[allow(clippy::too_many_arguments)]
fn combine_children<V, E, D>(
    nodes: &[Node],
    geom: types::NodeGeom<'_>,
    motion: &tracks::MotionState,
    non_growth_virtual: V,
    is_exiting: E,
    stack_deficit: D,
    parent_idx: usize,
    limit: usize,
) -> ((f64, bool, bool), usize)
where
    V: Fn(&Node) -> bool + Copy,
    E: Fn(&Node) -> bool + Copy,
    D: Fn(usize, &Stack) -> f64 + Copy,
{
    let vertical = node_stacks_vertically(geom.layout, &nodes[parent_idx]);
    let mut sum = 0.0f64;
    let mut max_layout_h = 0.0f64;
    let mut max_presented_h = 0.0f64;
    let mut any_moving = false;
    let mut any_growing = false;
    let mut k = parent_idx + 1;
    while k < limit && nodes[k].parent().is_some_and(|p| p >= parent_idx) {
        let child = &nodes[k];
        let in_flow_live = child.in_flow() && !is_exiting(child);
        let child_layout_h = if !vertical && in_flow_live {
            { let t = geom.target(nodes, k); f64::from((t[3] - t[1]).max(0.0)) }
        } else {
            0.0
        };
        let ((u, mv, gr), next_k) =
            visit(nodes, geom, motion, non_growth_virtual, is_exiting, stack_deficit, k, limit);
        if vertical {
            sum += u;
        } else if in_flow_live {
            let child_presented_h = (child_layout_h - u).max(0.0);
            max_layout_h = max_layout_h.max(child_layout_h);
            max_presented_h = max_presented_h.max(child_presented_h);
        }
        any_moving |= mv;
        any_growing |= gr;
        k = next_k;
    }
    let combined = if vertical { sum } else { max_layout_h - max_presented_h };
    let combined = if combined.abs() <= 1e-6 { 0.0 } else { combined };
    ((combined, any_moving, any_growing), k)
}

#[allow(clippy::too_many_arguments)]
fn visit<V, E, D>(
    nodes: &[Node],
    geom: types::NodeGeom<'_>,
    motion: &tracks::MotionState,
    non_growth_virtual: V,
    is_exiting: E,
    stack_deficit: D,
    idx: usize,
    limit: usize,
) -> ((f64, bool, bool), usize)
where
    V: Fn(&Node) -> bool + Copy,
    E: Fn(&Node) -> bool + Copy,
    D: Fn(usize, &Stack) -> f64 + Copy,
{
    let node = &nodes[idx];
    if !node.in_flow() || node.scroll.is_some() || non_growth_virtual(node) || is_exiting(node) {
        return ((0.0, false, false), skip_subtree(nodes, idx, limit));
    }
    if node.growth.is_some()
        && let Some(stack) = motion.stacks.get(&node.id)
    {
        // `stack_presented_h` already subtracts `stack.nested_deficits`, so bottom-up
        // traversal stops at the first enclosing descendant stack without double-counting.
        let raw = stack_deficit(idx, stack);
        let deficit = if raw.abs() <= 1e-6 { 0.0 } else { raw };
        return ((deficit, stack.moving, stack.growing), skip_subtree(nodes, idx, limit));
    }
    combine_children(nodes, geom, motion, non_growth_virtual, is_exiting, stack_deficit, idx, limit)
}

/// Customizable counterpart of [`compute_nested_growth_deficit`] for callers that evaluate
/// nested stack deficits without holding `virtuals` or with pre-apply per-stack projections.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_nested_growth_deficit_with<V, E, D>(
    nodes: &[Node],
    present_limit: usize,
    geom: types::NodeGeom<'_>,
    motion: &tracks::MotionState,
    non_growth_virtual: V,
    is_exiting: E,
    stack_deficit: D,
    root_idx: usize,
) -> (f64, bool, bool)
where
    V: Fn(&Node) -> bool + Copy,
    E: Fn(&Node) -> bool + Copy,
    D: Fn(usize, &Stack) -> f64 + Copy,
{
    if motion.stacks.is_empty() || root_idx >= nodes.len() {
        return (0.0, false, false);
    }
    let live_end = present_limit.min(nodes.len());
    let limit = if root_idx < live_end { live_end } else { nodes.len() };
    visit(nodes, geom, motion, non_growth_virtual, is_exiting, stack_deficit, root_idx, limit).0
}

/// Computes `(deficit_pt, any_moving, any_growing)` for all live in-flow descendant growth stacks
/// inside `root_idx` (including `root_idx` itself when it is a growth stack), directly from
/// `MotionState` (`layout_h - stack_presented_h`).
///
/// Positive deficits indicate unrevealed growing height; negative deficits indicate extra
/// collapsing/closing height. Vertical containers sum child deficits while horizontal/parallel
/// containers compare `max(child_layout_h) - max(child_presented_h)`. Traversal stops at nested scrollports,
/// non-growth virtual lists/grids, and exiting subtrees.
#[doc(hidden)] pub fn compute_nested_growth_deficit(
    nodes: &[Node],
    present_limit: usize,
    geom: types::NodeGeom<'_>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    motion: &tracks::MotionState,
    is_exiting: impl Fn(NodeId) -> bool + Copy,
    root_idx: usize,
) -> (f64, bool, bool) {
    compute_nested_growth_deficit_with(
        nodes,
        present_limit,
        geom,
        motion,
        |node| {
            node.virtual_list()
                && !virtuals
                    .get(node.path.as_str())
                    .is_some_and(crate::el::virtual_list::VirtualList::uses_growth_rows)
        },
        |node| is_exiting(node.id),
        |idx, stack| {
            let t = geom.target(nodes, idx);
            let layout_h = f64::from((t[3] - t[1]).max(0.0));
            layout_h - tracks::MotionState::stack_presented_h(stack, &stack.order, &motion.grows)
        },
        root_idx,
    )
}

#[allow(clippy::too_many_arguments)]
fn combine_children_tree<V, E, D>(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    motion: &tracks::MotionState,
    non_growth_virtual: V,
    is_exiting: E,
    stack_deficit: D,
    parent_idx: usize,
    cap: usize,
    present_only: bool,
) -> (f64, bool, bool)
where
    V: Fn(&Node) -> bool + Copy,
    E: Fn(&Node) -> bool + Copy,
    D: Fn(usize, &Stack) -> f64 + Copy,
{
    let vertical = node_stacks_vertically(geom.layout, tree.node(parent_idx));
    let mut sum = 0.0f64;
    let mut max_layout_h = 0.0f64;
    let mut max_presented_h = 0.0f64;
    let mut any_moving = false;
    let mut any_growing = false;
    let mut step = |k: usize, child: &Node| {
        if k >= cap || (present_only && !tree.is_present(k)) {
            return;
        }
        let in_flow_live = child.in_flow() && !is_exiting(child);
        let child_layout_h = if !vertical && in_flow_live {
            let t = geom.target_of(child, geom.origin(k));
            f64::from((t[3] - t[1]).max(0.0))
        } else {
            0.0
        };
        let (u, mv, gr) = visit_tree(
            tree, geom, motion, non_growth_virtual, is_exiting, stack_deficit, k, cap, present_only,
        );
        if vertical {
            sum += u;
        } else if in_flow_live {
            let child_presented_h = (child_layout_h - u).max(0.0);
            max_layout_h = max_layout_h.max(child_layout_h);
            max_presented_h = max_presented_h.max(child_presented_h);
        }
        any_moving |= mv;
        any_growing |= gr;
    };
    if tree.topo_is_synced() {
        for k in tree.children(parent_idx) {
            step(k, tree.node(k));
        }
    } else if present_only {
        for (k, child) in tree.walk_present_nodes() {
            if k != parent_idx && child.parent() == Some(parent_idx) {
                step(k, child);
            }
        }
    } else {
        for (k, child) in tree.walk_nodes() {
            if k != parent_idx && child.parent() == Some(parent_idx) {
                step(k, child);
            }
        }
    }
    let combined = if vertical { sum } else { max_layout_h - max_presented_h };
    let combined = if combined.abs() <= 1e-6 { 0.0 } else { combined };
    (combined, any_moving, any_growing)
}

#[allow(clippy::too_many_arguments)]
fn visit_tree<V, E, D>(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    motion: &tracks::MotionState,
    non_growth_virtual: V,
    is_exiting: E,
    stack_deficit: D,
    idx: usize,
    cap: usize,
    present_only: bool,
) -> (f64, bool, bool)
where
    V: Fn(&Node) -> bool + Copy,
    E: Fn(&Node) -> bool + Copy,
    D: Fn(usize, &Stack) -> f64 + Copy,
{
    let node = tree.node(idx);
    if !node.in_flow() || node.scroll.is_some() || non_growth_virtual(node) || is_exiting(node) {
        return (0.0, false, false);
    }
    if node.growth.is_some()
        && let Some(stack) = motion.stacks.get(&node.id)
    {
        let raw = stack_deficit(idx, stack);
        let deficit = if raw.abs() <= 1e-6 { 0.0 } else { raw };
        return (deficit, stack.moving, stack.growing);
    }
    combine_children_tree(
        tree, geom, motion, non_growth_virtual, is_exiting, stack_deficit, idx, cap, present_only,
    )
}

/// `TreeState` counterpart of [`compute_nested_growth_deficit_with`].
///
/// Under sparse `SlotId` storage, `root_idx` may be any live slot (including an exiting root, as
/// when inspecting a retired subtree) up to `tree.slot_cap()`. Passing `present_limit <
/// tree.live_len()` (e.g. `tree.present_count()`) for a present root skips exiting descendants via
/// `TreeState::is_present` rather than comparing sparse slot indices against `present_limit`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_nested_growth_deficit_with_tree<V, E, D>(
    tree: &types::TreeState,
    present_limit: usize,
    geom: types::NodeGeom<'_>,
    motion: &tracks::MotionState,
    non_growth_virtual: V,
    is_exiting: E,
    stack_deficit: D,
    root_idx: usize,
) -> (f64, bool, bool)
where
    V: Fn(&Node) -> bool + Copy,
    E: Fn(&Node) -> bool + Copy,
    D: Fn(usize, &Stack) -> f64 + Copy,
{
    if motion.stacks.is_empty() || !tree.is_alive(root_idx) {
        return (0.0, false, false);
    }
    let cap = tree.slot_cap();
    let present_only = tree.is_present(root_idx) && present_limit < tree.live_len();
    visit_tree(
        tree, geom, motion, non_growth_virtual, is_exiting, stack_deficit, root_idx, cap, present_only,
    )
}

/// `TreeState` counterpart of [`compute_nested_growth_deficit`].
#[doc(hidden)] pub fn compute_nested_growth_deficit_tree(
    tree: &types::TreeState,
    present_limit: usize,
    geom: types::NodeGeom<'_>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    motion: &tracks::MotionState,
    is_exiting: impl Fn(NodeId) -> bool + Copy,
    root_idx: usize,
) -> (f64, bool, bool) {
    compute_nested_growth_deficit_with_tree(
        tree,
        present_limit,
        geom,
        motion,
        |node| {
            node.virtual_list()
                && !virtuals
                    .get(node.path.as_str())
                    .is_some_and(crate::el::virtual_list::VirtualList::uses_growth_rows)
        },
        |node| is_exiting(node.id),
        |idx, stack| {
            let t = geom.target_of(tree.node(idx), geom.origin(idx));
            let layout_h = f64::from((t[3] - t[1]).max(0.0));
            layout_h - tracks::MotionState::stack_presented_h(stack, &stack.order, &motion.grows)
        },
        root_idx,
    )
}

/// Marks direct in-flow children of forward-vertical non-growth, non-scroll, non-virtual containers
/// whose preceding in-flow sibling subtrees carry a non-zero cumulative nested growth deficit
/// (`cum_deficit.abs() > 1e-6`), matching `place_growth_rows`'s `cum_dy = -deficit` shift so
/// `apply` keeps `prop::FRAME.y` instant only when `row_dy` actually drives those siblings.
#[doc(hidden)] pub fn mark_growth_shifted_siblings(
    growth_indices: &[usize],
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    motion: &tracks::MotionState,
    is_exiting: impl Fn(NodeId) -> bool + Copy,
) -> Vec<bool> {
    if growth_indices.is_empty() || motion.stacks.is_empty() {
        return Vec::new();
    }
    let mut ancestors: Vec<usize> = Vec::new();
    for &gi in growth_indices {
        if !tree.is_present(gi) {
            continue;
        }
        let gn = tree.node(gi);
        if !gn.in_flow() || !motion.stacks.contains_key(&gn.id) {
            continue;
        }
        let mut cur = gn.parent();
        while let Some(p) = cur {
            let Some(pn) = tree.get_node(p).filter(|_| tree.is_present(p)) else {
                break;
            };
            if pn.scroll.is_some() || pn.growth.is_some() {
                break;
            }
            if !pn.virtual_list()
                && node_stacks_forward_vertically(geom.layout, pn)
                && !ancestors.contains(&p)
            {
                ancestors.push(p);
            }
            let non_growth_virtual = pn.virtual_list()
                && !virtuals
                    .get(pn.path.as_str())
                    .is_some_and(crate::el::virtual_list::VirtualList::uses_growth_rows);
            if !pn.in_flow() || non_growth_virtual {
                break;
            }
            cur = pn.parent();
        }
    }
    if ancestors.is_empty() {
        return Vec::new();
    }
    let cap = tree.slot_cap();
    let present_count = tree.present_count();
    let mut shifted = Vec::new();
    for p in ancestors {
        let mut cum_deficit = 0.0f64;
        for ch in tree.children(p) {
            if !tree.is_present(ch) {
                continue;
            }
            let cn = tree.node(ch);
            if cn.in_flow() && !is_exiting(cn.id) {
                if cum_deficit.abs() > 1e-6 {
                    if shifted.is_empty() {
                        shifted.resize(cap, false);
                    }
                    shifted[ch] = true;
                }
                cum_deficit += compute_nested_growth_deficit_tree(
                    tree,
                    present_count,
                    geom,
                    virtuals,
                    motion,
                    is_exiting,
                    ch,
                )
                .0;
            }
        }
    }
    shifted
}
