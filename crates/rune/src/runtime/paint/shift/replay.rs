//! Replay a kept subtree's instances, drawn rects, inherited state, and sticky frames at a new scroll offset.

use super::*;
use crate::runtime::paint::retained::keep::copy_prev_slices;

#[inline(always)]
fn intern_inh_cold(nodes: &[Node], inh_scratch: &[Inh], inh_cold: &mut Vec<InhCold>, idx: usize, val: InhCold) -> u32 {
    if val == InhCold::DEFAULT {
        return 0;
    }
    let parent_cold = nodes[idx].parent().map_or(0, |p| inh_scratch[p].cold);
    if parent_cold != 0 && inh_cold.get(parent_cold as usize - 1) == Some(&val) {
        return parent_cold;
    }
    let start = inh_cold.len().saturating_sub(8);
    if let Some(off) = inh_cold[start..].iter().rposition(|c| *c == val) {
        return (start + off) as u32 + 1;
    }
    let next_idx = inh_cold.len() as u32 + 1;
    inh_cold.push(val);
    next_idx
}

#[inline(always)]
pub(in crate::runtime::paint::keep) fn remap_kept_inh_cold_one(
    nodes: &[Node],
    inh_scratch: &[Inh],
    inh_cold: &mut Vec<InhCold>,
    k: &PaintKeep,
    (i, o, idx): (usize, usize, usize),
    old: u32,
    last: &mut (u32, u32),
) -> u32 {
    if old == last.0 {
        last.1
    } else if let Some(p) = nodes[idx].parent()
        && p >= i
        && k.inh[o + (p - i)].cold == old
    {
        inh_scratch[p].cold
    } else {
        let val = k.inh_cold[old as usize - 1];
        let mapped = intern_inh_cold(nodes, inh_scratch, inh_cold, idx, val);
        *last = (old, mapped);
        mapped
    }
}

#[inline(always)]
pub(in crate::runtime::paint) fn resolve_shift_origin(table: &[[f32; 4]], id: u32) -> [f32; 4] {
    match id.checked_sub(1).and_then(|k| table.get(k as usize)) { Some(&o) => o, None => [0.0; 4] }
}

#[inline]
pub(in crate::runtime::paint) fn intern_shift_origin(table: &mut Vec<[f32; 4]>, origin: [f32; 4]) -> u32 {
    let bits = origin.map(f32::to_bits);
    if bits == [0; 4] { return 0; }
    let start = table.len().saturating_sub(16);
    if let Some(off) = table[start..].iter().rposition(|o| o.map(f32::to_bits) == bits) {
        return (start + off) as u32 + 1;
    }
    table.push(origin);
    table.len() as u32
}

/// Copies a kept subtree's emitted instances, marks, hits, atlas pages, held images, and glyph
/// count from the previous frame, applying `plan`'s translation when scroll-shifting.
pub(in crate::runtime::paint::keep) fn copy_kept_visible(rt: &mut RuntimeCore, r: PaintRec, b: KeepBases, glyph_count: &mut usize, plan: Option<&ShiftPlan>) {
    copy_prev_slices(rt, r, b[0], b[1], plan.map(|p| [p.ddx, p.ddy]));
    if let Some(plan) = plan {
        layers::shift_instances(&mut rt.instances[b[0]..], plan);
        if plan.edge_clipped {
            for q in &mut rt.instances[b[0]..] {
                q.clip = intersect(q.clip, plan.outer_paint_clip);
            }
        }
    }
    let k = &mut rt.paint.keep;
    let r_pages = r.pages(&k.prev_rec_extras);
    if r_pages[1] > r_pages[0] {
        let pages = r_pages[0] as usize..r_pages[1] as usize;
        k.pages.extend_from_slice(&k.prev_pages[pages.clone()]);
        for &(page, texels) in &k.prev_pages[pages] { rt.text.touch_quad(page, texels); }
    }
    let r_imgs = r.images(&k.prev_rec_extras);
    if r_imgs[1] > r_imgs[0] {
        k.images.extend_from_slice(&k.prev_images[r_imgs[0] as usize..r_imgs[1] as usize]);
    }
    *glyph_count += r.glyphs(&k.prev_rec_extras) as usize;
}

