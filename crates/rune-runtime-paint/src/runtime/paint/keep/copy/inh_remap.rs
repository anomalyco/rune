//! Inherited side-table handle (`cold`, `clip_id`, `mod_id`) copy and remap helpers for
//! `PaintKeep` unshifted subtree and sibling bulk copies.

use super::super::{Inh, InhCold, PaintKeep, inh, shift, state};
use crate::runtime::types::TreeState;
use crate::runtime::paint::PaintSlotExt as _;

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub(super) fn remap_kept_inh_range_in_place(
    tree: &TreeState,
    paint: &mut state::PaintState,
    i: usize,
    o: usize,
    len: usize,
) -> bool {
    let state::PaintState { inh_scratch, inh_clips, inh_cold, inh_mods, keep, .. } = paint;
    let k = keep.or_insert();
    let (has_cold, has_clips, has_mods) =
        (!k.inh_cold.is_empty(), !k.inh_clips.is_empty(), !k.inh_mods.is_empty());
    if len == 0 || (!has_cold && !has_clips && !has_mods) {
        return false;
    }
    let (mut last_cold, mut last_clip, mut last_mod) = if o == i
        && k.last_same_topo
        && let Some(p) = tree.node(i).parent().filter(|&p| p < k.inh.len())
    {
        let (cur_p, prev_p) = (inh_scratch[p], k.inh[p]);
        let eq = parent_inh_handles_match(cur_p, prev_p, inh_cold, inh_clips, inh_mods, k);
        seed_parent_inh_remap(cur_p, prev_p, eq, k)
    } else {
        ((0u32, 0u32), (0u16, 0u16), (0u32, 0u32))
    };
    let mut clip_overflow = false;
    assert!(i + len <= inh_scratch.len() && i + len <= tree.slot_cap());
    for d in 0..len {
        let idx = i + d;
        if has_mods {
            let old_m = inh_scratch[idx].mod_id;
            if old_m != 0 {
                let mapped = if old_m == last_mod.0 {
                    last_mod.1
                } else if let Some(&cached) = k.mod_remap.get(old_m as usize - 1) && cached != 0 {
                    last_mod = (old_m, cached);
                    cached
                } else {
                    remap_inh_mod_miss(tree, inh_scratch, inh_mods, k, idx, old_m, &mut last_mod)
                };
                if mapped != old_m {
                    inh_scratch[idx].mod_id = mapped;
                }
            }
        }
        if has_cold {
            let old = inh_scratch[idx].cold;
            if old != 0 {
                let mapped = if old == last_cold.0 {
                    last_cold.1
                } else if let Some(&cached) = k.cold_remap.get(old as usize - 1) && cached != 0 {
                    let m = cached - 1;
                    last_cold = (old, m);
                    m
                } else {
                    remap_inh_cold_miss(tree, inh_scratch, inh_cold, k, (i, o, idx), old, &mut last_cold)
                };
                if mapped != old {
                    inh_scratch[idx].cold = mapped;
                }
            }
        }
        if has_clips {
            let old_cid = inh_scratch[idx].clip_id;
            if old_cid != inh::CLIP_DEFAULT && old_cid != inh::CLIP_OVERFLOW {
                if old_cid == last_clip.0 {
                    if last_clip.1 != old_cid {
                        inh_scratch[idx].clip_id = last_clip.1;
                    }
                } else if let Some(&cached) = k.clip_remap.get((old_cid - 1) as usize) && cached != 0 {
                    if cached != old_cid {
                        inh_scratch[idx].clip_id = cached;
                    }
                    last_clip = (old_cid, cached);
                } else {
                    let mut h = inh_scratch[idx];
                    clip_overflow |= remap_inh_clip_miss(tree, inh_scratch, inh_clips, inh_cold, k, idx, old_cid, &mut h, &mut last_clip);
                    if h.clip_id != old_cid {
                        inh_scratch[idx].clip_id = h.clip_id;
                    }
                    if h.cold != inh_scratch[idx].cold {
                        inh_scratch[idx].cold = h.cold;
                    }
                }
            }
        }
    }
    clip_overflow
}

#[cold]
#[inline(never)]
fn store_inh_cold_in(inh_cold: &mut Vec<InhCold>, parent_cold: u32, cold: InhCold) -> u32 {
    inh::store_inh_cold_in(inh_cold, parent_cold, &cold, true)
}

