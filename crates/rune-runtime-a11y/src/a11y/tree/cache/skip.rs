//! Dirty-tracker-assisted `old[i]` matching and clean-subtree interior skipping for Step 1 &
//! Step 2 of [`super::incremental::walk_cached`].

use rune_motion::NodeId;

use super::buf::CachedNode;
use super::{
    F_EMITTED, F_HAD_TAIL_CHILD, F_SUB_CARET, F_SUB_INNER_TF, F_SUB_MASK, F_SUB_REL,
    F_SUB_SCROLLER, F_SUB_STICKY_OR_CLIP, F_SUB_VIRTUAL, F_SUB_WATCH_OR_DYN, WalkCache,
};
use crate::dirty::{A11yDirtyTracker, DfsMap, UNMAPPED};
use crate::runtime::HashMap;
use crate::runtime::semantic::SemanticView;

/// Maximum number of previous slots outside clean mappings scanned linearly before lazily
/// materializing `WalkCache::by_id`.
pub(super) const UNCLAIMED_SCAN_LIMIT: usize = 64;

/// Summary flags that unconditionally prevent skipping a subtree's Step 1 interior scan.
const SKIP_BLOCK_FLAGS: u16 =
    F_HAD_TAIL_CHILD | F_SUB_WATCH_OR_DYN | F_SUB_SCROLLER | F_SUB_STICKY_OR_CLIP;

/// Pre-marks `tail_anc` (indexed by dense DFS position) for every exiting node and every
/// non-present tail node along with their ancestor chains so Step 1 knows before entering any
/// subtree whether it owns exiting or tail descendants.
#[doc(hidden)] pub fn premark_tail_anc(
    view: SemanticView<'_>,
    slot_to_dfs: &[u32],
    has_exiting: bool,
    tail_anc: &mut [bool],
) {
    let mark = |mut slot: usize, tail_anc: &mut [bool]| {
        while let Some(&raw) = slot_to_dfs.get(slot).filter(|&&d| d != UNMAPPED) {
            let d = raw as usize;
            if tail_anc[d] {
                break;
            }
            tail_anc[d] = true;
            let Some(p) = view.node(slot).parent() else {
                break;
            };
            slot = p;
        }
    };
    if view.topo_is_synced() {
        for j in view.exiting_slots() {
            mark(j, tail_anc);
        }
    } else if view.present_count() < view.live_len() {
        for (j, _) in view.walk_nodes() {
            if !view.is_present(j) {
                mark(j, tail_anc);
            }
        }
    }
    if has_exiting {
        for &id in view.exiting_ids() {
            if let Some(j) = view.index_of_id(id)
                && j < slot_to_dfs.len()
            {
                mark(j, tail_anc);
            }
        }
    }
}

/// Matches current slot `cur_slot` (`id`) to its dense DFS index in `prev_nodes`, checking
/// `dirty`, the monotonic `cursor`, and (when few old slots sit outside clean mappings) unclaimed
/// old gaps before lazily building `by_id`.
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn match_old_index(
    prev_nodes: &[CachedNode],
    prev_map: DfsMap<'_>,
    dirty: &A11yDirtyTracker,
    unclaimed_small: bool,
    cursor: &mut usize,
    by_id: &mut HashMap<NodeId, u32>,
    cur_slot: usize,
    id: NodeId,
) -> Option<usize> {
    if let Some(old_slot) = dirty.prev_slot(cur_slot)
        && let Some(o) = prev_map.dfs_of(old_slot)
        && prev_nodes.get(o).is_some_and(|r| r.id == id)
    {
        *cursor = o + 1;
        return Some(o);
    }
    if prev_nodes.get(*cursor).is_some_and(|r| r.id == id) {
        let o = *cursor;
        *cursor = o + 1;
        return Some(o);
    }
    if unclaimed_small {
        let found = dirty.find_unclaimed_old(prev_map.slot_cap(), |old_slot| {
            let o = prev_map.dfs_of(old_slot)?;
            (prev_nodes.get(o)?.id == id).then_some(o)
        });
        if let Some(o) = found {
            *cursor = o + 1;
        }
        return found;
    }
    if by_id.is_empty() {
        by_id.extend(
            prev_nodes
                .iter()
                .enumerate()
                .map(|(oi, r)| (r.id, oi as u32)),
        );
    }
    let found = by_id.get(&id).map(|&oi| oi as usize);
    if let Some(o) = found {
        *cursor = o + 1;
    }
    found
}

