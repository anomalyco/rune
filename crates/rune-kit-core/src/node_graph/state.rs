//! Application-owned graph state, configuration, camera helpers, and node/edge CRUD.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use rune::{Live, LiveShape, Path, Shape, Tx};

use super::geometry::{
    edge_midpoint, edge_path, has_ancestor_in, lookup_endpoint, path_midpoint,
    port_local_anchor_for_size, rects_intersect, resolve_world_position, snap_point_xy,
};
use super::groups::{compute_effective_rects, refit_groups_in_place};
use super::layers::NodeGraphTheme;
use super::machine::NodeGraphPhase;
use super::types::{
    ConnectionError, ConnectionRequest, DEFAULT_EDGE_HIT_TOLERANCE, DEFAULT_PORT_SNAP_RADIUS,
    EdgeRouter, GraphEdge, GraphEdgeId, GraphNode, GraphNodeId, GridStyle, GroupLayout,
    NodeGraphChange, NodeMove, PortEndpoint, PortSide, ViewportSnapshot, sanitize_point,
};
use super::validation::{ConnectionRules, has_cycle, validate_connection, would_create_cycle};
use crate::zoom_pan::{CanvasBounds, WheelMode, ZoomPan, ZoomPanGeom, ZoomPanView};

/// Application-owned state for an interactive [`NodeGraph`](super::NodeGraph).
///
/// Stores nodes, edges, multi-selection, hovered edge, an unbounded [`ZoomPan`] camera, the
/// explicit [`NodeGraphPhase`] interaction state machine, and GPU-bound [`LiveShape`] layers so
/// panning, dragging, wire previewing, and marquee selection update smoothly with minimal view
/// rebuilds.
pub struct NodeGraphState {
    pub(super) nodes: Vec<GraphNode>,
    pub(super) edges: Vec<GraphEdge>,
    pub(super) group_layouts: BTreeMap<GraphNodeId, GroupLayout>,
    pub(super) selected_nodes: BTreeSet<GraphNodeId>,
    pub(super) selected_edges: BTreeSet<GraphEdgeId>,
    pub(super) hovered_edge: Option<GraphEdgeId>,
    pub(super) camera: ZoomPan,
    pub(super) phase: NodeGraphPhase,
    pub(super) snap_grid: Option<[f32; 2]>,
    pub(super) rules: ConnectionRules,
    pub(super) edge_hit_tolerance: f32,
    pub(super) port_snap_radius: f32,
    pub(super) edge_router: Option<EdgeRouter>,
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
            .field("groups", &self.group_layouts.len())
            .field("selected_nodes", &self.selected_nodes)
            .field("selected_edges", &self.selected_edges)
            .field("hovered_edge", &self.hovered_edge)
            .field("camera", &self.camera)
            .field("phase", &self.phase)
            .field("snap_grid", &self.snap_grid)
            .field("rules", &self.rules)
            .field("has_edge_router", &self.edge_router.is_some())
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
            group_layouts: BTreeMap::new(),
            selected_nodes: BTreeSet::new(),
            selected_edges: BTreeSet::new(),
            hovered_edge: None,
            camera: ZoomPan::new_unbounded(),
            phase: NodeGraphPhase::Idle,
            snap_grid: None,
            rules: ConnectionRules::default(),
            edge_hit_tolerance: DEFAULT_EDGE_HIT_TOLERANCE,
            port_snap_radius: DEFAULT_PORT_SNAP_RADIUS,
            edge_router: None,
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
        self.snap_grid = spacing.filter(|s| s.is_finite() && *s > 0.0).map(|s| [s, s]);
    }

    /// Builder-style uniform grid snap configuration.
    pub fn with_snap_grid(mut self, spacing: f32) -> Self {
        self.set_snap_grid(Some(spacing));
        self
    }

    /// Current uniform grid snapping spacing in world points, if X and Y spacing match.
    /// Use [`Self::snap_grid_xy`] when independent X/Y spacing is configured.
    pub fn snap_grid(&self) -> Option<f32> {
        self.snap_grid.and_then(|[x, y]| (x == y && x > 0.0).then_some(x))
    }

    /// Enables or disables independent `[x, y]` world-space snap spacing (`None` = free).
    /// Non-positive or non-finite components leave that axis unsnapped; if neither axis is
    /// positive, snapping is disabled.
    pub fn set_snap_grid_xy(&mut self, spacing: Option<[f32; 2]>) {
        self.snap_grid = spacing.and_then(|[x, y]| {
            let sx = if x.is_finite() && x > 0.0 { x } else { 0.0 };
            let sy = if y.is_finite() && y > 0.0 { y } else { 0.0 };
            (sx > 0.0 || sy > 0.0).then_some([sx, sy])
        });
    }

    /// Builder-style independent `[x, y]` grid snap configuration.
    pub fn with_snap_grid_xy(mut self, spacing: [f32; 2]) -> Self {
        self.set_snap_grid_xy(Some(spacing));
        self
    }

    /// Current `[x, y]` grid snapping spacing in world points, if enabled.
    pub fn snap_grid_xy(&self) -> Option<[f32; 2]> {
        self.snap_grid
    }

    /// Current plain mouse-wheel behaviour on the camera (default [`WheelMode::Pan`]).
    pub fn wheel_mode(&self) -> WheelMode {
        self.camera.wheel_mode()
    }

    /// Sets how a plain mouse wheel behaves on the graph camera.
    pub fn set_wheel_mode(&mut self, mode: WheelMode) {
        self.camera.set_wheel_mode(mode);
    }

    /// Builder-style plain mouse-wheel mode configuration.
    pub fn with_wheel_mode(mut self, mode: WheelMode) -> Self {
        self.camera.set_wheel_mode(mode);
        self
    }

    /// Installs a custom world-space edge router used as the single source of truth for drawing,
    /// [`Self::hit_test_edge`], viewport culling, and label midpoints. Returning `None` falls back
    /// to `edge.style` (default Bézier).
    pub fn set_edge_router(
        &mut self,
        router: impl Fn([f32; 2], PortSide, [f32; 2], PortSide, &GraphEdge) -> Option<Path> + 'static,
    ) {
        self.edge_router = Some(Rc::new(router));
        self.sync_edges_shape();
    }

    /// Builder-style custom edge router configuration.
    pub fn with_edge_router(
        mut self,
        router: impl Fn([f32; 2], PortSide, [f32; 2], PortSide, &GraphEdge) -> Option<Path> + 'static,
    ) -> Self {
        self.set_edge_router(router);
        self
    }

    /// Removes any installed custom edge router, reverting all edges to their [`EdgeStyle`](super::EdgeStyle).
    pub fn clear_edge_router(&mut self) {
        if self.edge_router.take().is_some() {
            self.sync_edges_shape();
        }
    }

    pub(crate) fn custom_edge_path(
        &self,
        edge: &GraphEdge,
        from_world: [f32; 2],
        from_side: PortSide,
        to_world: [f32; 2],
        to_side: PortSide,
    ) -> Option<Path> {
        let router = self.edge_router.as_ref()?;
        router(from_world, from_side, to_world, to_side, edge)
    }

    /// Resolves the world-space [`Path`] for `edge`, consulting any custom edge router first and
    /// falling back to [`edge_path`] for `edge.style`.
    pub fn resolve_edge_path(&self, edge: &GraphEdge) -> Option<Path> {
        let (_, fp) = lookup_endpoint(&self.nodes, &edge.from)?;
        let (_, tp) = lookup_endpoint(&self.nodes, &edge.to)?;
        let from_w = self.port_world_position(&edge.from)?;
        let to_w = self.port_world_position(&edge.to)?;
        Some(
            self.custom_edge_path(edge, from_w, fp.side, to_w, tp.side)
                .unwrap_or_else(|| edge_path(edge.style, from_w, fp.side, to_w, tp.side)),
        )
    }

    /// Computes the world-space visual midpoint for `edge`, consulting any custom edge router.
    pub fn resolve_edge_midpoint(&self, edge: &GraphEdge) -> Option<[f32; 2]> {
        let (_, fp) = lookup_endpoint(&self.nodes, &edge.from)?;
        let (_, tp) = lookup_endpoint(&self.nodes, &edge.to)?;
        let from_w = self.port_world_position(&edge.from)?;
        let to_w = self.port_world_position(&edge.to)?;
        if let Some(custom) = self.custom_edge_path(edge, from_w, fp.side, to_w, tp.side) {
            Some(
                path_midpoint(&custom)
                    .unwrap_or_else(|| [(from_w[0] + to_w[0]) * 0.5, (from_w[1] + to_w[1]) * 0.5]),
            )
        } else {
            Some(edge_midpoint(edge.style, from_w, fp.side, to_w, tp.side))
        }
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

    /// Looks up a mutable edge by ID.
    pub fn edge_mut(&mut self, id: &GraphEdgeId) -> Option<&mut GraphEdge> {
        self.edges.iter_mut().find(|e| &e.id == id)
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

    /// Computes effective world-space rectangles `[x, y, w, h]` for every node in `self.nodes`
    /// order, deriving auto-sized group bounds bottom-up from non-dragged members.
    pub(crate) fn compute_effective_rects(&self) -> Vec<[f32; 4]> {
        compute_effective_rects(&self.nodes, &self.group_layouts, &self.phase)
    }

    pub(crate) fn node_index_map(&self) -> HashMap<&GraphNodeId, usize> {
        self.nodes.iter().enumerate().map(|(i, n)| (&n.id, i)).collect()
    }

    pub(crate) fn port_world_pos_with_rects(
        &self,
        index: &HashMap<&GraphNodeId, usize>,
        rects: &[[f32; 4]],
        endpoint: &PortEndpoint,
    ) -> Option<([f32; 2], PortSide)> {
        let &idx = index.get(&endpoint.node)?;
        let node = &self.nodes[idx];
        let port = node.find_port(&endpoint.port)?;
        let rect = rects[idx];
        let local = port_local_anchor_for_size(node, [rect[2], rect[3]], &endpoint.port)?;
        Some(([rect[0] + local[0], rect[1] + local[1]], port.side))
    }

    pub(crate) fn resolve_edge_midpoint_with_rects(
        &self,
        index: &HashMap<&GraphNodeId, usize>,
        rects: &[[f32; 4]],
        edge: &GraphEdge,
    ) -> Option<[f32; 2]> {
        let (from_w, from_side) = self.port_world_pos_with_rects(index, rects, &edge.from)?;
        let (to_w, to_side) = self.port_world_pos_with_rects(index, rects, &edge.to)?;
        if let Some(custom) = self.custom_edge_path(edge, from_w, from_side, to_w, to_side) {
            Some(
                path_midpoint(&custom)
                    .unwrap_or_else(|| [(from_w[0] + to_w[0]) * 0.5, (from_w[1] + to_w[1]) * 0.5]),
            )
        } else {
            Some(edge_midpoint(edge.style, from_w, from_side, to_w, to_side))
        }
    }

    /// Computes a node's rendered world-space rectangle `[x, y, width, height]`, accounting for
    /// active drags and bottom-up auto-sized group refitting.
    pub fn effective_node_rect(&self, id: &GraphNodeId) -> Option<[f32; 4]> {
        let idx = self.nodes.iter().position(|n| &n.id == id)?;
        let rects = self.compute_effective_rects();
        rects.get(idx).copied()
    }

    /// Computes a node's rendered world-space top-left position including any active drag offset
    /// and live group refit.
    pub fn effective_world_position(&self, id: &GraphNodeId) -> Option<[f32; 2]> {
        self.effective_node_rect(id).map(|r| [r[0], r[1]])
    }

    pub(crate) fn is_node_actively_dragged(&self, id: &GraphNodeId) -> bool {
        self.active_drag_delta_for(id).is_some()
    }

    pub(crate) fn active_drag_delta_for(&self, id: &GraphNodeId) -> Option<[f32; 2]> {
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

    /// Computes a port's world-space anchor position (accounting for active node drags and live
    /// auto-sized group bounds).
    pub fn port_world_position(&self, endpoint: &PortEndpoint) -> Option<[f32; 2]> {
        let node = self.node(&endpoint.node)?;
        let rect = self.effective_node_rect(&endpoint.node)?;
        let local = port_local_anchor_for_size(node, [rect[2], rect[3]], &endpoint.port)?;
        Some([rect[0] + local[0], rect[1] + local[1]])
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
        let rects = self.compute_effective_rects();
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut any = false;
        for id in ids {
            let Some(idx) = self.nodes.iter().position(|n| &n.id == id) else {
                continue;
            };
            let rect = rects[idx];
            any = true;
            min_x = min_x.min(rect[0]);
            min_y = min_y.min(rect[1]);
            max_x = max_x.max(rect[0] + rect[2]);
            max_y = max_y.max(rect[1] + rect[3]);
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
        let rects = self.compute_effective_rects();
        self.nodes
            .iter()
            .zip(rects)
            .filter(|(_, rect)| rects_intersect(*rect, vis))
            .map(|(node, _)| node.id.clone())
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
        refit_groups_in_place(&mut self.nodes, &self.group_layouts);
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
        let to = if snap { snap_point_xy(target, self.snap_grid) } else { target };
        let node = self.nodes.iter_mut().find(|n| &n.id == id)?;
        let from = node.position;
        if from == to {
            return None;
        }
        node.position = to;
        refit_groups_in_place(&mut self.nodes, &self.group_layouts);
        self.sync_live_shapes();
        Some(NodeMove { id: id.clone(), from, to })
    }

    /// Removes `id` and all edges incident to it. Direct children preserve their world position.
    pub fn remove_node(&mut self, id: &GraphNodeId) -> Option<(GraphNode, Vec<GraphEdgeId>)> {
        let idx = self.nodes.iter().position(|n| &n.id == id)?;
        let removed = self.nodes.remove(idx);
        self.group_layouts.remove(id);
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
                child.parent.clone_from(&removed.parent);
            }
        }
        refit_groups_in_place(&mut self.nodes, &self.group_layouts);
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
        let mut out = Vec::with_capacity(ids.len());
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
        let mut edge_ids: Vec<GraphEdgeId> = self.selected_edges.iter().cloned().collect();
        if !node_ids.is_empty() {
            let (ids, removed_edges) = self.remove_nodes(&node_ids);
            if !ids.is_empty() {
                changes.push(NodeGraphChange::RemoveNodes { ids, removed_edges });
            }
        }
        edge_ids.retain(|id| self.edges.iter().any(|e| &e.id == id));
        if !edge_ids.is_empty() {
            let ids = self.remove_edges(&edge_ids);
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
