//! Cold-path `InhCold` mutation and slow child inheritance-key builders outlined from
//! `shift::replay::rebase_shifted_metadata`.

use rune_motion::snap::grid;

use crate::el::virtual_list::VirtualList;
use crate::runtime::HashMap;
use crate::runtime::motion::growth_rows::virtual_growth_origin_tree;
use crate::runtime::motion::tracks::MotionState;
use crate::runtime::paint::inh::{self, Inh, InhCold, InhMod, StickyFrameTable};
use crate::runtime::paint::keep::shift::{
    INNER_CLIP, ShiftPlan, f32_same, f64_same, inh_key_from_base, layers, shift_offset,
};
use crate::runtime::paint::pixel_snap;
use crate::runtime::types::TreeState;

use super::{intern_inh_cold_with_parent, plain, shift_hit, shift_scroll_y};

pub(super) struct ColdMut<'a> {
    pub(super) tree: &'a TreeState,
    pub(super) inh_scratch: &'a [Inh],
    pub(super) inh_cold: &'a mut Vec<InhCold>,
    pub(super) prev_inh: &'a [Inh],
    pub(super) prev_cold: &'a [InhCold],
    pub(super) plan: &'a ShiftPlan,
}

#[derive(Clone, Copy)]
pub(super) struct MutColdFlags {
    pub(super) is_sib_root: bool,
    pub(super) has_hover: bool,
    pub(super) shift_contain_x: bool,
    pub(super) shift_node_round: bool,
    pub(super) rigid_glide_changed: bool,
    pub(super) new_rigid: ([bool; 2], [f32; 2]),
    pub(super) new_anchors: Option<super::super::moving_inh::ScaleAnchors>,
    pub(super) s: f32,
    pub(super) pow2: bool,
}

pub(super) struct ChildKeyEnv<'a> {
    pub(super) tree: &'a TreeState,
    pub(super) sticky_frame: &'a StickyFrameTable,
    pub(super) pixel_snap: &'a pixel_snap::Glides,
    pub(super) inh_mods: &'a [InhMod],
    pub(super) inh_clips: &'a [([f32; 4], [f32; 4])],
    pub(super) inh_cold: &'a [InhCold],
    pub(super) inh_scratch: &'a [Inh],
    pub(super) row_dy: &'a [f32],
    pub(super) motion: &'a MotionState,
    pub(super) virtuals: &'a HashMap<String, VirtualList>,
    pub(super) plan: &'a ShiftPlan,
    pub(super) s: f32,
    pub(super) has_sticky: bool,
    pub(super) sticky_base_kept: bool,
    pub(super) shift_round: bool,
    pub(super) row_dy_empty: bool,
    pub(super) no_virtual_growth: bool,
    pub(super) fast_clean_child_key: bool,
}

