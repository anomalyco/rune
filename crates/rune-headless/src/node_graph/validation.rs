//! Pure graph connectivity validation and iterative cycle-detection helpers.

use std::collections::{BTreeMap, BTreeSet};

use super::types::{
    ConnectionError, ConnectionRequest, GraphEdge, GraphNode, GraphNodeId, PortDirection, PortEndpoint, PortSpec,
};

/// Options controlling [`validate_connection`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConnectionRules {
    /// When `false` (default), edges that would introduce a directed cycle are rejected.
    pub allow_cycles: bool,
    /// When `false` (default), duplicate `(from, to)` edges between the same two ports are rejected.
    pub allow_parallel_edges: bool,
}

/// Returns the number of existing edges currently attached to `endpoint`.
pub fn connection_count(edges: &[GraphEdge], endpoint: &PortEndpoint) -> usize {
    edges.iter().filter(|e| &e.from == endpoint || &e.to == endpoint).count()
}

/// Returns `true` if adding a directed edge `from -> to` to `edges` would create a directed cycle.
///
/// Uses an iterative depth-first traversal from `to` checking reachability of `from`, so large
/// graphs never overflow the call stack.
pub fn would_create_cycle(edges: &[GraphEdge], from: &GraphNodeId, to: &GraphNodeId) -> bool {
    if from == to {
        return true;
    }
    let mut stack: Vec<&GraphNodeId> = vec![to];
    let mut visited: BTreeSet<&GraphNodeId> = BTreeSet::new();
    while let Some(curr) = stack.pop() {
        if !visited.insert(curr) {
            continue;
        }
        for edge in edges.iter().filter(|e| &e.from.node == curr) {
            if &edge.to.node == from {
                return true;
            }
            if !visited.contains(&edge.to.node) {
                stack.push(&edge.to.node);
            }
        }
    }
    false
}

/// Returns `true` if `edges` currently contain any directed cycle.
///
/// Uses Kahn's iterative topological sort over the nodes referenced by `nodes` and `edges`.
pub fn has_cycle(nodes: &[GraphNode], edges: &[GraphEdge]) -> bool {
    if edges.is_empty() {
        return false;
    }
    let mut in_degree: BTreeMap<&GraphNodeId, usize> = BTreeMap::new();
    let mut outgoing: BTreeMap<&GraphNodeId, Vec<&GraphNodeId>> = BTreeMap::new();
    for node in nodes {
        in_degree.entry(&node.id).or_insert(0);
    }
    for edge in edges {
        if edge.from.node == edge.to.node {
            return true;
        }
        in_degree.entry(&edge.from.node).or_insert(0);
        *in_degree.entry(&edge.to.node).or_insert(0) += 1;
        outgoing.entry(&edge.from.node).or_default().push(&edge.to.node);
    }
    let mut ready: Vec<&GraphNodeId> = in_degree.iter().filter_map(|(&id, &deg)| (deg == 0).then_some(id)).collect();
    let mut visited = 0usize;
    while let Some(id) = ready.pop() {
        visited += 1;
        for &target in outgoing.get(id).into_iter().flatten() {
            if let Some(deg) = in_degree.get_mut(target) {
                *deg = deg.saturating_sub(1);
                if *deg == 0 {
                    ready.push(target);
                }
            }
        }
    }
    visited < in_degree.len()
}

/// Validates a candidate connection between `a` and `b` against `nodes`, `edges`, and `rules`.
///
/// Rejects same-node self-loops with [`ConnectionError::SelfLoop`]; use
/// [`validate_connection_with_self_loops`] to opt into self-loops independently of
/// [`ConnectionRules::allow_cycles`]. Endpoints may be passed in either order (`output -> input` or
/// `input -> output`, matching users dragging a wire from either end); on success, returns the
/// normalized [`ConnectionRequest`] with `from` guaranteed to be an [`PortDirection::Output`] and
/// `to` guaranteed to be a [`PortDirection::Input`].
pub fn validate_connection(
    nodes: &[GraphNode],
    edges: &[GraphEdge],
    a: &PortEndpoint,
    b: &PortEndpoint,
    rules: ConnectionRules,
) -> Result<ConnectionRequest, ConnectionError> {
    validate_connection_with_self_loops(nodes, edges, a, b, rules, false)
}

/// Like [`validate_connection`], allowing same-node self-loops when `allow_self_loops` is `true`
/// independently of [`ConnectionRules::allow_cycles`].
///
/// Multi-node cycles are still rejected when `rules.allow_cycles` is `false`, and
/// [`would_create_cycle`] / [`has_cycle`] continue to report `true` for 1-cycles.
pub fn validate_connection_with_self_loops(
    nodes: &[GraphNode],
    edges: &[GraphEdge],
    a: &PortEndpoint,
    b: &PortEndpoint,
    rules: ConnectionRules,
    allow_self_loops: bool,
) -> Result<ConnectionRequest, ConnectionError> {
    let port_a = port_of(nodes, a)?;
    let port_b = port_of(nodes, b)?;
    if a.node == b.node && !allow_self_loops {
        return Err(ConnectionError::SelfLoop);
    }
    if port_a.direction == port_b.direction {
        return Err(ConnectionError::SameDirection(port_a.direction));
    }
    let (from_ep, from_port, to_ep, to_port) = match port_a.direction {
        PortDirection::Output => (a, port_a, b, port_b),
        PortDirection::Input => (b, port_b, a, port_a),
    };
    if let (Some(ft), Some(tt)) = (&from_port.data_type, &to_port.data_type)
        && ft != tt
    {
        return Err(ConnectionError::TypeMismatch { from: ft.clone(), to: tt.clone() });
    }
    if !rules.allow_parallel_edges && edges.iter().any(|e| &e.from == from_ep && &e.to == to_ep) {
        return Err(ConnectionError::DuplicateEdge);
    }
    for (endpoint, port) in [(from_ep, from_port), (to_ep, to_port)] {
        if let Some(limit) = port.max_connections
            && connection_count(edges, endpoint) >= limit
        {
            return Err(ConnectionError::PortFull { endpoint: endpoint.clone(), limit });
        }
    }
    if from_ep.node != to_ep.node
        && !rules.allow_cycles
        && would_create_cycle(edges, &from_ep.node, &to_ep.node)
    {
        return Err(ConnectionError::WouldCreateCycle);
    }
    Ok(ConnectionRequest { from: from_ep.clone(), to: to_ep.clone() })
}

/// The port `ep` names, or an error naming whichever of its node and port `nodes` lacks.
fn port_of<'a>(nodes: &'a [GraphNode], ep: &PortEndpoint) -> Result<&'a PortSpec, ConnectionError> {
    let node = nodes.iter().find(|n| n.id == ep.node).ok_or_else(|| ConnectionError::MissingNode(ep.node.clone()))?;
    node.find_port(&ep.port).ok_or_else(|| ConnectionError::MissingPort(ep.clone()))
}
