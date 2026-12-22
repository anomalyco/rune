//! Auto-sized group bounds derivation, member world-position preservation, and drag-to-reparent
//! hit testing.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::geometry::{has_ancestor_in, point_in_rect, resolve_world_position};
use super::machine::NodeGraphPhase;
use super::scratch::{LayoutScratch, NodeGraphScratch, NodeIndex, with_node_graph_scratch};
use super::state::NodeGraphState;
use super::types::{GraphNode, GraphNodeId, GroupLayout, GroupPadding};

const NO_CHILD: usize = usize::MAX;

/// Builds a first-match `GraphNodeId -> index` table backed by std SipHash.
pub(super) fn build_node_index(nodes: &[GraphNode]) -> HashMap<&GraphNodeId, usize> {
    let mut index = HashMap::with_capacity(nodes.len());
    for (i, node) in nodes.iter().enumerate() {
        index.entry(&node.id).or_insert(i);
    }
    index
}

/// Builds an O(N) parent/child hierarchy into `h`, detects every node in or descending from a
/// parent cycle (including self-parenting), and computes a deterministic bottom-up order over
/// acyclic nodes (reusing `h.acyclic_bottom_up` directly as Kahn's FIFO queue).
fn build_hierarchy_into(nodes: &[GraphNode], index: &NodeIndex, h: &mut LayoutScratch) {
    let n = nodes.len();
    h.parent_idx.clear();
    h.parent_idx.resize(n, None);
    h.child_head.clear();
    h.child_head.resize(n, NO_CHILD);
    h.child_next.clear();
    h.child_next.resize(n, NO_CHILD);
    // Iterate in reverse so prepending into each parent's intrusive list preserves ascending
    // node-index (FIFO) order without a separate tail array or reversal pass.
    for (i, node) in nodes.iter().enumerate().rev() {
        if let Some(pid) = &node.parent
            && let Some(p) = index.get(nodes, pid)
        {
            h.parent_idx[i] = Some(p);
            if p != i {
                h.child_next[i] = h.child_head[p];
                h.child_head[p] = i;
            }
        }
    }

    // 3-state traversal: 0 = unvisited, 1 = visiting, 2 = acyclic, 3 = cyclic.
    h.visit_state.clear();
    h.visit_state.resize(n, 0);
    h.in_cycle.clear();
    h.in_cycle.resize(n, false);
    for start in 0..n {
        if h.visit_state[start] >= 2 {
            continue;
        }
        h.chain.clear();
        let mut cur = Some(start);
        let outcome: u8 = loop {
            let Some(u) = cur else {
                break 2;
            };
            match h.visit_state[u] {
                0 => {
                    h.visit_state[u] = 1;
                    h.chain.push(u);
                    cur = h.parent_idx[u];
                }
                1 | 3 => break 3,
                _ => break 2,
            }
        };
        for &u in &h.chain {
            h.visit_state[u] = outcome;
            if outcome == 3 {
                h.in_cycle[u] = true;
            }
        }
    }

    // Kahn's bottom-up order strictly over acyclic nodes (every acyclic child before its parent).
    h.remaining_children.clear();
    h.remaining_children.resize(n, 0);
    for (&in_cyc, &parent) in h.in_cycle.iter().zip(&h.parent_idx) {
        if !in_cyc
            && let Some(p) = parent
            && !h.in_cycle[p]
        {
            h.remaining_children[p] += 1;
        }
    }
    h.acyclic_bottom_up.clear();
    h.acyclic_bottom_up.reserve(n);
    for (i, (&in_cyc, &rem)) in h.in_cycle.iter().zip(&h.remaining_children).enumerate() {
        if !in_cyc && rem == 0 {
            h.acyclic_bottom_up.push(i);
        }
    }
    let mut head = 0usize;
    while head < h.acyclic_bottom_up.len() {
        let i = h.acyclic_bottom_up[head];
        head += 1;
        if let Some(p) = h.parent_idx[i]
            && !h.in_cycle[p]
        {
            h.remaining_children[p] = h.remaining_children[p].saturating_sub(1);
            if h.remaining_children[p] == 0 {
                h.acyclic_bottom_up.push(p);
            }
        }
    }
}

