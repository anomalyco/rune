//! Scroll-translated reuse for `PaintKeep`: a clean subtree whose inherited state changed
//! only by a rigid scroll offset copies its last paint (shifting its instances, hits, drawn
//! rects, inherited scratch and sticky frames) instead of walking and painting its descendants.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use super::*;
use crate::runtime::rect::{inset_edge, union};

#[path = "shift/contain.rs"]
#[doc(hidden)] pub mod contain;
#[path = "shift/layers.rs"]
#[doc(hidden)] pub mod layers;
#[path = "shift/note.rs"]
#[doc(hidden)] pub mod note;

#[path = "shift/replay.rs"]
#[doc(hidden)] pub mod replay;
#[path = "shift/siblings.rs"]
#[doc(hidden)] pub mod siblings;
#[doc(hidden)] pub use note::{NotePainted, note_painted};
#[cfg(debug_assertions)]
#[path = "shift/verify.rs"]
#[doc(hidden)] pub mod verify;
#[cfg(debug_assertions)]
#[doc(hidden)] pub use verify::check_shifted;
#[doc(hidden)] pub use replay::{intern_shift_origin, resolve_shift_origin};
#[doc(hidden)] pub use replay::{ShiftedColdEntry, copy_kept_visible, copy_shifted, remap_kept_inh_cold_one, remap_kept_inh_cold_uncached};
#[cfg(debug_assertions)]
#[doc(hidden)] pub use replay::{shift_drawn, shift_hit, shift_scroll_y};
/// Routes visible `rigid_glide_changed` plans straight to [`copy_shifted`] because
/// `siblings::copy_shifted_or_siblings` only bypasses `HAS_OUTLINE_GLYPH` (it checks `plan.ddy`
/// rather than `eff_ddy` and omits `HAS_NON_UNIFORM_SCROLL_CHILD` when `!plan.has_scroll_err`);
/// delegates all other plans to [`siblings::copy_shifted_or_siblings`].
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)]
pub fn copy_shifted_or_siblings(
    rt: &mut RuntimeCore,
    i: usize,
    o: usize,
    first_end: usize,
    plan: ShiftPlan,
    pinh: &Inh,
    pcold_buf: Option<&InhCold>,
    glyph_count: &mut usize,
    tree_order: bool,
) -> usize {
    if plan.mode == ShiftMode::Visible
        && ((plan.growth_bottom_base_xor ^ plan.eff_opacity_base_xor) != 0 || plan.growth_bottom_changed)
        && plan_rigid_glide_changed(rt, i, &plan)
    {
        copy_shifted(rt, i, o, first_end, plan, glyph_count);
        return first_end;
    }
    siblings::copy_shifted_or_siblings(
        rt, i, o, first_end, plan, pinh, pcold_buf, glyph_count, tree_order,
    )
}
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use siblings::{reset_shifted_sibling_bulk_copy_stats, shifted_sibling_bulk_copy_stats};
#[cfg(any(test, feature = "test-helpers"))]
#[allow(unused_imports)]
use super::reclip::{near_coord, near_rect};

#[doc(hidden)] pub const ANY_SEEN: u16 = 1 << 0;
#[doc(hidden)] pub const SHIFT_VIS: u16 = 1 << 1;
#[doc(hidden)] pub const SHIFT_OFF: u16 = 1 << 2;
#[doc(hidden)] pub const INNER_CLIP: u16 = 1 << 3;
#[doc(hidden)] pub const INNER_HOVER: u16 = 1 << 4;
#[doc(hidden)] pub const CLIP_HIT: u16 = 1 << 5;
#[doc(hidden)] pub const HAS_HIT: u16 = 1 << 6;
#[doc(hidden)] pub const HAS_LAYER: u16 = 1 << 7;
#[doc(hidden)] pub const INNER_ROUND: u16 = 1 << 8;
#[doc(hidden)] pub const HAS_TEXT_FADE: u16 = 1 << 9;
#[doc(hidden)] pub const SELF_LAYER: u16 = 1 << 10;
#[doc(hidden)] pub const INNER_GROUP_HIDDEN: u16 = 1 << 11;
#[doc(hidden)] pub const HAS_UNBOXED_SHAPE: u16 = 1 << 12;
#[doc(hidden)] pub const HAS_NON_UNIFORM_SCROLL_CHILD: u16 = 1 << 13;
#[doc(hidden)] pub const HAS_ATLAS_GLYPH: u16 = 1 << 14;
#[doc(hidden)] pub const HAS_OUTLINE_GLYPH: u16 = 1 << 15;
#[doc(hidden)] pub const HAS_CLIPPED_SHADOW: u8 = 1 << 0;
#[doc(hidden)] pub const HAS_TRUE_OUTLINE: u8 = 1 << 1;
#[doc(hidden)] pub const HAS_SUB_HALF_PX: u8 = 1 << 2;
/// Set when this node or any descendant stores a `(cold, clip_id, mod_id)` handle tuple distinct
/// from its parent's (propagated upward via `extra_flags` OR in `fold_child_into`).
#[doc(hidden)] pub const HAS_OWN_INH_HANDLE: u8 = 1 << 3;
/// Set when this node or any descendant diverges in `(opacity, mod_id)` or has opacity-sensitive visuals.
#[doc(hidden)] pub const HAS_EFF_OPACITY_SENSITIVE: u8 = 1 << 4;

const EMPTY_BOUNDS: [f32; 4] = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];

/// Per-node metadata recorded alongside `PaintRec` to decide and execute scroll-translated reuse.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ShiftRec {
    /// Hash of `Inh` without `dx`, `dy`, `snap.rigid`, `group_rect`, `clip`, `paint_clip`,
    /// `fade_origin` and `paint_fade_origin`.
    #[doc(hidden)] pub inh_base: u64,
    /// 1-based index into `PaintKeep::shift_origins` / `prev_shift_origins` (`0` = `[0.0; 4]`).
    #[doc(hidden)] pub origin_id: u32,
    /// Conservative device-pixel bounds covering every node, shadow, outline, instance and text
    /// band in this subtree (used to keep a visible subtree strictly inside its clip/fade).
    #[doc(hidden)] pub bounds: [f32; 4],
    /// Tighter device-pixel bounds of `screen_r ± m` across this subtree (matching `build`'s
    /// visibility and pixel-snap cull tests, used to keep an offscreen subtree wholly offscreen).
    #[doc(hidden)] pub cull: [f32; 4],
    #[doc(hidden)] pub flags: u16,
    /// Paint-containment bits (`contain::CONTAIN_*`) and overflow shift flags (occupies tail padding).
    #[doc(hidden)] pub contain: u8,
    #[doc(hidden)] pub extra_flags: u8,
}

