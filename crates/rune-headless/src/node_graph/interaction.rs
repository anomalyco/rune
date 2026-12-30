//! Selection, hit testing, change replay, and interaction stepping on [`NodeGraphState`].

use std::collections::{HashMap, HashSet};

use rune::Tx;

use super::geometry::{
    distance_to_edge, distance_to_path, edge_bounds, for_each_port_anchor, has_ancestor_in,
    has_ancestor_in_indexed, point_in_rect, rects_intersect, snap_point_xy,
};
use super::groups::{
    apply_reparent_in_place, compute_effective_rects_into, refit_groups_in_place,
    should_reparent_on_drop,
};
use super::machine::{NodeGraphEffect, NodeGraphEvent, NodeGraphPhase, step_phase};
use super::routing::compute_edge_slots_into;
use super::scratch::{EMPTY_SLOT, resolve_edge_endpoints_into, with_node_graph_scratch};
use super::state::NodeGraphState;
use super::types::{
    ChangePhase, ConnectionRequest, GraphEdgeId, GraphNode, GraphNodeId, GraphPortId,
    MarqueeAction, NodeGraphChange, NodeMove, PortEndpoint, sanitize_point,
};

const MIN_BOX_ZOOM_DRAG_PT: f32 = 8.0;

fn apply_node_moves(nodes: &mut [GraphNode], moves: &[NodeMove], use_to: bool) {
    let target = |m: &NodeMove| sanitize_point(if use_to { m.to } else { m.from });
    if moves.len() >= 8 && nodes.len() >= 16 {
        let updates = {
            let mut index: HashMap<&str, usize> = HashMap::with_capacity(nodes.len());
            for (i, n) in nodes.iter().enumerate() {
                index.entry(n.id.as_str()).or_insert(i);
            }
            let mut resolved = Vec::with_capacity(moves.len().min(nodes.len()));
            for m in moves {
                if let Some(&idx) = index.get(m.id.as_str()) {
                    resolved.push((idx, target(m)));
                }
            }
            resolved
        };
        for (idx, pos) in updates {
            nodes[idx].position = pos;
        }
        return;
    }
    for m in moves {
        if let Some(node) = nodes.iter_mut().find(|n| n.id == m.id) {
            node.position = target(m);
        }
    }
}

/// Returns finite AABB padding for culling an unrouted edge against `best_tol`, or `None` when any
/// input is non-finite (or `best_tol < 0.0`) so the caller falls back to exact distance.
fn edge_cull_pad(from: [f32; 2], to: [f32; 2], best_tol: f32) -> Option<f32> {
    let vals = [from[0], from[1], to[0], to[1], best_tol];
    if !vals.iter().all(|v| v.is_finite()) || best_tol < 0.0 {
        return None;
    }
    // ~84 f32 ULPs + 1e-3 floor absorbs `eval_cubic`, `edge_bounds`, and rect rounding.
    let scale = vals.into_iter().fold(0.0_f32, |acc, v| acc.max(v.abs()));
    let pad = best_tol + scale * 1e-5 + 1e-3;
    if pad.is_finite() { Some(pad) } else { None }
}

impl NodeGraphState {
    /// Selects `id`. Replaces selection when `additive` is `false`, or toggles when `true`.
    pub fn select_node(&mut self, id: &GraphNodeId, additive: bool) -> bool {
        let Some(node) = self.node(id) else {
            return false;
        };
        if !node.selectable {
            return false;
        }
        let changed = if additive {
            if !self.selected_nodes.remove(id) {
                self.selected_nodes.insert(id.clone());
            }
            true
        } else if self.selected_edges.is_empty()
            && self.selected_nodes.len() == 1
            && self.selected_nodes.contains(id)
        {
            false
        } else {
            self.selected_nodes.clear();
            self.selected_edges.clear();
            self.selected_nodes.insert(id.clone());
            true
        };
        if changed {
            self.sync_live_shapes();
        }
        changed
    }