/// Computes `(inh_full, inh_base)` for a shifted descendant `idx` (`d > 0`) from its
/// already-shifted parent state `cpinh` and `cp_cold`.
///
/// Reuses `recorded_base` without copying `InhCold`, comparing against `InhCold::DEFAULT`, or
/// rehashing its ~60 fields whenever nothing hashed into `inh_base` changed across the shift
/// (no sticky band, `snap_layer == 0`, no moved inner rounded mask, and no non-uniform
/// compensated scroll residual update).
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn shifted_child_inh_keys(
    nodes: &[Node],
    has_sticky: bool,
    sticky_frame: &inh::StickyFrameTable,
    pixel_snap: &pixel_snap::Glides,
    inh_mods: &[inh::InhMod],
    inh_clips: &[([f32; 4], [f32; 4])],
    inh_cold: &[InhCold],
    idx: usize,
    cpinh: &Inh,
    cp_cold: &InhCold,
    recorded_base: u64,
    base_kept: bool,
) -> (u64, u64) {
    let cp_clips = inh::resolve_inh_clips(cpinh, inh_clips, inh_cold);
    let cp_mod = inh::resolve_inh_mod(cpinh, inh_mods);
    if base_kept {
        let full = inh_key_from_base(
            recorded_base,
            [cpinh.dx, cpinh.dy, cpinh.rigid[0], cpinh.rigid[1]],
            [cp_cold.scroll_dy_err, cp_cold.scroll_rigid_err],
            [cp_cold.snap_steady[0], cp_cold.snap_contain[0], 0.0, 0.0],
            cp_cold.group_rect,
            cp_clips.0,
            cp_clips.1,
            cp_cold.fade_origin,
            cp_cold.paint_fade_origin,
        );
        #[cfg(debug_assertions)]
        {
            let mut cold = *cp_cold;
            cold.first_fade = 1.0;
            let is_default_cold = cold == InhCold::DEFAULT;
            debug_assert_eq!(
                (full, recorded_base),
                inh_keys_for(nodes, has_sticky, sticky_frame, pixel_snap, idx, cpinh, cp_mod, cp_clips, &cold, is_default_cold),
                "paint shift: node {idx} kept inh_base diverged from inh_keys_for",
            );
        }
        (full, recorded_base)
    } else {
        let mut cold = *cp_cold;
        cold.first_fade = 1.0;
        let is_default_cold = cold == InhCold::DEFAULT;
        inh_keys_for(nodes, has_sticky, sticky_frame, pixel_snap, idx, cpinh, cp_mod, cp_clips, &cold, is_default_cold)
    }
}

