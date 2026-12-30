//! Camera transforms, bounds, viewport culling, and world-space port/edge resolution on
//! [`NodeGraphState`].

use std::collections::HashMap;

use rune::{Path, Tx};

use super::geometry::{
    edge_midpoint, edge_path, has_ancestor_in, path_midpoint, port_local_anchor_for_size,
    port_local_anchor_with_side, rects_intersect, resolve_world_position,
};
use super::groups::compute_effective_rects;
use super::machine::NodeGraphPhase;
use super::routing::{EdgeSlot, routed_multigraph_path, slot_for_edge};
use super::scratch::NodeIndex;
use super::state::NodeGraphState;
use super::types::{GraphEdge, GraphNodeId, GraphPortId, PortEndpoint, PortSide, ViewportSnapshot};
use crate::zoom_pan::{CanvasBounds, ZoomPan, ZoomPanGeom, ZoomPanView};

impl NodeGraphState {
    pub(crate) fn custom_edge_path(
        &self,
        edge: &GraphEdge,
        from_world: [f32; 2],
        from_side: PortSide,
        to_world: [f32; 2],
        to_side: PortSide,
    ) -> Option<Path> {
        let router = self.edge_router.as_ref()?;
        router(from_world, from_side, to_world, to_side, edge)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn routed_edge_path_with_slot(
        &self,
        edge: &GraphEdge,
        from_world: [f32; 2],
        from_side: PortSide,
        from_rect: [f32; 4],
        to_world: [f32; 2],
        to_side: PortSide,
        to_rect: [f32; 4],
        slot: Option<EdgeSlot>,
    ) -> Option<Path> {
        if let Some(custom) = self.custom_edge_path(edge, from_world, from_side, to_world, to_side)
        {
            return Some(custom);
        }
        if !self.edge_routing.is_multigraph() {
            return None;
        }
        let slot = slot.unwrap_or_else(|| slot_for_edge(&self.edges, edge));
        routed_multigraph_path(
            self.edge_routing,
            edge,
            slot,
            from_world,
            from_side,
            from_rect,
            to_world,
            to_side,
            to_rect,
        )
    }

    /// Resolves the world-space [`Path`] for `edge`, consulting any custom edge router first, then
    /// the configured [`EdgeRouting`](super::EdgeRouting) policy, and finally [`edge_path`] for
    /// `edge.style`.
    pub fn resolve_edge_path(&self, edge: &GraphEdge) -> Option<Path> {
        let rects = self.compute_effective_rects();
        let index = self.node_index_map();
        let &from_idx = index.get(&edge.from.node)?;
        let &to_idx = index.get(&edge.to.node)?;
        let (from_w, from_side) = self.port_world_pos_with_rects(&index, &rects, &edge.from)?;
        let (to_w, to_side) = self.port_world_pos_with_rects(&index, &rects, &edge.to)?;
        Some(
            self.routed_edge_path_with_slot(
                edge,
                from_w,
                from_side,
                rects[from_idx],
                to_w,
                to_side,
                rects[to_idx],
                None,
            )
            .unwrap_or_else(|| edge_path(edge.style, from_w, from_side, to_w, to_side)),
        )
    }

    /// Computes the world-space visual midpoint for `edge`, consulting any custom edge router and
    /// configured [`EdgeRouting`](super::EdgeRouting) policy.
    pub fn resolve_edge_midpoint(&self, edge: &GraphEdge) -> Option<[f32; 2]> {
        let rects = self.compute_effective_rects();
        let index = self.node_index_map();
        self.resolve_edge_midpoint_with_rects(&index, &rects, edge)
    }

    /// Underlying unbounded [`ZoomPan`] camera.
    pub fn camera(&self) -> &ZoomPan {
        &self.camera
    }

    /// Mutable reference to the underlying unbounded [`ZoomPan`] camera.
    pub fn camera_mut(&mut self) -> &mut ZoomPan {
        &mut self.camera
    }

    /// Current camera scale factor (`1.0` = natural size).
    pub fn scale(&self) -> f32 {
        self.camera.scale()
    }

    /// Captures the current camera view for persistence or undo/redo.
    pub fn viewport_snapshot(&self) -> ViewportSnapshot {
        ViewportSnapshot { view: self.camera.view() }
    }

    /// Restores a previously captured [`ViewportSnapshot`].
    pub fn restore_viewport(&mut self, snapshot: ViewportSnapshot, tx: &mut Tx) {
        self.camera.set_view(snapshot.view, tx);
        self.sync_live_shapes();
    }

    /// Converts a viewport-space point (relative to pane top-left) into world coordinates.
    pub fn screen_to_world(&self, at: [f32; 2]) -> [f32; 2] {
        self.camera.screen_to_world(at)
    }

    /// Converts a world-space point into viewport coordinates (relative to pane top-left).
    pub fn world_to_screen(&self, at: [f32; 2]) -> [f32; 2] {
        self.camera.world_to_screen(at)
    }

    /// Computes a node's committed world-space top-left position (resolving parent chains safely).
    pub fn world_position(&self, id: &GraphNodeId) -> Option<[f32; 2]> {
        resolve_world_position(&self.nodes, id)
    }

    /// Computes effective world-space rectangles `[x, y, w, h]` for every node in `self.nodes`
    /// order, deriving auto-sized group bounds bottom-up from non-dragged members.
    pub(crate) fn compute_effective_rects(&self) -> Vec<[f32; 4]> {
        compute_effective_rects(&self.nodes, &self.group_layouts, &self.phase)
    }

    pub(crate) fn node_index_map(&self) -> HashMap<&GraphNodeId, usize> {
        self.nodes.iter().enumerate().map(|(i, n)| (&n.id, i)).collect()
    }

    pub(super) fn port_world_pos_at_idx(
        &self,
        rects: &[[f32; 4]],
        node_idx: usize,
        port_id: &GraphPortId,
    ) -> Option<([f32; 2], PortSide)> {
        let rect = rects[node_idx];
        let (local, side) = port_local_anchor_with_side(&self.nodes[node_idx], [rect[2], rect[3]], port_id)?;
        Some(([rect[0] + local[0], rect[1] + local[1]], side))
    }

    pub(super) fn port_world_pos_with_index(
        &self,
        index: &NodeIndex,
        rects: &[[f32; 4]],
        endpoint: &PortEndpoint,
    ) -> Option<([f32; 2], PortSide)> {
        let idx = index.get(&self.nodes, &endpoint.node)?;
        self.port_world_pos_at_idx(rects, idx, &endpoint.port)
    }

    pub(crate) fn port_world_pos_with_rects(
        &self,
        index: &HashMap<&GraphNodeId, usize>,
        rects: &[[f32; 4]],
        endpoint: &PortEndpoint,
    ) -> Option<([f32; 2], PortSide)> {
        let &idx = index.get(&endpoint.node)?;
        self.port_world_pos_at_idx(rects, idx, &endpoint.port)
    }

    pub(crate) fn resolve_edge_midpoint_with_rects(
        &self,
        index: &HashMap<&GraphNodeId, usize>,
        rects: &[[f32; 4]],
        edge: &GraphEdge,
    ) -> Option<[f32; 2]> {
        let &from_idx = index.get(&edge.from.node)?;
        let &to_idx = index.get(&edge.to.node)?;
        let (from_w, from_side) = self.port_world_pos_with_rects(index, rects, &edge.from)?;
        let (to_w, to_side) = self.port_world_pos_with_rects(index, rects, &edge.to)?;
        if let Some(routed) = self.routed_edge_path_with_slot(
            edge,
            from_w,
            from_side,
            rects[from_idx],
            to_w,
            to_side,
            rects[to_idx],
            None,
        ) {
            Some(
                path_midpoint(&routed)
                    .unwrap_or_else(|| [(from_w[0] + to_w[0]) * 0.5, (from_w[1] + to_w[1]) * 0.5]),
            )
        } else {
            Some(edge_midpoint(edge.style, from_w, from_side, to_w, to_side))
        }
    }

    /// Computes a node's rendered world-space rectangle `[x, y, width, height]`, accounting for
    /// active drags and bottom-up auto-sized group refitting.
    pub fn effective_node_rect(&self, id: &GraphNodeId) -> Option<[f32; 4]> {
        let idx = self.nodes.iter().position(|n| &n.id == id)?;
        let rects = self.compute_effective_rects();
        rects.get(idx).copied()
    }

    /// Computes a node's rendered world-space top-left position including any active drag offset
    /// and live group refit.
    pub fn effective_world_position(&self, id: &GraphNodeId) -> Option<[f32; 2]> {
        self.effective_node_rect(id).map(|r| [r[0], r[1]])
    }

    pub(crate) fn is_node_actively_dragged(&self, id: &GraphNodeId) -> bool {
        self.active_drag_delta_for(id).is_some()
    }

    pub(crate) fn active_drag_delta_for(&self, id: &GraphNodeId) -> Option<[f32; 2]> {
        if let NodeGraphPhase::DraggingNodes { origins, delta, moved: true, .. } = &self.phase {
            let direct = origins.iter().any(|(nid, _)| nid == id);
            if direct
                || has_ancestor_in(&self.nodes, id, |aid| {
                    origins.iter().any(|(nid, _)| nid == aid)
                })
            {
                return Some(*delta);
            }
        }
        None
    }

    /// Computes a port's world-space anchor position (accounting for active node drags and live
    /// auto-sized group bounds).
    pub fn port_world_position(&self, endpoint: &PortEndpoint) -> Option<[f32; 2]> {
        let node = self.node(&endpoint.node)?;
        let rect = self.effective_node_rect(&endpoint.node)?;
        let local = port_local_anchor_for_size(node, [rect[2], rect[3]], &endpoint.port)?;
        Some([rect[0] + local[0], rect[1] + local[1]])
    }

    /// World-space bounding box `[x, y, width, height]` containing all nodes, or `None` when empty.
    pub fn graph_bounds(&self) -> Option<[f32; 4]> {
        Self::bounds_of_rects(self.compute_effective_rects())
    }

    /// World-space bounding box containing currently selected nodes, or `None` when none selected.
    pub fn selection_bounds(&self) -> Option<[f32; 4]> {
        if self.selected_nodes.is_empty() {
            return None;
        }
        self.bounds_of(self.selected_nodes.iter())
    }

    fn bounds_of<'a>(&self, ids: impl IntoIterator<Item = &'a GraphNodeId>) -> Option<[f32; 4]> {
        let rects = self.compute_effective_rects();
        let index = self.node_index_map();
        Self::bounds_of_rects(
            ids.into_iter().filter_map(|id| index.get(id).map(|&idx| rects[idx])),
        )
    }