/// Computes each node's effective world-space rectangle `[x, y, w, h]` in O(N), accounting for
/// active node drags, bottom-up auto-sized group derivation, and visual detachment of dragged
/// members from their parent groups. Cyclic nodes are left untouched without drift.
pub(crate) fn compute_effective_rects(
    nodes: &[GraphNode],
    groups: &BTreeMap<GraphNodeId, GroupLayout>,
    phase: &NodeGraphPhase,
) -> Vec<[f32; 4]> {
    if nodes.is_empty() {
        return Vec::new();
    }
    with_node_graph_scratch(|scratch| {
        compute_effective_rects_into(nodes, groups, phase, scratch);
        scratch.layout.rects.clone()
    })
}

/// Populates `scratch.index` (first-match SipHash) and `scratch.layout.rects` in O(N) using only
/// pooled buffers so callers (such as `sync_live_shapes` and `hit_test_edge`) reuse both across
/// edge and overlay passes with zero warm-frame container allocations.
pub(super) fn compute_effective_rects_into(
    nodes: &[GraphNode],
    groups: &BTreeMap<GraphNodeId, GroupLayout>,
    phase: &NodeGraphPhase,
    scratch: &mut NodeGraphScratch,
) {
    let index = &mut scratch.index;
    let h = &mut scratch.layout;
    let n = nodes.len();
    if n == 0 {
        index.clear();
        h.rects.clear();
        return;
    }
    index.build(nodes);
    build_hierarchy_into(nodes, index, h);
    let drag_info: Option<(&[(GraphNodeId, [f32; 2])], [f32; 2])> = match phase {
        NodeGraphPhase::DraggingNodes { origins, delta, moved: true, .. } => {
            Some((origins.as_slice(), *delta))
        }
        _ => None,
    };

    h.is_detached.clear();
    h.is_detached.resize(n, false);
    if let Some((origins, _)) = drag_info {
        for (oid, _) in origins {
            if let Some(i) = index.get(nodes, oid) {
                h.is_detached[i] = true;
            }
        }
    }

    // Compute world positions and active drag propagation top-down for acyclic nodes in O(N).
    h.world_pos.clear();
    h.world_pos.resize(n, [0.0; 2]);
    h.is_moving.clear();
    h.is_moving.extend_from_slice(&h.is_detached);
    for &i in h.acyclic_bottom_up.iter().rev() {
        if let Some(p) = h.parent_idx[i] {
            let parent_pos = h.world_pos[p];
            h.world_pos[i] = [
                parent_pos[0] + nodes[i].position[0],
                parent_pos[1] + nodes[i].position[1],
            ];
            if h.is_moving[p] {
                h.is_moving[i] = true;
            }
        } else {
            h.world_pos[i] = nodes[i].position;
        }
    }
    for (i, node) in nodes.iter().enumerate() {
        if h.in_cycle[i] {
            h.world_pos[i] = resolve_world_position(nodes, &node.id).unwrap_or(node.position);
            if !h.is_moving[i]
                && let Some((origins, _)) = drag_info
            {
                h.is_moving[i] = has_ancestor_in(nodes, &node.id, |aid| {
                    origins.iter().any(|(oid, _)| oid == aid)
                });
            }
        }
    }

    if let Some((_, delta)) = drag_info {
        for (pos, &moving) in h.world_pos.iter_mut().zip(&h.is_moving) {
            if moving {
                *pos = [pos[0] + delta[0], pos[1] + delta[1]];
            }
        }
    }

    h.rects.clear();
    h.rects.resize(n, [0.0; 4]);
    for &i in &h.acyclic_bottom_up {
        if let Some(layout) = groups.get(&nodes[i].id) {
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            let mut any = false;
            let mut c = h.child_head[i];
            while c != NO_CHILD {
                if !h.in_cycle[c] && !h.is_detached[c] {
                    let r = h.rects[c];
                    min_x = min_x.min(r[0]);
                    min_y = min_y.min(r[1]);
                    max_x = max_x.max(r[0] + r[2]);
                    max_y = max_y.max(r[1] + r[3]);
                    any = true;
                }
                c = h.child_next[c];
            }
            if any {
                let pad = layout.padding;
                let gx = min_x - pad.left;
                let gy = min_y - pad.top;
                let gw = ((max_x + pad.right) - gx).max(24.0);
                let gh = ((max_y + pad.bottom) - gy).max(24.0);
                h.rects[i] = [gx, gy, gw, gh];
            } else {
                let fb = [layout.fallback_size[0].max(24.0), layout.fallback_size[1].max(24.0)];
                let pos = h.world_pos[i];
                h.rects[i] = [pos[0], pos[1], fb[0], fb[1]];
            }
        } else {
            let pos = h.world_pos[i];
            h.rects[i] = [pos[0], pos[1], nodes[i].size[0], nodes[i].size[1]];
        }
    }
    for (i, node) in nodes.iter().enumerate() {
        if h.in_cycle[i] {
            let pos = h.world_pos[i];
            h.rects[i] = [pos[0], pos[1], node.size[0], node.size[1]];
        }
    }
}

