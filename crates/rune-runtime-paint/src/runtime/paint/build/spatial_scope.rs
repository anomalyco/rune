//! Content-local spatial scope push/pop, instance tagging, sticky placement, and pure-scroll fast
//! path for `SpatialNode` emission (always enabled outside test overrides).
//!
//! Isolated `Kind::Layer` scopes (`El::cache`, blur, backdrop blur, effect, shader, affine,
//! perspective, turn, `scroll_fade_blur`), active `.growth(...)` stacks, `below_sticky` / sticky
//! fade-exemption, `stuck_fade`, fractional-edge sticky nodes, scrollports containing an
//! `El::above` / `El::raise` descendant or an `El::above` anchor/boundary target, and overflow
//! past 255 non-identity nodes fail closed to `sid = 0` (or the enclosing scope) so unrelated
//! sibling scrollports stay on `SpatialNode` while rendered pixels match the flat (`sid = 0`) path.

#![forbid(unsafe_code)]

use crate::el::{ClipAxes, StickyEdge};
use crate::render::{Instance, Kind, MAX_SPATIAL_NODES, NO_CLIP};
use rune_paint::pack_kind_spatial;
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use crate::runtime::paint::soft_edges::{inherit_fade, mixed_fade_overlap_mask};
mod live_leaf;
mod rigid;
mod rigid_offset;
mod scroll_rigid;
use scroll_rigid::{spatial_rigid_raw, try_commit_spatial_rigid_scroll};
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))] pub(crate) use rigid::reconcile_rigid_scopes;

use crate::runtime::paint::spatial::{
    self, MAX_PROMOTED_LIVE_RECTS, SpatialEntry, SpatialKind, SpatialPureScrollStamp,
    SpatialSticky, has_nonzero_fade,
};
use rune_motion::NodeId;

use crate::runtime::{HashMap, types::ScrollState};

use super::*;

const MAX_SPATIAL_RETRIES: u8 = 32;
const SPATIAL_REBASE_KEEP_PT: f64 = 16_384.0;
const SPATIAL_REBASE_KEEP_PX: f64 = 65_536.0;
const SPATIAL_REBASE_MAX_PX: f64 = (1u64 << 40) as f64;
const FX_K: u64 = 0x517c_c1b7_2722_0a95;

#[inline]
fn spatial_scroll_rel_ok(base_y: f64, drawn_y: f64, s: f32) -> bool {
    if !drawn_y.is_finite() { return false; }
    if base_y == 0.0 {
        return drawn_y == f64::from(drawn_y as f32)
            && drawn_y.abs() < crate::el::virtual_list::VIRTUAL_REBASE_THRESHOLD;
    }
    let rel = drawn_y - base_y;
    rel.is_finite() && rel.abs() < SPATIAL_REBASE_KEEP_PT && (rel * f64::from(s)).abs() < SPATIAL_REBASE_KEEP_PX
}

#[inline]
fn choose_scroll_base_y(sp: &spatial::SpatialTree, id: NodeId, drawn_y: f64, s: f32) -> Option<f64> {
    if !drawn_y.is_finite() || !s.is_finite() || s <= 0.0 { return None; }
    if sp.prev_had_spatial
        && let Some(ps) = sp.prev_scopes.iter().skip(1).find(|ps| ps.node_id == id && ps.kind == SpatialKind::Scroll)
        && ps.base_y_pt != 0.0
        && spatial_scroll_rel_ok(ps.base_y_pt, drawn_y, s)
    {
        return Some(ps.base_y_pt);
    }
    if spatial_scroll_rel_ok(0.0, drawn_y, s) { return Some(0.0); }
    let span = crate::el::virtual_list::SCENE_ORIGIN_SPAN;
    let base = (drawn_y / span).floor() * span;
    let base_px = base * f64::from(s);
    if base == 0.0 || !base.is_finite() || !base_px.is_finite() || base_px.abs() >= SPATIAL_REBASE_MAX_PX {
        return None;
    }
    spatial_scroll_rel_ok(base, drawn_y, s).then_some(base)
}

#[inline(always)] fn fx_step(acc: u64, word: u64) -> u64 { (acc.rotate_left(5) ^ word).wrapping_mul(FX_K) }

/// Inputs passed from `finish_node_paint` when evaluating whether scrollport `i` opens a spatial
/// scope for its descendants.
#[doc(hidden)] pub struct SpatialScrollArgs<'a> {
    #[doc(hidden)] pub i: usize, #[doc(hidden)] pub s: f32, #[doc(hidden)] pub r: [f32; 4],
    #[doc(hidden)] pub presented_bottom_pt: f32, #[doc(hidden)] pub sc: f32,
    #[doc(hidden)] pub anchor: [f32; 2], #[doc(hidden)] pub anchor_to: [f32; 2],
    #[doc(hidden)] pub turn_index: u32, #[doc(hidden)] pub snap_off: bool,
    #[doc(hidden)] pub has_own_turn: bool, #[doc(hidden)] pub has_cover: bool, #[doc(hidden)] pub has_origin_contain: bool,
    #[doc(hidden)] pub in_cache: bool, #[doc(hidden)] pub open_cache: bool, #[doc(hidden)] pub skip_paint: bool,
    #[doc(hidden)] pub is_flight: bool, #[doc(hidden)] pub raised: bool, #[doc(hidden)] pub loop_drawn: bool,
    #[doc(hidden)] pub pinh: &'a Inh, #[doc(hidden)] pub pcold_buf: Option<&'a InhCold>,
    #[doc(hidden)] pub next_cold: Option<&'a mut InhCold>, #[doc(hidden)] pub layers: &'a [(usize, usize, usize)],
    #[doc(hidden)] pub pre_offset: (f32, f32, [f32; 2]),
    #[doc(hidden)] pub dx: &'a mut f32, #[doc(hidden)] pub dy: &'a mut f32, #[doc(hidden)] pub next_rigid: &'a mut [f32; 2],
    #[doc(hidden)] pub clip: &'a mut [f32; 4], #[doc(hidden)] pub hit_clip: &'a mut [f32; 4],
    #[doc(hidden)] pub fade: &'a mut [f32; 4], #[doc(hidden)] pub fade_origin: &'a mut [f32; 4],
    #[doc(hidden)] pub hit_fade: &'a mut [f32; 4], #[doc(hidden)] pub hit_origin: &'a mut [f32; 4],
    #[doc(hidden)] pub rounded: &'a mut Option<([f32; 4], [f32; 4])>,
    #[doc(hidden)] pub outer_fade: ([f32; 4], [f32; 4]),
}