    fn bounds_of_rects(rects: impl IntoIterator<Item = [f32; 4]>) -> Option<[f32; 4]> {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut any = false;
        for [x, y, w, h] in rects {
            let (x2, y2) = (x + w, y + h);
            if !(x.is_finite() && y.is_finite() && x2.is_finite() && y2.is_finite()) {
                continue;
            }
            any = true;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x2);
            max_y = max_y.max(y2);
        }
        any.then_some([
            min_x,
            min_y,
            (max_x - min_x).clamp(1.0, f32::MAX),
            (max_y - min_y).clamp(1.0, f32::MAX),
        ])
    }

    /// World-space rectangle `[x, y, w, h]` visible in `viewport`, inflated by `overscan` world
    /// points on each side.
    pub fn visible_world_rect(&self, viewport: [f32; 2], overscan: f32) -> [f32; 4] {
        let tl = self.screen_to_world([0.0, 0.0]);
        let br = self.screen_to_world(viewport);
        let pad = if overscan.is_finite() { overscan.max(0.0) } else { 0.0 };
        let min_x = tl[0].min(br[0]) - pad;
        let min_y = tl[1].min(br[1]) - pad;
        let max_x = tl[0].max(br[0]) + pad;
        let max_y = tl[1].max(br[1]) + pad;
        [min_x, min_y, (max_x - min_x).max(0.0), (max_y - min_y).max(0.0)]
    }

    /// Returns IDs of nodes whose bounding boxes intersect the overscanned visible viewport, in
    /// back-to-front draw order.
    pub fn visible_node_ids(&self, viewport: [f32; 2], overscan: f32) -> Vec<GraphNodeId> {
        let vis = self.visible_world_rect(viewport, overscan);
        let rects = self.compute_effective_rects();
        self.nodes
            .iter()
            .zip(rects)
            .filter(|(_, rect)| rects_intersect(*rect, vis))
            .map(|(node, _)| node.id.clone())
            .collect()
    }

    /// Fits the camera around all nodes in the graph, or resets to origin at scale `1.0` if empty.
    pub fn fit_graph(&mut self, tx: &mut Tx) {
        if let Some(bounds) = self.graph_bounds() {
            self.camera.fit_rect(bounds, tx);
        } else {
            self.camera.set_view(ZoomPanView::Held { scale: 1.0, pan: [0.0, 0.0] }, tx);
        }
        self.sync_live_shapes();
    }

    /// Fits the camera around the currently selected nodes (falls back to `fit_graph` when empty).
    pub fn fit_selection(&mut self, tx: &mut Tx) {
        if let Some(bounds) = self.selection_bounds() {
            self.camera.fit_rect(bounds, tx);
            self.sync_live_shapes();
        } else {
            self.fit_graph(tx);
        }
    }

    /// Zooms and centres the camera on the world-space rectangle `rect` (`[x, y, width, height]`),
    /// allowing the scale to grow above `1.0` within the configured `min_scale..=max_scale`
    /// bounds.
    ///
    /// Non-finite or non-positive-area rectangles are ignored.
    pub fn zoom_to_rect(&mut self, rect: [f32; 4], tx: &mut Tx) {
        if !rect.iter().all(|v| v.is_finite()) || rect[2] <= 0.0 || rect[3] <= 0.0 {
            return;
        }
        let mut geom = self.camera.geom();
        geom.grows = true;
        let (scale, pan) = geom.fit_rect_rotated(rect, self.camera.rotation());
        self.camera.set_view(ZoomPanView::Held { scale, pan }, tx);
        self.sync_live_shapes();
    }

    /// Returns whether the one-shot box-zoom tool is currently armed.
    pub fn box_zoom_mode(&self) -> bool {
        self.box_zoom_mode
    }

    /// Arms or disarms the one-shot box-zoom tool.
    ///
    /// While armed, the next primary pointer drag on the background or a node draws a zoom marquee
    /// and automatically exits box-zoom mode on commit, a tiny (`< 8` pt) drag, cancellation, or
    /// `Escape`.
    pub fn set_box_zoom_mode(&mut self, enabled: bool) {
        self.box_zoom_mode = enabled;
    }

    /// Measures and records an unbounded camera geometry for `viewport`.
    pub fn measure_viewport(
        &self,
        viewport: [f32; 2],
        padding: f32,
        min_scale: f32,
        max_scale: f32,
    ) -> (f32, [f32; 2]) {
        self.camera.measure(ZoomPanGeom {
            content: [1.0, 1.0],
            viewport,
            padding: padding.max(0.0),
            min_scale,
            max_scale,
            grows: false,
            bounds: CanvasBounds::Unbounded,
        })
    }
}