    /// Selects edge `id` (replacing or toggling when `additive` is `true`).
    pub fn select_edge(&mut self, id: &GraphEdgeId, additive: bool) -> bool {
        let Some(edge) = self.edge(id) else {
            return false;
        };
        if !edge.selectable {
            return false;
        }
        let changed = if additive {
            if !self.selected_edges.remove(id) {
                self.selected_edges.insert(id.clone());
            }
            true
        } else if self.selected_nodes.is_empty()
            && self.selected_edges.len() == 1
            && self.selected_edges.contains(id)
        {
            false
        } else {
            self.selected_nodes.clear();
            self.selected_edges.clear();
            self.selected_edges.insert(id.clone());
            true
        };
        if changed {
            self.sync_live_shapes();
        }
        changed
    }

    /// Selects every selectable node intersecting `world_rect` (`[x, y, w, h]`).
    pub fn select_in_rect(&mut self, world_rect: [f32; 4], additive: bool) -> bool {
        let rects = self.compute_effective_rects();
        let mut changed = false;
        if additive || self.selected_nodes.is_empty() {
            if !additive && !self.selected_edges.is_empty() {
                self.selected_edges.clear();
                changed = true;
            }
            for (n, rect) in self.nodes.iter().zip(rects) {
                if n.selectable
                    && rects_intersect(rect, world_rect)
                    && !self.selected_nodes.contains(&n.id)
                {
                    self.selected_nodes.insert(n.id.clone());
                    changed = true;
                }
            }
        } else {
            let mut hits: HashSet<&GraphNodeId> = HashSet::new();
            for (n, rect) in self.nodes.iter().zip(rects) {
                if n.selectable && rects_intersect(rect, world_rect) {
                    hits.insert(&n.id);
                }
            }
            let prev_len = self.selected_nodes.len();
            self.selected_nodes.retain(|id| hits.contains(id));
            changed = self.selected_nodes.len() != prev_len || !self.selected_edges.is_empty();
            self.selected_edges.clear();
            for id in hits {
                if !self.selected_nodes.contains(id) {
                    self.selected_nodes.insert(id.clone());
                    changed = true;
                }
            }
        }
        if changed {
            self.sync_live_shapes();
        }
        changed
    }

    /// Selects all selectable nodes and edges.
    pub fn select_all(&mut self) -> bool {
        let mut changed = false;
        for n in &self.nodes {
            if n.selectable && !self.selected_nodes.contains(&n.id) {
                self.selected_nodes.insert(n.id.clone());
                changed = true;
            }
        }
        for e in &self.edges {
            if e.selectable && !self.selected_edges.contains(&e.id) {
                self.selected_edges.insert(e.id.clone());
                changed = true;
            }
        }
        if changed {
            self.sync_live_shapes();
        }
        changed
    }

    /// Clears node and edge selections. Returns `true` if anything was selected.
    pub fn clear_selection(&mut self) -> bool {
        if self.selected_nodes.is_empty() && self.selected_edges.is_empty() {
            return false;
        }
        self.selected_nodes.clear();
        self.selected_edges.clear();
        self.sync_live_shapes();
        true
    }

    pub(crate) fn selection_change(&self) -> NodeGraphChange {
        NodeGraphChange::SelectionChanged {
            nodes: self.selected_nodes.iter().cloned().collect(),
            edges: self.selected_edges.iter().cloned().collect(),
        }
    }

    /// Nudges all root-most selected draggable nodes by `delta` world points.
    pub fn nudge_selection(&mut self, delta: [f32; 2]) -> Option<NodeGraphChange> {
        let origins = self.drag_origins_for_selection();
        if origins.is_empty() {
            return None;
        }
        let snapped = self.compute_drag_delta(&origins, delta);
        if snapped == [0.0, 0.0] {
            return None;
        }
        let moves = self.commit_node_moves(&origins, snapped);
        if moves.is_empty() {
            None
        } else {
            Some(NodeGraphChange::MoveNodes { phase: ChangePhase::Commit, moves })
        }
    }