const _: () = assert!(std::mem::size_of::<ShiftRec>() == 48);

impl Default for ShiftRec {
    fn default() -> Self {
        Self { inh_base: 0, origin_id: 0, bounds: EMPTY_BOUNDS, cull: EMPTY_BOUNDS, flags: 0, contain: 0, extra_flags: 0 }
    }
}

/// Local paint-loop facts for node `i` passed into `keep_painted`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ShiftNode {
    #[doc(hidden)] pub screen_r: [f32; 4],
    #[doc(hidden)] pub r: [f32; 4],
    #[doc(hidden)] pub rect_pt: [f32; 4],
    #[doc(hidden)] pub m: f32,
    #[doc(hidden)] pub visible: bool,
    #[doc(hidden)] pub can_snap: bool,
    #[doc(hidden)] pub gliding: bool,
    #[doc(hidden)] pub isolate: bool,
    #[doc(hidden)] pub unmasked: bool,
    #[doc(hidden)] pub hover_owner: bool,
    #[doc(hidden)] pub group_hidden: bool,
    #[doc(hidden)] pub effective_opacity: f32,
    #[doc(hidden)] pub unclamped_r3: f32,
    #[doc(hidden)] pub sc: f32,
}

#[derive(Clone, Copy, PartialEq)]
#[doc(hidden)] pub enum ShiftMode {
    Offscreen,
    Visible,
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ShiftPlan {
    #[doc(hidden)] pub mode: ShiftMode,
    #[doc(hidden)] pub ddx: f32,
    #[doc(hidden)] pub ddy: f32,
    #[doc(hidden)] pub ddy64: f64,
    #[doc(hidden)] pub ddx_px: f32,
    #[doc(hidden)] pub ddy_px: f32,
    #[doc(hidden)] pub shift_x: f32,
    #[doc(hidden)] pub shift_y: f32,
    #[doc(hidden)] pub old_dy: f32,
    #[doc(hidden)] pub new_dy: f32,
    #[doc(hidden)] pub old_rigid_y: f32,
    #[doc(hidden)] pub new_rigid_y: f32,
    #[doc(hidden)] pub old_scroll_dy_err: f64,
    #[doc(hidden)] pub new_scroll_dy_err: f64,
    #[doc(hidden)] pub old_scroll_rigid_err: f64,
    #[doc(hidden)] pub new_scroll_rigid_err: f64,
    #[doc(hidden)] pub has_scroll_err: bool,
    #[doc(hidden)] pub recompute_drawn_y: bool,
    #[doc(hidden)] pub old_outer_clip: [f32; 4],
    #[doc(hidden)] pub old_outer_paint_clip: [f32; 4],
    #[doc(hidden)] pub outer_clip: [f32; 4],
    #[doc(hidden)] pub outer_paint_clip: [f32; 4],
    #[doc(hidden)] pub clip_changed: bool,
    #[doc(hidden)] pub outer_group_rect: [f32; 4],
    #[doc(hidden)] pub group_rect_moved: bool,
    #[doc(hidden)] pub outer_fade_origin: [f32; 4],
    #[doc(hidden)] pub outer_paint_fade_origin: [f32; 4],
    #[doc(hidden)] pub fade_origin_changed: bool,
    #[doc(hidden)] pub inh_base: u64,
    #[doc(hidden)] pub inh_full: u64,
    #[doc(hidden)] pub flags: u16,
    #[doc(hidden)] pub contain: u8,
    #[doc(hidden)] pub contain_x_shifted: bool,
    #[doc(hidden)] pub outer_snap_steady_x: f32,
    #[doc(hidden)] pub outer_snap_contain_x: f32,
    #[doc(hidden)] pub snap_layer: u32,
    #[doc(hidden)] pub edge_clipped: bool,
    #[doc(hidden)] pub origin_rebase_y: f32,
    #[doc(hidden)] pub snap_shift_int_delta: i64,
    #[doc(hidden)] pub outer_growth_bottom: Option<f32>,
    #[doc(hidden)] pub growth_bottom_changed: bool,
    /// XOR delta for `inh_base` (`growth_bottom`, plus `rigid_glide_mask` and `mix_eff_opacity`).
    #[doc(hidden)] pub growth_bottom_base_xor: u64,
    #[doc(hidden)] pub eff_opacity_base_xor: u64,
}

#[inline(always)]
#[doc(hidden)] pub fn union_bounds(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    union(a, b)
}

#[inline(always)]
#[doc(hidden)] pub fn is_pow2_scale(s: f32) -> bool {
    s == 1.0 || s == 2.0 || s == 4.0
}

#[doc(hidden)] pub use crate::runtime::paint::inh::inh_key_from_base;

/// Where instance `q` can draw: its rect padded 2 px (a shadow by its blur), and whatever its
/// softness, an effect's bleed or a turned glyph reach past that (`Instance::damage_quad_bounds`).
#[inline] #[doc(hidden)] pub fn reach(q: &Instance) -> [f32; 4] {
    let pad = if q.kind() == Some(crate::render::Kind::Shadow) { q.params[2] * 3.0 + 2.0 } else { 2.0 };
    let padded = inset_edge([q.rect[0], q.rect[1], q.rect[0] + q.rect[2], q.rect[1] + q.rect[3]], [-pad; 4]);
    q.damage_quad_bounds().map_or(padded, |(x0, y0, x1, y1)| union_bounds(padded, [x0, y0, x1, y1]))
}

const FOLD_CHILD_FLAGS: u16 = ANY_SEEN | INNER_CLIP | INNER_HOVER | CLIP_HIT | HAS_HIT | HAS_LAYER | INNER_ROUND | HAS_TEXT_FADE | INNER_GROUP_HIDDEN | HAS_UNBOXED_SHAPE | HAS_NON_UNIFORM_SCROLL_CHILD | HAS_ATLAS_GLYPH | HAS_OUTLINE_GLYPH;

