//! Design-system-agnostic headless node graph engine ([`NodeGraph`], [`ErasedNodeGraph`], [`NodeGraphState`],
//! [`NodeGraphLook`]) built on [`ZoomPan`](crate::ZoomPan) in unbounded mode,
//! [`LiveShape`](rune::LiveShape) vector layers, typed input/output ports, cubic Bézier / straight
//! / orthogonal edge routing, multi-selection, marquee box selection, auto-sized groups, cycle
//! detection, and keyboard accessibility.
//!
//! Continuous interactions emit typed [`NodeGraphChange`] events tagged with [`ChangePhase`]
//! (`Begin`, `Update`, `Commit`, `Cancel`) so applications own graph state and undo/redo history.

mod camera;
mod edges;
mod geometry;
mod groups;
mod interaction;
mod labels;
mod layers;
mod look;
mod machine;
mod markers;
mod navigation;
mod node_drag;
mod ports;
mod routing;
mod scratch;
mod state;
mod types;
mod validation;
mod view;

pub use crate::zoom_pan::WheelMode;
pub use edges::EdgeLabelCtx;
pub use edges::edge_el_key;
pub use edges::edge_label_el_key;
pub use geometry::cubic_bezier_controls;
pub use geometry::distance_to_edge;
pub use geometry::distance_to_path;
pub use geometry::distance_to_segment;
pub use geometry::edge_midpoint;
pub use geometry::edge_path;
pub use geometry::eval_cubic;
pub use geometry::normalize_rect;
pub use geometry::path_midpoint;
pub use geometry::port_local_anchor;
pub use geometry::rects_intersect;
pub use geometry::snap_point;
pub use geometry::snap_point_xy;
pub use geometry::step_edge_points;
pub use labels::NodeGraphLabel;
pub use labels::NodeGraphLabelsFn;
pub use look::DEFAULT_EDGE_WIDTH;
pub use look::DEFAULT_PORT_HIT_SIZE;
pub use look::EdgeStroke;
pub use look::HitSpace;
pub use look::NodeGraphLook;
pub use look::PortRenderCtx;
pub use look::PortShape;
pub use look::PortStyle;
pub use machine::NodeGraphEffect;
pub use machine::NodeGraphEvent;
pub use machine::NodeGraphKeyAction;
pub use machine::NodeGraphPhase;
pub use machine::decode_node_graph_key;
pub use machine::decode_node_graph_key_with;
pub use machine::step_phase;
pub use markers::DEFAULT_EDGE_MARKER_SIZE;
pub use markers::EdgeMarker;
pub use markers::EdgeMarkerKind;
pub use markers::EdgeMarkers;
pub use navigation::ArrowKeys;
pub use navigation::DEFAULT_REVEAL_MARGIN;
pub use ports::node_el_key;
pub use ports::port_el_key;
pub use routing::DEFAULT_PARALLEL_EDGE_SPACING;
pub use routing::DEFAULT_SELF_LOOP_RADIUS;
pub use routing::EdgeRouting;
pub use state::NodeGraphState;
pub use types::COARSE_NUDGE_MULTIPLIER;
pub use types::ChangePhase;
pub use types::ConnectionError;
pub use types::ConnectionRequest;
pub use types::DEFAULT_EDGE_HIT_TOLERANCE;
pub use types::DEFAULT_GRID_SPACING;
pub use types::DEFAULT_GROUP_SIZE;
pub use types::DEFAULT_NODE_SIZE;
pub use types::DEFAULT_NUDGE_STEP;
pub use types::DEFAULT_PORT_RADIUS;
pub use types::DEFAULT_PORT_SNAP_RADIUS;
pub use types::EdgeRouter;
pub use types::EdgeStyle;
pub use types::GraphEdge;
pub use types::GraphEdgeId;
pub use types::GraphNode;
pub use types::GraphNodeId;
pub use types::GraphPortId;
pub use types::GridStyle;
pub use types::GroupLayout;
pub use types::GroupPadding;
pub use types::MarqueeAction;
pub use types::NodeGraphChange;
pub use types::NodeMove;
pub use types::NodeRenderCtx;
pub use types::PortDirection;
pub use types::PortEndpoint;
pub use types::PortSide;
pub use types::PortSpec;
pub use types::PortTone;
pub use types::ViewportSnapshot;
pub use validation::ConnectionRules;
pub use validation::connection_count;
pub use validation::has_cycle;
pub use validation::validate_connection;
pub use validation::validate_connection_with_self_loops;
pub use validation::would_create_cycle;
pub use view::ErasedNodeGraph;
pub use view::HeadlessNodeGraph;
pub use view::NodeGraph;
pub use view::NodeGraphChangeHandler;
pub use view::NodeGraphConnectionValidator;
pub use view::NodeGraphEdgeLabelPressHandler;
pub use view::NodeGraphNodeActivateHandler;
pub use view::NodeGraphReparentValidator;

#[cfg(test)]
mod box_zoom_tests;
#[cfg(test)]
mod erased_tests;
#[cfg(test)]
mod features_tests;
#[cfg(test)]
mod keyboard_tests;
#[cfg(test)]
mod labels_tests;
#[cfg(test)]
mod look_tests;
#[cfg(test)]
mod multigraph_tests;
#[cfg(test)]
mod node_drag_tests;
#[cfg(test)]
mod ports_tests;
#[cfg(test)]
mod rtl_tests;
#[cfg(test)]
mod style_tests;
#[cfg(test)]
mod sync_fast_tests;
#[cfg(test)]
mod tests;