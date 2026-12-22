//! Thread-local scratch pooling for node-graph layout, multigraph slot counting, and edge sync.
//!
//! All pooled buffers are strictly `'static` and cleared before use and on return. Active trim
//! hooks cap retained capacity at [`ACTIVE_TRIM_CAP`] ([`ACTIVE_TRIM_BUCKET_CAP`] for
//! [`NodeIndex`] buckets); thread rest hooks drop the parked scratch to `None` (zero retained
//! scratch-buffer capacity, excluding Android's boxed TLS slot storage in
//! `rune-core/src/tls/bank.rs:293`).

use std::cell::{Cell, RefCell};
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;

use rune::tls::thread_local;
use rune::{Color, Path, register_thread_rest_hook, register_thread_trim_hook};

use super::markers::EdgeMarkers;
use super::routing::EdgeSlot;
use super::types::{EdgeStyle, GraphEdge, GraphNode, GraphNodeId, PortSide};

/// Sentinel slot index for empty open-addressed buckets and missing edge endpoints.
pub(super) const EMPTY_SLOT: usize = usize::MAX;
/// Maximum element capacity kept warm per pooled vector after an active thread trim hook fires.
pub(super) const ACTIVE_TRIM_CAP: usize = 128;
/// Maximum bucket capacity kept warm in [`NodeIndex`] after an active thread trim hook fires.
pub(super) const ACTIVE_TRIM_BUCKET_CAP: usize = 512;
/// Maximum element capacity kept warm per pooled vector between calls in steady state.
pub(super) const MAX_RETAINED_CAP: usize = 512;
/// Maximum bucket capacity kept warm in [`NodeIndex`] between calls in steady state.
pub(super) const MAX_RETAINED_BUCKET_CAP: usize = 2048;

#[inline]
fn clear_and_cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) -> usize {
    vec.clear();
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
        if vec.capacity() > max_cap { *vec = Vec::new(); }
    }
    vec.capacity()
}

/// Strictly `'static` first-match `GraphNodeId -> index` table backed by std SipHash
/// ([`RandomState`]) over a pooled power-of-two linear-probing bucket vector.
#[derive(Default)]
pub(super) struct NodeIndex {
    hasher: Option<RandomState>,
    pub(super) buckets: Vec<usize>,
    mask: usize,
}

impl NodeIndex {
    pub(super) fn clear(&mut self) {
        self.buckets.clear();
        self.mask = 0;
    }

    pub(super) fn build(&mut self, nodes: &[GraphNode]) {
        if nodes.is_empty() { self.clear(); return; }
        // `GraphNode` is non-ZST, so `nodes.len() * 2` fits below `usize::MAX / 2` (load <= 0.5).
        let cap = nodes.len().saturating_mul(2).max(8).next_power_of_two();
        self.buckets.clear();
        self.buckets.resize(cap, EMPTY_SLOT);
        self.mask = cap - 1;
        let hasher = self.hasher.get_or_insert_with(RandomState::new);
        for (i, node) in nodes.iter().enumerate() {
            let mut slot = (hasher.hash_one(&node.id) as usize) & self.mask;
            loop {
                let cur = self.buckets[slot];
                if cur == EMPTY_SLOT { self.buckets[slot] = i; break; }
                if nodes[cur].id == node.id { break; }
                slot = (slot + 1) & self.mask;
            }
        }
    }

    #[inline]
    pub(super) fn get(&self, nodes: &[GraphNode], id: &GraphNodeId) -> Option<usize> {
        let hasher = (!self.buckets.is_empty()).then_some(self.hasher.as_ref()).flatten()?;
        let mut slot = (hasher.hash_one(id) as usize) & self.mask;
        loop {
            let cur = self.buckets[slot];
            if cur == EMPTY_SLOT { return None; }
            if nodes[cur].id == *id { return Some(cur); }
            slot = (slot + 1) & self.mask;
        }
    }

    fn clear_and_cap(&mut self, bucket_cap: usize) -> usize {
        self.mask = 0;
        clear_and_cap_vec(&mut self.buckets, bucket_cap)
    }
}

