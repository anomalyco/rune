//! Data model, identifiers, styling enums, and typed change events for [`NodeGraph`](super::NodeGraph).

use std::fmt;
use std::rc::Rc;

use rune::{Color, Path};

/// Default node dimensions `[width, height]` in world points when not specified.
pub const DEFAULT_NODE_SIZE: [f32; 2] = [196.0, 96.0];

/// Default fallback dimensions `[width, height]` in world points for an empty auto-sized group.
pub const DEFAULT_GROUP_SIZE: [f32; 2] = [240.0, 140.0];

/// Custom edge routing callback returning a world-space [`Path`] for an edge, or `None` to fall
/// back to the edge's built-in [`EdgeStyle`].
pub type EdgeRouter =
    Rc<dyn Fn([f32; 2], PortSide, [f32; 2], PortSide, &GraphEdge) -> Option<Path>>;

/// Default visual radius of a connection port handle in world points.
pub const DEFAULT_PORT_RADIUS: f32 = 5.0;

/// Default pointer hit-test tolerance for clicking or hovering edges, in world points.
pub const DEFAULT_EDGE_HIT_TOLERANCE: f32 = 8.0;

/// Default snap radius when releasing a dragged connection wire near a compatible port, in world
/// points.
pub const DEFAULT_PORT_SNAP_RADIUS: f32 = 22.0;

/// Default background grid pitch in world points.
pub const DEFAULT_GRID_SPACING: f32 = 24.0;

/// Default keyboard nudge step in world points for arrow keys.
pub const DEFAULT_NUDGE_STEP: f32 = 16.0;

/// Coarse keyboard nudge multiplier when `Shift` is held with an arrow key.
pub const COARSE_NUDGE_MULTIPLIER: f32 = 4.0;

/// Stable identifier for a node in a [`NodeGraphState`](super::NodeGraphState).
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GraphNodeId(String);

impl Clone for GraphNodeId {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }

    /// Reuses `self`'s string buffer, which a derived `Clone` would drop.
    fn clone_from(&mut self, source: &Self) {
        self.0.clone_from(&source.0);
    }
}

impl GraphNodeId {
    /// Creates a new node identifier.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Returns the identifier as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for GraphNodeId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl From<String> for GraphNodeId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl AsRef<str> for GraphNodeId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for GraphNodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Stable identifier for a port within its owning [`GraphNode`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GraphPortId(String);

impl GraphPortId {
    /// Creates a new port identifier.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Returns the identifier as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for GraphPortId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl From<String> for GraphPortId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl AsRef<str> for GraphPortId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for GraphPortId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Stable identifier for an edge in a [`NodeGraphState`](super::NodeGraphState).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GraphEdgeId(String);

impl GraphEdgeId {
    /// Creates a new edge identifier.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Returns the identifier as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for GraphEdgeId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl From<String> for GraphEdgeId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl AsRef<str> for GraphEdgeId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for GraphEdgeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Signal flow direction of a node port.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PortDirection {
    /// Receives incoming edges.
    Input,
    /// Emits outgoing edges.
    Output,
}

/// Edge of a node card on which a connection port is anchored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PortSide {
    Left,
    Right,
    Top,
    Bottom,
}

impl PortSide {
    /// Unit outward tangent vector for Bézier handle routing.
    pub fn outward_normal(self) -> [f32; 2] {
        match self {
            Self::Left => [-1.0, 0.0],
            Self::Right => [1.0, 0.0],
            Self::Top => [0.0, -1.0],
            Self::Bottom => [0.0, 1.0],
        }
    }
}

/// Semantic colour role resolved against [`NodeGraphLook`](super::NodeGraphLook) for ports, nodes, and edges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PortTone {
    #[default]
    Neutral,
    Accent,
    Success,
    Warning,
    Danger,
    Info,
}

/// Describes one typed input or output connection handle on a [`GraphNode`].
#[derive(Clone, Debug, PartialEq)]
pub struct PortSpec {
    pub id: GraphPortId,
    pub label: String,
    pub direction: PortDirection,
    pub side: PortSide,
    /// Optional symbolic type tag (e.g. `"number"`, `"image"`, `"json"`). When both endpoints
    /// specify a `data_type`, they must match for a connection to validate.
    pub data_type: Option<String>,
    /// Optional explicit cap on concurrent edges attached to this port (`None` = unlimited).
    pub max_connections: Option<usize>,
    /// Optional normalized position along `side` in `0.0..=1.0`. When `None`, ports sharing a
    /// side are distributed evenly along that edge.
    pub offset: Option<f32>,
    /// Semantic token role used to colour the handle and matching wire accent.
    pub tone: PortTone,
}

