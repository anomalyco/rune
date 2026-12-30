//! Generic [`NodeGraph<S>`] façade over the type-erased [`ErasedNodeGraph`].

use std::marker::PhantomData;
use std::rc::Rc;

use rune::{El, StateAccess, StateRef, Tx};

use super::super::edges::EdgeLabelCtx;
use super::super::labels::{NodeGraphLabel, NodeGraphLabelsFn};
use super::super::look::{NodeGraphLook, PortRenderCtx, PortShape, PortStyle};
use super::super::navigation::ArrowKeys;
use super::super::state::NodeGraphState;
use super::super::types::{
    ConnectionRequest, GraphEdge, GraphEdgeId, GraphNode, GraphNodeId, GridStyle, MarqueeAction,
    NodeGraphChange,
    NodeRenderCtx, PortSpec,
};
use super::ErasedNodeGraph;
use crate::pin_lens;
use crate::popover::delegate_builder_methods;
use crate::zoom_pan::WheelMode;

/// Alias for the design-system-agnostic headless [`NodeGraph`] builder, convenient when importing
/// alongside a themed wrapper such as `rune_kit_core::NodeGraph`.
pub type HeadlessNodeGraph<S> = NodeGraph<S>;

/// Design-system-agnostic, interactive infinite-canvas node graph editor backed by
/// [`NodeGraphState`].
///
/// Thin state-typed wrapper over [`ErasedNodeGraph`]. Reuses [`ZoomPan`](crate::ZoomPan) in
/// unbounded mode for live panning, cursor-anchored wheel / pinch zooming, and fit-to-graph;
/// paints repeating dot/line grids, cubic Bézier / straight / orthogonal edges, live draft
/// connection wires, and marquee selection boxes via [`LiveShape`](rune::LiveShape) layers driven
/// by [`NodeGraphLook`]; supports multi-node dragging with `Begin` / `Update` / `Commit` /
/// `Cancel` change phases, typed port wiring with validation and cycle detection, arbitrary custom
/// node elements, viewport culling, and keyboard accessibility.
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
pub struct NodeGraph<S>(ErasedNodeGraph, PhantomData<fn(&mut S)>);

impl<S: 'static> NodeGraph<S> {
    /// Creates a headless node graph bound to the app's [`NodeGraphState`] through `lens`.
    pub fn new(lens: impl for<'a> Fn(&'a mut S) -> &'a mut NodeGraphState + 'static) -> Self {
        let erased = Rc::new(pin_lens(move |s| lens(s.downcast::<S>())));
        Self(ErasedNodeGraph::new(erased), PhantomData)
    }

    /// Unwraps the underlying type-erased [`ErasedNodeGraph`].
    pub fn into_erased(self) -> ErasedNodeGraph {
        self.0
    }

    delegate_builder_methods!(
        0 => "ErasedNodeGraph";
        ((impl Into<String>): key, label)
        (labels(f: impl Fn(NodeGraphLabel<'_>) -> Option<String> + 'static))
        (labels_rc(labels: Option<NodeGraphLabelsFn>))
        ((f32): edge_width, port_radius, port_hit_size, min_scale, max_scale, padding, overscan, nudge_step)
        ((bool): read_only, show_ports, show_edge_labels, follow_focus, focusable_edges)
        (grid(grid: GridStyle))
        (look(look: NodeGraphLook))
        (with_look(f: impl Fn(&mut NodeGraphLook) + 'static))
        (port_shape(shape: PortShape))
        (port_style_for(f: impl Fn(&GraphNode, &PortSpec) -> PortStyle + 'static))
        (wheel_mode(mode: WheelMode))
        (marquee_action(action: MarqueeAction))
        (arrow_keys(policy: ArrowKeys))
        (node_view(render: impl Fn(&GraphNode, NodeRenderCtx) -> El + 'static))
        (edge_label_view(render: impl Fn(&GraphEdge, EdgeLabelCtx) -> El + 'static))
        (port_view(render: impl Fn(&PortSpec, PortRenderCtx) -> El + 'static))
        (build(state: &NodeGraphState, viewport: [f32; 2]) -> El)
        (build_with(
            state: &NodeGraphState,
            viewport: [f32; 2],
            node_renderer: impl Fn(&GraphNode, NodeRenderCtx, bool, bool) -> El,
            edge_label_renderer: impl Fn(&GraphEdge, EdgeLabelCtx) -> El
        ) -> El)
        (build_with_ports(
            state: &NodeGraphState,
            viewport: [f32; 2],
            node_renderer: impl Fn(&GraphNode, NodeRenderCtx, bool, bool) -> El,
            edge_label_renderer: impl Fn(&GraphEdge, EdgeLabelCtx) -> El,
            port_renderer: impl Fn(&PortSpec, PortRenderCtx) -> El
        ) -> El)
    );

    /// Supplies an additional application-level connection validation predicate evaluated after
    /// built-in port direction, data type, duplicate, capacity, and cycle checks pass.
    pub fn connection_validator(
        mut self,
        f: impl Fn(&S, &ConnectionRequest) -> bool + 'static,
    ) -> Self {
        self.0 = self
            .0
            .connection_validator_handler(Rc::new(move |s: StateRef<'_>, req| {
                f(s.downcast::<S>(), req)
            }));
        self
    }

    /// Supplies a predicate deciding whether `node` may be reparented into `candidate_parent`
    /// (`Some(group_id)` or `None` for root). Drives both the live drop-target highlight during
    /// drag and eager reparenting + [`NodeGraphChange::Reparent`] on drop.
    pub fn reparent_validator(
        mut self,
        f: impl Fn(&S, &GraphNodeId, Option<&GraphNodeId>) -> bool + 'static,
    ) -> Self {
        self.0 =
            self.0
                .reparent_validator_handler(Rc::new(move |s: StateRef<'_>, node, parent| {
                    f(s.downcast::<S>(), node, parent)
                }));
        self
    }

    /// Registers a typed change-event callback for drags (`Begin`/`Update`/`Commit`/`Cancel`),
    /// reparenting, connections, deletions, and selection changes.
    pub fn on_change(mut self, f: impl Fn(&mut S, NodeGraphChange, &mut Tx) + 'static) -> Self {
        self.0 = self
            .0
            .on_change_handler(Rc::new(move |s: StateAccess<'_>, change, tx| {
                f(s.downcast::<S>(), change, tx)
            }));
        self
    }

    /// Registers an activation callback fired when pressing `Enter` on a focused node or
    /// double-clicking a node body (without dragging, and never on ports or edge labels).
    pub fn on_node_activate(mut self, f: impl Fn(&mut S, GraphNodeId, &mut Tx) + 'static) -> Self {
        self.0 = self
            .0
            .on_node_activate_handler(Rc::new(move |s: StateAccess<'_>, id, tx| {
                f(s.downcast::<S>(), id, tx)
            }));
        self
    }

    /// Registers a press handler on midpoint edge label pills, making each label pill a focusable
    /// `role("button")` control activatable by click or `Enter`/`Space`. When unset, edge labels
    /// remain display-only and `a11y_hidden` unless [`Self::focusable_edges`] is enabled.
    pub fn on_edge_label_press(
        mut self,
        f: impl Fn(&mut S, GraphEdgeId, &mut Tx) + 'static,
    ) -> Self {
        self.0 = self
            .0
            .on_edge_label_press_handler(Rc::new(move |s: StateAccess<'_>, id, tx| {
                f(s.downcast::<S>(), id, tx)
            }));
        self
    }
}
