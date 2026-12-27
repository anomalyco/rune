//! Outlined cold branches for [`super`] tree scanning and layer-order dependency snapshotting.
//!
//! Keeps trim/rest accounting, virtual-mount subtree propagation, hidden/concealed scroll resets,
//! multi-growth-child lookup, virtual-cull retirement, secure concealing detection, fitted-window
//! vertical riding, versioned-shape carry, and `above`/portal dependency snapshots out of line so
//! steady-state `TreeScanSummary::apply_delta` and `sync_scroll_viewports` paths stay compact.

use super::*;

#[derive(Clone, Copy)]
pub(super) struct FitRide {
    pub(super) ride: f32, pub(super) shift: f32,
    pub(super) anchor_unchanged: bool, pub(super) first: bool,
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
}

#[cold] #[inline(never)]
fn propagate_virtual_mount_subtree_cold(
    nodes: &mut [Node],
    topo: &[types::SlotTopo],
    scene: &Scene,
    root: usize,
) {
    let mut cur = next_present_within(nodes, topo, root, root);
    while let Some(i) = cur {
        propagate_virtual_mount_at(nodes, scene, i);
        cur = next_present_within(nodes, topo, root, i);
    }
}

#[cold] #[inline(never)]
pub(super) fn reset_hidden_scroll_cold(e: &mut ScrollState) {
    e.fold_range = None;
    e.halt();
    e.spring = None;
    e.tween = [None, None];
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
pub(super) fn growth_child_instant_first_cold(tree: &types::TreeState, scroll_idx: usize) -> bool {
    if !tree.topo_is_synced() {
        return false;
    }
    tree.children(scroll_idx)
        .find(|&c| tree.is_present(c) && tree.node(c).cold.get().is_some_and(|cold| cold.growth.is_some()))
        .is_some_and(|g| tree.node(g).instant_changes())
}

#[cold] #[inline(never)]
pub(super) fn retire_virtual_culled_cold(
    virtual_culled: &HashSet<String>,
    old: &types::OldTreeView<'_>,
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
        scene_access::unmount_mounted(scene, id);
        grows.remove(&id);
    };
    let cap = old.saved_slot_len();
    culled_scratch.clear();
    culled_scratch.resize(cap, false);
    if let Some(root) = old.old_root_slot() {
        let mut cur = Some(root);
        let mut steps = 0usize;
        while let Some(i) = cur {
            if steps >= cap { break; }
            steps += 1;
            if let Some(n) = old.old_node(i)
                && (virtual_culled.contains(n.path.as_str())
                    || n.parent().is_some_and(|p| culled_scratch.get(p).copied().unwrap_or(false)))
            {
                culled_scratch[i] = true;
                retire_one(n.path.as_str(), n.id);
            }
            let fc = old.old_topo(i).first_child;
            if fc != types::TOPO_NONE {
                cur = Some(fc as usize);
            } else {
                let mut walk = i;
                cur = loop {
                    if walk == root { break None; }
                    let ns = old.old_topo(walk).next_sibling;
                    if ns != types::TOPO_NONE { break Some(ns as usize); }
                    let Some(p) = old.old_parent_of(walk) else { break None };
                    walk = p;
                };
            }
        }
    }
    for path in virtual_culled {
        if let Some(id) = path_ids.get(path.as_str()) {
            retire_one(path.as_str(), *id);
        }
    }
}

#[cold] #[inline(never)]
pub(super) fn detect_concealing_cold(
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    concealed: &mut Vec<bool>,
) -> bool {
    let mut revealed: HashSet<NodeId> = HashSet::default();
    for s in 0..old.saved_slot_len() {
        if let Some(n) = old.old_node(s)
            && is_revealed_node(n)
        {
            revealed.insert(n.id);
        }
    }
    if revealed.is_empty() { return false; }
    concealed.resize(tree.slot_cap(), false);
    for (i, n) in tree.iter_present_slot_nodes() {
        let hidden_now = n.input.as_ref().is_some_and(|input| input.edit.is_hidden_multiline())
            || (n.input.is_none() && n.text().is_some_and(|t| t.redacted && !t.cold.secure_revealed));
        if hidden_now && revealed.contains(&n.id) { concealed[i] = true; }
    }
    crate::runtime::motion::tracks::mark_ancestors_tree(tree, concealed);
    concealed.iter().any(|&hidden| hidden)
}