/// Derives every acyclic auto-sized group's committed position and size bottom-up from its members
/// plus padding, preserving every member's world position. Nodes in cyclic parent chains are
/// skipped cleanly so coordinates never drift or double.
pub(crate) fn refit_groups_in_place(
    nodes: &mut [GraphNode],
    groups: &BTreeMap<GraphNodeId, GroupLayout>,
) {
    let n = nodes.len();
    if n == 0 || groups.is_empty() {
        return;
    }
    with_node_graph_scratch(|scratch| {
        scratch.index.build(nodes);
        let h = &mut scratch.layout;
        build_hierarchy_into(nodes, &scratch.index, h);

        // Top-down world positions for acyclic nodes only.
        h.world_pos.clear();
        h.world_pos.resize(n, [0.0; 2]);
        for &i in h.acyclic_bottom_up.iter().rev() {
            h.world_pos[i] = match h.parent_idx[i] {
                Some(p) => {
                    let parent_pos = h.world_pos[p];
                    [parent_pos[0] + nodes[i].position[0], parent_pos[1] + nodes[i].position[1]]
                }
                None => nodes[i].position,
            };
        }

        h.rects.clear();
        h.rects.resize(n, [0.0; 4]);
        for &i in &h.acyclic_bottom_up {
            if let Some(layout) = groups.get(&nodes[i].id) {
                let mut min_x = f32::INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_x = f32::NEG_INFINITY;
                let mut max_y = f32::NEG_INFINITY;
                let mut any = false;
                let mut c = h.child_head[i];
                while c != NO_CHILD {
                    if !h.in_cycle[c] {
                        let r = h.rects[c];
                        min_x = min_x.min(r[0]);
                        min_y = min_y.min(r[1]);
                        max_x = max_x.max(r[0] + r[2]);
                        max_y = max_y.max(r[1] + r[3]);
                        any = true;
                    }
                    c = h.child_next[c];
                }
                if any {
                    let pad = layout.padding;
                    let gx = min_x - pad.left;
                    let gy = min_y - pad.top;
                    let gw = ((max_x + pad.right) - gx).max(24.0);
                    let gh = ((max_y + pad.bottom) - gy).max(24.0);
                    h.world_pos[i] = [gx, gy];
                    nodes[i].size = [gw, gh];
                    h.rects[i] = [gx, gy, gw, gh];
                } else {
                    let fb = [layout.fallback_size[0].max(24.0), layout.fallback_size[1].max(24.0)];
                    let pos = h.world_pos[i];
                    nodes[i].size = fb;
                    h.rects[i] = [pos[0], pos[1], fb[0], fb[1]];
                }
            } else {
                let pos = h.world_pos[i];
                h.rects[i] = [pos[0], pos[1], nodes[i].size[0], nodes[i].size[1]];
            }
        }

        // Rewrite local positions strictly for acyclic groups and acyclic children of acyclic groups.
        for &i in &h.acyclic_bottom_up {
            let is_grp = groups.contains_key(&nodes[i].id);
            let parent_is_grp = h.parent_idx[i].is_some_and(|p| groups.contains_key(&nodes[p].id));
            if !is_grp && !parent_is_grp {
                continue;
            }
            let pos = h.world_pos[i];
            nodes[i].position = match h.parent_idx[i] {
                Some(p) => {
                    let parent_pos = h.world_pos[p];
                    [pos[0] - parent_pos[0] + 0.0, pos[1] - parent_pos[1] + 0.0]
                }
                None => [pos[0] + 0.0, pos[1] + 0.0],
            };
        }
    });
}

