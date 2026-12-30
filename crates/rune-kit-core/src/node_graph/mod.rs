//! First-party interactive node graph editor ([`NodeGraph`], [`NodeGraphState`]) built on
//! [`rune_headless::node_graph`] and themed with semantic [`Kit`](crate::Kit) tokens via
//! [`look_from_kit`].
//!
//! All state, geometry, group derivation, validation, interaction stepping, culling, ARIA, and
//! [`LiveShape`](rune::LiveShape) vector rendering come directly from [`rune_headless::node_graph`]
//! (re-exported here alongside [`HeadlessNodeGraph`] and [`NodeGraphLook`]). Continuous
//! interactions emit typed [`NodeGraphChange`] events tagged with [`ChangePhase`] (`Begin`,
//! `Update`, `Commit`, `Cancel`) so applications own graph state and undo/redo history.

mod cards;
mod view;

pub use crate::zoom_pan::WheelMode;
pub use cards::look_from_kit;
pub use rune_headless::node_graph::{
    ArrowKeys, COARSE_NUDGE_MULTIPLIER, ChangePhase, ConnectionError, ConnectionRequest,
    ConnectionRules, DEFAULT_EDGE_HIT_TOLERANCE, DEFAULT_EDGE_MARKER_SIZE, DEFAULT_EDGE_WIDTH,
    DEFAULT_GRID_SPACING, DEFAULT_GROUP_SIZE, DEFAULT_NODE_SIZE, DEFAULT_NUDGE_STEP,
    DEFAULT_PARALLEL_EDGE_SPACING, DEFAULT_PORT_HIT_SIZE, DEFAULT_PORT_RADIUS,
    DEFAULT_PORT_SNAP_RADIUS, DEFAULT_REVEAL_MARGIN, DEFAULT_SELF_LOOP_RADIUS, EdgeLabelCtx,
    EdgeMarker, EdgeMarkerKind, EdgeMarkers, EdgeRouter, EdgeRouting, EdgeStroke, EdgeStyle,
    GraphEdge, GraphEdgeId, GraphNode, GraphNodeId, GraphPortId, GridStyle, GroupLayout,
    GroupPadding, HeadlessNodeGraph, HitSpace, NodeGraphChange, NodeGraphEffect, NodeGraphEvent,
    NodeGraphKeyAction, NodeGraphLabel, NodeGraphLabelsFn, NodeGraphLook, NodeGraphPhase,
    NodeGraphState, NodeMove, NodeRenderCtx, PortDirection, PortEndpoint, PortRenderCtx, PortShape,
    PortSide, PortSpec, PortStyle, PortTone, ViewportSnapshot, connection_count,
    cubic_bezier_controls, decode_node_graph_key, decode_node_graph_key_with,
    default_node_graph_label, distance_to_edge, distance_to_path, distance_to_segment, edge_el_key,
    edge_label_el_key, edge_midpoint, edge_path, eval_cubic, has_cycle, node_el_key,
    normalize_rect, path_midpoint, port_el_key, port_local_anchor, rects_intersect,
    resolve_node_graph_label, snap_point, snap_point_xy, step_edge_points, step_phase,
    validate_connection, validate_connection_with_self_loops, would_create_cycle,
};
pub use view::NodeGraph;

#[cfg(test)]
mod kit_tests;