#[cold] #[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sync_fit_ride_cold(
    tree: &mut types::TreeState,
    taffy: &LayoutEngine,
    old_scratch: &types::OldTreeScratch,
    undo: &types::CommitUndo,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    scene: &mut Scene,
    fit: FitRide,
    rides_y: &mut Vec<bool>,
) {
    let Some(root_slot) = tree.root_slot().filter(|&r| tree.is_present(r)) else { return };
    let has_virtuals = !virtuals.is_empty();
    if fit.ride != 0.0 && tree.present_count() > 1 {
        rides_y.resize(tree.slot_cap(), false);
        for (idx, n) in tree.walk_present_nodes() {
            if idx == root_slot { continue; }
            let Some(p) = n.parent() else { continue };
            let Some(pn) = tree.get_node(p) else { continue };
            if (p == root_slot || rides_y[p])
                && pn.growth.is_none()
                && (!has_virtuals || !virtuals.contains_key(pn.path.as_str()))
                && n.in_row() != RowLayout::Snaps
                && n.above.is_none()
            {
                rides_y[idx] = true;
            }
        }
    }
    if fit.ride != 0.0 || !fit.anchor_unchanged {
        let mut to_mount: Vec<(usize, NodeId, f32)> = Vec::new();
        for (idx, node) in tree.walk_present_nodes() {
            if idx == root_slot { continue; }
            let id = node.id;
            let factor = if rides_y.get(idx).copied().unwrap_or(false) { fit.ride } else { 0.0 };
            if tree.is_implicit_static(idx) {
                if factor != 0.0 {
                    to_mount.push((idx, id, factor));
                }
            } else if scene_access::contains_at(tree, scene, idx, id) {
                scene.set_ride_vertical(id, factor);
            }
        }
        for (idx, id, factor) in to_mount {
            scene_access::ensure_scene_mounted_in_apply(tree, scene, taffy, old_scratch, undo, idx, false);
            scene.set_ride_vertical(id, factor);
        }
    }
    if !fit.first && fit.shift != 0.0 {
        let root_id = tree.node(root_slot).id;
        if tree.is_implicit_static(root_slot) {
            scene_access::ensure_scene_mounted_in_apply(tree, scene, taffy, old_scratch, undo, root_slot, false);
        }
        if scene_access::contains_at(tree, scene, root_slot, root_id)
            && !scene_access::is_exiting_phase_at(scene, root_slot, root_id)
        {
            scene.translate_root_y(root_id, fit.shift);
        }
    }
}