/// Reusable buffers for hierarchy traversal, group refit, and effective-rect computation.
#[derive(Default)]
pub(super) struct LayoutScratch {
    pub(super) parent_idx: Vec<Option<usize>>,
    pub(super) child_head: Vec<usize>,
    pub(super) child_next: Vec<usize>,
    pub(super) visit_state: Vec<u8>,
    pub(super) in_cycle: Vec<bool>,
    pub(super) chain: Vec<usize>,
    pub(super) remaining_children: Vec<usize>,
    pub(super) acyclic_bottom_up: Vec<usize>,
    pub(super) is_detached: Vec<bool>,
    pub(super) is_moving: Vec<bool>,
    pub(super) world_pos: Vec<[f32; 2]>,
    pub(super) rects: Vec<[f32; 4]>,
}

impl LayoutScratch {
    fn clear_and_cap(&mut self, cap: usize) -> usize {
        let mut kept = clear_and_cap_vec(&mut self.parent_idx, cap);
        kept |= clear_and_cap_vec(&mut self.child_head, cap) | clear_and_cap_vec(&mut self.child_next, cap);
        kept |= clear_and_cap_vec(&mut self.visit_state, cap) | clear_and_cap_vec(&mut self.in_cycle, cap);
        kept |= clear_and_cap_vec(&mut self.chain, cap) | clear_and_cap_vec(&mut self.remaining_children, cap);
        kept |= clear_and_cap_vec(&mut self.acyclic_bottom_up, cap) | clear_and_cap_vec(&mut self.is_detached, cap);
        kept | clear_and_cap_vec(&mut self.is_moving, cap) | clear_and_cap_vec(&mut self.world_pos, cap)
            | clear_and_cap_vec(&mut self.rects, cap)
    }
}

/// Strictly `'static` resolved payload for a single edge that passed viewport culling.
pub(super) struct VisibleEdge {
    pub(super) edge_idx: usize,
    pub(super) style: EdgeStyle,
    pub(super) has_stroke: bool,
    pub(super) markers: EdgeMarkers,
    pub(super) from_port_radius: f32,
    pub(super) to_port_radius: f32,
    pub(super) from_world: [f32; 2],
    pub(super) from_side: PortSide,
    pub(super) to_world: [f32; 2],
    pub(super) to_side: PortSide,
    pub(super) custom_path: Option<Path>,
    pub(super) width: f32,
    pub(super) stroke_color: Color,
    pub(super) halo_color: Color,
    pub(super) bucket: u8,
}

/// Reusable buffers for multigraph slot counting and edge stroke emission.
#[derive(Default)]
pub(super) struct EdgeScratch {
    pub(super) endpoints: Vec<(usize, usize)>,
    pub(super) slot_keys: Vec<(usize, usize, usize)>,
    pub(super) slots: Vec<EdgeSlot>,
    pub(super) visible_edges: Vec<VisibleEdge>,
    pub(super) dash_scaled: Vec<f32>,
    pub(super) trim_pts: Vec<[f32; 2]>,
    pub(super) projected: Vec<(Vec<[f32; 2]>, bool)>,
    pub(super) path: Path,
}

impl EdgeScratch {
    fn clear_and_cap(&mut self, cap: usize) -> usize {
        clear_and_cap_vec(&mut self.endpoints, cap) | clear_and_cap_vec(&mut self.slot_keys, cap)
            | clear_and_cap_vec(&mut self.slots, cap) | clear_and_cap_vec(&mut self.visible_edges, cap)
            | clear_and_cap_vec(&mut self.dash_scaled, cap) | clear_and_cap_vec(&mut self.trim_pts, cap)
            | clear_and_cap_vec(&mut self.projected, cap) | clear_and_cap_vec(&mut self.path.subpaths, cap)
    }
}

/// Reusable `'static` scratch shared across live-shape sync, group layout, and edge hit-testing.
#[derive(Default)]
pub(super) struct NodeGraphScratch {
    pub(super) index: NodeIndex,
    pub(super) layout: LayoutScratch,
    pub(super) edge: EdgeScratch,
}