#[cold]
#[inline(never)]
fn set_shifted_group_rect_slow(src: &InhCold, new_gr: [f32; 4], parent_cold: u32, inh_cold: &mut Vec<InhCold>) -> u32 {
    let mut cold = *src;
    cold.group_rect = new_gr;
    inh::store_inh_cold_in(inh_cold, parent_cold, &cold, true)
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn set_shifted_group_rect(old_cold: u32, new_gr: [f32; 4], parent_idx: Option<usize>, inh_scratch: &[Inh], inh_cold: &mut Vec<InhCold>, prev_cold: &[InhCold]) -> u32 {
    let (parent_cold, slot) = (parent_idx.map_or(0, |p| inh_scratch[p].cold), inh_cold.len());
    let src = if old_cold == 0 { &InhCold::DEFAULT } else { &prev_cold[old_cold as usize - 1] };
    let start = slot.saturating_sub(8);
    let ne = |r: [f32; 4]| r[1] != new_gr[1] || r != new_gr;
    if ne(InhCold::DEFAULT.group_rect) && (parent_cold == 0 || inh_cold.get(parent_cold as usize - 1).is_none_or(|p| ne(p.group_rect))) && inh_cold[start..].iter().all(|e| ne(e.group_rect)) {
        inh_cold.push(*src);
        inh_cold[slot].group_rect = new_gr;
        debug_assert!(inh_cold[slot] != InhCold::DEFAULT && (parent_cold == 0 || inh_cold.get(parent_cold as usize - 1).is_none_or(|p| *p != inh_cold[slot])) && inh_cold[start..slot].iter().all(|e| *e != inh_cold[slot]));
        return (slot + 1) as u32;
    }
    set_shifted_group_rect_slow(src, new_gr, parent_cold, inh_cold)
}

#[inline(always)]
fn apply_uniform_cold_fields(cold: &mut InhCold, plan: &ShiftPlan, rigid_glide_changed: bool, (new_rg, new_rc): ([bool; 2], [f32; 2]), new_anchors: Option<super::super::moving_inh::ScaleAnchors>) {
    if plan.fade_origin_changed {
        for e in 0..4 {
            if cold.fade[e] != 0.0 { cold.fade_origin[e] = plan.outer_fade_origin[e]; }
            if cold.paint_fade[e] != 0.0 { cold.paint_fade_origin[e] = plan.outer_paint_fade_origin[e]; }
        }
    }
    if plan.growth_bottom_changed { cold.growth_bottom = plan.outer_growth_bottom; }
    if rigid_glide_changed { (cold.rigid_gliding, cold.rigid_corr) = (new_rg, new_rc); }
    if plan.moving.rounded_changed {
        super::super::moving_inh::move_rounded_mask(&mut cold.rounded, plan.moving.old_rounded, plan.moving.outer_rounded, plan.shift_x, plan.shift_y);
    }
    if let Some(a) = new_anchors { a.apply_to(cold); }
}

fn mutate_shifted_cold(ctx: &mut ColdMut<'_>, h: &mut Inh, old_cold: u32, (idx, ps_flags): (usize, u16), parent_idx: Option<usize>, f: MutColdFlags) -> u32 {
    let mut cold = if old_cold == 0 { InhCold::DEFAULT } else { ctx.prev_cold[old_cold as usize - 1] };
    if ctx.plan.has_scroll_err {
        shift_scroll_y(h, &mut cold.scroll_dy_err, &mut cold.scroll_rigid_err, ctx.plan, f.s, f.pow2);
        if ctx.plan.snap_shift_int_delta != 0 { cold.snap_shift_int = cold.snap_shift_int.saturating_sub(ctx.plan.snap_shift_int_delta); }
    }
    if f.has_hover || ctx.plan.group_rect_moved {
        cold.group_rect = if plain::is_hover_owner(ctx.tree, idx, ps_flags) { shift_hit(cold.group_rect, ctx.plan) }
            else if f.is_sib_root { ctx.plan.outer_group_rect }
            else { let pc = ctx.inh_scratch[parent_idx.unwrap()].cold; if pc == 0 { inh::DEFAULT_GROUP_RECT } else { ctx.inh_cold[pc as usize - 1].group_rect } };
    }
    apply_uniform_cold_fields(&mut cold, ctx.plan, f.rigid_glide_changed, f.new_rigid, f.new_anchors);
    if f.shift_contain_x {
        cold.snap_steady[0] = shift_offset(cold.snap_steady[0], ctx.plan.ddx, f.s, f.pow2);
        cold.snap_contain[0] = shift_offset(cold.snap_contain[0], ctx.plan.ddx, f.s, f.pow2);
    }
    if f.shift_node_round { layers::shift_rounded_mask(&mut cold.rounded, ctx.plan.shift_x, ctx.plan.shift_y); }
    intern_inh_cold_with_parent(parent_idx, ctx.inh_scratch, ctx.inh_cold, &cold, true)
}

#[cfg(debug_assertions)]
#[inline(never)]
fn debug_assert_mut_cold_eq(ctx: &ColdMut<'_>, mapped: u32, old_cold: u32, (rg_chg, new_rigid): (bool, ([bool; 2], [f32; 2])), new_anchors: Option<super::super::moving_inh::ScaleAnchors>, gr: Option<[f32; 4]>) {
    let mut expected = if old_cold == 0 { InhCold::DEFAULT } else { ctx.prev_cold[old_cold as usize - 1] };
    if let Some(gr) = gr { expected.group_rect = gr; }
    apply_uniform_cold_fields(&mut expected, ctx.plan, rg_chg, new_rigid, new_anchors);
    let actual = if mapped == 0 { &InhCold::DEFAULT } else { &ctx.inh_cold[mapped as usize - 1] };
    debug_assert!(if gr.is_some() { actual.eq_sans_clip_spill(&expected) } else { *actual == expected }, "paint shift: mut-cold cache mismatch for old_cold={old_cold}");
}

#[cold]
#[inline(never)]
pub(super) fn apply_hover_only(ctx: ColdMut<'_>, h: &mut Inh, (old_cid, old_cold, ps_flags): (u16, u32, u16), idx: usize, parent_idx: Option<usize>, old_parent_idx: Option<usize>, is_sib_root: bool) -> bool {
    let is_owner = plain::is_hover_owner(ctx.tree, idx, ps_flags);
    if !is_owner && !is_sib_root && old_cid != inh::CLIP_OVERFLOW && let (Some(pr), Some(opr)) = (parent_idx, old_parent_idx)
        && ctx.prev_inh[opr].cold == old_cold && ctx.prev_inh[opr].clip_id != inh::CLIP_OVERFLOW && ctx.inh_scratch[pr].clip_id != inh::CLIP_OVERFLOW
    {
        h.cold = ctx.inh_scratch[pr].cold;
        return false;
    }
    let old_gr = if old_cold == 0 { inh::DEFAULT_GROUP_RECT } else { ctx.prev_cold[old_cold as usize - 1].group_rect };
    let new_gr = if is_owner { shift_hit(old_gr, ctx.plan) }
        else if is_sib_root { ctx.plan.outer_group_rect }
        else { let pc = ctx.inh_scratch[parent_idx.unwrap()].cold; if pc == 0 { inh::DEFAULT_GROUP_RECT } else { ctx.inh_cold[pc as usize - 1].group_rect } };
    if new_gr.map(f32::to_bits) == old_gr.map(f32::to_bits) { return old_cold != 0; }
    h.cold = set_shifted_group_rect(old_cold, new_gr, parent_idx, ctx.inh_scratch, ctx.inh_cold, ctx.prev_cold);
    false
}

#[cold]
#[inline(never)]
pub(super) fn apply_mut_cold(mut ctx: ColdMut<'_>, h: &mut Inh, (old_cid, old_cold, ps_flags): (u16, u32, u16), idx: usize, parent_idx: Option<usize>, old_parent_idx: Option<usize>, f: MutColdFlags, last_mut_cold: &mut (u32, u32)) {
    let mut_cold_uniform = !f.has_hover && !ctx.plan.group_rect_moved && !f.shift_contain_x && !f.shift_node_round && !ctx.plan.has_scroll_err;
    if mut_cold_uniform && old_cold == last_mut_cold.0 {
        h.cold = last_mut_cold.1;
        #[cfg(debug_assertions)] debug_assert_mut_cold_eq(&ctx, h.cold, old_cold, (f.rigid_glide_changed, f.new_rigid), f.new_anchors, None);
    } else if !mut_cold_uniform && !f.shift_contain_x && !f.shift_node_round && !ctx.plan.has_scroll_err && !f.is_sib_root
        && !plain::is_hover_owner(ctx.tree, idx, ps_flags) && old_cid != inh::CLIP_OVERFLOW && let (Some(pr), Some(opr)) = (parent_idx, old_parent_idx)
        && ctx.prev_inh[opr].cold == old_cold && ctx.prev_inh[opr].clip_id != inh::CLIP_OVERFLOW && ctx.inh_scratch[pr].clip_id != inh::CLIP_OVERFLOW
    {
        h.cold = ctx.inh_scratch[pr].cold;
        #[cfg(debug_assertions)] debug_assert_mut_cold_eq(&ctx, h.cold, old_cold, (f.rigid_glide_changed, f.new_rigid), f.new_anchors, Some(if h.cold == 0 { inh::DEFAULT_GROUP_RECT } else { ctx.inh_cold[h.cold as usize - 1].group_rect }));
    } else {
        let mapped = mutate_shifted_cold(&mut ctx, h, old_cold, (idx, ps_flags), parent_idx, f);
        h.cold = mapped;
        if mut_cold_uniform { *last_mut_cold = (old_cold, mapped); }
    }
}

#[cold]
#[inline(never)]
pub(super) fn child_key_no_err_slow(env: &ChildKeyEnv<'_>, idx: usize, pr: usize, inh_base: &mut u64, cache: &mut plain::ChildKeyCache) -> u64 {
    let mut cpinh = env.inh_scratch[pr];
    let row_dy = if env.row_dy_empty && env.no_virtual_growth {
        debug_assert_eq!(virtual_growth_origin_tree(env.tree, env.motion, env.virtuals, idx), 0.0);
        0.0
    } else {
        let rdy = if env.row_dy_empty { 0.0 } else { env.row_dy.get(idx).copied().unwrap_or(0.0) };
        let vgo = if env.no_virtual_growth { 0.0 } else { virtual_growth_origin_tree(env.tree, env.motion, env.virtuals, idx) };
        (f64::from(rdy) + vgo) as f32
    };
    cpinh.dy += row_dy;
    cpinh.grow_rigid(row_dy);
    let cp_origin_bits = [cpinh.dx, cpinh.dy, cpinh.rigid[0], cpinh.rigid[1]].map(f32::to_bits);
    if let Some(full) = cache.get(*inh_base, cp_origin_bits, cpinh.cold, cpinh.clip_id) {
        #[cfg(debug_assertions)] plain::debug_assert_child_key_eq(full, *inh_base, env.tree, env.has_sticky, env.sticky_frame, env.pixel_snap, env.inh_mods, env.inh_clips, env.inh_cold, idx, &cpinh);
        return full;
    }
    let cp_cold = if cpinh.cold == 0 { &InhCold::DEFAULT } else { &env.inh_cold[cpinh.cold as usize - 1] };
    let round_clip_rekey = env.plan.moving.rounded_changed && (env.plan.flags & INNER_CLIP) != 0;
    let base_kept = env.sticky_base_kept && cp_cold.snap_layer == 0 && !(env.shift_round && cp_cold.rounded.is_some()) && !round_clip_rekey;
    let (full, base) = plain::shifted_child_inh_keys(env.tree, env.has_sticky, env.sticky_frame, env.pixel_snap, env.inh_mods, env.inh_clips, env.inh_cold, idx, &cpinh, cp_cold, *inh_base, base_kept);
    *inh_base = base;
    if base_kept { cache.insert(base, cp_origin_bits, cpinh.cold, cpinh.clip_id, full); }
    full
}

#[cold]
#[inline(never)]
pub(super) fn child_key_scroll_err(env: &ChildKeyEnv<'_>, idx: usize, pr: usize, inh_base: &mut u64, cache: &mut plain::ChildKeyCache) -> ([f32; 4], u64) {
    let mut cpinh = env.inh_scratch[pr];
    let rdy = if env.row_dy_empty { 0.0 } else { env.row_dy.get(idx).copied().unwrap_or(0.0) };
    if rdy == 0.0 && env.fast_clean_child_key && f32_same(cpinh.dy, env.plan.new_dy) && f32_same(cpinh.rigid[1], env.plan.new_rigid_y) {
        let (cp_err, cp_si) = if cpinh.cold == 0 { ([0.0; 2], 0) } else { let c = &env.inh_cold[cpinh.cold as usize - 1]; ([c.scroll_dy_err, c.scroll_rigid_err], c.snap_shift_int) };
        let o_new = [cpinh.dx, cpinh.dy, cpinh.rigid[0], cpinh.rigid[1]];
        return (o_new, inh_key_from_base(*inh_base, o_new, cp_err, cp_si, [env.plan.outer_snap_steady_x, env.plan.outer_snap_contain_x, 0.0, 0.0], env.plan.outer_group_rect, env.plan.outer_clip, env.plan.outer_paint_clip, env.plan.outer_fade_origin, env.plan.outer_paint_fade_origin));
    }
    let o_base = [cpinh.dx, cpinh.dy, cpinh.rigid[0], cpinh.rigid[1]];
    let cp_origin_bits = o_base.map(f32::to_bits);
    if rdy == 0.0 && let Some(full) = cache.get(*inh_base, cp_origin_bits, cpinh.cold, cpinh.clip_id) {
        #[cfg(debug_assertions)] plain::debug_assert_child_key_eq(full, *inh_base, env.tree, env.has_sticky, env.sticky_frame, env.pixel_snap, env.inh_mods, env.inh_clips, env.inh_cold, idx, &cpinh);
        return (o_base, full);
    }
    let cp_cold_ref = if cpinh.cold == 0 { &InhCold::DEFAULT } else { &env.inh_cold[cpinh.cold as usize - 1] };
    let round_moved = (env.shift_round && cp_cold_ref.rounded.is_some()) || (env.plan.moving.rounded_changed && (env.plan.flags & INNER_CLIP) != 0);
    let scroll_err_kept = rdy == 0.0 && f32_same(cpinh.dy, env.plan.new_dy) && f32_same(cpinh.rigid[1], env.plan.new_rigid_y)
        && f64_same(cp_cold_ref.scroll_dy_err, env.plan.new_scroll_dy_err) && f64_same(cp_cold_ref.scroll_rigid_err, env.plan.new_scroll_rigid_err);
    let base_kept = env.sticky_base_kept && cp_cold_ref.snap_layer == 0 && !round_moved && scroll_err_kept;
    let (o_new, full, base) = if base_kept {
        let (full, base) = plain::shifted_child_inh_keys(env.tree, env.has_sticky, env.sticky_frame, env.pixel_snap, env.inh_mods, env.inh_clips, env.inh_cold, idx, &cpinh, cp_cold_ref, *inh_base, true);
        cache.insert(base, cp_origin_bits, cpinh.cold, cpinh.clip_id, full);
        (o_base, full, base)
    } else {
        let mut cp_cold = *cp_cold_ref;
        if rdy != 0.0 {
            if cp_cold.in_scroll && (cp_cold.scroll_dy_err != 0.0 || cp_cold.scroll_rigid_err != 0.0 || grid(rdy, env.s) != rdy) {
                inh::add_f32_err(&mut cpinh.dy, &mut cp_cold.scroll_dy_err, rdy);
                inh::add_f32_err(&mut cpinh.rigid[1], &mut cp_cold.scroll_rigid_err, rdy);
            } else {
                cpinh.dy += rdy;
                cpinh.grow_rigid(rdy);
            }
        }
        let o_new = [cpinh.dx, cpinh.dy, cpinh.rigid[0], cpinh.rigid[1]];
        let (full, base) = plain::shifted_child_inh_keys(env.tree, env.has_sticky, env.sticky_frame, env.pixel_snap, env.inh_mods, env.inh_clips, env.inh_cold, idx, &cpinh, &cp_cold, *inh_base, false);
        (o_new, full, base)
    };
    *inh_base = base;
    (o_new, full)
}
