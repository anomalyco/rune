//! Pure graph connectivity validation and iterative cycle-detection helpers.

use std::collections::HashMap;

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
    if edges.is_empty() {
        return false;
    }
    if edges.len() <= SMALL_EDGE_LIMIT {
        return would_create_cycle_small(edges, from, to);
    }
    let mut has_out = false;
    let mut has_in = false;
    for edge in edges {
        let from_to = &edge.from.node == to;
        let to_from = &edge.to.node == from;
        if from_to && to_from {
            return true;
        }
        has_out |= from_to;
        has_in |= to_from;
        if has_out && has_in {
            break;
        }
    }
    if !has_out || !has_in {
        return false;
    }
    let csr = build_edge_csr(edges, false);
    let (Some(&start), Some(&goal)) = (csr.index.get(to), csr.index.get(from)) else {
        return false;
    };
    let mut visited = vec![false; csr.index.len()];
    let mut stack = vec![start];
    visited[start] = true;
    while let Some(curr) = stack.pop() {
        for &next in &csr.targets[csr.offsets[curr]..csr.offsets[curr + 1]] {
            if next == goal {
                return true;
            }
            if !visited[next] {
                visited[next] = true;
                stack.push(next);
            }
        }
    }
    false
}

/// Returns `true` if `edges` currently contain any directed cycle.
///
/// Uses Kahn's iterative topological sort over the nodes referenced by `edges` (isolated entries in
/// `nodes` have in-degree 0 and cannot participate in a cycle).
pub fn has_cycle(nodes: &[GraphNode], edges: &[GraphEdge]) -> bool {
    let _ = nodes;
    if edges.is_empty() {
        return false;
    }
    if edges.iter().any(|e| e.from.node == e.to.node) {
        return true;
    }
    if edges.len() < 2 {
        return false;
    }
    let mut csr = build_edge_csr(edges, true);
    let node_count = csr.in_degree.len();
    let mut ready: Vec<usize> =
        csr.in_degree.iter().enumerate().filter_map(|(i, &deg)| (deg == 0).then_some(i)).collect();
    let mut visited = 0usize;
    while let Some(curr) = ready.pop() {
        visited += 1;
        for &next in &csr.targets[csr.offsets[curr]..csr.offsets[curr + 1]] {
            csr.in_degree[next] -= 1;
            if csr.in_degree[next] == 0 {
                ready.push(next);
            }
        }
    }
    visited < node_count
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

const SMALL_EDGE_LIMIT: usize = 8;

struct EdgeCsr<'a> {
    index: HashMap<&'a GraphNodeId, usize>,
    offsets: Vec<usize>,
    targets: Vec<usize>,
    in_degree: Vec<usize>,
}

fn intern_node<'a>(index: &mut HashMap<&'a GraphNodeId, usize>, id: &'a GraphNodeId) -> usize {
    let next = index.len();
    *index.entry(id).or_insert(next)
}

fn build_edge_csr(edges: &[GraphEdge], need_in_degree: bool) -> EdgeCsr<'_> {
    // SipHash map: node IDs may originate from untrusted app or serialized graph payloads.
    let mut index: HashMap<&GraphNodeId, usize> = HashMap::with_capacity(edges.len() + 1);
    let mut pairs = Vec::with_capacity(edges.len());
    for edge in edges {
        let u = intern_node(&mut index, &edge.from.node);
        let v = intern_node(&mut index, &edge.to.node);
        pairs.push((u, v));
    }
    let node_count = index.len();
    let mut offsets = vec![0usize; node_count + 1];
    let mut in_degree = if need_in_degree { vec![0usize; node_count] } else { Vec::new() };
    for &(u, v) in &pairs {
        offsets[u + 1] += 1;
        if need_in_degree {
            in_degree[v] += 1;
        }
    }
    for i in 0..node_count {
        offsets[i + 1] += offsets[i];
    }
    let mut targets = vec![0usize; pairs.len()];
    for (u, v) in pairs {
        targets[offsets[u]] = v;
        offsets[u] += 1;
    }
    offsets.copy_within(0..node_count, 1);
    offsets[0] = 0;
    EdgeCsr { index, offsets, targets, in_degree }
}

fn would_create_cycle_small(edges: &[GraphEdge], from: &GraphNodeId, to: &GraphNodeId) -> bool {
    debug_assert!(edges.len() <= SMALL_EDGE_LIMIT);
    let mut visited = [to; SMALL_EDGE_LIMIT + 1];
    let mut visited_len = 1usize;
    let mut stack = [to; SMALL_EDGE_LIMIT + 1];
    let mut stack_len = 1usize;
    while stack_len > 0 {
        stack_len -= 1;
        let curr = stack[stack_len];
        for edge in edges {
            if &edge.from.node != curr {
                continue;
            }
            let next = &edge.to.node;
            if next == from {
                return true;
            }
            if !visited[..visited_len].contains(&next) {
                visited[visited_len] = next;
                visited_len += 1;
                stack[stack_len] = next;
                stack_len += 1;
            }
        }
    }
    false
}