    /// Replays a typed [`NodeGraphChange`] against this state (useful for undo/redo pipelines).
    pub fn apply_change(&mut self, change: &NodeGraphChange) {
        match change {
            NodeGraphChange::MoveNodes {
                phase: ChangePhase::Commit | ChangePhase::Update,
                moves,
            } => {
                apply_node_moves(&mut self.nodes, moves, true);
                refit_groups_in_place(&mut self.nodes, &self.group_layouts);
                self.sync_live_shapes();
            }
            NodeGraphChange::MoveNodes { phase: ChangePhase::Cancel, moves } => {
                apply_node_moves(&mut self.nodes, moves, false);
                refit_groups_in_place(&mut self.nodes, &self.group_layouts);
                self.sync_live_shapes();
            }
            NodeGraphChange::MoveNodes { phase: ChangePhase::Begin, .. } => {}
            NodeGraphChange::Reparent { nodes, parent } => {
                self.reparent_nodes(nodes, parent.clone());
            }
            NodeGraphChange::Connect { edge } => self.add_edge(edge.clone()),
            NodeGraphChange::RemoveNodes { ids, .. } => {
                self.remove_nodes(ids);
            }
            NodeGraphChange::RemoveEdges { ids } => {
                self.remove_edges(ids);
            }
            NodeGraphChange::SelectionChanged { nodes, edges } => {
                self.selected_nodes = nodes.iter().cloned().collect();
                self.selected_edges = edges.iter().cloned().collect();
                self.sync_live_shapes();
            }
        }
    }

    /// Returns the closest selectable edge within [`Self::effective_edge_hit_tolerance`] world
    /// points of `world_point`, preferring edges drawn later on ties.
    pub fn hit_test_edge(&self, world_point: [f32; 2]) -> Option<GraphEdgeId> {
        if self.edges.is_empty() {
            return None;
        }
        let tolerance = self.effective_edge_hit_tolerance();
        let point_finite = world_point[0].is_finite() && world_point[1].is_finite();
        with_node_graph_scratch(|scratch| {
            compute_effective_rects_into(&self.nodes, &self.group_layouts, &self.phase, scratch);
            let rects = scratch.layout.rects.as_slice();
            let index = &scratch.index;
            let edge_scratch = &mut scratch.edge;
            let is_multigraph = self.edge_routing.is_multigraph();
            if is_multigraph {
                resolve_edge_endpoints_into(
                    &self.edges,
                    &self.nodes,
                    index,
                    &mut edge_scratch.endpoints,
                );
                compute_edge_slots_into(
                    &edge_scratch.endpoints,
                    &mut edge_scratch.slot_keys,
                    &mut edge_scratch.slots,
                );
            }
            let mut best: Option<(usize, f32)> = None;
            for (i, edge) in self.edges.iter().enumerate() {
                if !edge.selectable {
                    continue;
                }
                let (from_idx, to_idx, slot) = if is_multigraph {
                    let (u, v) = edge_scratch.endpoints[i];
                    if u == EMPTY_SLOT || v == EMPTY_SLOT {
                        continue;
                    }
                    (u, v, Some(edge_scratch.slots[i]))
                } else {
                    let Some(u) = index.get(&self.nodes, &edge.from.node) else {
                        continue;
                    };
                    let Some(v) = index.get(&self.nodes, &edge.to.node) else {
                        continue;
                    };
                    (u, v, None)
                };
                let Some((from_w, from_side)) =
                    self.port_world_pos_at_idx(rects, from_idx, &edge.from.port)
                else {
                    continue;
                };
                let Some((to_w, to_side)) =
                    self.port_world_pos_at_idx(rects, to_idx, &edge.to.port)
                else {
                    continue;
                };
                let d = if let Some(routed) = self.routed_edge_path_with_slot(
                    edge,
                    from_w,
                    from_side,
                    rects[from_idx],
                    to_w,
                    to_side,
                    rects[to_idx],
                    slot,
                ) {
                    distance_to_path(world_point, &routed)
                } else {
                    let best_tol = best.map_or(tolerance, |(_, bd)| bd);
                    if point_finite && let Some(pad) = edge_cull_pad(from_w, to_w, best_tol) {
                        let bounds = edge_bounds(edge.style, from_w, from_side, to_w, to_side, pad);
                        if bounds.into_iter().all(f32::is_finite)
                            && (bounds[0] + bounds[2]).is_finite()
                            && (bounds[1] + bounds[3]).is_finite()
                            && !point_in_rect(world_point, bounds)
                        {
                            continue;
                        }
                    }
                    distance_to_edge(world_point, edge.style, from_w, from_side, to_w, to_side)
                };
                if d <= tolerance && best.is_none_or(|(_, bd)| d <= bd) {
                    best = Some((i, d));
                }
            }
            best.map(|(idx, _)| self.edges[idx].id.clone())
        })
    }