/// Executes a scroll-translated subtree copy from `o..o+len` into `i..end`.
pub(in crate::runtime::paint::keep) fn copy_shifted(rt: &mut RuntimeCore, i: usize, o: usize, end: usize, plan: ShiftPlan, glyph_count: &mut usize) {
    let s = rt.env.scale;
    let pow2 = is_pow2_scale(s);
    let len = end - i;
    let (r, bases) = rt.begin_kept_copy(o);
    if plan.mode == ShiftMode::Visible {
        copy_kept_visible(rt, r, bases, glyph_count, Some(&plan));
        if (plan.flags & HAS_OUTLINE_GLYPH) != 0 {
            for j in i..end {
                if rt.tree.nodes[j].text().is_some() {
                    rt.text.keep_outline_moving(rt.tree.nodes[j].id.0);
                }
            }
            rt.paint.keep.has_outlines = true;
        }
    }

    rt.paint.copy_kept_drawn_scale(i, o, len);
    rt.paint.copy_kept_seen(i, o, len);
    let k = &rt.paint.keep;

    let has_clip = (plan.flags & INNER_CLIP) != 0;
    let has_layer = (plan.flags & HAS_LAYER) != 0;
    let has_round = (plan.flags & INNER_ROUND) != 0;
    let shift_round = has_round && plan.mode == ShiftMode::Visible;
    let has_hover = (plan.flags & INNER_HOVER) != 0;
    let has_self_contain = (plan.contain & contain::CONTAIN_SELF) != 0;
    let has_sticky = rt.tree.has_sticky;
    let has_mods = !k.inh_mods.is_empty();
    let (mut last_cold, mut last_clip, mut last_mod, mut last_sticky, mut layer_end, mut round_end, mut self_contain_end) = ((0u32, 0u32), (0u16, 0u16), (0u32, 0u32), (0u16, 0u16), 0usize, 0usize, 0usize);
    for d in 0..len {
        if has_layer && (k.prev_shift[o + d].flags & SELF_LAYER) != 0 {
            layer_end = layer_end.max((k.prev[o + d].end as usize).saturating_sub(o));
        }
        if shift_round {
            let nv = &rt.tree.nodes[i + d].vis;
            if nv.clip_radius.is_some() || nv.clip_corners.is_some() {
                round_end = round_end.max((k.prev[o + d].end as usize).saturating_sub(o));
            }
        }
        if has_self_contain
            && rt.tree.nodes[i + d].vis.cold.get().and_then(|vc| vc.paint_contain)
                == Some(crate::el::PaintContain::SelfOrigin)
        {
            self_contain_end = self_contain_end.max((k.prev[o + d].end as usize).saturating_sub(o));
        }
        let idx = i + d;
        let old_idx = o + d;
        let old_h = k.inh[old_idx];
        let mut h = old_h;
        let old_cold = h.cold;
        if has_mods && h.mod_id != 0 {
            let old_m = h.mod_id;
            h.mod_id = if old_m == last_mod.0 {
                last_mod.1
            } else {
                let pm = rt.tree.nodes[idx].parent().map_or(0, |pr| rt.paint.inh_scratch[pr].mod_id);
                let m = inh::store_inh_mod_in(&mut rt.paint.inh_mods, pm, k.inh_mods[old_m as usize - 1]);
                last_mod = (old_m, m);
                m
            };
        }
        h.dx = shift_offset(h.dx, plan.ddx, s, pow2);
        h.rigid[0] = shift_offset(h.rigid[0], plan.ddx, s, pow2);
        let cold_opt = if plan.has_scroll_err {
            let mut cold = if old_cold == 0 { InhCold::DEFAULT } else { k.inh_cold[old_cold as usize - 1] };
            shift_scroll_y(&mut h, &mut cold.scroll_dy_err, &mut cold.scroll_rigid_err, &plan, s, pow2);
            Some(cold)
        } else {
            h.dy = shift_offset(h.dy, plan.ddy, s, pow2);
            h.rigid[1] = shift_offset(h.rigid[1], plan.ddy, s, pow2);
            None
        };
        let row_h = if h.snap_off() || plan.recompute_drawn_y { rt.paint.row_h_at(idx) } else { -1.0 };
        let new_drawn = shift_drawn(k.drawn[old_idx], &h, &plan, s, pow2, (&rt.scene, &rt.tree.nodes[idx], row_h));
        rt.paint.drawn[idx] = new_drawn;
        let shift_contain_x = plan.ddx != 0.0 && (plan.contain_x_shifted || d < self_contain_end);
        let shift_node_round = shift_round && d < round_end;
        if has_hover || shift_node_round || plan.group_rect_moved || plan.fade_origin_changed || shift_contain_x || cold_opt.is_some() {
            let mut cold = cold_opt.unwrap_or_else(|| {
                if old_cold == 0 { InhCold::DEFAULT } else { k.inh_cold[old_cold as usize - 1] }
            });
            let n = &rt.tree.nodes[idx];
            if has_hover || plan.group_rect_moved {
                if n.vis.tracks_hover_paint() || n.vis_flags.hover_group() {
                    cold.group_rect = shift_hit(cold.group_rect, &plan);
                } else if d == 0 {
                    cold.group_rect = plan.outer_group_rect;
                } else {
                    let p_cold = rt.paint.inh_scratch[n.parent().unwrap()].cold;
                    cold.group_rect = if p_cold == 0 { inh::DEFAULT_GROUP_RECT } else { rt.paint.inh_cold[p_cold as usize - 1].group_rect };
                }
            }
            if plan.fade_origin_changed {
                cold.fade_origin = plan.outer_fade_origin;
                cold.paint_fade_origin = plan.outer_paint_fade_origin;
            }
            if shift_contain_x {
                cold.snap_steady[0] = shift_offset(cold.snap_steady[0], plan.ddx, s, pow2);
                cold.snap_contain[0] = shift_offset(cold.snap_contain[0], plan.ddx, s, pow2);
            }
            if shift_node_round {
                layers::shift_rounded_mask(&mut cold.rounded, plan.shift_x, plan.shift_y);
            }
            h.cold = if cold == InhCold::DEFAULT {
                0
            } else {
                intern_inh_cold(&rt.tree.nodes, &rt.paint.inh_scratch, &mut rt.paint.inh_cold, idx, cold)
            };
        } else if old_cold != 0 {
            h.cold = remap_kept_inh_cold_one(
                &rt.tree.nodes, &rt.paint.inh_scratch, &mut rt.paint.inh_cold, k, (i, o, idx), old_cold, &mut last_cold,
            );
        }
        let parent_cid = rt.tree.nodes[idx].parent().map_or(inh::CLIP_DEFAULT, |pr| rt.paint.inh_scratch[pr].clip_id);
        if has_clip || has_layer || plan.clip_changed {
            let (cur_c, cur_pc) = if plan.mode == ShiftMode::Visible {
                let (mut c, mut pc) = k.prev_inh_clips_of(&old_h);
                layers::patch_visible_inh_clips(&mut c, &mut pc, &plan, has_clip, d < layer_end);
                (c, pc)
            } else {
                let n = &rt.tree.nodes[idx];
                let (lc, mut pc) = if d == 0 {
                    (plan.outer_clip, plan.outer_paint_clip)
                } else {
                    inh::resolve_inh_clips(&rt.paint.inh_scratch[n.parent().unwrap()], &rt.paint.inh_clips, &rt.paint.inh_cold)
                };
                let axes = if n.vis.clip_radius.is_some() || n.vis.clip_corners.is_some() { Some(crate::el::ClipAxes::Both) } else { n.clip_axes() };
                if let Some(axes) = axes {
                    let nr = [new_drawn[0] * s, new_drawn[1] * s, (new_drawn[0] + new_drawn[2]) * s, (new_drawn[1] + new_drawn[3]) * s];
                    pc = axes.intersect(pc, nr);
                }
                (intersect(lc, pc), pc)
            };
            let has_spill = h.cold != 0 && rt.paint.inh_cold[h.cold as usize - 1].clip_spill.is_some();
            if !has_spill && let Some(cid) = inh::store_inh_clips_inline(&mut rt.paint.inh_clips, parent_cid, cur_c, cur_pc) {
                h.clip_id = cid;
            } else {
                let mut cur_cold = if h.cold == 0 { InhCold::DEFAULT } else { rt.paint.inh_cold[h.cold as usize - 1] };
                let cid = inh::store_inh_clips_into(&mut rt.paint.inh_clips, parent_cid, cur_c, cur_pc, &mut cur_cold);
                h.clip_id = cid;
                if has_spill || cid == inh::CLIP_OVERFLOW {
                    h.cold = intern_inh_cold(&rt.tree.nodes, &rt.paint.inh_scratch, &mut rt.paint.inh_cold, idx, cur_cold);
                }
            }
        } else if old_h.clip_id != inh::CLIP_DEFAULT && old_h.clip_id != inh::CLIP_OVERFLOW {
            if old_h.clip_id == last_clip.0 {
                h.clip_id = last_clip.1;
            } else {
                let (c, pc) = k.inh_clips[(old_h.clip_id - 1) as usize];
                if let Some(cid) = inh::store_inh_clips_inline(&mut rt.paint.inh_clips, parent_cid, c, pc) {
                    h.clip_id = cid;
                    last_clip = (old_h.clip_id, cid);
                } else {
                    let mut cur_cold = if h.cold == 0 { InhCold::DEFAULT } else { rt.paint.inh_cold[h.cold as usize - 1] };
                    let cid = inh::store_inh_clips_into(&mut rt.paint.inh_clips, parent_cid, c, pc, &mut cur_cold);
                    h.clip_id = cid;
                    h.cold = intern_inh_cold(&rt.tree.nodes, &rt.paint.inh_scratch, &mut rt.paint.inh_cold, idx, cur_cold);
                }
            }
        }
        rt.paint.inh_scratch[idx] = h;

        if has_sticky {
            rt.scroll.sticky_frame.copy_shifted_one(
                idx,
                old_idx,
                &k.sticky_frame,
                plan.ddx,
                plan.ddy,
                &mut last_sticky,
            );
        }
    }
    if plan.mode == ShiftMode::Visible && plan.recompute_drawn_y {
        recompute_shifted_hit_y(rt, i, bases, &plan, s);
    }

    let root_up = rt.tree.nodes[i].parent().map_or(0, |pr| (i - pr) as u32);
    let k = &mut rt.paint.keep;
    let root_starts = r.extra_starts(&k.prev_rec_extras);
    let deltas = reclip::RebaseDeltas::new(r.inst_start, root_starts, bases, o, i);
    for d in 0..len {
        let idx = i + d;
        let p = k.prev[o + d];
        let mut ps = k.prev_shift[o + d];
        let prev_origin = resolve_shift_origin(&k.prev_shift_origins, ps.origin_id);
        ps.bounds = [ps.bounds[0] + plan.ddx_px, ps.bounds[1] + plan.ddy_px, ps.bounds[2] + plan.ddx_px, ps.bounds[3] + plan.ddy_px];
        ps.cull = [ps.cull[0] + plan.ddx_px, ps.cull[1] + plan.ddy_px, ps.cull[2] + plan.ddx_px, ps.cull[3] + plan.ddy_px];
        let (new_origin, new_inh) = if d == 0 {
            let o_new = [
                shift_offset(prev_origin[0], plan.ddx, s, pow2),
                if plan.has_scroll_err { plan.new_dy } else { shift_offset(prev_origin[1], plan.ddy, s, pow2) },
                shift_offset(prev_origin[2], plan.ddx, s, pow2),
                if plan.has_scroll_err { plan.new_rigid_y } else { shift_offset(prev_origin[3], plan.ddy, s, pow2) },
            ];
            ps.inh_base = plan.inh_base;
            (o_new, plan.inh_full)
        } else if !plan.has_scroll_err {
            let o_new = [
                shift_offset(prev_origin[0], plan.ddx, s, pow2),
                shift_offset(prev_origin[1], plan.ddy, s, pow2),
                shift_offset(prev_origin[2], plan.ddx, s, pow2),
                shift_offset(prev_origin[3], plan.ddy, s, pow2),
            ];
            let key = if !has_clip && !has_layer && !has_hover && !has_round && !plan.group_rect_moved && !plan.fade_origin_changed && plan.contain == 0 && !plan.contain_x_shifted && plan.snap_layer == 0 {
                let parent_idx = rt.tree.nodes[idx].parent().unwrap();
                let cp_cold = rt.paint.inh_scratch[parent_idx].cold;
                let cp_err = if cp_cold == 0 {
                    [0.0; 2]
                } else {
                    let c = &rt.paint.inh_cold[cp_cold as usize - 1];
                    [c.scroll_dy_err, c.scroll_rigid_err]
                };
                inh_key_from_base(ps.inh_base, o_new, cp_err, [plan.outer_snap_steady_x, plan.outer_snap_contain_x, 0.0, 0.0], plan.outer_group_rect, plan.outer_clip, plan.outer_paint_clip, plan.outer_fade_origin, plan.outer_paint_fade_origin)
            } else {
                let parent_idx = rt.tree.nodes[idx].parent().unwrap();
                let mut cpinh = rt.paint.inh_scratch[parent_idx];
                let cp_cold = if cpinh.cold == 0 { &InhCold::DEFAULT } else { &rt.paint.inh_cold[cpinh.cold as usize - 1] };
                let origin = crate::runtime::motion::growth_rows::virtual_growth_origin_in(&rt.tree.nodes, &rt.motion, &rt.commit.virtuals, idx);
                let row_dy = (f64::from(rt.paint.row_dy.get(idx).copied().unwrap_or(0.0)) + origin) as f32;
                cpinh.dy += row_dy;
                cpinh.grow_rigid(row_dy);
                let round_moved = shift_round && cp_cold.rounded.is_some() && (plan.shift_x != 0.0 || plan.shift_y != 0.0);
                let base_kept = !has_sticky && cp_cold.snap_layer == 0 && !round_moved;
                let (full, base) = shifted_child_inh_keys(
                    &rt.tree.nodes, has_sticky, &rt.scroll.sticky_frame, &rt.paint.pixel_snap,
                    &rt.paint.inh_mods, &rt.paint.inh_clips, &rt.paint.inh_cold, idx, &cpinh, cp_cold, ps.inh_base, base_kept,
                );
                ps.inh_base = base;
                full
            };
            (o_new, key)
        } else {
            let parent_idx = rt.tree.nodes[idx].parent().unwrap();
            let mut cpinh = rt.paint.inh_scratch[parent_idx];
            let rdy = rt.paint.row_dy.get(idx).copied().unwrap_or(0.0);
            if rdy == 0.0
                && !has_clip
                && !has_layer
                && !has_hover
                && !has_round
                && !plan.group_rect_moved
                && !plan.fade_origin_changed
                && plan.contain == 0
                && !plan.contain_x_shifted
                && plan.snap_layer == 0
                && f32_same(cpinh.dy, plan.new_dy)
                && f32_same(cpinh.rigid[1], plan.new_rigid_y)
            {
                let cp_err = if cpinh.cold == 0 {
                    [0.0; 2]
                } else {
                    let c = &rt.paint.inh_cold[cpinh.cold as usize - 1];
                    [c.scroll_dy_err, c.scroll_rigid_err]
                };
                let o_new = [cpinh.dx, cpinh.dy, cpinh.rigid[0], cpinh.rigid[1]];
                (o_new, inh_key_from_base(ps.inh_base, o_new, cp_err, [plan.outer_snap_steady_x, plan.outer_snap_contain_x, 0.0, 0.0], plan.outer_group_rect, plan.outer_clip, plan.outer_paint_clip, plan.outer_fade_origin, plan.outer_paint_fade_origin))
            } else {
                let cp_cold_ref = if cpinh.cold == 0 { &InhCold::DEFAULT } else { &rt.paint.inh_cold[cpinh.cold as usize - 1] };
                let round_moved = shift_round && cp_cold_ref.rounded.is_some() && (plan.shift_x != 0.0 || plan.shift_y != 0.0);
                let scroll_err_kept = rdy == 0.0
                    && f32_same(cpinh.dy, plan.new_dy)
                    && f32_same(cpinh.rigid[1], plan.new_rigid_y)
                    && f64_same(cp_cold_ref.scroll_dy_err, plan.new_scroll_dy_err)
                    && f64_same(cp_cold_ref.scroll_rigid_err, plan.new_scroll_rigid_err);
                let base_kept = !has_sticky && cp_cold_ref.snap_layer == 0 && !round_moved && scroll_err_kept;
                let (o_new, full, base) = if base_kept {
                    let o_new = [cpinh.dx, cpinh.dy, cpinh.rigid[0], cpinh.rigid[1]];
                    let (full, base) = shifted_child_inh_keys(
                        &rt.tree.nodes, has_sticky, &rt.scroll.sticky_frame, &rt.paint.pixel_snap,
                        &rt.paint.inh_mods, &rt.paint.inh_clips, &rt.paint.inh_cold, idx, &cpinh, cp_cold_ref, ps.inh_base, true,
                    );
                    (o_new, full, base)
                } else {
                    let mut cp_cold = *cp_cold_ref;
                    if rdy != 0.0 {
                        if cp_cold.in_scroll && (cp_cold.scroll_dy_err != 0.0 || cp_cold.scroll_rigid_err != 0.0 || grid(rdy, s) != rdy) {
                            inh::add_f32_err(&mut cpinh.dy, &mut cp_cold.scroll_dy_err, rdy);
                            inh::add_f32_err(&mut cpinh.rigid[1], &mut cp_cold.scroll_rigid_err, rdy);
                        } else {
                            cpinh.dy += rdy;
                            cpinh.grow_rigid(rdy);
                        }
                    }
                    let o_new = [cpinh.dx, cpinh.dy, cpinh.rigid[0], cpinh.rigid[1]];
                    let (full, base) = shifted_child_inh_keys(
                        &rt.tree.nodes, has_sticky, &rt.scroll.sticky_frame, &rt.paint.pixel_snap,
                        &rt.paint.inh_mods, &rt.paint.inh_clips, &rt.paint.inh_cold, idx, &cpinh, &cp_cold, ps.inh_base, false,
                    );
                    (o_new, full, base)
                };
                ps.inh_base = base;
                (o_new, full)
            }
        };
        ps.origin_id = intern_shift_origin(&mut k.shift_origins, new_origin);
        k.shift[idx] = ps;
        k.recs[idx] = p.rebase_with_deltas(&deltas, &k.prev_rec_extras, &mut k.rec_extras, if d == 0 { root_up } else { p.up }, new_inh, false);
    }
    rt.finish_kept_copy(i, o, len, r.inst_start, bases[0], (plan.mode == ShiftMode::Visible).then_some([plan.ddx_px, plan.ddy_px]));
}

