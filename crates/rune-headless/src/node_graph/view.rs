//! Headless interactive [`NodeGraph`] pane builder wiring unbounded pan/zoom, marquee selection,
//! edge hover/click picking, live vector layers, and keyboard shortcuts.

use std::rc::Rc;

use rune::{Cursor, Drag, El, KeyEvent, LiveRegion, Phase, Tx, canvas_live, el};

use super::edges::{
    EDGE_LABEL_MIN_SCALE, EdgeLabelCtx, default_headless_edge_label, push_edge_labels,
};
use super::geometry::{ancestor_depth, rects_intersect};
use super::look::{NodeGraphLook, PortRenderCtx, PortShape, PortStyle};
use super::machine::{
    NodeGraphEvent, NodeGraphKeyAction, NodeGraphPhase, decode_node_graph_key,
};
use super::ports::{
    build_node_el, default_headless_node_view, default_port_visual, node_el_key,
    resolve_port_metrics,
};
use super::state::NodeGraphState;
use super::types::{
    COARSE_NUDGE_MULTIPLIER, ConnectionRequest, DEFAULT_NUDGE_STEP, GraphEdge, GraphEdgeId,
    GraphNode, GraphNodeId, GridStyle, NodeGraphChange, NodeRenderCtx, PortSpec,
};
use crate::zoom_pan::{
    DEFAULT_MAX_SCALE, DEFAULT_MIN_SCALE, WheelMode, ZOOM_STEP, ZoomPanKeyAction,
};

pub(super) type StateLens<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut NodeGraphState>;
pub(super) type ChangeCallback<S> = Rc<dyn Fn(&mut S, NodeGraphChange, &mut Tx)>;
pub(super) type ValidatorFn<S> = Rc<dyn Fn(&S, &ConnectionRequest) -> bool>;
pub(super) type ReparentValidatorFn<S> =
    Rc<dyn Fn(&S, &GraphNodeId, Option<&GraphNodeId>) -> bool>;
pub(super) type EdgeLabelPressCallback<S> = Rc<dyn Fn(&mut S, GraphEdgeId, &mut Tx)>;
type NodeViewFn = Box<dyn Fn(&GraphNode, NodeRenderCtx) -> El>;
type EdgeLabelViewFn = Box<dyn Fn(&GraphEdge, EdgeLabelCtx) -> El>;
type PortStyleFn = Box<dyn Fn(&GraphNode, &PortSpec) -> PortStyle>;
type PortViewFn = Box<dyn Fn(&PortSpec, PortRenderCtx) -> El>;

/// Alias for the design-system-agnostic headless [`NodeGraph`] builder, convenient when importing
/// alongside a themed wrapper such as `rune_kit_core::NodeGraph`.
pub type HeadlessNodeGraph<S> = NodeGraph<S>;

/// Design-system-agnostic, interactive infinite-canvas node graph editor backed by
/// [`NodeGraphState`].
///
/// Reuses [`ZoomPan`](crate::ZoomPan) in unbounded mode for live panning, cursor-anchored wheel /
/// pinch zooming, and fit-to-graph; paints repeating dot/line grids, cubic Bézier / straight /
/// orthogonal edges, live draft connection wires, and marquee selection boxes via
/// [`LiveShape`](rune::LiveShape) layers driven by [`NodeGraphLook`]; supports multi-node dragging
/// with `Begin` / `Update` / `Commit` / `Cancel` change phases, typed port wiring with validation
/// and cycle detection, arbitrary custom node elements, viewport culling, and keyboard
/// accessibility.
///
/// ```
/// # use rune_headless::node_graph::{GraphNode, NodeGraph, NodeGraphState, PortSpec};
/// # struct App { graph: NodeGraphState }
/// # let mut graph = NodeGraphState::new();
/// # graph.add_node(GraphNode::new("a", "Input", [40.0, 80.0]).port(PortSpec::output("out", "Out")));
/// # let app = App { graph };
/// # let _el =
/// NodeGraph::new(|s: &mut App| &mut s.graph)
///     .label("Workflow editor")
///     .build(&app.graph, [800.0, 500.0])
/// # ;
/// ```
pub struct NodeGraph<S> {
    lens: StateLens<S>,
    key: String,
    label: Option<String>,
    grid: GridStyle,
    look: NodeGraphLook,
    port_shape: PortShape,
    min_scale: f32,
    max_scale: f32,
    padding: f32,
    overscan: f32,
    read_only: bool,
    show_edge_labels: bool,
    nudge_step: f32,
    wheel_mode: Option<WheelMode>,
    node_view: Option<NodeViewFn>,
    edge_label_view: Option<EdgeLabelViewFn>,
    port_style_for: Option<PortStyleFn>,
    port_view: Option<PortViewFn>,
    validator: Option<ValidatorFn<S>>,
    reparent_validator: Option<ReparentValidatorFn<S>>,
    on_change: Option<ChangeCallback<S>>,
    on_edge_label_press: Option<EdgeLabelPressCallback<S>>,
}