#[cold]
#[inline(never)]
pub(in crate::runtime::paint::keep) fn sync_own_inh_range(tree: &TreeState, inh_scratch: &[Inh], shift: &mut [shift::ShiftRec], start: usize, end: usize) {
    for idx in start..end {
        shift::sync_own_inh_handle(tree, inh_scratch, shift, idx, start);
    }
}

#[inline(always)]
pub(in crate::runtime::paint::keep) fn parent_inh_is_identity(paint: &state::PaintState, parent: usize) -> bool {
    let k = paint.keep.or_init();
    let (cur_p, prev_p) = (paint.inh_scratch[parent], k.inh[parent]);
    let eq = parent_inh_handles_match(cur_p, prev_p, &paint.inh_cold, &paint.inh_clips, &paint.inh_mods, k);
    parent_inh_identity(cur_p, prev_p, eq, &paint.inh_clips, k)
}

#[cfg(debug_assertions)]
fn debug_assert_inh_matches_parent(slice: &[Inh], cur_p: Inh, lo: usize, hi: usize, parent: usize) {
    for (d, h) in slice.iter().enumerate() {
        debug_assert_eq!(
            (h.cold, h.clip_id, h.mod_id),
            (cur_p.cold, cur_p.clip_id, cur_p.mod_id),
            "HAS_OWN_INH_HANDLE clear on subtree {lo}..{hi} but node {} differs from parent {parent}",
            lo + d,
        );
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn parent_inh_handles_match(
    cur_p: Inh,
    prev_p: Inh,
    inh_cold: &[InhCold],
    inh_clips: &[([f32; 4], [f32; 4])],
    inh_mods: &[inh::InhMod],
    k: &PaintKeep,
) -> (bool, bool, bool) {
    let cold_eq = if cur_p.cold == 0 || prev_p.cold == 0 {
        cur_p.cold == prev_p.cold
    } else {
        k.inh_cold
            .get(prev_p.cold as usize - 1)
            .zip(inh_cold.get(cur_p.cold as usize - 1))
            .is_some_and(|(a, b)| a.may_eq(b) && a == b)
    };
    let clip_eq = if cur_p.clip_id == inh::CLIP_DEFAULT || prev_p.clip_id == inh::CLIP_DEFAULT {
        cur_p.clip_id == prev_p.clip_id
    } else if cur_p.clip_id == inh::CLIP_OVERFLOW || prev_p.clip_id == inh::CLIP_OVERFLOW {
        cur_p.clip_id == prev_p.clip_id && cold_eq
    } else {
        k.inh_clips
            .get((prev_p.clip_id - 1) as usize)
            .zip(inh_clips.get((cur_p.clip_id - 1) as usize))
            .is_some_and(|(&(ac, apc), &(bc, bpc))| {
                ac.map(f32::to_bits) == bc.map(f32::to_bits)
                    && apc.map(f32::to_bits) == bpc.map(f32::to_bits)
            })
    };
    let mod_eq = if cur_p.mod_id == 0 || prev_p.mod_id == 0 {
        cur_p.mod_id == prev_p.mod_id
    } else {
        k.inh_mods
            .get(prev_p.mod_id as usize - 1)
            .zip(inh_mods.get(cur_p.mod_id as usize - 1))
            .is_some_and(|(a, b)| a.eq_bits(b))
    };
    (cold_eq, clip_eq, mod_eq)
}

#[inline(always)]
fn parent_inh_identity(
    cur_p: Inh,
    prev_p: Inh,
    (cold_eq, clip_eq, mod_eq): (bool, bool, bool),
    inh_clips: &[([f32; 4], [f32; 4])],
    k: &PaintKeep,
) -> bool {
    !k.prev_inh_mods_mutated
        && cold_eq
        && cur_p.cold == prev_p.cold
        && clip_eq
        && cur_p.clip_id == prev_p.clip_id
        && cur_p.clip_id != inh::CLIP_OVERFLOW
        && mod_eq
        && cur_p.mod_id == prev_p.mod_id
        && inh_clips.len() + 1 < inh::CLIP_OVERFLOW as usize
        && k.inh_clips.len() + 1 < inh::CLIP_OVERFLOW as usize
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn seed_parent_inh_remap(
    cur_p: Inh,
    prev_p: Inh,
    (cold_eq, clip_eq, mod_eq): (bool, bool, bool),
    k: &mut PaintKeep,
) -> ((u32, u32), (u16, u16), (u32, u32)) {
    let last_cold = if cold_eq && prev_p.cold != 0 {
        if let Some(enc) = cur_p.cold.checked_add(1)
            && let Some(slot) = k.cold_remap.get_mut(prev_p.cold as usize - 1)
        {
            *slot = enc;
        }
        (prev_p.cold, cur_p.cold)
    } else {
        (0, 0)
    };
    let last_clip = if clip_eq && prev_p.clip_id != inh::CLIP_DEFAULT && prev_p.clip_id != inh::CLIP_OVERFLOW {
        if let Some(slot) = k.clip_remap.get_mut((prev_p.clip_id - 1) as usize) {
            *slot = cur_p.clip_id;
        }
        (prev_p.clip_id, cur_p.clip_id)
    } else {
        (0, 0)
    };
    let last_mod = if mod_eq && prev_p.mod_id != 0 {
        if let Some(slot) = k.mod_remap.get_mut(prev_p.mod_id as usize - 1) {
            *slot = cur_p.mod_id;
        }
        (prev_p.mod_id, cur_p.mod_id)
    } else {
        (0, 0)
    };
    (last_cold, last_clip, last_mod)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn remap_inh_mod_miss(
    tree: &TreeState,
    inh_scratch: &[Inh],
    inh_mods: &mut Vec<inh::InhMod>,
    k: &mut PaintKeep,
    idx: usize,
    old_m: u32,
    last_mod: &mut (u32, u32),
) -> u32 {
    let parent_mod = tree.node(idx).parent().map_or(0, |pr| inh_scratch[pr].mod_id);
    let m = inh::store_inh_mod_in(inh_mods, parent_mod, k.inh_mods[old_m as usize - 1]);
    if let Some(slot) = k.mod_remap.get_mut(old_m as usize - 1) { *slot = m; }
    *last_mod = (old_m, m);
    m
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn remap_inh_cold_miss(
    tree: &TreeState,
    inh_scratch: &[Inh],
    inh_cold: &mut Vec<InhCold>,
    k: &mut PaintKeep,
    (i, o, idx): (usize, usize, usize),
    old: u32,
    last_cold: &mut (u32, u32),
) -> u32 {
    let m = if (old as usize) <= k.cold_remap.len() {
        shift::remap_kept_inh_cold_uncached(tree, inh_scratch, inh_cold, k, (i, o, idx), old, last_cold)
    } else {
        shift::remap_kept_inh_cold_one(tree, inh_scratch, inh_cold, k, (i, o, idx), old, last_cold)
    };
    if let Some(enc) = m.checked_add(1)
        && let Some(slot) = k.cold_remap.get_mut(old as usize - 1)
    {
        *slot = enc;
    }
    m
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn remap_inh_clip_miss(
    tree: &TreeState,
    inh_scratch: &[Inh],
    inh_clips: &mut Vec<([f32; 4], [f32; 4])>,
    inh_cold: &mut Vec<InhCold>,
    k: &mut PaintKeep,
    idx: usize,
    old_cid: u16,
    h: &mut Inh,
    last_clip: &mut (u16, u16),
) -> bool {
    let (c, pc) = k.inh_clips[(old_cid - 1) as usize];
    let parent_cid = tree.node(idx).parent().map_or(inh::CLIP_DEFAULT, |pr| inh_scratch[pr].clip_id);
    if let Some(new_cid) = inh::store_inh_clips_inline(inh_clips, parent_cid, c, pc) {
        h.clip_id = new_cid;
        if let Some(slot) = k.clip_remap.get_mut((old_cid - 1) as usize) {
            *slot = new_cid;
        }
        *last_clip = (old_cid, new_cid);
        false
    } else {
        let cur_c = h.cold;
        let mut cur_cold = cur_c.checked_sub(1).and_then(|ci| inh_cold.get(ci as usize)).copied().unwrap_or(InhCold::DEFAULT);
        let new_cid = inh::store_inh_clips_into(inh_clips, parent_cid, c, pc, &mut cur_cold);
        h.clip_id = new_cid;
        h.cold = store_inh_cold_in(inh_cold, cur_c, cur_cold);
        true
    }
}

#[allow(clippy::too_many_arguments)]
fn copy_and_remap_inh<const HAS_COLD: bool, const HAS_CLIPS: bool, const HAS_MODS: bool>(
    tree: &TreeState,
    inh_scratch: &mut [Inh],
    inh_clips: &mut Vec<([f32; 4], [f32; 4])>,
    inh_cold: &mut Vec<InhCold>,
    inh_mods: &mut Vec<inh::InhMod>,
    k: &mut PaintKeep,
    i: usize,
    o: usize,
    len: usize,
    (last_cold, last_clip, last_mod): (&mut (u32, u32), &mut (u16, u16), &mut (u32, u32)),
) -> bool {
    let (mut lc, mut lcl, mut lm) = (*last_cold, *last_clip, *last_mod);
    let mut clip_overflow = false;
    assert!(i + len <= inh_scratch.len() && i + len <= tree.slot_cap() && o + len <= k.inh.len());
    for d in 0..len {
        let idx = i + d;
        let mut h = k.inh[o + d];
        if HAS_MODS {
            let old_m = h.mod_id;
            if old_m != 0 {
                h.mod_id = if old_m == lm.0 {
                    lm.1
                } else if let Some(&cached) = k.mod_remap.get(old_m as usize - 1) && cached != 0 {
                    lm = (old_m, cached);
                    cached
                } else {
                    remap_inh_mod_miss(tree, inh_scratch, inh_mods, k, idx, old_m, &mut lm)
                };
            }
        }
        if HAS_COLD {
            let old = h.cold;
            if old != 0 {
                h.cold = if old == lc.0 {
                    lc.1
                } else if let Some(&cached) = k.cold_remap.get(old as usize - 1) && cached != 0 {
                    let m = cached - 1;
                    lc = (old, m);
                    m
                } else {
                    remap_inh_cold_miss(tree, inh_scratch, inh_cold, k, (i, o, idx), old, &mut lc)
                };
            }
        }
        if HAS_CLIPS {
            let old_cid = h.clip_id;
            if old_cid != inh::CLIP_DEFAULT && old_cid != inh::CLIP_OVERFLOW {
                if old_cid == lcl.0 {
                    h.clip_id = lcl.1;
                } else if let Some(&cached) = k.clip_remap.get((old_cid - 1) as usize) && cached != 0 {
                    h.clip_id = cached;
                    lcl = (old_cid, cached);
                } else {
                    clip_overflow |= remap_inh_clip_miss(tree, inh_scratch, inh_clips, inh_cold, k, idx, old_cid, &mut h, &mut lcl);
                }
            }
        }
        inh_scratch[idx] = h;
    }
    (*last_cold, *last_clip, *last_mod) = (lc, lcl, lm);
    clip_overflow
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[allow(clippy::too_many_arguments)]
fn copy_and_remap_inh_dispatch(
    tree: &TreeState,
    inh_scratch: &mut [Inh],
    inh_clips: &mut Vec<([f32; 4], [f32; 4])>,
    inh_cold: &mut Vec<InhCold>,
    inh_mods: &mut Vec<inh::InhMod>,
    k: &mut PaintKeep,
    i: usize,
    o: usize,
    len: usize,
    (has_cold, has_clips, has_mods): (bool, bool, bool),
    last: (&mut (u32, u32), &mut (u16, u16), &mut (u32, u32)),
) -> bool {
    match (has_cold, has_clips, has_mods) {
        (true, true, false) => copy_and_remap_inh::<true, true, false>(tree, inh_scratch, inh_clips, inh_cold, inh_mods, k, i, o, len, last),
        (true, false, false) => copy_and_remap_inh::<true, false, false>(tree, inh_scratch, inh_clips, inh_cold, inh_mods, k, i, o, len, last),
        (false, true, false) => copy_and_remap_inh::<false, true, false>(tree, inh_scratch, inh_clips, inh_cold, inh_mods, k, i, o, len, last),
        (true, true, true) => copy_and_remap_inh::<true, true, true>(tree, inh_scratch, inh_clips, inh_cold, inh_mods, k, i, o, len, last),
        (true, false, true) => copy_and_remap_inh::<true, false, true>(tree, inh_scratch, inh_clips, inh_cold, inh_mods, k, i, o, len, last),
        (false, true, true) => copy_and_remap_inh::<false, true, true>(tree, inh_scratch, inh_clips, inh_cold, inh_mods, k, i, o, len, last),
        (false, false, true) => copy_and_remap_inh::<false, false, true>(tree, inh_scratch, inh_clips, inh_cold, inh_mods, k, i, o, len, last),
        (false, false, false) => {
            inh_scratch[i..i + len].copy_from_slice(&k.inh[o..o + len]);
            false
        }
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub(super) fn copy_and_remap_siblings_inh(
    tree: &TreeState,
    paint: &mut state::PaintState,
    parent: usize,
    i: usize,
    end: usize,
    own_inh_lo: usize,
    own_inh_hi: usize,
) -> bool {
    let state::PaintState { inh_scratch, inh_clips, inh_cold, inh_mods, keep, .. } = paint;
    let k = keep.or_insert();
    debug_assert!(k.both_dense_preorder());
    let active = (!k.inh_cold.is_empty(), !k.inh_clips.is_empty(), !k.inh_mods.is_empty());
    if !active.0 && !active.1 && !active.2 {
        inh_scratch[i..end].copy_from_slice(&k.inh[i..end]);
        return false;
    }
    let (cur_p, prev_p) = (inh_scratch[parent], k.inh[parent]);
    let eq = parent_inh_handles_match(cur_p, prev_p, inh_cold, inh_clips, inh_mods, k);
    let identity = parent_inh_identity(cur_p, prev_p, eq, inh_clips, k);
    let (mut last_cold, mut last_clip, mut last_mod) = seed_parent_inh_remap(cur_p, prev_p, eq, k);
    if !identity {
        copy_and_remap_inh_dispatch(
            tree, inh_scratch, inh_clips, inh_cold, inh_mods, k,
            i, i, end - i, active,
            (&mut last_cold, &mut last_clip, &mut last_mod),
        );
        return true;
    }
    if own_inh_lo == usize::MAX {
        inh_scratch[i..end].copy_from_slice(&k.inh[i..end]);
        #[cfg(debug_assertions)]
        debug_assert_inh_matches_parent(&inh_scratch[i..end], cur_p, i, end, parent);
        return false;
    }
    if own_inh_lo > i {
        inh_scratch[i..own_inh_lo].copy_from_slice(&k.inh[i..own_inh_lo]);
        #[cfg(debug_assertions)]
        debug_assert_inh_matches_parent(&inh_scratch[i..own_inh_lo], cur_p, i, own_inh_lo, parent);
    }
    let mut clip_overflow = false;
    let mut sib = own_inh_lo;
    while sib < own_inh_hi {
        let is_own = (k.prev_shift[sib].extra_flags & shift::HAS_OWN_INH_HANDLE) != 0;
        let run_start = sib;
        sib += k.subtree_len[sib] as usize;
        while sib < own_inh_hi
            && ((k.prev_shift[sib].extra_flags & shift::HAS_OWN_INH_HANDLE) != 0) == is_own
        {
            sib += k.subtree_len[sib] as usize;
        }
        if is_own {
            clip_overflow |= copy_and_remap_inh_dispatch(
                tree, inh_scratch, inh_clips, inh_cold, inh_mods, k,
                run_start, run_start, sib - run_start, active,
                (&mut last_cold, &mut last_clip, &mut last_mod),
            );
        } else {
            inh_scratch[run_start..sib].copy_from_slice(&k.inh[run_start..sib]);
            #[cfg(debug_assertions)]
            debug_assert_inh_matches_parent(&inh_scratch[run_start..sib], cur_p, run_start, sib, parent);
        }
    }
    if own_inh_hi < end {
        inh_scratch[own_inh_hi..end].copy_from_slice(&k.inh[own_inh_hi..end]);
        #[cfg(debug_assertions)]
        debug_assert_inh_matches_parent(&inh_scratch[own_inh_hi..end], cur_p, own_inh_hi, end, parent);
    }
    clip_overflow
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub(super) fn copy_and_remap_subtree_inh(tree: &TreeState, paint: &mut state::PaintState, i: usize, o: usize, len: usize) -> bool {
    let state::PaintState { inh_scratch, inh_clips, inh_cold, inh_mods, keep, .. } = paint;
    let k = keep.or_insert();
    let active = (!k.inh_cold.is_empty(), !k.inh_clips.is_empty(), !k.inh_mods.is_empty());
    if !active.0 && !active.1 && !active.2 {
        inh_scratch[i..i + len].copy_from_slice(&k.inh[o..o + len]);
        return false;
    }
    if len == 0 {
        return false;
    }
    let same_topo_parent = (o == i && k.last_same_topo)
        .then(|| tree.node(i).parent().filter(|&p| p < k.inh.len()))
        .flatten();
    let (identity, mut last_cold, mut last_clip, mut last_mod) = match same_topo_parent {
        Some(p) => {
            let (cur_p, prev_p) = (inh_scratch[p], k.inh[p]);
            let eq = parent_inh_handles_match(cur_p, prev_p, inh_cold, inh_clips, inh_mods, k);
            let id = parent_inh_identity(cur_p, prev_p, eq, inh_clips, k);
            let (lc, lcl, lm) = seed_parent_inh_remap(cur_p, prev_p, eq, k);
            (id, lc, lcl, lm)
        }
        None => (false, (0, 0), (0, 0), (0, 0)),
    };
    if identity && (k.prev_shift[o].extra_flags & shift::HAS_OWN_INH_HANDLE) == 0 {
        inh_scratch[i..i + len].copy_from_slice(&k.inh[o..o + len]);
        #[cfg(debug_assertions)]
        {
            let p = same_topo_parent.unwrap();
            debug_assert_inh_matches_parent(&inh_scratch[i..i + len], inh_scratch[p], i, i + len, p);
        }
        return false;
    }
    let overflow = copy_and_remap_inh_dispatch(
        tree, inh_scratch, inh_clips, inh_cold, inh_mods, k,
        i, o, len, active,
        (&mut last_cold, &mut last_clip, &mut last_mod),
    );
    overflow || !identity
}

#[inline]
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) fn seed_subtree_inh_remap(
    tree: &TreeState,
    inh_scratch: &[Inh],
    inh_cold: &[InhCold],
    inh_clips: &[([f32; 4], [f32; 4])],
    inh_mods: &[inh::InhMod],
    k: &mut PaintKeep,
    i: usize,
    o: usize,
) -> (bool, (u32, u32), (u16, u16), (u32, u32)) {
    let same_topo_parent = (o == i && k.last_same_topo)
        .then(|| tree.node(i).parent().filter(|&p| p < k.inh.len()))
        .flatten();
    match same_topo_parent {
        Some(p) => {
            let (cur_p, prev_p) = (inh_scratch[p], k.inh[p]);
            let eq = parent_inh_handles_match(cur_p, prev_p, inh_cold, inh_clips, inh_mods, k);
            let id = parent_inh_identity(cur_p, prev_p, eq, inh_clips, k);
            let (lc, lcl, lm) = seed_parent_inh_remap(cur_p, prev_p, eq, k);
            (id, lc, lcl, lm)
        }
        None => (false, (0, 0), (0, 0), (0, 0)),
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn copy_and_remap_inh_one(
    tree: &TreeState,
    inh_scratch: &mut [Inh],
    inh_clips: &mut Vec<([f32; 4], [f32; 4])>,
    inh_cold: &mut Vec<InhCold>,
    inh_mods: &mut Vec<inh::InhMod>,
    k: &mut PaintKeep,
    idx: usize,
    o_idx: usize,
    o_parent: Option<usize>,
    (has_cold, has_clips, has_mods): (bool, bool, bool),
    (last_cold, last_clip, last_mod): (&mut (u32, u32), &mut (u16, u16), &mut (u32, u32)),
) -> bool {
    let mut h = k.inh[o_idx];
    let mut clip_overflow = false;
    if has_mods && h.mod_id != 0 {
        let old_m = h.mod_id;
        h.mod_id = if old_m == last_mod.0 {
            last_mod.1
        } else if let Some(&cached) = k.mod_remap.get(old_m as usize - 1) && cached != 0 {
            *last_mod = (old_m, cached);
            cached
        } else {
            remap_inh_mod_miss(tree, inh_scratch, inh_mods, k, idx, old_m, last_mod)
        };
    }
    if has_cold && h.cold != 0 {
        let old = h.cold;
        h.cold = if old == last_cold.0 {
            last_cold.1
        } else if let Some(&cached) = k.cold_remap.get(old as usize - 1) && cached != 0 {
            let m = cached - 1;
            *last_cold = (old, m);
            m
        } else if let Some(op) = o_parent
            && let Some(p) = tree.parent_of(idx)
            && k.inh.get(op).is_some_and(|ph| ph.cold == old)
        {
            inh_scratch[p].cold
        } else {
            remap_inh_cold_miss(tree, inh_scratch, inh_cold, k, (usize::MAX, 0, idx), old, last_cold)
        };
    }
    if has_clips {
        let old_cid = h.clip_id;
        if old_cid != inh::CLIP_DEFAULT && old_cid != inh::CLIP_OVERFLOW {
            if old_cid == last_clip.0 {
                h.clip_id = last_clip.1;
            } else if let Some(&cached) = k.clip_remap.get((old_cid - 1) as usize) && cached != 0 {
                h.clip_id = cached;
                *last_clip = (old_cid, cached);
            } else {
                clip_overflow |= remap_inh_clip_miss(tree, inh_scratch, inh_clips, inh_cold, k, idx, old_cid, &mut h, last_clip);
            }
        }
    }
    inh_scratch[idx] = h;
    clip_overflow
}