/// Returns whether `parent_node` clips descendant hit targets for `CLIP_HIT` propagation.
#[inline(always)]
#[doc(hidden)] pub fn node_clips_hits(parent_node: &Node) -> bool {
    parent_node.vis.clip.is_some()
        || parent_node.scroll.is_some()
        || parent_node.vis.clip_radius.is_some()
        || parent_node.vis.clip_corners.is_some()
}

/// Folds a closed `child`'s shift metadata into a local `acc` copy of `parent_node`'s
/// `ShiftRec` with `p_clips = node_clips_hits(parent_node)` hoisted by the caller.
#[inline(always)]
#[doc(hidden)] pub fn fold_child_into(parent_node: &Node, p_clips: bool, acc: &mut ShiftRec, rec: PaintRec, child: &mut ShiftRec) {
    if (rec.range_mask & super::RANGE_HIT_ANY) != 0 && (child.flags & HAS_HIT) == 0 {
        child.flags |= HAS_HIT;
    }
    let child_flags = child.flags;
    acc.bounds = union_bounds(acc.bounds, child.bounds);
    acc.cull = union_bounds(acc.cull, child.cull);
    acc.flags |= child_flags & FOLD_CHILD_FLAGS;
    acc.extra_flags |= child.extra_flags;
    if rec.sub_err() {
        acc.flags |= HAS_NON_UNIFORM_SCROLL_CHILD;
    }
    if p_clips && (child_flags & HAS_HIT) != 0 {
        acc.flags |= CLIP_HIT;
    }
    acc.flags &= child_flags | !(SHIFT_VIS | SHIFT_OFF);
    acc.contain = contain::fold_contain(parent_node, acc.contain, child.contain);
}

/// Folds closed child `r`'s shift metadata into its parent `p`.
#[doc(hidden)] pub fn fold_into_parent(nodes: &[Node], shift: &mut [ShiftRec], rec: PaintRec, r: usize, p: usize) {
    debug_assert_ne!(r, p);
    let parent_node = &nodes[p];
    let mut acc = shift[p];
    fold_child_into(parent_node, node_clips_hits(parent_node), &mut acc, rec, &mut shift[r]);
    shift[p] = acc;
}

/// Sets `HAS_OWN_INH_HANDLE` on `idx` and its ancestors within `floor..idx` whenever
/// `inh_scratch[idx]`'s `(cold, clip_id, mod_id)` differs from its parent's (or root defaults).
#[inline(always)]
#[doc(hidden)] pub fn sync_own_inh_handle(nodes: &[Node], inh_scratch: &[Inh], shift: &mut [ShiftRec], idx: usize, floor: usize) {
    let extra_flags = shift[idx].extra_flags;
    if (extra_flags & HAS_OWN_INH_HANDLE) == 0 {
        sync_own_inh_handle_with_parent(nodes, inh_scratch, shift, idx, floor, nodes[idx].parent(), extra_flags, inh_scratch[idx]);
    }
}

/// Variant of [`sync_own_inh_handle`] reusing caller-held `parent`, `extra_flags`, and `h`.
#[inline(always)]
#[doc(hidden)] pub fn sync_own_inh_handle_with_parent(nodes: &[Node], inh_scratch: &[Inh], shift: &mut [ShiftRec], idx: usize, floor: usize, parent: Option<usize>, extra_flags: u8, h: Inh) {
    if (extra_flags & HAS_OWN_INH_HANDLE) != 0 { return; }
    let (pc, pcl, pm) = parent.map_or((0, inh::CLIP_DEFAULT, 0), |p| { let ph = inh_scratch[p]; (ph.cold, ph.clip_id, ph.mod_id) });
    if h.cold != pc || h.clip_id != pcl || h.mod_id != pm {
        mark_own_inh_handle_chain(nodes, shift, idx, floor);
    }
}

#[cold]
#[inline(never)]
fn mark_own_inh_handle_chain(nodes: &[Node], shift: &mut [ShiftRec], idx: usize, floor: usize) {
    shift[idx].extra_flags |= HAS_OWN_INH_HANDLE;
    let mut cur = nodes[idx].parent();
    while let Some(p) = cur {
        if p < floor || (shift[p].extra_flags & HAS_OWN_INH_HANDLE) != 0 {
            break;
        }
        shift[p].extra_flags |= HAS_OWN_INH_HANDLE;
        cur = nodes[p].parent();
    }
}

