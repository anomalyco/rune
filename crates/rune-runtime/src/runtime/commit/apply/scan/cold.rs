//! Outlined cold branches for [`super`] tree scanning and layer-order dependency snapshotting.
//!
//! Keeps rare-flag recording, trim/rest accounting, scale-track spans, hidden/concealed scroll
//! resets, non-preorder growth lookup, virtual-cull retirement, secure concealing detection,
//! fitted-window vertical riding, versioned-shape carry, and `above`/portal dependency snapshots
//! out of line so steady-state `scan_new_tree` and `sync_scroll_viewports` paths stay compact.

use super::*;

#[derive(Clone, Copy)]
pub(super) struct FitRide {
    pub(super) ride: f32, pub(super) shift: f32,
    pub(super) anchor_unchanged: bool, pub(super) first: bool,
}

pub(super) struct ShapeCarryCtx<'a> {
    pub(super) nodes: &'a [Node], pub(super) node_index: &'a NodeIndex,
    pub(super) scene: &'a mut Scene, pub(super) paint: &'a mut crate::runtime::paint_state::PaintState,
}

impl TreeScanSummary {
    #[cold] #[inline(never)]
    pub(super) fn rest_cold(&mut self) {
        for v in self.sparse_lists_mut() { crate::runtime::rest::shrink_vec(v, 16); }
        self.flags.rest();
        self.node_lists.rest();
    }

    #[cold] #[inline(never)]
    pub(super) fn rest_clear_cold(&mut self) {
        self.invalidate();
        for v in self.sparse_lists_mut() { crate::runtime::rest::shrink_clear(v, 16); }
        self.flags.rest_clear();
        self.node_lists.rest_clear();
    }

    #[cold] #[inline(never)]
    pub(super) fn estimated_bytes_cold(&self) -> usize {
        [
            &self.scroll, &self.hold_landing, &self.growth, &self.time_scale, &self.revealed,
            &self.matched_or_loop, &self.reveal_text, &self.virtual_list, &self.scale_track,
            &self.instant_animated, &self.unkeyed_out_of_flow, &self.mount_whole, &self.sticky,
        ]
        .into_iter()
        .map(|v| v.capacity() * size_of::<usize>())
        .sum::<usize>()
            + self.flags.estimated_bytes()
            + self.node_lists.estimated_bytes()
    }

    #[cold] #[inline(never)]
    pub(super) fn record_node_rare_cold(&mut self, i: usize, r: &types::NodeRare) -> bool {
        if r.matched.is_some() || r.looping.is_some() { self.matched_or_loop.push(i); }
        if r.mount_whole { self.mount_whole.push(i); }
        if r.sticky.is_some() { self.sticky.push(i); }
        r.enter_in_instant
    }

    #[cold] #[inline(never)]
    pub(super) fn record_vis_rare_cold(&mut self, i: usize, vr: &crate::el::VisualRare) -> bool {
        if vr.hold_landing { self.hold_landing.push(i); }
        vr.reflow_motion
    }
}

#[cold] #[inline(never)]
pub(super) fn propagate_virtual_mount_range_cold(nodes: &mut [Node], scene: &Scene, start: usize, end: usize) {
    for i in start..end { propagate_virtual_mount_at(nodes, scene, i); }
}

#[cold] #[inline(never)]
pub(super) fn sync_scale_tracks_sparse_cold(
    scale_track: &[usize], nodes: &mut [Node], span: &memo_reuse::CleanApplySpan, out: &mut Vec<usize>,
) {
    let old_end = span.old_start + span.len;
    let lo = scale_track.partition_point(|&i| i < span.old_start);
    for &oi in &scale_track[lo..] {
        if oi >= old_end { break; }
        let ni = span.new_start + (oi - span.old_start);
        nodes[ni].set_scale_track(true);
        out.push(ni);
    }
}

#[cold] #[inline(never)]
pub(super) fn sync_scale_tracks_fallback_cold(
    old_nodes: &[Node], nodes: &mut [Node], span: &memo_reuse::CleanApplySpan, out: &mut Vec<usize>,
) {
    for k in 0..span.len {
        let on = old_nodes[span.old_start + k].scale_track();
        nodes[span.new_start + k].set_scale_track(on);
        if on { out.push(span.new_start + k); }
    }
}

#[cold] #[inline(never)]
pub(super) fn reset_hidden_scroll_cold(e: &mut ScrollState) {
    e.fold_range = None;
    e.halt();
    e.spring = None;
    e.x.motion = XMotion::Rest;
    e.clear_fling_axis(0);
    e.clear_fling_axis(1);
    e.still();
}

#[cold] #[inline(never)]
pub(super) fn reset_concealed_scroll_cold(e: &mut ScrollState, viewport: (f32, f32)) {
    e.offset = 0.0;
    e.halt();
    e.max = 0.0;
    e.held = false;
    e.fold_range = None;
    e.clear_fling_axis(0);
    e.clear_fling_axis(1);
    e.still();
    e.snap_phase.step(SnapEvent::Concealed);
    e.slack = scroll_bottom::Slack::landed(viewport);
    e.x = AxisScroll::default();
    e.prev_layout_overflow = None;
    e.paint_drawn_y = 0.0;
    e.paint_exact_y = 0.0;
    e.paint_scroll_idx = None;
}

