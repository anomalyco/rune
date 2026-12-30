//! Application-owned graph state, configuration, and node/edge CRUD.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use rune::{Live, LiveShape, Path, Shape};

use super::geometry::{lookup_endpoint, snap_point_xy};
use super::groups::refit_groups_in_place;
use super::look::{EdgeStroke, HitSpace, NodeGraphLook, PortShape, PortStyle};
use super::machine::NodeGraphPhase;
use super::markers::EdgeMarkers;
use super::routing::EdgeRouting;
use super::types::{
    ConnectionError, ConnectionRequest, DEFAULT_EDGE_HIT_TOLERANCE, DEFAULT_PORT_SNAP_RADIUS,
    EdgeRouter, GraphEdge, GraphEdgeId, GraphNode, GraphNodeId, GridStyle, GroupLayout,
    MarqueeAction,
    NodeGraphChange, NodeMove, PortEndpoint, PortSide, sanitize_point,
};
use super::validation::{
    ConnectionRules, has_cycle, validate_connection_with_self_loops, would_create_cycle,
};
use super::view::PortStyleFn;
use crate::zoom_pan::{WheelMode, ZoomPan};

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
    pub(super) edge_strokes: BTreeMap<GraphEdgeId, EdgeStroke>,
    pub(super) default_edge_markers: EdgeMarkers,
    pub(super) edge_markers: BTreeMap<GraphEdgeId, EdgeMarkers>,
    pub(super) port_styles: BTreeMap<PortEndpoint, PortStyle>,
    pub(super) selected_nodes: BTreeSet<GraphNodeId>,
    pub(super) selected_edges: BTreeSet<GraphEdgeId>,
    pub(super) hovered_edge: Option<GraphEdgeId>,
    pub(super) camera: ZoomPan,
    pub(super) phase: NodeGraphPhase,
    pub(super) box_zoom_mode: bool,
    pub(super) active_marquee_action: MarqueeAction,
    pub(super) snap_grid: Option<[f32; 2]>,
    pub(super) rules: ConnectionRules,
    pub(super) allow_self_loops: bool,
    pub(super) edge_routing: EdgeRouting,
    pub(super) edge_hit_tolerance: f32,
    pub(super) edge_hit_tolerance_space: HitSpace,
    pub(super) port_snap_radius: f32,
    pub(super) port_snap_radius_space: HitSpace,
    pub(super) edge_router: Option<EdgeRouter>,
    next_edge_seq: u64,
    pub(super) drag_live_offset: Live<[f32; 2]>,
    pub(super) grid_shape: LiveShape,
    pub(super) edges_shape: LiveShape,
    pub(super) overlay_shape: LiveShape,
    pub(super) cached_look: Cell<NodeGraphLook>,
    pub(super) cached_grid: Cell<GridStyle>,
    pub(super) cached_overscan: Cell<f32>,
    pub(super) cached_show_ports: Cell<bool>,
    pub(super) cached_port_style_for: RefCell<Option<PortStyleFn>>,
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
            .field("edge_strokes", &self.edge_strokes.len())
            .field("default_edge_markers", &self.default_edge_markers)
            .field("edge_markers", &self.edge_markers.len())
            .field("port_styles", &self.port_styles.len())
            .field("selected_nodes", &self.selected_nodes)
            .field("selected_edges", &self.selected_edges)
            .field("hovered_edge", &self.hovered_edge)
            .field("camera", &self.camera)
            .field("phase", &self.phase)
            .field("box_zoom_mode", &self.box_zoom_mode)
            .field("snap_grid", &self.snap_grid)
            .field("rules", &self.rules)
            .field("allow_self_loops", &self.allow_self_loops)
            .field("edge_routing", &self.edge_routing)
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
            edge_strokes: BTreeMap::new(),
            default_edge_markers: EdgeMarkers::none(),
            edge_markers: BTreeMap::new(),
            port_styles: BTreeMap::new(),
            selected_nodes: BTreeSet::new(),
            selected_edges: BTreeSet::new(),
            hovered_edge: None,
            camera: ZoomPan::new_unbounded(),
            phase: NodeGraphPhase::Idle,
            box_zoom_mode: false,
            active_marquee_action: MarqueeAction::Select,
            snap_grid: None,
            rules: ConnectionRules::default(),
            allow_self_loops: false,
            edge_routing: EdgeRouting::standard(),
            edge_hit_tolerance: DEFAULT_EDGE_HIT_TOLERANCE,
            edge_hit_tolerance_space: HitSpace::World,
            port_snap_radius: DEFAULT_PORT_SNAP_RADIUS,
            port_snap_radius_space: HitSpace::World,
            edge_router: None,
            next_edge_seq: 1,
            drag_live_offset: Live::new([0.0, 0.0]),
            grid_shape: LiveShape::new(Shape::new()),
            edges_shape: LiveShape::new(Shape::new()),
            overlay_shape: LiveShape::new(Shape::new()),
            cached_look: Cell::new(NodeGraphLook::default()),
            cached_grid: Cell::new(GridStyle::default()),
            cached_overscan: Cell::new(120.0),
            cached_show_ports: Cell::new(true),
            cached_port_style_for: RefCell::new(None),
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

    /// Builder-style parallel edge policy configuration.
    pub fn with_allow_parallel_edges(mut self, allow: bool) -> Self {
        self.rules.allow_parallel_edges = allow;
        self
    }

    /// Whether same-node self-loop connections are allowed independently of `allow_cycles`.
    pub fn allow_self_loops(&self) -> bool {
        self.allow_self_loops
    }

    /// Sets whether same-node self-loop connections are allowed independently of `allow_cycles`.
    pub fn set_allow_self_loops(&mut self, allow: bool) {
        self.allow_self_loops = allow;
    }

    /// Builder-style self-loop admission configuration.
    pub fn with_allow_self_loops(mut self, allow: bool) -> Self {
        self.allow_self_loops = allow;
        self
    }

    /// Current built-in multigraph edge routing policy (default [`EdgeRouting::standard`]).
    pub fn edge_routing(&self) -> EdgeRouting {
        self.edge_routing
    }

    /// Sets the built-in edge routing policy and refreshes live edge geometry.
    pub fn set_edge_routing(&mut self, routing: EdgeRouting) {
        if self.edge_routing != routing {
            self.edge_routing = routing;
            self.sync_edges_shape();
        }
    }

    /// Builder-style edge routing policy configuration.
    pub fn with_edge_routing(mut self, routing: EdgeRouting) -> Self {
        self.set_edge_routing(routing);
        self
    }

    /// Current connection validation rules.
    pub fn connection_rules(&self) -> ConnectionRules {
        self.rules
    }

    /// Sets pointer hit-test tolerance for edges, in world points ([`HitSpace::World`]).
    pub fn set_edge_hit_tolerance(&mut self, tolerance: f32) {
        self.set_edge_hit_tolerance_in(HitSpace::World, tolerance);
    }

    /// Sets pointer hit-test tolerance for edges in the given coordinate `space`.
    pub fn set_edge_hit_tolerance_in(&mut self, space: HitSpace, tolerance: f32) {
        if tolerance.is_finite() && tolerance >= 0.0 {
            self.edge_hit_tolerance = tolerance;
            self.edge_hit_tolerance_space = space;
        }
    }

    /// Builder-style edge hit-test tolerance configuration in the given coordinate `space`.
    pub fn with_edge_hit_tolerance_in(mut self, space: HitSpace, tolerance: f32) -> Self {
        self.set_edge_hit_tolerance_in(space, tolerance);
        self
    }

    /// Current raw edge hit-test tolerance in [`Self::edge_hit_tolerance_space`].
    pub fn edge_hit_tolerance(&self) -> f32 {
        self.edge_hit_tolerance
    }

    /// Coordinate space in which [`Self::edge_hit_tolerance`] is interpreted.
    pub fn edge_hit_tolerance_space(&self) -> HitSpace {
        self.edge_hit_tolerance_space
    }

    /// Effective world-space edge hit-test tolerance at the current camera zoom scale.
    pub fn effective_edge_hit_tolerance(&self) -> f32 {
        match self.edge_hit_tolerance_space {
            HitSpace::World => self.edge_hit_tolerance,
            HitSpace::Screen => self.edge_hit_tolerance / self.scale().max(f32::EPSILON),
        }
    }

    /// Sets snap radius when dropping a dragged wire near a port, in world points
    /// ([`HitSpace::World`]).
    pub fn set_port_snap_radius(&mut self, radius: f32) {
        self.set_port_snap_radius_in(HitSpace::World, radius);
    }

    /// Sets snap radius when dropping a dragged wire near a port in the given coordinate `space`.
    pub fn set_port_snap_radius_in(&mut self, space: HitSpace, radius: f32) {
        if radius.is_finite() && radius >= 0.0 {
            self.port_snap_radius = radius;
            self.port_snap_radius_space = space;
        }
    }

    /// Builder-style wire drop snap radius configuration in the given coordinate `space`.
    pub fn with_port_snap_radius_in(mut self, space: HitSpace, radius: f32) -> Self {
        self.set_port_snap_radius_in(space, radius);
        self
    }

    /// Current raw wire drop snap radius in [`Self::port_snap_radius_space`].
    pub fn port_snap_radius(&self) -> f32 {
        self.port_snap_radius
    }

    /// Coordinate space in which [`Self::port_snap_radius`] is interpreted.
    pub fn port_snap_radius_space(&self) -> HitSpace {
        self.port_snap_radius_space
    }

    /// Effective world-space port snap radius at the current camera zoom scale.
    pub fn effective_port_snap_radius(&self) -> f32 {
        match self.port_snap_radius_space {
            HitSpace::World => self.port_snap_radius,
            HitSpace::Screen => self.port_snap_radius / self.scale().max(f32::EPSILON),
        }
    }

    /// Attaches or replaces a per-edge [`EdgeStroke`] override for `id` and refreshes live edge
    /// geometry.
    pub fn set_edge_stroke(&mut self, id: impl Into<GraphEdgeId>, stroke: EdgeStroke) {
        self.edge_strokes.insert(id.into(), stroke);
        self.sync_edges_shape();
    }

    /// Removes any per-edge [`EdgeStroke`] override for `id`, returning it if one was set.
    pub fn clear_edge_stroke(&mut self, id: &GraphEdgeId) -> Option<EdgeStroke> {
        let removed = self.edge_strokes.remove(id);
        if removed.is_some() {
            self.sync_edges_shape();
        }
        removed
    }

    /// Returns the per-edge [`EdgeStroke`] override for `id`, if any.
    pub fn edge_stroke(&self, id: &GraphEdgeId) -> Option<&EdgeStroke> {
        self.edge_strokes.get(id)
    }

    /// Default directional [`EdgeMarkers`] painted on edges without a per-edge override.
    pub fn default_edge_markers(&self) -> EdgeMarkers {
        self.default_edge_markers
    }

    /// Sets the default directional [`EdgeMarkers`] for edges without a per-edge override and
    /// refreshes live edge geometry.
    pub fn set_default_edge_markers(&mut self, markers: EdgeMarkers) {
        if self.default_edge_markers != markers {
            self.default_edge_markers = markers;
            self.sync_edges_shape();
        }
    }

    /// Builder-style default directional edge marker configuration.
    pub fn with_default_edge_markers(mut self, markers: EdgeMarkers) -> Self {
        self.set_default_edge_markers(markers);
        self
    }

    /// Attaches or replaces a per-edge [`EdgeMarkers`] override for `id` and refreshes live edge
    /// geometry. Passing [`EdgeMarkers::none`] suppresses [`Self::default_edge_markers`] for `id`.
    pub fn set_edge_markers(&mut self, id: impl Into<GraphEdgeId>, markers: EdgeMarkers) {
        self.edge_markers.insert(id.into(), markers);
        self.sync_edges_shape();
    }

    /// Removes any per-edge [`EdgeMarkers`] override for `id`, returning it if one was set.
    pub fn clear_edge_markers(&mut self, id: &GraphEdgeId) -> Option<EdgeMarkers> {
        let removed = self.edge_markers.remove(id);
        if removed.is_some() {
            self.sync_edges_shape();
        }
        removed
    }

    /// Returns the explicit per-edge [`EdgeMarkers`] override for `id`, if any.
    pub fn edge_markers(&self, id: &GraphEdgeId) -> Option<EdgeMarkers> {
        self.edge_markers.get(id).copied()
    }

    /// Returns the effective [`EdgeMarkers`] for `id` (per-edge override, or
    /// [`Self::default_edge_markers`]).
    pub fn resolved_edge_markers(&self, id: &GraphEdgeId) -> EdgeMarkers {
        self.edge_markers.get(id).copied().unwrap_or(self.default_edge_markers)
    }

    /// Attaches or replaces a per-port [`PortStyle`] override for `endpoint`.
    pub fn set_port_style(&mut self, endpoint: PortEndpoint, style: PortStyle) {
        self.port_styles.insert(endpoint, style);
        if !self.default_edge_markers.is_empty() || !self.edge_markers.is_empty() {
            self.sync_edges_shape();
        }
    }

    /// Sets the built-in [`PortShape`] for `endpoint`, preserving any existing radius or hit-size
    /// overrides on that port.
    pub fn set_port_shape(&mut self, endpoint: PortEndpoint, shape: PortShape) {
        self.port_styles
            .entry(endpoint)
            .and_modify(|style| *style = style.with_shape(shape))
            .or_insert_with(|| PortStyle::from(shape));
    }

    /// Removes any per-port [`PortStyle`] override for `endpoint`, returning it if one was set.
    pub fn clear_port_style(&mut self, endpoint: &PortEndpoint) -> Option<PortStyle> {
        let removed = self.port_styles.remove(endpoint);
        if removed.is_some()
            && (!self.default_edge_markers.is_empty() || !self.edge_markers.is_empty())
        {
            self.sync_edges_shape();
        }
        removed
    }

    /// Returns the per-port [`PortStyle`] override for `endpoint`, if any.
    pub fn port_style(&self, endpoint: &PortEndpoint) -> Option<PortStyle> {
        self.port_styles.get(endpoint).copied()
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
        self.port_styles.retain(|ep, _| &ep.node != id);
        self.selected_nodes.remove(id);
        let mut removed_edges = Vec::new();
        self.edges.retain(|e| {
            let incident = &e.from.node == id || &e.to.node == id;
            if incident {
                removed_edges.push(e.id.clone());
                self.edge_strokes.remove(&e.id);
                self.edge_markers.remove(&e.id);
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

    /// Inserts `edge` with an associated [`EdgeStroke`] override, replacing any existing edge with
    /// the same ID.
    pub fn add_edge_with_stroke(&mut self, edge: GraphEdge, stroke: EdgeStroke) {
        self.edge_strokes.insert(edge.id.clone(), stroke);
        self.add_edge(edge);
    }

    /// Inserts `edge` with an associated [`EdgeMarkers`] override, replacing any existing edge with
    /// the same ID.
    pub fn add_edge_with_markers(&mut self, edge: GraphEdge, markers: EdgeMarkers) {
        self.edge_markers.insert(edge.id.clone(), markers);
        self.add_edge(edge);
    }

    /// Checks whether connecting `a` and `b` is valid under this graph's [`ConnectionRules`] and
    /// [`Self::allow_self_loops`] setting.
    pub fn validate_connection(
        &self,
        a: &PortEndpoint,
        b: &PortEndpoint,
    ) -> Result<ConnectionRequest, ConnectionError> {
        validate_connection_with_self_loops(
            &self.nodes,
            &self.edges,
            a,
            b,
            self.rules,
            self.allow_self_loops,
        )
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
        self.edge_strokes.remove(id);
        self.edge_markers.remove(id);
        self.selected_edges.remove(id);
        if self.hovered_edge.as_ref() == Some(id) {
            self.hovered_edge = None;
        }
        self.sync_live_shapes();
        Some(removed)
    }

    /// Removes every edge whose ID appears in `ids`, returning the IDs actually removed.
    pub fn remove_edges(&mut self, ids: &[GraphEdgeId]) -> Vec<GraphEdgeId> {
        const SMALL_REMOVE_LIMIT: usize = 8;
        if ids.is_empty() || self.edges.is_empty() {
            return Vec::new();
        }
        if ids.len() < SMALL_REMOVE_LIMIT {
            let mut matched = [false; SMALL_REMOVE_LIMIT];
            let mut any_removed = false;
            self.edges.retain(|e| {
                let Some(pos) =
                    ids.iter().enumerate().position(|(i, id)| !matched[i] && id == &e.id)
                else {
                    return true;
                };
                matched[pos] = true;
                any_removed = true;
                self.edge_strokes.remove(&e.id);
                self.edge_markers.remove(&e.id);
                self.selected_edges.remove(&e.id);
                if self.hovered_edge.as_ref() == Some(&e.id) {
                    self.hovered_edge = None;
                }
                false
            });
            if !any_removed {
                return Vec::new();
            }
            self.sync_live_shapes();
            return ids
                .iter()
                .enumerate()
                .filter(|&(i, _)| matched[i])
                .map(|(_, id)| id.clone())
                .collect();
        }
        // SipHash map of `(remaining, removed)` counts: edge IDs may originate from untrusted
        // app or serialized graph payloads, and stored edges can share duplicate IDs.
        let mut counts: HashMap<&GraphEdgeId, (usize, usize)> = HashMap::with_capacity(ids.len());
        for id in ids {
            counts.entry(id).or_insert((0, 0)).0 += 1;
        }
        let mut removed_count = 0usize;
        self.edges.retain(|e| {
            let Some(entry) = counts.get_mut(&e.id) else {
                return true;
            };
            if entry.0 == 0 {
                return true;
            }
            entry.0 -= 1;
            entry.1 += 1;
            removed_count += 1;
            self.edge_strokes.remove(&e.id);
            self.edge_markers.remove(&e.id);
            self.selected_edges.remove(&e.id);
            if self.hovered_edge.as_ref() == Some(&e.id) {
                self.hovered_edge = None;
            }
            false
        });
        if removed_count == 0 {
            return Vec::new();
        }
        self.sync_live_shapes();
        let mut out = Vec::with_capacity(removed_count);
        for id in ids {
            if let Some((_, left)) = counts.get_mut(id)
                && *left > 0
            {
                *left -= 1;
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