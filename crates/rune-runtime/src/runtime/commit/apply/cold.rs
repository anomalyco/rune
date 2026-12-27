//! Outlined cold branches for [`RuntimeCore::apply`].
//!
//! Keeps rare commit paths (host-read option updates, virtual cull retirement, secure concealing
//! detection, content-sized window fitting, landing holds, time-scale sync, `mount_whole`,
//! animated mounts, flights, reflow animation, declarative live-size snapping, scale/rotation
//! tracks, offset/shape-link helpers, ancestor-mark dirty population, matched launches, and hidden
//! touch-scroll cleanup) out of line so the hot streaming commit loop stays straight-line and compact.

use super::*;

pub(super) struct HostReads {
    pub(super) window_size: Option<cx::WindowSizeRead>, pub(super) wm_state: Option<bool>,
    pub(super) window_focused: Option<bool>, pub(super) primary_pointer: Option<bool>,
    pub(super) edr_headroom: Option<bool>, pub(super) shader_status: Option<Vec<u64>>,
    pub(super) shader_epoch: Option<measure::scratch::ScratchEpoch>, pub(super) network_status: Option<bool>, pub(super) input_source: Option<bool>,
    pub(super) shortcuts_inhibit_status: Option<bool>, pub(super) blur_allowed: Option<bool>,
    pub(super) system_screen_reader: Option<bool>, pub(super) clock_generation: Option<bool>,
    pub(super) keyboard_inset: Option<bool>, pub(super) view_wall_wake: Option<Option<i128>>,
    pub(super) app_drag: Option<AppDragCommitRead>,
}

impl HostReads {
    #[inline]
    pub(super) fn any(&self) -> bool {
        self.window_size.is_some() || self.wm_state.is_some() || self.window_focused.is_some()
            || self.primary_pointer.is_some() || self.edr_headroom.is_some() || self.shader_status.is_some()
            || self.network_status.is_some() || self.input_source.is_some() || self.shortcuts_inhibit_status.is_some() || self.blur_allowed.is_some()
            || self.system_screen_reader.is_some() || self.clock_generation.is_some() || self.keyboard_inset.is_some()
            || self.view_wall_wake.is_some() || self.app_drag.is_some()
    }
}

pub(super) struct DirtyAncInput<'a> {
    pub(super) tree: &'a types::TreeState, pub(super) old_scratch: &'a types::OldTreeScratch,
    pub(super) undo: &'a types::CommitUndo, pub(super) delta: &'a types::CommitDelta,
    pub(super) taffy: &'a LayoutEngine, pub(super) scene: &'a Scene,
    pub(super) motion: &'a tracks::MotionState, pub(super) summary: &'a scan::TreeScanSummary,
    pub(super) entering_ids: &'a HashSet<NodeId>, pub(super) unfroze_ids: &'a [NodeId],
    pub(super) live_by_id: &'a HashMap<NodeId, row_reorder::LiveRow>,
    pub(super) whole_mounted: &'a [bool], pub(super) holds: &'a [(usize, f32)],
    pub(super) held: &'a [bool], pub(super) unkeyed_snap: &'a [bool],
    pub(super) growth_shifted: &'a [bool], pub(super) unseen_ids: &'a HashSet<NodeId>,
    pub(super) eager_culls: &'a [eager_scroll_cull::EagerCullViewport],
}

#[inline]
fn mark_anc(tree: &types::TreeState, stamps: &mut [u32], epoch: u32, mut s: usize) {
    if s >= stamps.len() || !tree.is_present(s) { return; }
    while stamps[s] != epoch {
        stamps[s] = epoch;
        let Some(p) = tree.parent_of(s) else { break };
        if p >= stamps.len() || !tree.is_present(p) { break; }
        s = p;
    }
}

#[inline]
fn mark_id(tree: &types::TreeState, stamps: &mut [u32], epoch: u32, id: NodeId) {
    if let Some(s) = tree.slot_of_id(id) { mark_anc(tree, stamps, epoch, s); }
}