#[cold] #[inline(never)]
pub(super) fn carry_versioned_shapes_cold(
    versioned_shape_nodes: &[usize],
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    scene: &mut Scene,
    paint: &mut crate::runtime::paint_state::PaintState,
) {
    for &old_i in versioned_shape_nodes {
        let Some(old_n) = old.old_node(old_i) else { continue };
        let Some(old_sb) = old_n.vis.shape_builder.as_ref() else { continue };
        // Exiting nodes still paint their link. Only a surviving present node can drop it here.
        let Some(new_i) = tree.index_of_id(old_n.id).filter(|&i| tree.is_present(i)) else { continue };
        let new_n = tree.node(new_i);
        if std::ptr::eq(old_n, new_n) { continue; }
        let new_sb = new_n.vis.shape_builder.as_ref();
        if old_sb.link().is_some() && new_sb.is_none_or(|b| b.link().is_none()) {
            scene.store_mut().remove(old_n.id, P_SHAPE_MIX);
        }
        if let Some(new_sb) = new_sb && new_sb.carry_last_painted_from(old_sb) {
            let local_rev = crate::runtime::hooks::paint::carry_painted_rev_epoch(
                paint, old_n.id, old_n.epoch, new_n.epoch,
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
    /// Snapshots the sorted `(node_slot, anchor_dep, boundary_dep, owner_dep)` tuples read by
    /// `PaintState::update_layer_paint_order` for `above` and portal nodes when `prev_summary`
    /// matches and at most `LAYER_ORDER_DEP_CAP` such nodes exist (with no exiting nodes).
    #[cold] #[inline(never)]
    pub(super) fn snapshot_layer_order_deps_cold(&mut self) -> Option<(LayerOrderDeps, u8)> {
        const NONE: u32 = u32::MAX;
        let (overlays_len, backdrops_len, portals_len) = {
            let summary = &self.commit.apply_scratch.prev_summary;
            if !summary.matches(
                self.tree.nodes_gen(),
                self.tree.present_count(),
                self.tree.live_len(),
                self.tree.slot_cap(),
                self.tree.storage_ptr(),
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
                if self.tree.node(next).above.as_ref().is_some_and(|anc| anc.scope_key().is_some() || anc.rect.is_some()) {
                    key_lookups += 1;
                }
                len += 1;
            }
        }
        if key_lookups > crate::runtime::key_index::SCAN_READS {
            self.tree.prepare_key_index(self.commit.commit_gen(), key_lookups);
        }
        let key_index = self.tree.key_index_at(self.commit.commit_gen());
        let mut deps = [[0u32; 4]; LAYER_ORDER_DEP_CAP];
        for (slot, &i) in indices[..len].iter().enumerate() {
            let node = self.tree.node(i);
            let anchor_dep = node.above.as_ref()
                .and_then(|anc| crate::runtime::anchor::scope_index_live_in_tree(&self.tree, key_index, i, anc, |_| false))
                .and_then(pack_dep);
            let boundary_dep = node.above.as_ref().filter(|anc| anc.rect.is_some())
                .and_then(|_| crate::runtime::anchor::boundary_index_live_tree(&self.tree, key_index, i, |_| false))
                .and_then(pack_dep);
            let owner_dep = node.portal_owner_path()
                .and_then(|owner| self.tree.index_of_path(owner).filter(|&j| j != i && !self.tree.is_descendant(j, i)))
                .and_then(pack_dep);
            deps[slot] = [pack_dep(i)?, anchor_dep.unwrap_or(NONE), boundary_dep.unwrap_or(NONE), owner_dep.unwrap_or(NONE)];
        }
        #[cfg(debug_assertions)]
        {
            let expected = self.tree.iter_present_slot_nodes()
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

/// Bitmask mirroring `NodeLists::sort_node` in `crates/rune-runtime/src/runtime/node_lists.rs`.
#[inline]
pub(super) fn node_lists_mask(n: &Node) -> u16 {
    let mut mask = 0u16;
    let mut has_live = false;
    let mut has_scroll_chrome = false;
    let mut has_hover_or_press =
        n.vis_flags.hover_group() || n.vis.hover().a > 0.0 || n.vis.press().a > 0.0;
    if let Some(c) = n.cold.get() {
        if c.scroll.is_some() {
            mask |= 1 << 0;
            if c.rare
                .get()
                .and_then(|r| r.scroll_snap.as_deref())
                .is_some_and(|s| s.snap_type.is_active())
                || n.handlers.get().is_some_and(|h| h.on_scroll_snap.is_some())
            {
                mask |= 1 << 9;
            }
        }
        if let Some(r) = c.rare.get() {
            has_live = !r.live.is_empty();
            has_scroll_chrome = r.scroll_chrome.is_some();
        }
        if !has_hover_or_press
            && n.press_visual_extra()
                .is_some_and(|p| p.press_inset_bits.is_some())
        {
            has_hover_or_press = true;
        }
    }
    if let Some(h) = n.handlers.get() {
        if h.on_layout.is_some() || h.rare_get().is_some_and(|r| r.on_layout_bounds.is_some()) { mask |= 1 << 1; }
        if h.on_screen_layout.is_some() { mask |= 1 << 2; }
        if h.on_drawn_layout.is_some() { mask |= 1 << 3; }
        if h.drawn_rect.is_some() { mask |= 1 << 10; }
        if h.reveal_caret.is_some() { mask |= 1 << 11; }
        if h.on_visible.is_some() || h.on_intersection.is_some() { mask |= 1 << 4; }
        if h.on_visible_rows.is_some()
            || h.on_fully_visible_rows.is_some()
            || h.on_visible_rows_detail.is_some()
        {
            mask |= 1 << 5;
        }
        if h.on_scroll_offset.is_some() { mask |= 1 << 6; }
        if h.on_scroll_offset_tx.is_some() || h.on_scroll_end.is_some() || h.on_scroll_end_tx.is_some() { mask |= 1 << 14; }
        if h.on_at_bottom.is_some() || h.on_far_from_bottom.is_some() || h.on_near_top.is_some() {
            mask |= 1 << 7;
        }
        if h.has_press_scale() || h.press_offset.is_some() {
            has_hover_or_press = true;
        }
    }
    if has_scroll_chrome { mask |= 1 << 6; }
    let mut has_live_source = has_live;
    if let Some(v) = n.vis.cold.get() {
        let shader_live = v.shader.as_ref().is_some_and(|s| s.has_live());
        let shape_live = v.shape_builder.as_ref().is_some_and(|sb| sb.live_source().is_some());
        if shader_live || shape_live {
            has_live = true;
            has_live_source = true;
        }
        if v.pixels.is_some() || v.shader.as_ref().is_some_and(|s| s.has_textures()) {
            has_live_source = true;
        }
        if v.group_motion.is_some() || v.hover_share.is_some() || v.group_scale.is_some() {
            mask |= 1 << 12;
            has_hover_or_press = true;
        } else if v.hover_alone
            || v.hover_scale.is_some()
            || v.hover_fill.is_some()
            || v.hover_border.is_some()
            || v.hover_radius.is_some()
            || v.hover_brightness.is_some()
            || v.press_color.is_some()
            || v.press_fill.is_some()
            || v.press_border.is_some()
            || v.press_brightness.is_some()
        {
            has_hover_or_press = true;
        }
    }
    if has_hover_or_press { mask |= 1 << 15; }
    let tc = n.text_spec().and_then(|t| t.cold.get());
    if has_live || tc.is_some_and(|c| c.live.is_some()) {
        mask |= 1 << 8;
        has_live_source = true;
    }
    if has_live_source
        || tc.is_some_and(|c| c.pills.iter().any(crate::text::PillChip::has_image))
    {
        mask |= 1 << 13;
    }
    mask
}

#[inline(always)]
pub(super) fn node_list_mut(nl: &mut crate::runtime::node_lists::NodeLists, k: usize) -> &mut Vec<usize> {
    match k {
        0 => &mut nl.scrolls,
        1 => &mut nl.on_layout,
        2 => &mut nl.on_screen_layout,
        3 => &mut nl.on_drawn_layout,
        4 => &mut nl.on_visible,
        5 => &mut nl.on_visible_rows,
        6 => &mut nl.on_scroll_offset,
        7 => &mut nl.at_bottom,
        8 => &mut nl.live,
        9 => &mut nl.scroll_snaps,
        10 => &mut nl.drawn_rect,
        11 => &mut nl.reveal_caret,
        12 => &mut nl.hover_group_members,
        13 => &mut nl.live_sources,
        14 => &mut nl.on_scroll_offset_tx,
        _ => &mut nl.hover_or_press_nodes,
    }
}

fn cmp_slot_preorder(tree: &types::TreeState, a: usize, b: usize) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let mut pa: rune_core::SmallVec<usize, 32> = rune_core::SmallVec::new();
    let mut pb: rune_core::SmallVec<usize, 32> = rune_core::SmallVec::new();
    let mut cur = Some(a);
    while let Some(s) = cur {
        pa.push(s);
        cur = tree.parent_of(s);
    }
    let mut cur = Some(b);
    while let Some(s) = cur {
        pb.push(s);
        cur = tree.parent_of(s);
    }
    let (mut ia, mut ib) = (pa.len(), pb.len());
    while ia > 0 && ib > 0 && pa[ia - 1] == pb[ib - 1] {
        ia -= 1;
        ib -= 1;
    }
    if ia == 0 {
        return Ordering::Less;
    }
    if ib == 0 {
        return Ordering::Greater;
    }
    let (ca, cb) = (pa[ia - 1], pb[ib - 1]);
    let (mut fwd, mut bwd) = (tree.next_sibling(ca), tree.prev_sibling(ca));
    loop {
        if fwd == Some(cb) {
            return Ordering::Less;
        }
        if bwd == Some(cb) {
            return Ordering::Greater;
        }
        fwd = fwd.and_then(|s| tree.next_sibling(s));
        bwd = bwd.and_then(|s| tree.prev_sibling(s));
        if fwd.is_none() && bwd.is_none() {
            return ca.cmp(&cb);
        }
    }
}

/// Returns `true` when `delta.topo_changed` may have altered the relative preorder of two
/// surviving present nodes (reparenting or sibling reordering).
pub(super) fn topo_may_have_reordered(
    old: &types::OldTreeView<'_>,
    tree: &types::TreeState,
    delta: &types::CommitDelta,
) -> bool {
    if old.old_root_slot() != tree.root_slot()
        && old.old_root_slot().is_some_and(|r| tree.is_present(r))
    {
        return true;
    }
    for &s in &delta.topo_changed {
        if !(old.old_is_present(s) && tree.is_present(s)) {
            continue;
        }
        let parent = tree.parent_of(s);
        if old.old_parent_of(s) != parent {
            return true;
        }
        let mut hops = 0u8;
        let mut cur_old = old.old_topo(s).prev_sibling;
        let old_prev = loop {
            if cur_old == types::TOPO_NONE {
                break None;
            }
            let p = cur_old as usize;
            if old.old_is_present(p)
                && tree.is_present(p)
                && old.old_parent_of(p) == parent
                && tree.parent_of(p) == parent
            {
                break Some(p);
            }
            hops += 1;
            if hops >= 16 {
                return true;
            }
            cur_old = old.old_topo(p).prev_sibling;
        };
        hops = 0;
        let mut cur_new = tree.prev_sibling(s);
        let new_prev = loop {
            let Some(p) = cur_new else { break None };
            if old.old_is_present(p)
                && tree.is_present(p)
                && old.old_parent_of(p) == parent
                && tree.parent_of(p) == parent
            {
                break Some(p);
            }
            hops += 1;
            if hops >= 16 {
                return true;
            }
            cur_new = tree.prev_sibling(p);
        };
        if old_prev != new_prev {
            return true;
        }
    }
    false
}

#[inline]
pub(super) fn remove_preorder(v: &mut Vec<usize>, idx: usize) {
    if v.last() == Some(&idx) {
        v.pop();
    } else if let Some(pos) = v.iter().rposition(|&x| x == idx) {
        v.remove(pos);
    }
}

#[inline]
fn insert_preorder(v: &mut Vec<usize>, idx: usize, tree: &types::TreeState) {
    if v.is_empty() || cmp_slot_preorder(tree, v[v.len() - 1], idx) == Ordering::Less {
        v.push(idx);
    } else if v[v.len() - 1] == idx {
    } else if let Err(pos) = v.binary_search_by(|&x| cmp_slot_preorder(tree, x, idx)) {
        v.insert(pos, idx);
    }
}

impl TreeScanSummary {
    #[cold] #[inline(never)]
    pub(super) fn apply_delta_full_cold(&mut self, tree: &types::TreeState) {
        self.clear_lists();
        for (s, n) in tree.walk_present_nodes() {
            self.record_node(s, n);
        }
        for v in self.sparse_lists_mut() {
            if v.len() > 1 && !v.windows(2).all(|w| w[0] < w[1]) {
                v.sort_unstable();
            }
        }
        self.flags.sort_lists();
    }
}

pub(super) fn finish_node_lists_delta(
    node_lists: &mut crate::runtime::node_lists::NodeLists,
    tree: &types::TreeState,
    nl_adds: &[(usize, u16)],
    rebuild_nl: bool,
    reordered: bool,
) {
    if rebuild_nl {
        node_lists.clear();
        for (s, n) in tree.walk_present_nodes() {
            node_lists.push_node(s, n);
        }
    } else if reordered {
        for &(s, mut add_nl) in nl_adds {
            while add_nl != 0 {
                let k = add_nl.trailing_zeros() as usize;
                add_nl &= add_nl - 1;
                let v = node_list_mut(node_lists, k);
                if !v.contains(&s) {
                    v.push(s);
                }
            }
        }
        for k in 0..16 {
            let v = node_list_mut(node_lists, k);
            if v.len() > 1 {
                v.sort_by(|&a, &b| cmp_slot_preorder(tree, a, b));
            }
        }
    } else {
        for &(s, mut add_nl) in nl_adds {
            while add_nl != 0 {
                let k = add_nl.trailing_zeros() as usize;
                add_nl &= add_nl - 1;
                insert_preorder(node_list_mut(node_lists, k), s, tree);
            }
        }
    }
}

#[inline]
fn propagate_virtual_mount_at(nodes: &mut [Node], scene: &Scene, i: usize) {
    if let Some(p) = nodes[i].parent()
        && nodes[p].virtual_mount()
        && !nodes[p].is_implicit_static() && !scene.contains(nodes[p].id)
    {
        nodes[i].set_virtual_mount(true);
    }
}

#[inline]
fn next_present_within(nodes: &[Node], topo: &[types::SlotTopo], root: usize, mut cur: usize) -> Option<usize> {
    let mut c = topo[cur].first_child;
    while c != types::TOPO_NONE {
        let ci = c as usize;
        if !nodes[ci].geom_flags.is_exiting() {
            return Some(ci);
        }
        c = topo[ci].next_sibling;
    }
    while cur != root {
        let mut s = topo[cur].next_sibling;
        while s != types::TOPO_NONE {
            let si = s as usize;
            if !nodes[si].geom_flags.is_exiting() {
                return Some(si);
            }
            s = topo[si].next_sibling;
        }
        cur = nodes[cur].parent()?;
    }
    None
}

#[inline]
fn slot_alive(alive: &[u64], len: usize, s: usize) -> bool {
    s < len && alive.get(s >> 6).is_some_and(|&w| (w >> (s & 63)) & 1 != 0)
}

pub(super) fn propagate_virtual_mount_inner(
    tree: &mut types::TreeState,
    scene: &Scene,
    delta: &types::CommitDelta,
    virtual_list: &[usize],
    has_virtuals: bool,
    full_scan: bool,
) {
    if !tree.topo_is_synced() {
        return;
    }
    let root = tree.root_slot();
    let types::TreeLayoutMut { nodes, topo, alive, .. } = tree.split_layout_mut();
    let len = nodes.len();
    if full_scan {
        let Some(r) = root.filter(|&r| slot_alive(alive, len, r) && !nodes[r].geom_flags.is_exiting()) else {
            return;
        };
        let mut cur = Some(r);
        while let Some(i) = cur {
            propagate_virtual_mount_at(nodes, scene, i);
            cur = next_present_within(nodes, topo, r, i);
        }
        return;
    }
    for &s in delta
        .inserted
        .iter()
        .chain(&delta.updated)
        .chain(&delta.unparked)
        .chain(&delta.topo_changed)
    {
        if !slot_alive(alive, len, s) || nodes[s].geom_flags.is_exiting() {
            continue;
        }
        propagate_virtual_mount_at(nodes, scene, s);
        if nodes[s].virtual_mount() && !nodes[s].is_implicit_static() && !scene.contains(nodes[s].id) {
            propagate_virtual_mount_subtree_cold(nodes, topo, scene, s);
        }
    }
    if has_virtuals && !virtual_list.is_empty() {
        for &vl in virtual_list {
            if slot_alive(alive, len, vl)
                && !nodes[vl].geom_flags.is_exiting()
                && nodes[vl].virtual_mount()
                && !nodes[vl].is_implicit_static() && !scene.contains(nodes[vl].id)
            {
                propagate_virtual_mount_subtree_cold(nodes, topo, scene, vl);
            }
        }
    }
}