    /// Finds the nearest port within [`Self::effective_port_snap_radius`] world points of
    /// `world_point`, returning `(endpoint, is_valid)`.
    #[inline]
    pub fn nearest_port_target(
        &self,
        from: &PortEndpoint,
        world_point: [f32; 2],
        extra_validator: impl Fn(&ConnectionRequest) -> bool,
    ) -> Option<(PortEndpoint, bool)> {
        self.nearest_port_target_inner(from, world_point, &extra_validator)
    }

    #[inline(never)]
    fn nearest_port_target_inner(
        &self,
        from: &PortEndpoint,
        world_point: [f32; 2],
        extra_validator: &dyn Fn(&ConnectionRequest) -> bool,
    ) -> Option<(PortEndpoint, bool)> {
        let snap_radius = self.effective_port_snap_radius();
        let rects = self.compute_effective_rects();
        let mut scratch = HashMap::new();
        let mut best: Option<(&GraphNodeId, &GraphPortId, f32)> = None;
        for (node, rect) in self.nodes.iter().zip(rects) {
            if node.ports.is_empty() {
                continue;
            }
            let is_from_node = node.id == from.node;
            for_each_port_anchor(&node.ports, [rect[2], rect[3]], &mut scratch, |port, local| {
                if is_from_node && port.id == from.port {
                    return;
                }
                let p = [rect[0] + local[0], rect[1] + local[1]];
                let d = (world_point[0] - p[0]).hypot(world_point[1] - p[1]);
                if d <= snap_radius && best.is_none_or(|(_, _, bd)| d < bd) {
                    best = Some((&node.id, &port.id, d));
                }
            });
        }
        let (node_id, port_id, _) = best?;
        let ep = PortEndpoint { node: node_id.clone(), port: port_id.clone() };
        let valid = self.validate_connection(from, &ep).is_ok_and(|req| extra_validator(&req));
        Some((ep, valid))
    }

    pub(crate) fn update_hover_at_screen(&mut self, screen_point: [f32; 2]) -> bool {
        let world = self.screen_to_world(screen_point);
        let next = self.hit_test_edge(world);
        if next == self.hovered_edge {
            return false;
        }
        self.hovered_edge = next;
        self.sync_edges_shape();
        true
    }

    pub(crate) fn clear_hover(&mut self) -> bool {
        if self.hovered_edge.is_none() {
            return false;
        }
        self.hovered_edge = None;
        self.sync_edges_shape();
        true
    }

    pub(crate) fn drag_origins_for(&self, anchor: &GraphNodeId) -> Vec<(GraphNodeId, [f32; 2])> {
        if self.selected_nodes.contains(anchor) {
            self.drag_origins_for_selection()
        } else if let Some(node) = self.node(anchor).filter(|n| n.draggable) {
            vec![(node.id.clone(), node.position)]
        } else {
            Vec::new()
        }
    }