#[derive(Clone, Copy, Default)]
struct FreshCullCursor {
    cull_idx: usize,
    list_idx: usize,
    cursor: usize,
    cached_run: (usize, usize),
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn is_deferred_offscreen_width_only_row<'a>(
    tree: &types::TreeState,
    old: &types::OldTreeView<'_>,
    old_geom: types::NodeGeom<'_>,
    new_geom: types::NodeGeom<'_>,
    taffy: &'a LayoutEngine,
    prev_cursor: &mut Option<rune_layout::PrevBoxesCursor<'a>>,
    eager_culls: &[eager_scroll_cull::EagerCullViewport],
    culls: &mut [FreshCullCursor],
    last_cull: &mut usize,
    s: usize,
) -> Option<Option<(u32, u32, u32, bool)>> {
    let n = tree.node(s);
    if n.deferred_offscreen()
        || n.vis_flags.ride_trailing()
        || n.has_live_rect()
        || n.flow() == crate::el::Flow::Rtl
    {
        return None;
    }
    let Some(parent) = n.parent() else { return None };
    let mut matched = false;
    if let Some(entry) = culls.get_mut(*last_cull)
        && entry.list_idx == parent
    {
        matched = eager_culls[entry.cull_idx].is_unpinned_offscreen_row_with_cursor(s, &mut entry.cursor, &mut entry.cached_run);
        if !matched {
            return None;
        }
    } else {
        for (idx, entry) in culls.iter_mut().enumerate() {
            if entry.list_idx == parent {
                *last_cull = idx;
                if eager_culls[entry.cull_idx].is_unpinned_offscreen_row_with_cursor(s, &mut entry.cursor, &mut entry.cached_run) {
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            return None;
        }
    }
    let old_n = old.old_node(s)?;
    if old_n.id != n.id || old_n.deferred_offscreen() || old_n.parent() != Some(parent) {
        return None;
    }
    if !tree.first_present_child(s).is_some_and(|c| tree.node(c).deferred_offscreen())
        || !old.old_first_present_child(s).and_then(|c| old.old_node(c)).is_some_and(Node::deferred_offscreen)
    {
        return None;
    }
    let (nx, ny, nw, nh) = if n.geom_flags.0 == 0 {
        let b = taffy.try_box_layout(n.taffy);
        (b.x, b.y, b.w, b.h)
    } else {
        let nl = new_geom.local_tree(tree, s);
        (nl.x, nl.y, nl.w, nl.h)
    };
    let (ox, oy, ow, oh) = if old_n.geom_flags.0 == 0 {
        let cur = prev_cursor.get_or_insert_with(|| taffy.prev_boxes_cursor());
        let b = cur.prev_box_layout(old_n.taffy);
        (b.x, b.y, b.w, b.h)
    } else {
        let ol = old_geom.local_of_old(old, old_n);
        (ol.x, ol.y, ol.w, ol.h)
    };
    if nx.to_bits() != ox.to_bits()
        || ny.to_bits() != oy.to_bits()
        || nh.to_bits() != oh.to_bits()
    {
        return None;
    }
    if nw.to_bits() == ow.to_bits() {
        return Some(None);
    }
    let plain_node = n.geom_flags.0 == 0
        && !n.vis_flags.no_pixel_snap()
        && n.vis.opacity.to_bits() == 1.0_f32.to_bits()
        && !n.vis.has_layer_affine()
        && n.vis.cold.get().is_none_or(|vc| vc.is_clip_only())
        && n.cold.get().is_none_or(|c| c.static_scale == 1.0 && c.rare.get().is_none());
    Some(Some((parent as u32, nx.to_bits(), nw.to_bits(), plain_node)))
}

/// Stamps every dirty/candidate present slot and its ancestors with a fresh generation epoch so
/// `apply`'s stackless preorder walk runs in `O(|candidates| * depth + |propagated|)`.
#[inline(never)]
pub(super) fn mark_dirty_ancestors(inp: &DirtyAncInput<'_>, mut deferred_width: Option<(&mut Vec<u32>, &mut Vec<(u32, u32, u32, u32)>)>, stamps: &mut Vec<u32>, epoch_slot: &mut u32) -> u32 {
    let tree = inp.tree;
    let cap = tree.slot_cap();
    if stamps.len() < cap { stamps.resize(cap, 0); }
    *epoch_slot = epoch_slot.wrapping_add(1);
    if *epoch_slot == 0 { stamps.fill(0); *epoch_slot = 1; }
    let epoch = *epoch_slot;
    let g = &mut stamps[..cap];

    for &s in inp.delta.inserted.iter().chain(&inp.delta.updated).chain(&inp.delta.topo_changed).chain(&inp.delta.unparked) {
        mark_anc(tree, g, epoch, s);
    }
    for (s, _) in &inp.undo.updated_nodes { mark_anc(tree, g, epoch, *s); }
    for &(s, was) in &inp.undo.exiting_changed { if was { mark_anc(tree, g, epoch, s); } }
    for &(s, _) in &inp.undo.origins { mark_anc(tree, g, epoch, s); }
    for &(id, _) in &inp.undo.overrides { mark_id(tree, g, epoch, id); }

    let box_words = inp.taffy.box_written_slots();
    if !box_words.is_empty() && inp.taffy.has_any_box_written() {
        let old = tree.old_tree_view(inp.old_scratch, inp.undo);
        let old_geom = tree.prev_geom(inp.taffy);
        let new_geom = apply_geom(tree, inp.taffy);
        let mut fresh_culls: rune_core::SmallVec<FreshCullCursor, 4> = rune_core::SmallVec::new();
        for (ci, c) in inp.eager_culls.iter().enumerate() {
            let li = c.list_idx();
            if c.has_deferred && c.has_fresh_rows_tree(tree, li) {
                fresh_culls.push(FreshCullCursor { cull_idx: ci, list_idx: li, cursor: 0, cached_run: (0, 0) });
            }
        }
        let has_culls = !fresh_culls.is_empty();
        let mut last_cull = 0usize;
        let mut prev_cursor: Option<rune_layout::PrevBoxesCursor<'_>> = None;
        for (wi, &raw) in box_words.iter().enumerate() {
            let mut word = raw;
            while word != 0 {
                let bit = word.trailing_zeros() as usize;
                word &= word - 1;
                let s = (wi << 6) | bit;
                if s >= cap || !tree.is_present(s) {
                    continue;
                }
                if g[s] != epoch
                    && has_culls
                    && let Some(hit) = is_deferred_offscreen_width_only_row(
                        tree, &old, old_geom, new_geom, inp.taffy, &mut prev_cursor,
                        inp.eager_culls, &mut fresh_culls, &mut last_cull, s,
                    )
                {
                    if let Some((parent_u32, fx, fw, plain_node)) = hit
                        && tree.is_implicit_static(s)
                        && let Some((rows, spans)) = deferred_width.as_mut()
                    {
                        rows.push(s as u32);
                        let end = rows.len() as u32;
                        let key_parent = if plain_node { parent_u32 } else { u32::MAX };
                        if let Some(last) = spans.last_mut()
                            && last.0 == key_parent && last.1 == fx && last.2 == fw
                        {
                            last.3 = end;
                        } else {
                            spans.push((key_parent, fx, fw, end));
                        }
                    }
                    continue;
                }
                mark_anc(tree, g, epoch, s);
                // RTL parent width changes mirror direct children's `x` without writing their raw box.
                if tree.node(s).flow() == crate::el::Flow::Rtl {
                    for c in tree.children(s) {
                        if tree.is_present(c) {
                            mark_anc(tree, g, epoch, c);
                        }
                    }
                }
            }
        }
    }

    for &id in inp.entering_ids { mark_id(tree, g, epoch, id); }
    for &id in inp.unfroze_ids { mark_id(tree, g, epoch, id); }
    for &(id, _) in &inp.motion.flying { mark_id(tree, g, epoch, id); }
    if inp.scene.store().active_len() > 0 {
        for (id, _) in inp.scene.store().active() { mark_id(tree, g, epoch, id); }
    }
    for &id in inp.live_by_id.keys() { mark_id(tree, g, epoch, id); }
    for (s, &on) in inp.whole_mounted.iter().enumerate() { if on { mark_anc(tree, g, epoch, s); } }
    for &(s, _) in inp.holds { mark_anc(tree, g, epoch, s); }
    for (s, &on) in inp.held.iter().enumerate() { if on { mark_anc(tree, g, epoch, s); } }
    for (s, &on) in inp.unkeyed_snap.iter().enumerate() { if on { mark_anc(tree, g, epoch, s); } }
    for (s, &on) in inp.growth_shifted.iter().enumerate() { if on { mark_anc(tree, g, epoch, s); } }
    for &id in &tree.aspect_snap { mark_id(tree, g, epoch, id); }
    for &id in inp.unseen_ids { mark_id(tree, g, epoch, id); }
    for &id in inp.motion.retreating_shadows.keys() { mark_id(tree, g, epoch, id); }
    for &id in inp.motion.reflow_widths.keys() { mark_id(tree, g, epoch, id); }
    for &id in inp.motion.wrap_glides.keys() { mark_id(tree, g, epoch, id); }
    for &s in &inp.summary.matched_or_loop { mark_anc(tree, g, epoch, s); }
    for &s in &inp.summary.reveal_text { mark_anc(tree, g, epoch, s); }
    for &s in &inp.summary.scale_track { mark_anc(tree, g, epoch, s); }
    for &parent in inp.summary.growth.iter().chain(&inp.summary.virtual_list) {
        mark_anc(tree, g, epoch, parent);
        for c in tree.children(parent) { if tree.is_present(c) { mark_anc(tree, g, epoch, c); } }
    }
    epoch
}

/// Sparse-tree counterpart of `MotionState::sync_time_scales`, indexed by `NodeSlot` so holes,
/// non-preorder slots, and interspersed exiting slots inherit their parent's exact clock scale.
#[cold] #[inline(never)]
pub(super) fn sync_time_scales_tree(
    motion: &mut tracks::MotionState,
    scene: &mut Scene,
    tree: &types::TreeState,
    scales: &mut Vec<f32>,
    exiting: bool,
) {
    let cap = tree.slot_cap();
    if cap == 0 {
        return;
    }
    if scales.len() < cap {
        scales.resize(cap, 1.0);
    }
    let mut visit = |i: usize, n: &Node| {
        let own = if exiting && n.time_scale <= 0.0 { 1.0 } else { n.time_scale };
        let k = own * n.parent().and_then(|p| scales.get(p).copied()).unwrap_or(1.0);
        scales[i] = k;
        if exiting && !scene_access::contains_at(tree, scene, i, n.id) {
            return;
        }
        let store = scene.store_mut();
        let before = store.node_time(n.id);
        store.set_node_time_scale(n.id, k);
        let shift = store.node_time(n.id) - before;
        if shift != 0.0 {
            if let Some(st) = motion.reveals.get_mut(&n.id) {
                st.step(RevealEvent::Shift { shift });
            }
            if let Some(l) = motion.loops.get_mut(&n.id) {
                l.shift(shift);
            }
        }
    };
    if exiting {
        for i in tree.exiting_slots() {
            if let Some(n) = tree.get_node(i) {
                visit(i, n);
            }
        }
    } else {
        for (i, n) in tree.walk_present_nodes() {
            visit(i, n);
        }
    }
}

#[inline]
fn set_or_complete_reduced_scene<T: rune_motion::Animatable + PartialEq>(
    scene: &mut Scene,
    id: NodeId,
    p: Prop<T>,
    to: T,
    identity: T,
    motion: Option<Anim>,
) {
    if let Some(anim) = motion
        && anim.token != 0
        && scene.store().target(id, p).unwrap_or(identity) != to
    {
        if !scene.store().has(id, p) {
            scene_access::set_mounted(scene, id, p, identity);
        }
        scene_access::animate_mounted(scene, id, p, to, Anim { curve: rune_motion::Curve::Instant, delay: 0.0, ..anim });
    } else {
        scene_access::set_mounted(scene, id, p, to);
    }
}

#[inline]
fn slide_reordered_scene(scene: &mut Scene, id: NodeId, jump: f32, to: rune_motion::Vec2, anim: Anim) {
    let now = scene_access::get_offset_or_zero(scene, id);
    let speed = scene.store().velocity(id, prop::OFFSET).filter(|v| *v != rune_motion::Vec2::ZERO);
    scene_access::set_mounted(scene, id, prop::OFFSET, rune_motion::Vec2::new(now.x, now.y + jump));
    scene_access::animate_mounted(scene, id, prop::OFFSET, to, anim);
    if let Some(v) = speed {
        scene.store_mut().animate_with_velocity(id, prop::OFFSET, to, v, anim);
    }
}

impl RuntimeCore {
    #[cold] #[inline(never)]
    pub(super) fn apply_host_reads_cold(&mut self, reads: HostReads) {
        if let Some(read) = reads.window_size { self.commit.set_window_size_read(read); }
        if let Some(read) = reads.wm_state { self.host.wm_state_read = read; } if let Some(read) = reads.window_focused { self.host.window_focused_read = read; }
        if let Some(read) = reads.primary_pointer { self.host.primary_pointer_read = read; } if let Some(read) = reads.edr_headroom { self.host.edr_headroom_read = read; }
        if let Some(sr) = reads.shader_status {
            let prev_ep = std::mem::replace(&mut self.commit.memo_reuse.host_shader_reads_epoch, reads.shader_epoch);
            let prev = std::mem::replace(&mut self.host.shader_status_reads, sr);
            if let Some(ep) = prev_ep { measure::scratch::recycle_shader_status_reads(prev, ep); }
        }
        if let Some(read) = reads.network_status { self.host.network_status_read = read; } if let Some(read) = reads.input_source { self.host.input_source_read = read; } if let Some(read) = reads.shortcuts_inhibit_status { self.host.shortcuts_inhibit_status_read = read; }
        if let Some(read) = reads.blur_allowed { self.host.blur_allowed_read = read; } if let Some(read) = reads.system_screen_reader { self.host.system_screen_reader_read = read; }
        if let Some(read) = reads.clock_generation { self.host.clock_generation_read = read; } if let Some(read) = reads.keyboard_inset { self.host.keyboard_inset_read = read; }
        if let Some(wake) = reads.view_wall_wake { self.host.base_view_wall_wake = wake; } if let Some(read) = reads.app_drag { self.pointer.app_drag.preview.note_view_commit(read.mask, read.drag); }
    }

    #[cold] #[inline(never)]
    pub(super) fn retire_virtual_culled_cold(&mut self, old_scratch: &types::OldTreeScratch, undo: &types::CommitUndo, culled: &mut Vec<bool>, tracing: bool) {
        let Self { commit, tree, scene, motion, .. } = self;
        let old = tree.old_tree_view(old_scratch, undo);
        scan::retire_virtual_culled(&commit.virtual_culled, &old, &tree.path_ids, scene, &mut motion.grows, culled, tracing.then_some(&mut motion.landed));
        motion.mark_growth_active();
    }

    #[cold] #[inline(never)]
    pub(super) fn detect_concealing_cold(&self, has_revealed: bool, kind: relayout::CommitKind, old_scratch: &types::OldTreeScratch, undo: &types::CommitUndo, concealed: &mut Vec<bool>) -> bool {
        let old = self.tree.old_tree_view(old_scratch, undo);
        scan::detect_concealing(has_revealed, kind, &old, &self.tree, concealed)
    }

    #[cold] #[inline(never)]
    pub(super) fn fit_content_window_cold(
        &mut self,
        taffy: &LayoutEngine,
        old_scratch: &types::OldTreeScratch,
        undo: &types::CommitUndo,
        anchors: (crate::ResizeAnchor, crate::ResizeAnchor),
        tx: &Tx,
        first: bool,
    ) -> (f32, f32, f32) {
        let (prev_anchor, anchor) = anchors;
        let fit_ride = if self.host.content_sizing.fits_height() && !self.host.native_overlay && self.host.page.is_none() {
            anchor.vertical_fraction()
        } else {
            0.0
        };
        let old_fit_offset = if first {
            0.0
        } else {
            let old = self.tree.old_tree_view(old_scratch, undo);
            old.old_root_slot()
                .and_then(|r| old.old_node(r))
                .map_or(0.0, |r| self.fit_anchor_offset_for(self.tree.prev_geom(taffy).h_old(&old, r), prev_anchor))
        };
        let new_root = self.tree.root_slot().filter(|&r| self.tree.is_present(r));
        let new_fit_offset = new_root.map_or(0.0, |r| {
            self.fit_anchor_offset_for(apply_geom(&self.tree, taffy).h(self.tree.node(r)), anchor)
        });
        if let Some(r) = new_root {
            let rsz = apply_geom(&self.tree, taffy).size(self.tree.node(r));
            self.fit_window(rsz, tx, first);
        }
        (fit_ride, old_fit_offset, old_fit_offset - new_fit_offset)
    }

    #[cold] #[inline(never)]
    pub(super) fn compute_landing_holds_cold(
        &mut self,
        taffy: &LayoutEngine,
        old_scratch: &types::OldTreeScratch,
        undo: &types::CommitUndo,
        summary: &scan::TreeScanSummary,
        held: &mut Vec<bool>,
    ) -> Vec<(usize, f32)> {
        let Self { tree, motion, paint, scene, reduced_motion, .. } = self;
        let ng = apply_geom(tree, taffy);
        let old = tree.old_tree_view(old_scratch, undo);
        let og = tree.prev_geom(taffy);
        if scan::any_landing_hold_changing(tree, ng, Some((&old, og)), scene, summary, true, *reduced_motion) {
            motion.landing_holds(tree, ng, &old, og, paint.seen(), scene, true, *reduced_motion, held)
        } else {
            held.clear();
            Vec::new()
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn collect_unseen_gone_cold(
        &self,
        old_scratch: &types::OldTreeScratch,
        undo: &types::CommitUndo,
        any_replaced: bool,
        drew_nothing: &mut Vec<bool>,
        unseen_ids: &mut HashSet<NodeId>,
    ) {
        let old = self.tree.old_tree_view(old_scratch, undo);
        self.drew_nothing_into_old(old, drew_nothing);
        if any_replaced && !drew_nothing.is_empty() {
            for (s, &u) in drew_nothing.iter().enumerate() {
                if u && let Some(n) = old.old_node(s) {
                    unseen_ids.insert(n.id);
                }
            }
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn sync_time_scales_cold(&mut self, time_scales: &mut Vec<f32>) {
        sync_time_scales_tree(&mut self.motion, &mut self.scene, &self.tree, time_scales, false);
    }

    #[cold] #[inline(never)]
    pub(super) fn mark_mount_whole_cold(&self, summary: &scan::TreeScanSummary, whole_mounted: &mut Vec<bool>) {
        apply_scratch::mark_mounting_whole_subtrees(
            &self.tree,
            &summary.mount_whole,
            &summary.flags.portal_roots,
            &self.scene,
            whole_mounted,
        );
    }

    #[cold] #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sync_fit_ride_cold(&mut self, taffy: &LayoutEngine, old_scratch: &types::OldTreeScratch, undo: &types::CommitUndo, fit: (f32, f32), anchor_unchanged: bool, first: bool, rides_y: &mut Vec<bool>) {
        scan::sync_fit_ride(&mut self.tree, taffy, old_scratch, undo, &self.commit.virtuals, &mut self.scene, fit.0, fit.1, anchor_unchanged, first, rides_y);
    }

    #[cold] #[inline(never)]
    pub(super) fn mount_animated_node_cold(&mut self, i: usize, parent_id: Option<NodeId>, scene_rect: MRect, was_exiting: bool, mount: Mount) {
        let Self { tree, scene, commit, .. } = self;
        let node = tree.node(i);
        let id = node.id;
        let tr = exits::effective_transition(node, commit.defaults.default_transition);
        let mount_rect = if was_exiting { scene.store().target(id, prop::FRAME).unwrap_or(scene_rect) } else { scene_rect };
        let mut spec = NodeSpec::new(mount_rect).opacity(node.vis.opacity).radius(Corners(node.vis.radii())).transition(tr);
        if let Some(pid) = parent_id { spec = spec.parent(pid); }
        exits::sync_transition_motion(scene, id, node);
        scene.insert_delayed(id, spec, mount, node.vis.enter_delay);
        scene.set_external_slot(id, i as u32);
    }

    #[cold] #[inline(never)]
    pub(super) fn shift_flying_ride_cold(&mut self, id: NodeId, parent: Option<usize>, parent_dh: &[f32], fit_ride: f32) {
        if let Some(p) = parent && let Some(&dh) = parent_dh.get(p) && dh != 0.0 {
            let shift_y = dh * fit_ride;
            for f in &mut self.motion.flying { if f.0 == id { f.1.y += shift_y; } }
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn maybe_land_flight_cold(&mut self, id: NodeId, parent: Option<usize>, node_local: MRect, slid: &[bool], flying_idx: &mut flying::FlyingIndex, tracing: bool) -> bool {
        if !self.motion.flying.iter().any(|f| f.0 == id && (f.1 != node_local || parent.is_some_and(|p| slid.get(p).copied().unwrap_or(false)))) { return false; }
        self.motion.land_flight(&mut self.scene, id, tracing);
        flying_idx.rebuild(&self.motion.flying);
        true
    }

    #[cold] #[inline(never)]
    pub(super) fn reflow_layout_anim_cold(&self, i: usize, anim: Anim, turn: Option<[[Spring; 2]; 2]>, old_drawn: Option<usize>, size_instant: (f32, bool)) -> LayoutAnim {
        let (scene_h, instant) = size_instant;
        let node = self.tree.node(i);
        if let Some([[x, y], _]) = turn { LayoutAnim::axes(x, y) }
        else if node.vis.reflow_turn.is_none() && node.vis.growth_card.is_some()
            && (instant || apply_scratch::in_vertical_growth_row(self.tree.slots_slice(), &self.commit.virtuals, i))
            && old_drawn.is_some_and(|o| self.paint.drawn.get(o).is_some_and(|r| r[3] <= scene_h * self.paint.drawn_scale_at(o) + 0.5))
        { LayoutAnim::axes(anim, Anim::INSTANT) } else { LayoutAnim::new(anim) }
    }

    #[cold] #[inline(never)]
    pub(super) fn find_flying_cold(&self, id: NodeId, flying_idx: &flying::FlyingIndex, lands: bool, keeps_node_flight: bool, node_local: MRect) -> Option<usize> {
        if !lands { return flying_idx.position(id); }
        keeps_node_flight.then(|| {
            flying_idx.position(id).filter(|&idx| self.motion.flying[idx].1 == node_local)
                .or_else(|| self.motion.flying.iter().position(|f| f.0 == id && f.1 == node_local))
        }).flatten()
    }

    #[cold] #[inline(never)]
    pub(super) fn retarget_flying_cold(&mut self, f: usize, i: usize, parent_slid: bool, rects: (MRect, MRect), anims: (LayoutAnim, Anim)) {
        let Self { tree, motion, scene, .. } = self;
        let node = tree.node(i);
        let origin_x = tree.root_origins.get(i).map_or(0.0, |o| o[0]);
        let ((node_local, scene_rect), (layout_anim, anim_l)) = (rects, anims);
        if motion.flying[f].1 != node_local || parent_slid {
            motion.flying[f].1 = node_local;
            let la = if let Some(&anim) = node.matched_motion.as_deref() { LayoutAnim::new(anim) }
                else if layout_anim.x == Anim::INSTANT || layout_anim.y == Anim::INSTANT { LayoutAnim::new(anim_l) } else { layout_anim };
            let [drawn, speed] = motion.launches_mut().restart(scene, node.id, origin_x);
            scene.retarget_drawn(node.id, scene_rect, la.screen(), drawn, speed);
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn snap_live_size_anim_cold(&self, id: NodeId, live: &[crate::live::Bound], was: Option<MRect>, scene_rect: MRect, frame_anim: &mut LayoutAnim) {
        let (mut sx, mut sy) = (false, false);
        for b in live {
            if b.is_declarative() && b.enter.is_none_or(|a| a.is_instant()) {
                match b.property { crate::live::Property::Width => sx = true, crate::live::Property::Height => sy = true, _ => {} }
            }
        }
        if sx || sy {
            let idle = !self.scene.store().is_animating(id, prop::FRAME);
            if sx || (idle && was.is_some_and(|r| r.x == scene_rect.x && r.w == scene_rect.w)) { frame_anim.x = Anim::INSTANT; }
            if sy || (idle && was.is_some_and(|r| r.y == scene_rect.y && r.h == scene_rect.h)) { frame_anim.y = Anim::INSTANT; }
            frame_anim.lead = None;
        }
    }

    /// Reads the previous shape link from `OldTreeView` so in-place `TreeState` mutations do not
    /// self-compare against the incoming node (and avoids aliasing `&self.tree` with `&mut self`).
    #[cold] #[inline(never)]
    pub(super) fn retarget_shape_old(
        &mut self,
        i: usize,
        old_scratch: &types::OldTreeScratch,
        undo: &types::CommitUndo,
        old: Option<usize>,
        quiet: bool,
        keep_flight: bool,
    ) {
        let Self { tree, scene, reduced_motion, .. } = self;
        let n = tree.node(i);
        let Some(link) = n.vis.shape_builder.as_ref().and_then(|b| b.link()) else { return };
        let id = n.id;
        let animate = !quiet && !*reduced_motion;
        let old_view = tree.old_tree_view(old_scratch, undo);
        let prev = old.and_then(|o| old_view.old_node(o)?.vis.shape_builder.as_ref()?.link());
        if let Some(prev) = prev {
            let t = animate.then(|| scene_access::get_custom(scene, id, P_SHAPE_MIX).unwrap_or(1.0));
            if let Some((start, sign, spring)) = link.retarget(prev, t) {
                let v = scene.store().velocity(id, P_SHAPE_MIX).unwrap_or(0.0);
                scene_access::snap_mounted(scene, id, P_SHAPE_MIX, start);
                scene.animate_with_velocity(id, P_SHAPE_MIX, 1.0, v * sign, spring);
                if n.vis.reflow_motion { scene.store_mut().mark_reflow(id, P_SHAPE_MIX); }
            }
        }
        if link.active() && (animate || (keep_flight && scene.store().is_reflowing(id, P_SHAPE_MIX))) {
            let progress = if scene.store().is_animating(id, P_SHAPE_MIX) { scene_access::get_custom(scene, id, P_SHAPE_MIX) } else { None };
            link.sync(progress);
        } else {
            if scene.store().is_animating(id, P_SHAPE_MIX) { scene_access::snap_mounted(scene, id, P_SHAPE_MIX, 1.0); }
            link.sync(None);
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn note_landed_visuals_at(&mut self, i: usize, out_of_sight: bool, riding: bool, joins: bool) {
        let Self { tree, scene, motion, .. } = self;
        let node = tree.node(i);
        let id = node.id;
        let mut bits = 0u32;
        let radius_cut = (node.instant_changes() && !riding && !joins) || out_of_sight;
        if radius_cut
            && scene.get(id, prop::RADIUS).is_some_and(|prev| {
                prev.0.iter().zip(node.vis.radii()).any(|(a, b)| (a - b).abs() > 1e-4)
            })
        {
            bits |= rune_motion::Intent::SHAPE;
        }
        let opacity_cut = ((node.instant_changes() && !riding) || out_of_sight)
            && !node.live.iter().any(|b| b.property == crate::live::Property::Opacity);
        if opacity_cut
            && scene.get(id, prop::OPACITY).is_some_and(|prev| (prev - node.vis.opacity).abs() > 1e-4)
        {
            bits |= rune_motion::Intent::OPACITY;
        }
        motion.landed.note(id, bits);
    }

    /// Slot-indexed wrapper matching `RuntimeCore::apply_node_offset` without borrowing `self.tree`
    /// alongside `&mut self`.
    pub(super) fn apply_node_offset_at(
        &mut self,
        p: apply_scratch::OffsetApply,
        holds: &[(usize, f32)],
        slid: &mut Vec<bool>,
    ) -> (Option<rune_motion::Beat>, bool) {
        let Self { tree, scene, motion, reduced_motion, .. } = self;
        let node = tree.node(p.idx);
        let shift = node.vis.offset;
        let sequence_rest = match node.looping.as_deref().map(|l| l.kind) {
            Some(rune_motion::LoopKind::Sequence(q)) if q.moves() => Some(q.rest()),
            _ => None,
        };
        let non_icon_rotation_loop = node.vis.icon.is_none()
            && matches!(
                node.looping.as_deref().map(|l| l.kind),
                Some(rune_motion::LoopKind::Rotation | rune_motion::LoopKind::RotationPaced { .. })
            );
        let rotation_playing = (sequence_rest.is_some() || non_icon_rotation_loop)
            && !node.looping.as_deref().is_some_and(|l| l.held(*reduced_motion))
            && motion.loop_active(p.id, scene.store().node_time(p.id));
        if p.tracing && !p.first && p.was_present && !p.was_exiting && node.instant_changes() && !p.riding {
            let sr = sequence_rest.map(|b| (b.translate, b.rotate));
            let mut bits = 0u32;
            if (node.looping.is_none() || (sr.is_some() && !rotation_playing))
                && !node.live.iter().any(|b| b.property == crate::live::Property::Offset)
                && p.reorder_jump == 0.0
            {
                let lift = sr.map_or([0.0; 2], |(t, _)| t);
                let to = [node.vis.offset[0] + lift[0], node.vis.offset[1] + lift[1]];
                let prev = scene_access::get_offset_or_zero(scene, p.id);
                if (prev.x - to[0]).abs() > 1e-4 || (prev.y - to[1]).abs() > 1e-4 {
                    bits |= rune_motion::Intent::POSITION;
                }
            }
            if (scene_access::get_custom(scene, p.id, P_SCALE).unwrap_or(1.0) - node.static_scale).abs() > 1e-4 {
                bits |= rune_motion::Intent::POSITION | rune_motion::Intent::SIZE;
            }
            if !rotation_playing && !node.live.iter().any(|b| b.property == crate::live::Property::Rotation) {
                let turn = node.vis.rotate + sr.map_or(0.0, |(_, r)| r);
                if (scene.get(p.id, prop::ROTATION).unwrap_or(0.0) - turn).abs() > 1e-4 {
                    bits |= rune_motion::Intent::POSITION | rune_motion::Intent::SIZE;
                }
            }
            if !node.live.iter().any(|b| b.property == crate::live::Property::RotateY)
                && (scene_access::get_custom(scene, p.id, P_ROTATE_Y).unwrap_or(0.0) - node.vis.rotate_y).abs() > 1e-4
            {
                bits |= rune_motion::Intent::POSITION | rune_motion::Intent::SIZE;
            }
            if !node.live.iter().any(|b| b.property == crate::live::Property::RotateX)
                && (scene_access::get_custom(scene, p.id, P_ROTATE_X).unwrap_or(0.0) - node.vis.rotate_x).abs() > 1e-4
            {
                bits |= rune_motion::Intent::POSITION | rune_motion::Intent::SIZE;
            }
            motion.landed.note(p.id, bits);
        }
        if (node.looping.is_none() || (sequence_rest.is_some() && !rotation_playing))
            && !node.live.iter().any(|b| b.property == crate::live::Property::Offset)
            && (shift != [0.0; 2] || p.reorder_jump != 0.0 || (p.was_present && scene.store().has(p.id, prop::OFFSET)))
        {
            let lift = sequence_rest.map_or([0.0; 2], |b| b.translate);
            let to = rune_motion::Vec2::new(shift[0] + lift[0], shift[1] + lift[1]);
            if (p.transform_quiet || *reduced_motion) && p.reorder_jump == 0.0 {
                if p.rest_base_quiet {
                    scene_access::set_mounted(scene, p.id, prop::OFFSET, to);
                } else {
                    set_or_complete_reduced_scene(scene, p.id, prop::OFFSET, to, rune_motion::Vec2::ZERO, node.vis.offset_motion.as_deref().copied());
                }
            } else if scene.store().target(p.id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO) != to {
                if p.row_jump != 0.0 {
                    let now = scene_access::get_offset_or_zero(scene, p.id);
                    scene_access::set_mounted(scene, p.id, prop::OFFSET, rune_motion::Vec2::new(now.x, now.y + p.row_jump));
                    if slid.is_empty() { slid.resize(p.node_count, false); }
                    slid[p.idx] = true;
                }
                if let Some([_, axes]) = p.turn {
                    scene.animate_offset_axes(p.id, to, axes);
                } else {
                    scene_access::animate_mounted(scene, p.id, prop::OFFSET, to, node.vis.offset_motion.as_deref().copied().unwrap_or_else(|| p.spring_l.into()));
                }
            } else if p.reorder_jump != 0.0 {
                slide_reordered_scene(scene, p.id, p.reorder_jump, to, p.anim_l);
                if slid.is_empty() { slid.resize(p.node_count, false); }
                slid[p.idx] = true;
            }
        }
        if let Some(&(_, dx)) = holds.iter().find(|h| h.0 == p.idx)
            && node.looping.is_none()
            && !node.live.iter().any(|b| b.property == crate::live::Property::Offset)
        {
            let now = scene_access::get_offset_or_zero(scene, p.id);
            scene_access::set_mounted(scene, p.id, prop::OFFSET, rune_motion::Vec2::new(now.x + dx, now.y));
            scene_access::animate_mounted(scene, p.id, prop::OFFSET, rune_motion::Vec2::new(shift[0], shift[1]), node.vis.offset_motion.as_deref().copied().unwrap_or_else(|| p.spring_l.into()));
            if slid.is_empty() { slid.resize(p.node_count, false); }
            slid[p.idx] = true;
        }
        (sequence_rest, rotation_playing)
    }

    #[cold] #[inline(never)]
    pub(super) fn apply_scale_track_cold(&mut self, i: usize, k: f32, transform_quiet: bool, spring_l: Spring) {
        let (id, motion, has_live_scale) = {
            let node = self.tree.node(i);
            (node.id, node.vis.scale_motion.as_deref().copied(), node.live.iter().any(|b| b.property == crate::live::Property::Scale))
        };
        let anim = motion.unwrap_or_else(|| spring_l.into());
        let starting = !transform_quiet && !self.reduced_motion && anim.curve != rune_motion::Curve::Instant && self.scene.store().target(id, P_SCALE) != Some(k);
        self.snap_or_animate(id, P_SCALE, k, transform_quiet, 1.0, motion, spring_l);
        if starting && !has_live_scale {
            self.paint.record_static_scale_target(id, self.scene.store().target(id, P_SCALE).unwrap_or(k));
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn apply_rotations_cold(&mut self, i: usize, turn: f32, sequence_playing: bool, was_present: bool, rest_base_quiet: bool, spring_l: Spring) {
        let (id, rot_m, live_rot, ry, ry_m, live_ry, rx, rx_m, live_rx) = {
            let node = self.tree.node(i);
            (
                node.id,
                node.vis.rotate_motion.as_deref().copied(),
                node.live.iter().any(|b| b.property == crate::live::Property::Rotation),
                node.vis.rotate_y,
                node.vis.rotate_y_motion.as_deref().copied(),
                node.live.iter().any(|b| b.property == crate::live::Property::RotateY),
                node.vis.rotate_x,
                node.vis.rotate_x_motion.as_deref().copied(),
                node.live.iter().any(|b| b.property == crate::live::Property::RotateX),
            )
        };
        if !sequence_playing && !live_rot && (turn != 0.0 || (was_present && self.scene.store().has(id, prop::ROTATION))) {
            self.snap_or_animate(id, prop::ROTATION, turn, rest_base_quiet, 0.0, rot_m, spring_l);
        }
        for (angle, has_live, prop_id, motion) in [
            (ry, live_ry, P_ROTATE_Y, ry_m),
            (rx, live_rx, P_ROTATE_X, rx_m),
        ] {
            if !has_live && (angle != 0.0 || (was_present && self.scene.store().has(id, prop_id))) {
                self.snap_or_animate(id, prop_id, angle, rest_base_quiet, 0.0, motion, spring_l);
            }
        }
    }

    #[inline]
    pub(super) fn prepare_launch_text_layouts_tree(&mut self, taffy: &mut LayoutEngine) -> bool {
        if !self.motion.launches().pending() {
            return false;
        }
        if self.tree.has_released_text_layouts {
            std::mem::swap(&mut self.commit.layout, taffy);
            for i in 0..self.tree.slot_cap() {
                if self.tree.is_present(i) && self.tree.node(i).layout_released() {
                    self.ensure_text_layout(i);
                }
            }
            std::mem::swap(&mut self.commit.layout, taffy);
        }
        true
    }

    #[cold] #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn match_elements_cold(&mut self, taffy: &LayoutEngine, old_scratch: &types::OldTreeScratch, undo: &types::CommitUndo, arrivals: &[(std::rc::Rc<str>, usize, bool)], tx: &Tx, instant: bool, old_fit_offset: f32) {
        let old_root_dy = if self.host.page.is_some() { -self.page_offset() } else { old_fit_offset };
        let old = self.tree.old_tree_view(old_scratch, undo);
        self.motion.match_elements(&self.tree, old, self.tree.prev_geom(taffy), &self.paint, &mut self.scene, &mut self.commit, apply_geom(&self.tree, taffy), arrivals, tx, instant, self.reduced_motion, old_root_dy, self.env.scale);
    }

    #[cold] #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn launch_elements_cold(&mut self, taffy: &LayoutEngine, old_scratch: &types::OldTreeScratch, undo: &types::CommitUndo, tx: &Tx, instant: bool, now: f64, tracing: bool) {
        let mut cleared = Vec::new();
        {
            let old = self.tree.old_tree_view(old_scratch, undo);
            self.motion.launch_elements(&self.tree, taffy, old, &self.paint, &mut self.scene, apply_geom(&self.tree, taffy), &self.commit, tx, instant, now, self.env.scale, self.reduced_motion, tracing, &mut cleared);
        }
        for s in cleared {
            self.tree.set_implicit_static(s, false);
            self.tree.clear_implicit_unpresented(s);
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn clear_hidden_touch_scroll_cold(&mut self, scroll: &[usize]) {
        if let Some(ts) = self.pointer.touch_scroll()
            && scroll.iter().any(|&si| self.tree.is_present(si) && {
                let n = self.tree.node(si);
                n.id == ts.id() && n.hidden()
            })
        {
            *self.pointer.touch_scroll_mut() = None;
        }
    }
}
