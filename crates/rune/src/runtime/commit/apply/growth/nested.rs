//! Bottom-up nested growth-deficit aggregation across descendant `.growth(...)` stacks and
//! vertical growth-row virtual lists (`VirtualList::uses_growth_rows`).
use super::*;

/// Returns whether `node` stacks children vertically, reading its live mounted Taffy style when
/// still mounted and falling back to the flatten-time `NodeLayoutFlags` snapshot for retired,
/// compacted, recycled, or released nodes.
#[inline]
pub(in crate::runtime) fn node_stacks_vertically(taffy: &LayoutEngine, node: &Node) -> bool {
    taffy.mounted_style(node.id.0, node.taffy).map_or_else(
        || node.stacks_vertically(),
        |style| types::NodeLayoutFlags::from_style(style).stacks_vertically(),
    )
}

/// Returns whether `node` stacks children top-to-bottom in tree order (`FlexDirection::Column`
/// or `Display::Block`, excluding `ColumnReverse`), reading its live mounted Taffy style when
/// mounted and falling back to `NodeLayoutFlags` otherwise.
#[inline]
pub(in crate::runtime) fn node_stacks_forward_vertically(taffy: &LayoutEngine, node: &Node) -> bool {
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

fn combine_children<F: Fn(NodeId) -> bool + Copy>(
    nodes: &[Node],
    taffy: &LayoutEngine,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    motion: &tracks::MotionState,
    is_exiting: F,
    parent_idx: usize,
    limit: usize,
) -> ((f64, bool, bool), usize) {
    let vertical = node_stacks_vertically(taffy, &nodes[parent_idx]);
    let mut sum = 0.0f64;
    let mut max_layout_h = 0.0f64;
    let mut max_presented_h = 0.0f64;
    let mut any_moving = false;
    let mut any_growing = false;
    let mut k = parent_idx + 1;
    while k < limit && nodes[k].parent().is_some_and(|p| p >= parent_idx) {
        let child = &nodes[k];
        let in_flow_live = child.in_flow() && !is_exiting(child.id);
        let child_layout_h = if !vertical && in_flow_live {
            f64::from((child.target[3] - child.target[1]).max(0.0))
        } else {
            0.0
        };
        let ((u, mv, gr), next_k) = visit(nodes, taffy, virtuals, motion, is_exiting, k, limit);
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

fn visit<F: Fn(NodeId) -> bool + Copy>(
    nodes: &[Node],
    taffy: &LayoutEngine,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    motion: &tracks::MotionState,
    is_exiting: F,
    idx: usize,
    limit: usize,
) -> ((f64, bool, bool), usize) {
    let node = &nodes[idx];
    let non_growth_virtual = node.virtual_list()
        && !virtuals
            .get(node.path.as_str())
            .is_some_and(crate::el::virtual_list::VirtualList::uses_growth_rows);
    if !node.in_flow() || node.scroll.is_some() || non_growth_virtual || is_exiting(node.id) {
        return ((0.0, false, false), skip_subtree(nodes, idx, limit));
    }
    if node.growth.is_some()
        && let Some(stack) = motion.stacks.get(&node.id)
    {
        // `stack_presented_h` already subtracts `stack.nested_deficits`, so bottom-up
        // traversal stops at the first enclosing descendant stack without double-counting.
        let layout_h = f64::from((node.target[3] - node.target[1]).max(0.0));
        let presented_h = tracks::MotionState::stack_presented_h(stack, &stack.order, &motion.grows);
        let raw = layout_h - presented_h;
        let deficit = if raw.abs() <= 1e-6 { 0.0 } else { raw };
        return ((deficit, stack.moving, stack.growing), skip_subtree(nodes, idx, limit));
    }
    combine_children(nodes, taffy, virtuals, motion, is_exiting, idx, limit)
}

/// Computes `(deficit_pt, any_moving, any_growing)` for all live in-flow descendant growth stacks
/// inside `root_idx` (including `root_idx` itself when it is a growth stack), directly from
/// `MotionState` (`layout_h - stack_presented_h`).
///
/// Positive deficits indicate unrevealed growing height; negative deficits indicate extra
/// collapsing/closing height. Vertical containers sum child deficits while horizontal/parallel
/// containers compare `max(child_layout_h) - max(child_presented_h)`. Traversal stops at nested scrollports,
/// non-growth virtual lists/grids, and exiting subtrees.
pub(in crate::runtime) fn compute_nested_growth_deficit(
    nodes: &[Node],
    present_len: usize,
    taffy: &LayoutEngine,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    motion: &tracks::MotionState,
    is_exiting: impl Fn(NodeId) -> bool + Copy,
    root_idx: usize,
) -> (f64, bool, bool) {
    if motion.stacks.is_empty() || root_idx >= nodes.len() {
        return (0.0, false, false);
    }
    let live_end = present_len.min(nodes.len());
    let limit = if root_idx < live_end { live_end } else { nodes.len() };
    visit(nodes, taffy, virtuals, motion, is_exiting, root_idx, limit).0
}