#[cold] #[inline(never)]
pub(super) fn growth_child_instant_non_preorder_cold(nodes: &[Node], scroll_idx: usize) -> bool {
    nodes[scroll_idx + 1..]
        .iter()
        .take_while(|m| m.parent() >= Some(scroll_idx))
        .find(|m| m.parent() == Some(scroll_idx) && m.cold.get().is_some_and(|c| c.growth.is_some()))
        .is_some_and(|m| m.instant_changes())
}

#[cold] #[inline(never)]
pub(super) fn retire_virtual_culled_cold(
    virtual_culled: &HashSet<String>,
    old_nodes: &[Node],
    path_ids: &HashMap<types::NodePath, NodeId>,
    scene: &mut Scene,
    grows: &mut HashMap<NodeId, GrowTrack>,
    culled_scratch: &mut Vec<bool>,
    mut landed: Option<&mut crate::runtime::motion::landed::Landed>,
) {
    let mut retire_one = |path: &str, id: NodeId| {
        if let Some(l) = landed.as_mut() {
            l.note_gone(path, rune_motion::Intent::TRANSITION | rune_motion::Intent::OPACITY);
        }
        scene.unmount(id);
        grows.remove(&id);
    };
    culled_scratch.clear();
    culled_scratch.resize(old_nodes.len(), false);
    for (i, n) in old_nodes.iter().enumerate() {
        if virtual_culled.contains(n.path.as_str()) || n.parent().is_some_and(|p| culled_scratch[p]) {
            culled_scratch[i] = true;
            retire_one(n.path.as_str(), n.id);
        }
    }
    for path in virtual_culled {
        if let Some(id) = path_ids.get(path.as_str()) {
            retire_one(path.as_str(), *id);
        }
    }
}

#[cold] #[inline(never)]
pub(super) fn detect_concealing_cold(old_nodes: &[Node], nodes: &[Node], concealed: &mut Vec<bool>) -> bool {
    let revealed: HashSet<_> = old_nodes.iter().filter(|n| is_revealed_node(n)).map(|n| n.id).collect();
    if revealed.is_empty() { return false; }
    concealed.resize(nodes.len(), false);
    for (i, n) in nodes.iter().enumerate() {
        let hidden_now = n.input.as_ref().is_some_and(|input| input.edit.is_hidden_multiline())
            || (n.input.is_none() && n.text().is_some_and(|t| t.redacted && !t.cold.secure_revealed));
        if hidden_now && revealed.contains(&n.id) { concealed[i] = true; }
    }
    mark_ancestors(nodes, concealed);
    concealed.iter().any(|&hidden| hidden)
}

#[cold] #[inline(never)]
pub(super) fn sync_fit_ride_cold(
    nodes: &[Node],
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    scene: &mut Scene,
    fit: FitRide,
    rides_y: &mut Vec<bool>,
) {
    let has_virtuals = !virtuals.is_empty();
    if fit.ride != 0.0 && nodes.len() > 1 {
        rides_y.resize(nodes.len(), false);
        for idx in 1..nodes.len() {
            let Some(p) = nodes[idx].parent() else { continue };
            if (p == 0 || rides_y[p])
                && nodes[p].growth.is_none()
                && (!has_virtuals || !virtuals.contains_key(nodes[p].path.as_str()))
                && nodes[idx].in_row() != RowLayout::Snaps
                && nodes[idx].above.is_none()
            {
                rides_y[idx] = true;
            }
        }
    }
    if fit.ride != 0.0 || !fit.anchor_unchanged {
        for (idx, node) in nodes.iter().enumerate().skip(1) {
            let id = node.id;
            if scene.contains(id) {
                let factor = if rides_y.get(idx).copied().unwrap_or(false) { fit.ride } else { 0.0 };
                scene.set_ride_vertical(id, factor);
            }
        }
    }
    if !fit.first
        && fit.shift != 0.0
        && let Some(root) = nodes.first()
        && scene.contains(root.id)
        && !matches!(scene.phase(root.id), Some(PresencePhase::Exiting { .. }))
    {
        scene.translate_root_y(root.id, fit.shift);
    }
}