impl PortSpec {
    /// Creates an input port anchored to the left edge of its node.
    #[inline]
    pub fn input(id: impl Into<GraphPortId>, label: impl Into<String>) -> Self {
        Self::port_inner(id.into(), label.into(), PortDirection::Input, PortSide::Left, PortTone::Neutral)
    }

    /// Creates an output port anchored to the right edge of its node.
    #[inline]
    pub fn output(id: impl Into<GraphPortId>, label: impl Into<String>) -> Self {
        Self::port_inner(id.into(), label.into(), PortDirection::Output, PortSide::Right, PortTone::Accent)
    }

    fn port_inner(
        id: GraphPortId,
        label: String,
        direction: PortDirection,
        side: PortSide,
        tone: PortTone,
    ) -> Self {
        Self { id, label, direction, side, data_type: None, max_connections: None, offset: None, tone }
    }

    /// Sets the node side where this port sits.
    pub fn side(mut self, side: PortSide) -> Self {
        self.side = side;
        self
    }

    /// Sets a symbolic data type tag enforced during connection validation.
    pub fn data_type(mut self, data_type: impl Into<String>) -> Self {
        let tag = data_type.into();
        self.data_type = if tag.is_empty() { None } else { Some(tag) };
        self
    }

    /// Caps how many edges may attach to this port simultaneously.
    pub fn max_connections(mut self, max: usize) -> Self {
        self.max_connections = Some(max);
        self
    }

    /// Places this port at an explicit normalized fraction (`0.0..=1.0`) along its side.
    pub fn offset(mut self, fraction: f32) -> Self {
        if fraction.is_finite() {
            self.offset = Some(fraction.clamp(0.0, 1.0));
        }
        self
    }

    /// Sets the semantic colour role used to paint this port.
    pub fn tone(mut self, tone: PortTone) -> Self {
        self.tone = tone;
        self
    }
}

/// Identifies a specific port on a specific node.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PortEndpoint {
    pub node: GraphNodeId,
    pub port: GraphPortId,
}

impl PortEndpoint {
    /// Creates an endpoint pointing to `(node, port)`.
    pub fn new(node: impl Into<GraphNodeId>, port: impl Into<GraphPortId>) -> Self {
        Self { node: node.into(), port: port.into() }
    }
}

/// Inset padding added around member bounds when auto-sizing a group [`GraphNode`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroupPadding {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Default for GroupPadding {
    fn default() -> Self {
        Self { top: 40.0, right: 16.0, bottom: 16.0, left: 16.0 }
    }
}

impl GroupPadding {
    /// Creates uniform padding on all four sides (clamped to non-negative finite world points).
    pub fn uniform(pad: f32) -> Self {
        let p = if pad.is_finite() { pad.max(0.0) } else { 0.0 };
        Self { top: p, right: p, bottom: p, left: p }
    }

    /// Creates explicit `(top, right, bottom, left)` padding in world points.
    pub fn new(top: f32, right: f32, bottom: f32, left: f32) -> Self {
        let clean = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
        Self { top: clean(top), right: clean(right), bottom: clean(bottom), left: clean(left) }
    }
}

/// Auto-sized group configuration stored per group node ID on [`NodeGraphState`](super::NodeGraphState).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroupLayout {
    /// Inset padding added around member bounds when fitting the group.
    pub padding: GroupPadding,
    /// Fallback `[width, height]` in world points used when the group has no non-dragged members.
    pub fallback_size: [f32; 2],
}

impl Default for GroupLayout {
    fn default() -> Self {
        Self { padding: GroupPadding::default(), fallback_size: DEFAULT_GROUP_SIZE }
    }
}

impl GroupLayout {
    /// Creates a group layout with explicit `padding` and `fallback_size`.
    pub fn new(padding: GroupPadding, fallback_size: [f32; 2]) -> Self {
        let w = if fallback_size[0].is_finite() {
            fallback_size[0].max(24.0)
        } else {
            DEFAULT_GROUP_SIZE[0]
        };
        let h = if fallback_size[1].is_finite() {
            fallback_size[1].max(24.0)
        } else {
            DEFAULT_GROUP_SIZE[1]
        };
        Self { padding, fallback_size: [w, h] }
    }

