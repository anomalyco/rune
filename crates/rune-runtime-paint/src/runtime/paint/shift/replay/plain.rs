//! Register-resident shift-replay caches, flag-gated node predicates, and the plain-subtree
//! fast loop (`HAS_OWN_INH_HANDLE == 0`) split from `shift/replay.rs`.

use rune_motion::{Scene, snap::grid};

use crate::el::ClipAxes;
use crate::runtime::paint::inh::{self, Inh, InhCold, InhMod, StickyFrameTable};
use crate::runtime::paint::keep::scan::inh_keys_for_in;
#[cfg(debug_assertions)]
use crate::runtime::paint::keep::shift::{HAS_LAYER, HAS_OWN_INH_HANDLE, SELF_LAYER};
use crate::runtime::paint::keep::shift::{
    INNER_CLIP, INNER_HOVER, INNER_ROUND, ShiftMode, ShiftPlan, inh_key_from_base,
    intern_shift_origin, layers, resolve_shift_origin, shift_offset,
};
use crate::runtime::paint::keep::{PaintKeep, reclip};
use crate::runtime::paint::pixel_snap;
use crate::runtime::rect::intersect;
use crate::runtime::types::{NodeGeom, TreeState};

use super::{intern_inh_cold_with_parent, shift_drawn};

/// Single-entry cache mapping prior-frame `ShiftRec::origin_id` (and shifted origin bits) to the
/// current frame's interned `shift_origins` handle.
#[derive(Clone, Copy)]
pub(super) struct OriginCache {
    pub(super) last_old_id: u32,
    pub(super) last_new: [f32; 4],
    pub(super) last_bits: [u32; 4],
    pub(super) last_id: u32,
}

impl OriginCache {
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    pub(super) fn resolve_no_err(
        &mut self,
        old_id: u32,
        prev_origins: &[[f32; 4]],
        cur_origins: &mut Vec<[f32; 4]>,
        ddx: f32,
        ddy: f32,
        s: f32,
        pow2: bool,
    ) -> ([f32; 4], u32) {
        if old_id == self.last_old_id {
            return (self.last_new, self.last_id);
        }
        let prev = resolve_shift_origin(prev_origins, old_id);
        let o_new = [
            shift_offset(prev[0], ddx, s, pow2),
            shift_offset(prev[1], ddy, s, pow2),
            shift_offset(prev[2], ddx, s, pow2),
            shift_offset(prev[3], ddy, s, pow2),
        ];
        let o_bits = o_new.map(f32::to_bits);
        if o_bits != self.last_bits {
            self.last_id = intern_shift_origin(cur_origins, o_new);
            self.last_bits = o_bits;
        }
        self.last_old_id = old_id;
        self.last_new = o_new;
        (o_new, self.last_id)
    }

    #[inline(always)]
    pub(super) fn intern(&mut self, o_new: [f32; 4], cur_origins: &mut Vec<[f32; 4]>) -> u32 {
        let o_bits = o_new.map(f32::to_bits);
        if o_bits != self.last_bits {
            self.last_id = intern_shift_origin(cur_origins, o_new);
            self.last_bits = o_bits;
            self.last_new = o_new;
            self.last_old_id = u32::MAX;
        }
        self.last_id
    }
}

#[derive(Clone, Copy)]
struct ChildKeyEntry {
    base: u64,
    origin_bits: [u32; 4],
    cold: u32,
    clip_id: u16,
    full: u64,
}

impl ChildKeyEntry {
    const EMPTY: Self = Self {
        base: 0,
        origin_bits: [0; 4],
        cold: u32::MAX,
        clip_id: 0,
        full: 0,
    };

    #[inline(always)]
    fn matches(self, base: u64, origin_bits: [u32; 4], cold: u32, clip_id: u16) -> bool {
        self.cold == cold
            && self.base == base
            && self.clip_id == clip_id
            && self.origin_bits == origin_bits
    }
}

