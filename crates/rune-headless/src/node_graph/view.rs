//! Non-generic [`ErasedNodeGraph`] pane builder wiring unbounded pan/zoom, marquee selection,
//! edge hover/click picking, live vector layers, and keyboard shortcuts; the generic
//! [`NodeGraph<S>`] façade lives in `facade`.

use std::rc::Rc;

use rune::{
    BoolHandler, Cursor, DragHandler, El, KeyHandler, MagnifyHandler, Phase, PointerHandler,
    StateAccess, StateRef, Tx, WheelHandler, canvas_live, el,
};

use super::edges::{
    EDGE_LABEL_MIN_SCALE, EdgeLabelCtx, default_headless_edge_label, push_edge_overlays,
};
use super::geometry::{ancestor_depth, rects_intersect};
use super::labels::{NodeGraphLabel, NodeGraphLabelsFn, resolve_label};
use super::look::{NodeGraphLook, PortRenderCtx, PortShape, PortStyle};
use super::machine::{NodeGraphEvent, NodeGraphPhase};
use super::navigation::{ArrowKeys, KeyTarget};
use super::ports::{
    build_node_el, default_headless_node_view, default_port_visual, resolve_port_metrics,
};
use super::state::NodeGraphState;
use super::types::{
    ConnectionRequest, DEFAULT_NUDGE_STEP, GraphEdge, GraphEdgeId, GraphNode, GraphNodeId,
    GridStyle, MarqueeAction, NodeGraphChange, NodeRenderCtx, PortSpec,
};
use crate::Lens;
use crate::zoom_pan::{DEFAULT_MAX_SCALE, DEFAULT_MIN_SCALE, WheelMode};

mod facade;

pub use facade::{HeadlessNodeGraph, NodeGraph};