pub(super) struct SharedCtx<S: 'static> {
    pub graph_key: String,
    pub lens: StateLens<S>,
    pub wheel_mode: Option<WheelMode>,
    pub validator: Option<ValidatorFn<S>>,
    pub reparent_validator: Option<ReparentValidatorFn<S>>,
    pub on_change: Option<ChangeCallback<S>>,
    pub read_only: bool,
    pub nudge_step: f32,
}

impl<S: 'static> SharedCtx<S> {
    pub(super) fn validate_extra(&self, state: &S, req: &ConnectionRequest) -> bool {
        self.validator.as_ref().is_none_or(|f| f(state, req))
    }

    pub(super) fn validate_reparent(
        &self,
        state: &S,
        node: &GraphNodeId,
        candidate_parent: Option<&GraphNodeId>,
    ) -> bool {
        self.reparent_validator.as_ref().is_none_or(|f| f(state, node, candidate_parent))
    }

    pub(super) fn emit(&self, state: &mut S, changes: Vec<NodeGraphChange>, tx: &mut Tx) {
        if let Some(cb) = &self.on_change {
            for change in changes {
                cb(state, change, tx);
            }
        }
    }

    pub(super) fn handle_key(
        &self,
        state: &mut S,
        focused_node: Option<&GraphNodeId>,
        ev: &KeyEvent,
        tx: &mut Tx,
    ) -> bool {
        let Some(action) = decode_node_graph_key(ev) else {
            return false;
        };
        let graph = (self.lens)(state);
        match action {
            NodeGraphKeyAction::Zoom(ZoomPanKeyAction::ZoomIn) => {
                graph.camera_mut().zoom_by(ZOOM_STEP, tx);
                graph.sync_live_shapes();
                true
            }
            NodeGraphKeyAction::Zoom(ZoomPanKeyAction::ZoomOut) => {
                graph.camera_mut().zoom_by(1.0 / ZOOM_STEP, tx);
                graph.sync_live_shapes();
                true
            }
            NodeGraphKeyAction::Zoom(ZoomPanKeyAction::Fit) => {
                graph.fit_graph(tx);
                true
            }
            NodeGraphKeyAction::Escape => {
                if !matches!(graph.phase(), NodeGraphPhase::Idle) {
                    let changes = graph.cancel_interaction(tx);
                    tx.announce("Cancelled graph interaction", LiveRegion::Polite);
                    self.emit(state, changes, tx);
                    true
                } else if graph.clear_selection() {
                    let ch = graph.selection_change();
                    tx.announce("Cleared selection", LiveRegion::Polite);
                    self.emit(state, vec![ch], tx);
                    true
                } else {
                    false
                }
            }
            NodeGraphKeyAction::SelectAll => {
                if graph.select_all() {
                    let count = graph.selected_nodes().len() + graph.selected_edges().len();
                    let ch = graph.selection_change();
                    tx.announce(format!("Selected {count} items"), LiveRegion::Polite);
                    self.emit(state, vec![ch], tx);
                }
                true
            }
            NodeGraphKeyAction::DeleteSelection => {
                if self.read_only {
                    return false;
                }
                let changes = graph.delete_selection();
                if changes.is_empty() {
                    return false;
                }
                tx.focus(self.graph_key.clone(), true);
                tx.announce("Deleted selection", LiveRegion::Polite);
                self.emit(state, changes, tx);
                true
            }
            NodeGraphKeyAction::Nudge { dx, dy, coarse } => {
                if self.read_only {
                    return false;
                }
                if graph.selected_nodes().is_empty()
                    && let Some(nid) = focused_node
                {
                    graph.select_node(nid, false);
                }
                let (base_x, base_y) = match graph.snap_grid_xy() {
                    Some([sx, sy]) => (
                        if sx > 0.0 { sx } else { self.nudge_step },
                        if sy > 0.0 { sy } else { self.nudge_step },
                    ),
                    None => (self.nudge_step, self.nudge_step),
                };
                let mult = if coarse { COARSE_NUDGE_MULTIPLIER } else { 1.0 };
                if let Some(change) =
                    graph.nudge_selection([dx as f32 * base_x * mult, dy as f32 * base_y * mult])
                {
                    tx.instant();
                    self.emit(state, vec![change], tx);
                    true
                } else {
                    false
                }
            }
            NodeGraphKeyAction::CycleNode { forward } => {
                let anchor = focused_node.or_else(|| graph.selected_nodes().iter().next());
                let Some(next) = graph.adjacent_node_id(anchor, forward) else {
                    return false;
                };
                let changed = graph.select_node(&next, false);
                let ch = changed.then(|| graph.selection_change());
                let title = graph.node(&next).map(|n| n.title.clone()).unwrap_or_default();
                tx.focus(node_el_key(&self.graph_key, &next), true);
                if !title.is_empty() {
                    tx.announce(format!("Node {title}"), LiveRegion::Polite);
                }
                if let Some(ch) = ch {
                    self.emit(state, vec![ch], tx);
                }
                true
            }
        }
    }
}

