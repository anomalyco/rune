//! Selection, hit testing, change replay, interaction stepping, and live vector sync on
//! [`NodeGraphState`].

use rune::{Live, LiveShape, Tx};

use super::geometry::{
    distance_to_edge, distance_to_path, has_ancestor_in, lookup_endpoint, normalize_rect,
    opposite_side, port_local_anchor_for_size, rects_intersect, snap_point_xy,
};
use super::groups::{apply_reparent_in_place, refit_groups_in_place, should_reparent_on_drop};
use super::layers::{
    NodeGraphTheme, OverlayPreview, ResolvedEdge, build_edges_shape, build_grid_shape,
    build_overlay_shape,
};
use super::machine::{NodeGraphEffect, NodeGraphEvent, NodeGraphPhase, step_phase};
use super::state::NodeGraphState;
use super::types::{
    ChangePhase, ConnectionRequest, GraphEdgeId, GraphNodeId, GridStyle, NodeGraphChange,
    NodeMove, PortEndpoint, sanitize_point,
};
use crate::Kit;

impl NodeGraphState {
    /// Selects `id`. Replaces selection when `additive` is `false`, or toggles when `true`.
    pub fn select_node(&mut self, id: &GraphNodeId, additive: bool) -> bool {
        let Some(node) = self.node(id) else {
            return false;
        };
        if !node.selectable {
            return false;
        }
        let before_n = self.selected_nodes.clone();
        let before_e = self.selected_edges.clone();
        if additive {
            if !self.selected_nodes.remove(id) {
                self.selected_nodes.insert(id.clone());
            }
        } else {
            self.selected_nodes.clear();
            self.selected_edges.clear();
            self.selected_nodes.insert(id.clone());
        }
        let changed = self.selected_nodes != before_n || self.selected_edges != before_e;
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
        let before_n = self.selected_nodes.clone();
        let before_e = self.selected_edges.clone();
        if additive {
            if !self.selected_edges.remove(id) {
                self.selected_edges.insert(id.clone());
            }
        } else {
            self.selected_nodes.clear();
            self.selected_edges.clear();
            self.selected_edges.insert(id.clone());
        }
        let changed = self.selected_nodes != before_n || self.selected_edges != before_e;
        if changed {
            self.sync_live_shapes();
        }
        changed
    }

    /// Selects every selectable node intersecting `world_rect` (`[x, y, w, h]`).
    pub fn select_in_rect(&mut self, world_rect: [f32; 4], additive: bool) -> bool {
        let before_n = self.selected_nodes.clone();
        let before_e = self.selected_edges.clone();
        if !additive {
            self.selected_nodes.clear();
            self.selected_edges.clear();
        }
        let rects = self.compute_effective_rects();
        let hits: Vec<GraphNodeId> = self
            .nodes
            .iter()
            .zip(rects)
            .filter(|(n, _)| n.selectable)
            .filter(|(_, rect)| rects_intersect(*rect, world_rect))
            .map(|(n, _)| n.id.clone())
            .collect();
        for id in hits {
            self.selected_nodes.insert(id);
        }
        let changed = self.selected_nodes != before_n || self.selected_edges != before_e;
        if changed {
            self.sync_live_shapes();
        }
        changed
    }