/// Recomputes vertical bounds of copied hit entries directly from `Scene` when
/// `plan.recompute_drawn_y` is active so chained fractional scroll shifts never drift.
fn recompute_shifted_hit_y(
    rt: &mut RuntimeCore,
    i: usize,
    bases: KeepBases,
    plan: &ShiftPlan,
    s: f32,
) {
    let (tree, paint, scene) = (&rt.tree, &rt.paint, &rt.scene);
    let has_scale_hover = tree.has_hover_scale || tree.has_group_scale;
    let node_y = |id: NodeId, for_hit: bool| -> Option<[f32; 2]> {
        let &idx = tree.node_index.get(&id)?;
        let n = &tree.nodes[idx];
        let h = paint.inh_scratch[idx];
        if paint.inh_cold_of(&h).group_hidden {
            return None;
        }
        if for_hit
            && (has_scale_hover
                || n.text().is_some_and(|t| !t.cold.links.is_empty())
                || n.handlers.get().is_some_and(|hd| hd.press_scale.is_some() || hd.press_offset.is_some()))
        {
            return None;
        }
        let [mut y0, mut y1] = presented_y_edges(scene, n, h.dy, paint.row_h_at(idx), h.snap_off(), s)?;
        if for_hit {
            y0 = (y0 * s) / s;
            y1 = (y1 * s) / s;
        }
        if let Some(p) = n.parent() {
            let c = if idx == i { plan.outer_clip } else { paint.inh_clip_of(&paint.inh_scratch[p]) };
            y0 = y0.max(c[1] / s);
            y1 = y1.min(c[3] / s);
        }
        Some([y0, y1])
    };
    for (id, rect) in &mut rt.hit.hits[bases[1]..] {
        if let Some([y0, y1]) = node_y(*id, true) {
            (rect[1], rect[3]) = (y0, y1);
        }
    }
    rt.hit.sync_recorded_packed_hit_rects_from(bases[1]);
    for (id, rect) in &mut rt.hit.wheel_hits[bases[2]..] {
        if let Some([y0, y1]) = node_y(*id, false) {
            (rect[1], rect[3]) = (y0, y1);
        }
    }
    for (id, rect, _, span) in &mut rt.hit.help_hits[bases[4]..] {
        if span.is_none()
            && let Some([y0, y1]) = node_y(*id, false)
        {
            (rect[1], rect[3]) = (y0, y1);
        }
    }
    for (id, rect, _) in &mut rt.hit.drop_hits[bases[5]..] {
        if let Some([y0, y1]) = node_y(*id, false) {
            (rect[1], rect[3]) = (y0, y1);
        }
    }
}

