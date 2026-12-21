//! Outlined cold branches for [`RuntimeCore::apply`].
//!
//! Keeps rare commit paths (in-place retained patch setup, host-read option updates, virtual cull
//! retirement, secure concealing detection, content-sized window fitting, landing holds, time-scale
//! sync, `mount_whole`, animated mounts, flights, reflow animation, declarative live-size snapping,
//! scale/rotation tracks, matched launches, and hidden touch-scroll cleanup) out of line so the hot
//! streaming commit loop stays straight-line and compact.

use super::*;

#[derive(Clone, Copy)]
pub(super) struct GeomRefs<'a> {
    pub(super) taffy: &'a LayoutEngine, pub(super) overrides: &'a HashMap<NodeId, MRect>, pub(super) origins: &'a [[f32; 2]],
}

impl<'a> GeomRefs<'a> {
    #[inline]
    fn curr<'b>(self, exiting: &'b HashMap<NodeId, rune_layout::BoxLayout>) -> types::NodeGeom<'b> where 'a: 'b {
        types::NodeGeom::curr(self.taffy, self.overrides, exiting, &[], self.origins)
    }
}

pub(super) struct HostReads {
    pub(super) window_size: Option<cx::WindowSizeRead>, pub(super) wm_state: Option<bool>,
    pub(super) window_focused: Option<bool>, pub(super) primary_pointer: Option<bool>,
    pub(super) edr_headroom: Option<bool>, pub(super) shader_status: Option<Vec<u64>>,
    pub(super) shader_epoch: Option<measure::scratch::ScratchEpoch>, pub(super) network_status: Option<bool>,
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
            || self.network_status.is_some() || self.shortcuts_inhibit_status.is_some() || self.blur_allowed.is_some()
            || self.system_screen_reader.is_some() || self.clock_generation.is_some() || self.keyboard_inset.is_some()
            || self.view_wall_wake.is_some() || self.app_drag.is_some()
    }
}

#[cold] #[inline(never)]
pub(super) fn fill_in_place_skip_spans_cold(ip: retained::InPlaceApplyInfo, skip_spans: &mut Vec<memo_reuse::CleanApplySpan>) {
    skip_spans.clear();
    skip_spans.push(memo_reuse::CleanApplySpan { new_start: 0, old_start: 0, len: ip.start });
    if ip.end < ip.total_len {
        skip_spans.push(memo_reuse::CleanApplySpan { new_start: ip.end, old_start: ip.end, len: ip.total_len - ip.end });
    }
}