/// Decides whether clean subtree `i` (previously at `o`) can be reused by shifting its last
/// paint by the rigid scroll delta in `pinh`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn plan(
    rt: &RuntimeCore,
    i: usize,
    o: usize,
    pinh: &Inh,
    pinh_clips: ([f32; 4], [f32; 4]),
    pcold: &InhCold,
    inh_full: u64,
    inh_base: u64,
) -> Option<ShiftPlan> {
    let k = rt.paint.keep.or_init();
    let r = k.prev[o];
    let sr = k.prev_shift[o];
    let sr_origin = k.prev_origin_of(sr);
    let cur_parent = rt.tree.node(i).parent();
    let old_parent = cur_parent.map(|p| k.old[p] as usize);
    let (pinh_clip, pinh_paint_clip) = pinh_clips;
    let (old_outer_clip, old_outer_paint_clip, old_entering_cold, old_parent_h) = match old_parent {
        Some(po) => {
            let ph = k.inh[po];
            let (pc_c, pc_pc) = k.prev_inh_clips_of(&ph);
            let oc = ph.cold.checked_sub(1).map_or(&InhCold::DEFAULT, |c| &k.inh_cold[c as usize]);
            (pc_c, pc_pc, oc, Some(ph))
        }
        None => (pinh_clip, pinh_paint_clip, &InhCold::DEFAULT, None),
    };
    let is_offscreen = (sr.flags & ANY_SEEN) == 0;
    let (growth_bottom_changed, rigid_glide_changed, growth_bottom_base_xor, eff_opacity_base_xor) = contain::match_shift_base(
        sr.inh_base, inh_base, is_offscreen || (sr.flags & HAS_ATLAS_GLYPH) == 0,
        (old_entering_cold.growth_bottom, pcold.growth_bottom),
        ((old_entering_cold.rigid_gliding, old_entering_cold.rigid_corr), (pcold.rigid_gliding, pcold.rigid_corr)),
        old_parent_h, pinh, (&k.inh_mods, &rt.paint.inh_mods),
    )?;
    let pmod = rt.paint.inh_mod_of(pinh);
    if pmod.scale != 1.0
        || pcold.anchor != pcold.anchor_to
        || pmod.turn != 0
        || pinh.in_cache()
        || pinh.skip_paint()
        || pinh.anchor_hidden()
        || pcold.cover != [0.0; 2]
        || pcold.press_off_by != [0.0; 2]
        || !pcold.scroll_dy_err.is_finite()
        || !pcold.scroll_rigid_err.is_finite()
        || !pcold.snap_phase_err.is_finite()
        || pcold.snap_parent.is_some_and(|p| p.left_moving())
    {
        return None;
    }
    if rt.tree.has_sticky && rt.scroll.holding() {
        let i_end = k.end[i] as usize;
        let touches_hold = rt.scroll.requests.keeps().any(|keep| {
            let Some(hold) = &keep.hold else {
                return false;
            };
            let Some(h_idx) = rt.tree.index_of_path(&hold.path) else {
                return true;
            };
            let h_end = k.end.get(h_idx).copied().unwrap_or(h_idx as u32 + 1) as usize;
            (i <= h_idx && h_idx < i_end) || (h_idx <= i && i < h_end)
        });
        if touches_hold {
            return None;
        }
    }
    let s = rt.env.scale;
    let old_h = k.inh[o];
    let old_cold = old_h.cold.checked_sub(1).map_or(&InhCold::DEFAULT, |c| &k.inh_cold[c as usize]);
    if eff_opacity_base_xor != 0 && !cur_parent.zip(old_parent_h).is_some_and(|(cp, oph)| contain::eff_opacity_transition_ok(k, sr, o, r.end as usize, oph, old_h, rt.paint.inh_scratch[cp], pinh, pmod, pcold)) { return None; }
    if rigid_glide_changed {
        let cur_parent_cold = cur_parent.map_or(&InhCold::DEFAULT, |p| rt.paint.inh_cold_of(&rt.paint.inh_scratch[p]));
        if !contain::offscreen_rigid_transition_ok(sr, cur_parent_cold, old_entering_cold, old_cold, pcold)
            || (!is_offscreen
                && (prev_dot_cycles_in_range(&k.prev_dot_cycles, o, r.end as usize)
                    || !rigid_corr_transition_safe(pcold, old_cold, old_entering_cold)))
        {
            return None;
        }
    }
    if !old_cold.scroll_dy_err.is_finite()
        || !old_cold.scroll_rigid_err.is_finite()
        || !f32_same(old_cold.snap_phase, pcold.snap_phase)
        || !f64_same(old_cold.snap_phase_err, pcold.snap_phase_err)
    {
        return None;
    }
    let (delta_origin, origin_rebase_y, snap_shift_int_delta) = match k.stepped_origin_for(i) {
        Some(delta) if delta.is_finite() => {
            let rebase_y = delta as f32;
            let delta_px = delta * f64::from(s);
            if f64::from(rebase_y) != delta
                || !pcold.in_scroll
                || pcold.snap_layer != 0
                || old_cold.snap_layer != 0
                || !delta_px.is_finite()
                || delta_px != delta_px.trunc()
            {
                return None;
            }
            let shift_int = delta_px as i64;
            if (shift_int as f32) as i64 != shift_int
                || pcold.snap_shift_int != old_cold.snap_shift_int.saturating_sub(shift_int)
            {
                return None;
            }
            (delta, rebase_y, shift_int)
        }
        Some(_) => return None,
        None => {
            if pcold.snap_shift_int != old_cold.snap_shift_int {
                return None;
            }
            (0.0, 0.0, 0)
        }
    };
    let raw_scroll_err = pcold.scroll_dy_err != 0.0
        || pcold.scroll_rigid_err != 0.0
        || pcold.snap_phase_err != 0.0
        || old_cold.scroll_dy_err != 0.0
        || old_cold.scroll_rigid_err != 0.0;
    // Above 8,192 pt at non-pow2 DPI (1.25x, 1.5x, 1.75x), engage the f64-compensated scroll-shift
    // path even when the instantaneous f64 residual happens to be 0.0 so deep scroll reuse matches
    // pow2's 65,536 pt reach without f32 drawn/origin drift.
    let deep_scroll_y = pcold.in_scroll
        && !is_pow2_scale(s)
        && (pinh.dy.abs() >= 8192.0
            || sr_origin[1].abs() >= 8192.0
            || pinh.rigid[1].abs() >= 8192.0
            || sr_origin[3].abs() >= 8192.0
            || pcold.snap_shift_int != 0
            || old_cold.snap_shift_int != 0);
    let (old_group_rect, old_fade_origin, old_paint_fade_origin) = (old_entering_cold.group_rect, old_entering_cold.fade_origin, old_entering_cold.paint_fade_origin);
    let clip_edges = super::reclip::changed_edges(old_outer_clip, pinh_clip, old_outer_paint_clip, pinh_paint_clip);
    let clip_changed = clip_edges != 0;
    let fade_edges = super::reclip::fade_origin_changed_edges(old_fade_origin, pcold.fade_origin, old_paint_fade_origin, pcold.paint_fade_origin);
    let fade_origin_changed = fade_edges != 0;
    let group_rect_moved = pcold.group_rect.map(f32::to_bits) != old_group_rect.map(f32::to_bits);
    let stationary_fade = eff_opacity_base_xor != 0 && !r.has_marker() && origin_rebase_y == 0.0
        && !clip_changed && !fade_origin_changed && !group_rect_moved && !growth_bottom_changed && !rigid_glide_changed
        && contain::stationary_fade_coords_ok(pinh, sr_origin, pcold, old_cold, old_entering_cold, s);
    let no_row_shift = rt.paint.row_dy.is_empty() && (rt.motion.stacks.is_empty() || rt.commit.virtuals.is_empty());
    let has_scroll_err = !(stationary_fade && no_row_shift) && (raw_scroll_err || deep_scroll_y || origin_rebase_y != 0.0);
    if has_scroll_err
        && (!pcold.in_scroll
            || rt.tree.node(i).scroll.is_some()
            || !f32_same(old_h.dy, sr_origin[1])
            || !f32_same(old_h.rigid[1], sr_origin[3])
            || (sr.flags & HAS_NON_UNIFORM_SCROLL_CHILD) != 0)
    { return None; }
    if (clip_changed || fade_origin_changed) && super::reclip::blocked_by_sticky(rt, i) { return None; }
    let ddx = pinh.dx - sr_origin[0];
    let ddy = if origin_rebase_y != 0.0 {
        (f64::from(pinh.dy) - (f64::from(sr_origin[1]) + delta_origin)) as f32
    } else {
        pinh.dy - sr_origin[1]
    };
    if !ddx.is_finite() || !ddy.is_finite() || (pinh.rigid[0] - sr_origin[2]) != ddx {
        return None;
    }
    let ddy64 = if has_scroll_err {
        let dy64_new = f64::from(pinh.dy) + pcold.scroll_dy_err;
        let dy64_old = f64::from(sr_origin[1]) + old_cold.scroll_dy_err + delta_origin;
        let r64_new = f64::from(pinh.rigid[1]) + pcold.scroll_rigid_err;
        let r64_old = f64::from(sr_origin[3]) + old_cold.scroll_rigid_err + delta_origin;
        let ddy64 = dy64_new - dy64_old;
        let dr64 = r64_new - r64_old;
        if !ddy64.is_finite() || !dr64.is_finite() || (ddy64 - dr64).abs() > 1e-11 {
            return None;
        }
        if (ddy64 != 0.0) != (ddy != 0.0) {
            return None;
        }
        ddy64
    } else {
        if (pinh.rigid[1] - sr_origin[3]) != ddy {
            return None;
        }
        f64::from(ddy)
    };
    let group_rect_rigid = pcold.group_rect == [old_group_rect[0] + ddx, old_group_rect[1] + ddy, old_group_rect[2] + ddx, old_group_rect[3] + ddy];
    if !group_rect_rigid && (pcold.group_hidden || (sr.flags & INNER_GROUP_HIDDEN) != 0) {
        return None;
    }
    if ddx == 0.0 && ddy == 0.0 && origin_rebase_y == 0.0 && !clip_changed && !group_rect_moved && !fade_origin_changed && !growth_bottom_changed && !rigid_glide_changed && eff_opacity_base_xor == 0 {
        return None;
    }
    // Scroll offsets (`st.drawn`, `st.drawn_x`) sit on the 1/64 px grid; outside compensated
    // scroll pose (`!has_scroll_err`), continuous spring `row_dy` shifts do not and must paint
    // fresh so `grid(p.rect + dy)` stays bit-exact. Inside `in_scroll` with compensated residuals
    // (`has_scroll_err`), `scroll_pose::paint_exact_rect` separates `u0` from `rigid_px_y` so
    // integer pixel shifts stay bit-exact via `quantize_rigid_y`, and `recompute_drawn_y`
    // recomputes `drawn` and hit-rect vertical bounds directly from `scene.presented` unless
    // exact pow2 scale deltas preserve 0-ULP `old[1] + ddy` identity directly.
    if !stationary_fade && (grid(pinh.dx, s) != pinh.dx || grid(sr_origin[0], s) != sr_origin[0]) { return None; }
    let recompute_drawn_y = if has_scroll_err {
        let exact_pow2_delta = is_pow2_scale(s) && f64_same(pcold.scroll_dy_err, old_cold.scroll_dy_err)
            && f64::from(ddy) == ddy64 && grid(pinh.dy, s) == pinh.dy && grid(sr_origin[1], s) == sr_origin[1];
        (ddy != 0.0 || origin_rebase_y != 0.0) && !exact_pow2_delta
    } else {
        if !stationary_fade && (grid(pinh.dy, s) != pinh.dy || grid(sr_origin[1], s) != sr_origin[1]) { return None; }
        false
    };
    let max_mag_x = if is_pow2_scale(s) { 65536.0 } else { 8192.0 };
    let max_mag_y = if is_pow2_scale(s) || (has_scroll_err && pcold.in_scroll) { 65536.0 } else { 8192.0 };
    if !stationary_fade && (pinh.dx.abs() >= max_mag_x || pinh.dy.abs() >= max_mag_y
        || sr_origin[0].abs() >= max_mag_x || sr_origin[1].abs() >= max_mag_y
        || pinh.rigid[0].abs() >= max_mag_x || pinh.rigid[1].abs() >= max_mag_y
        || sr_origin[2].abs() >= max_mag_x || sr_origin[3].abs() >= max_mag_y) { return None; }
    let ddx_px = ddx * s;
    let ddy_px = if has_scroll_err { (ddy64 * f64::from(s)) as f32 } else { ddy * s };
    let new_rx = pixel_snap::quantize_px(pinh.rigid[0] * s);
    let old_rx = pixel_snap::quantize_px(sr_origin[2] * s);
    let new_ry = inh::quantize_rigid_y(pinh.rigid[1], pcold.scroll_rigid_err, pcold.snap_phase, pcold.snap_phase_err, s);
    let old_ry_raw = inh::quantize_rigid_y(sr_origin[3], old_cold.scroll_rigid_err, pcold.snap_phase, pcold.snap_phase_err, s);
    let old_ry = if origin_rebase_y != 0.0 {
        let rebased = old_ry_raw + snap_shift_int_delta as f32;
        if (rebased - old_ry_raw) != snap_shift_int_delta as f32 {
            return None;
        }
        rebased
    } else {
        old_ry_raw
    };
    let [new_eff_x, new_eff_y] = pixel_snap::rigid_shift_px([new_rx, new_ry], pcold.rigid_corr, pcold.rigid_gliding);
    let [old_eff_x, old_eff_y] = pixel_snap::rigid_shift_px([old_rx, old_ry], old_cold.rigid_corr, old_cold.rigid_gliding);
    let shift_x = new_eff_x - old_eff_x;
    let shift_y = new_eff_y - old_eff_y;
    if !shift_x.is_finite() || !shift_y.is_finite() {
        return None;
    }
    if !is_offscreen {
        let is_int_shift = shift_x == shift_x.trunc() && shift_y == shift_y.trunc();
        let corr_on_grid = if rigid_glide_changed {
            new_rx.abs() < 131_072.0
                && new_ry.abs() < 131_072.0
                && old_rx.abs() < 131_072.0
                && old_ry.abs() < 131_072.0
                && ((old_eff_x - old_eff_x.round()).abs() >= 1.0 / 256.0
                    || (old_eff_y - old_eff_y.round()).abs() >= 1.0 / 256.0)
        } else {
            rigid_corr_shift_safe(pcold, old_cold, old_entering_cold)
        };
        let no_frac_extra = (sr.extra_flags & (HAS_CLIPPED_SHADOW | HAS_SUB_HALF_PX)) != 0;
        if (rigid_glide_changed && (!corr_on_grid || (sr.flags & HAS_UNBOXED_SHAPE) != 0 || no_frac_extra))
            || (!is_int_shift && (!corr_on_grid || (sr.flags & (HAS_ATLAS_GLYPH | HAS_UNBOXED_SHAPE)) != 0 || no_frac_extra))
            || ((sr.extra_flags & HAS_SUB_HALF_PX) != 0 && (shift_x != ddx_px || shift_y != ddy_px))
        {
            return None;
        }
        let next_gliding = pcold.rigid_gliding[0] || pcold.rigid_gliding[1];
        let next_subpx = (new_eff_x - new_eff_x.round()).abs() >= 1.0 / 256.0
            || (new_eff_y - new_eff_y.round()).abs() >= 1.0 / 256.0;
        if (sr.flags & HAS_OUTLINE_GLYPH) != 0
            && (!rt.text.draws_outline_glides() || !next_gliding || !next_subpx || !corr_on_grid)
        {
            return None;
        }
        if (sr.flags & HAS_ATLAS_GLYPH) != 0 && next_gliding && next_subpx && rt.text.draws_outline_glides() {
            return None;
        }
    }

    if growth_bottom_changed {
        if !contain::growth_bottom_shift_ok(
            sr, old_entering_cold.growth_bottom, old_cold.growth_bottom, pcold.growth_bottom,
            old_paint_fade_origin[3], pcold.paint_fade_origin[3], rt.paint.row_mask_at(i) < 0.0, ddy_px, shift_y,
        ) { return None; }
    } else if (old_entering_cold.growth_bottom.is_some() || pcold.growth_bottom.is_some())
        && !contain::growth_bottom_bounds_ok(sr, old_entering_cold.growth_bottom, pcold.growth_bottom, ddy_px, shift_y)
    { return None; }
    let contain_plan = if stationary_fade && !has_scroll_err { contain::ContainPlan::stationary(pcold) } else {
        contain::verify_shift(rt, sr, sr_origin, pinh, pcold, old_entering_cold, old_h.rigid[0], (ddx, ddy, ddx_px, ddy_px, shift_x, shift_y), has_scroll_err, s, is_pow2_scale(s))?
    };
    if rigid_glide_changed && contain_plan.contain_x_shifted { return None; }

    let (eff_ddx, eff_ddy, eff_dpx_x, eff_dpx_y) = if !is_offscreen && rigid_glide_changed {
        (
            if ddx != 0.0 { ddx } else { shift_x },
            if ddy != 0.0 { ddy } else { shift_y },
            if ddx != 0.0 { ddx_px } else { shift_x },
            if ddy != 0.0 { ddy_px } else { shift_y },
        )
    } else {
        (ddx, ddy, ddx_px, ddy_px)
    };
    // Avoid crossing 0 on a moving axis so `f32::round` half-quantum sign flips cannot occur.
    for (axis, d, dpx) in [(1usize, eff_ddy, eff_dpx_y), (0, eff_ddx, eff_dpx_x)] {
        if d != 0.0 && !((sr.cull[axis] > 0.0 && sr.cull[axis] + dpx > 0.0) || (sr.cull[axis + 2] < 0.0 && sr.cull[axis + 2] + dpx < 0.0)) {
            return None;
        }
    }

    let (prev_vp, vp) = rt.paint.retained_capture_cull_px().map_or_else(
        || if rt.paint.spatial.cur_sid() != 0 { let c = rt.paint.spatial.active_cull_vp(k.vp); (c, c) } else { (k.prev_vp, k.vp) },
        |cull| (cull, cull),
    );
    let vp_edges = super::reclip::changed_edges(prev_vp, vp, prev_vp, vp);
    // At non-pow2 scales (e.g. 1.8x), `grid(x + w, s) * s - grid(x, s) * s` can differ by 1 ULP
    // after a translation, so fail closed on shifted copies when viewport edges change.
    if vp_edges != 0 && (ddx != 0.0 || ddy != 0.0) && !is_pow2_scale(s) {
        return None;
    }
    let vis_clip = pinh_paint_clip;
    let (mode, edge_clipped) = if stationary_fade && shift_x == 0.0 && shift_y == 0.0 && vp_edges == 0 && !contain_plan.contain_x_shifted && !has_scroll_err {
        (contain::stationary_fade_mode(r, sr, is_offscreen), false)
    } else if (sr.flags & ANY_SEEN) == 0 {
        if !offscreen_still_hidden(rt, i, r, sr, vis_clip, vp, vp_edges, fade_origin_changed, ddx_px, ddy_px) {
            return None;
        }
        (ShiftMode::Offscreen, false)
    } else {
        let no_inner_clip_or_layer = (sr.flags & (INNER_CLIP | HAS_LAYER)) == 0;
        if (sr.flags & SHIFT_VIS) == 0
            || (recompute_drawn_y && (sr.flags & HAS_UNBOXED_SHAPE) != 0)
            || ((sr.flags & INNER_ROUND) != 0 && (sr.flags & HAS_TEXT_FADE) != 0)
            || ((clip_changed || fade_origin_changed)
                && (super::reclip::blocked_by_mask_or_fade(pcold, (old_outer_clip, pinh_clip), (old_outer_paint_clip, vis_clip), (old_fade_origin, old_paint_fade_origin), no_inner_clip_or_layer)
                    || (clip_changed && (sr.flags & (HAS_LAYER | INNER_ROUND)) != 0 && layers::has_open_edge(old_outer_paint_clip))))
        {
            return None;
        }
        if (sr.flags & INNER_CLIP) != 0 {
            // `visible_safe_bounds` keeps the entire shifted subtree clear of inherited soft-edge
            // fades (where `pack_fade` clamps offset to 1.0 identically before and after the shift)
            // and of inherited rounded-clip corner arcs; only nested layers or a moving outer clip
            // still block `INNER_CLIP` under an inherited rounded mask.
            if pcold.rounded.is_some() && ((sr.flags & HAS_LAYER) != 0 || clip_changed) {
                return None;
            }
            if (sr.flags & CLIP_HIT) != 0 && (shift_x != ddx_px || shift_y != ddy_px) {
                return None;
            }
        }
        let edge_clipped = if contain::visible_safe_bounds(
            sr, pcold, (prev_vp, vp),
            (old_outer_clip, old_outer_paint_clip),
            (pinh_clip, vis_clip),
            (old_fade_origin, old_paint_fade_origin),
            (clip_changed, fade_origin_changed, clip_edges | fade_edges | vp_edges),
            (eff_ddx, eff_ddy, ddx_px, ddy_px, shift_x, shift_y),
        ) {
            false
        } else if vp_edges == 0
            && (!rigid_glide_changed || r.capture_slot() == 0)
            && contain::edge_clip_flat_rect_ok(
            rt, i, o, sr, pcold, (prev_vp, vp),
            (old_outer_clip, old_outer_paint_clip),
            (pinh_clip, vis_clip),
            (clip_changed, fade_origin_changed),
            (ddx_px, ddy_px, shift_x, shift_y),
        ) {
            true
        } else {
            return None;
        };
        (ShiftMode::Visible, edge_clipped)
    };

    Some(ShiftPlan {
        mode,
        ddx,
        ddy,
        ddy64,
        ddx_px,
        ddy_px,
        shift_x,
        shift_y,
        old_dy: sr_origin[1],
        new_dy: pinh.dy,
        old_rigid_y: sr_origin[3],
        new_rigid_y: pinh.rigid[1],
        old_scroll_dy_err: old_cold.scroll_dy_err,
        new_scroll_dy_err: pcold.scroll_dy_err,
        old_scroll_rigid_err: old_cold.scroll_rigid_err,
        new_scroll_rigid_err: pcold.scroll_rigid_err,
        has_scroll_err,
        recompute_drawn_y,
        old_outer_clip,
        old_outer_paint_clip,
        outer_clip: pinh_clip,
        outer_paint_clip: vis_clip,
        clip_changed,
        outer_group_rect: pcold.group_rect,
        group_rect_moved,
        outer_fade_origin: pcold.fade_origin,
        outer_paint_fade_origin: pcold.paint_fade_origin,
        fade_origin_changed,
        inh_base,
        inh_full,
        flags: sr.flags,
        contain: sr.contain,
        contain_x_shifted: contain_plan.contain_x_shifted,
        outer_snap_steady_x: contain_plan.outer_snap_steady_x,
        outer_snap_contain_x: contain_plan.outer_snap_contain_x,
        snap_layer: contain_plan.snap_layer,
        edge_clipped,
        origin_rebase_y,
        snap_shift_int_delta,
        outer_growth_bottom: pcold.growth_bottom,
        growth_bottom_changed,
        growth_bottom_base_xor,
        eff_opacity_base_xor,
    })
}

