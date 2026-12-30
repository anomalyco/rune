//! Offscreen dirty-subtree fast-skip (including scroll-clipped overscan rows inside virtual and
//! settled growth lists) and offscreen layout-shift visibility helpers.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use rune_motion::snap::SnapScale;
use super::*;

/// Strict bound `2^22` below which `grid(fl(k / q), q) == fl(k / q)` bit-for-bit in IEEE-754 `f32`.
const GRID_IDEMPOTENT_Q_LIMIT: f32 = 4_194_304.0;
const GRID_IDEMPOTENT_SCALE_Q_MAX: f32 = 1.0e30;
const INLINE_RECTS: usize = 16;
const SKIP_FLAG_MASK: u32 = types::NodeFlags::HIDDEN | types::NodeFlags::COLLAPSING | types::NodeFlags::VIRTUAL_LIST | types::NodeFlags::GROUP_FADE | types::NodeFlags::IN_FLOW;
const SKIP_FOLD_FLAGS: u16 = shift::INNER_CLIP | shift::INNER_ROUND | shift::HAS_TEXT_FADE;
rune_core::tls::thread_local! { static OFFSCREEN_RECT_SCRATCH: std::cell::RefCell<Vec<[[f32; 4]; 2]>> = const { std::cell::RefCell::new(Vec::new()) }; }
#[cold] #[inline(never)] pub(crate) fn trim_rect_scratch(idle_rest: bool) {
    if OFFSCREEN_RECT_SCRATCH.try_with(|c| if let Ok(mut v) = c.try_borrow_mut() { if idle_rest { *v = Vec::new(); } else { state::shrink_tight_clear(&mut *v, 64); } }).is_err() {}
}
/// Lazy TLS-backed overflow buffer touched only after `INLINE_RECTS` nodes pass offscreen checks.
struct RectScratch { buf: Vec<[[f32; 4]; 2]>, from_tls: bool }
impl RectScratch {
    #[inline(always)] const fn new() -> Self { Self { buf: Vec::new(), from_tls: false } }
    #[cold] #[inline(never)] fn spill(&mut self, cached: &[[[f32; 4]; 2]; INLINE_RECTS], len: usize) {
        if OFFSCREEN_RECT_SCRATCH.try_with(|c| if let Ok(mut v) = c.try_borrow_mut() { self.buf = std::mem::take(&mut *v); self.from_tls = true; }).is_err() {}
        self.buf.clear(); self.buf.reserve(len); self.buf.extend_from_slice(cached);
    }
    #[cold] #[inline(never)] fn return_to_tls(&mut self) {
        let mut buf = std::mem::take(&mut self.buf); buf.clear();
        if OFFSCREEN_RECT_SCRATCH.try_with(|c| if let Ok(mut v) = c.try_borrow_mut() && buf.capacity() > v.capacity() { *v = buf; }).is_err() {}
    }
}
impl Drop for RectScratch { #[inline(always)] fn drop(&mut self) { if self.from_tls { self.return_to_tls(); } } }

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn snap_axis_edge(rect_pt: &mut [f32; 4], axis: usize, target: f32, s: f32) {
    if ((rect_pt[axis + 2] - rect_pt[axis]) - target).abs() * s < 1.0 / 32.0 { rect_pt[axis + 2] = rect_pt[axis] + target; }
}
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn snap_offscreen_edge(v: f32, snapped: f32, s: f32, q: f32, can_skip: bool, snap_scale: SnapScale) -> f32 {
    (if can_skip && v.to_bits() == snapped.to_bits() && (v * q).abs() < GRID_IDEMPOTENT_Q_LIMIT { v } else { snap_scale.grid(v) }) * s
}
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn snap_offscreen_edge_pow2(v: f32, snapped: f32, s: f32, q: f32, inv_q: f32, can_skip: bool) -> f32 {
    (if can_skip && v.to_bits() == snapped.to_bits() && (v * q).abs() < GRID_IDEMPOTENT_Q_LIMIT { v } else { SnapScale::grid_pow2(v, q, inv_q) }) * s
}

#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn offscreen_edges_rect_px_sized(
    p_rect: rune_motion::Rect, snapped_edges: [f32; 4], (nw, nh): (f32, f32),
    dx: f32, dy: f32, row_h: f32, snap_scale: SnapScale, skip_snapped_grid: bool,
) -> ([f32; 4], [f32; 4]) {
    let (s, q, inv_q) = (snap_scale.scale(), snap_scale.q(), snap_scale.inv_q_pow2());
    let mut rect_pt = p_rect.edges();
    rect_pt[0] += dx; rect_pt[2] += dx; rect_pt[1] += dy; rect_pt[3] += dy;
    if row_h >= 0.0 { rect_pt[3] = rect_pt[1] + row_h; }
    let can_skip = skip_snapped_grid && q > 0.0 && q <= GRID_IDEMPOTENT_SCALE_Q_MAX;
    let r_exact = if inv_q != 0.0 {
        snap_axis_edge(&mut rect_pt, 0, SnapScale::grid_pow2(nw, q, inv_q), s);
        snap_axis_edge(&mut rect_pt, 1, SnapScale::grid_pow2(nh, q, inv_q), s);
        [snap_offscreen_edge_pow2(rect_pt[0], snapped_edges[0], s, q, inv_q, can_skip),
         snap_offscreen_edge_pow2(rect_pt[1], snapped_edges[1], s, q, inv_q, can_skip),
         snap_offscreen_edge_pow2(rect_pt[2], snapped_edges[2], s, q, inv_q, can_skip),
         snap_offscreen_edge_pow2(rect_pt[3], snapped_edges[3], s, q, inv_q, can_skip)]
    } else {
        snap_axis_edge(&mut rect_pt, 0, snap_scale.grid(nw), s);
        snap_axis_edge(&mut rect_pt, 1, snap_scale.grid(nh), s);
        [snap_offscreen_edge(rect_pt[0], snapped_edges[0], s, q, can_skip, snap_scale),
         snap_offscreen_edge(rect_pt[1], snapped_edges[1], s, q, can_skip, snap_scale),
         snap_offscreen_edge(rect_pt[2], snapped_edges[2], s, q, can_skip, snap_scale),
         snap_offscreen_edge(rect_pt[3], snapped_edges[3], s, q, can_skip, snap_scale)]
    };
    (rect_pt, [r_exact[0], r_exact[1], r_exact[2].max(r_exact[0]), r_exact[3].max(r_exact[1])])
}

