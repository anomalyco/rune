//! Outlined sparse-slot subtree copy fallback for `PaintKeep::keep_copy`.
//!
//! Invoked strictly when `len > 1` and either the current or previous frame does not occupy
//! contiguous dense pre-order slots (`!k.subtrees_dense_preorder(len)`). Walks `i`'s same-band
//! subtree in pre-order via [`SameBandSubtree`], pairing each slot `c` with its previous slot via
//! `k.last_same_topo` / `k.old[c]` without heap allocation.

#![forbid(unsafe_code)]

use crate::runtime::RuntimeCore;
use crate::runtime::paint::helpers::SameBandSubtree;
use crate::runtime::paint::{PaintSlotExt as _, inh, state};
use crate::runtime::types::TreeState;

use super::super::{KeepBases, NONE, PaintRec, RANGE_STD_MASK, reclip, shift};
use super::inh_remap;

#[inline]
fn sync_own_inh_subtree(
    tree: &TreeState,
    inh_scratch: &[inh::Inh],
    shift_recs: &mut [shift::ShiftRec],
    idx: usize,
    root: usize,
) {
    if (shift_recs[idx].extra_flags & shift::HAS_OWN_INH_HANDLE) != 0 {
        return;
    }
    let (pc, pcl, pm) = tree.parent_of(idx).map_or((0, inh::CLIP_DEFAULT, 0), |p| {
        let ph = inh_scratch[p];
        (ph.cold, ph.clip_id, ph.mod_id)
    });
    let h = inh_scratch[idx];
    if h.cold == pc && h.clip_id == pcl && h.mod_id == pm {
        return;
    }
    let mut cur = Some(idx);
    while let Some(u) = cur {
        if (shift_recs[u].extra_flags & shift::HAS_OWN_INH_HANDLE) != 0 {
            break;
        }
        shift_recs[u].extra_flags |= shift::HAS_OWN_INH_HANDLE;
        if u == root {
            break;
        }
        cur = tree.parent_of(u);
    }
}

#[cold]
#[inline(never)]
#[cfg_attr(not(debug_assertions), allow(unused_variables, unused_assignments))]
pub(super) fn copy_kept_subtree(
    rt: &mut RuntimeCore,
    i: usize,
    o: usize,
    len: usize,
    r: PaintRec,
    bases: KeepBases,
) {
    let RuntimeCore { tree, paint, scroll, text, .. } = rt;
    let state::PaintState {
        drawn,
        drawn_scale,
        seen,
        spatial,
        inh_scratch,
        inh_clips,
        inh_cold,
        inh_mods,
        keep,
        ..
    } = paint;
    let k = keep.or_insert();
    let slot_cap = drawn.len();
    let same_topo = k.last_same_topo;
    let has_sticky = tree.has_sticky;
    let has_true_outline = (k.prev_shift[o].extra_flags & shift::HAS_TRUE_OUTLINE) != 0;
    let active = (!k.inh_cold.is_empty(), !k.inh_clips.is_empty(), !k.inh_mods.is_empty());
    let has_inh_side = active.0 || active.1 || active.2;
    let (identity, mut last_cold, mut last_clip, mut last_mod) = if has_inh_side {
        inh_remap::seed_subtree_inh_remap(tree, inh_scratch, inh_cold, inh_clips, inh_mods, k, i, o)
    } else {
        (true, (0, 0), (0, 0), (0, 0))
    };
    let skip_remap_all =
        has_inh_side && identity && (k.prev_shift[o].extra_flags & shift::HAS_OWN_INH_HANDLE) == 0;
    let root_starts = if (r.range_mask & RANGE_STD_MASK) != 0 {
        r.extra_starts(&k.prev_rec_extras)
    } else {
        [0; 7]
    };
    let deltas = reclip::RebaseDeltas::new(r.inst_start, root_starts, bases, o, i);
    let mut sub = SameBandSubtree::new(tree, i);
    let mut visited = 0usize;
    let mut max_hi = k.hi;
    while let Some(c) = sub.next(tree) {
        let o_c = if same_topo { c } else { k.old[c] as usize };
        debug_assert_ne!(o_c, NONE as usize, "sparse keep_copy encountered unmatched slot {c}");
        if has_true_outline {
            let node = tree.node(c);
            if node.text().is_some() {
                text.keep_outline_moving(node.id.0);
            }
        }
        drawn[c] = k.drawn[o_c];
        spatial.copy_kept_node_sid_one(c, o_c, slot_cap);
        if !k.drawn_scale.is_empty() {
            let sc = k.drawn_scale[o_c];
            if !drawn_scale.is_empty() || sc.to_bits() != 1.0_f32.to_bits() {
                if drawn_scale.is_empty() {
                    drawn_scale.resize(slot_cap, 1.0);
                }
                drawn_scale[c] = sc;
            }
        } else if !drawn_scale.is_empty() {
            drawn_scale[c] = 1.0;
        }
        seen.set(c, k.seen.get(o_c).copied().unwrap_or(false));
        k.copy_scene_stamp_one(c, o_c);
        let need_sync = if !has_inh_side || skip_remap_all {
            inh_scratch[c] = k.inh[o_c];
            false
        } else {
            let o_parent = (c != i)
                .then(|| tree.parent_of(c))
                .flatten()
                .map(|p| if same_topo { p } else { k.old[p] as usize });
            let overflow = inh_remap::copy_and_remap_inh_one(
                tree,
                inh_scratch,
                inh_clips,
                inh_cold,
                inh_mods,
                k,
                c,
                o_c,
                o_parent,
                active,
                (&mut last_cold, &mut last_clip, &mut last_mod),
            );
            overflow || !identity
        };
        if has_sticky {
            scroll.sticky_frame.copy_range_from_cached(c, o_c, 1, &k.sticky_frame, &mut k.sticky_remap);
        }
        k.shift[c] = k.prev_shift[o_c];
        if need_sync {
            sync_own_inh_subtree(tree, inh_scratch, &mut k.shift, c, i);
        }
        k.remap_shift_origins_range(c, 1);
        let parent_slot = tree.parent_of(c).map_or(NONE, |pr| pr as u32);
        let prev_rec = k.prev[o_c];
        k.recs[c] = prev_rec.rebase_with_deltas(
            &deltas,
            &k.prev_rec_extras,
            &mut k.rec_extras,
            parent_slot,
            prev_rec.inh,
            false,
        );
        max_hi = max_hi.max(c + 1);
        visited += 1;
    }
    debug_assert_eq!(visited, len, "sparse keep_copy visited count mismatch at root {i}");
    k.hi = max_hi;
    if has_true_outline {
        k.has_outlines = true;
    }
}