#[inline]
#[doc(hidden)] pub fn has_x_expanding_text(nodes: &[Node]) -> bool {
    nodes.iter().any(|n| {
        n.text_spec().is_some_and(|sp| {
            !sp.cold.line_layouts.is_empty()
                && (sp.cold.has_nowrap_line_layout() || sp.cold.has_negative_line_layout())
        })
    })
}

/// Validates that a previously offscreen subtree remains strictly outside `intersect(vis_clip, cur_vp)`
/// by `3.0 px` (including guarding horizontal `line_layouts` expansion when viewport edges move).
#[allow(clippy::too_many_arguments)]
fn offscreen_still_hidden(
    rt: &RuntimeCore,
    i: usize,
    r: PaintRec,
    sr: ShiftRec,
    vis_clip: [f32; 4],
    cur_vp: [f32; 4],
    vp_edges: u8,
    fade_origin_changed: bool,
    ddx_px: f32,
    ddy_px: f32,
) -> bool {
    if (sr.flags & SHIFT_OFF) == 0
        || (fade_origin_changed && (sr.flags & INNER_CLIP) != 0)
        || !r.inst_empty()
        || (r.range_mask & (super::RANGE_IMAGES | super::RANGE_HIT_ANY)) != 0
    {
        return false;
    }
    if !(vis_clip[2] > vis_clip[0] && vis_clip[3] > vis_clip[1]) {
        return vp_edges == 0;
    }
    let has_round = (sr.flags & INNER_ROUND) != 0;
    let v = if has_round {
        vis_clip
    } else {
        [vis_clip[0].max(cur_vp[0]), vis_clip[1].max(cur_vp[1]), vis_clip[2].min(cur_vp[2]), vis_clip[3].min(cur_vp[3])]
    };
    let box_r = if has_round { sr.bounds } else { sr.cull };
    let pad = 3.0;
    let (nx0, ny0, nx1, ny1) = (box_r[0] + ddx_px, box_r[1] + ddy_px, box_r[2] + ddx_px, box_r[3] + ddy_px);
    let y_outside = ny1 < v[1] - pad || ny0 > v[3] + pad;
    if !(y_outside || nx1 < v[0] - pad || nx0 > v[2] + pad) {
        return false;
    }
    if !y_outside && has_x_expanding_text(&rt.tree.nodes[i..rt.paint.keep.or_init().end[i] as usize]) {
        return false;
    }
    true
}