    /// Selects all selectable nodes and edges.
    pub fn select_all(&mut self) -> bool {
        let before_n = self.selected_nodes.clone();
        let before_e = self.selected_edges.clone();
        for n in &self.nodes {
            if n.selectable {
                self.selected_nodes.insert(n.id.clone());
            }
        }
        for e in &self.edges {
            if e.selectable {
                self.selected_edges.insert(e.id.clone());
            }
        }
        let changed = self.selected_nodes != before_n || self.selected_edges != before_e;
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
                for m in moves {
                    if let Some(node) = self.nodes.iter_mut().find(|n| n.id == m.id) {
                        node.position = sanitize_point(m.to);
                    }
                }
                refit_groups_in_place(&mut self.nodes, &self.group_layouts);
                self.sync_live_shapes();
            }
            NodeGraphChange::MoveNodes { phase: ChangePhase::Cancel, moves } => {
                for m in moves {
                    if let Some(node) = self.nodes.iter_mut().find(|n| n.id == m.id) {
                        node.position = sanitize_point(m.from);
                    }
                }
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

    /// Returns the closest selectable edge within `self.edge_hit_tolerance` world points of
    /// `world_point`, preferring edges drawn later on ties.
    pub fn hit_test_edge(&self, world_point: [f32; 2]) -> Option<GraphEdgeId> {
        if self.edges.is_empty() {
            return None;
        }
        let rects = self.compute_effective_rects();
        let index = self.node_index_map();
        let mut best: Option<(GraphEdgeId, f32)> = None;
        for edge in &self.edges {
            if !edge.selectable {
                continue;
            }
            let Some((from_w, from_side)) =
                self.port_world_pos_with_rects(&index, &rects, &edge.from)
            else {
                continue;
            };
            let Some((to_w, to_side)) = self.port_world_pos_with_rects(&index, &rects, &edge.to)
            else {
                continue;
            };
            let d = if let Some(custom) =
                self.custom_edge_path(edge, from_w, from_side, to_w, to_side)
            {
                distance_to_path(world_point, &custom)
            } else {
                distance_to_edge(world_point, edge.style, from_w, from_side, to_w, to_side)
            };
            if d <= self.edge_hit_tolerance && best.as_ref().is_none_or(|(_, bd)| d <= *bd) {
                best = Some((edge.id.clone(), d));
            }
        }
        best.map(|(id, _)| id)
    }

    /// Finds the nearest port within `self.port_snap_radius` world points of `world_point`,
    /// returning `(endpoint, is_valid)`.
    pub fn nearest_port_target(
        &self,
        from: &PortEndpoint,
        world_point: [f32; 2],
        extra_validator: impl Fn(&ConnectionRequest) -> bool,
    ) -> Option<(PortEndpoint, bool)> {
        let rects = self.compute_effective_rects();
        let mut best: Option<(PortEndpoint, bool, f32)> = None;
        for (node, rect) in self.nodes.iter().zip(rects) {
            for port in &node.ports {
                let ep = PortEndpoint { node: node.id.clone(), port: port.id.clone() };
                if &ep == from {
                    continue;
                }
                let Some(local) = port_local_anchor_for_size(node, [rect[2], rect[3]], &port.id)
                else {
                    continue;
                };
                let p = [rect[0] + local[0], rect[1] + local[1]];
                let d = (world_point[0] - p[0]).hypot(world_point[1] - p[1]);
                if d <= self.port_snap_radius && best.as_ref().is_none_or(|(_, _, bd)| d < *bd) {
                    let valid = self
                        .validate_connection(from, &ep)
                        .is_ok_and(|req| extra_validator(&req));
                    best = Some((ep, valid, d));
                }
            }
        }
        best.map(|(ep, valid, _)| (ep, valid))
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
        self.nodes
            .iter()
            .filter(|n| n.draggable && self.selected_nodes.contains(&n.id))
            .filter(|n| {
                !has_ancestor_in(&self.nodes, &n.id, |aid| {
                    self.selected_nodes.contains(aid)
                        && self.node(aid).is_some_and(|a| a.draggable)
                })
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
        for m in &moves {
            if let Some(node) = self.nodes.iter_mut().find(|n| n.id == m.id) {
                node.position = m.to;
            }
        }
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
                for m in &moves {
                    if let Some(node) = self.nodes.iter_mut().find(|n| n.id == m.id) {
                        node.position = m.to;
                    }
                }
                let reparented =
                    apply_reparent_in_place(&mut self.nodes, accepted_reparent, target_parent.clone());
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
    pub fn finish_node_drag_at(
        &mut self,
        drop_world: Option<[f32; 2]>,
        reparent_validator: impl Fn(&GraphNodeId, Option<&GraphNodeId>) -> bool,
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
        self.step_interaction(NodeGraphEvent::CancelInteraction, tx, false, |_| true)
    }

    pub(crate) fn step_interaction(
        &mut self,
        event: NodeGraphEvent,
        tx: &mut Tx,
        allow_live_only_move: bool,
        extra_validator: impl Fn(&ConnectionRequest) -> bool,
    ) -> Vec<NodeGraphChange> {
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
                    if self.select_in_rect(world_rect, additive) {
                        changes.push(self.selection_change());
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
        changes
    }

    pub(crate) fn drag_live_offset(&self) -> &Live<[f32; 2]> {
        &self.drag_live_offset
    }

    pub(crate) fn grid_shape(&self) -> &LiveShape {
        &self.grid_shape
    }

    pub(crate) fn edges_shape(&self) -> &LiveShape {
        &self.edges_shape
    }

    pub(crate) fn overlay_shape(&self) -> &LiveShape {
        &self.overlay_shape
    }

    pub(crate) fn prepare_build(&self, kit: &Kit, grid: GridStyle, overscan: f32) {
        self.cached_theme.set(NodeGraphTheme::from_kit(kit));
        self.cached_grid.set(grid);
        self.cached_overscan.set(overscan.max(0.0));
        self.sync_live_shapes();
    }

    /// Rebuilds the cached live vector layers (`grid`, `edges`, `overlay`) from the current state.
    pub fn sync_live_shapes(&self) {
        self.sync_grid_shape();
        self.sync_edges_shape();
        self.sync_overlay_shape();
    }

    pub(super) fn sync_grid_shape(&self) {
        let geom = self.camera.geom();
        let (scale, pan) = self.camera.resolved();
        let origin_s = geom.world_to_screen(scale, pan, [0.0, 0.0]);
        let grid = self.cached_grid.get();
        let color = self.cached_theme.get().grid;
        self.grid_shape.update(|buf| {
            build_grid_shape(buf, grid, geom.viewport, scale, origin_s, color)
        });
    }

    pub(super) fn sync_edges_shape(&self) {
        let geom = self.camera.geom();
        let (scale, pan) = self.camera.resolved();
        let vis = self.visible_world_rect(geom.viewport, self.cached_overscan.get());
        let theme = self.cached_theme.get();
        let rects = self.compute_effective_rects();
        let index = self.node_index_map();
        let resolved: Vec<ResolvedEdge<'_>> = self
            .edges
            .iter()
            .filter_map(|edge| {
                let (from_world, from_side) =
                    self.port_world_pos_with_rects(&index, &rects, &edge.from)?;
                let (to_world, to_side) =
                    self.port_world_pos_with_rects(&index, &rects, &edge.to)?;
                let custom_path =
                    self.custom_edge_path(edge, from_world, from_side, to_world, to_side);
                Some(ResolvedEdge {
                    edge,
                    from_world,
                    from_side,
                    to_world,
                    to_side,
                    custom_path,
                    selected: self.selected_edges.contains(&edge.id),
                    hovered: self.hovered_edge.as_ref() == Some(&edge.id),
                })
            })
            .collect();
        self.edges_shape.update(|buf| {
            build_edges_shape(
                buf,
                &resolved,
                vis,
                scale,
                |p| geom.world_to_screen(scale, pan, p),
                theme,
            )
        });
    }

    pub(super) fn sync_overlay_shape(&self) {
        let geom = self.camera.geom();
        let (scale, pan) = self.camera.resolved();
        let theme = self.cached_theme.get();
        let preview = match &self.phase {
            NodeGraphPhase::Connecting { from, cursor_world, target, valid } => {
                if let (Some(from_world), Some((_, fp))) =
                    (self.port_world_position(from), lookup_endpoint(&self.nodes, from))
                {
                    if let Some(target_ep) = target
                        && let (Some(to_world), Some((_, tp))) = (
                            self.port_world_position(target_ep),
                            lookup_endpoint(&self.nodes, target_ep),
                        )
                    {
                        OverlayPreview::DraftWire {
                            from_world,
                            from_side: fp.side,
                            to_world,
                            to_side: tp.side,
                            valid: *valid,
                            snapped: true,
                        }
                    } else {
                        OverlayPreview::DraftWire {
                            from_world,
                            from_side: fp.side,
                            to_world: *cursor_world,
                            to_side: opposite_side(fp.side),
                            valid: false,
                            snapped: false,
                        }
                    }
                } else {
                    OverlayPreview::None
                }
            }
            NodeGraphPhase::Marquee { start_world, current_world, .. } => {
                OverlayPreview::Marquee {
                    world_rect: normalize_rect(*start_world, *current_world),
                }
            }
            NodeGraphPhase::DraggingNodes { moved: true, drop_target: Some(gid), .. } => {
                if let Some(world_rect) = self.effective_node_rect(gid) {
                    OverlayPreview::DropTarget { world_rect }
                } else {
                    OverlayPreview::None
                }
            }
            _ => OverlayPreview::None,
        };
        self.overlay_shape.update(|buf| {
            build_overlay_shape(
                buf,
                preview,
                scale,
                |p| geom.world_to_screen(scale, pan, p),
                theme,
            )
        });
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