impl PaintBuildSpatialScopeCoreExt for RuntimeCore {
    #[inline]
    fn begin_spatial_frame(&mut self, retry: bool, vp: [f32; 4]) {
        if self.paint.spatial.disabled || !spatial::spatial_nodes_enabled() {
            if !self.paint.spatial.is_empty() || self.paint.spatial.prev_had_spatial {
                self.paint.spatial.clear();
                self.paint.keep.or_insert().off_once = true;
            } else {
                self.paint.spatial.frame_enabled = false;
            }
            return;
        }
        let allow = !self.paint.is_snapshot()
            && self.paint.paint_rank.is_none()
            && !self.paint.has_lifted_anchors()
            && (!retry || self.paint.spatial.retry_count < MAX_SPATIAL_RETRIES);
        let nodes_gen = self.tree.nodes_gen();
        self.paint.spatial.begin_pass(retry, vp, nodes_gen, allow);
        if !retry { self.paint.spatial.sync_live_resize_x(self.frame.live_size_springs, self.frame.live_layout_gen); rigid::sync_rigid_frame(self); }
    }

    #[inline]
    fn close_spatial_scopes_for_node(&mut self, node_parent: Option<usize>, lifted: bool) {
        if lifted {
            // Check all emitted entries (not just `active_stack`) so Pass-1 lifted/raised nodes
            // arriving after an ancestor scrollport already popped spill that ancestor too.
            for sid in 1..self.paint.spatial.entries.len() {
                let e = self.paint.spatial.entries[sid];
                if !e.is_sticky()
                    && node_parent.is_some_and(|p| self.tree.contains_descendant(e.node_idx, p))
                    && self.paint.spatial.record_spilled(e.node_id)
                {
                    self.paint.spatial.needs_retry = true;
                }
            }
            self.disable_keep_for_spatial_retry();
            self.paint.spatial.active_stack.clear();
            return;
        }
        while let Some(&(owner, _)) = self.paint.spatial.active_stack.last() {
            if node_parent.is_some_and(|p| self.tree.contains_descendant(owner, p)) { break; }
            self.paint.spatial.active_stack.pop();
        }
    }

    /// Pauses `PaintKeep` recording for the aborted tail of Pass 0 without setting `off_once`.
    #[inline(always)]
    fn disable_keep_for_spatial_retry(&mut self) {
        if self.paint.spatial.needs_retry { self.paint.keep.or_insert().recording = false; }
    }