    /// Creates a group layout with explicit `padding` and [`DEFAULT_GROUP_SIZE`] fallback size.
    pub fn with_padding(padding: GroupPadding) -> Self {
        Self { padding, fallback_size: DEFAULT_GROUP_SIZE }
    }
}

/// One positioned node in a [`NodeGraphState`](super::NodeGraphState).
#[derive(Clone, Debug, PartialEq)]
pub struct GraphNode {
    pub id: GraphNodeId,
    pub title: String,
    pub subtitle: Option<String>,
    /// Position in world points, or relative to [`Self::parent`] when nested.
    pub position: [f32; 2],
    /// Dimensions `[width, height]` in world points. For auto-sized groups registered on
    /// [`NodeGraphState`](super::NodeGraphState), this tracks the derived bounds when non-empty.
    pub size: [f32; 2],
    /// Optional parent node identifier. When set, [`Self::position`] is interpreted relative to
    /// the parent's world position.
    pub parent: Option<GraphNodeId>,
    pub ports: Vec<PortSpec>,
    pub draggable: bool,
    pub selectable: bool,
    pub tone: PortTone,
}

impl GraphNode {
    /// Creates a new node at `position` with [`DEFAULT_NODE_SIZE`].
    #[inline]
    pub fn new(
        id: impl Into<GraphNodeId>,
        title: impl Into<String>,
        position: [f32; 2],
    ) -> Self {
        Self::new_inner(id.into(), title.into(), position)
    }

    /// Creates a node pre-sized to [`DEFAULT_GROUP_SIZE`] for registering with
    /// [`NodeGraphState::add_group`](super::NodeGraphState::add_group).
    #[inline]
    pub fn group(
        id: impl Into<GraphNodeId>,
        title: impl Into<String>,
        position: [f32; 2],
    ) -> Self {
        let mut node = Self::new_inner(id.into(), title.into(), position);
        node.size = DEFAULT_GROUP_SIZE;
        node
    }

    fn new_inner(id: GraphNodeId, title: String, position: [f32; 2]) -> Self {
        Self {
            id,
            title,
            subtitle: None,
            position: sanitize_point(position),
            size: DEFAULT_NODE_SIZE,
            parent: None,
            ports: Vec::new(),
            draggable: true,
            selectable: true,
            tone: PortTone::Neutral,
        }
    }

    /// Sets an optional secondary line shown under the default node card's title.
    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        let s = subtitle.into();
        self.subtitle = if s.is_empty() { None } else { Some(s) };
        self
    }

    /// Sets the node's `[width, height]` in world points (clamped to positive finite values).
    pub fn size(mut self, width: f32, height: f32) -> Self {
        let w = if width.is_finite() { width.max(24.0) } else { DEFAULT_NODE_SIZE[0] };
        let h = if height.is_finite() { height.max(24.0) } else { DEFAULT_NODE_SIZE[1] };
        self.size = [w, h];
        self
    }

    /// Attaches this node under `parent` so its [`Self::position`] is parent-relative.
    pub fn parent(mut self, parent: impl Into<GraphNodeId>) -> Self {
        self.parent = Some(parent.into());
        self
    }

    /// Adds or replaces a port matching `spec.id` on this node.
    pub fn port(mut self, spec: PortSpec) -> Self {
        if let Some(existing) = self.ports.iter_mut().find(|p| p.id == spec.id) {
            *existing = spec;
        } else {
            self.ports.push(spec);
        }
        self
    }

    /// Adds multiple ports in order (replacing any duplicates by ID).
    pub fn ports(mut self, ports: impl IntoIterator<Item = PortSpec>) -> Self {
        for spec in ports {
            self = self.port(spec);
        }
        self
    }

    /// Controls whether the user may drag this node.
    pub fn draggable(mut self, draggable: bool) -> Self {
        self.draggable = draggable;
        self
    }

    /// Controls whether the user may select this node.
    pub fn selectable(mut self, selectable: bool) -> Self {
        self.selectable = selectable;
        self
    }

    /// Sets the node's semantic accent tone.
    pub fn tone(mut self, tone: PortTone) -> Self {
        self.tone = tone;
        self
    }

    /// Finds a port specification by ID.
    pub fn find_port(&self, id: &GraphPortId) -> Option<&PortSpec> {
        self.ports.iter().find(|p| &p.id == id)
    }
}