/// Validates unshifted (`r.inh == inh`) base-stream subtree reuse across a viewport size change.
#[doc(hidden)] pub fn vp_change_unshifted_ok(
    rt: &RuntimeCore,
    i: usize,
    o: usize,
    (pinh_clip, vis_clip): ([f32; 4], [f32; 4]),
    pcold: &InhCold,
) -> bool {
    if rt.paint.spatial.cur_sid() != 0 { return true; }
    let k = rt.paint.keep.or_init();
    let ((r, sr), (prev_vp, cur_vp)) = ((k.prev[o], k.prev_shift[o]), (k.prev_vp, k.vp));
    let prev_h = k.inh[o];
    let vp_edges = if pcold.snap_layer == 0
        && k.prev_inh_mod_of(&prev_h).turn == 0
        && !prev_h.in_cache()
        && (sr.flags & HAS_LAYER) == 0
    {
        k.effective_vp_changed_edges(pinh_clip, vis_clip)
    } else {
        super::reclip::changed_edges(prev_vp, cur_vp, prev_vp, cur_vp)
    };
    if vp_edges == 0 {
        return true;
    }
    if (sr.flags & ANY_SEEN) == 0 {
        return offscreen_still_hidden(rt, i, r, sr, vis_clip, cur_vp, vp_edges, false, 0.0, 0.0);
    }
    if (sr.flags & SHIFT_VIS) == 0 {
        return false;
    }
    contain::visible_safe_bounds(
        sr, pcold, (prev_vp, cur_vp),
        (pinh_clip, vis_clip), (pinh_clip, vis_clip),
        (pcold.fade_origin, pcold.paint_fade_origin),
        (false, false, vp_edges),
        (0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
    )
}

#[inline(always)]
#[doc(hidden)] pub fn shift_offset(old: f32, delta: f32, s: f32, pow2: bool) -> f32 {
    if delta == 0.0 {
        old
    } else if !pow2 && grid(old, s) == old {
        grid(old + delta, s)
    } else {
        old + delta
    }
}