impl<S: 'static> NodeGraph<S> {
    /// Creates a headless node graph bound to the app's [`NodeGraphState`] through `lens`.
    pub fn new(
        lens: impl for<'a> Fn(&'a mut S) -> &'a mut NodeGraphState + 'static,
    ) -> Self {
        Self {
            lens: Rc::new(lens),
            key: "node-graph".into(),
            label: None,
            grid: GridStyle::default(),
            look: NodeGraphLook::default(),
            port_shape: PortShape::Circle,
            min_scale: DEFAULT_MIN_SCALE,
            max_scale: DEFAULT_MAX_SCALE,
            padding: 32.0,
            overscan: 120.0,
            read_only: false,
            show_edge_labels: true,
            nudge_step: DEFAULT_NUDGE_STEP,
            wheel_mode: None,
            node_view: None,
            edge_label_view: None,
            port_style_for: None,
            port_view: None,
            validator: None,
            reparent_validator: None,
            on_change: None,
            on_edge_label_press: None,
        }
    }

    /// Unique element key prefix for this graph instance (default `"node-graph"`).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }

    /// Accessible name for the node graph canvas region.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = crate::nonblank(label);
        self
    }

    /// Background grid style (`Dots`, `Lines`, `DotsXy`, `LinesXy`, or `None`).
    pub fn grid(mut self, grid: GridStyle) -> Self {
        self.grid = grid;
        self
    }

    /// Replaces the visual [`NodeGraphLook`] palette and geometry metrics.
    pub fn look(mut self, look: NodeGraphLook) -> Self {
        self.look = look;
        self
    }

    /// Mutates the current [`NodeGraphLook`] in place.
    pub fn with_look(mut self, f: impl Fn(&mut NodeGraphLook) + 'static) -> Self {
        f(&mut self.look);
        self
    }

    /// Sets the resting edge stroke width in logical points at `1.0` zoom scale.
    pub fn edge_width(mut self, width: f32) -> Self {
        if width.is_finite() && width > 0.0 {
            self.look.edge_width = width;
        }
        self
    }

    /// Sets the visual radius of connection port handles in world points.
    pub fn port_radius(mut self, radius: f32) -> Self {
        if radius.is_finite() && radius > 0.0 {
            self.look.port_radius = radius;
        }
        self
    }

    /// Sets the pointer hit target diameter of connection port handles in world points.
    pub fn port_hit_size(mut self, size: f32) -> Self {
        if size.is_finite() && size > 0.0 {
            self.look.port_hit_size = size;
        }
        self
    }

    /// Sets the default built-in shape painted for connection port handles.
    pub fn port_shape(mut self, shape: PortShape) -> Self {
        self.port_shape = shape;
        self
    }

    /// Supplies a per-port [`PortStyle`] resolver evaluated after state overrides and before
    /// [`NodeGraphLook`] defaults.
    pub fn port_style_for(
        mut self,
        f: impl Fn(&GraphNode, &PortSpec) -> PortStyle + 'static,
    ) -> Self {
        self.port_style_for = Some(Box::new(f));
        self
    }

    /// Smallest allowed zoom scale (default `0.25`).
    pub fn min_scale(mut self, scale: f32) -> Self {
        if scale.is_finite() && scale > 0.0 {
            self.min_scale = scale;
        }
        self
    }

    /// Largest allowed zoom scale (default `8.0`).
    pub fn max_scale(mut self, scale: f32) -> Self {
        if scale.is_finite() && scale > 0.0 {
            self.max_scale = scale;
        }
        self
    }

    /// Padding around fitted bounds when executing `fit_graph` / double-click / `0` (default `32.0`).
    pub fn padding(mut self, points: f32) -> Self {
        if points.is_finite() && points >= 0.0 {
            self.padding = points;
        }
        self
    }

    /// World-space culling margin added around the visible viewport (default `120.0`).
    pub fn overscan(mut self, points: f32) -> Self {
        if points.is_finite() && points >= 0.0 {
            self.overscan = points;
        }
        self
    }

    /// Disables node dragging, connection creation, and deletion while keeping pan, zoom, and
    /// selection active.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Controls whether midpoint edge label pills are displayed (default `true`).
    pub fn show_edge_labels(mut self, show: bool) -> Self {
        self.show_edge_labels = show;
        self
    }

    /// Sets arrow-key nudge step in world points when grid snapping is disabled (default `16.0`).
    pub fn nudge_step(mut self, step: f32) -> Self {
        if step.is_finite() && step > 0.0 {
            self.nudge_step = step;
        }
        self
    }

    /// Sets how a plain mouse wheel behaves on this graph (default defers to
    /// [`NodeGraphState::wheel_mode`], which defaults to [`WheelMode::Pan`]).
    pub fn wheel_mode(mut self, mode: WheelMode) -> Self {
        self.wheel_mode = Some(mode);
        self
    }

    /// Supplies a custom Rune element renderer for each visible node body. Interactive controls
    /// inside the returned element receive their own presses and drags; port handles are still
    /// anchored and wired automatically around the node.
    pub fn node_view(
        mut self,
        render: impl Fn(&GraphNode, NodeRenderCtx) -> El + 'static,
    ) -> Self {
        self.node_view = Some(Box::new(render));
        self
    }

    /// Supplies a custom Rune element renderer for each midpoint edge label pill. Positioning,
    /// viewport culling, ARIA button semantics, and press handling are wired automatically.
    pub fn edge_label_view(
        mut self,
        render: impl Fn(&GraphEdge, EdgeLabelCtx) -> El + 'static,
    ) -> Self {
        self.edge_label_view = Some(Box::new(render));
        self
    }

    /// Supplies a custom Rune element renderer for the inner decorative visual inside each port
    /// handle (automatically marked `a11y_hidden`), preserving hit target, ARIA semantics, and
    /// drag/keyboard connection wiring.
    pub fn port_view(mut self, render: impl Fn(&PortSpec, PortRenderCtx) -> El + 'static) -> Self {
        self.port_view = Some(Box::new(render));
        self
    }

    /// Supplies an additional application-level connection validation predicate evaluated after
    /// built-in port direction, data type, duplicate, capacity, and cycle checks pass.
    pub fn connection_validator(
        mut self,
        f: impl Fn(&S, &ConnectionRequest) -> bool + 'static,
    ) -> Self {
        self.validator = Some(Rc::new(f));
        self
    }

    /// Supplies a predicate deciding whether `node` may be reparented into `candidate_parent`
    /// (`Some(group_id)` or `None` for root). Drives both the live drop-target highlight during
    /// drag and eager reparenting + [`NodeGraphChange::Reparent`] on drop.
    pub fn reparent_validator(
        mut self,
        f: impl Fn(&S, &GraphNodeId, Option<&GraphNodeId>) -> bool + 'static,
    ) -> Self {
        self.reparent_validator = Some(Rc::new(f));
        self
    }

    /// Registers a typed change-event callback for drags (`Begin`/`Update`/`Commit`/`Cancel`),
    /// reparenting, connections, deletions, and selection changes.
    pub fn on_change(
        mut self,
        f: impl Fn(&mut S, NodeGraphChange, &mut Tx) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }

    /// Registers a press handler on midpoint edge label pills, making each label pill a focusable
    /// `role("button")` control activatable by click or `Enter`/`Space`. When unset, edge labels
    /// remain display-only and `a11y_hidden`.
    pub fn on_edge_label_press(
        mut self,
        f: impl Fn(&mut S, GraphEdgeId, &mut Tx) + 'static,
    ) -> Self {
        self.on_edge_label_press = Some(Rc::new(f));
        self
    }

    /// Builds the interactive node graph pane at `viewport` dimensions (`[width, height]` in
    /// points, e.g. from `Cx::layout_size`).
    pub fn build(mut self, state: &NodeGraphState, viewport: [f32; 2]) -> El {
        let look = self.look.sanitized();
        let node_view = self.node_view.take();
        let edge_label_view = self.edge_label_view.take();
        self.build_with(
            state,
            viewport,
            move |node, ctx, is_group, drop_target| match node_view.as_deref() {
                Some(render) => render(node, ctx),
                None => default_headless_node_view(node, ctx, is_group, drop_target, look),
            },
            move |edge, ctx| match edge_label_view.as_deref() {
                Some(render) => render(edge, ctx),
                None => default_headless_edge_label(edge, ctx, look),
            },
        )
    }

    /// Builds the interactive node graph pane using borrowed synchronous `node_renderer` and
    /// `edge_label_renderer` closures (used by themed wrappers such as `rune-kit-core` to supply
    /// `&Kit`-styled cards and edge label pills without cloning theme state).
    pub fn build_with(
        mut self,
        state: &NodeGraphState,
        viewport: [f32; 2],
        node_renderer: impl Fn(&GraphNode, NodeRenderCtx, bool, bool) -> El,
        edge_label_renderer: impl Fn(&GraphEdge, EdgeLabelCtx) -> El,
    ) -> El {
        let look = self.look.sanitized();
        let port_view = self.port_view.take();
        self.build_with_ports(
            state,
            viewport,
            node_renderer,
            edge_label_renderer,
            move |port, ctx| match port_view.as_deref() {
                Some(render) => render(port, ctx),
                None => default_port_visual(port, ctx, look),
            },
        )
    }

    /// Like [`Self::build_with`], also supplying a borrowed synchronous `port_renderer` for the
    /// inner decorative visual inside each port handle.
    pub fn build_with_ports(
        self,
        state: &NodeGraphState,
        viewport: [f32; 2],
        node_renderer: impl Fn(&GraphNode, NodeRenderCtx, bool, bool) -> El,
        edge_label_renderer: impl Fn(&GraphEdge, EdgeLabelCtx) -> El,
        port_renderer: impl Fn(&PortSpec, PortRenderCtx) -> El,
    ) -> El {
        let vw = if viewport[0].is_finite() { viewport[0].max(1.0) } else { 1.0 };
        let vh = if viewport[1].is_finite() { viewport[1].max(1.0) } else { 1.0 };
        let viewport = [vw, vh];
        let look = self.look.sanitized();

        let (scale, [ox, oy]) =
            state.measure_viewport(viewport, self.padding, self.min_scale, self.max_scale);
        state.prepare_build(look, self.grid, self.overscan);

        let effective_wheel_mode = self.wheel_mode.unwrap_or_else(|| state.wheel_mode());
        let default_port_shape = self.port_shape;
        let port_style_for = self.port_style_for.as_deref();
        let shared = Rc::new(SharedCtx {
            graph_key: self.key.clone(),
            lens: self.lens,
            wheel_mode: self.wheel_mode,
            validator: self.validator,
            reparent_validator: self.reparent_validator,
            on_change: self.on_change,
            read_only: self.read_only,
            nudge_step: self.nudge_step,
        });

        let visible_world = state.visible_world_rect(viewport, self.overscan);
        let node_count = state.nodes().len();
        let eff_rects = state.compute_effective_rects();

        // Ports are laid out in world units centered on node edges (active dot radius
        // `1.2 * radius`, pointer hit target half-extent `0.5 * hit_size`).
        let default_port_pad = (look.port_radius * 1.2).max(look.port_hit_size * 0.5);
        let has_per_port_styles = port_style_for.is_some() || !state.port_styles.is_empty();

        let mut world_children: Vec<El> = Vec::with_capacity(node_count.min(64));
        for (idx, node) in state.nodes().iter().enumerate() {
            let eff_rect = eff_rects[idx];
            let selected = state.is_node_selected(&node.id);
            let dragging = state.is_node_actively_dragged(&node.id);
            let drop_target = state.phase().drop_target() == Some(&node.id);
            let cull_rect = if node.ports.is_empty() {
                eff_rect
            } else {
                let pad = if has_per_port_styles {
                    let mut max_pad = 0.0_f32;
                    for port in &node.ports {
                        let (_, radius, hit_size) = resolve_port_metrics(
                            state,
                            node,
                            port,
                            port_style_for,
                            default_port_shape,
                            look,
                        );
                        max_pad = max_pad.max(radius * 1.2).max(hit_size * 0.5);
                    }
                    max_pad
                } else {
                    default_port_pad
                };
                [
                    eff_rect[0] - pad,
                    eff_rect[1] - pad,
                    eff_rect[2] + pad * 2.0,
                    eff_rect[3] + pad * 2.0,
                ]
            };
            if !selected && !dragging && !drop_target && !rects_intersect(cull_rect, visible_world) {
                continue;
            }
            let layout_pos = match state.active_drag_delta_for(&node.id) {
                Some(delta) => [eff_rect[0] - delta[0], eff_rect[1] - delta[1]],
                None => [eff_rect[0], eff_rect[1]],
            };
            let depth = ancestor_depth(state.nodes(), &node.id);
            let is_group = state.is_group(&node.id);
            world_children.push(build_node_el(
                state,
                node,
                is_group,
                idx,
                node_count,
                layout_pos,
                [eff_rect[2], eff_rect[3]],
                depth,
                selected,
                dragging,
                drop_target,
                scale,
                &node_renderer,
                default_port_shape,
                port_style_for,
                &port_renderer,
                &shared,
                look,
            ));
        }

        if self.show_edge_labels && scale >= EDGE_LABEL_MIN_SCALE {
            let node_index = state.node_index_map();
            push_edge_labels(
                &mut world_children,
                state,
                &node_index,
                &eff_rects,
                &shared.graph_key,
                visible_world,
                scale,
                self.on_edge_label_press.as_ref(),
                &edge_label_renderer,
                look,
            );
        }

        let grid_layer = canvas_live(state.grid_shape())
            .key([self.key.as_str(), ":grid"].concat())
            .absolute(0.0, 0.0)
            .size(vw, vh)
            .a11y_hidden();

        let edges_layer = canvas_live(state.edges_shape())
            .key([self.key.as_str(), ":edges"].concat())
            .absolute(0.0, 0.0)
            .size(vw, vh)
            .a11y_hidden();

        let world_layer = el()
            .key([self.key.as_str(), ":world"].concat())
            .absolute(ox, oy)
            .size(1.0, 1.0)
            .origin(0.0, 0.0)
            .scale(scale)
            .live_offset(state.camera().pan_live_binding())
            .children(world_children);

        let overlay_layer = canvas_live(state.overlay_shape())
            .key([self.key.as_str(), ":overlay"].concat())
            .absolute(0.0, 0.0)
            .size(vw, vh)
            .paint_order(200)
            .a11y_hidden();

        let cursor = match state.phase() {
            NodeGraphPhase::Panning { moved: true, .. } => Cursor::Grabbing,
            NodeGraphPhase::Connecting { valid: false, target: Some(_), .. } => Cursor::NotAllowed,
            NodeGraphPhase::Connecting { .. }
            | NodeGraphPhase::KeyboardConnecting { .. }
            | NodeGraphPhase::Marquee { .. } => Cursor::Crosshair,
            _ if state.hovered_edge().is_some() => Cursor::Pointer,
            _ => Cursor::Grab,
        };

        let bg_drag = shared.clone();
        let bg_wheel = shared.clone();
        let bg_magnify = shared.clone();
        let bg_key = shared.clone();
        let bg_move = shared.clone();
        let bg_hover = shared.clone();

        el().key(self.key.clone())
            .role("group")
            .role_description("node graph")
            .label(self.label.unwrap_or_else(|| "Node graph".into()))
            .description(format!(
                "{} nodes, {} edges. Drag to pan, Shift+drag to box select, {}, Delete to remove selection.",
                state.nodes().len(),
                state.edges().len(),
                match effective_wheel_mode {
                    WheelMode::Pan => "Ctrl/Cmd+scroll to zoom",
                    WheelMode::Zoom => "Scroll to zoom, Shift/Ctrl/Cmd+scroll to pan",
                }
            ))
            .multiselectable(true)
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .fill(look.pane_fill)
            .clip_soft(0.0)
            .focusable(true)
            .cursor(cursor)
            .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
                let graph = (bg_drag.lens)(s);
                let mods = d.press_mods();
                let event = match d.phase {
                    Phase::Down => {
                        tx.focus(bg_drag.graph_key.clone(), false);
                        let world = graph.screen_to_world([d.start_x, d.start_y]);
                        NodeGraphEvent::BgDown {
                            view: graph.camera().view(),
                            world,
                            marquee: mods.shift,
                            additive: mods.cmd || mods.ctrl,
                        }
                    }
                    Phase::Move => {
                        let world = graph.screen_to_world([d.start_x + d.dx, d.start_y + d.dy]);
                        NodeGraphEvent::BgMove { travel: [d.dx, d.dy], world }
                    }
                    Phase::Up if d.cancelled() => NodeGraphEvent::BgCancel,
                    Phase::Up => NodeGraphEvent::BgUp { clicks: d.clicks },
                };
                let changes = graph.step_interaction(event, tx, true, |_| true);
                bg_drag.emit(s, changes, tx);
            })
            .on_wheel(move |s: &mut S, ev, tx| {
                let graph = (bg_wheel.lens)(s);
                let mode = bg_wheel.wheel_mode.unwrap_or_else(|| graph.camera().wheel_mode());
                let handled = graph.camera_mut().handle_wheel_with_mode(ev, mode, tx);
                if handled {
                    graph.sync_live_shapes();
                }
                handled
            })
            .on_magnify(move |s: &mut S, ev, tx| {
                let graph = (bg_magnify.lens)(s);
                let mode = bg_magnify.wheel_mode.unwrap_or_else(|| graph.camera().wheel_mode());
                let handled = graph.camera_mut().handle_magnify_with_mode(ev, mode, tx);
                if handled {
                    graph.sync_live_shapes();
                }
                handled
            })
            .on_key(move |s: &mut S, ev, tx| bg_key.handle_key(s, None, ev, tx))
            .on_pointer_move_local(move |s: &mut S, ev, tx| {
                if ev.pressing {
                    return;
                }
                let graph = (bg_move.lens)(s);
                if matches!(graph.phase(), NodeGraphPhase::Idle)
                    && graph.update_hover_at_screen([ev.x, ev.y])
                {
                    tx.live_only();
                }
            })
            .on_hover_change(move |s: &mut S, hovered, tx| {
                if !hovered {
                    let graph = (bg_hover.lens)(s);
                    if graph.clear_hover() {
                        tx.live_only();
                    }
                }
            })
            .child(grid_layer)
            .child(edges_layer)
            .child(world_layer)
            .child(overlay_layer)
            .focus_ring(look.focus_ring_width, -2.0, look.focus_ring)
    }
}