/// Two-entry MRU cache for `base_kept` child `inh_key_from_base` lookups backed by the
/// append-only `paint.inh_cold` and `paint.inh_clips` tables.
#[derive(Clone, Copy)]
pub(super) struct ChildKeyCache {
    last: ChildKeyEntry,
    prev: ChildKeyEntry,
}

impl ChildKeyCache {
    pub(super) const EMPTY: Self = Self {
        last: ChildKeyEntry::EMPTY,
        prev: ChildKeyEntry::EMPTY,
    };

    #[inline(always)]
    pub(super) fn get(
        &mut self,
        base: u64,
        origin_bits: [u32; 4],
        cold: u32,
        clip_id: u16,
    ) -> Option<u64> {
        if self.last.matches(base, origin_bits, cold, clip_id) {
            Some(self.last.full)
        } else if self.prev.matches(base, origin_bits, cold, clip_id) {
            std::mem::swap(&mut self.last, &mut self.prev);
            Some(self.last.full)
        } else {
            None
        }
    }

    #[inline(always)]
    pub(super) fn insert(
        &mut self,
        base: u64,
        origin_bits: [u32; 4],
        cold: u32,
        clip_id: u16,
        full: u64,
    ) {
        self.prev = self.last;
        self.last = ChildKeyEntry {
            base,
            origin_bits,
            cold,
            clip_id,
            full,
        };
    }
}

#[inline(always)]
pub(super) fn has_rounded_clip(tree: &TreeState, idx: usize, flags: u16) -> bool {
    if (flags & INNER_ROUND) != 0 {
        let n = tree.node(idx);
        n.vis.clip_radius.is_some() || n.vis.clip_corners.is_some()
    } else {
        debug_assert!(
            tree.node(idx).vis.clip_radius.is_none() && tree.node(idx).vis.clip_corners.is_none(),
            "paint shift: node {idx} has rounded clip without INNER_ROUND",
        );
        false
    }
}