/// Type-erased change-event callback for [`ErasedNodeGraph`].
pub type NodeGraphChangeHandler = Rc<dyn Fn(StateAccess<'_>, NodeGraphChange, &mut Tx)>;
/// Type-erased connection validation predicate for [`ErasedNodeGraph`].
pub type NodeGraphConnectionValidator = Rc<dyn Fn(StateRef<'_>, &ConnectionRequest) -> bool>;
/// Type-erased reparent validation predicate for [`ErasedNodeGraph`].
pub type NodeGraphReparentValidator =
    Rc<dyn Fn(StateRef<'_>, &GraphNodeId, Option<&GraphNodeId>) -> bool>;
/// Type-erased midpoint edge-label press callback for [`ErasedNodeGraph`].
pub type NodeGraphEdgeLabelPressHandler = Rc<dyn Fn(StateAccess<'_>, GraphEdgeId, &mut Tx)>;
/// Type-erased node activation callback for [`ErasedNodeGraph`].
pub type NodeGraphNodeActivateHandler = Rc<dyn Fn(StateAccess<'_>, GraphNodeId, &mut Tx)>;
type NodeViewFn = Box<dyn Fn(&GraphNode, NodeRenderCtx) -> El>;
type EdgeLabelViewFn = Box<dyn Fn(&GraphEdge, EdgeLabelCtx) -> El>;
pub(super) type PortStyleFn = Rc<dyn Fn(&GraphNode, &PortSpec) -> PortStyle>;
type PortViewFn = Box<dyn Fn(&PortSpec, PortRenderCtx) -> El>;

/// Non-generic, type-erased companion to [`NodeGraph<S>`] driven by [`Lens<NodeGraphState>`],
/// [`StateRef`], and [`StateAccess`], allowing component libraries to assemble interactive node
/// graphs without threading `<S: 'static>` through public signatures.
pub struct ErasedNodeGraph {
    lens: Lens<NodeGraphState>,
    key: String,
    label: Option<String>,
    labels: Option<NodeGraphLabelsFn>,
    grid: GridStyle,
    look: NodeGraphLook,
    port_shape: PortShape,
    min_scale: f32,
    max_scale: f32,
    padding: f32,
    overscan: f32,
    read_only: bool,
    show_ports: bool,
    show_edge_labels: bool,
    follow_focus: bool,
    arrow_keys: ArrowKeys,
    focusable_edges: bool,
    nudge_step: f32,
    wheel_mode: Option<WheelMode>,
    marquee_action: MarqueeAction,
    node_view: Option<NodeViewFn>,
    edge_label_view: Option<EdgeLabelViewFn>,
    port_style_for: Option<PortStyleFn>,
    port_view: Option<PortViewFn>,
    validator: Option<NodeGraphConnectionValidator>,
    reparent_validator: Option<NodeGraphReparentValidator>,
    on_change: Option<NodeGraphChangeHandler>,
    on_edge_label_press: Option<NodeGraphEdgeLabelPressHandler>,
    on_node_activate: Option<NodeGraphNodeActivateHandler>,
}

pub(super) struct SharedCtx {
    pub graph_key: String,
    pub lens: Lens<NodeGraphState>,
    pub labels: Option<NodeGraphLabelsFn>,
    pub wheel_mode: Option<WheelMode>,
    pub marquee_action: MarqueeAction,
    pub validator: Option<NodeGraphConnectionValidator>,
    pub reparent_validator: Option<NodeGraphReparentValidator>,
    pub on_change: Option<NodeGraphChangeHandler>,
    pub on_node_activate: Option<NodeGraphNodeActivateHandler>,
    pub read_only: bool,
    pub show_ports: bool,
    pub follow_focus: bool,
    pub arrow_keys: ArrowKeys,
    pub nudge_step: f32,
}

impl SharedCtx {
    pub(super) fn label_text(&self, label: NodeGraphLabel<'_>) -> String {
        resolve_label(self.labels.as_ref(), label)
    }

    pub(super) fn validate_extra(&self, state: StateRef<'_>, req: &ConnectionRequest) -> bool {
        self.validator.as_ref().is_none_or(|f| f(state, req))
    }

    pub(super) fn validate_reparent(
        &self,
        state: StateRef<'_>,
        node: &GraphNodeId,
        candidate_parent: Option<&GraphNodeId>,
    ) -> bool {
        self.reparent_validator
            .as_ref()
            .is_none_or(|f| f(state, node, candidate_parent))
    }

    pub(super) fn emit(
        &self,
        state: &mut StateAccess<'_>,
        changes: Vec<NodeGraphChange>,
        tx: &mut Tx,
    ) {
        if let Some(cb) = &self.on_change {
            for change in changes {
                cb(state.reborrow(), change, tx);
            }
        }
    }
}

impl ErasedNodeGraph {
    /// Creates a type-erased headless node graph routing mutations through `lens`.
    pub fn new(lens: Lens<NodeGraphState>) -> Self {
        Self {
            lens,
            key: "node-graph".into(),
            label: None,
            labels: None,
            grid: GridStyle::default(),
            look: NodeGraphLook::default(),
            port_shape: PortShape::Circle,
            min_scale: DEFAULT_MIN_SCALE,
            max_scale: DEFAULT_MAX_SCALE,
            padding: 32.0,
            overscan: 120.0,
            read_only: false,
            show_ports: true,
            show_edge_labels: true,
            follow_focus: true,
            arrow_keys: ArrowKeys::Nudge,
            focusable_edges: false,
            nudge_step: DEFAULT_NUDGE_STEP,
            wheel_mode: None,
            marquee_action: MarqueeAction::Select,
            node_view: None,
            edge_label_view: None,
            port_style_for: None,
            port_view: None,
            validator: None,
            reparent_validator: None,
            on_change: None,
            on_edge_label_press: None,
            on_node_activate: None,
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

    /// Overrides built-in accessible labels, descriptions, and live-region announcements
    /// (`None` or blank falls back to English).
    pub fn labels(mut self, f: impl Fn(NodeGraphLabel<'_>) -> Option<String> + 'static) -> Self {
        self.labels = Some(Rc::new(f));
        self
    }

    /// Installs a pre-wrapped optional label-override closure.
    pub fn labels_rc(mut self, labels: Option<NodeGraphLabelsFn>) -> Self {
        self.labels = labels;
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
        self.port_style_for = Some(Rc::new(f));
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

    /// Shows or hides port handles (default `true`); when `false`, edge markers trim at radius `0.0`.
    pub fn show_ports(mut self, show: bool) -> Self { self.show_ports = show; self }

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

    /// Sets whether a `Shift`+drag marquee selects nodes ([`MarqueeAction::Select`], default) or
    /// zooms into the dragged rectangle ([`MarqueeAction::Zoom`]).
    pub fn marquee_action(mut self, action: MarqueeAction) -> Self {
        self.marquee_action = action;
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

    /// Installs a pre-erased connection validation predicate evaluated after built-in port
    /// direction, data type, duplicate, capacity, and cycle checks pass.
    pub fn connection_validator_handler(mut self, f: NodeGraphConnectionValidator) -> Self {
        self.validator = Some(f);
        self
    }

    /// Installs a pre-erased predicate deciding whether `node` may be reparented into
    /// `candidate_parent` (`Some(group_id)` or `None` for root). Drives both the live drop-target
    /// highlight during drag and eager reparenting + [`NodeGraphChange::Reparent`] on drop.
    pub fn reparent_validator_handler(mut self, f: NodeGraphReparentValidator) -> Self {
        self.reparent_validator = Some(f);
        self
    }

    /// Installs a pre-erased change-event handler for drags (`Begin`/`Update`/`Commit`/`Cancel`),
    /// reparenting, connections, deletions, and selection changes.
    pub fn on_change_handler(mut self, f: NodeGraphChangeHandler) -> Self {
        self.on_change = Some(f);
        self
    }

    /// Controls whether keyboard focus moving onto an off-screen node pans the camera by the
    /// minimum delta needed to reveal it without changing zoom (default `true`).
    pub fn follow_focus(mut self, follow: bool) -> Self {
        self.follow_focus = follow;
        self
    }

    /// Configures whether plain arrow keys nudge selected nodes ([`ArrowKeys::Nudge`], default)
    /// or move keyboard focus spatially to the nearest node in that direction
    /// ([`ArrowKeys::Focus`], with `Alt`/`Option` + arrow keys nudging).
    pub fn arrow_keys(mut self, policy: ArrowKeys) -> Self {
        self.arrow_keys = policy;
        self
    }

    /// Opts selectable edges into keyboard focus stops (`role("button")`) at their midpoints so
    /// connections can be reached, selected (`Enter`/`Space`), and deleted (`Delete`/`Backspace`)
    /// without a pointer (default `false`).
    pub fn focusable_edges(mut self, focusable: bool) -> Self {
        self.focusable_edges = focusable;
        self
    }

    /// Installs a pre-erased activation handler fired when pressing `Enter` on a focused node or
    /// double-clicking a node body (without dragging, and never on ports or edge labels).
    pub fn on_node_activate_handler(mut self, f: NodeGraphNodeActivateHandler) -> Self {
        self.on_node_activate = Some(f);
        self
    }

    /// Installs a pre-erased press handler on midpoint edge label pills, making each label pill a
    /// focusable `role("button")` control activatable by click or `Enter`/`Space`. When unset,
    /// edge labels remain display-only and `a11y_hidden` unless [`Self::focusable_edges`] is enabled.
    pub fn on_edge_label_press_handler(mut self, f: NodeGraphEdgeLabelPressHandler) -> Self {
        self.on_edge_label_press = Some(f);
        self
    }

    /// Builds the interactive node graph pane at `viewport` dimensions (`[width, height]` in
    /// points, e.g. from `Cx::layout_size`).
    pub fn build(mut self, state: &NodeGraphState, viewport: [f32; 2]) -> El {
        let look = self.look.sanitized();
        let node_view = self.node_view.take();
        let edge_label_view = self.edge_label_view.take();
        self.build_with_inner(
            state,
            viewport,
            &move |node, ctx, is_group, drop_target| match node_view.as_deref() {
                Some(render) => render(node, ctx),
                None => default_headless_node_view(node, ctx, is_group, drop_target, look),
            },
            &move |edge, ctx| match edge_label_view.as_deref() {
                Some(render) => render(edge, ctx),
                None => default_headless_edge_label(edge, ctx, look),
            },
        )
    }

    /// Builds the interactive node graph pane using borrowed synchronous `node_renderer` and
    /// `edge_label_renderer` closures (used by themed wrappers such as `rune-kit-core` to supply
    /// `&Kit`-styled cards and edge label pills without cloning theme state).
    #[inline]
    pub fn build_with(
        self,
        state: &NodeGraphState,
        viewport: [f32; 2],
        node_renderer: impl Fn(&GraphNode, NodeRenderCtx, bool, bool) -> El,
        edge_label_renderer: impl Fn(&GraphEdge, EdgeLabelCtx) -> El,
    ) -> El {
        self.build_with_inner(state, viewport, &node_renderer, &edge_label_renderer)
    }

    #[inline(never)]
    fn build_with_inner(
        mut self,
        state: &NodeGraphState,
        viewport: [f32; 2],
        node_renderer: &dyn Fn(&GraphNode, NodeRenderCtx, bool, bool) -> El,
        edge_label_renderer: &dyn Fn(&GraphEdge, EdgeLabelCtx) -> El,
    ) -> El {
        let look = self.look.sanitized();
        let port_view = self.port_view.take();
        self.build_with_ports_inner(
            state,
            viewport,
            node_renderer,
            edge_label_renderer,
            &move |port, ctx| match port_view.as_deref() {
                Some(render) => render(port, ctx),
                None => default_port_visual(port, ctx, look),
            },
        )
    }

    /// Like [`Self::build_with`], also supplying a borrowed synchronous `port_renderer` for the
    /// inner decorative visual inside each port handle.
    #[inline]
    pub fn build_with_ports(
        self,
        state: &NodeGraphState,
        viewport: [f32; 2],
        node_renderer: impl Fn(&GraphNode, NodeRenderCtx, bool, bool) -> El,
        edge_label_renderer: impl Fn(&GraphEdge, EdgeLabelCtx) -> El,
        port_renderer: impl Fn(&PortSpec, PortRenderCtx) -> El,
    ) -> El {
        self.build_with_ports_inner(
            state,
            viewport,
            &node_renderer,
            &edge_label_renderer,
            &port_renderer,
        )
    }

    #[inline(never)]
    fn build_with_ports_inner(
        self,
        state: &NodeGraphState,
        viewport: [f32; 2],
        node_renderer: &dyn Fn(&GraphNode, NodeRenderCtx, bool, bool) -> El,
        edge_label_renderer: &dyn Fn(&GraphEdge, EdgeLabelCtx) -> El,
        port_renderer: &dyn Fn(&PortSpec, PortRenderCtx) -> El,
    ) -> El {
        let vw = if viewport[0].is_finite() { viewport[0].max(1.0) } else { 1.0 };
        let vh = if viewport[1].is_finite() { viewport[1].max(1.0) } else { 1.0 };
        let viewport = [vw, vh];
        let look = self.look.sanitized();

        let (scale, [ox, oy]) =
            state.measure_viewport(viewport, self.padding, self.min_scale, self.max_scale);
        state.set_cached_port_style_for(self.port_style_for.clone());
        state.set_cached_show_ports(self.show_ports);
        state.prepare_build(look, self.grid, self.overscan);

        let effective_wheel_mode = self.wheel_mode.unwrap_or_else(|| state.wheel_mode());
        let default_port_shape = self.port_shape;
        let port_style_for = self.port_style_for.as_deref();
        let shared = Rc::new(SharedCtx {
            graph_key: self.key.clone(),
            lens: self.lens,
            labels: self.labels,
            wheel_mode: self.wheel_mode,
            marquee_action: self.marquee_action,
            validator: self.validator,
            reparent_validator: self.reparent_validator,
            on_change: self.on_change,
            on_node_activate: self.on_node_activate,
            read_only: self.read_only,
            show_ports: self.show_ports,
            follow_focus: self.follow_focus,
            arrow_keys: self.arrow_keys,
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
            let cull_rect = if !self.show_ports || node.ports.is_empty() {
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
            let focused = rune::runtime::focus_target_key_matches(|k| {
                k.strip_prefix(shared.graph_key.as_str()).is_some_and(|rest| {
                    rest.strip_prefix(":node:").is_some_and(|nid| nid == node.id.as_str())
                        || rest.strip_prefix(":port:").is_some_and(|port_rest| {
                            port_rest
                                .strip_prefix(node.id.as_str())
                                .is_some_and(|tail| tail.starts_with(':'))
                        })
                })
            });
            if !selected
                && !dragging
                && !drop_target
                && !focused
                && !rects_intersect(cull_rect, visible_world)
            {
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
                node_renderer,
                default_port_shape,
                port_style_for,
                port_renderer,
                &shared,
                look,
            ));
        }

        let show_labels = self.show_edge_labels && scale >= EDGE_LABEL_MIN_SCALE;
        if show_labels || self.focusable_edges {
            let node_index = state.node_index_map();
            push_edge_overlays(
                &mut world_children,
                state,
                &node_index,
                &eff_rects,
                visible_world,
                scale,
                show_labels,
                self.focusable_edges,
                self.on_edge_label_press.as_ref(),
                edge_label_renderer,
                &shared,
                look,
            );
        }

        let grid_layer = canvas_live(state.grid_shape())
            .key([self.key.as_str(), ":grid"].concat())
            .absolute(0.0, 0.0)
            .unmirrored()
            .size(vw, vh)
            .a11y_hidden();

        let edges_layer = canvas_live(state.edges_shape())
            .key([self.key.as_str(), ":edges"].concat())
            .absolute(0.0, 0.0)
            .unmirrored()
            .size(vw, vh)
            .a11y_hidden();

        let world_layer = el()
            .key([self.key.as_str(), ":world"].concat())
            .absolute(ox, oy)
            .unmirrored()
            .size(1.0, 1.0)
            .origin(0.0, 0.0)
            .scale(scale)
            .live_offset(state.camera().pan_live_binding())
            .instant_changes()
            .children(world_children);

        let overlay_layer = canvas_live(state.overlay_shape())
            .key([self.key.as_str(), ":overlay"].concat())
            .absolute(0.0, 0.0)
            .unmirrored()
            .size(vw, vh)
            .paint_order(200)
            .a11y_hidden();

        let cursor = match state.phase() {
            NodeGraphPhase::Panning { moved: true, .. } => Cursor::Grabbing,
            NodeGraphPhase::Connecting { valid: false, target: Some(_), .. } => Cursor::NotAllowed,
            NodeGraphPhase::Connecting { .. }
            | NodeGraphPhase::KeyboardConnecting { .. }
            | NodeGraphPhase::Marquee { .. } => Cursor::Crosshair,
            _ if state.box_zoom_mode() => Cursor::Crosshair,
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
            .role_description(shared.label_text(NodeGraphLabel::CanvasRole))
            .label(self.label.unwrap_or_else(|| shared.label_text(NodeGraphLabel::Canvas)))
            .description(shared.label_text(NodeGraphLabel::CanvasDescription {
                nodes: state.nodes().len(),
                edges: state.edges().len(),
                marquee_action: self.marquee_action,
                wheel_mode: effective_wheel_mode,
                read_only: shared.read_only,
            }))
            .multiselectable(true)
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .fill(look.pane_fill)
            .clip_soft(0.0)
            .focusable(true)
            .cursor(cursor)
            .on_drag_handler(DragHandler::from_erased(move |mut s, d, tx| {
                let changes = {
                    let graph = (bg_drag.lens)(s.reborrow());
                    let mods = d.press_mods();
                    let event = match d.phase {
                        Phase::Down => {
                            tx.focus(bg_drag.graph_key.clone(), false);
                            let world = graph.screen_to_world([d.start_x, d.start_y]);
                            let box_zoom = graph.box_zoom_mode();
                            let marquee = box_zoom || mods.shift;
                            graph.active_marquee_action = if box_zoom {
                                MarqueeAction::Zoom
                            } else if marquee {
                                bg_drag.marquee_action
                            } else {
                                MarqueeAction::Select
                            };
                            NodeGraphEvent::BgDown {
                                view: graph.camera().view(),
                                world,
                                marquee,
                                additive: mods.cmd || mods.ctrl,
                            }
                        }
                        Phase::Move => {
                            let world =
                                graph.screen_to_world([d.start_x + d.dx, d.start_y + d.dy]);
                            NodeGraphEvent::BgMove {
                                travel: [d.dx, d.dy],
                                world,
                            }
                        }
                        Phase::Up if d.cancelled() => NodeGraphEvent::BgCancel,
                        Phase::Up => NodeGraphEvent::BgUp { clicks: d.clicks },
                    };
                    graph.step_interaction(event, tx, true, |_| true)
                };
                bg_drag.emit(&mut s, changes, tx);
            }))
            .on_wheel_handler(WheelHandler::from_erased(move |s, ev, tx| {
                let graph = (bg_wheel.lens)(s);
                let mode = bg_wheel
                    .wheel_mode
                    .unwrap_or_else(|| graph.camera().wheel_mode());
                let handled = graph.camera_mut().handle_wheel_with_mode(ev, mode, tx);
                if handled {
                    graph.sync_live_shapes();
                }
                handled
            }))
            .on_magnify_handler(MagnifyHandler::from_erased(move |s, ev, tx| {
                let graph = (bg_magnify.lens)(s);
                let mode = bg_magnify
                    .wheel_mode
                    .unwrap_or_else(|| graph.camera().wheel_mode());
                let handled = graph.camera_mut().handle_magnify_with_mode(ev, mode, tx);
                if handled {
                    graph.sync_live_shapes();
                }
                handled
            }))
            .on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
                bg_key.handle_key(&mut s, KeyTarget::Canvas, ev, tx)
            }))
            .on_pointer_move_local_handler(PointerHandler::from_erased(move |s, ev, tx| {
                if ev.pressing {
                    return;
                }
                let graph = (bg_move.lens)(s);
                if matches!(graph.phase(), NodeGraphPhase::Idle)
                    && graph.update_hover_at_screen([ev.x, ev.y])
                {
                    tx.live_only();
                }
            }))
            .on_hover_change_handler(BoolHandler::from_erased(move |s, hovered, tx| {
                if !hovered {
                    let graph = (bg_hover.lens)(s);
                    if graph.clear_hover() {
                        tx.live_only();
                    }
                }
            }))
            .child(grid_layer)
            .child(edges_layer)
            .child(world_layer)
            .child(overlay_layer)
            .focus_ring(look.focus_ring_width, -2.0, look.focus_ring)
    }
}