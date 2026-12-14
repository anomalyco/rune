//! Offscreen dirty-subtree fast-skip (including scroll-clipped overscan rows inside virtual and
//! settled growth lists) and offscreen layout-shift visibility helpers.

use super::*;

#[inline(always)]
pub(super) fn offscreen_node_rect_px(
    p: &rune_motion::Presented,
    n: &Node,
    dx: f32,
    dy: f32,
    row_h: f32,
    s: f32,
) -> ([f32; 4], [f32; 4]) {
    let mut rect_pt = p.rect.edges();
    rect_pt[0] += dx;
    rect_pt[2] += dx;
    rect_pt[1] += dy;
    rect_pt[3] += dy;
    if row_h >= 0.0 {
        rect_pt[3] = rect_pt[1] + row_h;
    }
    for (axis, target) in [n.local.w, n.local.h].into_iter().enumerate() {
        let target = grid(target, s);
        if ((rect_pt[axis + 2] - rect_pt[axis]) - target).abs() * s < 1.0 / 32.0 {
            rect_pt[axis + 2] = rect_pt[axis] + target;
        }
    }
    let r_exact = rect_pt.map(|v| grid(v, s) * s);
    (
        rect_pt,
        [
            r_exact[0],
            r_exact[1],
            r_exact[2].max(r_exact[0]),
            r_exact[3].max(r_exact[1]),
        ],
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn offscreen_still_hidden_x(
    rt: &RuntimeCore,
    i: usize,
    r: PaintRec,
    sr: shift::ShiftRec,
    vis_clip: [f32; 4],
    cur_vp: [f32; 4],
    vp_edges: u8,
    fade_changed: bool,
    ddx_px: f32,
) -> bool {
    if (sr.flags & shift::SHIFT_OFF) == 0
        || (fade_changed && (sr.flags & shift::INNER_CLIP) != 0)
        || r.inst[0] != r.inst[1]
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
    let y_out = b[3] < v[1] - 3.0 || b[1] > v[3] + 3.0;
    if !(y_out || b[2] + ddx_px < v[0] - 3.0 || b[0] + ddx_px > v[2] + 3.0) {
        return false;
    }
    y_out
        || !rt.tree.nodes[i..rt.paint.keep.end[i] as usize]
            .iter()
            .any(|n| {
                n.text_spec().is_some_and(|sp| {
                    !sp.cold.line_layouts.is_empty()
                        && (sp.cold.has_nowrap_line_layout() || sp.cold.has_negative_line_layout())
                })
            })
}

#[inline(always)]
fn inh_cold_allows_offscreen_skip(pcold: &InhCold) -> bool {
    pcold.first_fade == 1.0
        && pcold.fade == [0.0; 4]
        && pcold.paint_fade == [0.0; 4]
        && pcold.rounded.is_none()
        && pcold.outer.is_none()
        && pcold.anchor == [0.0; 2]
        && pcold.anchor_to == [0.0; 2]
        && !pcold.has_exact_anchor
        && pcold.blur == 0.0
        && pcold.brightness == 1.0
        && pcold.color_matrix.is_none()
        && !pcold.smart_invert_exempt
        && pcold.cover == [0.0; 2]
        && pcold.pressed == 0.0
        && pcold.press_to.is_none()
        && !pcold.group_hidden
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
        && pcold.snap_steady == [0.0; 2]
        && pcold.snap_contain == [0.0; 2]
        && pcold.clip_spill.is_none()
        && pcold.scroll_dy_err.is_finite()
        && pcold.scroll_rigid_err.is_finite()
        && pcold.snap_phase.is_finite()
        && pcold.snap_phase_err.is_finite()
        && pcold.snap_phase_exact.is_finite()
}

impl RuntimeCore {
    /// Fast-skips a dirty `SCAN_KEEP` subtree `i..end` strictly outside `intersect(vis_clip, vp)`
    /// by `> 2.0 px`, including scroll-clipped offscreen overscan rows inside virtual and settled
    /// growth lists while preserving exact `Inh`, `PaintRec`, and `ShiftRec` state.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime::paint) fn try_skip_offscreen_subtree(
        &mut self,
        i: usize,
        pinh: &Inh,
        pinh_clips: ([f32; 4], [f32; 4]),
        pcold_buf: Option<&InhCold>,
        parent_cold: u32,
        parent_clip_id: u16,
        vp: [f32; 4],
        s: f32,
        tree_order: bool,
    ) -> Option<usize> {
        let (k, n_nodes, pcold) = (
            &self.paint.keep,
            self.tree.nodes.len(),
            self.paint.inh_cold_of(pinh),
        );
        let has_virtual_or_growth = !self.commit.virtuals.is_empty()
            || !self.paint.row_dy.is_empty()
            || !self.paint.row_h.is_empty()
            || !self.paint.row_mask.is_empty();
        if tree_order
            || !k.recording
            || !k.on
            || k.in_lifted
            || !k.recs[i].keep
            || self.paint.is_snapshot()
            || self.paint.is_capturing_retained()
            || self.tree.has_sticky
            || self.tree.has_dissolve
            || self.tree.has_cache
            || self.tree.has_versioned_shapes()
            || k.cycles.has_open_cycle()
            || !self.motion.loops_is_empty()
            || (has_virtual_or_growth && !pcold.in_scroll)
            || !self.scene.exiting().is_empty()
            || self.host.system_invert_colors
            || !self.paint.self_origin_delta.is_empty()
            || !self.paint.offset_snap_now.is_empty()
            || self.paint.paint_rank.is_some()
            || pcold_buf.is_some()
            || parent_clip_id == inh::CLIP_OVERFLOW
            || pinh.flags != 0
            || pinh.turn != 0
            || pinh.mark != 0
            || pinh.scale != 1.0
            || pinh.scale_motion != ScaleMotion::Still
            || pinh.opacity != 1.0
            || pinh.paint_opacity != 1.0
            || pinh.hit_opacity != 1.0
            || pinh.group != 0.0
            || pinh.cold != parent_cold
            || pinh.clip_id != parent_clip_id
            || pinh_clips.0.map(f32::to_bits) != pinh_clips.1.map(f32::to_bits)
            || !inh_cold_allows_offscreen_skip(pcold)
        {
            return None;
        }
        #[cfg(debug_assertions)]
        if k.verify.get(i).is_some_and(|&o| o != NONE)
            || (k.verify_span.0..k.verify_span.1).contains(&i)
        {
            return None;
        }
        let end = k.end.get(i).copied().unwrap_or(0) as usize;
        if end <= i || end > n_nodes {
            return None;
        }
        let (in_scroll, vis_clip) = (pcold.in_scroll, pinh_clips.1);
        let (store, nodes, scan_flags, len) =
            (self.scene.store(), &self.tree.nodes, &k.scan_flags, end - i);
        let eff_clip = [
            vis_clip[0].max(vp[0]),
            vis_clip[1].max(vp[1]),
            vis_clip[2].min(vp[2]),
            vis_clip[3].min(vp[3]),
        ];
        let (has_active, mut cached) = (store.active_len() > 0, [[[0.0f32; 4]; 2]; 16]);
        for d in 0..len {
            let (j, n) = (i + d, &nodes[i + d]);
            let row_h = self.paint.row_h_at(j);
            if (scan_flags[j] & SCAN_KEEP) == 0
                || n.hidden()
                || n.collapsing()
                || n.elided.is_some()
                || n.growth.is_some()
                || n.virtual_list()
                || !n.in_flow()
                || n.above.is_some()
                || n.sticky.is_some()
                || n.group_fade()
                || n.vis_flags.no_pixel_snap()
                || n.vis_flags.hover_group()
                || n.vis_flags.blend() != crate::render::Blend::SourceOver
                || !n.vis.cold.is_empty()
                || n.vis.tracks_hover_paint()
                || n.handlers
                    .get()
                    .is_some_and(|h| h.press_scale.is_some() || h.press_offset.is_some())
                || n.cold
                    .get()
                    .and_then(|c| c.rare.get())
                    .is_some_and(|r| r.retired_size_frac != 0 || r.portal.is_some())
                || crate::runtime::commit::inline::is_elided_inline_child(nodes, j)
                || n.text_spec().is_some_and(|sp| {
                    sp.paint_bleed_pt() != 0.0 || !sp.cold.line_layouts.is_empty()
                })
                || self.paint.row_dy_at(j) != 0.0
                || self.paint.row_dy_exact_at(j) != 0.0
                || self.paint.row_phase_pt_at(j) != 0.0
                || self.paint.row_mask_at(j) >= 0.0
                || self.virtual_child_sub_err(j) != 0.0
                || self.virtual_growth_origin(j) != 0.0
            {
                return None;
            }
            let p = self.scene.presented(n.id)?;
            if (row_h >= 0.0 && row_h.to_bits() != p.rect.h.to_bits())
                || p.opacity != 1.0
                || p.blur != 0.0
                || !p.mask.is_none()
                || p.transform.rotate != 0.0
                || p.transform.scale.x != 1.0
                || p.phase != rune_motion::Phase::Present
                || store
                    .get(n.id, prop::OFFSET)
                    .is_some_and(|o| o.x != 0.0 || o.y != 0.0)
                || store
                    .get(n.id, P_BRIGHTNESS)
                    .is_some_and(|b| (b - 1.0).abs() > 1e-6)
                || store
                    .get(n.id, P_ROTATE_X)
                    .is_some_and(|v| v.is_finite() && v != 0.0)
                || store
                    .get(n.id, P_ROTATE_Y)
                    .is_some_and(|v| v.is_finite() && v != 0.0)
                || (has_active
                    && (store.is_animating(n.id, prop::PRESENCE)
                        || store.is_animating(n.id, prop::SCALE)
                        || store.is_animating(n.id, prop::OFFSET)))
            {
                return None;
            }
            let (rect_pt, sr) = offscreen_node_rect_px(&p, n, pinh.dx, pinh.dy, row_h, s);
            if !sr.iter().all(|v| v.is_finite())
                || !(sr[2] < eff_clip[0] - 2.0
                    || sr[0] > eff_clip[2] + 2.0
                    || sr[3] < eff_clip[1] - 2.0
                    || sr[1] > eff_clip[3] + 2.0)
            {
                return None;
            }
            if d < cached.len() {
                cached[d] = [rect_pt, sr];
            }
        }
        let (inst_pos, inh_i, inh_base_i, origin) = (
            self.instances.len() as u32,
            self.paint.keep.recs[i].inh,
            self.paint.keep.shift[i].inh_base,
            [pinh.dx, pinh.dy, pinh.rigid[0], pinh.rigid[1]],
        );
        self.paint.keep.open.pop();
        self.paint.keep.open_starts.pop();
        for d in 0..len {
            let (j, n) = (i + d, &self.tree.nodes[i + d]);
            let (rect_pt, sr) = if d < cached.len() {
                (cached[d][0], cached[d][1])
            } else {
                let row_h = self.paint.row_h_at(j);
                offscreen_node_rect_px(
                    &self.scene.presented(n.id).unwrap(),
                    n,
                    pinh.dx,
                    pinh.dy,
                    row_h,
                    s,
                )
            };
            self.paint.drawn[j] = [
                sr[0] / s,
                sr[1] / s,
                (sr[2] - sr[0]) / s,
                (sr[3] - sr[1]) / s,
            ];
            self.paint.inh_scratch[j] = *pinh;
            self.paint.set_drawn_scale(j, 1.0, n_nodes);
            self.paint.seen.set(j, false);
            let cull = [sr[0] - 2.0, sr[1] - 2.0, sr[2] + 2.0, sr[3] + 2.0];
            let mut bounds = shift::union_bounds(cull, rect_pt.map(|v| v * s));
            if in_scroll {
                bounds[1] -= 1.0;
                bounds[3] += 1.0;
            }
            let has_tf = n
                .text()
                .is_some_and(|t| t.truncate_fade || t.cold.live.is_some());
            let waiting = n.deferred_offscreen()
                || matches!(n.text_layout(), Some(TextLayout::Paragraphs(p)) if p.waiting());
            let flags = shift::SHIFT_OFF
                | if !waiting { shift::SHIFT_VIS } else { 0 }
                | if has_tf || n.text().is_some_and(|t| t.truncate) {
                    shift::INNER_CLIP
                } else {
                    0
                }
                | if has_tf { shift::HAS_TEXT_FADE } else { 0 };
            let lv = !waiting
                && n.vis.cutouts.is_empty()
                && n.vis.clip.is_none_or(|f| f == [0.0; 4])
                && n.vis.grid.is_none()
                && n.vis.clip_radius.is_none()
                && n.vis.clip_corners.is_none()
                && !n.cold.get().is_some_and(|c| c.help_open)
                && !self.scene.store().is_node_animating(n.id)
                && !(n.vis.tracks_press() && self.scene.get(n.id, P_PRESS).unwrap_or(0.0) != 0.0);
            let k = &mut self.paint.keep;
            k.recs[j] = PaintRec {
                id: n.id,
                own: k.own_at[j],
                inh: inh_i,
                epoch: n.epoch,
                up: n.parent().map_or(0, |pr| (j - pr) as u32),
                end: k.end[j],
                inst: [inst_pos, inst_pos],
                glyphs: 0,
                extra_base: NONE,
                range_mask: 0,
                flags: REC_FLAG_FITS | if lv { REC_FLAG_LAYOUT_VIS } else { 0 },
                keep: true,
                capture_slot: 0,
            };
            k.shift[j] = shift::ShiftRec {
                inh_base: inh_base_i,
                origin,
                bounds,
                cull,
                flags,
                contain: 0,
            };
        }
        let k = &mut self.paint.keep;
        for j in (i + 1..end).rev() {
            if let Some(p) = self.tree.nodes[j].parent() {
                fold_child_rec(&self.tree.nodes, k, j, p);
            }
        }
        if let Some(p) = self.tree.nodes[i].parent() {
            fold_child_rec(&self.tree.nodes, k, i, p);
        }
        k.hi = k.hi.max(end);
        Some(len)
    }
}