/// Advances a descendant's inherited vertical `(dy, scroll_dy_err)` and
/// `(rigid[1], scroll_rigid_err)` across a scroll shift, matching `build()` bit-for-bit.
#[inline(always)]
pub(in crate::runtime::paint::keep) fn shift_scroll_y(
    h: &mut Inh,
    scroll_dy_err: &mut f64,
    scroll_rigid_err: &mut f64,
    plan: &ShiftPlan,
    s: f32,
    pow2: bool,
) {
    if plan.has_scroll_err {
        if f32_same(h.dy, plan.old_dy) && f64_same(*scroll_dy_err, plan.old_scroll_dy_err) {
            h.dy = plan.new_dy;
            *scroll_dy_err = plan.new_scroll_dy_err;
        } else if plan.ddy64 != 0.0 {
            inh::add_f64_err(&mut h.dy, scroll_dy_err, plan.ddy64);
        }
        if f32_same(h.rigid[1], plan.old_rigid_y)
            && f64_same(*scroll_rigid_err, plan.old_scroll_rigid_err)
        {
            h.rigid[1] = plan.new_rigid_y;
            *scroll_rigid_err = plan.new_scroll_rigid_err;
        } else if plan.ddy64 != 0.0 {
            inh::add_f64_err(&mut h.rigid[1], scroll_rigid_err, plan.ddy64);
        }
    } else {
        h.dy = shift_offset(h.dy, plan.ddy, s, pow2);
        h.rigid[1] = shift_offset(h.rigid[1], plan.ddy, s, pow2);
    }
}