    fn drag_origins_for_selection(&self) -> Vec<(GraphNodeId, [f32; 2])> {
        if self.selected_nodes.is_empty() {
            return Vec::new();
        }
        let index = (self.nodes.len() >= 16).then(|| {
            let mut map: HashMap<&GraphNodeId, usize> = HashMap::with_capacity(self.nodes.len());
            for (i, n) in self.nodes.iter().enumerate() {
                map.entry(&n.id).or_insert(i);
            }
            map
        });
        self.nodes
            .iter()
            .filter(|n| n.draggable && self.selected_nodes.contains(&n.id))
            .filter(|n| {
                if let Some(map) = &index {
                    !has_ancestor_in_indexed(&self.nodes, map, &n.id, |aid| {
                        self.selected_nodes.contains(aid)
                            && map.get(aid).is_some_and(|&i| self.nodes[i].draggable)
                    })
                } else {
                    !has_ancestor_in(&self.nodes, &n.id, |aid| {
                        self.selected_nodes.contains(aid)
                            && self.node(aid).is_some_and(|a| a.draggable)
                    })
                }
            })
            .map(|n| (n.id.clone(), n.position))
            .collect()
    }

    pub(crate) fn compute_drag_delta(
        &self,
        origins: &[(GraphNodeId, [f32; 2])],
        raw_delta: [f32; 2],
    ) -> [f32; 2] {
        let d = sanitize_point(raw_delta);
        let Some((anchor_id, anchor_origin)) = origins.first() else {
            return d;
        };
        let origin = self.world_position(anchor_id).unwrap_or(*anchor_origin);
        let target = [origin[0] + d[0], origin[1] + d[1]];
        let snapped = snap_point_xy(target, self.snap_grid);
        [snapped[0] - origin[0] + 0.0, snapped[1] - origin[1] + 0.0]
    }

    fn build_moves(origins: &[(GraphNodeId, [f32; 2])], delta: [f32; 2]) -> Vec<NodeMove> {
        origins
            .iter()
            .map(|(id, from)| NodeMove {
                id: id.clone(),
                from: *from,
                to: [from[0] + delta[0] + 0.0, from[1] + delta[1] + 0.0],
            })
            .collect()
    }

    fn commit_node_moves(
        &mut self,
        origins: &[(GraphNodeId, [f32; 2])],
        delta: [f32; 2],
    ) -> Vec<NodeMove> {
        let moves = Self::build_moves(origins, delta);
        apply_node_moves(&mut self.nodes, &moves, true);
        refit_groups_in_place(&mut self.nodes, &self.group_layouts);
        self.drag_live_offset.set([0.0, 0.0]);
        self.sync_live_shapes();
        moves
    }

    pub(crate) fn commit_node_drag_with_reparent(
        &mut self,
        accepted_reparent: &[GraphNodeId],
        target_parent: Option<GraphNodeId>,
        tx: &mut Tx,
    ) -> Vec<NodeGraphChange> {
        let mut changes = Vec::new();
        for effect in step_phase(&mut self.phase, NodeGraphEvent::NodeUp) {
            if let NodeGraphEffect::MoveCommit { origins, delta } = effect {
                let moves = Self::build_moves(&origins, delta);
                apply_node_moves(&mut self.nodes, &moves, true);
                let reparented = apply_reparent_in_place(
                    &mut self.nodes,
                    accepted_reparent,
                    target_parent.clone(),
                );
                refit_groups_in_place(&mut self.nodes, &self.group_layouts);
                self.drag_live_offset.set([0.0, 0.0]);
                self.sync_live_shapes();
                tx.instant();
                if !moves.is_empty() {
                    changes.push(NodeGraphChange::MoveNodes {
                        phase: ChangePhase::Commit,
                        moves,
                    });
                }
                if !reparented.is_empty() {
                    changes.push(NodeGraphChange::Reparent {
                        nodes: reparented,
                        parent: target_parent.clone(),
                    });
                }
            }
        }
        changes
    }

