//! Interactive [`NodeGraph`] pane builder wiring unbounded pan/zoom, marquee selection, edge
//! hover/click picking, live vector layers, and keyboard shortcuts.

use std::rc::Rc;

use rune::{Cursor, Drag, El, KeyEvent, LiveRegion, Phase, Tx, canvas_live, el, text};

use super::card::{build_node_el, node_el_key};
use super::geometry::{edge_midpoint, lookup_endpoint, rects_intersect};
use super::machine::{
    NodeGraphEvent, NodeGraphKeyAction, NodeGraphPhase, decode_node_graph_key,
};
use super::state::NodeGraphState;
use super::types::{
    COARSE_NUDGE_MULTIPLIER, ConnectionRequest, DEFAULT_NUDGE_STEP, GraphEdgeId, GraphNode,
    GraphNodeId, GridStyle, NodeGraphChange, NodeRenderCtx,
};
use crate::Kit;
use crate::zoom_pan::{DEFAULT_MAX_SCALE, DEFAULT_MIN_SCALE, ZOOM_STEP, ZoomPanKeyAction};

pub(super) type StateLens<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut NodeGraphState>;
pub(super) type ChangeCallback<S> = Rc<dyn Fn(&mut S, NodeGraphChange, &mut Tx)>;
pub(super) type ValidatorFn<S> = Rc<dyn Fn(&S, &ConnectionRequest) -> bool>;
type NodeViewFn = Box<dyn Fn(&GraphNode, NodeRenderCtx, &Kit) -> El>;

/// Minimum scale factor at which midpoint edge label badges are rendered.
const EDGE_LABEL_MIN_SCALE: f32 = 0.45;

/// Interactive, themed, infinite-canvas node graph editor backed by [`NodeGraphState`].
///
/// Reuses [`ZoomPan`](crate::ZoomPan) in unbounded mode for live panning, cursor-anchored wheel /
/// pinch zooming, and fit-to-graph; paints repeating dot/line grids, cubic Bézier / straight /
/// orthogonal edges, live draft connection wires, and marquee selection boxes via
/// [`LiveShape`](rune::LiveShape) layers; supports multi-node dragging with `Begin` / `Update` /
/// `Commit` / `Cancel` change phases, typed port wiring with validation and cycle detection,
/// arbitrary custom node elements, viewport culling, and full keyboard accessibility.
///
/// ```
/// # use rune_kit_core::{GraphNode, Kit, NodeGraph, NodeGraphState, PortSpec};
/// # struct App { graph: NodeGraphState }
/// # let mut graph = NodeGraphState::new();
/// # graph.add_node(GraphNode::new("a", "Input", [40.0, 80.0]).port(PortSpec::output("out", "Out")));
/// # let app = App { graph };
/// # let kit = Kit::neutral(true);
/// # let _el =
/// NodeGraph::new(|s: &mut App| &mut s.graph)
///     .label("Workflow editor")
///     .build(&app.graph, [800.0, 500.0], &kit)
/// # ;
/// ```
pub struct NodeGraph<S> {
    lens: StateLens<S>,
    key: String,
    label: Option<String>,
    grid: GridStyle,
    min_scale: f32,
    max_scale: f32,
    padding: f32,
    overscan: f32,
    read_only: bool,
    show_edge_labels: bool,
    nudge_step: f32,
    node_view: Option<NodeViewFn>,
    validator: Option<ValidatorFn<S>>,
    on_change: Option<ChangeCallback<S>>,
}

pub(super) struct SharedCtx<S: 'static> {
    pub graph_key: String,
    pub lens: StateLens<S>,
    pub validator: Option<ValidatorFn<S>>,
    pub on_change: Option<ChangeCallback<S>>,
    pub read_only: bool,
    pub nudge_step: f32,
}