/// Computes a node's vertical edges `[y0, y1]` in points from `scene.presented` (or
/// `scene.exact_rect` when `snap_off`), matching `build.rs` for `drawn` and hit-rect Y updates.
#[inline(always)]
fn presented_y_edges(
    scene: &rune_motion::Scene,
    n: &Node,
    dy: f32,
    row_h: f32,
    snap_off: bool,
    s: f32,
) -> Option<[f32; 2]> {
    let rect = if snap_off {
        scene.exact_rect(n.id).or_else(|| scene.presented(n.id).map(|p| p.rect))?
    } else {
        scene.presented(n.id)?.rect
    };
    let mut raw_edges = rect.edges();
    raw_edges[1] += dy;
    raw_edges[3] += dy;
    if row_h >= 0.0 {
        raw_edges[3] = raw_edges[1] + row_h;
    }
    let size_frac = crate::runtime::paint::build::pose::size_frac(scene, n);
    if size_frac[1].is_some() {
        raw_edges = crate::runtime::paint::build::pose::apply_size_frac(raw_edges, n.vis.origin, size_frac);
    }
    if !snap_off {
        let target = grid(n.local.h * size_frac[1].unwrap_or(1.0), s);
        if ((raw_edges[3] - raw_edges[1]) - target).abs() * s < 1.0 / 32.0 {
            raw_edges[3] = raw_edges[1] + target;
        }
    }
    Some([raw_edges[1], raw_edges[3]])
}