    /// Completes an active node drag at optional `drop_world`, hit-testing the innermost eligible
    /// group, filtering candidates through `reparent_validator`, eagerly reparenting accepted
    /// nodes, refitting affected groups, and emitting `MoveNodes::Commit` + `Reparent`.
    #[inline]
    pub fn finish_node_drag_at(
        &mut self,
        drop_world: Option<[f32; 2]>,
        reparent_validator: impl Fn(&GraphNodeId, Option<&GraphNodeId>) -> bool,
        tx: &mut Tx,
    ) -> Vec<NodeGraphChange> {
        self.finish_node_drag_at_inner(drop_world, &reparent_validator, tx)
    }

    #[inline(never)]
    fn finish_node_drag_at_inner(
        &mut self,
        drop_world: Option<[f32; 2]>,
        reparent_validator: &dyn Fn(&GraphNodeId, Option<&GraphNodeId>) -> bool,
        tx: &mut Tx,
    ) -> Vec<NodeGraphChange> {
        let (candidate, accepted) = if let NodeGraphPhase::DraggingNodes {
            origins,
            moved: true,
            ..
        } = &self.phase
            && let Some(world) = drop_world
        {
            let excluded: Vec<GraphNodeId> = origins.iter().map(|(id, _)| id.clone()).collect();
            let cand = self.hit_test_group(world, &excluded);
            let ok: Vec<GraphNodeId> = excluded
                .into_iter()
                .filter(|id| {
                    self.node(id).is_some_and(|n| {
                        should_reparent_on_drop(
                            n.parent.as_ref(),
                            cand.as_ref(),
                            &self.group_layouts,
                        )
                    }) && reparent_validator(id, cand.as_ref())
                })
                .collect();
            (cand, ok)
        } else {
            (None, Vec::new())
        };
        self.commit_node_drag_with_reparent(&accepted, candidate, tx)
    }

    /// Cancels any active interaction (pan, drag, wire draft, keyboard connect, marquee).
    pub fn cancel_interaction(&mut self, tx: &mut Tx) -> Vec<NodeGraphChange> {
        self.step_interaction_inner(NodeGraphEvent::CancelInteraction, tx, false, &|_| true)
    }

    #[inline]
    pub(crate) fn step_interaction(
        &mut self,
        event: NodeGraphEvent,
        tx: &mut Tx,
        allow_live_only_move: bool,
        extra_validator: impl Fn(&ConnectionRequest) -> bool,
    ) -> Vec<NodeGraphChange> {
        self.step_interaction_inner(event, tx, allow_live_only_move, &extra_validator)
    }

