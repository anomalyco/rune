//! Thin presented-coordinate hit-test wrappers forwarding directly to the spatial/base-hit
//! helpers on [`RuntimeCore`].

use rune_motion::NodeId;

#[cfg(target_os = "windows")]
use super::grid::GridKind;
use crate::runtime::RuntimeCore;

impl RuntimeCore {
    #[inline(always)]
    #[doc(hidden)] pub fn has_retained_help_hits(&self) -> bool {
        false
    }

    #[inline(always)]
    #[doc(hidden)] pub fn unified_drop_seq(&self, seq: usize, _drop_idx: usize) -> usize {
        seq
    }

    /// Shifts base node edges `[x0, y0, x1, y1]` by the active spatial offset.
    #[inline(always)]
    #[doc(hidden)] pub fn offset_rect_for_presented(&self, i: usize, r: [f32; 4]) -> [f32; 4] {
        self.spatial_offset_edges(i, r)
    }

    /// Shifts base node rect `[x, y, w, h]` by the active spatial offset.
    #[inline(always)]
    #[doc(hidden)] pub fn offset_xywh_for_presented(&self, i: usize, r: [f32; 4]) -> [f32; 4] {
        self.spatial_offset_xywh(i, r)
    }

    /// Shifts base node origin `(x0, y0)` by the active spatial offset.
    #[inline(always)]
    #[doc(hidden)] pub fn presented_origin_for(&self, i: usize, x0: f32, y0: f32) -> [f32; 2] {
        self.spatial_offset_point(i, x0, y0)
    }

    /// Adjusts logical-point clip `clip_pt` for node `i` using the active spatial clip chain.
    #[inline(always)]
    #[doc(hidden)] pub fn presented_clip_for(&self, i: usize, clip_pt: [f32; 4], include_self: bool) -> [f32; 4] {
        self.spatial_clip_for_node(i, clip_pt, include_self)
    }

    /// Retains only node indices in `nodes` whose `NodeId` is a live hit target in `hit.hits`,
    /// preserving order without allocating temporary `Vec`s.
    #[inline(always)]
    #[doc(hidden)] pub fn retain_live_hit_nodes(&self, nodes: &mut Vec<usize>) {
        nodes.retain(|&i| self.has_base_hit_id(self.tree.node(i).id));
    }

    /// Visits base `hit.hits` entries in forward and (optionally) reverse order for Win32
    /// window-drag source matching.
    #[cfg(target_os = "windows")]
    #[inline(always)]
    #[doc(hidden)] pub fn visit_window_drag_source_hits<S>(
        &self,
        mut state: S,
        mut scan_fwd: impl FnMut(&mut S, usize, NodeId, [f32; 4]),
        mut prepare_rev: impl FnMut(&mut S, usize) -> Option<usize>,
        mut scan_rev: impl FnMut(&mut S, usize, NodeId, [f32; 4]),
    ) -> S {
        let slice = self.hit.hits();
        for (idx, &(id, r)) in slice.iter().enumerate() { scan_fwd(&mut state, idx, id, r); }
        let Some(min_idx) = prepare_rev(&mut state, slice.len()) else { return state };
        for (idx, &(id, r)) in slice.iter().enumerate().skip(min_idx).rev() { scan_rev(&mut state, idx, id, r); }
        state
    }

    /// Resolves the Win32 non-client drag hit kind at window coordinates `(x, y)`, using
    /// `SpatialGrid` (with 1-ULP cell-boundary safety for non-power-of-two zoom) instead of
    /// cloning hit lists.
    #[cfg(target_os = "windows")]
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)] pub fn window_drag_hit_at(&self, x: f32, y: f32) -> crate::runtime::DragHitKind {
        use crate::runtime::DragHitKind;
        let exempt_only = self.has_window_modal();
        if exempt_only && !self.has_modal_exempt() { return DragHitKind::Client; }
        let zoom = self.zoom();
        if !(zoom > 0.0 && zoom.is_finite()) { return DragHitKind::Client; }
        let (vx, vy) = (x / zoom, y / zoom);
        let exact_zoom = zoom == 1.0 || (vx * zoom == x && vy * zoom == y);
        let safe_hit_grid = if self.paint.spatial.is_active() {
            exact_zoom
        } else if exact_zoom || !self.should_use_grid(self.hit.hits.len(), vx, vy) {
            true
        } else {
            self.ensure_grid(GridKind::Hits, &self.hit.hits, |&e| e);
            self.hit.grids.borrow().as_deref().is_some_and(|g| g.hits.cell_safe_for_ulp(vx, vy))
        };
        let mut hit_pred = |unified_k: usize, id: NodeId, r: [f32; 4]| {
            let i = self.tree.slot_of_id(id)?;
            if self.subtree_exiting(i) || !self.allowed(i) { return None; }
            let rect = self.to_window(self.hit_screen_rect(id, r));
            (rect[2] > rect[0] && rect[3] > rect[1] && crate::overlay::options::contains(rect, x, y))
                .then_some((unified_k, i))
        };
        let top = if safe_hit_grid {
            self.find_base_hit_index_at(vx, vy, &mut hit_pred)
        } else {
            self.hit.hits.iter().enumerate().rev().find_map(|(k, &(id, r))| hit_pred(k, id, r))
        };
        let Some((hit_k, hit_i)) = top else {
            return DragHitKind::Client;
        };
        if !self.win32_bare_drag_region(hit_i) || (exempt_only && !self.is_modal_exempt(hit_i)) { return DragHitKind::Client; }
        let hit = DragHitKind::Caption {
            double_click: self.tree.node(hit_i).window_drag() == crate::el::WindowDrag::Drag,
        };
        if !self.hit.has_help_hits() { return hit; }
        let mut help_pred = |hid: NodeId, hr: [f32; 4], link: Option<usize>| {
            let Some(j) = self.tree.slot_of_id(hid) else { return false };
            if self.subtree_exiting(j) || !self.allowed(j) || self.win32_bare_drag_region(j) || self.help_text(j, link).is_none() {
                return false;
            }
            let rect = self.to_window(self.hit_screen_rect(hid, hr));
            rect[2] > rect[0] && rect[3] > rect[1] && crate::overlay::options::contains(rect, x, y)
        };
        let safe_help_grid = if self.paint.spatial.is_active() {
            exact_zoom
        } else if exact_zoom || !self.should_use_grid(self.hit.help_hits.len(), vx, vy) {
            true
        } else {
            self.ensure_grid(GridKind::Help, &self.hit.help_hits, |&(id, r, _, _)| (id, r));
            self.hit.grids.borrow().as_deref().is_some_and(|g| g.help.cell_safe_for_ulp(vx, vy))
        };
        let covered_by_help = if safe_help_grid {
            self.top_help_at(vx, vy, &mut help_pred).is_some_and(|(_, seq, _)| seq > hit_k)
        } else {
            self.hit.help_hits.iter().rev()
                .find(|&&(id, r, _, link)| help_pred(id, r, link))
                .is_some_and(|&(_, _, seq, _)| seq > hit_k)
        };
        if covered_by_help { DragHitKind::Client } else { hit }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_retained_node_hit_at(&self, _id: NodeId, _x: f32, _y: f32) -> Option<bool> {
        None
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn for_each_live_hit_id_oracle(&self, mut f: impl FnMut(NodeId)) {
        for &(id, _) in &self.hit.hits { f(id); }
    }
}