/// Walks precomputed `parent_idx` offsets with a `nodes.len()` cycle guard, matching
/// [`resolve_world_position`] for canonical starting indices.
fn resolve_world_position_indexed(
    nodes: &[GraphNode],
    parent_idx: &[Option<usize>],
    mut current: usize,
) -> [f32; 2] {
    let mut pos = nodes[current].position;
    for _ in 0..nodes.len() {
        let Some(p) = parent_idx[current] else { break };
        pos[0] += nodes[p].position[0];
        pos[1] += nodes[p].position[1];
        current = p;
    }
    pos
}

/// Returns `true` when `needle` is a strict ancestor of `current` in `parent_idx` (cycle-guarded).
fn has_ancestor_idx(parent_idx: &[Option<usize>], mut current: usize, needle: usize) -> bool {
    for _ in 0..parent_idx.len() {
        let Some(p) = parent_idx[current] else { return false };
        if p == needle {
            return true;
        }
        current = p;
    }
    false
}

/// Reparents every eligible node in `ids` to `parent` (`None` = root) while preserving each
/// node's committed world position. Rejects missing targets, self-parenting, and parent cycles.
/// Returns the deduplicated IDs whose parent actually changed.
pub(crate) fn apply_reparent_in_place(
    nodes: &mut [GraphNode],
    ids: &[GraphNodeId],
    parent: Option<GraphNodeId>,
) -> Vec<GraphNodeId> {
    let n = nodes.len();
    if ids.is_empty() || n == 0 {
        return Vec::new();
    }
    let index = build_node_index(nodes);
    let target_idx = if let Some(pid) = &parent {
        let Some(&i) = index.get(pid) else { return Vec::new() };
        Some(i)
    } else {
        None
    };
    let cap = ids.len().min(n);
    let mut seen: Option<HashSet<&GraphNodeId>> =
        (ids.len() > 8).then(|| HashSet::with_capacity(cap));
    let mut candidates: Vec<(&GraphNodeId, usize)> = Vec::with_capacity(cap);
    for id in ids {
        let Some(&idx) = index.get(id) else { continue };
        if nodes[idx].parent == parent {
            continue;
        }
        let fresh = match &mut seen {
            Some(set) => set.insert(id),
            None => !candidates.iter().any(|&(_, prev)| prev == idx),
        };
        if fresh {
            candidates.push((id, idx));
        }
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    let mut parent_idx: Vec<Option<usize>> = nodes
        .iter()
        .map(|node| node.parent.as_ref().and_then(|pid| index.get(pid).copied()))
        .collect();
    // Resolve pre-mutation positions child-to-root for target + candidates only so f32 rounding
    // stays bit-exact with `resolve_world_position` without touching unrelated nodes.
    let target_world = target_idx
        .map_or([0.0, 0.0], |i| resolve_world_position_indexed(nodes, &parent_idx, i));
    let candidate_worlds: Vec<[f32; 2]> = candidates
        .iter()
        .map(|&(_, idx)| resolve_world_position_indexed(nodes, &parent_idx, idx))
        .collect();

    let mut changed = Vec::with_capacity(candidates.len());
    for ((id, idx), w) in candidates.into_iter().zip(candidate_worlds) {
        if let Some(t_idx) = target_idx
            && (t_idx == idx || has_ancestor_idx(&parent_idx, t_idx, idx))
        {
            continue;
        }
        nodes[idx].parent = parent.clone();
        nodes[idx].position = [w[0] - target_world[0] + 0.0, w[1] - target_world[1] + 0.0];
        parent_idx[idx] = target_idx;
        changed.push(id.clone());
    }
    changed
}

/// Returns whether a drag drop over `candidate` should trigger a parent change for a node with
/// `cur_parent`. Preserves non-auto-sized parent relationships when `candidate` is `None`.
pub(crate) fn should_reparent_on_drop(
    cur_parent: Option<&GraphNodeId>,
    candidate: Option<&GraphNodeId>,
    groups: &BTreeMap<GraphNodeId, GroupLayout>,
) -> bool {
    if cur_parent == candidate {
        return false;
    }
    match candidate {
        Some(_) => true,
        None => cur_parent.is_some_and(|pid| groups.contains_key(pid)),
    }
}

/// Returns the innermost eligible auto-sized group containing `world_point` that is neither in
/// `excluded_roots` nor a descendant of one.
pub(crate) fn hit_test_group_in(
    nodes: &[GraphNode],
    groups: &BTreeMap<GraphNodeId, GroupLayout>,
    rects: &[[f32; 4]],
    world_point: [f32; 2],
    excluded_roots: &[GraphNodeId],
) -> Option<GraphNodeId> {
    let n = nodes.len();
    if groups.is_empty() || n == 0 {
        return None;
    }
    with_node_graph_scratch(|scratch| {
        let index = &mut scratch.index;
        let h = &mut scratch.layout;
        index.build(nodes);
        build_hierarchy_into(nodes, index, h);
        let excluded_set: Option<HashSet<&GraphNodeId>> =
            (excluded_roots.len() > 8).then(|| excluded_roots.iter().collect());
        let is_excluded = |id: &GraphNodeId| match &excluded_set {
            Some(set) => set.contains(id),
            None => excluded_roots.contains(id),
        };
        // Reuse `is_detached` as `excluded` and `remaining_children` as `depth` (dead after Kahn).
        h.is_detached.clear();
        h.is_detached.resize(n, false);
        h.remaining_children.clear();
        h.remaining_children.resize(n, 0);
        for &i in h.acyclic_bottom_up.iter().rev() {
            if let Some(p) = h.parent_idx[i] {
                let parent_excluded = h.is_detached[p];
                let parent_depth = h.remaining_children[p];
                h.is_detached[i] = parent_excluded || is_excluded(&nodes[i].id);
                h.remaining_children[i] = parent_depth + 1;
            } else {
                h.is_detached[i] = is_excluded(&nodes[i].id)
                    || nodes[i].parent.as_ref().is_some_and(is_excluded);
            }
        }
        let mut best: Option<(usize, usize, f32)> = None; // (idx, depth, area)
        for (idx, node) in nodes.iter().enumerate() {
            if !groups.contains_key(&node.id) {
                continue;
            }
            let Some(canon) = index.get(nodes, &node.id) else { continue };
            let skip = !excluded_roots.is_empty()
                && if h.in_cycle[canon] {
                    let mut hit = is_excluded(&node.id);
                    if !hit {
                        let mut cur = canon;
                        for _ in 0..n {
                            let Some(pid) = &nodes[cur].parent else { break };
                            if is_excluded(pid) {
                                hit = true;
                                break;
                            }
                            let Some(p) = h.parent_idx[cur] else { break };
                            cur = p;
                        }
                    }
                    hit
                } else {
                    h.is_detached[canon]
                };
            if skip {
                continue;
            }
            let rect = rects[idx];
            if !point_in_rect(world_point, rect) {
                continue;
            }
            // Cyclic chains never terminate, so ancestor_depth hits its nodes.len() guard.
            let d = if h.in_cycle[canon] { n } else { h.remaining_children[canon] };
            let area = rect[2] * rect[3];
            if best.is_none_or(|(_, bd, ba)| d > bd || (d == bd && area <= ba)) {
                best = Some((idx, d, area));
            }
        }
        best.map(|(idx, _, _)| nodes[idx].id.clone())
    })
}

impl NodeGraphState {
    /// Inserts `node` and registers it as an auto-sized group with default [`GroupPadding`] and
    /// `node.size` as its empty fallback size.
    pub fn add_group(&mut self, node: GraphNode) {
        self.add_group_with_padding(node, GroupPadding::default());
    }

    /// Inserts `node` and registers it as an auto-sized group with explicit `padding` and
    /// `node.size` as its empty fallback size.
    pub fn add_group_with_padding(&mut self, node: GraphNode, padding: GroupPadding) {
        let layout = GroupLayout::new(padding, node.size);
        let id = node.id.clone();
        if let Some(existing) = self.nodes.iter_mut().find(|n| n.id == id) {
            *existing = node;
        } else {
            self.nodes.push(node);
        }
        self.group_layouts.insert(id, layout);
        refit_groups_in_place(&mut self.nodes, &self.group_layouts);
        self.sync_live_shapes();
    }

    /// Enables (`Some`) or disables (`None`) auto-sizing on node `id` with `padding`.
    /// When enabling on an existing node without a prior layout, its current `size` becomes the
    /// empty fallback size.
    pub fn set_group_padding(&mut self, id: &GraphNodeId, padding: Option<GroupPadding>) {
        match padding {
            Some(pad) => {
                let fallback = self
                    .group_layouts
                    .get(id)
                    .map(|l| l.fallback_size)
                    .or_else(|| self.node(id).map(|n| n.size))
                    .unwrap_or(super::types::DEFAULT_GROUP_SIZE);
                self.group_layouts.insert(id.clone(), GroupLayout::new(pad, fallback));
            }
            None => {
                self.group_layouts.remove(id);
            }
        }
        refit_groups_in_place(&mut self.nodes, &self.group_layouts);
        self.sync_live_shapes();
    }

    /// Sets or clears the full [`GroupLayout`] (padding + fallback size) for node `id`.
    pub fn set_group_layout(&mut self, id: &GraphNodeId, layout: Option<GroupLayout>) {
        match layout {
            Some(l) => {
                self.group_layouts.insert(id.clone(), GroupLayout::new(l.padding, l.fallback_size));
            }
            None => {
                self.group_layouts.remove(id);
            }
        }
        refit_groups_in_place(&mut self.nodes, &self.group_layouts);
        self.sync_live_shapes();
    }

    /// Returns the [`GroupLayout`] for `id`, if registered as an auto-sized group.
    pub fn group_layout(&self, id: &GraphNodeId) -> Option<GroupLayout> {
        self.group_layouts.get(id).copied()
    }

    /// Returns the [`GroupPadding`] for `id`, if registered as an auto-sized group.
    pub fn group_padding(&self, id: &GraphNodeId) -> Option<GroupPadding> {
        self.group_layouts.get(id).map(|l| l.padding)
    }

    /// Returns `true` when `id` is registered as an auto-sized group container.
    pub fn is_group(&self, id: &GraphNodeId) -> bool {
        self.group_layouts.contains_key(id)
    }

    /// Returns `true` when `id` is the live validated drop-target group during an active drag.
    pub fn is_drop_target(&self, id: &GraphNodeId) -> bool {
        self.phase.drop_target() == Some(id)
    }

    /// Recomputes all acyclic auto-sized group bounds bottom-up from their members while
    /// preserving every member's world position.
    pub fn refit_groups(&mut self) {
        refit_groups_in_place(&mut self.nodes, &self.group_layouts);
        self.sync_live_shapes();
    }

    /// Returns the innermost eligible auto-sized group under `world_point` that is neither in
    /// `excluded_roots` nor inside one.
    pub fn hit_test_group(
        &self,
        world_point: [f32; 2],
        excluded_roots: &[GraphNodeId],
    ) -> Option<GraphNodeId> {
        let rects = self.compute_effective_rects();
        hit_test_group_in(&self.nodes, &self.group_layouts, &rects, world_point, excluded_roots)
    }

    /// Reparents every eligible node in `ids` into `parent` (`None` = root) while preserving
    /// world coordinates and refitting affected auto-sized groups. Returns IDs whose parent
    /// changed.
    pub fn reparent_nodes(
        &mut self,
        ids: &[GraphNodeId],
        parent: Option<GraphNodeId>,
    ) -> Vec<GraphNodeId> {
        let changed = apply_reparent_in_place(&mut self.nodes, ids, parent);
        if !changed.is_empty() {
            refit_groups_in_place(&mut self.nodes, &self.group_layouts);
            self.sync_live_shapes();
        }
        changed
    }

    /// Reparents one node into `parent` (`None` = root) while preserving its world position.
    /// Returns `true` when the node's parent changed.
    pub fn reparent_node(&mut self, id: &GraphNodeId, parent: Option<GraphNodeId>) -> bool {
        !self.reparent_nodes(std::slice::from_ref(id), parent).is_empty()
    }

    pub(crate) fn should_reparent_node_on_drop(
        &self,
        node_id: &GraphNodeId,
        candidate: Option<&GraphNodeId>,
    ) -> bool {
        self.node(node_id).is_some_and(|n| {
            should_reparent_on_drop(n.parent.as_ref(), candidate, &self.group_layouts)
        })
    }
}