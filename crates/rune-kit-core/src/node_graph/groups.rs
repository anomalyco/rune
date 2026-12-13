//! Auto-sized group bounds derivation, member world-position preservation, and drag-to-reparent
//! hit testing.

use std::collections::VecDeque;

use super::geometry::{ancestor_depth, has_ancestor_in, point_in_rect, resolve_world_position};
use super::machine::NodeGraphPhase;
use super::types::{GraphNode, GraphNodeId};

/// Returns node indices in bottom-up order (every child before its parent). Malformed cyclic
/// parent links terminate safely and are appended deterministically at the end.
pub(crate) fn bottom_up_order(nodes: &[GraphNode]) -> Vec<usize> {
    let n = nodes.len();
    if n == 0 {
        return Vec::new();
    }
    let mut parent_idx: Vec<Option<usize>> = vec![None; n];
    let mut child_count: Vec<usize> = vec![0; n];
    for (i, node) in nodes.iter().enumerate() {
        if let Some(pid) = &node.parent
            && let Some(p) = nodes.iter().position(|cand| &cand.id == pid)
            && p != i
        {
            parent_idx[i] = Some(p);
            child_count[p] += 1;
        }
    }
    let mut queue: VecDeque<usize> = (0..n).filter(|&i| child_count[i] == 0).collect();
    let mut order = Vec::with_capacity(n);
    let mut visited = vec![false; n];
    while let Some(i) = queue.pop_front() {
        if visited[i] {
            continue;
        }
        visited[i] = true;
        order.push(i);
        if let Some(p) = parent_idx[i] {
            child_count[p] = child_count[p].saturating_sub(1);
            if child_count[p] == 0 {
                queue.push_back(p);
            }
        }
    }
    if order.len() < n {
        for i in 0..n {
            if !visited[i] {
                order.push(i);
            }
        }
    }
    order
}

/// Computes each node's effective world-space rectangle `[x, y, w, h]` bottom-up, accounting for
/// active node drags and visual detachment of dragged members from their parent groups.
pub(crate) fn compute_effective_rects(
    nodes: &[GraphNode],
    phase: &NodeGraphPhase,
) -> Vec<[f32; 4]> {
    let n = nodes.len();
    if n == 0 {
        return Vec::new();
    }
    let drag_info: Option<(&[(GraphNodeId, [f32; 2])], [f32; 2])> = match phase {
        NodeGraphPhase::DraggingNodes { origins, delta, moved: true, .. } => {
            Some((origins.as_slice(), *delta))
        }
        _ => None,
    };

    let mut is_detached = vec![false; n];
    let mut moved_world = vec![[0.0; 2]; n];
    for (i, node) in nodes.iter().enumerate() {
        let base = resolve_world_position(nodes, &node.id).unwrap_or(node.position);
        let detached =
            drag_info.is_some_and(|(origins, _)| origins.iter().any(|(oid, _)| oid == &node.id));
        is_detached[i] = detached;
        let moving = detached
            || drag_info.is_some_and(|(origins, _)| {
                has_ancestor_in(nodes, &node.id, |aid| {
                    origins.iter().any(|(oid, _)| oid == aid)
                })
            });
        moved_world[i] = if moving
            && let Some((_, delta)) = drag_info
        {
            [base[0] + delta[0], base[1] + delta[1]]
        } else {
            base
        };
    }

    let mut rects = vec![[0.0; 4]; n];
    let mut computed = vec![false; n];
    for i in bottom_up_order(nodes) {
        if let Some(pad) = nodes[i].group_padding {
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            let mut any = false;
            for c in 0..n {
                if c != i
                    && computed[c]
                    && !is_detached[c]
                    && nodes[c].parent.as_ref() == Some(&nodes[i].id)
                {
                    let r = rects[c];
                    min_x = min_x.min(r[0]);
                    min_y = min_y.min(r[1]);
                    max_x = max_x.max(r[0] + r[2]);
                    max_y = max_y.max(r[1] + r[3]);
                    any = true;
                }
            }
            if any {
                let gx = min_x - pad.left;
                let gy = min_y - pad.top;
                let gw = ((max_x + pad.right) - gx).max(24.0);
                let gh = ((max_y + pad.bottom) - gy).max(24.0);
                rects[i] = [gx, gy, gw, gh];
            } else {
                let fb = [
                    nodes[i].fallback_size[0].max(24.0),
                    nodes[i].fallback_size[1].max(24.0),
                ];
                rects[i] = [moved_world[i][0], moved_world[i][1], fb[0], fb[1]];
            }
        } else {
            rects[i] = [moved_world[i][0], moved_world[i][1], nodes[i].size[0], nodes[i].size[1]];
        }
        computed[i] = true;
    }
    rects
}