#[allow(clippy::too_many_arguments)] #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn offscreen_edges_rect_px(p_rect: rune_motion::Rect, snapped_edges: [f32; 4], n: &Node, geom: types::NodeGeom<'_>, dx: f32, dy: f32, row_h: f32, snap_scale: SnapScale, skip_snapped_grid: bool) -> ([f32; 4], [f32; 4]) {
    let sz = if !geom.prev && n.geom_flags.0 == 0 && !n.deferred_offscreen() { let b = geom.layout.box_layout(n.taffy); (b.w, b.h) } else { geom.size(n) };
    offscreen_edges_rect_px_sized(p_rect, snapped_edges, sz, dx, dy, row_h, snap_scale, skip_snapped_grid)
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn offscreen_node_rect_px(p: &rune_motion::Presented, n: &Node, geom: types::NodeGeom<'_>, dx: f32, dy: f32, row_h: f32, s: f32) -> ([f32; 4], [f32; 4]) {
    offscreen_edges_rect_px(p.rect, [f32::NAN; 4], n, geom, dx, dy, row_h, rune_motion::snap::SnapScale::new(s), false)
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn offscreen_still_hidden_xy(
    rt: &RuntimeCore,
    i: usize,
    r: PaintRec,
    sr: shift::ShiftRec,
    vis_clip: [f32; 4],
    cur_vp: [f32; 4],
    vp_edges: u8,
    fade_changed: bool,
    ddx_px: f32,
    ddy_px: f32,
) -> bool {
    if (sr.flags & shift::SHIFT_OFF) == 0
        || (fade_changed && (sr.flags & shift::INNER_CLIP) != 0)
        || !r.inst_empty()
        || (r.range_mask & (RANGE_IMAGES | RANGE_HIT_ANY)) != 0
    {
        return false;
    }
    if !(vis_clip[2] > vis_clip[0] && vis_clip[3] > vis_clip[1]) {
        return vp_edges == 0;
    }
    let has_round = (sr.flags & shift::INNER_ROUND) != 0;
    let v = if has_round {
        vis_clip
    } else {
        [
            vis_clip[0].max(cur_vp[0]),
            vis_clip[1].max(cur_vp[1]),
            vis_clip[2].min(cur_vp[2]),
            vis_clip[3].min(cur_vp[3]),
        ]
    };
    let b = if has_round { sr.bounds } else { sr.cull };
    let y_out = b[3] + ddy_px < v[1] - 3.0 || b[1] + ddy_px > v[3] + 3.0;
    let x_out = b[2] + ddx_px < v[0] - 3.0 || b[0] + ddx_px > v[2] + 3.0;
    if !(y_out || x_out) {
        return false;
    }
    let y_toward = (b[3] < v[1] - 3.0 && ddy_px > 0.0) || (b[1] > v[3] + 3.0 && ddy_px < 0.0);
    if y_out && !(y_toward && !x_out) {
        return true;
    }
    !shift::has_x_expanding_text(&rt.tree, i..i + rt.paint.keep.or_init().subtree_len[i] as usize)
}

#[inline(always)]
fn inh_bits_eq(a: &Inh, b: &Inh) -> bool {
    a.opacity.to_bits() == b.opacity.to_bits()
        && a.dx.to_bits() == b.dx.to_bits()
        && a.dy.to_bits() == b.dy.to_bits()
        && a.rigid.map(f32::to_bits) == b.rigid.map(f32::to_bits)
        && a.cold == b.cold
        && a.mod_id == b.mod_id
        && a.clip_id == b.clip_id
        && a.scale_motion == b.scale_motion
        && a.flags == b.flags
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn inh_cold_allows_offscreen_skip(pcold: &InhCold) -> bool {
    // `.clip_fade` / scroll-edge fades only attenuate strictly inside `vis_clip`. Skip is safe
    // whenever `inherit_fade` is an exact no-op (`paint_fade` cleared by an isolating layer, or
    // `fade`/`paint_fade` and their origins match bit-for-bit) and all four values are finite.
    let fade_ok = (pcold.fade == [0.0; 4] && pcold.paint_fade == [0.0; 4])
        || ((pcold.paint_fade == [0.0; 4]
            || (pcold.fade.map(f32::to_bits) == pcold.paint_fade.map(f32::to_bits)
                && pcold.fade_origin.map(f32::to_bits)
                    == pcold.paint_fade_origin.map(f32::to_bits)))
            && pcold.fade.iter().all(|v| v.is_finite())
            && pcold.fade_origin.iter().all(|v| v.is_finite())
            && pcold.paint_fade.iter().all(|v| v.is_finite())
            && pcold.paint_fade_origin.iter().all(|v| v.is_finite()));
    pcold.first_fade == 1.0
        && fade_ok
        && pcold.rounded.is_none()
        && pcold.outer.is_none()
        && pcold.anchor == [0.0; 2]
        && pcold.anchor_to == [0.0; 2]
        && !pcold.has_exact_anchor
        && pcold.blur == 0.0
        && pcold.brightness == 1.0
        && pcold.color_matrix.is_none()
        && !pcold.smart_invert_exempt
        && pcold.font_smoothing.is_none()
        && pcold.cover == [0.0; 2]
        && pcold.pressed == 0.0
        && pcold.press_to.is_none()
        && !pcold.group_hidden && !pcold.target_opacity_hidden
        && pcold.still == (1.0, [0.0; 2], [0.0; 2])
        && pcold.held == (1.0, [0.0; 2], [0.0; 2])
        && pcold.scale_target == 1.0
        && pcold.scale_lands_at_one
        && pcold.press_off_by == [0.0; 2]
        && pcold.snap_offset == [0.0; 2]
        && pcold.snap_layer == 0
        && pcold.growth_bottom.is_none()
        && pcold.snap_parent.is_none()
        && !pcold.screen_units.any()
        && pcold.rigid_corr == [0.0; 2]
        && pcold.rigid_gliding == [false; 2]
        && pcold.snap_steady.iter().all(|v| v.is_finite())
        && pcold.snap_contain.iter().all(|v| v.is_finite())
        && pcold.clip_spill.is_none()
        && pcold.scroll_dy_err.is_finite()
        && pcold.scroll_rigid_err.is_finite()
        && pcold.snap_phase.is_finite()
        && pcold.snap_phase_err.is_finite()
        && pcold.snap_phase_exact.is_finite()
}

#[cold] #[inline(never)] #[allow(clippy::too_many_arguments)]
fn resolve_clip_only_inh(inh_scratch: &[Inh], inh_clips: &mut Vec<([f32; 4], [f32; 4])>, inh_cold: &[InhCold], pinh: &Inh, parent_idx: usize, inh_base: u64, sr: [f32; 4], vis_clip: [f32; 4], inh_i: u64, d: usize, has_round: bool, last: &mut (u16, u64)) -> (Inh, u64, u8) {
    let (parent_inh, parent_clip, enter_inh) = if d == 0 { (*pinh, vis_clip, inh_i) } else {
        let ph = inh_scratch[parent_idx];
        let pc = inh::resolve_inh_clips(&ph, inh_clips, inh_cold).1;
        let key = if ph.clip_id == last.0 { last.1 } else {
            let c = pinh.cold.checked_sub(1).and_then(|k| inh_cold.get(k as usize)).unwrap_or(&InhCold::DEFAULT);
            let k = shift::inh_key_from_base(inh_base, [pinh.dx, pinh.dy, pinh.rigid[0], pinh.rigid[1]], [c.scroll_dy_err, c.scroll_rigid_err], c.snap_shift_int, [c.snap_steady[0], c.snap_contain[0], 0.0, 0.0], c.group_rect, pc, pc, c.fade_origin, c.paint_fade_origin);
            *last = (ph.clip_id, k); k
        };
        (ph, pc, key)
    };
    if !has_round { return (parent_inh, enter_inh, 0); }
    let nc = intersect(parent_clip, sr);
    let cid = inh::store_inh_clips_inline(inh_clips, parent_inh.clip_id, nc, nc).expect("checked headroom");
    let mut h = parent_inh; h.clip_id = cid;
    (h, enter_inh, if cid != parent_inh.clip_id { shift::HAS_OWN_INH_HANDLE } else { 0 })
}

impl PaintKeepLayoutShiftOffscreenCoreExt for RuntimeCore {
    /// Fast-skips a dirty `SCAN_KEEP` subtree `i..end` strictly outside `intersect(vis_clip, vp)`
    /// by `> 2.0 px`, including scroll-clipped offscreen overscan rows inside virtual and settled
    /// growth lists while preserving exact `Inh`, `PaintRec`, `ShiftRec`, and `SceneStamp` state.
    #[inline] #[allow(clippy::too_many_arguments)]
    fn try_skip_offscreen_subtree(
        &mut self, i: usize, p0: &rune_motion::Presented, raw_blur: f32,
        origins: &mut pose::PresentedOriginStack, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]),
        pcold_buf: Option<&InhCold>, parent_cold: u32, parent_clip_id: u16,
        vp: [f32; 4], s: f32, snap_scale: rune_motion::snap::SnapScale, tree_order: bool,
        fail: &mut pose::OffscreenFail,
    ) -> Option<usize> {
        let k = self.paint.keep.or_init();
        if !k.recording || !k.on || k.in_lifted || pcold_buf.is_some() || !k.recs[i].keep()
            || (self.tree.has_sticky && self.scroll.sticky_frame.is_ancestor(i))
            || self.paint.spatial.active_rigid_sid().is_some()
        { return None; }
        let f = fail.slot;
        if !tree_order && f != 0 && i <= f {
            let sl = k.subtree_len.get(i).copied().unwrap_or(0) as usize;
            if f < i.saturating_add(sl) && k.cur_subtree_dense(i, sl)
                && fail.matches(pinh.clip_id, pinh.cold, pinh_clips.1, vp, [pinh.dx, pinh.dy, pinh.rigid[0], pinh.rigid[1]], self.paint.spatial.cur_sid(), self.paint.spatial.has_open())
            { return None; }
        }
        self.try_skip_offscreen_subtree_active(i, p0, raw_blur, origins, pinh, pinh_clips, pcold_buf, parent_cold, parent_clip_id, vp, s, snap_scale, tree_order, fail)
    }

    #[inline(never)] #[allow(clippy::too_many_arguments)]
    fn try_skip_offscreen_subtree_active(
        &mut self, i: usize, p0: &rune_motion::Presented, raw_blur: f32,
        origins: &mut pose::PresentedOriginStack, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]),
        pcold_buf: Option<&InhCold>, parent_cold: u32, parent_clip_id: u16,
        vp: [f32; 4], s: f32, snap_scale: rune_motion::snap::SnapScale, tree_order: bool,
        fail: &mut pose::OffscreenFail,
    ) -> Option<usize> {
        let (k, n_nodes, pcold) = (
            self.paint.keep.or_init(),
            self.tree.live_len(),
            self.paint.inh_cold_of(pinh),
        );
        let has_sticky = self.tree.has_sticky;
        debug_assert!(k.recording && k.on && !k.in_lifted && pcold_buf.is_none() && k.recs[i].keep()
            && !(has_sticky && self.scroll.sticky_frame.is_ancestor(i)) && self.paint.spatial.active_rigid_sid().is_none());
        let (has_virtuals, has_row_dy) = (!self.commit.virtuals.is_empty(), !self.paint.row_dy.is_empty());
        let (has_row_h, has_row_mask) = (!self.paint.row_h.is_empty(), !self.paint.row_mask.is_empty());
        let has_virtual_or_growth = has_virtuals || has_row_dy || has_row_h || has_row_mask;
        if (tree_order && (self.paint.layer_paint_order.len() != n_nodes || self.paint.layer_paint_order.get(k.cur_paint_index).copied() != Some(i as u32)))
            || self.paint.is_snapshot() || self.tree.has_dissolve || self.tree.has_cache
            || k.cycles.has_open_cycle() || k.cycles.open.is_some() || (has_virtual_or_growth && !pcold.in_scroll)
            || self.host.system_invert_colors || !self.paint.self_origin_delta.is_empty() || !self.paint.offset_snap_now.is_empty()
            || self.paint.paint_rank.is_some() || parent_clip_id == inh::CLIP_OVERFLOW || pinh.flags != 0
            || pinh.scale_motion != ScaleMotion::Still
            || !super::contain::inh_allows_offscreen_opacity(pinh, &self.paint.inh_mods, self.tree.parent_of(i).is_some())
            || pinh.cold != parent_cold || pinh.clip_id != parent_clip_id
            || pinh_clips.0.map(f32::to_bits) != pinh_clips.1.map(f32::to_bits) || !inh_cold_allows_offscreen_skip(pcold)
        { return None; }
        #[cfg(debug_assertions)]
        if k.verify.get(i).is_some_and(|&o| o != NONE) || (k.verify_span.0..k.verify_span.1).contains(&i) { return None; }
        let (sub_len, cap) = (k.subtree_len.get(i).copied().unwrap_or(0) as usize, self.tree.slot_cap());
        let end = i.saturating_add(sub_len);
        if end <= i || end > cap || (sub_len > 1 && !k.cur_subtree_dense(i, sub_len)) || (tree_order && k.cur_paint_index.saturating_add(sub_len) > n_nodes) { return None; }
        let (exiting, order_pos) = (self.scene.exiting(), k.cur_paint_index);
        if (!exiting.is_empty() || self.tree.has_exiting()) && !super::contain::exiting_disjoint_from_subtree(&self.tree, exiting, n_nodes, i, end) { return None; }
        let (vis_clip, store, tree, layout) = (pinh_clips.1, self.scene.store(), &self.tree, &self.commit.layout);
        let (scan_flags, slots, len, geom) = (&k.scan_flags[i..end], &tree.slots_slice()[i..end], end - i, tree.geom(layout));
        let order = if tree_order { &self.paint.layer_paint_order[order_pos..order_pos + len] } else { &[][..] };
        debug_assert!((i..end).all(|j| tree.is_alive(j)));
        let (has_row_dy_exact, has_row_phase_pt) = (!self.paint.row_dy_exact.is_empty(), !self.paint.row_phase_pt.is_empty());
        let has_row_or_virtual = has_row_dy || has_row_dy_exact || has_row_phase_pt || has_row_mask || has_virtuals;
        let (has_active, has_off, has_bri, has_rx, has_ry) = (
            store.active_len() > 0, store.has_prop_bucket(prop::OFFSET.id), store.has_prop_bucket(P_BRIGHTNESS.id),
            store.has_prop_bucket(P_ROTATE_X.id), store.has_prop_bucket(P_ROTATE_Y.id),
        );
        let has_any_prop = has_off || has_bri || has_rx || has_ry;
        let has_anim_block = has_active && (has_off || store.has_prop_bucket(prop::PRESENCE.id) || store.has_prop_bucket(prop::SCALE.id));
        let eff_clip = [vis_clip[0].max(vp[0]), vis_clip[1].max(vp[1]), vis_clip[2].min(vp[2]), vis_clip[3].min(vp[3])];
        let (mut cached, mut scratch) = ([[[0.0f32; 4]; 2]; INLINE_RECTS], RectScratch::new());
        let (mut anim_mask, mut clip_only_count, mut zero_op_count, mut any_inline_parent, mut spatial_cull_cache) = (0u64, 0usize, 0usize, false, None::<Option<[f32; 4]>>);
        let (pres_snap, saved_len) = (self.scene.presented_snap(), origins.len());
        let (skip_grid, implicit_fast) = (pres_snap.scale().to_bits() == s.to_bits(), tree.implicit_static_count() != 0 && !tree.has_implicit_unpresented(self.scene.present_gen()));
        let (spatial_sid, spatial_open) = (self.paint.spatial.cur_sid(), self.paint.spatial.has_open());
        let clip_only_env_ok = (!pcold.in_scroll || super::contain::is_zero_phase_scroll(pinh, pcold))
            && pcold.fade == [0.0; 4] && pcold.paint_fade == [0.0; 4] && !self.paint.spatial.needs_retry && s.is_finite() && s > 0.0;
        let origin = [pinh.dx, pinh.dy, pinh.rigid[0], pinh.rigid[1]];
        macro_rules! bail { ($d:expr) => {{ origins.truncate(saved_len); if !tree_order && $d > 0 { fail.record(i + $d, pinh.clip_id, pinh.cold, vis_clip, vp, origin, spatial_sid, spatial_open); } return None; }}; }
        for d in 0..len {
            let (j, n, mut is_clip_only, mut is_plain_icon) = (i + d, &slots[d], false, false);
            let push = if d == 0 { len > 1 } else { d + 1 < len && slots[d + 1].parent() == Some(j) };
            let (row_h, extra) = (if has_row_h { self.paint.row_h_at(j) } else { -1.0 }, n.cold.extra());
            if (scan_flags[d] & SCAN_KEEP) == 0 || (tree_order && order[d] != j as u32)
                || (n.flags.0 & SKIP_FLAG_MASK) != types::NodeFlags::IN_FLOW
                || n.vis_flags.no_pixel_snap() || n.vis_flags.hover_group() || n.vis_flags.blend() != crate::render::Blend::SourceOver
                || n.vis.cold.get().is_some_and(|vc| {
                    if extra.is_some_and(|ex| ex.text.is_some()) { return true; }
                    is_clip_only = clip_only_env_ok && vc.is_clip_only()
                        && (spatial_cull_cache.get_or_insert_with(|| self.paint.spatial.active_cull_local_rect()).is_some() || !spatial_open);
                    if is_clip_only { return false; }
                    is_plain_icon = !push && n.vis.press().a <= 0.0 && vc.is_offscreen_plain_icon();
                    !is_plain_icon
                })
                || n.vis.hover().a > 0.0 || n.handlers.get().is_some_and(|h| h.has_press_scale() || h.press_offset.is_some())
                || ((d == 0 || any_inline_parent) && crate::runtime::commit::inline::is_elided_inline_child_tree(tree, geom, j))
                || extra.is_some_and(|ex| {
                    ex.cold.get().is_some_and(|c| c.elided.is_some() || c.scroll.is_some() || c.rare.get().is_some_and(|r|
                        r.growth.is_some() || r.above.is_some() || r.sticky.is_some() || super::super::scan::invalidation::has_size_frac(r) || r.portal.is_some()
                    )) || ex.text.as_ref().is_some_and(|nt| {
                        let Some(te) = nt.spec.cold.get().and_then(|tc| tc.rare.get()).and_then(|r| r.extra.get()) else { return false; };
                        if !te.line_layouts.is_empty() || nt.spec.paint_bleed_pt() != 0.0 { return true; }
                        any_inline_parent |= !te.inline_boxes.is_empty() || !te.line_widgets.is_empty();
                        false
                    })
                })
                || (has_row_or_virtual && ((has_row_dy && self.paint.row_dy_at(j) != 0.0) || (has_row_dy_exact && self.paint.row_dy_exact_at(j) != 0.0)
                    || (has_row_phase_pt && self.paint.row_phase_pt_at(j) != 0.0) || (has_row_mask && self.paint.row_mask_at(j) >= 0.0)
                    || (has_virtuals && (self.virtual_child_sub_err(j) != 0.0 || self.virtual_growth_origin(j) != 0.0))))
            { bail!(d); }
            let (parent, plain_geom, mut box_sz) = (n.parent(), n.geom_flags.0 == 0 && !n.deferred_offscreen(), None);
            let (p_rect, snapped_edges) = if d == 0 {
                let op_ok = if is_plain_icon && n.vis.opacity <= 0.0 { p0.opacity == 0.0 } else { p0.opacity == 1.0 && n.vis.opacity > 0.001 };
                if raw_blur != 0.0 || !op_ok || !p0.mask.is_none() || p0.transform.rotate != 0.0 || p0.transform.scale.x != 1.0 || p0.phase != rune_motion::Phase::Present { bail!(d); }
                if p0.opacity == 0.0 { zero_op_count += 1; }
                if push && !origins.top_is(i) { origins.warm_offscreen(scene_access::SceneReadCtx::from_geom(tree, geom, &self.scene), i, n.id, parent, saved_len); }
                (p0.rect, [p0.rect.x, p0.rect.y, f32::NAN, f32::NAN])
            } else if implicit_fast && plain_geom && n.is_implicit_static()
                && let Some(pr) = parent && let Some((pr_orig, pr_intent)) = origins.unwind_origin_if(pr, saved_len)
            {
                let op = n.vis.opacity.clamp(0.0, 1.0);
                if op != 1.0 { if !(is_plain_icon && op == 0.0) { bail!(d); } zero_op_count += 1; }
                let b = layout.try_box_layout(n.taffy);
                let (ox64, oy64) = (pr_orig[0] + f64::from(b.x), pr_orig[1] + f64::from(b.y));
                if push { origins.push_raw(j, n.id, [ox64, oy64], pr_intent); }
                let e = pres_snap.snap_edges_raw(rune_motion::Rect::new(ox64 as f32, oy64 as f32, b.w, b.h).edges());
                box_sz = Some((b.w, b.h));
                (rune_motion::Rect::from_edges(e[0], e[1], e[2], e[3]), e)
            } else if is_plain_icon && n.vis.opacity <= 0.0 {
                let Some(sp) = origins.get_offscreen_shift_pose(scene_access::SceneReadCtx::from_geom(tree, geom, &self.scene), j, n.id, parent, saved_len) else { bail!(d); };
                if sp.opacity != 0.0 { bail!(d); }
                zero_op_count += 1;
                (sp.rect, [sp.rect.x, sp.rect.y, f32::NAN, f32::NAN])
            } else {
                if n.vis.opacity <= 0.001 { bail!(d); } let Some(e) = origins.get_offscreen(scene_access::SceneReadCtx::from_geom(tree, geom, &self.scene), j, n.id, parent, push, saved_len) else { bail!(d); };
                (rune_motion::Rect::from_edges(e[0], e[1], e[2], e[3]), e)
            };
            if (row_h >= 0.0 && row_h.to_bits() != p_rect.h.to_bits())
                || (has_any_prop && ((has_off && store.get(n.id, prop::OFFSET).is_some_and(|o| o.x != 0.0 || o.y != 0.0))
                    || (has_bri && store.get(n.id, P_BRIGHTNESS).is_some_and(|b| (b - 1.0).abs() > 1e-6))
                    || (has_rx && store.get(n.id, P_ROTATE_X).is_some_and(|v| v.is_finite() && v != 0.0))
                    || (has_ry && store.get(n.id, P_ROTATE_Y).is_some_and(|v| v.is_finite() && v != 0.0))))
            { bail!(d); }
            let node_anim = has_active && store.is_node_animating(n.id);
            if node_anim && has_anim_block && ((has_off && store.is_animating(n.id, prop::OFFSET)) || store.is_animating(n.id, prop::PRESENCE) || store.is_animating(n.id, prop::SCALE)) { bail!(d); }
            let sz = box_sz.unwrap_or_else(|| if plain_geom { let b = layout.box_layout(n.taffy); (b.w, b.h) } else { geom.size(n) });
            let (rect_pt, sr) = offscreen_edges_rect_px_sized(p_rect, snapped_edges, sz, pinh.dx, pinh.dy, row_h, snap_scale, skip_grid);
            if !sr.iter().all(|v| v.is_finite())
                || !(sr[2] < eff_clip[0] - 2.0 || sr[0] > eff_clip[2] + 2.0 || sr[3] < eff_clip[1] - 2.0 || sr[1] > eff_clip[3] + 2.0)
                || (is_clip_only && !(p_rect.w >= 0.0 && p_rect.h >= 0.0 && match spatial_cull_cache.unwrap() { Some(c) => crate::runtime::paint::spatial::rect_disjoint_from_cull(sr, c, 2.0), None => { let cut = intersect(vis_clip, sr); !(cut[2] > cut[0] && cut[3] > cut[1]) } } && (!pcold.in_scroll || super::contain::scroll_clip_only_exact(scene_access::SceneReadCtx::from_geom(tree, geom, &self.scene), n.id, sr, pinh, pcold, row_h, sz, s))))
            { bail!(d); }
            if is_clip_only { clip_only_count += 1; }
            if d < INLINE_RECTS { cached[d] = [rect_pt, sr]; } else {
                if d == INLINE_RECTS { scratch.spill(&cached, len); }
                scratch.buf.push([rect_pt, sr]);
            }
            if node_anim && d < u64::BITS as usize { anim_mask |= 1u64 << d; }
        }
        origins.truncate(saved_len);
        if clip_only_count > 0 && self.paint.inh_clips.len().saturating_add(clip_only_count) >= inh::CLIP_OVERFLOW as usize { return None; }
        let (inst_pos, scene, scroll) = (self.instances.len() as u32, &self.scene, &mut self.scroll);
        let state::PaintState { drawn, drawn_scale, inh_scratch, inh_clips, inh_cold, inh_mods, seen, spatial, keep, .. } = &mut self.paint;
        let k = keep.or_insert();
        let (inh_i, inh_base_i) = (k.recs[i].inh, k.shift[i].inh_base);
        k.open.pop(); k.open_starts.pop();
        let (origin_id, has_virtual_origins, cur_sid) = (shift::intern_shift_origin(&mut k.shift_origins, origin), !k.cur_virtual_origins.is_empty(), spatial.cur_sid());
        if !drawn_scale.is_empty() { drawn_scale[i..end].fill(1.0); }
        if cur_sid != 0 || !spatial.cur_node_sid.is_empty() {
            if spatial.cur_node_sid.len() < cap { spatial.cur_node_sid.resize(cap, 0); }
            let hi = end.min(spatial.cur_node_sid.len());
            if i < hi { spatial.cur_node_sid[i..hi].fill(cur_sid); }
        }
        debug_assert!(end <= seen.len());
        if seen.any_in_range(i, end) { for j in i..end { seen.set(j, false); } }
        let (has_any_clip, has_zero_op, mut last_clip_key) = (clip_only_count > 0, zero_op_count > 0, (pinh.clip_id, inh_i));
        if !has_any_clip { inh_scratch[i..end].fill(*pinh); }
        let inv_s = if snap_scale.scale().to_bits() == s.to_bits() { snap_scale.inv_scale_pow2() } else { 0.0 };
        let rects: &[[[f32; 4]; 2]] = if len <= INLINE_RECTS { &cached[..len] } else { &scratch.buf[..len] };
        let (drawn_s, recs_s, shift_s, own_s, sub_s, stamps) = (&mut drawn[i..end], &mut k.recs[i..end], &mut k.shift[i..end], &k.own_at[i..end], &k.subtree_len[i..end], &mut k.cur_scene_stamps);
        let extra_base_and_slot = PaintRec::pack_extra_base_and_slot(EXTRA_NONE, 0);
        for d in 0..len {
            let (j, n, [rect_pt, sr]) = (i + d, &slots[d], rects[d]);
            let (w, h, parent) = (sr[2] - sr[0], sr[3] - sr[1], n.parent());
            drawn_s[d] = if inv_s != 0.0 { [sr[0] * inv_s, sr[1] * inv_s, w * inv_s, h * inv_s] } else { [sr[0] / s, sr[1] / s, w / s, h / s] };
            let vc = if has_any_clip || has_zero_op { n.vis.cold.get() } else { None };
            let (has_round, enter_inh, mut extra_flags) = if !has_any_clip { (false, inh_i, 0) } else {
                let hr = vc.is_some_and(|vc| vc.icon.is_none());
                let (node_inh, key, ef) = resolve_clip_only_inh(inh_scratch, inh_clips, inh_cold, pinh, parent.unwrap_or(0), inh_base_i, sr, vis_clip, inh_i, d, hr, &mut last_clip_key);
                inh_scratch[j] = node_inh;
                (hr, key, ef)
            };
            if has_zero_op && vc.is_some_and(|vc| vc.icon.is_some()) && n.vis.opacity <= 0.0 { extra_flags |= super::contain::apply_offscreen_zero_opacity(inh_scratch, inh_mods, j, parent, pinh.mod_id); }
            if has_sticky { scroll.sticky_frame.set_from_parent_band(j, parent); }
            let cull = [sr[0] - 2.0, sr[1] - 2.0, sr[2] + 2.0, sr[3] + 2.0];
            let bounds = shift::union_bounds(cull, rect_pt.map(|v| v * s));
            let (mut waiting, mut tflags, mut help_open) = (n.deferred_offscreen(), 0u16, false);
            if let Some(ex) = n.cold.extra() {
                if let Some(nt) = ex.text.as_ref() {
                    let t = &*nt.spec;
                    if !waiting && matches!(nt.layout.as_ref(), Some(TextLayout::Paragraphs(p)) if p.waiting()) { waiting = true; }
                    if t.truncate_fade || t.cold.get().is_some_and(|tc| tc.live.is_some()) { tflags = shift::INNER_CLIP | shift::HAS_TEXT_FADE; }
                    else if t.truncate { tflags = shift::INNER_CLIP; }
                }
                help_open = ex.cold.get().is_some_and(|c| c.help_open);
            }
            let flags = shift::SHIFT_OFF | if !waiting && !has_round { shift::SHIFT_VIS } else { 0 } | if has_round { shift::INNER_CLIP | shift::INNER_ROUND } else { 0 } | tflags;
            let lv = !waiting && !has_round && !help_open
                && !(has_active && if d < u64::BITS as usize { (anim_mask & (1u64 << d)) != 0 } else { store.is_node_animating(n.id) })
                && !(n.vis.press().a > 0.0 && scene_access::get_custom(scene, n.id, P_PRESS).unwrap_or(0.0) != 0.0);
            recs_s[d] = PaintRec {
                id: n.id, own: own_s[d], inh: enter_inh, epoch: n.epoch, parent_slot: parent.map_or(NONE, |pr| pr as u32),
                subtree_len: sub_s[d], inst_start: inst_pos, extra_base_and_slot, inst_len: 0, range_mask: 0,
                flags: REC_FLAG_FITS | REC_FLAG_KEEP | if lv { REC_FLAG_LAYOUT_VIS } else { 0 },
            };
            shift_s[d] = shift::ShiftRec { inh_base: inh_base_i, origin_id, bounds, cull, flags, contain: 0, extra_flags };
            if has_virtual_origins && j < stamps.len() { stamps[j] = super::super::buffers::SceneStamp::capture(scene_access::SceneReadCtx::from_geom(tree, geom, scene), n); }
        }
        for j in (i + 1..end).rev() {
            if let Some(p) = slots[j - i].parent() {
                if !k.recs[j].layout_vis() { k.recs[p].set_layout_vis(false); }
                let c = k.shift[j];
                let a = &mut k.shift[p];
                a.bounds = shift::union_bounds(a.bounds, c.bounds);
                a.cull = shift::union_bounds(a.cull, c.cull);
                a.flags = (a.flags | (c.flags & SKIP_FOLD_FLAGS)) & (c.flags | !(shift::SHIFT_VIS | shift::SHIFT_OFF));
                a.extra_flags |= c.extra_flags;
            }
        }
        if let Some(p) = slots[0].parent() { fold_child_rec(tree, k, i, p); }
        k.hi = k.hi.max(end);
        #[cfg(any(test, feature = "test-helpers"))]
        note_offscreen_subtree_skip_range(i, end);
        Some(len)
    }

    /// Bulk-skips a contiguous unpinned offscreen `DEFERRED_OFFSCREEN` row run `[run_start..run_end)`
    /// inside an active [`crate::runtime::commit::eager_scroll_cull::EagerCullViewport`] when
    /// `PaintKeep` is active on identical topology, every node in the run is `SCAN_CLEAN` with
    /// empty offscreen previous records strictly outside `intersect(vis_clip, vp)`, and scroll
    /// origin is unchanged. Copies `prev` records/shifts/drawn in one sequential pass and folds
    /// each row root into `list_idx`, avoiding thousands of per-row `keep_open` + `Scene` lookups.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn try_skip_deferred_cull_run(
        &mut self,
        i: usize,
        node_parent: Option<usize>,
        vp: [f32; 4],
        tree_order: bool,
    ) -> Option<usize> {
        let parent = node_parent?;
        let n_nodes = self.tree.slot_cap();
        let spatial_open = self.paint.spatial.has_open();
        let cur_sid = if spatial_open { self.paint.spatial.cur_sid() } else { 0 };
        let k = self.paint.keep.or_init();
        if tree_order || self.paint.spatial.active_rigid_sid().is_some() || !k.recording || !k.on || k.in_lifted
            || (k.swapped_from_bank && (spatial_open || self.paint.spatial.prev_had_spatial))
            || !k.last_same_topo || !k.both_dense_preorder() || !k.stepped_virtual_origins.is_empty() || parent >= n_nodes
            || k.prev.len() != n_nodes || k.prev_shift.len() != n_nodes || k.inh.len() != n_nodes || k.scan_flags.len() != n_nodes || k.drawn.len() != n_nodes
            || (!k.drawn_scale.is_empty() && k.drawn_scale.len() != n_nodes) || self.paint.drawn.len() != n_nodes
            || (!self.paint.drawn_scale.is_empty() && self.paint.drawn_scale.len() != n_nodes) || self.paint.inh_scratch.len() != n_nodes
            || self.paint.is_snapshot() || self.tree.has_dissolve || self.tree.has_cache || k.cycles.has_open_cycle() || k.cycles.open.is_some()
            || !self.scene.exiting().is_empty() || self.host.system_invert_colors || !self.paint.self_origin_delta.is_empty()
            || !self.paint.offset_snap_now.is_empty() || self.paint.paint_rank.is_some()
            || !self.paint.row_dy.is_empty() || !self.paint.row_h.is_empty() || !self.paint.row_mask.is_empty()
        { return None; }
        #[cfg(debug_assertions)]
        if !k.force_copy {
            return None;
        }
        let (run_start, run_end) = self
            .commit
            .eager_scroll_cull
            .viewports()
            .iter()
            .find_map(|c| {
                (c.list_idx() == parent)
                    .then(|| c.unpinned_offscreen_run_at_tree(&self.tree, i))
                    .flatten()
            })?;
        if run_start != i || run_end <= run_start + 1 || run_end > n_nodes {
            return None;
        }
        let pinh = self.paint.inh_scratch[parent];
        let pcold = self.paint.inh_cold_of(&pinh);
        let pinh_clips = self.paint.inh_clips_of(&pinh);
        if pinh.clip_id == inh::CLIP_OVERFLOW || pinh.flags != 0 || pinh.mod_id != 0
            || pinh.scale_motion != ScaleMotion::Still || pinh.opacity != 1.0
            || pinh_clips.0.map(f32::to_bits) != pinh_clips.1.map(f32::to_bits)
            || !inh_cold_allows_offscreen_skip(pcold)
        { return None; }
        let has_sticky = self.tree.has_sticky;
        let expected_slot = 0;
        let spatial_cull = if spatial_open {
            if cur_sid == 0 { return None; }
            let (pc, cc) = if self.paint.spatial.can_reuse_keep_node(i, i) {
                let e = self.paint.spatial.entries.get(usize::from(cur_sid))?;
                if !e.is_scroll() { return None; }
                (e.cull_local_rect, e.cull_local_rect)
            } else {
                self.paint.spatial.keep_cull_shifted_rects(i, i)?
            };
            if !pc.iter().all(|v| v.is_finite()) || !cc.iter().all(|v| v.is_finite()) { return None; }
            Some((pc, cc))
        } else {
            None
        };
        let eff_clip = if let Some((_, cc)) = spatial_cull {
            cc
        } else {
            let vis_clip = pinh_clips.1;
            let active_vp = vp;
            let c = [vis_clip[0].max(active_vp[0]), vis_clip[1].max(active_vp[1]), vis_clip[2].min(active_vp[2]), vis_clip[3].min(active_vp[3])];
            if !c.iter().all(|v| v.is_finite()) { return None; }
            c
        };
        let origin = [pinh.dx, pinh.dy, pinh.rigid[0], pinh.rigid[1]];
        let origin_bits = origin.map(f32::to_bits);
        let (inh_i, inh_base_i) = {
            let k = self.paint.keep.or_insert();
            scan::cached_inh_keys(
                &mut k.base_cache,
                &self.paint.inh_mods,
                &self.paint.inh_cold,
                self.paint.pixel_snap.or_init(),
                &self.tree,
                has_sticky,
                &self.scroll.sticky_frame,
                i,
                &pinh,
                pinh_clips,
                None,
            )
        };
        let k = self.paint.keep.or_init();
        let prev_list_rec_inh = k.prev[run_start].inh;
        let prev_list_inh_base = k.prev_shift[run_start].inh_base;
        let same_parent_inh = prev_list_rec_inh == inh_i && prev_list_inh_base == inh_base_i;
        if spatial_open && !same_parent_inh {
            return None;
        }
        let prev_parent_inh = k.inh[parent];
        if !same_parent_inh
            && (prev_list_inh_base != inh_base_i
                || prev_parent_inh.opacity.to_bits() != 1.0_f32.to_bits()
                || prev_parent_inh.flags != 0
                || prev_parent_inh.mod_id != 0
                || prev_parent_inh.scale_motion != ScaleMotion::Still)
        {
            return None;
        }
        // Validate the maximal clean prefix of complete rows so a single dirty row (or an
        // `Inh`-modifying row when the parent's `Inh` changed) near the end of the run still
        // bulk-skips all preceding rows in O(N) total work without O(N^2) rescans.
        const INH_MOD_FLAGS: u16 = shift::INNER_CLIP
            | shift::HAS_LAYER
            | shift::INNER_HOVER
            | shift::INNER_GROUP_HIDDEN;
        let tree = &self.tree;
        let mut last_origin_id = u32::MAX;
        let mut valid_end = run_start;
        let mut failed = false;
        for j in run_start..run_end {
            let is_row_root = tree.node(j).parent() == Some(parent);
            if j > run_start && is_row_root {
                valid_end = j;
            }
            if (k.scan_flags[j] & (SCAN_CLEAN | SCAN_KEEP)) != (SCAN_CLEAN | SCAN_KEEP)
                || ((self.paint.spatial.prev_had_spatial || spatial_open) && self.paint.spatial.prev_sid_of(j) != cur_sid)
                || (spatial_open && self.paint.spatial.is_owner_of_top(j))
                || (has_sticky
                    && (tree.node(j).sticky.is_some() || self.scroll.sticky_frame.is_ancestor(j)))
            {
                failed = true;
                break;
            }
            let pr = k.prev[j];
            let ps = k.prev_shift[j];
            if !pr.keep()
                || pr.capture_slot() != expected_slot
                || !pr.inst_empty()
                || pr.range_mask != 0
                || (ps.flags & shift::SHIFT_OFF) == 0
                || (ps.flags & (shift::INNER_ROUND | shift::ANY_SEEN)) != 0
                || ps.contain != 0
            {
                failed = true;
                break;
            }
            if is_row_root
                && (pr.inh != prev_list_rec_inh || ps.inh_base != prev_list_inh_base)
            {
                failed = true;
                break;
            }
            if !same_parent_inh
                && (pr.inh != prev_list_rec_inh
                    || ps.inh_base != prev_list_inh_base
                    || (ps.flags & INH_MOD_FLAGS) != 0
                    || !inh_bits_eq(&k.inh[j], &prev_parent_inh))
            {
                failed = true;
                break;
            }
            if ps.origin_id != last_origin_id {
                let po = k.prev_origin_of(ps);
                if po.map(f32::to_bits) != origin_bits {
                    failed = true;
                    break;
                }
                last_origin_id = ps.origin_id;
            }
            if let Some((prev_cull, cur_cull)) = spatial_cull {
                const SPATIAL_BLOCKED: u16 = shift::ANY_SEEN
                    | shift::HAS_HIT
                    | shift::CLIP_HIT
                    | shift::HAS_LAYER
                    | shift::HAS_UNBOXED_SHAPE
                    | shift::HAS_NON_UNIFORM_SCROLL_CHILD
                    | shift::HAS_ATLAS_GLYPH
                    | shift::HAS_OUTLINE_GLYPH;
                const SPATIAL_BLOCKED_EXTRA: u8 = shift::HAS_CLIPPED_SHADOW | shift::HAS_TRUE_OUTLINE;
                let b = ps.bounds;
                let y_out = |c: [f32; 4]| {
                    (b[3] < c[1] - 4.0 || b[1] > c[3] + 4.0)
                        && (ps.cull[3] < c[1] - 4.0 || ps.cull[1] > c[3] + 4.0)
                };
                if (ps.flags & SPATIAL_BLOCKED) != 0
                    || (ps.extra_flags & SPATIAL_BLOCKED_EXTRA) != 0
                    || !b.iter().all(|v| v.is_finite())
                    || !y_out(prev_cull)
                    || !y_out(cur_cull)
                {
                    failed = true;
                    break;
                }
            } else if !(ps.cull[3] < eff_clip[1] - 4.0 || ps.cull[1] > eff_clip[3] + 4.0) {
                failed = true;
                break;
            }
        }
        if !failed {
            valid_end = run_end;
        }
        if valid_end <= run_start {
            return None;
        }
        let inst_pos = self.instances.len() as u32;
        let len = valid_end - run_start;
        self.paint.drawn[run_start..valid_end]
            .copy_from_slice(&self.paint.keep.or_init().drawn[run_start..valid_end]);
        self.paint.copy_kept_drawn_scale(run_start, run_start, len);
        self.paint.spatial.copy_kept_node_sids(run_start, run_start, len);
        let need_sync_own_inh = if same_parent_inh {
            // Checks `!prev_inh_mods_mutated`, handle/value equality, and `CLIP_OVERFLOW` headroom.
            let identity = copy::parent_inh_is_identity(&self.paint, parent);
            self.paint.inh_scratch[run_start..valid_end]
                .copy_from_slice(&self.paint.keep.or_init().inh[run_start..valid_end]);
            let clip_overflow = self.remap_kept_inh_range(run_start, run_start, len);
            clip_overflow || !identity
        } else {
            self.paint.inh_scratch[run_start..valid_end].fill(pinh);
            false
        };
        if has_sticky {
            let k = self.paint.keep.or_insert();
            self.scroll.sticky_frame.copy_range_from_cached(
                run_start,
                run_start,
                len,
                &k.sticky_frame,
                &mut k.sticky_remap,
            );
        }
        let state::PaintState { inh_scratch, keep, .. } = &mut self.paint;
        let k = keep.or_insert();
        k.copy_scene_stamps(run_start, run_start, len);
        let origin_id = shift::intern_shift_origin(&mut k.shift_origins, origin);
        let tree = &self.tree;
        for j in run_start..valid_end {
            let mut r = k.prev[j];
            r.inst_start = inst_pos;
            let mut sr = k.prev_shift[j];
            sr.origin_id = origin_id;
            if !same_parent_inh {
                r.inh = inh_i;
                sr.inh_base = inh_base_i;
            }
            k.recs[j] = r;
            k.shift[j] = sr;
            if r.has_marker() {
                k.recs[parent].set_has_marker(true);
            }
            if !need_sync_own_inh && tree.node(j).parent() == Some(parent) {
                fold_child_rec(tree, k, j, parent);
            }
        }
        if need_sync_own_inh {
            copy::sync_own_inh_range(tree, inh_scratch, &mut k.shift, run_start, valid_end);
            for j in run_start..valid_end {
                if tree.node(j).parent() == Some(parent) {
                    fold_child_rec(tree, k, j, parent);
                }
            }
        }
        k.hi = k.hi.max(valid_end);
        k.kept += len;
        k.unshifted_kept += len;
        k.pass_unshifted_hits = k.pass_unshifted_hits.saturating_add(len as u64);
        #[cfg(any(test, feature = "test-helpers"))]
        note_deferred_cull_skip_range(run_start, valid_end);
        Some(len)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintKeepLayoutShiftOffscreenCoreExt {
    fn try_skip_offscreen_subtree(&mut self, i: usize, p0: &rune_motion::Presented, raw_blur: f32, origins: &mut pose::PresentedOriginStack, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold_buf: Option<&InhCold>, parent_cold: u32, parent_clip_id: u16, vp: [f32; 4], s: f32, snap_scale: rune_motion::snap::SnapScale, tree_order: bool, fail: &mut pose::OffscreenFail) -> Option<usize>;
    fn try_skip_offscreen_subtree_active(&mut self, i: usize, p0: &rune_motion::Presented, raw_blur: f32, origins: &mut pose::PresentedOriginStack, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold_buf: Option<&InhCold>, parent_cold: u32, parent_clip_id: u16, vp: [f32; 4], s: f32, snap_scale: rune_motion::snap::SnapScale, tree_order: bool, fail: &mut pose::OffscreenFail) -> Option<usize>;
    fn try_skip_deferred_cull_run(&mut self, i: usize, node_parent: Option<usize>, vp: [f32; 4], tree_order: bool) -> Option<usize>;
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static DEFERRED_CULL_SKIP_RANGES: std::cell::RefCell<Option<Vec<(usize, usize)>>> =
        const { std::cell::RefCell::new(None) };
    static OFFSCREEN_SUBTREE_SKIP_RANGES: std::cell::RefCell<Option<Vec<(usize, usize)>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-helpers"))]
fn note_deferred_cull_skip_range(start: usize, end: usize) {
    DEFERRED_CULL_SKIP_RANGES.with(|r| { if let Some(v) = r.borrow_mut().as_mut() { v.push((start, end)); } });
}

#[cfg(any(test, feature = "test-helpers"))]
fn note_offscreen_subtree_skip_range(start: usize, end: usize) {
    OFFSCREEN_SUBTREE_SKIP_RANGES.with(|r| { if let Some(v) = r.borrow_mut().as_mut() { v.push((start, end)); } });
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn take_deferred_cull_skip_ranges() -> Vec<(usize, usize)> {
    DEFERRED_CULL_SKIP_RANGES.with(|r| r.replace(Some(Vec::new())).unwrap_or_default())
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn take_offscreen_subtree_skip_ranges() -> Vec<(usize, usize)> {
    OFFSCREEN_SUBTREE_SKIP_RANGES.with(|r| r.replace(Some(Vec::new())).unwrap_or_default())
}

/// Patches cached `k.drawn[o][2]` (plus `k.prev_shift[o].cull[2]` / `bounds[2]`) in place for
/// implicit-static deferred-offscreen row roots skipped by `is_deferred_offscreen_width_only_row`
/// so `SCAN_CLEAN` stays intact while kept copies match a fresh repaint bit-for-bit. Any row that
/// does not satisfy the plain snapped offscreen preconditions falls back to `SCAN_MOVED`.
#[inline(never)]
#[doc(hidden)]
pub fn sync_deferred_width_rows_cold(rt: &mut RuntimeCore, n: usize, same_topo: bool) {
    let s = rt.env.scale;
    let scene_snap = rt.scene.presented_snap();
    let snap_scale = SnapScale::new(s);
    let inv_s = if snap_scale.scale().to_bits() == s.to_bits() { snap_scale.inv_scale_pow2() } else { 0.0 };
    let global_ok = s.is_finite()
        && s > 0.0
        && !rt.paint.is_snapshot()
        && rt.paint.self_origin_delta.is_empty()
        && rt.paint.offset_snap_now.is_empty()
        && rt.paint.row_h.is_empty()
        && rt.paint.row_mask.is_empty()
        && !rt.host.system_invert_colors;
    let tree = &rt.tree;
    let sctx = scene_access::SceneReadCtx::new(tree, &rt.commit.layout, &rt.scene);
    let state::PaintState { deferred_width_rows, deferred_width_spans, keep, .. } = &mut rt.paint;
    let k = keep.or_insert();
    let prev_len = k.prev.len().min(k.drawn.len()).min(k.prev_shift.len()).min(k.inh.len());
    let has_drawn_scale = !k.drawn_scale.is_empty();
    let fast_same_topo = same_topo && global_ok && !has_drawn_scale && n <= prev_len && n <= k.scan_flags.len();
    let mut start = 0usize;
    let rows = deferred_width_rows.as_slice();
    let (scan_flags, prev, drawn, prev_shift, inh, inh_cold, old, drawn_scale) = (
        &mut k.scan_flags[..],
        &k.prev[..],
        &mut k.drawn[..],
        &mut k.prev_shift[..],
        &k.inh[..],
        &k.inh_cold[..],
        &k.old[..],
        &k.drawn_scale[..],
    );
    for &(parent_u32, fx_bits, fw_bits, end_u32) in deferred_width_spans.iter() {
        let end = (end_u32 as usize).min(rows.len());
        let span = &rows[start..end];
        start = end;
        if span.is_empty() {
            continue;
        }
        let parent = parent_u32 as usize;
        let parent_ox64 = if global_ok && parent_u32 != u32::MAX && tree.is_present(parent) {
            scene_access::exact_x_f64_at(sctx, parent, tree.node(parent).id).filter(|v| v.is_finite())
        } else {
            None
        };
        let Some(parent_ox64) = parent_ox64 else {
            for &slot_u32 in span {
                let s_idx = slot_u32 as usize;
                if s_idx < n { scan_flags[s_idx] |= SCAN_MOVED; }
            }
            continue;
        };
        let (fx, fw) = (f32::from_bits(fx_bits), f32::from_bits(fw_bits));
        let ox = (parent_ox64 + f64::from(fx)) as f32;
        let p_rect = scene_snap.snap_rect(rune_motion::Rect::new(ox, 0.0, fw, 0.0));
        let first_slot = span[0] as usize;
        let first_o = if fast_same_topo {
            first_slot
        } else {
            old.get(first_slot).copied().unwrap_or(NONE) as usize
        };
        let mut last_dx_bits = if first_o < prev_len { inh[first_o].dx.to_bits() } else { 0 };
        let compute_metrics = |dx_bits: u32| -> Option<(u32, f32, f32, f32)> {
            let dx = f32::from_bits(dx_bits);
            let (rpt, sr) = offscreen_edges_rect_px_sized(p_rect, [f32::NAN; 4], (fw, 0.0), dx, 0.0, -1.0, snap_scale, false);
            let dx_pt = if inv_s != 0.0 { sr[0] * inv_s } else { sr[0] / s };
            let dw_pt = if inv_s != 0.0 { (sr[2] - sr[0]) * inv_s } else { (sr[2] - sr[0]) / s };
            if !dx_pt.is_finite() || !dw_pt.is_finite() { return None; }
            let cull_r = sr[2] + 2.0;
            Some((dx_pt.to_bits(), dw_pt, cull_r, cull_r.max(rpt[2] * s)))
        };
        let Some((mut drawn_x, mut drawn_w, mut cull_r, mut bounds_r)) = compute_metrics(last_dx_bits) else {
            for &slot_u32 in span {
                let s_idx = slot_u32 as usize;
                if s_idx < n { scan_flags[s_idx] |= SCAN_MOVED; }
            }
            continue;
        };
        let mut last_ok_cold = 0u32;
        if fast_same_topo {
            // `same_topo` guarantees `prev[s].id == tree.node(s).id` and `o == s`; per-node
            // `plain_node` invariants were verified in `mark_dirty_ancestors` for this exact
            // commit, so we stay out of `TreeState::slots`, `topo`, and `LayoutEngine`.
            for &slot_u32 in span {
                let s_idx = slot_u32 as usize;
                if s_idx >= n || (scan_flags[s_idx] & SCAN_MOVED) != 0 {
                    continue;
                }
                let ps = &mut prev_shift[s_idx];
                let d = &mut drawn[s_idx];
                let oh = inh[s_idx];
                let dx_bits = oh.dx.to_bits();
                if dx_bits != last_dx_bits {
                    let Some(m) = compute_metrics(dx_bits) else {
                        scan_flags[s_idx] |= SCAN_MOVED;
                        continue;
                    };
                    last_dx_bits = dx_bits;
                    (drawn_x, drawn_w, cull_r, bounds_r) = m;
                }
                if (ps.flags & shift::SHIFT_OFF) == 0
                    || d[0].to_bits() != drawn_x
                    || oh.flags != 0
                    || oh.mod_id != 0
                    || oh.scale_motion != ScaleMotion::Still
                    || (oh.cold != last_ok_cold && oh.cold != 0 && {
                        let pc = inh_cold.get(oh.cold as usize - 1).unwrap_or(&InhCold::DEFAULT);
                        if inh_cold_allows_offscreen_skip(pc) { last_ok_cold = oh.cold; false } else { true }
                    })
                    || !prev[s_idx].inst_empty()
                {
                    scan_flags[s_idx] |= SCAN_MOVED;
                    continue;
                }
                d[2] = drawn_w;
                ps.cull[2] = cull_r;
                ps.bounds[2] = bounds_r;
            }
        } else {
            for &slot_u32 in span {
                let s_idx = slot_u32 as usize;
                if s_idx >= n || !tree.is_present(s_idx) || (scan_flags[s_idx] & SCAN_MOVED) != 0 {
                    continue;
                }
                let o = if same_topo { s_idx } else { *old.get(s_idx).unwrap_or(&NONE) as usize };
                if o >= prev_len || prev[o].id != tree.node(s_idx).id {
                    continue;
                }
                let oh = inh[o];
                let dx_bits = oh.dx.to_bits();
                if dx_bits != last_dx_bits {
                    let Some(m) = compute_metrics(dx_bits) else {
                        scan_flags[s_idx] |= SCAN_MOVED;
                        continue;
                    };
                    last_dx_bits = dx_bits;
                    (drawn_x, drawn_w, cull_r, bounds_r) = m;
                }
                let pcold = match oh.cold.checked_sub(1).and_then(|idx| inh_cold.get(idx as usize)) {
                    Some(c) => c,
                    None => &InhCold::DEFAULT,
                };
                if (prev_shift[o].flags & shift::SHIFT_OFF) == 0
                    || !prev[o].inst_empty()
                    || drawn[o][0].to_bits() != drawn_x
                    || oh.flags != 0
                    || oh.mod_id != 0
                    || oh.scale_motion != ScaleMotion::Still
                    || !inh_cold_allows_offscreen_skip(pcold)
                    || (has_drawn_scale && drawn_scale.get(o).copied().unwrap_or(1.0).to_bits() != 1.0_f32.to_bits())
                {
                    scan_flags[s_idx] |= SCAN_MOVED;
                    continue;
                }
                drawn[o][2] = drawn_w;
                prev_shift[o].cull[2] = cull_r;
                prev_shift[o].bounds[2] = bounds_r;
            }
        }
    }
    deferred_width_rows.clear();
    deferred_width_spans.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_offscreen_edge_matches_reference_bit_for_bit() {
        let eq = |a: f32, b: f32, msg: &str| if b.is_nan() { assert!(a.is_nan(), "{msg}"); } else { assert_eq!(a.to_bits(), b.to_bits(), "{msg}"); };
        for s in [0.5_f32, 1.0, 1.052_083_4, 1.25, 1.5, 2.0, 4.0, 0.0, -0.0, -1.0, f32::NAN, f32::INFINITY, f32::from_bits(1), f32::from_bits(248 << 23), f32::MAX] {
            let ss = SnapScale::new(s);
            let (q, inv_q) = (ss.q(), ss.inv_q_pow2());
            let hi = if q > 0.0 { 8_380_080.0_f32 / q } else { 1.0 };
            for can_skip in [false, true] {
                for v in [0.0_f32, -0.0, 0.3, ss.grid(0.3), -12.34, hi, -hi, f32::NAN, f32::INFINITY, f32::MAX] {
                    for snapped in [v, -v, f32::from_bits(v.to_bits().wrapping_add(1)), f32::NAN] {
                        let exp = (if can_skip && v.to_bits() == snapped.to_bits() && (v * q).abs() < GRID_IDEMPOTENT_Q_LIMIT { v } else { ss.grid(v) }) * s;
                        eq(snap_offscreen_edge(v, snapped, s, q, can_skip, ss), exp, "edge");
                        if inv_q != 0.0 { eq(snap_offscreen_edge_pow2(v, snapped, s, q, inv_q, can_skip), exp, "pow2"); }
                    }
                }
            }
        }
    }

    #[test]
    fn offscreen_opacity_and_zero_phase_scroll_gates() {
        use crate::runtime::paint::keep::layout_shift::contain::{
            inh_allows_offscreen_opacity, is_zero_phase_scroll,
        };

        let mut h = Inh::default();
        assert!(inh_allows_offscreen_opacity(&h, &[], false));
        assert!(inh_allows_offscreen_opacity(&h, &[], true));
        for ok in [0.0_f32, 0.001, 0.5, 1.0] {
            h.opacity = ok;
            assert!(inh_allows_offscreen_opacity(&h, &[], true), "ok={ok}");
        }
        h.opacity = 0.5;
        assert!(!inh_allows_offscreen_opacity(&h, &[], false));
        for bad in [-0.0_f32, -0.01, 1.0001, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            h.opacity = bad;
            assert!(!inh_allows_offscreen_opacity(&h, &[], true), "bad={bad:?}");
        }

        h.opacity = 0.0;
        let mods = vec![
            inh::InhMod { paint_opacity: 0.0, hit_opacity: 1.0, ..inh::InhMod::DEFAULT },
            inh::InhMod { paint_opacity: 0.0, hit_opacity: 0.0, ..inh::InhMod::DEFAULT },
            inh::InhMod { paint_opacity: 0.5, hit_opacity: 0.5, ..inh::InhMod::DEFAULT },
            inh::InhMod::DEFAULT,
            inh::InhMod { paint_opacity: -0.0, ..inh::InhMod::DEFAULT },
            inh::InhMod { hit_opacity: 1.1, ..inh::InhMod::DEFAULT },
            inh::InhMod { scale: 1.5, ..inh::InhMod::DEFAULT },
            inh::InhMod { group: 0.5, ..inh::InhMod::DEFAULT },
            inh::InhMod { group: -0.0, paint_opacity: 0.5, ..inh::InhMod::DEFAULT },
            inh::InhMod { mark: 1, ..inh::InhMod::DEFAULT },
            inh::InhMod { turn: 1, ..inh::InhMod::DEFAULT },
        ];
        for id in 1..=3 {
            h.mod_id = id;
            assert!(inh_allows_offscreen_opacity(&h, &mods, true), "mod_id={id}");
            assert!(!inh_allows_offscreen_opacity(&h, &mods, false), "root mod_id={id}");
        }
        for id in 4..=(mods.len() as u32 + 1) {
            h.mod_id = id;
            assert!(!inh_allows_offscreen_opacity(&h, &mods, true), "bad mod_id={id}");
        }

        let base_h = Inh::default();
        let base_c = InhCold { in_scroll: true, ..InhCold::DEFAULT };
        assert!(is_zero_phase_scroll(&base_h, &base_c));
        let reject_h = |label: &str, f: fn(&mut Inh)| {
            let mut x = base_h;
            f(&mut x);
            assert!(!is_zero_phase_scroll(&x, &base_c), "{label}");
        };
        reject_h("dx", |x| x.dx = -1.0);
        reject_h("dy", |x| x.dy = -1.0);
        reject_h("rigid_x", |x| x.rigid[0] = 1.0);
        reject_h("rigid_y", |x| x.rigid[1] = -0.5);
        reject_h("dy_nan", |x| x.dy = f32::NAN);

        let reject_c = |label: &str, f: fn(&mut InhCold)| {
            let mut c = base_c;
            f(&mut c);
            assert!(!is_zero_phase_scroll(&base_h, &c), "{label}");
        };
        reject_c("scroll_dy_err", |c| c.scroll_dy_err = 1e-6);
        reject_c("scroll_rigid_err", |c| c.scroll_rigid_err = -1e-6);
        reject_c("snap_phase", |c| c.snap_phase = 0.25);
        reject_c("snap_phase_err", |c| c.snap_phase_err = 1e-6);
        reject_c("snap_phase_exact", |c| c.snap_phase_exact = 0.1);
        reject_c("snap_shift_int", |c| c.snap_shift_int = 1);
    }
}