#[inline(always)]
#[doc(hidden)] pub fn f32_same(a: f32, b: f32) -> bool {
    a.to_bits() == b.to_bits() || (a == 0.0 && b == 0.0)
}

#[inline(always)]
#[doc(hidden)] pub fn f64_same(a: f64, b: f64) -> bool {
    a.to_bits() == b.to_bits() || (a == 0.0 && b == 0.0)
}


/// True when inherited `rigid_gliding` and `rigid_corr` did not change between the previous and
/// current frames and `rigid_corr` sits on the exact `1/64` px grid (including `[0.0; 2]` as well
/// as constant `hold_corr` / target-locked resting-grid corrections `round(raw) - raw`).
///
/// Constant `1/64`-grid corrections keep `eff_shift = rigid + rigid_corr` and `shift = new_eff -
/// old_eff` exact in `f32` across all shift-eligible magnitudes, preserving bit-for-bit instance
/// parity during fractional shifts without rejecting `PaintKeep` whenever `rigid_corr != [0.0; 2]`.
#[inline(always)]
#[doc(hidden)] pub fn rigid_corr_shift_safe(
    pcold: &InhCold,
    old_cold: &InhCold,
    old_entering_cold: &InhCold,
) -> bool {
    pcold.rigid_gliding == old_cold.rigid_gliding
        && pcold.rigid_gliding == old_entering_cold.rigid_gliding
        && f32_same(pcold.rigid_corr[0], old_cold.rigid_corr[0])
        && f32_same(pcold.rigid_corr[1], old_cold.rigid_corr[1])
        && f32_same(pcold.rigid_corr[0], old_entering_cold.rigid_corr[0])
        && f32_same(pcold.rigid_corr[1], old_entering_cold.rigid_corr[1])
        && pcold.rigid_corr[0].is_finite()
        && pcold.rigid_corr[1].is_finite()
        && pixel_snap::quantize_px(pcold.rigid_corr[0]) == pcold.rigid_corr[0]
        && pixel_snap::quantize_px(pcold.rigid_corr[1]) == pcold.rigid_corr[1]
}