impl RuntimeCore {
    #[cold] #[inline(never)]
    pub(super) fn setup_in_place_retained_cold(&mut self, patch: retained::InPlaceRetainedPatch, nodes: &mut Vec<Node>, next_origins: &mut Vec<[f32; 2]>) -> retained::InPlaceApplyInfo {
        debug_assert_eq!(self.tree.nodes.len(), patch.total_len);
        debug_assert_eq!(patch.old_interior.len(), patch.end - patch.start);
        self.commit.memo_reuse.recycle_geom_scratch(std::mem::take(next_origins), HashMap::default(), false);
        *nodes = std::mem::replace(&mut self.tree.nodes, patch.old_interior);
        *next_origins = std::mem::replace(&mut self.tree.root_origins, patch.old_interior_origins);
        retained::InPlaceApplyInfo {
            container_idx: patch.container_idx, start: patch.start, end: patch.end, total_len: patch.total_len,
            inner_reused_start: patch.inner_reused_start, inner_reused_end: patch.inner_reused_end,
        }
    }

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
        if let Some(read) = reads.network_status { self.host.network_status_read = read; } if let Some(read) = reads.shortcuts_inhibit_status { self.host.shortcuts_inhibit_status_read = read; }
        if let Some(read) = reads.blur_allowed { self.host.blur_allowed_read = read; } if let Some(read) = reads.system_screen_reader { self.host.system_screen_reader_read = read; }
        if let Some(read) = reads.clock_generation { self.host.clock_generation_read = read; } if let Some(read) = reads.keyboard_inset { self.host.keyboard_inset_read = read; }
        if let Some(wake) = reads.view_wall_wake { self.host.base_view_wall_wake = wake; } if let Some(read) = reads.app_drag { self.pointer.app_drag.preview.note_view_commit(read.mask, read.drag); }
    }

    #[cold] #[inline(never)]
    pub(super) fn retire_virtual_culled_cold(&mut self, culled: &mut Vec<bool>, tracing: bool) {
        scan::retire_virtual_culled(&self.commit.virtual_culled, &self.tree.nodes, &self.tree.path_ids, &mut self.scene, &mut self.motion.grows, culled, tracing.then_some(&mut self.motion.landed));
        self.motion.mark_growth_active();
    }

    #[cold] #[inline(never)]
    pub(super) fn detect_concealing_cold(&self, has_revealed: bool, kind: relayout::CommitKind, nodes: &[Node], concealed: &mut Vec<bool>) -> bool { scan::detect_concealing(has_revealed, kind, &self.tree.nodes, nodes, concealed) }

    #[cold] #[inline(never)]
    pub(super) fn fit_content_window_cold(&mut self, nodes: &[Node], geom: GeomRefs<'_>, anchors: (crate::ResizeAnchor, crate::ResizeAnchor), tx: &Tx, flags: (bool, bool)) -> (f32, f32, f32) {
        let ((prev_anchor, anchor), (first, in_place)) = (anchors, flags);
        let fit_ride = if self.host.content_sizing.fits_height() && !self.host.native_overlay && self.host.page.is_none() { anchor.vertical_fraction() } else { 0.0 };
        let old_fit_offset = if in_place { 0.0 } else { self.tree.nodes.first().map_or(0.0, |r| self.fit_anchor_offset_for(self.tree.prev_geom(geom.taffy).h(r), prev_anchor)) };
        let new_fit_offset = nodes.first().map_or(0.0, |r| self.fit_anchor_offset_for(geom.curr(&self.tree.exiting_boxes).h(r), anchor));
        if let Some(root) = nodes.first() {
            let rsz = geom.curr(&self.tree.exiting_boxes).size(root);
            self.fit_window(rsz, tx, first);
        }
        (fit_ride, old_fit_offset, old_fit_offset - new_fit_offset)
    }

    #[cold] #[inline(never)]
    pub(super) fn compute_landing_holds_cold(&mut self, nodes: &[Node], geom: GeomRefs<'_>, summary: &scan::TreeScanSummary, held: &mut Vec<bool>, old_finder: &mut paint_tracks::Finder) -> Vec<(usize, f32)> {
        let ng = geom.curr(&self.tree.exiting_boxes);
        if scan::any_landing_hold_changing(nodes, ng, &self.scene, summary, true, self.reduced_motion) {
            self.motion.landing_holds(nodes, ng, &self.tree.nodes, self.paint.seen(), &self.scene, true, self.reduced_motion, held, old_finder)
        } else { held.clear(); Vec::new() }
    }

    #[cold] #[inline(never)]
    pub(super) fn collect_unseen_gone_cold(&self, any_replaced: bool, drew_nothing: &mut Vec<bool>, unseen_ids: &mut HashSet<NodeId>) {
        self.drew_nothing_into(drew_nothing);
        if any_replaced && !drew_nothing.is_empty() {
            unseen_ids.extend(self.tree.nodes.iter().zip(drew_nothing.iter()).filter(|&(_, &u)| u).map(|(n, _)| n.id));
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn sync_time_scales_cold(&mut self, nodes: &[Node], time_scales: &mut Vec<f32>) { self.motion.sync_time_scales(&mut self.scene, nodes, time_scales, false); }

    #[cold] #[inline(never)]
    pub(super) fn mark_mount_whole_cold(&self, nodes: &[Node], summary: &scan::TreeScanSummary, whole_mounted: &mut Vec<bool>) { apply_scratch::mark_mounting_whole_subtrees(nodes, &summary.mount_whole, &summary.flags.portal_roots, summary.flags.has_non_preorder(), &self.scene, whole_mounted); }

    #[cold] #[inline(never)]
    pub(super) fn sync_fit_ride_cold(&mut self, nodes: &[Node], fit: (f32, f32), anchor_unchanged: bool, first: bool, rides_y: &mut Vec<bool>) { scan::sync_fit_ride(nodes, &self.commit.virtuals, &mut self.scene, fit.0, fit.1, anchor_unchanged, first, rides_y); }

    #[cold] #[inline(never)]
    pub(super) fn mount_animated_node_cold(&mut self, node: &Node, parent_id: Option<NodeId>, scene_rect: MRect, was_exiting: bool, mount: Mount) {
        let id = node.id;
        let tr = node.transition().unwrap_or_else(Transition::opacity);
        let mount_rect = if was_exiting { self.scene.store().target(id, prop::FRAME).unwrap_or(scene_rect) } else { scene_rect };
        let mut spec = NodeSpec::new(mount_rect).opacity(node.vis.opacity).radius(Corners(node.vis.radii())).transition(tr);
        if let Some(pid) = parent_id { spec = spec.parent(pid); }
        exits::sync_transition_motion(&mut self.scene, id, node);
        self.scene.insert_delayed(id, spec, mount, node.vis.enter_delay);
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
    pub(super) fn reflow_layout_anim_cold(&self, nodes: &[Node], i: usize, anim: Anim, turn: Option<[[Spring; 2]; 2]>, old_drawn: Option<usize>, size_instant: (f32, bool)) -> LayoutAnim {
        let (scene_h, instant) = size_instant;
        if let Some([[x, y], _]) = turn { LayoutAnim::axes(x, y) }
        else if nodes[i].vis.reflow_turn.is_none() && nodes[i].vis.growth_card.is_some()
            && (instant || apply_scratch::in_vertical_growth_row(nodes, &self.commit.virtuals, i))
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
    pub(super) fn retarget_flying_cold(&mut self, f: usize, node: &Node, origin_x: f32, parent_slid: bool, rects: (MRect, MRect), anims: (LayoutAnim, Anim)) {
        let ((node_local, scene_rect), (layout_anim, anim_l)) = (rects, anims);
        if self.motion.flying[f].1 != node_local || parent_slid {
            self.motion.flying[f].1 = node_local;
            let la = if let Some(&anim) = node.matched_motion.as_deref() { LayoutAnim::new(anim) }
                else if layout_anim.x == Anim::INSTANT || layout_anim.y == Anim::INSTANT { LayoutAnim::new(anim_l) } else { layout_anim };
            let [drawn, speed] = self.motion.launches_mut().restart(&self.scene, node.id, origin_x);
            self.scene.retarget_drawn(node.id, scene_rect, la.screen(), drawn, speed);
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

    #[cold] #[inline(never)]
    pub(super) fn apply_scale_track_cold(&mut self, node: &Node, k: f32, transform_quiet: bool, spring_l: Spring) {
        let id = node.id;
        let motion = node.vis.scale_motion.as_deref().copied();
        let anim = motion.unwrap_or_else(|| spring_l.into());
        let starting = !transform_quiet && !self.reduced_motion && anim.curve != rune_motion::Curve::Instant && self.scene.store().target(id, P_SCALE) != Some(k);
        self.snap_or_animate(id, P_SCALE, k, transform_quiet, 1.0, motion, spring_l);
        if starting && !node.live.iter().any(|b| b.property == crate::live::Property::Scale) {
            self.paint.record_static_scale_target(id, self.scene.store().target(id, P_SCALE).unwrap_or(k));
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn apply_rotations_cold(&mut self, node: &Node, turn: f32, sequence_playing: bool, was_present: bool, rest_base_quiet: bool, spring_l: Spring) {
        let id = node.id;
        if !sequence_playing && !node.live.iter().any(|b| b.property == crate::live::Property::Rotation) && (turn != 0.0 || (was_present && self.scene.store().has(id, prop::ROTATION))) {
            self.snap_or_animate(id, prop::ROTATION, turn, rest_base_quiet, 0.0, node.vis.rotate_motion.as_deref().copied(), spring_l);
        }
        for (angle, live_prop, prop_id, motion) in [
            (node.vis.rotate_y, crate::live::Property::RotateY, P_ROTATE_Y, node.vis.rotate_y_motion.as_deref().copied()),
            (node.vis.rotate_x, crate::live::Property::RotateX, P_ROTATE_X, node.vis.rotate_x_motion.as_deref().copied()),
        ] {
            if !node.live.iter().any(|b| b.property == live_prop) && (angle != 0.0 || (was_present && self.scene.store().has(id, prop_id))) {
                self.snap_or_animate(id, prop_id, angle, rest_base_quiet, 0.0, motion, spring_l);
            }
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn match_elements_cold(&mut self, nodes: &[Node], geom: GeomRefs<'_>, arrivals: &[(std::rc::Rc<str>, usize, bool)], tx: &Tx, instant: bool, old_fit_offset: f32) {
        let old_root_dy = if self.host.page.is_some() { -self.page_offset() } else { old_fit_offset };
        self.motion.match_elements(&self.tree, self.tree.prev_geom(geom.taffy), &self.paint, &mut self.scene, &mut self.commit, nodes, geom.curr(&self.tree.exiting_boxes), arrivals, tx, instant, self.reduced_motion, old_root_dy, self.env.scale);
    }

    #[cold] #[inline(never)]
    pub(super) fn launch_elements_cold(&mut self, nodes: &[Node], geom: GeomRefs<'_>, tx: &Tx, instant: bool, now: f64, tracing: bool) { self.motion.launch_elements(&self.tree, &self.paint, &mut self.scene, nodes, geom.curr(&self.tree.exiting_boxes), &self.commit, tx, instant, now, self.env.scale, self.reduced_motion, tracing); }

    #[cold] #[inline(never)]
    pub(super) fn clear_hidden_touch_scroll_cold(&mut self, nodes: &[Node], scroll: &[usize]) {
        if let Some(ts) = self.pointer.touch_scroll() && scroll.iter().any(|&si| nodes[si].id == ts.id() && nodes[si].hidden()) {
            *self.pointer.touch_scroll_mut() = None;
        }
    }
}
