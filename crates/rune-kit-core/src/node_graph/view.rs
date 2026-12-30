//! Thin [`Kit`]-themed [`NodeGraph`] wrapper delegating all behavior, layout, culling, gestures,
//! keyboard handling, ARIA, and [`LiveShape`](rune::LiveShape) layers to
//! [`rune_headless::node_graph::NodeGraph`].

use rune::{El, Tx};
use rune_headless::node_graph::{
    ArrowKeys, ConnectionRequest, GraphEdgeId, GraphNode, GraphNodeId, GridStyle,
    HeadlessNodeGraph, MarqueeAction, NodeGraphChange, NodeGraphLabel, NodeGraphLabelsFn,
    NodeGraphLook, NodeGraphState, NodeRenderCtx,
    PortRenderCtx, PortShape, PortSpec, PortStyle,
};

use super::cards::{
    default_group_card, default_node_card, look_from_kit, themed_edge_label_pill,
};
use crate::Kit;
use crate::zoom_pan::WheelMode;

type NodeViewFn = Box<dyn Fn(&GraphNode, NodeRenderCtx, &Kit) -> El>;
type PortViewFn = Box<dyn Fn(&PortSpec, PortRenderCtx, &Kit) -> El>;
type LookTweakFn = Box<dyn Fn(&mut NodeGraphLook)>;

/// Interactive, themed, infinite-canvas node graph editor backed by [`NodeGraphState`].
///
/// Derives default colours and geometry from [`Kit`] via [`look_from_kit`] while allowing
/// per-graph overrides via [`.look`](Self::look), [`.with_look`](Self::with_look),
/// [`.edge_width`](Self::edge_width), [`.port_radius`](Self::port_radius), and
/// [`.port_hit_size`](Self::port_hit_size). All interaction, layout, culling, keyboard handling,
/// accessibility, and [`LiveShape`](rune::LiveShape) rendering delegate directly to
/// [`HeadlessNodeGraph`].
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
    inner: HeadlessNodeGraph<S>,
    base_look: Option<NodeGraphLook>,
    look_tweaks: Vec<LookTweakFn>,
    node_view: Option<NodeViewFn>,
    port_view: Option<PortViewFn>,
}