    #[cold]
    #[inline(never)]
    fn spill_active_spatial(&mut self) {
        self.paint.spatial.mark_active_spilled();
        self.disable_keep_for_spatial_retry();
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn apply_spatial_sticky(
        &mut self, i: usize, node_parent: Option<usize>, p: &rune_motion::Presented,
        sticky_y: Option<(StickyEdge, f32, bool)>, sticky_x: Option<(StickyEdge, f32)>,
        pinh: &mut Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>,
        layers: &[(usize, usize, usize)],
    ) -> f32 {
        if self.paint.spatial.needs_retry { return 1.0; }
        let Some(pr) = node_parent else { self.spill_active_spatial(); return 1.0; };
        let n = self.tree.node(i);
        let pmod = self.paint.inh_mod_of(pinh);
        let pcold = *pcold_buf.as_ref().unwrap_or_else(|| self.paint.inh_cold_of(pinh));
        let parent_sid = self.paint.spatial.cur_sid();
        let has_stuck_shadow = n.sticky.as_deref().is_some_and(|st| !st.shadows.is_empty());
        let bad_sticky = n.sticky.as_deref().is_some_and(|st| st.fade.is_some() || st.reveal.is_some());
        let has_band = crate::runtime::scroll::edge::sticky_band_for(&self.scroll.sticky_bands, pr).is_some();
        let is_virtual_sticky_section = !self.commit.virtuals.is_empty()
            && sticky_y.is_some_and(|(edge, ..)| {
                crate::runtime::scroll::sticky::virtual_stack::virtual_sticky_section_tree(
                    &self.tree,
                    &self.commit.virtuals,
                    i,
                    pr,
                    edge,
                )
                .is_some()
            });
        if !layers.is_empty() || self.paint.spatial.current_is_leaf() || !self.paint.spatial.can_push()
            || (pmod.scale - 1.0).abs() > 1e-5 || pmod.turn != 0 || pinh.in_cache()
            || pinh_clips.1 != NO_CLIP || pcold.rounded.is_some() || has_nonzero_fade(pcold.paint_fade)
            || bad_sticky || has_band || self.scroll.hold_of(&n.path).is_some()
            || !self.paint.row_dy.is_empty() || is_virtual_sticky_section || n.above.is_some()
        {
            self.spill_active_spatial();
            return 1.0;
        }
        let own_off = self.scene_get(n.id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
        let pe = self.paint.spatial.entries[usize::from(parent_sid)];
        let top64 = f64::from(p.rect.y - own_off.y) + f64::from(pinh.dy) + pcold.scroll_dy_err;
        let thresh = crate::el::virtual_list::VIRTUAL_REBASE_THRESHOLD;
        let sticky_base = if sticky_y.is_some() && pe.is_scroll() && pe.base_y_pt != 0.0 {
            if (top64 + pe.base_y_pt).abs() < thresh { pe.base_y_pt }
            else if top64.abs() < thresh { 0.0 }
            else { self.spill_active_spatial(); return 1.0; }
        } else { 0.0 };
        let top = if sticky_base != 0.0 { (top64 + sticky_base) as f32 } else { p.rect.y - own_off.y + pinh.dy };
        let left = p.rect.x - own_off.x + pinh.dx;
        let row_h = self.paint.row_h_at(i);
        let h = if row_h >= 0.0 { row_h } else { p.rect.h };
        let local_rect = [top, top + h, left, left + p.rect.w];
        let s = self.env.scale;
        let is_frac = |v: f32| v.is_finite() && (v * s - (v * s).round()).abs() > 1e-4;
        let mut spec = SpatialSticky {
            edge_y: None, edge_x: None, local_rect,
            local_box: [f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY],
            band_y: [f32::NEG_INFINITY, f32::INFINITY], band_x: [f32::NEG_INFINITY, f32::INFINITY],
            vp_y_parent_sid: 0, vp_x_parent_sid: 0,
        };
        if let Some((edge, inset, tail)) = sticky_y {
            let (frame, Some(vp_idx)) = self.sticky_frame_of(i, edge) else { self.spill_active_spatial(); return 1.0; };
            let Some(vp_parent) = self.paint.spatial.find_vp_parent_sid(vp_idx) else { self.spill_active_spatial(); return 1.0; };
            let eff_inset = if tail { inset - h } else { inset };
            let target = if edge == StickyEdge::Top { frame[0] + eff_inset } else { frame[1] - eff_inset };
            if (sticky_base != 0.0 && pe.node_idx != vp_idx) || self.tree.node(vp_idx).scroll_edges.fade > 0.0 || pcold.snap_phase_exact != 0.0 || is_frac(local_rect[0]) || is_frac(local_rect[1]) || is_frac(target) || self.paint.spatial.active_rigid_sid().is_some_and(|rsid| vp_parent < rsid && self.paint.spatial.rigid_has_axis_residual(rsid, 1, s)) {
                self.spill_active_spatial();
                return 1.0;
            }
            spec.edge_y = Some((edge, eff_inset));
            spec.band_y = [frame[0], frame[1]];
            (spec.local_box[0], spec.local_box[1], spec.vp_y_parent_sid) = (frame[2], frame[3], vp_parent);
        }
        if let Some((edge, inset)) = sticky_x {
            let (frame, Some(vp_idx)) = self.sticky_frame_of(i, edge) else { self.spill_active_spatial(); return 1.0; };
            let Some(vp_parent) = self.paint.spatial.find_vp_parent_sid(vp_idx) else { self.spill_active_spatial(); return 1.0; };
            let target = if edge == StickyEdge::Left { frame[4] + inset } else { frame[5] - inset };
            if self.tree.node(vp_idx).scroll_edges.fade > 0.0 || is_frac(local_rect[2]) || is_frac(local_rect[3]) || is_frac(target) || self.paint.spatial.active_rigid_sid().is_some_and(|rsid| vp_parent < rsid && self.paint.spatial.rigid_has_axis_residual(rsid, 0, s)) {
                self.spill_active_spatial();
                return 1.0;
            }
            spec.edge_x = Some((edge, inset));
            spec.band_x = [frame[4], frame[5]];
            (spec.local_box[2], spec.local_box[3], spec.vp_x_parent_sid) = (frame[6], frame[7], vp_parent);
        }
        let sb_frac = spatial::base_frac_px(sticky_base, s);
        let entry = SpatialEntry {
            parent: parent_sid, node_id: self.tree.node(i).id, node_idx: i, kind: SpatialKind::Sticky,
            has_stuck_shadow, base_y_pt: sticky_base, snap_phase_px: [0.0, sb_frac],
            snap_int: pe.snap_int, outline_glide: pe.outline_glide, rigid_corr_px: pe.rigid_corr_px,
            pixel_locked_y: pe.pixel_locked_y, sticky: Some(spec), ..SpatialEntry::IDENTITY
        };
        let Some(sid) = self.paint.spatial.push_entry(entry, s) else { self.spill_active_spatial(); return 1.0; };
        if sticky_base != 0.0 {
            let pc = pcold_buf.get_or_insert_with(|| *self.paint.inh_cold_of(pinh));
            scroll_pose::add_f64_err(&mut pinh.dy, &mut pc.scroll_dy_err, sticky_base);
            scroll_pose::add_f64_err(&mut pinh.rigid[1], &mut pc.scroll_rigid_err, sticky_base);
            if sb_frac != 0.0 {
                let rem = f64::from(pc.snap_phase) + pc.snap_phase_err - sb_frac;
                let r32 = if rem.abs() < 1e-11 { 0.0 } else { rem as f32 };
                (pc.snap_phase, pc.snap_phase_err) = (r32, if rem.abs() < 1e-11 { 0.0 } else { rem - f64::from(r32) });
            }
        }
        self.paint.spatial.active_stack.push((i, sid));
        let off = self.paint.spatial.entries[usize::from(sid)].offset_pt;
        let stuck_xy = [off[0] as f32, (off[1] + sticky_base) as f32];
        if let Some(slot) = self.scroll.stuck.get_mut(i) { *slot = stuck_xy; }
        if has_stuck_shadow {
            let alpha = self.stuck_shadow_alpha(i);
            self.paint.spatial.entries[usize::from(sid)].shadow_alpha_baked = alpha;
        }
        if stuck_xy[1] > 0.0 { self.scroll.sticky_nodes.record_painted(i); }
        1.0
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn try_open_spatial_promoted_scope(&mut self, i: usize, p: &mut rune_motion::Presented, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>, layers: &[(usize, usize, usize)], is_flight: bool, raised: bool, s: f32) -> bool {
        if rigid::rebase_active_rigid(self, i, p) { return false; }
        if !self.paint.spatial.promoted_live_rects.is_empty() && live_leaf::try_open_spatial_live_rect(self, i, p, pinh, *pinh_clips, pcold_buf.as_ref(), layers, is_flight, raised, s) { return true; }
        rigid::try_open_spatial_rigid_translate(self, i, p, pinh, pinh_clips, pcold_buf, layers, is_flight, raised, s)
    }

    #[inline]
    fn tag_spatial_node_instances(&mut self, i: usize, first_instance: usize, blocked: bool) {
        let pre = if self.paint.spatial.pretagged.0 != 0 { Some(std::mem::take(&mut self.paint.spatial.pretagged)) } else { None };
        let cur_sid = self.paint.spatial.cur_sid();
        if cur_sid == 0 || self.paint.spatial.needs_retry { return; }
        let n = self.tree.node(i);
        let cur_rigid = self.paint.spatial.current_is_rigid_translate();
        let (bad_contain, clip_in_scroll) = n.vis.cold.get().map_or((false, false), |c| (match c.paint_contain { Some(crate::el::PaintContain::Origin(_)) => true, Some(crate::el::PaintContain::SelfOrigin) => !cur_rigid, None => false }, c.clip_in_scroll));
        let unsupported = blocked || n.above.is_some() || n.vis.has_surface() || n.vis.backdrop_blur > 0.0 || n.vis.effect.is_some() || bad_contain;
        if unsupported || (clip_in_scroll && !super::cold::allow_clip_in_scroll_cold(self, i, cur_sid)) {
            #[cfg(debug_assertions)] { let n = self.tree.node(i); let (id, r) = (n.id, spatial::spill_warn::describe_node_spill(n, blocked, bad_contain, clip_in_scroll)); self.paint.spatial.mark_active_spilled_for(id, r); }
            self.spill_active_spatial(); return;
        }
        if rigid::node_spills_active_rigid(self, i) { self.paint.spatial.mark_active_rigid_spilled(); self.disable_keep_for_spatial_retry(); return; }
        self.paint.spatial.record_node_sid(i, self.tree.slot_cap(), cur_sid);
        let len = self.instances.len();
        if first_instance < len && let Some(k) = self.paint.keep.get_mut() { k.invalidate_clean_inst_spans_from(first_instance); }
        let ok = if let Some((sid, range)) = pre && sid == cur_sid && range.start >= first_instance && range.start < range.end && range.end <= len {
            #[cfg(debug_assertions)] { let want = pack_kind_spatial(Kind::Glyph, cur_sid).to_bits(); for inst in &self.instances[range.clone()] { debug_assert!(inst.params[1].to_bits() == want && inst.spatial_id() == cur_sid && inst.kind() == Some(Kind::Glyph), "pretagged glyph mismatch: params[1]={:#x} want={want:#x}", inst.params[1].to_bits()); } }
            tag_instance_slice(&mut self.instances[first_instance..range.start], cur_sid) && tag_instance_slice(&mut self.instances[range.end..len], cur_sid)
        } else { tag_instance_slice(&mut self.instances[first_instance..len], cur_sid) };
        if !ok { #[cfg(debug_assertions)] { let id = self.tree.node(i).id; self.paint.spatial.mark_active_spilled_for(id, "an unsupported paint primitive"); } self.spill_active_spatial(); } else if self.paint.spatial.has_chained_fade(cur_sid) { super::cold::note_chained_fade_desc_cold(self, i, cur_sid); }
    }

    #[cold]
    #[inline(never)]
    fn try_open_scroll_spatial_scope(&mut self, a: SpatialScrollArgs<'_>) -> bool {
        if self.paint.spatial.needs_retry { return false; }
        let parent_sid = self.paint.spatial.cur_sid();
        if !a.layers.is_empty() {
            if parent_sid != 0 { self.spill_active_spatial(); }
            return false;
        }
        let pc_orig = *a.pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(a.pinh));
        if pc_orig.in_scroll || pc_orig.scroll_rigid_err != 0.0 || pc_orig.snap_phase != 0.0 || pc_orig.snap_phase_err != 0.0 || pc_orig.rigid_gliding != [false; 2] || pc_orig.group_hidden || pc_orig.group_rect != inh::DEFAULT_GROUP_RECT {
            return false;
        }
        let n = self.tree.node(a.i);
        let id = n.id;
        let has_edge_fade = n.scroll_edges.fade > 0.0;
        let own_soft = has_nonzero_fade(*a.fade) || has_edge_fade;
        let own_mask = spatial::fade_edge_mask(*a.fade) | if has_edge_fade { u8::from(n.scroll_axes.x()) * 5 | u8::from(n.scroll.is_some() && n.scroll_axes.y()) * 10 } else { 0 };
        let chained_anc = parent_sid != 0 && self.paint.spatial.has_soft_fade(parent_sid);
        if chained_anc && own_soft && !self.paint.spatial.can_chain_soft_fade(parent_sid, own_mask, a.rounded.is_some()) { self.spill_active_spatial(); return false; }
        if !self.paint.spatial.can_push() || self.paint.spatial.is_spilled(id)
            || a.in_cache || a.open_cache || a.skip_paint || a.is_flight || a.raised
            || n.above.is_some() || (a.sc - 1.0).abs() > 1e-5 || a.anchor != a.anchor_to
            || a.turn_index != 0 || a.has_own_turn || a.has_cover || a.has_origin_contain
            || a.loop_drawn || n.looping.is_some() || n.growth.is_some()
            || self.motion.growth_active() || !self.paint.row_dy.is_empty()
            || self.scroll.requests.has_keeps()
            || (has_edge_fade && (n.scroll_edges.fade_style.has_blur()
                || n.scroll_edges.fade_style.below_sticky
                || (self.tree.has_sticky && self.scroll.sticky_frame.is_ancestor(a.i))))
            || n.vis.cold.get().is_some_and(|c| c.paint_contain.is_some())
            || (self.tree.has_above && scrollport_blocked_by_above(self, a.i))
        {
            return false;
        }
        if let Some((mask, _)) = *a.rounded && (0..4).any(|k| (a.clip[k] - mask[k]).abs() > 1e-3) {
            return false;
        }
        let Some(nc) = a.next_cold else { return false; };
        let Some(st) = self.scroll.scrolls.get(&id) else { return false; };
        if st.slack.height() != 0.0 { return false; }
        let (has_scroll_y_state, base_y, rel_y) = if n.scroll.is_some() {
            let (_, lag) = self.stuck_offset_with_lag(a.i, a.presented_bottom_pt).unwrap_or((st.offset, 0.0));
            if lag != 0.0 { return false; }
            let Some(base) = choose_scroll_base_y(&self.paint.spatial, id, st.paint_drawn_y, a.s) else { return false; };
            (true, base, st.paint_drawn_y - base)
        } else { (false, 0.0, 0.0) };
        let base_frac = spatial::base_frac_px(base_y, a.s);
        let drawn_x = if n.scroll_axes.x() { f64::from(st.drawn_x) } else { 0.0 };
        let locks_y = self.reduced_motion || self.snaps_scroll_y(a.s);
        let snap_int = [!nc.rigid_gliding[0], !nc.rigid_gliding[1] || locks_y];
        let outline_glide = (!snap_int[0] || !snap_int[1]) && self.text.draws_outline_glides();
        let snap_phase_px = [0.0, f64::from(nc.snap_phase) + nc.snap_phase_err - base_frac];
        let rigid_corr_px = [if !snap_int[0] { nc.rigid_corr[0] } else { 0.0 }, if !snap_int[1] { nc.rigid_corr[1] } else { 0.0 }];
        let authored_fade_pt = n.clip_axes().unwrap_or(ClipAxes::Both).mask_fade(n.vis.clip.unwrap_or([0.0; 4]));
        let entry = SpatialEntry {
            parent: parent_sid, node_id: id, node_idx: a.i, kind: SpatialKind::Scroll,
            scroll_axes: [n.scroll_axes.x(), n.scroll.is_some() && n.scroll_axes.y()],
            has_scroll_y_state, pixel_locked_y: !a.snap_off && locks_y, has_edge_fade, snap_int, outline_glide,
            offset_pt: [-drawn_x, -rel_y], base_y_pt: base_y, pre_rigid_pt: a.pre_offset.2, snap_phase_px, rigid_corr_px,
            local_clip_px: *a.clip, own_bounds_px: a.r, authored_fade_pt,
            outer_fade: a.outer_fade, fade: (*a.fade, *a.fade_origin),
            round_clip: *a.rounded, presented_bottom_pt: a.presented_bottom_pt,
            opacity: 1.0, flags: 0, sticky: None, ..SpatialEntry::IDENTITY
        };
        let Some(sid) = self.paint.spatial.push_entry(entry, a.s) else { return false; };
        if chained_anc { let g = self.paint.inh_mod_of(a.pinh).group; if !super::cold::register_chained_fade_scope_cold(self, a.i, parent_sid, sid, a.r, g) { self.spill_active_spatial(); return false; } }
        self.paint.spatial.active_stack.push((a.i, sid));
        (*a.dx, *a.dy, *a.next_rigid) = a.pre_offset;
        // `SpatialEntry::snap_phase_px` carries the rigid half (`snap_phase + snap_phase_err`) of
        // the viewport's reflow phase; preserve `snap_phase_exact` (and `in_scroll` while active)
        // so content-local descendants subtract the matching phase before 1/64-px quantization.
        let phase_exact = nc.snap_phase_exact;
        (nc.in_scroll, nc.scroll_dy_err, nc.scroll_rigid_err) = (pc_orig.in_scroll || phase_exact != 0.0 || base_y != 0.0, pc_orig.scroll_dy_err, pc_orig.scroll_rigid_err);
        (nc.snap_phase, nc.snap_phase_err, nc.snap_phase_exact, nc.snap_shift_int) = (pc_orig.snap_phase, pc_orig.snap_phase_err, phase_exact, pc_orig.snap_shift_int);
        if base_y != 0.0 {
            scroll_pose::add_f64_err(a.dy, &mut nc.scroll_dy_err, -base_y);
            scroll_pose::add_f64_err(&mut a.next_rigid[1], &mut nc.scroll_rigid_err, -base_y);
            if base_frac != 0.0 { let bf = base_frac as f32; (nc.snap_phase, nc.snap_phase_err) = (bf, base_frac - f64::from(bf)); }
        }
        (nc.rigid_corr, nc.rigid_gliding) = (pc_orig.rigid_corr, pc_orig.rigid_gliding);
        (*a.clip, *a.hit_clip) = (NO_CLIP, NO_CLIP);
        (*a.fade, *a.fade_origin, *a.hit_fade, *a.hit_origin) = ([0.0; 4], NO_CLIP, [0.0; 4], NO_CLIP);
        *a.rounded = None;
        true
    }

    #[cold]
    #[inline(never)]
    fn abort_spatial_pass_for_retry(&mut self, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>) -> bool {
        self.paint.spatial.active_stack.clear();
        self.paint.spatial.cur_node_sid.clear();
        self.paint.spatial.needs_retry = false;
        self.paint.spatial.pretagged = (0, 0..0);
        self.paint.spatial.retry_count = self.paint.spatial.retry_count.saturating_add(1);
        // Re-arm `recording` when Pass 0 was keeping so `keep_reset_retry` preserves `prev` /
        // `scan_flags` (`can_reuse_keep_node` fails closed on spilled and renumbered scopes).
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        if let Some(k) = self.paint.keep.get_mut() && k.on && !k.off_once { k.recording = true; }
        *active_cache = None; self.paint.cache_pixels.reset();
        layers.clear();
        self.paint.layer_scratch = std::mem::take(layers);
        true
    }

    #[inline]
    fn snapshot_spatial_rigid_scopes(&mut self, s: f32) {
        rigid::snapshot_rigid_scopes(self, s);
    }

    fn finish_spatial_frame(&mut self, s: f32, vp: [f32; 4], build_changed: bool) {
        self.paint.spatial.frame_enabled = false;
        self.paint.spatial.active_stack.clear(); self.paint.spatial.pretagged = (0, 0..0);
        if !self.paint.spatial.is_active_entries() {
            self.paint.spatial.clear();
            return;
        }
        if !self.paint.spatial.has_scroll_or_rigid_entry() {
            live_leaf::clear_spatial_without_scroll(self);
            return;
        }
        self.paint.spatial.flatten(s);
        if crate::runtime::paint::keep::chunks::CHUNKS_ENABLED {
            crate::runtime::paint::keep::chunks::rebuild_spatial_draw_chunks(self);
            let inst_stamp = self.instances_digest_key();
            let drawn_gen = self.paint.drawn_gen();
            let is_snap = self.paint.is_snapshot()
                || self.paint.is_masked_snapshot_pass()
                || self.paint.paint_rank.is_some();
            let sp = &mut self.paint.spatial;
            if is_snap || !sp.is_chunks_valid_for(inst_stamp) {
                (sp.last_damage_gen, sp.prev_vp_size, sp.damage_hints) = (0, None, None);
            } else {
                let (hints, next_vp) = rune_runtime::runtime::paint::damage_emit::emit_full_build_damage(
                    sp, inst_stamp, drawn_gen, vp, is_snap,
                );
                sp.last_damage_gen = hints.generation;
                sp.prev_vp_size = next_vp;
                sp.damage_hints = Some(hints);
            }
            sp.prev_draw_chunks_scratch.clear();
        }
        #[cfg(any(test, feature = "test-helpers"))]
        { self.paint.spatial.full_builds = self.paint.spatial.full_builds.saturating_add(1); }
        let stamp_ok = self.paint.spatial.has_scroll_entry() && !build_changed && !self.paint.is_snapshot() && !self.paint.is_masked_snapshot_pass()
            && self.paint.paint_rank.is_none() && self.frame.queue.is_empty()
            && !self.scroll.requests.has_keeps() && self.edit.input_scroll.is_empty()
            && !self.motion.growth_active() && self.motion.flights().is_empty()
            && self.motion.flying.is_empty() && !self.motion.loops_active()
            && !self.motion.has_fading_reveals(&self.scene)
            && !self.motion.launches().placeholder_fading(self.t, self.reduced_motion)
            && self.scene.exiting().is_empty() && !self.tree.text_fill_due(&self.paint.text_rows)
            && !self.text.atlas.missed_this_frame() && !self.text.has_pending_smoothing_change()
            && !self.edit.caret_blink.is_pulsing() && !self.edit.app_ime_composing()
            && !self.paint.videos_active() && !self.paint.shader_clocks_active()
            && !self.has_dynamic_or_unowned_element_shader() && !self.paint.animated_icons()
            && !self.has_pull_video_surface() && self.images.all_shown_current()
            && !self.has_dirty_shape_for_mode() && !self.paint.repaint_pending
            && self.paint.layer_motion_blurs.is_empty()
            && !self.paint.has_lifted_anchors() && !self.paint.drawn_rect_wrote && !self.paint.scale_settling();
        let tracks_ok = !self.scene.store().running() || live_leaf::waiting_opacity_deadline(self).is_some();
        self.paint.spatial.pure_scroll_stamp = (stamp_ok && tracks_ok).then(|| SpatialPureScrollStamp {
            idle_base: self.compute_idle_paint_stamp_with_scroll_mix(Some(0)), vp, scale: s,
            non_spatial_scroll_mix: non_spatial_scroll_mix(&self.scroll.scrolls, &self.paint.spatial.entries),
            scroll_count: self.scroll.scrolls.len(), virtual_count: self.commit.virtuals.len(),
        });
        if self.paint.spatial.pure_scroll_stamp.is_some() {
            live_leaf::snapshot_spatial_live_and_waiting(self, s);
        }
    }

    fn try_spatial_pure_scroll(&mut self, s: f32) -> bool {
        let Some(stamp) = self.paint.spatial.pure_scroll_stamp else { return false; };
        let vp = [0.0, 0.0, self.viewport.0 * s, self.viewport.1 * s];
        let len = self.paint.spatial.entries.len();
        #[cfg(any(feature = "app-drag", test, feature = "test-helpers"))]
        if crate::app_drag::peek_global().is_some() { return false; }
        if len <= 1 || len > MAX_SPATIAL_NODES || !self.paint.spatial.is_active()
            || self.commit.dirty || self.commit.relayout || self.paint.is_snapshot()
            || self.paint.has_lifted_anchors() || self.hit.has_spatial_overlay_hit || !self.frame.queue.is_empty()
            || stamp.scale.to_bits() != s.to_bits() || stamp.vp.map(f32::to_bits) != vp.map(f32::to_bits)
            || stamp.scroll_count != self.scroll.scrolls.len() || stamp.virtual_count != self.commit.virtuals.len()
            || !self.edit.input_scroll.is_empty() || self.scroll.requests.has_keeps()
            || self.motion.growth_active() || self.scene.store().has_pending_sets()
            || !self.images.all_shown_current() || self.virtual_viewport_uncovered()
            || self.text.has_pending_smoothing_change() || self.has_dirty_shape_for_mode() || self.help_changes() || self.has_visible_help()
            || non_spatial_scroll_mix(&self.scroll.scrolls, &self.paint.spatial.entries) != stamp.non_spatial_scroll_mix
            || self.compute_idle_paint_stamp_with_scroll_mix(Some(0)) != stamp.idle_base
        {
            return false;
        }
        let next_wait_at = live_leaf::waiting_opacity_deadline(self);
        if !self.idle_paint_eligible_for_spatial_scroll(true, next_wait_at.is_some()) { return false; }
        let always_snap = self.reduced_motion || self.settled || self.snaps_scroll_y(s);
        let commit_gen = self.commit.commit_gen();
        let mut next_offsets = [[0.0f64; 2]; MAX_SPATIAL_NODES];
        let mut next_holds = [None; MAX_SPATIAL_NODES];
        let mut next_fades = [([0.0f32; 4], [0.0f32; 4]); MAX_SPATIAL_NODES];
        let mut next_fade_sids = [0u16; MAX_SPATIAL_NODES];
        let mut next_fade_len = 0usize;
        let mut offset_changed = [false; MAX_SPATIAL_NODES];
        for sid in 1..len {
            let e = self.paint.spatial.entries[sid];
            if self.tree.get_node(e.node_idx).is_none_or(|n| n.id != e.node_id) { return false; }
            if e.is_sticky() { continue; }
            if e.is_live_rect() || e.is_rigid_translate() { next_offsets[sid] = e.offset_pt; continue; }
            if always_snap && (e.snap_int != [true, true] || e.outline_glide) { return false; }
            let Some(st) = self.scroll.scrolls.get(&e.node_id) else { return false; };
            if st.slack.height() != 0.0 || (!e.scroll_axes[0] && st.x.offset != 0.0) { return false; }
            let drawn_y = if e.has_scroll_y_state {
                let (off, lag) = self.stuck_offset_with_lag(e.node_idx, e.presented_bottom_pt).unwrap_or((st.offset, 0.0));
                if lag != 0.0 || st.snap_phase.needs_sample(commit_gen, st.pinned(), s) { return false; }
                let held = self.bottom_offset(e.node_idx, e.presented_bottom_pt).is_some_and(|b| (off - b).abs() < 0.5);
                let (dy, hold) = st.drawn.draw(off, st.offset, st.pinned(), s);
                if !spatial_scroll_rel_ok(e.base_y_pt, dy, s) { return false; }
                next_holds[sid] = Some((held, hold, dy, off));
                dy - e.base_y_pt
            } else { 0.0 };
            let drawn_x = if e.scroll_axes[0] { f64::from(grid(st.x.shift() as f32, s)) } else { 0.0 };
            next_offsets[sid] = [-drawn_x, -drawn_y];
            offset_changed[sid] = next_offsets[sid] != e.offset_pt;
            if e.has_edge_fade {
                if self.tree.node(e.node_idx).scroll_edges.fade_style.has_blur() { return false; }
                let (own_f, own_o) = self.scroll_edge_fade(e.node_idx, e.authored_fade_pt, e.own_bounds_px, s, e.presented_bottom_pt);
                if has_nonzero_fade(e.outer_fade.0) && mixed_fade_overlap_mask(e.outer_fade.0, e.outer_fade.1, e.local_clip_px, own_o, own_f) != 0 {
                    return false;
                }
                let (mut f, mut o) = e.outer_fade;
                inherit_fade(&mut f, &mut o, e.local_clip_px, own_o, own_f);
                next_fade_sids[next_fade_len] = sid as u16;
                next_fades[next_fade_len] = (f, o);
                next_fade_len += 1;
            }
        }
        let ime_prev = if self.ime_area.is_some() {
            let fi = self.focused_editable_input().filter(|_| !self.focused_ime_is_secure()).and_then(|_| self.focused_index());
            let Some(fi) = fi else { return false; };
            let sid = self.paint.spatial.cur_sid_of(fi);
            if sid != 0 {
                let Some(sn) = self.paint.spatial.nodes().get(usize::from(sid)) else { return false; };
                Some((sid, sn.offset))
            } else { None }
        } else { None };
        #[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
        let prev_nodes = {
            let mut buf = [([0.0f32; 2], NO_CLIP); MAX_SPATIAL_NODES];
            for (dst, src) in buf.iter_mut().zip(self.paint.spatial.nodes()).take(len) { *dst = (src.offset, src.clip); }
            buf
        };
        let mut prev_damage_nodes = std::mem::take(&mut self.paint.spatial.prev_nodes);
        prev_damage_nodes.clear();
        let prev_n = self.paint.spatial.nodes().len().min(len);
        prev_damage_nodes.extend_from_slice(&self.paint.spatial.nodes()[..prev_n]);
        let prev_hash = self.paint.spatial.content_hash();
        let has_live_rect = self.paint.spatial.entries[1..len].iter().any(|e| e.is_live_rect());
        if (has_live_rect && self.paint.spatial.live_rects.is_empty()) || rigid::pure_scroll_blocks_rigid(self, len) {
            self.paint.spatial.prev_nodes = prev_damage_nodes;
            return false;
        }
        let mut evict_id = None;
        let absorbed = match live_leaf::absorb_spatial_live_changes(self, s, &mut next_offsets, &mut offset_changed, &mut evict_id) {
            live_leaf::AbsorbResult::Ok(a) => a,
            live_leaf::AbsorbResult::Promote(ids, count) => {
                for &id in &ids[..count] { self.paint.spatial.promote_live_rect(id); }
                self.paint.spatial.prev_nodes = prev_damage_nodes;
                return false;
            }
            live_leaf::AbsorbResult::Reject => {
                if let Some(id) = evict_id { self.paint.spatial.evict_live_rect(id); }
                self.paint.spatial.prev_nodes = prev_damage_nodes;
                return false;
            }
        };
        let live_len = self.paint.spatial.live_rects.len().min(MAX_PROMOTED_LIVE_RECTS);
        let mut prev_live_deltas = [[0.0f32; 2]; MAX_PROMOTED_LIVE_RECTS];
        for ((dst, lr), &dpx) in prev_live_deltas.iter_mut().zip(&mut self.paint.spatial.live_rects).zip(&absorbed.next_delta_px).take(live_len) {
            *dst = lr.delta_px;
            lr.delta_px = dpx;
        }
        let has_stuck_shadow = self.paint.spatial.entries[1..len].iter().any(|e| e.has_stuck_shadow);
        let prev_entry_state = (has_stuck_shadow || has_live_rect).then(|| {
            let mut buf = [([0.0f64; 2], [0.0f32; 2], ([0.0f32; 4], [0.0f32; 4])); MAX_SPATIAL_NODES];
            for sid in 1..len {
                let e = self.paint.spatial.entries[sid];
                buf[sid] = (e.offset_pt, e.rigid_corr_px, e.fade);
            }
            buf
        });
        let committed = if always_snap {
            for sid in 1..len {
                let e = &mut self.paint.spatial.entries[sid];
                if !e.is_sticky() { e.offset_pt = next_offsets[sid]; }
                e.rigid_corr_px = [0.0; 2];
            }
            for k in 0..next_fade_len {
                self.paint.spatial.entries[usize::from(next_fade_sids[k])].fade = next_fades[k];
            }
            self.paint.spatial.flatten_within_populated(s, vp)
        } else {
            try_commit_spatial_rigid_scroll(self, len, s, vp, &next_offsets, (&next_fade_sids, &next_fades, next_fade_len))
        };
        // On failure, `flatten_within_populated` restores full `nodes[1..]`, `offsets_pt[1..]`,
        // and sticky `offset_pt` without advancing `content_hash` (and `try_commit_spatial_rigid_scroll`
        // restores rigid tracks/frame). Also restore mutated `entries` fields when a `stuck_shadow`
        // entry is present and copy `prev_damage_nodes` back into `nodes` so fallback
        // `begin_pass(false, ...)` snapshots exact prior `SpatialNode` state into `prev_nodes`.
        if !committed {
            let sp = &mut self.paint.spatial;
            if let Some(prev_entries) = prev_entry_state {
                for sid in 1..len {
                    let (off, corr, fade) = prev_entries[sid];
                    let e = &mut sp.entries[sid];
                    (e.offset_pt, e.rigid_corr_px, e.fade) = (off, corr, fade);
                }
            }
            for (lr, &dpx) in sp.live_rects.iter_mut().zip(&prev_live_deltas).take(live_len) { lr.delta_px = dpx; }
            let (n, fade_iso_hit) = (prev_damage_nodes.len().min(sp.nodes.len()), std::mem::take(&mut sp.fade_iso_hit));
            sp.nodes[..n].copy_from_slice(&prev_damage_nodes[..n]);
            sp.prev_nodes = prev_damage_nodes;
            if fade_iso_hit { self.paint.keep.or_insert().off_once = true; }
            return false;
        }
        if let Some((ime_sid, prev_off)) = ime_prev
            && s.is_finite() && s > 0.0
            && let Some(sn) = self.paint.spatial.nodes().get(usize::from(ime_sid))
            && sn.offset != prev_off
            && let Some(area) = &mut self.ime_area
        {
            area[0] += (sn.offset[0] - prev_off[0]) / s;
            area[1] += (sn.offset[1] - prev_off[1]) / s;
        }
        let hash_changed = self.paint.spatial.content_hash() != prev_hash;
        if hash_changed || offset_changed[1..len].iter().any(|&c| c) {
            self.tree.hit_geom_gen = self.tree.hit_geom_gen.wrapping_add(1);
            self.paint.bump_drawn_gen();
            #[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
            if hash_changed && self.spatial_pure_scroll_drag_changed(&prev_nodes[..len]) {
                self.tree.drag_hit_gen = self.tree.drag_hit_gen.wrapping_add(1);
            }
        }
        if crate::runtime::paint::keep::chunks::CHUNKS_ENABLED {
            let inst_stamp = self.instances_digest_key();
            let drawn_gen = self.paint.drawn_gen();
            let sp = &mut self.paint.spatial;
            if !sp.is_chunks_valid_for(inst_stamp) {
                (sp.last_damage_gen, sp.prev_vp_size, sp.damage_hints) = (0, None, None);
            } else {
                let (hints, next_vp) = rune_runtime::runtime::paint::damage_emit::emit_pure_scroll_damage(
                    &prev_damage_nodes, sp, inst_stamp, drawn_gen, vp,
                );
                sp.last_damage_gen = hints.generation;
                sp.prev_vp_size = next_vp;
                sp.damage_hints = Some(hints);
            }
        }
        self.paint.spatial.prev_nodes = prev_damage_nodes;
        live_leaf::commit_absorbed_live_changes(self, &absorbed, next_wait_at);
        let mut stuck_changed = false;
        for sid in 1..len {
            let e = self.paint.spatial.entries[sid];
            if e.is_live_rect() || e.is_rigid_translate() { continue; }
            if e.is_sticky() {
                let next_stuck = [e.offset_pt[0] as f32, (e.offset_pt[1] + e.base_y_pt) as f32];
                if let Some(slot) = self.scroll.stuck.get_mut(e.node_idx) && *slot != next_stuck {
                    *slot = next_stuck;
                    stuck_changed = true;
                }
            } else if let Some(st) = self.scroll.scrolls.get_mut(&e.node_id) {
                if e.scroll_axes[0] { st.drawn_x = (-e.offset_pt[0]) as f32; }
                if let Some((held, hold, dy, off)) = next_holds[sid] {
                    (st.held, st.drawn, st.paint_drawn_y, st.paint_exact_y, st.paint_scroll_idx) = (held, hold, dy, off, Some(e.node_idx));
                    st.snap_phase.note_still(dy, off);
                }
                if always_snap && offset_changed[sid]
                    && let Some(ps) = self.paint.pixel_snap.get_mut()
                    && ps.has_rigid_track(e.node_id)
                {
                    ps.advance_rigid_raw(e.node_id, spatial_rigid_raw(&self.paint.spatial.entries, &e, e.offset_pt, s));
                }
            }
        }
        if stuck_changed {
            self.scroll.sticky_nodes.begin_paint(&self.scroll.stuck);
            for (idx, &[_, sy]) in self.scroll.stuck.iter().enumerate() {
                if sy > 0.0 { self.scroll.sticky_nodes.record_painted(idx); }
            }
        }
        #[cfg(any(test, feature = "test-helpers"))]
        { self.paint.spatial.fast_scroll_hits = self.paint.spatial.fast_scroll_hits.saturating_add(1); }
        true
    }

    fn finish_spatial_pure_scroll_interaction(&mut self, hit_changed: bool) -> bool {
        let skip = !hit_changed && !self.needs_build_interaction();
        let queued = self.frame.queue.len();
        let held = if skip { None } else { self.pointer.pos.map(|(x, y)| self.refresh_hover_for_build(x, y)) };
        if !skip {
            self.frame.queue.observe_since(queued);
            let prev_inst_len = self.instances.len();
            self.update_help();
            if self.instances.len() != prev_inst_len {
                if self.track_marks { self.marks.resize(self.instances.len(), 0); }
                self.invalidate_upload_prefix();
                self.paint.spatial.clear_draw_chunks(false);
                self.paint.spatial.pure_scroll_stamp = None;
            }
        }
        let interaction = !skip
            && (self.pointer.pos.is_some() || self.kbd.focus.keyboard() || self.kbd.armed_space.is_held() || !self.pointer.active_tracks_empty() || self.pointer.captured())
            && self.update_interaction(held);
        let build_changed = self.frame.queue.len() > queued || interaction;
        if build_changed {
            self.paint.fast.or_insert().last_build_interaction = true;
        } else if let Some(fast) = self.paint.fast.get_mut() {
            fast.last_build_interaction = false;
        }
        build_changed
    }
}


/// Whether scrollport `vp_idx` contains an `El::above` overlay, its live anchor target, or its
/// live `El::anchored_in` boundary. Those scrollports stay at `sid = 0` (hashed in
/// `non_spatial_scroll_mix`) so scrolling them never bypasses rebuilding dependent overlays via
/// `try_spatial_pure_scroll`, while unrelated sibling scrollports remain on `SpatialNode`.
#[cold]
#[inline(never)]
fn scrollport_blocked_by_above(rt: &RuntimeCore, vp_idx: usize) -> bool {
    let tree = &rt.tree;
    let key_index = tree.key_index_at(rt.commit.commit_gen());
    let exiting = |idx: usize| rt.subtree_exiting(idx);
    let hits = |dep: usize| dep != vp_idx && tree.contains_descendant(vp_idx, dep);
    let blocks = |ov: usize| {
        let Some(a) = tree.node(ov).above.as_ref() else { return false; };
        if hits(ov) { return true; }
        if !a.backdrop && crate::runtime::anchor::anchor_index_live_in_tree(tree, key_index, ov, a, &exiting).is_some_and(hits) {
            return true;
        }
        tree.node(ov).above_boundary.is_some()
            && crate::runtime::anchor::boundary_index_live_tree(tree, key_index, ov, &exiting).is_some_and(hits)
    };
    if let Some(ix) = tree.fresh_input_indices() {
        if ix.above_overlays.iter().any(|&ov| blocks(ov)) { return true; }
        if !ix.has_backdrop_boundary { return false; }
        tree.walk_nodes().any(|(ov, n)| n.above.as_ref().is_some_and(|a| a.backdrop) && blocks(ov))
    } else {
        tree.walk_nodes().any(|(ov, _)| blocks(ov))
    }
}

#[inline] fn tag_instance_slice(slice: &mut [Instance], cur_sid: u16) -> bool {
    for inst in slice { match inst.kind() { Some(Kind::Layer | Kind::LayerEnd | Kind::BackdropBlur | Kind::Effect) => return false, Some(k) => inst.params[1] = pack_kind_spatial(k, cur_sid), None => {} } }
    true
}

fn non_spatial_scroll_mix(scrolls: &HashMap<NodeId, ScrollState>, entries: &[SpatialEntry]) -> u64 {
    let tracked = &entries[1.min(entries.len())..];
    let mut mix = 0u64;
    for (&id, st) in scrolls {
        if tracked.iter().any(|e| e.is_scroll() && e.node_id == id) { continue; }
        let packed = (u64::from(st.held) << 32) | u64::from(st.slack.height().to_bits());
        let h = fx_step(fx_step(fx_step(fx_step(0, id.0), st.offset.to_bits()), st.x.offset.to_bits()), packed);
        mix = mix.wrapping_add(h);
    }
    mix
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildSpatialScopeCoreExt {
    fn begin_spatial_frame(&mut self, retry: bool, vp: [f32; 4]);
    fn close_spatial_scopes_for_node(&mut self, node_parent: Option<usize>, lifted: bool);
    fn disable_keep_for_spatial_retry(&mut self);
    fn spill_active_spatial(&mut self);
    fn apply_spatial_sticky(&mut self, i: usize, node_parent: Option<usize>, p: &rune_motion::Presented, sticky_y: Option<(StickyEdge, f32, bool)>, sticky_x: Option<(StickyEdge, f32)>, pinh: &mut Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>, layers: &[(usize, usize, usize)]) -> f32;
    fn try_open_spatial_promoted_scope(&mut self, i: usize, p: &mut rune_motion::Presented, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>, layers: &[(usize, usize, usize)], is_flight: bool, raised: bool, s: f32) -> bool;
    fn tag_spatial_node_instances(&mut self, i: usize, first_instance: usize, blocked: bool);
    fn try_open_scroll_spatial_scope(&mut self, a: SpatialScrollArgs<'_>) -> bool;
    fn abort_spatial_pass_for_retry(&mut self, layers: &mut Vec<(usize, usize, usize)>, active_cache: &mut Option<ActiveCache>) -> bool;
    fn snapshot_spatial_rigid_scopes(&mut self, s: f32);
    fn finish_spatial_frame(&mut self, s: f32, vp: [f32; 4], build_changed: bool);
    fn try_spatial_pure_scroll(&mut self, s: f32) -> bool;
    fn finish_spatial_pure_scroll_interaction(&mut self, hit_changed: bool) -> bool;
}
