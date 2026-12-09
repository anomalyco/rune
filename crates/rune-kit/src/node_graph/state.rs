//! Application-owned graph state, configuration, camera helpers, and node/edge CRUD.

use std::cell::Cell;
use std::collections::BTreeSet;

use rune::{Live, LiveShape, Shape, Tx};

use super::geometry::{
    has_ancestor_in, lookup_endpoint, port_local_anchor, rects_intersect, resolve_world_position,
    snap_point,
};
use super::layers::NodeGraphTheme;
use super::machine::NodeGraphPhase;
use super::types::{
    ConnectionError, ConnectionRequest, DEFAULT_EDGE_HIT_TOLERANCE, DEFAULT_PORT_SNAP_RADIUS,
    GraphEdge, GraphEdgeId, GraphNode, GraphNodeId, GridStyle, NodeGraphChange, NodeMove,
    PortEndpoint, ViewportSnapshot, sanitize_point,
};
use super::validation::{ConnectionRules, has_cycle, validate_connection, would_create_cycle};
use crate::zoom_pan::{CanvasBounds, ZoomPan, ZoomPanGeom, ZoomPanView};

/// Application-owned state for an interactive [`NodeGraph`](super::NodeGraph).
///
/// Stores nodes, edges, multi-selection, hovered edge, an unbounded [`ZoomPan`] camera, the
/// explicit [`NodeGraphPhase`] interaction state machine, and GPU-bound [`LiveShape`] layers so
/// panning, dragging, wire previewing, and marquee selection update smoothly with minimal view
/// rebuilds.
pub struct NodeGraphState {
    pub(super) nodes: Vec<GraphNode>,
    pub(super) edges: Vec<GraphEdge>,
    pub(super) selected_nodes: BTreeSet<GraphNodeId>,
    pub(super) selected_edges: BTreeSet<GraphEdgeId>,
    pub(super) hovered_edge: Option<GraphEdgeId>,
    pub(super) camera: ZoomPan,
    pub(super) phase: NodeGraphPhase,
    pub(super) snap_grid: Option<f32>,
    pub(super) rules: ConnectionRules,
    pub(super) edge_hit_tolerance: f32,
    pub(super) port_snap_radius: f32,
    next_edge_seq: u64,
    pub(super) drag_live_offset: Live<[f32; 2]>,
    pub(super) grid_shape: LiveShape,
    pub(super) edges_shape: LiveShape,
    pub(super) overlay_shape: LiveShape,
    pub(super) cached_theme: Cell<NodeGraphTheme>,
    pub(super) cached_grid: Cell<GridStyle>,
    pub(super) cached_overscan: Cell<f32>,
}

impl Default for NodeGraphState {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for NodeGraphState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeGraphState")
            .field("nodes", &self.nodes.len())
            .field("edges", &self.edges.len())
            .field("selected_nodes", &self.selected_nodes)
            .field("selected_edges", &self.selected_edges)
            .field("hovered_edge", &self.hovered_edge)
            .field("camera", &self.camera)
            .field("phase", &self.phase)
            .field("snap_grid", &self.snap_grid)
            .field("rules", &self.rules)
            .finish()
    }
}