impl<S: 'static> NodeGraph<S> {
    /// Creates a themed node graph bound to the app's [`NodeGraphState`] through `lens`.
    pub fn new(
        lens: impl for<'a> Fn(&'a mut S) -> &'a mut NodeGraphState + 'static,
    ) -> Self {
        Self {
            inner: HeadlessNodeGraph::new(lens),
            base_look: None,
            look_tweaks: Vec::new(),
            node_view: None,
            port_view: None,
        }
    }

    /// Unique element key prefix for this graph instance (default `"node-graph"`).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.inner = self.inner.key(key);
        self
    }

    /// Accessible name for the node graph canvas region.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.inner = self.inner.label(label);
        self
    }

    /// Overrides built-in accessible labels, descriptions, and live-region announcements
    /// (`None` or blank falls back to English).
    pub fn labels(mut self, f: impl Fn(NodeGraphLabel<'_>) -> Option<String> + 'static) -> Self {
        self.inner = self.inner.labels(f);
        self
    }

    /// Installs a pre-wrapped optional label-override closure.
    pub fn labels_rc(mut self, labels: Option<NodeGraphLabelsFn>) -> Self {
        self.inner = self.inner.labels_rc(labels);
        self
    }

    /// Background grid style (`Dots`, `Lines`, `DotsXy`, `LinesXy`, or `None`).
    pub fn grid(mut self, grid: GridStyle) -> Self {
        self.inner = self.inner.grid(grid);
        self
    }

    /// Replaces the [`Kit`]-derived [`NodeGraphLook`] with an explicit look.
    pub fn look(mut self, look: NodeGraphLook) -> Self {
        self.base_look = Some(look);
        self.look_tweaks.clear();
        self
    }

    /// Mutates the resolved [`NodeGraphLook`] after [`look_from_kit`] runs during [`Self::build`].
    pub fn with_look(mut self, f: impl Fn(&mut NodeGraphLook) + 'static) -> Self {
        self.look_tweaks.push(Box::new(f));
        self
    }

    /// Sets the resting edge stroke width in logical points at `1.0` zoom scale.
    pub fn edge_width(mut self, width: f32) -> Self {
        if width.is_finite() && width > 0.0 {
            self.look_tweaks.push(Box::new(move |look| look.edge_width = width));
        }
        self
    }

    /// Sets the visual radius of connection port handles in world points.
    pub fn port_radius(mut self, radius: f32) -> Self {
        if radius.is_finite() && radius > 0.0 {
            self.look_tweaks.push(Box::new(move |look| look.port_radius = radius));
        }
        self
    }

    /// Sets the pointer hit target diameter of connection port handles in world points.
    pub fn port_hit_size(mut self, size: f32) -> Self {
        if size.is_finite() && size > 0.0 {
            self.look_tweaks.push(Box::new(move |look| look.port_hit_size = size));
        }
        self
    }

    /// Sets the default built-in shape painted for connection port handles.
    pub fn port_shape(mut self, shape: PortShape) -> Self {
        self.inner = self.inner.port_shape(shape);
        self
    }

    /// Supplies a per-port [`PortStyle`] resolver evaluated after state overrides and before
    /// [`NodeGraphLook`] defaults.
    pub fn port_style_for(
        mut self,
        f: impl Fn(&GraphNode, &PortSpec) -> PortStyle + 'static,
    ) -> Self {
        self.inner = self.inner.port_style_for(f);
        self
    }

    /// Smallest allowed zoom scale (default `0.25`).
    pub fn min_scale(mut self, scale: f32) -> Self {
        self.inner = self.inner.min_scale(scale);
        self
    }

    /// Largest allowed zoom scale (default `8.0`).
    pub fn max_scale(mut self, scale: f32) -> Self {
        self.inner = self.inner.max_scale(scale);
        self
    }

    /// Padding around fitted bounds when executing `fit_graph` / double-click / `0` (default `32.0`).
    pub fn padding(mut self, points: f32) -> Self {
        self.inner = self.inner.padding(points);
        self
    }

    /// World-space culling margin added around the visible viewport (default `120.0`).
    pub fn overscan(mut self, points: f32) -> Self {
        self.inner = self.inner.overscan(points);
        self
    }

    /// Disables node dragging, connection creation, and deletion while keeping pan, zoom, and
    /// selection active.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.inner = self.inner.read_only(read_only);
        self
    }

    /// Controls whether connection port handles are displayed (default `true`). When `false`,
    /// port elements are omitted and edge marker endpoints trim with radius `0.0` so edges meet
    /// node borders flush.
    pub fn show_ports(mut self, show: bool) -> Self {
        self.inner = self.inner.show_ports(show);
        self
    }

    /// Controls whether midpoint edge label pills are displayed (default `true`).
    pub fn show_edge_labels(mut self, show: bool) -> Self {
        self.inner = self.inner.show_edge_labels(show);
        self
    }

    /// Sets arrow-key nudge step in world points when grid snapping is disabled (default `16.0`).
    pub fn nudge_step(mut self, step: f32) -> Self {
        self.inner = self.inner.nudge_step(step);
        self
    }

    /// Sets how a plain mouse wheel behaves on this graph (default defers to
    /// [`NodeGraphState::wheel_mode`], which defaults to [`WheelMode::Pan`]).
    pub fn wheel_mode(mut self, mode: WheelMode) -> Self {
        self.inner = self.inner.wheel_mode(mode);
        self
    }

    /// Sets whether a `Shift`+drag marquee selects nodes ([`MarqueeAction::Select`], default) or
    /// zooms into the dragged rectangle ([`MarqueeAction::Zoom`]).
    pub fn marquee_action(mut self, action: MarqueeAction) -> Self {
        self.inner = self.inner.marquee_action(action);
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

    /// Supplies a custom [`Kit`]-aware Rune element renderer for the inner decorative visual
    /// inside each port handle (automatically marked `a11y_hidden`), preserving hit target, ARIA
    /// semantics, and drag/keyboard connection wiring.
    pub fn port_view(
        mut self,
        render: impl Fn(&PortSpec, PortRenderCtx, &Kit) -> El + 'static,
    ) -> Self {
        self.port_view = Some(Box::new(render));
        self
    }

    /// Supplies an additional application-level connection validation predicate evaluated after
    /// built-in port direction, data type, duplicate, capacity, and cycle checks pass.
    pub fn connection_validator(
        mut self,
        f: impl Fn(&S, &ConnectionRequest) -> bool + 'static,
    ) -> Self {
        self.inner = self.inner.connection_validator(f);
        self
    }

    /// Supplies a predicate deciding whether `node` may be reparented into `candidate_parent`
    /// (`Some(group_id)` or `None` for root). Drives both the live drop-target highlight during
    /// drag and eager reparenting + [`NodeGraphChange::Reparent`] on drop.
    pub fn reparent_validator(
        mut self,
        f: impl Fn(&S, &GraphNodeId, Option<&GraphNodeId>) -> bool + 'static,
    ) -> Self {
        self.inner = self.inner.reparent_validator(f);
        self
    }

    /// Registers a typed change-event callback for drags (`Begin`/`Update`/`Commit`/`Cancel`),
    /// reparenting, connections, deletions, and selection changes.
    pub fn on_change(
        mut self,
        f: impl Fn(&mut S, NodeGraphChange, &mut Tx) + 'static,
    ) -> Self {
        self.inner = self.inner.on_change(f);
        self
    }

    /// Controls whether keyboard focus moving onto an off-screen node pans the camera by the
    /// minimum delta needed to reveal it without changing zoom (default `true`).
    pub fn follow_focus(mut self, follow: bool) -> Self {
        self.inner = self.inner.follow_focus(follow);
        self
    }

    /// Configures whether plain arrow keys nudge selected nodes ([`ArrowKeys::Nudge`], default)
    /// or move keyboard focus spatially to the nearest node in that direction
    /// ([`ArrowKeys::Focus`], with `Alt`/`Option` + arrow keys nudging).
    pub fn arrow_keys(mut self, policy: ArrowKeys) -> Self {
        self.inner = self.inner.arrow_keys(policy);
        self
    }

    /// Opts selectable edges into keyboard focus stops (`role("button")`) at their midpoints so
    /// connections can be reached, selected (`Enter`/`Space`), and deleted (`Delete`/`Backspace`)
    /// without a pointer (default `false`).
    pub fn focusable_edges(mut self, focusable: bool) -> Self {
        self.inner = self.inner.focusable_edges(focusable);
        self
    }

    /// Registers an activation callback fired when pressing `Enter` on a focused node or
    /// double-clicking a node body (without dragging, and never on ports or edge labels).
    pub fn on_node_activate(
        mut self,
        f: impl Fn(&mut S, GraphNodeId, &mut Tx) + 'static,
    ) -> Self {
        self.inner = self.inner.on_node_activate(f);
        self
    }

    /// Registers a press handler on midpoint edge label pills, making each label pill a focusable
    /// `role("button")` control activatable by click or `Enter`/`Space`. When unset, edge labels
    /// remain display-only and `a11y_hidden` unless [`Self::focusable_edges`] is enabled.
    pub fn on_edge_label_press(
        mut self,
        f: impl Fn(&mut S, GraphEdgeId, &mut Tx) + 'static,
    ) -> Self {
        self.inner = self.inner.on_edge_label_press(f);
        self
    }

    /// Builds the interactive node graph pane at `viewport` dimensions (`[width, height]` in
    /// points, e.g. from `Cx::layout_size`).
    pub fn build(self, state: &NodeGraphState, viewport: [f32; 2], k: &Kit) -> El {
        let mut look = self.base_look.unwrap_or_else(|| look_from_kit(k));
        for tweak in &self.look_tweaks {
            tweak(&mut look);
        }
        let custom_view = self.node_view;
        let custom_port_view = self.port_view;
        if let Some(port_render) = custom_port_view {
            self.inner.look(look).build_with_ports(
                state,
                viewport,
                move |node, ctx, is_group, drop_target| match custom_view.as_deref() {
                    Some(render) => render(node, ctx, k),
                    None if is_group => {
                        default_group_card(node, ctx.selected, ctx.dragging, drop_target, k)
                    }
                    None => default_node_card(node, ctx.selected, ctx.dragging, k),
                },
                move |edge, ctx| themed_edge_label_pill(edge, ctx, k),
                move |port, ctx| port_render(port, ctx, k),
            )
        } else {
            self.inner.look(look).build_with(
                state,
                viewport,
                move |node, ctx, is_group, drop_target| match custom_view.as_deref() {
                    Some(render) => render(node, ctx, k),
                    None if is_group => {
                        default_group_card(node, ctx.selected, ctx.dragging, drop_target, k)
                    }
                    None => default_node_card(node, ctx.selected, ctx.dragging, k),
                },
                move |edge, ctx| themed_edge_label_pill(edge, ctx, k),
            )
        }
    }
}