#[cold] #[inline(never)]
pub(super) fn carry_versioned_shapes_cold(
    versioned_shape_nodes: &[usize], old_nodes: &[Node], range: Option<(usize, usize)>, ctx: ShapeCarryCtx<'_>,
) {
    for &old_i in versioned_shape_nodes {
        let local = if let Some((start, end)) = range {
            if old_i < start || old_i >= end { continue; }
            old_i - start
        } else {
            old_i
        };
        let Some(old) = old_nodes.get(local) else { continue };
        let Some(old_sb) = old.vis.shape_builder.as_ref() else { continue };
        // Exiting nodes still paint their link. Only a surviving node can drop it here.
        let Some(&new_i) = ctx.node_index.get(&old.id) else { continue };
        let new_sb = ctx.nodes[new_i].vis.shape_builder.as_ref();
        if old_sb.link().is_some() && new_sb.is_none_or(|b| b.link().is_none()) {
            ctx.scene.store_mut().remove(old.id, P_SHAPE_MIX);
        }
        if let Some(new_sb) = new_sb && new_sb.carry_last_painted_from(old_sb) {
            let local_rev = crate::runtime::hooks::paint::carry_painted_rev_epoch(
                ctx.paint, old.id, old.epoch, ctx.nodes[new_i].epoch,
            );
            if std::rc::Rc::strong_count(new_sb) == 1 { new_sb.sync_carried_painted_rev(local_rev); }
        }
    }
}

#[inline]
fn pack_dep(idx: usize) -> Option<u32> {
    u32::try_from(idx).ok().filter(|&v| v != u32::MAX)
}

impl RuntimeCore {
    /// Snapshots the sorted `(node_idx, anchor_dep, boundary_dep, owner_dep)` tuples read by
    /// `PaintState::update_layer_paint_order` for `above` and portal nodes when `prev_summary`
    /// matches and at most `LAYER_ORDER_DEP_CAP` such nodes exist (with no exiting nodes).
    #[cold] #[inline(never)]
    pub(super) fn snapshot_layer_order_deps_cold(&mut self, present_len: usize) -> Option<(LayerOrderDeps, u8)> {
        const NONE: u32 = u32::MAX;
        let (overlays_len, backdrops_len, portals_len) = {
            let summary = &self.commit.apply_scratch.prev_summary;
            if !summary.matches(
                self.tree.nodes_gen(), present_len, self.tree.nodes.len(), self.tree.nodes.as_ptr() as usize,
            ) {
                return None;
            }
            (summary.flags.above_overlays.len(), summary.flags.above_backdrops.len(), summary.flags.portal_roots.len())
        };
        let mut indices = [0usize; LAYER_ORDER_DEP_CAP];
        let (mut len, mut key_lookups) = (0usize, 0usize);
        {
            let f = &self.commit.apply_scratch.prev_summary.flags;
            let (a, b, c) = (f.above_overlays.as_slice(), f.above_backdrops.as_slice(), f.portal_roots.as_slice());
            let (mut ia, mut ib, mut ic) = (0usize, 0usize, 0usize);
            while ia < overlays_len || ib < backdrops_len || ic < portals_len {
                let next = [a.get(ia).copied(), b.get(ib).copied(), c.get(ic).copied()].into_iter().flatten().min()?;
                if a.get(ia) == Some(&next) { ia += 1; }
                if b.get(ib) == Some(&next) { ib += 1; }
                if c.get(ic) == Some(&next) { ic += 1; }
                if len >= LAYER_ORDER_DEP_CAP { return None; }
                indices[len] = next;
                if self.tree.nodes[next].above.as_ref().is_some_and(|anc| anc.scope_key().is_some() || anc.rect.is_some()) {
                    key_lookups += 1;
                }
                len += 1;
            }
        }
        if key_lookups > crate::runtime::key_index::SCAN_READS {
            self.tree.prepare_key_index(self.commit.commit_gen(), key_lookups);
        }
        let key_index = self.tree.key_index_for(&self.tree.nodes, self.commit.commit_gen());
        let mut deps = [[0u32; 4]; LAYER_ORDER_DEP_CAP];
        for (slot, &i) in indices[..len].iter().enumerate() {
            let node = &self.tree.nodes[i];
            let anchor_dep = node.above.as_ref()
                .and_then(|anc| crate::runtime::anchor::scope_index_live_in(&self.tree.nodes, key_index, i, anc, |_| false))
                .and_then(pack_dep);
            let boundary_dep = node.above.as_ref().filter(|anc| anc.rect.is_some())
                .and_then(|_| crate::runtime::anchor::boundary_index_live(&self.tree.nodes, key_index, i, |_| false))
                .and_then(pack_dep);
            let owner_dep = node.portal_owner_path()
                .and_then(|owner| self.tree.index_of_path(owner).filter(|&j| j != i && !self.tree.is_descendant(j, i)))
                .and_then(pack_dep);
            deps[slot] = [pack_dep(i)?, anchor_dep.unwrap_or(NONE), boundary_dep.unwrap_or(NONE), owner_dep.unwrap_or(NONE)];
        }
        #[cfg(debug_assertions)]
        {
            let expected = self.tree.nodes[..present_len].iter().enumerate()
                .filter(|(_, n)| n.above.is_some() || n.portal_meta().is_some())
                .map(|(i, _)| i);
            debug_assert!(
                indices[..len].iter().copied().eq(expected),
                "sparse layer-order above/portal list diverged from present nodes",
            );
        }
        Some((deps, len as u8))
    }
}