/// Derives every auto-sized group's committed position and size bottom-up from its members plus
/// padding, preserving every member's world position so nothing jumps on refit.
pub(crate) fn refit_groups_in_place(nodes: &mut [GraphNode]) {
    let n = nodes.len();
    if n == 0 || !nodes.iter().any(GraphNode::is_group) {
        return;
    }
    let mut world_pos: Vec<[f32; 2]> = nodes
        .iter()
        .map(|node| resolve_world_position(nodes, &node.id).unwrap_or(node.position))
        .collect();
    let mut rects = vec![[0.0; 4]; n];
    let mut computed = vec![false; n];
    for i in bottom_up_order(nodes) {
        if let Some(pad) = nodes[i].group_padding {
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            let mut any = false;
            for c in 0..n {
                if c != i
                    && computed[c]
                    && nodes[c].parent.as_ref() == Some(&nodes[i].id)
                {
                    let r = rects[c];
                    min_x = min_x.min(r[0]);
                    min_y = min_y.min(r[1]);
                    max_x = max_x.max(r[0] + r[2]);
                    max_y = max_y.max(r[1] + r[3]);
                    any = true;
                }
            }
            if any {
                let gx = min_x - pad.left;
                let gy = min_y - pad.top;
                let gw = ((max_x + pad.right) - gx).max(24.0);
                let gh = ((max_y + pad.bottom) - gy).max(24.0);
                world_pos[i] = [gx, gy];
                nodes[i].size = [gw, gh];
                rects[i] = [gx, gy, gw, gh];
            } else {
                let fb = [
                    nodes[i].fallback_size[0].max(24.0),
                    nodes[i].fallback_size[1].max(24.0),
                ];
                nodes[i].size = fb;
                rects[i] = [world_pos[i][0], world_pos[i][1], fb[0], fb[1]];
            }
        } else {
            rects[i] = [world_pos[i][0], world_pos[i][1], nodes[i].size[0], nodes[i].size[1]];
        }
        computed[i] = true;
    }

    let parent_indices: Vec<Option<usize>> = nodes
        .iter()
        .map(|node| {
            node.parent
                .as_ref()
                .and_then(|pid| nodes.iter().position(|cand| &cand.id == pid))
        })
        .collect();
    let is_group: Vec<bool> = nodes.iter().map(GraphNode::is_group).collect();
    for i in 0..n {
        let parent_is_group = parent_indices[i].is_some_and(|pi| is_group[pi]);
        if !is_group[i] && !parent_is_group {
            continue;
        }
        nodes[i].position = match parent_indices[i] {
            Some(pi) if pi != i => [
                world_pos[i][0] - world_pos[pi][0] + 0.0,
                world_pos[i][1] - world_pos[pi][1] + 0.0,
            ],
            _ => [world_pos[i][0] + 0.0, world_pos[i][1] + 0.0],
        };
    }
}

/// Reparents every eligible node in `ids` to `parent` (`None` = root) while preserving each
/// node's committed world position. Rejects missing targets, self-parenting, and parent cycles.
/// Returns the deduplicated IDs whose parent actually changed.
pub(crate) fn apply_reparent_in_place(
    nodes: &mut [GraphNode],
    ids: &[GraphNodeId],
    parent: Option<GraphNodeId>,
) -> Vec<GraphNodeId> {
    if ids.is_empty() {
        return Vec::new();
    }
    let target_world = if let Some(pid) = &parent {
        let Some(pos) = resolve_world_position(nodes, pid) else {
            return Vec::new();
        };
        pos
    } else {
        [0.0, 0.0]
    };

    let world_before: Vec<[f32; 2]> = nodes
        .iter()
        .map(|n| resolve_world_position(nodes, &n.id).unwrap_or(n.position))
        .collect();

    let mut changed = Vec::new();
    for id in ids {
        if changed.contains(id) {
            continue;
        }
        let Some(idx) = nodes.iter().position(|n| &n.id == id) else {
            continue;
        };
        if nodes[idx].parent == parent {
            continue;
        }
        if let Some(pid) = &parent
            && (pid == id || has_ancestor_in(nodes, pid, |aid| aid == id))
        {
            continue;
        }
        let w = world_before[idx];
        nodes[idx].parent = parent.clone();
        nodes[idx].position = [w[0] - target_world[0] + 0.0, w[1] - target_world[1] + 0.0];
        changed.push(id.clone());
    }
    changed
}

/// Returns the innermost eligible auto-sized group containing `world_point` that is neither in
/// `excluded_roots` nor a descendant of one.
pub(crate) fn hit_test_group_in(
    nodes: &[GraphNode],
    rects: &[[f32; 4]],
    world_point: [f32; 2],
    excluded_roots: &[GraphNodeId],
) -> Option<GraphNodeId> {
    let mut best: Option<(usize, usize, f32)> = None; // (idx, depth, area)
    for (idx, node) in nodes.iter().enumerate() {
        if !node.is_group() {
            continue;
        }
        if excluded_roots.contains(&node.id)
            || has_ancestor_in(nodes, &node.id, |aid| excluded_roots.contains(aid))
        {
            continue;
        }
        let rect = rects[idx];
        if !point_in_rect(world_point, rect) {
            continue;
        }
        let depth = ancestor_depth(nodes, &node.id);
        let area = rect[2] * rect[3];
        let replace = match best {
            None => true,
            Some((_, best_depth, best_area)) => {
                depth > best_depth || (depth == best_depth && area <= best_area)
            }
        };
        if replace {
            best = Some((idx, depth, area));
        }
    }
    best.map(|(idx, _, _)| nodes[idx].id.clone())
}