#[inline(always)]
pub(in crate::runtime::paint::keep) fn shift_drawn(
    old: [f32; 4],
    h: &Inh,
    plan: &ShiftPlan,
    s: f32,
    pow2: bool,
    (scene, n, row_h): (&rune_motion::Scene, &Node, f32),
) -> [f32; 4] {
    if h.snap_off() {
        if let Some(exact) = scene.exact_rect(n.id) {
            let mut raw = exact.edges();
            raw[0] += h.dx;
            raw[2] += h.dx;
            raw[1] += h.dy;
            raw[3] += h.dy;
            if row_h >= 0.0 {
                raw[3] = raw[1] + row_h;
            }
            let r_exact = raw.map(|v| v * s);
            let screen_r = [r_exact[0], r_exact[1], r_exact[2].max(r_exact[0]), r_exact[3].max(r_exact[1])];
            return [
                screen_r[0] / s,
                screen_r[1] / s,
                (screen_r[2] - screen_r[0]) / s,
                (screen_r[3] - screen_r[1]) / s,
            ];
        }
        let nx = if plan.ddx == 0.0 { old[0] } else { old[0] + plan.ddx };
        let ny = if plan.ddy == 0.0 { old[1] } else { old[1] + plan.ddy };
        return [nx, ny, old[2], old[3]];
    }
    let nx = if plan.ddx == 0.0 { old[0] } else if pow2 { old[0] + plan.ddx } else { grid(old[0] + plan.ddx, s) };
    if plan.recompute_drawn_y
        && let Some([e1, e3]) = presented_y_edges(scene, n, h.dy, row_h, false, s)
    {
        let y0 = grid(e1, s) * s;
        let y1 = (grid(e3, s) * s).max(y0);
        return [nx, y0 / s, old[2], (y1 - y0) / s];
    }
    let ny = if plan.ddy == 0.0 { old[1] } else if pow2 { old[1] + plan.ddy } else { grid(old[1] + plan.ddy, s) };
    [nx, ny, old[2], old[3]]
}

#[inline(always)]
pub(in crate::runtime::paint::keep) fn shift_hit(rect: [f32; 4], plan: &ShiftPlan) -> [f32; 4] {
    [rect[0] + plan.ddx, rect[1] + plan.ddy, rect[2] + plan.ddx, rect[3] + plan.ddy]
}