/// Curve routing mode used to paint and hit-test a [`GraphEdge`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EdgeStyle {
    /// Smooth cubic Bézier with outward port tangents.
    #[default]
    Bezier,
    /// Direct line segment between port anchors.
    Straight,
    /// Orthogonal elbow polyline leaving and entering along port normals.
    Step,
}

/// Directed connection from an output port (`from`) to an input port (`to`).
#[derive(Clone, Debug, PartialEq)]
pub struct GraphEdge {
    pub id: GraphEdgeId,
    pub from: PortEndpoint,
    pub to: PortEndpoint,
    pub style: EdgeStyle,
    pub label: Option<String>,
    pub tone: PortTone,
    /// Optional explicit colour override (takes precedence over [`Self::tone`]).
    pub color: Option<Color>,
    pub selectable: bool,
}

impl GraphEdge {
    /// Creates a new cubic Bézier edge connecting `from` to `to`.
    pub fn new(id: impl Into<GraphEdgeId>, from: PortEndpoint, to: PortEndpoint) -> Self {
        Self {
            id: id.into(),
            from,
            to,
            style: EdgeStyle::Bezier,
            label: None,
            tone: PortTone::Neutral,
            color: None,
            selectable: true,
        }
    }

    /// Sets the edge routing style.
    pub fn style(mut self, style: EdgeStyle) -> Self {
        self.style = style;
        self
    }

    /// Sets an optional text label rendered at the edge's midpoint.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        let s = label.into();
        self.label = if s.is_empty() { None } else { Some(s) };
        self
    }

    /// Sets the semantic colour role for this edge when resting.
    pub fn tone(mut self, tone: PortTone) -> Self {
        self.tone = tone;
        self
    }

    /// Sets an explicit stroke colour override for this edge.
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// Controls whether this edge can be selected on click.
    pub fn selectable(mut self, selectable: bool) -> Self {
        self.selectable = selectable;
        self
    }
}

/// Action performed when committing a marquee drag (`Shift`+drag on the canvas).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MarqueeAction {
    /// Select nodes intersecting the dragged rectangle (default).
    #[default]
    Select,
    /// Zoom the camera into the dragged rectangle via
    /// [`NodeGraphState::zoom_to_rect`](super::NodeGraphState::zoom_to_rect).
    Zoom,
}

/// Background grid pattern rendered inside the unbounded canvas viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GridStyle {
    /// Plain themed surface without a grid.
    None,
    /// Repeating world-space dots spaced uniformly by `spacing` world points.
    Dots { spacing: f32 },
    /// Repeating world-space horizontal and vertical lines spaced uniformly by `spacing` world points.
    Lines { spacing: f32 },
    /// Repeating world-space dots spaced independently by `[x, y]` world points.
    DotsXy { spacing: [f32; 2] },
    /// Repeating world-space vertical (`spacing[0]`) and horizontal (`spacing[1]`) lines spaced
    /// independently in world points.
    LinesXy { spacing: [f32; 2] },
}

impl Default for GridStyle {
    fn default() -> Self {
        Self::Dots { spacing: DEFAULT_GRID_SPACING }
    }
}

impl GridStyle {
    /// Creates a dot grid with independent `[x, y]` spacing in world points.
    pub fn dots_xy(spacing: [f32; 2]) -> Self {
        Self::DotsXy { spacing }
    }

    /// Creates a line grid with independent `[x, y]` spacing in world points.
    pub fn lines_xy(spacing: [f32; 2]) -> Self {
        Self::LinesXy { spacing }
    }

    /// Returns this grid's `[x, y]` spacing in world points, or `None` for [`Self::None`].
    pub fn spacing_xy(self) -> Option<[f32; 2]> {
        match self {
            Self::None => None,
            Self::Dots { spacing } | Self::Lines { spacing } => Some([spacing, spacing]),
            Self::DotsXy { spacing } | Self::LinesXy { spacing } => Some(spacing),
        }
    }
}