#[doc(hidden)] pub struct SkipCtx {
    #[doc(hidden)] pub present_count: usize,
    #[doc(hidden)] pub same_topology: bool,
    #[doc(hidden)] pub modal_clean: bool,
    #[doc(hidden)] pub relations_dirty: bool,
    #[doc(hidden)] pub caret_dirty: bool,
    #[doc(hidden)] pub tree_changed: bool,
    #[doc(hidden)] pub gens_clean: bool,
    #[doc(hidden)] pub drawn_gen_same: bool,
    #[doc(hidden)] pub drawn_scale_empty: bool,
}

#[inline]
fn next_present_after_subtree(view: SemanticView<'_>, mut cur: usize) -> Option<usize> {
    loop {
        let mut sib = view.next_sibling(cur);
        while let Some(s) = sib {
            if !view.is_slot_exiting(s) {
                return Some(s);
            }
            sib = view.next_sibling(s);
        }
        cur = view.node(cur).parent()?;
    }
}

/// Attempts to skip Step 1 (and later Step 2) over the interior `(i + 1)..(i + len)` (in dense
/// DFS order) of a clean reused subtree rooted at DFS `i` (matched to old DFS `o`). Returns
/// `Some(len)` on success after bulk-filling `cache`'s Step 1 arrays and pushing `(i, i + len)`
/// onto `cache.skipped_ranges_scratch`.
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn try_skip_interior(
    view: SemanticView<'_>,
    cache: &mut WalkCache,
    ctx: &SkipCtx,
    i: usize,
    o: usize,
    child_s1: u8,
    child_shift: [f64; 2],
    has_non_contiguous: bool,
) -> Option<usize> {
    if !cache.dirty.is_valid()
        || !ctx.modal_clean
        || !ctx.gens_clean
        || !ctx.drawn_scale_empty
        || has_non_contiguous
        || cache.tail_anc[i]
    {
        return None;
    }
    let cur_map = cache.next.dfs_map();
    let prev_map = cache.prev.dfs_map();
    let slot = cur_map.slot(i);
    let r = cache.prev.nodes[o];
    let len = (r.end as usize).saturating_sub(o);
    let present_limit = ctx.present_count.min(cur_map.len());
    if len <= 1 || i + len > present_limit {
        return None;
    }
    let boundary_slot = (i + len < present_limit).then(|| cur_map.slot(i + len));
    let boundary_ok = if view.topo_is_synced() && view.is_present(slot) {
        next_present_after_subtree(view, slot) == boundary_slot
    } else {
        boundary_slot.is_none_or(|bs| !view.contains_descendant(slot, bs))
    };
    if !boundary_ok {
        return None;
    }
    if (cache.node_flags[i] & (super::F_SUBTREE_GONE | super::F_VIRTUAL_LIST))
        != (r.flags & (super::F_SUBTREE_GONE | super::F_VIRTUAL_LIST))
        || (!cache.walk_clean[i] && view.node(slot).elided.is_some())
    {
        return None;
    }
    // Verify that the interior `(i + 1)..(i + len)` is `box_clean` and maps contiguously to
    // `(o + 1)..(o + len)` (even when root `i` itself shifted).
    if cur_map.identity && prev_map.identity {
        if !cache.dirty.range_maps_contiguously(i + 1, o + 1, len - 1, true, false) {
            return None;
        }
    } else {
        for k in 1..len {
            let ns = cur_map.slot(i + k);
            let os = prev_map.slot(o + k);
            if !cache.dirty.is_box_clean(ns) || cache.dirty.prev_slot(ns) != Some(os) {
                return None;
            }
            let n = view.node(ns);
            let pr = &cache.prev.nodes[o + k];
            if n.id != pr.id || n.epoch() != pr.epoch {
                return None;
            }
            let pd = cur_map.parent_dfs(n.parent())?;
            if pd < i || (i + k - pd) as u32 != pr.up {
                return None;
            }
        }
    }
    if child_s1 != r.child_s1
        || (r.flags & SKIP_BLOCK_FLAGS) != 0
        || (ctx.relations_dirty && (r.flags & F_SUB_REL) != 0)
        || (ctx.caret_dirty && (r.flags & F_SUB_CARET) != 0)
        || (ctx.tree_changed && (r.flags & F_SUB_VIRTUAL) != 0)
    {
        return None;
    }
    let old_child_shift = cache.prev.node_shift[o + 1];
    let same_shift = child_shift[0].to_bits() == old_child_shift[0].to_bits()
        && child_shift[1].to_bits() == old_child_shift[1].to_bits();
    if !same_shift && (r.flags & F_SUB_INNER_TF) != 0 {
        return None;
    }
    let prev_nodes = &cache.prev.nodes;
    let same_slot_span = (i == o && cur_map.identity && prev_map.identity)
        || (cur_map.dfs_to_slot[i..i + len] == prev_map.dfs_to_slot[o..o + len]);
    if ctx.drawn_gen_same && same_shift && same_slot_span {
        if ctx.same_topology {
            for k in 1..len {
                if view.node(cur_map.slot(i + k)).epoch() != prev_nodes[o + k].epoch {
                    return None;
                }
            }
        } else {
            debug_assert!(
                (1..len).all(|k| view.node(cur_map.slot(i + k)).epoch() == prev_nodes[o + k].epoch),
                "box_clean reused span interior epoch diverged"
            );
        }
    } else {
        let drawn = view.drawn();
        let prev_drawn = &cache.prev_drawn;
        if prev_drawn.len() != prev_map.slot_cap() || drawn.len() != cur_map.slot_cap() {
            return None;
        }
        if same_shift {
            for k in 1..len {
                let ns = cur_map.slot(i + k);
                let os = prev_map.slot(o + k);
                let pr = &prev_nodes[o + k];
                if view.node(ns).epoch() != pr.epoch {
                    return None;
                }
                if (pr.flags & super::F_SUBTREE_GONE) != 0 {
                    continue;
                }
                let dn = view.drawn_at(ns);
                let dp = prev_drawn[os];
                if dn[0].to_bits() != dp[0].to_bits()
                    || dn[1].to_bits() != dp[1].to_bits()
                    || dn[2].to_bits() != dp[2].to_bits()
                    || dn[3].to_bits() != dp[3].to_bits()
                {
                    return None;
                }
            }
        } else {
            for k in 1..len {
                let ns = cur_map.slot(i + k);
                let os = prev_map.slot(o + k);
                let pr = &prev_nodes[o + k];
                if view.node(ns).epoch() != pr.epoch {
                    return None;
                }
                if (pr.flags & super::F_SUBTREE_GONE) != 0 {
                    continue;
                }
                let dn = view.drawn_at(ns);
                let dp = prev_drawn[os];
                if dn[2].to_bits() != dp[2].to_bits()
                    || dn[3].to_bits() != dp[3].to_bits()
                    || (f64::from(dn[0]) + child_shift[0]).to_bits()
                        != (f64::from(dp[0]) + old_child_shift[0]).to_bits()
                    || (f64::from(dn[1]) + child_shift[1]).to_bits()
                        != (f64::from(dp[1]) + old_child_shift[1]).to_bits()
                {
                    return None;
                }
            }
        }
    }

    cache.end[i] = (i + len) as u32;
    cache.node_flags[i] |= r.flags & (F_SUB_MASK | F_SUB_INNER_TF);
    cache.own_clean[i + 1..i + len].fill(true);
    cache.content_clean[i + 1..i + len].fill(true);
    cache.walk_clean[i + 1..i + len].fill(true);
    for k in 1..len {
        let nj = i + k;
        let oj = o + k;
        let pr = &cache.prev.nodes[oj];
        cache.old[nj] = oj as u32;
        cache.end[nj] = (i + (pr.end as usize - o)) as u32;
        cache.geom_hashes.push(pr.geom_hash);
        cache.node_flags.push(pr.flags & !(F_EMITTED | F_HAD_TAIL_CHILD));
        cache.step1_flags.push(pr.child_s1);
        cache.child_shift.push(child_shift);
    }
    cache.skipped_ranges_scratch.push((i, i + len));
    Some(len)
}