impl<S: 'static> SharedCtx<S> {
    pub(super) fn validate_extra(&self, state: &S, req: &ConnectionRequest) -> bool {
        self.validator.as_ref().is_none_or(|f| f(state, req))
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
                let base = graph.snap_grid().unwrap_or(self.nudge_step);
                let step = if coarse { base * COARSE_NUDGE_MULTIPLIER } else { base };
                if let Some(change) = graph.nudge_selection([dx as f32 * step, dy as f32 * step]) {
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
    /// Creates a node graph bound to the app's [`NodeGraphState`] through `lens`.
    pub fn new(
        lens: impl for<'a> Fn(&'a mut S) -> &'a mut NodeGraphState + 'static,
    ) -> Self {
        Self {
            lens: Rc::new(lens),
            key: "node-graph".into(),
            label: None,
            grid: GridStyle::default(),
            min_scale: DEFAULT_MIN_SCALE,
            max_scale: DEFAULT_MAX_SCALE,
            padding: 32.0,
            overscan: 120.0,
            read_only: false,
            show_edge_labels: true,
            nudge_step: DEFAULT_NUDGE_STEP,
            node_view: None,
            validator: None,
            on_change: None,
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

    /// Background grid style (`Dots`, `Lines`, or `None`).
    pub fn grid(mut self, grid: GridStyle) -> Self {
        self.grid = grid;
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

    /// Supplies a custom Rune element renderer for each visible node body. Interactive controls
    /// inside the returned element receive their own presses and drags; port handles are still
    /// anchored and wired automatically around the node.
    pub fn node_view(
        mut self,
        render: impl Fn(&GraphNode, NodeRenderCtx, &Kit) -> El + 'static,
    ) -> Self {
        self.node_view = Some(Box::new(render));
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

    /// Registers a typed change-event callback for drags (`Begin`/`Update`/`Commit`/`Cancel`),
    /// connections, deletions, and selection changes.
    pub fn on_change(
        mut self,
        f: impl Fn(&mut S, NodeGraphChange, &mut Tx) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }

    /// Builds the interactive node graph pane at `viewport` dimensions (`[width, height]` in
    /// points, e.g. from `Cx::layout_size`).
    pub fn build(self, state: &NodeGraphState, viewport: [f32; 2], k: &Kit) -> El {
        let vw = if viewport[0].is_finite() { viewport[0].max(1.0) } else { 1.0 };
        let vh = if viewport[1].is_finite() { viewport[1].max(1.0) } else { 1.0 };
        let viewport = [vw, vh];

        let (scale, [ox, oy]) =
            state.measure_viewport(viewport, self.padding, self.min_scale, self.max_scale);
        state.prepare_build(k, self.grid, self.overscan);

        let shared = Rc::new(SharedCtx {
            graph_key: self.key.clone(),
            lens: self.lens,
            validator: self.validator,
            on_change: self.on_change,
            read_only: self.read_only,
            nudge_step: self.nudge_step,
        });

        let visible_world = state.visible_world_rect(viewport, self.overscan);
        let node_count = state.nodes().len();

        let mut world_children: Vec<El> = Vec::with_capacity(node_count.min(64));
        for (idx, node) in state.nodes().iter().enumerate() {
            let Some(world_pos) = state.world_position(&node.id) else {
                continue;
            };
            let eff_pos = state.effective_world_position(&node.id).unwrap_or(world_pos);
            let rect = [eff_pos[0], eff_pos[1], node.size[0], node.size[1]];
            let selected = state.is_node_selected(&node.id);
            let dragging = state.is_node_actively_dragged(&node.id);
            if !selected && !dragging && !rects_intersect(rect, visible_world) {
                continue;
            }
            world_children.push(build_node_el(
                state,
                node,
                idx,
                node_count,
                world_pos,
                selected,
                dragging,
                scale,
                self.node_view.as_deref(),
                &shared,
                k,
            ));
        }

        if self.show_edge_labels && scale >= EDGE_LABEL_MIN_SCALE {
            push_edge_labels(&mut world_children, state, &shared.graph_key, visible_world, k);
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

        let pane = el()
            .key(self.key.clone())
            .role("group")
            .role_description("node graph")
            .label(self.label.unwrap_or_else(|| "Node graph".into()))
            .description(format!(
                "{} nodes, {} edges. Drag to pan, Shift+drag to box select, Ctrl/Cmd+scroll to zoom, Delete to remove selection.",
                state.nodes().len(),
                state.edges().len()
            ))
            .multiselectable(true)
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .fill(k.c.bg_base)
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
                let handled = graph.camera_mut().handle_wheel(ev, tx);
                if handled {
                    graph.sync_live_shapes();
                }
                handled
            })
            .on_magnify(move |s: &mut S, ev, tx| {
                let graph = (bg_magnify.lens)(s);
                let handled = graph.camera_mut().handle_magnify(ev, tx);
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
            .child(overlay_layer);

        k.focus_ring(pane, 2.0, -2.0)
    }
}

fn push_edge_labels(
    out: &mut Vec<El>,
    state: &NodeGraphState,
    graph_key: &str,
    visible_world: [f32; 4],
    k: &Kit,
) {
    for edge in state.edges() {
        let Some(label) = &edge.label else {
            continue;
        };
        let Some((_, fp)) = lookup_endpoint(state.nodes(), &edge.from) else {
            continue;
        };
        let Some((_, tp)) = lookup_endpoint(state.nodes(), &edge.to) else {
            continue;
        };
        let Some(from_w) = state.port_world_position(&edge.from) else {
            continue;
        };
        let Some(to_w) = state.port_world_position(&edge.to) else {
            continue;
        };
        let mid = edge_midpoint(edge.style, from_w, fp.side, to_w, tp.side);
        if !rects_intersect([mid[0] - 60.0, mid[1] - 14.0, 120.0, 28.0], visible_world) {
            continue;
        }
        let selected = state.is_edge_selected(&edge.id);
        let char_count = if label.is_ascii() { label.len() } else { label.chars().count() };
        let pill_w = ((char_count as f32) * 6.5 + 14.0).clamp(32.0, 160.0);
        let pill_h = 20.0;
        let border_c = if selected { k.c.border_focus } else { k.c.border_base };
        let text_c = if selected { k.c.text_base } else { k.c.text_muted };
        out.push(
            el()
                .key(edge_label_el_key(graph_key, &edge.id))
                .absolute(mid[0] - pill_w * 0.5, mid[1] - pill_h * 0.5)
                .size(pill_w, pill_h)
                .center()
                .px(6.0)
                .radius(k.radius.sm)
                .fill(k.c.layer_02)
                .border(1.0, border_c)
                .paint_order(1)
                .a11y_hidden()
                .child(
                    text(label.clone())
                        .font(k.ty.small)
                        .color(text_c)
                        .nowrap()
                        .truncate()
                        .unselectable(),
                ),
        );
    }
}

fn edge_label_el_key(graph_key: &str, edge_id: &GraphEdgeId) -> String {
    format!("{graph_key}:edge-label:{edge_id}")
}