/// Normalized candidate connection passed to validation helpers and custom app validators.
///
/// `from` is always an [`PortDirection::Output`] endpoint and `to` is always a
/// [`PortDirection::Input`] endpoint when passed to a user validator callback.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConnectionRequest {
    pub from: PortEndpoint,
    pub to: PortEndpoint,
}

/// Reason a candidate connection was rejected by [`validate_connection`](super::validate_connection).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ConnectionError {
    /// One of the referenced nodes does not exist in the graph.
    MissingNode(GraphNodeId),
    /// One of the referenced ports does not exist on its node.
    MissingPort(PortEndpoint),
    /// Both endpoints belong to the same node.
    SelfLoop,
    /// Both endpoints have the same [`PortDirection`] (input-to-input or output-to-output).
    SameDirection(PortDirection),
    /// Endpoint port `data_type` tags are both present and differ.
    TypeMismatch { from: String, to: String },
    /// An identical `(from, to)` edge already exists and parallel edges are disabled.
    DuplicateEdge,
    /// One of the ports has already reached its `max_connections` capacity.
    PortFull { endpoint: PortEndpoint, limit: usize },
    /// Adding this edge would introduce a directed cycle and cycles are disabled.
    WouldCreateCycle,
    /// Rejected by the application's custom connection validator.
    Rejected,
}

impl fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingNode(id) => write!(f, "node `{id}` does not exist"),
            Self::MissingPort(ep) => write!(f, "port `{}.{}` does not exist", ep.node, ep.port),
            Self::SelfLoop => f.write_str("cannot connect a node to itself"),
            Self::SameDirection(PortDirection::Input) => f.write_str("cannot connect input to input"),
            Self::SameDirection(PortDirection::Output) => f.write_str("cannot connect output to output"),
            Self::TypeMismatch { from, to } => write!(f, "incompatible port types `{from}` and `{to}`"),
            Self::DuplicateEdge => f.write_str("connection already exists"),
            Self::PortFull { endpoint, limit } => {
                write!(f, "port `{}.{}` reached limit of {limit}", endpoint.node, endpoint.port)
            }
            Self::WouldCreateCycle => f.write_str("connection would create a cycle"),
            Self::Rejected => f.write_str("connection rejected by validator"),
        }
    }
}

/// Interaction lifecycle phase for continuous edits such as node drags, allowing undo stacks to
/// record one command on [`ChangePhase::Commit`] and roll back on [`ChangePhase::Cancel`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangePhase {
    Begin,
    Update,
    Commit,
    Cancel,
}

/// Before-and-after local position for one node moved by a drag or keyboard nudge.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeMove {
    pub id: GraphNodeId,
    pub from: [f32; 2],
    pub to: [f32; 2],
}

/// Typed graph mutation emitted to the application's `on_change` callback.
#[derive(Clone, Debug, PartialEq)]
pub enum NodeGraphChange {
    /// One or more nodes began moving, updated mid-drag, committed, or cancelled back to `from`.
    MoveNodes { phase: ChangePhase, moves: Vec<NodeMove> },
    /// One or more nodes were reparented into `parent` (`None` = root canvas).
    Reparent { nodes: Vec<GraphNodeId>, parent: Option<GraphNodeId> },
    /// A validated edge was created between an output port and an input port.
    Connect { edge: GraphEdge },
    /// One or more nodes were deleted along with any incident edges.
    RemoveNodes { ids: Vec<GraphNodeId>, removed_edges: Vec<GraphEdgeId> },
    /// One or more edges were deleted.
    RemoveEdges { ids: Vec<GraphEdgeId> },
    /// The selected node and edge sets changed.
    SelectionChanged { nodes: Vec<GraphNodeId>, edges: Vec<GraphEdgeId> },
}

/// Snapshot passed to custom `.node_view(...)` builders.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NodeRenderCtx {
    pub selected: bool,
    pub dragging: bool,
    pub read_only: bool,
    pub scale: f32,
}

/// Snapshot of the unbounded camera view for persistence or undo/redo restoration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewportSnapshot {
    pub view: crate::zoom_pan::ZoomPanView,
}

pub(crate) fn sanitize_point(p: [f32; 2]) -> [f32; 2] {
    [
        if p[0].is_finite() { p[0] + 0.0 } else { 0.0 },
        if p[1].is_finite() { p[1] + 0.0 } else { 0.0 },
    ]
}