    #[inline(never)]
    fn step_interaction_inner(
        &mut self,
        event: NodeGraphEvent,
        tx: &mut Tx,
        allow_live_only_move: bool,
        extra_validator: &dyn Fn(&ConnectionRequest) -> bool,
    ) -> Vec<NodeGraphChange> {
        let cancelling_marquee = matches!(self.phase, NodeGraphPhase::Marquee { .. })
            && matches!(event, NodeGraphEvent::BgCancel | NodeGraphEvent::CancelInteraction);
        let mut changes = Vec::new();
        for effect in step_phase(&mut self.phase, event) {
            match effect {
                NodeGraphEffect::Pan { delta, live_only } => {
                    let moved = if live_only {
                        self.camera.pan_live(delta, tx)
                    } else {
                        self.camera.pan_by(delta, tx)
                    };
                    if moved {
                        self.sync_live_shapes();
                    }
                }
                NodeGraphEffect::RestoreView(view) => {
                    self.camera.set_view(view, tx);
                    self.sync_live_shapes();
                }
                NodeGraphEffect::FitGraph => self.fit_graph(tx),
                NodeGraphEffect::ClickBackground { world, additive } => {
                    let changed = if let Some(edge_id) = self.hit_test_edge(world) {
                        self.select_edge(&edge_id, additive)
                    } else if !additive {
                        self.clear_selection()
                    } else {
                        false
                    };
                    if changed {
                        changes.push(self.selection_change());
                    }
                }
                NodeGraphEffect::MoveBegin { origins, delta } => {
                    self.drag_live_offset.set(delta);
                    self.sync_edges_shape();
                    self.sync_overlay_shape();
                    tx.instant();
                    changes.push(NodeGraphChange::MoveNodes {
                        phase: ChangePhase::Begin,
                        moves: Self::build_moves(&origins, delta),
                    });
                }
                NodeGraphEffect::MoveUpdate { origins, delta } => {
                    self.drag_live_offset.set(delta);
                    self.sync_edges_shape();
                    if allow_live_only_move {
                        tx.live_only();
                    } else {
                        tx.instant();
                    }
                    changes.push(NodeGraphChange::MoveNodes {
                        phase: ChangePhase::Update,
                        moves: Self::build_moves(&origins, delta),
                    });
                }
                NodeGraphEffect::MoveCommit { origins, delta } => {
                    let moves = self.commit_node_moves(&origins, delta);
                    tx.instant();
                    if !moves.is_empty() {
                        changes.push(NodeGraphChange::MoveNodes {
                            phase: ChangePhase::Commit,
                            moves,
                        });
                    }
                }
                NodeGraphEffect::MoveCancel { origins } => {
                    self.drag_live_offset.set([0.0, 0.0]);
                    self.sync_edges_shape();
                    self.sync_overlay_shape();
                    tx.instant();
                    changes.push(NodeGraphChange::MoveNodes {
                        phase: ChangePhase::Cancel,
                        moves: Self::build_moves(&origins, [0.0, 0.0]),
                    });
                }
                NodeGraphEffect::Connect { from, to } => {
                    if let Ok(req) = self.validate_connection(&from, &to)
                        && extra_validator(&req)
                        && let Ok(edge) = self.connect(req.from, req.to)
                    {
                        tx.instant();
                        changes.push(NodeGraphChange::Connect { edge });
                    }
                }
                NodeGraphEffect::MarqueeCommit { world_rect, additive } => {
                    let action = if self.box_zoom_mode {
                        MarqueeAction::Zoom
                    } else {
                        self.active_marquee_action
                    };
                    self.active_marquee_action = MarqueeAction::Select;
                    self.box_zoom_mode = false;
                    match action {
                        MarqueeAction::Select => {
                            if self.select_in_rect(world_rect, additive) {
                                changes.push(self.selection_change());
                            }
                        }
                        MarqueeAction::Zoom => {
                            let scale = self.camera.scale().max(f32::EPSILON);
                            if world_rect[2] * scale >= MIN_BOX_ZOOM_DRAG_PT
                                && world_rect[3] * scale >= MIN_BOX_ZOOM_DRAG_PT
                            {
                                self.zoom_to_rect(world_rect, tx);
                            }
                        }
                    }
                    tx.instant();
                }
                NodeGraphEffect::SyncOverlay => {
                    self.sync_overlay_shape();
                    if matches!(
                        self.phase,
                        NodeGraphPhase::Connecting { .. } | NodeGraphPhase::Marquee { .. }
                    ) {
                        tx.live_only();
                    } else if matches!(self.phase, NodeGraphPhase::DraggingNodes { moved: true, .. }) {
                        tx.instant();
                    }
                }
            }
        }
        if cancelling_marquee {
            self.active_marquee_action = MarqueeAction::Select;
            if self.box_zoom_mode {
                self.box_zoom_mode = false;
                tx.instant();
            }
        }
        changes
    }

    pub(crate) fn adjacent_node_id(
        &self,
        current: Option<&GraphNodeId>,
        forward: bool,
    ) -> Option<GraphNodeId> {
        if self.nodes.is_empty() {
            return None;
        }
        let len = self.nodes.len();
        let next_idx = match current.and_then(|cid| self.nodes.iter().position(|n| &n.id == cid)) {
            Some(i) if forward => (i + 1) % len,
            Some(i) => (i + len - 1) % len,
            None if forward => 0,
            None => len - 1,
        };
        Some(self.nodes[next_idx].id.clone())
    }
}