#[inline(always)]
pub(super) fn is_hover_owner(tree: &TreeState, idx: usize, flags: u16) -> bool {
    if (flags & INNER_HOVER) != 0 {
        let n = tree.node(idx);
        n.vis.tracks_hover_paint() || n.vis_flags.hover_group()
    } else {
        debug_assert!(
            !tree.node(idx).vis.tracks_hover_paint() && !tree.node(idx).vis_flags.hover_group(),
            "paint shift: node {idx} is hover owner without INNER_HOVER",
        );
        false
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn offscreen_clip_axes(tree: &TreeState, idx: usize, flags: u16) -> Option<ClipAxes> {
    if (flags & (INNER_CLIP | INNER_ROUND)) != 0 {
        let n = tree.node(idx);
        if n.vis.clip_radius.is_some() || n.vis.clip_corners.is_some() {
            Some(ClipAxes::Both)
        } else {
            n.clip_axes()
        }
    } else {
        debug_assert!(
            tree.node(idx).vis.clip_radius.is_none()
                && tree.node(idx).vis.clip_corners.is_none()
                && tree.node(idx).clip_axes().is_none(),
            "paint shift: node {idx} clips without INNER_CLIP | INNER_ROUND",
        );
        None
    }
}

#[inline(always)]
fn cold_has_clip_spill(cold: u32, inh_cold: &[InhCold], last_no_spill: &mut u32) -> bool {
    if cold == 0 || cold == *last_no_spill {
        false
    } else if inh_cold[cold as usize - 1].clip_spill.is_some() {
        true
    } else {
        *last_no_spill = cold;
        false
    }
}

#[inline(always)]
pub(super) fn cold_is_plain(
    cold: u32,
    inh_cold: &[InhCold],
    shift_round: bool,
    last_no_spill: &mut u32,
    last_plain: &mut u32,
) -> bool {
    if cold == 0 || cold == *last_plain {
        return true;
    }
    let c = &inh_cold[cold as usize - 1];
    if c.clip_spill.is_some() {
        return false;
    }
    *last_no_spill = cold;
    if c.snap_layer == 0 && !(shift_round && c.rounded.is_some()) {
        *last_plain = cold;
        true
    } else {
        false
    }
}

#[inline(always)]
pub(super) fn offscreen_clip_is_identity(
    check: bool,
    clip_id: u16,
    inh_clips: &[([f32; 4], [f32; 4])],
    last_off_clip: &mut (u16, u16),
) -> bool {
    if !check || clip_id == inh::CLIP_DEFAULT {
        return true;
    }
    if last_off_clip.0 == clip_id {
        return last_off_clip.1 == clip_id;
    }
    let Some(&(lc, pc)) = inh_clips.get((clip_id - 1) as usize) else {
        return false;
    };
    if intersect(lc, pc).map(f32::to_bits) == lc.map(f32::to_bits) {
        *last_off_clip = (clip_id, clip_id);
        true
    } else {
        false
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub(super) fn shifted_child_inh_keys(
    tree: &TreeState,
    has_sticky: bool,
    sticky_frame: &StickyFrameTable,
    pixel_snap: &pixel_snap::Glides,
    inh_mods: &[InhMod],
    inh_clips: &[([f32; 4], [f32; 4])],
    inh_cold: &[InhCold],
    idx: usize,
    cpinh: &Inh,
    cp_cold: &InhCold,
    recorded_base: u64,
    base_kept: bool,
) -> (u64, u64) {
    let cp_clips = inh::resolve_inh_clips(cpinh, inh_clips, inh_cold);
    if base_kept {
        let full = inh_key_from_base(
            recorded_base,
            [cpinh.dx, cpinh.dy, cpinh.rigid[0], cpinh.rigid[1]],
            [cp_cold.scroll_dy_err, cp_cold.scroll_rigid_err],
            cp_cold.snap_shift_int,
            [cp_cold.snap_steady[0], cp_cold.snap_contain[0], 0.0, 0.0],
            cp_cold.group_rect,
            cp_clips.0,
            cp_clips.1,
            cp_cold.fade_origin,
            cp_cold.paint_fade_origin,
        );
        #[cfg(debug_assertions)]
        {
            let cp_mod = inh::resolve_inh_mod(cpinh, inh_mods);
            let mut cold = *cp_cold;
            cold.first_fade = 1.0;
            debug_assert_eq!(
                (full, recorded_base),
                inh_keys_for_in(
                    tree,
                    has_sticky,
                    sticky_frame,
                    pixel_snap,
                    idx,
                    cpinh,
                    cp_mod,
                    cp_clips,
                    &cold,
                    cold == InhCold::DEFAULT,
                ),
                "paint shift: node {idx} kept inh_base diverged from inh_keys_for",
            );
        }
        (full, recorded_base)
    } else if cp_cold.first_fade.to_bits() == 1.0_f32.to_bits() {
        let cp_mod = inh::resolve_inh_mod(cpinh, inh_mods);
        let is_default = cpinh.cold == 0;
        debug_assert!(!is_default || *cp_cold == InhCold::DEFAULT);
        inh_keys_for_in(
            tree,
            has_sticky,
            sticky_frame,
            pixel_snap,
            idx,
            cpinh,
            cp_mod,
            cp_clips,
            cp_cold,
            is_default,
        )
    } else {
        let cp_mod = inh::resolve_inh_mod(cpinh, inh_mods);
        let mut cold = *cp_cold;
        cold.first_fade = 1.0;
        inh_keys_for_in(
            tree,
            has_sticky,
            sticky_frame,
            pixel_snap,
            idx,
            cpinh,
            cp_mod,
            cp_clips,
            &cold,
            cold == InhCold::DEFAULT,
        )
    }
}

#[cold]
#[inline(never)]
pub(super) fn store_shifted_clips_spill(
    h: &mut Inh,
    parent_idx: Option<usize>,
    parent_cid: u16,
    (cur_c, cur_pc): ([f32; 4], [f32; 4]),
    has_spill: bool,
    inh_scratch: &[Inh],
    inh_clips: &mut Vec<([f32; 4], [f32; 4])>,
    inh_cold: &mut Vec<InhCold>,
) {
    let mut cur_cold = if h.cold == 0 {
        InhCold::DEFAULT
    } else {
        inh_cold[h.cold as usize - 1]
    };
    h.clip_id = inh::store_inh_clips_into(inh_clips, parent_cid, cur_c, cur_pc, &mut cur_cold);
    if has_spill || h.clip_id == inh::CLIP_OVERFLOW {
        h.cold = intern_inh_cold_with_parent(parent_idx, inh_scratch, inh_cold, &cur_cold, true);
    }
}

#[inline]
pub(super) fn update_shifted_clips(
    h: &mut Inh,
    old_h: Inh,
    parent_idx: Option<usize>,
    parent_cid: u16,
    is_sib_root: bool,
    in_layer: bool,
    has_clip: bool,
    new_drawn: [f32; 4],
    s: f32,
    ps_flags: u16,
    idx: usize,
    plan: &ShiftPlan,
    tree: &TreeState,
    inh_scratch: &[Inh],
    inh_clips: &mut Vec<([f32; 4], [f32; 4])>,
    inh_cold: &mut Vec<InhCold>,
    prev_clips: &[([f32; 4], [f32; 4])],
    prev_cold: &[InhCold],
    last_no_spill_cold: &mut u32,
    last_off_clip: &mut (u16, u16),
    last_vis_clip: &mut (u16, bool, u16, u16),
) {
    let has_spill = cold_has_clip_spill(h.cold, inh_cold, last_no_spill_cold);
    let (cur_c, cur_pc, cache_ok) = if plan.mode == ShiftMode::Visible {
        let cache_ok =
            !has_spill && old_h.clip_id != inh::CLIP_OVERFLOW && parent_cid != inh::CLIP_OVERFLOW;
        if cache_ok
            && last_vis_clip.0 == old_h.clip_id
            && last_vis_clip.1 == in_layer
            && last_vis_clip.2 == parent_cid
        {
            h.clip_id = last_vis_clip.3;
            #[cfg(debug_assertions)]
            {
                let (mut c, mut pc) = inh::resolve_inh_clips(&old_h, prev_clips, prev_cold);
                layers::patch_visible_inh_clips(&mut c, &mut pc, plan, has_clip, in_layer);
                debug_assert_clip_eq(h.clip_id, (c, pc), inh_clips, inh_cold, "vis clip cache");
            }
            return;
        }
        let (mut c, mut pc) = inh::resolve_inh_clips(&old_h, prev_clips, prev_cold);
        layers::patch_visible_inh_clips(&mut c, &mut pc, plan, has_clip, in_layer);
        (c, pc, cache_ok)
    } else {
        let axes = offscreen_clip_axes(tree, idx, ps_flags);
        let cache_ok =
            !has_spill && !is_sib_root && axes.is_none() && parent_cid != inh::CLIP_OVERFLOW;
        if cache_ok && last_off_clip.0 == parent_cid {
            h.clip_id = last_off_clip.1;
            #[cfg(debug_assertions)]
            {
                let (lc, pc) =
                    inh::resolve_inh_clips(&inh_scratch[parent_idx.unwrap()], inh_clips, inh_cold);
                debug_assert_clip_eq(
                    h.clip_id,
                    (intersect(lc, pc), pc),
                    inh_clips,
                    inh_cold,
                    "off clip cache",
                );
            }
            return;
        }
        let (lc, mut pc) = if is_sib_root {
            (plan.outer_clip, plan.outer_paint_clip)
        } else {
            inh::resolve_inh_clips(&inh_scratch[parent_idx.unwrap()], inh_clips, inh_cold)
        };
        if let Some(axes) = axes {
            pc = axes.intersect(
                pc,
                [
                    new_drawn[0] * s,
                    new_drawn[1] * s,
                    (new_drawn[0] + new_drawn[2]) * s,
                    (new_drawn[1] + new_drawn[3]) * s,
                ],
            );
        }
        (intersect(lc, pc), pc, cache_ok)
    };
    if !has_spill
        && let Some(cid) = inh::store_inh_clips_inline(inh_clips, parent_cid, cur_c, cur_pc)
    {
        h.clip_id = cid;
        if cache_ok {
            if plan.mode == ShiftMode::Visible {
                *last_vis_clip = (old_h.clip_id, in_layer, parent_cid, cid);
            } else {
                *last_off_clip = (parent_cid, cid);
            }
        }
    } else {
        store_shifted_clips_spill(
            h,
            parent_idx,
            parent_cid,
            (cur_c, cur_pc),
            has_spill,
            inh_scratch,
            inh_clips,
            inh_cold,
        );
    }
}

#[cfg(debug_assertions)]
#[inline(always)]
fn debug_assert_clip_eq(
    cached_id: u16,
    expected: ([f32; 4], [f32; 4]),
    inh_clips: &[([f32; 4], [f32; 4])],
    inh_cold: &[InhCold],
    label: &str,
) {
    let actual = inh::resolve_inh_clips(
        &Inh {
            clip_id: cached_id,
            ..Inh::default()
        },
        inh_clips,
        inh_cold,
    );
    debug_assert_eq!(
        (actual.0.map(f32::to_bits), actual.1.map(f32::to_bits)),
        (expected.0.map(f32::to_bits), expected.1.map(f32::to_bits)),
        "{label}",
    );
}

#[cfg(debug_assertions)]
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub(super) fn debug_assert_child_key_eq(
    full: u64,
    base: u64,
    tree: &TreeState,
    has_sticky: bool,
    sticky_frame: &StickyFrameTable,
    pixel_snap: &pixel_snap::Glides,
    inh_mods: &[InhMod],
    inh_clips: &[([f32; 4], [f32; 4])],
    inh_cold: &[InhCold],
    idx: usize,
    cpinh: &Inh,
) {
    let cp_cold = if cpinh.cold == 0 {
        &InhCold::DEFAULT
    } else {
        &inh_cold[cpinh.cold as usize - 1]
    };
    debug_assert_eq!(
        (full, base),
        shifted_child_inh_keys(
            tree,
            has_sticky,
            sticky_frame,
            pixel_snap,
            inh_mods,
            inh_clips,
            inh_cold,
            idx,
            cpinh,
            cp_cold,
            base,
            true,
        ),
    );
}

#[cfg(debug_assertions)]
pub(super) struct PlainDebug<'a> {
    pub(super) has_hover: bool,
    pub(super) old_parent_h: Inh,
    pub(super) old_eff: (f32, u32),
    pub(super) sticky_frame: &'a StickyFrameTable,
    pub(super) pixel_snap: &'a pixel_snap::Glides,
    pub(super) inh_mods: &'a [InhMod],
}

/// Rebases a descendant subtree `d..sub_end` whose `HAS_OWN_INH_HANDLE`, `INNER_CLIP`,
/// `INNER_HOVER`, `HAS_LAYER`, and `INNER_ROUND` bits are all clear, reusing `parent_h`'s
/// `(cold, clip_id, mod_id)` handles and skipping per-node cold/clip/mod remaps and
/// `sync_own_inh_handle`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn rebase_plain_subtree(
    (i, o, d, sub_end): (usize, usize, usize, usize),
    (s, pow2): (f32, bool),
    fast_clean_child_key: bool,
    eff_op: Option<(f32, u32)>,
    parent_h: Inh,
    plan: &ShiftPlan,
    deltas: &reclip::RebaseDeltas,
    tree: &TreeState,
    geom: NodeGeom<'_>,
    scene: &Scene,
    inh_scratch: &mut [Inh],
    inh_clips: &[([f32; 4], [f32; 4])],
    inh_cold: &[InhCold],
    drawn: &mut [[f32; 4]],
    row_h: &[f32],
    k: &mut PaintKeep,
    origin_cache: &mut OriginCache,
    child_key_cache: &mut ChildKeyCache,
    #[cfg(debug_assertions)] dbg: PlainDebug<'_>,
) {
    let sub_cold = parent_h.cold;
    let sub_clip_id = parent_h.clip_id;
    let sub_mod_id = match eff_op {
        Some((_, new_mod)) => new_mod,
        None => parent_h.mod_id,
    };
    #[cfg(debug_assertions)]
    {
        if let Some((new_op, new_mod)) = eff_op {
            debug_assert_eq!(parent_h.opacity.to_bits(), new_op.to_bits());
            debug_assert_eq!(parent_h.mod_id, new_mod);
        } else if !dbg.has_hover && !plan.group_rect_moved && dbg.old_parent_h.cold == 0 {
            debug_assert_eq!(sub_cold, 0);
        }
    }
    let mut cached_clips: Option<([f32; 4], [f32; 4])> = None;

    for d2 in d..sub_end {
        let (idx, old_idx) = (i + d2, o + d2);
        let p = k.prev[old_idx];
        let mut ps = k.prev_shift[old_idx];
        let pr = p.parent_slot.wrapping_add(deltas.node_delta()) as usize;
        let old_h = k.inh[old_idx];
        #[cfg(debug_assertions)]
        {
            debug_assert_eq!(Some(pr), tree.node(idx).parent());
            debug_assert_eq!(ps.extra_flags & HAS_OWN_INH_HANDLE, 0);
            debug_assert_eq!(
                ps.flags & (INNER_CLIP | INNER_HOVER | HAS_LAYER | SELF_LAYER | INNER_ROUND),
                0,
            );
            debug_assert_eq!(
                (old_h.cold, old_h.clip_id, old_h.mod_id),
                (
                    dbg.old_parent_h.cold,
                    dbg.old_parent_h.clip_id,
                    dbg.old_parent_h.mod_id
                ),
                "paint shift: plain subtree node {idx} differs from old parent handles",
            );
            if eff_op.is_some() {
                debug_assert_eq!(old_h.opacity.to_bits(), dbg.old_eff.0.to_bits());
                debug_assert_eq!(old_h.mod_id, dbg.old_eff.1);
            }
        }

        let mut h = old_h;
        h.cold = sub_cold;
        h.clip_id = sub_clip_id;
        h.mod_id = sub_mod_id;
        if let Some((new_op, _)) = eff_op {
            h.opacity = new_op;
        }
        h.dx = shift_offset(h.dx, plan.ddx, s, pow2);
        h.rigid[0] = shift_offset(h.rigid[0], plan.ddx, s, pow2);
        h.dy = shift_offset(h.dy, plan.ddy, s, pow2);
        h.rigid[1] = shift_offset(h.rigid[1], plan.ddy, s, pow2);
        inh_scratch[idx] = h;

        let old_d = k.drawn[old_idx];
        drawn[idx] = if !h.snap_off() {
            let nx = if plan.ddx == 0.0 {
                old_d[0]
            } else if pow2 {
                old_d[0] + plan.ddx
            } else {
                grid(old_d[0] + plan.ddx, s)
            };
            let ny = if plan.ddy == 0.0 {
                old_d[1]
            } else if pow2 {
                old_d[1] + plan.ddy
            } else {
                grid(old_d[1] + plan.ddy, s)
            };
            [nx, ny, old_d[2], old_d[3]]
        } else {
            let rh = row_h.get(idx).copied().unwrap_or(-1.0);
            shift_drawn(
                old_d,
                &h,
                plan,
                s,
                pow2,
                (crate::runtime::motion::scene_access::SceneReadCtx::from_geom(tree, geom, scene), tree.node(idx), geom.h(tree.node(idx)), rh),
            )
        };

        ps.bounds = [
            ps.bounds[0] + plan.ddx_px,
            ps.bounds[1] + plan.ddy_px,
            ps.bounds[2] + plan.ddx_px,
            ps.bounds[3] + plan.ddy_px,
        ];
        ps.cull = [
            ps.cull[0] + plan.ddx_px,
            ps.cull[1] + plan.ddy_px,
            ps.cull[2] + plan.ddx_px,
            ps.cull[3] + plan.ddy_px,
        ];
        ps.inh_base ^= plan.growth_bottom_base_xor;
        let (o_new, new_origin_id) = origin_cache.resolve_no_err(
            ps.origin_id,
            &k.prev_shift_origins,
            &mut k.shift_origins,
            plan.ddx,
            plan.ddy,
            s,
            pow2,
        );
        let cp_origin = if fast_clean_child_key {
            o_new
        } else {
            let cpinh = inh_scratch[pr];
            [
                cpinh.dx,
                cpinh.dy + 0.0,
                cpinh.rigid[0],
                cpinh.rigid[1] + 0.0,
            ]
        };
        let cp_origin_bits = cp_origin.map(f32::to_bits);
        let new_inh = if let Some(full) =
            child_key_cache.get(ps.inh_base, cp_origin_bits, sub_cold, sub_clip_id)
        {
            full
        } else {
            let cp_cold = if sub_cold == 0 {
                &InhCold::DEFAULT
            } else {
                &inh_cold[sub_cold as usize - 1]
            };
            let full = if fast_clean_child_key {
                inh_key_from_base(
                    ps.inh_base,
                    cp_origin,
                    [cp_cold.scroll_dy_err, cp_cold.scroll_rigid_err],
                    cp_cold.snap_shift_int,
                    [
                        plan.outer_snap_steady_x,
                        plan.outer_snap_contain_x,
                        0.0,
                        0.0,
                    ],
                    plan.outer_group_rect,
                    plan.outer_clip,
                    plan.outer_paint_clip,
                    plan.outer_fade_origin,
                    plan.outer_paint_fade_origin,
                )
            } else {
                let cp_clips = *cached_clips
                    .get_or_insert_with(|| inh::resolve_inh_clips(&parent_h, inh_clips, inh_cold));
                inh_key_from_base(
                    ps.inh_base,
                    cp_origin,
                    [cp_cold.scroll_dy_err, cp_cold.scroll_rigid_err],
                    cp_cold.snap_shift_int,
                    [cp_cold.snap_steady[0], cp_cold.snap_contain[0], 0.0, 0.0],
                    cp_cold.group_rect,
                    cp_clips.0,
                    cp_clips.1,
                    cp_cold.fade_origin,
                    cp_cold.paint_fade_origin,
                )
            };
            child_key_cache.insert(ps.inh_base, cp_origin_bits, sub_cold, sub_clip_id, full);
            full
        };
        #[cfg(debug_assertions)]
        if !fast_clean_child_key {
            let mut cpinh = inh_scratch[pr];
            cpinh.dy += 0.0;
            cpinh.grow_rigid(0.0);
            debug_assert_child_key_eq(
                new_inh,
                ps.inh_base,
                tree,
                false,
                dbg.sticky_frame,
                dbg.pixel_snap,
                dbg.inh_mods,
                inh_clips,
                inh_cold,
                idx,
                &cpinh,
            );
        }
        ps.origin_id = new_origin_id;
        k.shift[idx] = ps;
        #[cfg(debug_assertions)]
        {
            let ph = inh_scratch[pr];
            debug_assert_eq!(
                (h.cold, h.clip_id, h.mod_id),
                (ph.cold, ph.clip_id, ph.mod_id),
                "paint shift: plain subtree node {idx} would require HAS_OWN_INH_HANDLE",
            );
        }
        k.recs[idx] = p.rebase_with_deltas(
            deltas,
            &k.prev_rec_extras,
            &mut k.rec_extras,
            pr as u32,
            new_inh,
            false,
        );
    }
}