#[inline(always)]
fn rigid_corr_quantized_pair(c: [f32; 2]) -> bool {
    c[0].is_finite()
        && c[1].is_finite()
        && c[0].abs() <= 1.0
        && c[1].abs() <= 1.0
        && pixel_snap::quantize_px(c[0]) == c[0]
        && pixel_snap::quantize_px(c[1]) == c[1]
}

/// True when any previous-frame `DotCycle` lies inside `start..end`.
///
/// Scans linearly (matching `keep/copy.rs` and `retained/keep.rs`) because `tree_order`
/// (`layer_paint_order`, active with sticky or `El::paint_order` nodes) pushes `dot_cycles` in
/// paint order rather than ascending node index, and `swap_twin` preserves that order.
#[inline(always)]
fn prev_dot_cycles_in_range(
    dots: &[cycle::dot_cycle::KeptDotCycle],
    start: usize,
    end: usize,
) -> bool {
    dots.iter().any(|kd| kd.node >= start && kd.node < end)
}

#[inline]
fn plan_rigid_glide_changed(rt: &RuntimeCore, i: usize, plan: &ShiftPlan) -> bool {
    let xor = plan.growth_bottom_base_xor ^ plan.eff_opacity_base_xor;
    if !plan.growth_bottom_changed { return xor != 0; }
    let k = rt.paint.keep.or_init();
    let old_gb = rt.tree.node(i).parent()
        .and_then(|pr| k.old.get(pr).copied()).and_then(|po| k.inh.get(po as usize))
        .and_then(|ph| ph.cold.checked_sub(1)).and_then(|c| k.inh_cold.get(c as usize))
        .and_then(|ic| ic.growth_bottom);
    xor != (contain::mix_growth_bottom(old_gb) ^ contain::mix_growth_bottom(plan.outer_growth_bottom))
}

/// True when previous and current `rigid_corr` values are both finite, bounded (`<= 1.0 px`),
/// sit on the exact `1/64` px grid, share the same `rigid_gliding` mask, and match the previous
/// entering parent state so visible non-atlas-glyph subtrees can shift bit-identically across
/// quantized `RIGID_SETTLE` transitions.
#[inline(always)]
#[doc(hidden)] pub fn rigid_corr_transition_safe(
    pcold: &InhCold,
    old_cold: &InhCold,
    old_entering_cold: &InhCold,
) -> bool {
    pcold.rigid_gliding == old_cold.rigid_gliding
        && pcold.rigid_gliding == old_entering_cold.rigid_gliding
        && f32_same(old_cold.rigid_corr[0], old_entering_cold.rigid_corr[0])
        && f32_same(old_cold.rigid_corr[1], old_entering_cold.rigid_corr[1])
        && rigid_corr_quantized_pair(pcold.rigid_corr)
        && rigid_corr_quantized_pair(old_cold.rigid_corr)
}