impl NodeGraphScratch {
    fn clear_and_cap(&mut self, vec_cap: usize, bucket_cap: usize) -> bool {
        (self.index.clear_and_cap(bucket_cap) | self.layout.clear_and_cap(vec_cap) | self.edge.clear_and_cap(vec_cap)) > 0
    }
}

/// Resolves each edge's `(from_idx, to_idx)` once, or `(EMPTY_SLOT, EMPTY_SLOT)` if absent.
pub(super) fn resolve_edge_endpoints_into(
    edges: &[GraphEdge], nodes: &[GraphNode], index: &NodeIndex, endpoints: &mut Vec<(usize, usize)>,
) {
    endpoints.clear();
    endpoints.extend(edges.iter().map(|e| match (index.get(nodes, &e.from.node), index.get(nodes, &e.to.node)) {
        (Some(u), Some(v)) => (u, v),
        _ => (EMPTY_SLOT, EMPTY_SLOT),
    }));
}

thread_local! {
    pub(super) static NODE_GRAPH_SCRATCH: RefCell<Option<NodeGraphScratch>> = const { RefCell::new(None) };
    pub(super) static REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    pub(super) static HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn take_parked_scratch() -> Option<NodeGraphScratch> {
    NODE_GRAPH_SCRATCH.try_with(|c| c.try_borrow_mut().ok().and_then(|mut s| s.take())).ok().flatten()
}

fn park_scratch(scratch: NodeGraphScratch, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    NODE_GRAPH_SCRATCH.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut()
            && slot.is_none()
            && REST_EPOCH.try_with(Cell::get).unwrap_or(stale) == expected_epoch
        {
            *slot = incoming.take();
        }
    }).ok();
    drop(incoming);
}

pub(super) fn trim_node_graph_scratch() {
    let epoch = REST_EPOCH
        .try_with(|e| { let next = e.get().wrapping_add(1); e.set(next); next })
        .ok();
    let Some(mut scratch) = take_parked_scratch() else { return };
    if let Some(epoch) = epoch && scratch.clear_and_cap(ACTIVE_TRIM_CAP, ACTIVE_TRIM_BUCKET_CAP) {
        park_scratch(scratch, epoch);
    }
}

pub(super) fn release_node_graph_scratch() {
    REST_EPOCH.try_with(|e| e.set(e.get().wrapping_add(1))).ok();
    drop(take_parked_scratch());
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(trim_node_graph_scratch);
    register_thread_rest_hook(release_node_graph_scratch);
}

/// RAII guard carrying the per-checkout `rest_epoch` so buffers taken before a trim or rest are
/// discarded on drop instead of repopulating the TLS slot.
pub(super) struct NodeGraphScratchGuard {
    pub(super) scratch: NodeGraphScratch,
    rest_epoch: u64,
}

impl NodeGraphScratchGuard {
    pub(super) fn checkout() -> Self {
        if !HOOKS_REGISTERED.try_with(|flag| flag.replace(true)).unwrap_or(true) {
            register_hooks();
        }
        let rest_epoch = REST_EPOCH.try_with(Cell::get).unwrap_or(0);
        let scratch = match take_parked_scratch() {
            Some(mut parked) => { parked.clear_and_cap(usize::MAX, usize::MAX); parked }
            None => NodeGraphScratch::default(),
        };
        Self { scratch, rest_epoch }
    }
}

impl Drop for NodeGraphScratchGuard {
    fn drop(&mut self) {
        if std::thread::panicking() { return; }
        let stale = self.rest_epoch.wrapping_add(1);
        if REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.rest_epoch { return; }
        let mut scratch = std::mem::take(&mut self.scratch);
        if scratch.clear_and_cap(MAX_RETAINED_CAP, MAX_RETAINED_BUCKET_CAP) {
            park_scratch(scratch, self.rest_epoch);
        }
    }
}

/// Runs `f` with a cleared [`NodeGraphScratch`] taken from TLS, or a fresh fallback on re-entry,
/// borrow contention, or TLS teardown.
pub(super) fn with_node_graph_scratch<R>(f: impl FnOnce(&mut NodeGraphScratch) -> R) -> R {
    let mut guard = NodeGraphScratchGuard::checkout();
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}