impl NodeGraphState {
    /// Creates an empty node graph with an unbounded camera at `1.0` scale and DAG cycle checks
    /// enabled (`allow_cycles = false`).
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            edges: Vec::new(),
            selected_nodes: BTreeSet::new(),
            selected_edges: BTreeSet::new(),
            hovered_edge: None,
            camera: ZoomPan::new_unbounded(),
            phase: NodeGraphPhase::Idle,
            snap_grid: None,
            rules: ConnectionRules::default(),
            edge_hit_tolerance: DEFAULT_EDGE_HIT_TOLERANCE,
            port_snap_radius: DEFAULT_PORT_SNAP_RADIUS,
            next_edge_seq: 1,
            drag_live_offset: Live::new([0.0, 0.0]),
            grid_shape: LiveShape::new(Shape::new()),
            edges_shape: LiveShape::new(Shape::new()),
            overlay_shape: LiveShape::new(Shape::new()),
            cached_theme: Cell::new(NodeGraphTheme::default()),
            cached_grid: Cell::new(GridStyle::default()),
            cached_overscan: Cell::new(120.0),
        }
    }

    /// Enables or disables snapping moved nodes to a square world-space grid (`None` = free).
    pub fn set_snap_grid(&mut self, spacing: Option<f32>) {
        self.snap_grid = spacing.filter(|s| s.is_finite() && *s > 0.0);
    }

    /// Builder-style grid snap configuration.
    pub fn with_snap_grid(mut self, spacing: f32) -> Self {
        self.set_snap_grid(Some(spacing));
        self
    }

    /// Current grid snapping spacing in world points, if enabled.
    pub fn snap_grid(&self) -> Option<f32> {
        self.snap_grid
    }

    /// Sets whether directed cycles are allowed during connection validation.
    pub fn set_allow_cycles(&mut self, allow: bool) {
        self.rules.allow_cycles = allow;
    }

    /// Builder-style cycle policy configuration.
    pub fn with_allow_cycles(mut self, allow: bool) -> Self {
        self.rules.allow_cycles = allow;
        self
    }

    /// Sets whether duplicate `(from, to)` edges between the same two ports are allowed.
    pub fn set_allow_parallel_edges(&mut self, allow: bool) {
        self.rules.allow_parallel_edges = allow;
    }

    /// Current connection validation rules.
    pub fn connection_rules(&self) -> ConnectionRules {
        self.rules
    }

    /// Sets pointer hit-test tolerance for edges, in world points.
    pub fn set_edge_hit_tolerance(&mut self, tolerance: f32) {
        if tolerance.is_finite() && tolerance >= 0.0 {
            self.edge_hit_tolerance = tolerance;
        }
    }

    /// Current edge hit-test tolerance in world points.
    pub fn edge_hit_tolerance(&self) -> f32 {
        self.edge_hit_tolerance
    }

    /// Sets snap radius when dropping a dragged wire near a port, in world points.
    pub fn set_port_snap_radius(&mut self, radius: f32) {
        if radius.is_finite() && radius >= 0.0 {
            self.port_snap_radius = radius;
        }
    }

    /// Current wire drop snap radius in world points.
    pub fn port_snap_radius(&self) -> f32 {
        self.port_snap_radius
    }

    /// Ordered slice of all nodes in back-to-front draw order.
    pub fn nodes(&self) -> &[GraphNode] {
        &self.nodes
    }

    /// Looks up a node by ID.
    pub fn node(&self, id: &GraphNodeId) -> Option<&GraphNode> {
        self.nodes.iter().find(|n| &n.id == id)
    }

    /// Looks up a mutable node by ID.
    pub fn node_mut(&mut self, id: &GraphNodeId) -> Option<&mut GraphNode> {
        self.nodes.iter_mut().find(|n| &n.id == id)
    }

    /// Ordered slice of all edges.
    pub fn edges(&self) -> &[GraphEdge] {
        &self.edges
    }

    /// Looks up an edge by ID.
    pub fn edge(&self, id: &GraphEdgeId) -> Option<&GraphEdge> {
        self.edges.iter().find(|e| &e.id == id)
    }

    /// Currently selected node identifiers (sorted deterministically).
    pub fn selected_nodes(&self) -> &BTreeSet<GraphNodeId> {
        &self.selected_nodes
    }

    /// Currently selected edge identifiers (sorted deterministically).
    pub fn selected_edges(&self) -> &BTreeSet<GraphEdgeId> {
        &self.selected_edges
    }

    /// True if `id` is currently selected.
    pub fn is_node_selected(&self, id: &GraphNodeId) -> bool {
        self.selected_nodes.contains(id)
    }

    /// True if `id` is currently selected.
    pub fn is_edge_selected(&self, id: &GraphEdgeId) -> bool {
        self.selected_edges.contains(id)
    }

    /// Currently hovered edge identifier, if any.
    pub fn hovered_edge(&self) -> Option<&GraphEdgeId> {
        self.hovered_edge.as_ref()
    }

    /// Active interaction state machine phase.
    pub fn phase(&self) -> &NodeGraphPhase {
        &self.phase
    }

    /// Underlying unbounded [`ZoomPan`] camera.
    pub fn camera(&self) -> &ZoomPan {
        &self.camera
    }

    /// Mutable reference to the underlying unbounded [`ZoomPan`] camera.
    pub fn camera_mut(&mut self) -> &mut ZoomPan {
        &mut self.camera
    }

    /// Current camera scale factor (`1.0` = natural size).
    pub fn scale(&self) -> f32 {
        self.camera.scale()
    }

    /// Captures the current camera view for persistence or undo/redo.
    pub fn viewport_snapshot(&self) -> ViewportSnapshot {
        ViewportSnapshot { view: self.camera.view() }
    }

    /// Restores a previously captured [`ViewportSnapshot`].
    pub fn restore_viewport(&mut self, snapshot: ViewportSnapshot, tx: &mut Tx) {
        self.camera.set_view(snapshot.view, tx);
        self.sync_live_shapes();
    }

    /// Converts a viewport-space point (relative to pane top-left) into world coordinates.
    pub fn screen_to_world(&self, at: [f32; 2]) -> [f32; 2] {
        self.camera.screen_to_world(at)
    }

    /// Converts a world-space point into viewport coordinates (relative to pane top-left).
    pub fn world_to_screen(&self, at: [f32; 2]) -> [f32; 2] {
        self.camera.world_to_screen(at)
    }

    /// Computes a node's committed world-space top-left position (resolving parent chains safely).
    pub fn world_position(&self, id: &GraphNodeId) -> Option<[f32; 2]> {
        resolve_world_position(&self.nodes, id)
    }

    /// Computes a node's rendered world-space top-left position including any active drag offset.
    pub fn effective_world_position(&self, id: &GraphNodeId) -> Option<[f32; 2]> {
        let mut pos = resolve_world_position(&self.nodes, id)?;
        if let Some(delta) = self.active_drag_delta_for(id) {
            pos[0] += delta[0];
            pos[1] += delta[1];
        }
        Some(pos)
    }

    pub(crate) fn is_node_actively_dragged(&self, id: &GraphNodeId) -> bool {
        self.active_drag_delta_for(id).is_some()
    }

    fn active_drag_delta_for(&self, id: &GraphNodeId) -> Option<[f32; 2]> {
        if let NodeGraphPhase::DraggingNodes { origins, delta, moved: true, .. } = &self.phase {
            let direct = origins.iter().any(|(nid, _)| nid == id);
            if direct
                || has_ancestor_in(&self.nodes, id, |aid| {
                    origins.iter().any(|(nid, _)| nid == aid)
                })
            {
                return Some(*delta);
            }
        }
        None
    }

    /// Computes a port's world-space anchor position (accounting for active node drags).
    pub fn port_world_position(&self, endpoint: &PortEndpoint) -> Option<[f32; 2]> {
        let node = self.node(&endpoint.node)?;
        let origin = self.effective_world_position(&endpoint.node)?;
        let local = port_local_anchor(node, &endpoint.port)?;
        Some([origin[0] + local[0], origin[1] + local[1]])
    }

    /// World-space bounding box `[x, y, width, height]` containing all nodes, or `None` when empty.
    pub fn graph_bounds(&self) -> Option<[f32; 4]> {
        self.bounds_of(self.nodes.iter().map(|n| &n.id))
    }

    /// World-space bounding box containing currently selected nodes, or `None` when none selected.
    pub fn selection_bounds(&self) -> Option<[f32; 4]> {
        self.bounds_of(self.selected_nodes.iter())
    }

    fn bounds_of<'a>(&self, ids: impl IntoIterator<Item = &'a GraphNodeId>) -> Option<[f32; 4]> {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut any = false;
        for id in ids {
            let Some(node) = self.node(id) else {
                continue;
            };
            let Some(pos) = self.effective_world_position(id) else {
                continue;
            };
            any = true;
            min_x = min_x.min(pos[0]);
            min_y = min_y.min(pos[1]);
            max_x = max_x.max(pos[0] + node.size[0]);
            max_y = max_y.max(pos[1] + node.size[1]);
        }
        any.then_some([min_x, min_y, (max_x - min_x).max(1.0), (max_y - min_y).max(1.0)])
    }

    /// World-space rectangle `[x, y, w, h]` visible in `viewport`, inflated by `overscan` world
    /// points on each side.
    pub fn visible_world_rect(&self, viewport: [f32; 2], overscan: f32) -> [f32; 4] {
        let tl = self.screen_to_world([0.0, 0.0]);
        let br = self.screen_to_world(viewport);
        let pad = if overscan.is_finite() { overscan.max(0.0) } else { 0.0 };
        let min_x = tl[0].min(br[0]) - pad;
        let min_y = tl[1].min(br[1]) - pad;
        let max_x = tl[0].max(br[0]) + pad;
        let max_y = tl[1].max(br[1]) + pad;
        [min_x, min_y, (max_x - min_x).max(0.0), (max_y - min_y).max(0.0)]
    }

    /// Returns IDs of nodes whose bounding boxes intersect the overscanned visible viewport, in
    /// back-to-front draw order.
    pub fn visible_node_ids(&self, viewport: [f32; 2], overscan: f32) -> Vec<GraphNodeId> {
        let vis = self.visible_world_rect(viewport, overscan);
        self.nodes
            .iter()
            .filter_map(|node| {
                let pos = self.effective_world_position(&node.id)?;
                let rect = [pos[0], pos[1], node.size[0], node.size[1]];
                rects_intersect(rect, vis).then(|| node.id.clone())
            })
            .collect()
    }

    /// Fits the camera around all nodes in the graph, or resets to origin at scale `1.0` if empty.
    pub fn fit_graph(&mut self, tx: &mut Tx) {
        if let Some(bounds) = self.graph_bounds() {
            self.camera.fit_rect(bounds, tx);
        } else {
            self.camera.set_view(ZoomPanView::Held { scale: 1.0, pan: [0.0, 0.0] }, tx);
        }
        self.sync_live_shapes();
    }

    /// Fits the camera around the currently selected nodes (falls back to `fit_graph` when empty).
    pub fn fit_selection(&mut self, tx: &mut Tx) {
        if let Some(bounds) = self.selection_bounds() {
            self.camera.fit_rect(bounds, tx);
            self.sync_live_shapes();
        } else {
            self.fit_graph(tx);
        }
    }

    /// Measures and records an unbounded camera geometry for `viewport`.
    pub fn measure_viewport(
        &self,
        viewport: [f32; 2],
        padding: f32,
        min_scale: f32,
        max_scale: f32,
    ) -> (f32, [f32; 2]) {
        self.camera.measure(ZoomPanGeom {
            content: [1.0, 1.0],
            viewport,
            padding: padding.max(0.0),
            min_scale,
            max_scale,
            grows: false,
            bounds: CanvasBounds::Unbounded,
        })
    }

    /// Inserts `node`, or replaces an existing node with the same [`GraphNodeId`] in place.
    pub fn add_node(&mut self, node: GraphNode) {
        if let Some(existing) = self.nodes.iter_mut().find(|n| n.id == node.id) {
            *existing = node;
        } else {
            self.nodes.push(node);
        }
        self.sync_live_shapes();
    }

    /// Moves `id` to a new local `position` (applying `snap_grid` when `snap` is `true`).
    pub fn move_node(
        &mut self,
        id: &GraphNodeId,
        position: [f32; 2],
        snap: bool,
    ) -> Option<NodeMove> {
        let target = sanitize_point(position);
        let to = if snap { snap_point(target, self.snap_grid) } else { target };
        let node = self.nodes.iter_mut().find(|n| &n.id == id)?;
        let from = node.position;
        if from == to {
            return None;
        }
        node.position = to;
        self.sync_live_shapes();
        Some(NodeMove { id: id.clone(), from, to })
    }

    /// Removes `id` and all edges incident to it. Direct children preserve their world position.
    pub fn remove_node(&mut self, id: &GraphNodeId) -> Option<(GraphNode, Vec<GraphEdgeId>)> {
        let idx = self.nodes.iter().position(|n| &n.id == id)?;
        let removed = self.nodes.remove(idx);
        self.selected_nodes.remove(id);
        let mut removed_edges = Vec::new();
        self.edges.retain(|e| {
            let incident = &e.from.node == id || &e.to.node == id;
            if incident {
                removed_edges.push(e.id.clone());
                self.selected_edges.remove(&e.id);
                if self.hovered_edge.as_ref() == Some(&e.id) {
                    self.hovered_edge = None;
                }
            }
            !incident
        });
        for child in &mut self.nodes {
            if child.parent.as_ref() == Some(id) {
                child.position = [
                    child.position[0] + removed.position[0],
                    child.position[1] + removed.position[1],
                ];
                child.parent = removed.parent.clone();
            }
        }
        self.sync_live_shapes();
        Some((removed, removed_edges))
    }

    /// Removes all nodes in `ids` along with their incident edges.
    pub fn remove_nodes(&mut self, ids: &[GraphNodeId]) -> (Vec<GraphNodeId>, Vec<GraphEdgeId>) {
        let mut removed_nodes = Vec::new();
        let mut removed_edges = Vec::new();
        for id in ids {
            if let Some((_, edges)) = self.remove_node(id) {
                removed_nodes.push(id.clone());
                removed_edges.extend(edges);
            }
        }
        (removed_nodes, removed_edges)
    }

    /// Inserts `edge` directly without validation, replacing any existing edge with the same ID.
    pub fn add_edge(&mut self, edge: GraphEdge) {
        if let Some(existing) = self.edges.iter_mut().find(|e| e.id == edge.id) {
            *existing = edge;
        } else {
            self.edges.push(edge);
        }
        self.sync_live_shapes();
    }

    /// Checks whether connecting `a` and `b` is valid under this graph's [`ConnectionRules`].
    pub fn validate_connection(
        &self,
        a: &PortEndpoint,
        b: &PortEndpoint,
    ) -> Result<ConnectionRequest, ConnectionError> {
        validate_connection(&self.nodes, &self.edges, a, b, self.rules)
    }

    /// Returns `true` if adding a directed edge `from -> to` would introduce a directed cycle.
    pub fn would_create_cycle(&self, from: &GraphNodeId, to: &GraphNodeId) -> bool {
        would_create_cycle(&self.edges, from, to)
    }

    /// Returns `true` if the current edge set contains any directed cycle.
    pub fn has_cycle(&self) -> bool {
        has_cycle(&self.nodes, &self.edges)
    }

    /// Validates and adds a new directed edge between `a` and `b` (normalizing `output -> input`).
    pub fn connect(
        &mut self,
        a: PortEndpoint,
        b: PortEndpoint,
    ) -> Result<GraphEdge, ConnectionError> {
        let req = self.validate_connection(&a, &b)?;
        let id = self.allocate_edge_id();
        let tone = lookup_endpoint(&self.nodes, &req.from)
            .map(|(_, port)| port.tone)
            .unwrap_or_default();
        let edge = GraphEdge::new(id, req.from, req.to).tone(tone);
        self.edges.push(edge.clone());
        self.sync_live_shapes();
        Ok(edge)
    }

    /// Removes the edge with `id`, returning it if it existed.
    pub fn remove_edge(&mut self, id: &GraphEdgeId) -> Option<GraphEdge> {
        let idx = self.edges.iter().position(|e| &e.id == id)?;
        let removed = self.edges.remove(idx);
        self.selected_edges.remove(id);
        if self.hovered_edge.as_ref() == Some(id) {
            self.hovered_edge = None;
        }
        self.sync_live_shapes();
        Some(removed)
    }

    /// Removes every edge whose ID appears in `ids`, returning the IDs actually removed.
    pub fn remove_edges(&mut self, ids: &[GraphEdgeId]) -> Vec<GraphEdgeId> {
        let mut out = Vec::new();
        for id in ids {
            if self.remove_edge(id).is_some() {
                out.push(id.clone());
            }
        }
        out
    }

    /// Deletes all currently selected nodes (with their incident edges) and selected edges,
    /// returning the emitted [`NodeGraphChange`] items.
    pub fn delete_selection(&mut self) -> Vec<NodeGraphChange> {
        let mut changes = Vec::new();
        if self.selected_nodes.is_empty() && self.selected_edges.is_empty() {
            return changes;
        }
        let node_ids: Vec<GraphNodeId> = self.selected_nodes.iter().cloned().collect();
        let edge_ids: Vec<GraphEdgeId> = self.selected_edges.iter().cloned().collect();
        if !node_ids.is_empty() {
            let (ids, removed_edges) = self.remove_nodes(&node_ids);
            if !ids.is_empty() {
                changes.push(NodeGraphChange::RemoveNodes { ids, removed_edges });
            }
        }
        let remaining_edges: Vec<GraphEdgeId> = edge_ids
            .into_iter()
            .filter(|id| self.edges.iter().any(|e| &e.id == id))
            .collect();
        if !remaining_edges.is_empty() {
            let ids = self.remove_edges(&remaining_edges);
            if !ids.is_empty() {
                changes.push(NodeGraphChange::RemoveEdges { ids });
            }
        }
        if !changes.is_empty() {
            changes.push(self.selection_change());
        }
        changes
    }

    fn allocate_edge_id(&mut self) -> GraphEdgeId {
        loop {
            let candidate = GraphEdgeId::new(format!("e-{}", self.next_edge_seq));
            self.next_edge_seq = self.next_edge_seq.wrapping_add(1).max(1);
            if self.edges.iter().all(|e| e.id != candidate) {
                return candidate;
            }
        }
    }
}
