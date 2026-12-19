//! Span-assisted `old[i]` matching and clean-subtree interior skipping for Step 1 & Step 2 of
//! [`super::incremental::walk_cached`].

use rune_motion::NodeId;

use super::buf::CachedNode;
use super::{
    F_EMITTED, F_HAD_TAIL_CHILD, F_SUB_CARET, F_SUB_INNER_TF, F_SUB_MASK, F_SUB_REL,
    F_SUB_SCROLLER, F_SUB_STICKY_OR_CLIP, F_SUB_VIRTUAL, F_SUB_WATCH_OR_DYN, WalkCache,
};
use crate::runtime::memo_reuse::A11yReusedSpan;
use crate::runtime::semantic::SemanticView;
use crate::runtime::{HashMap, Node};

/// Maximum number of `prev.nodes` indices outside `A11yReusedSpan`s scanned linearly before
/// lazily materializing `WalkCache::by_id`.
const UNCLAIMED_SCAN_LIMIT: usize = 64;

/// Summary flags that unconditionally prevent skipping a subtree's Step 1 interior scan.
const SKIP_BLOCK_FLAGS: u16 =
    F_HAD_TAIL_CHILD | F_SUB_WATCH_OR_DYN | F_SUB_SCROLLER | F_SUB_STICKY_OR_CLIP;

/// Pre-marks `tail_anc` for every exiting node and every non-preorder tail node (`present_len..`)
/// along with their ancestor chains so Step 1 knows before entering any subtree whether it owns
/// exiting or tail descendants.
#[doc(hidden)] pub fn premark_tail_anc(
    view: SemanticView<'_>,
    _nodes: &[Node],
    has_exiting: bool,
    tail_anc: &mut [bool],
) {
    let mark = |mut idx: usize, tail_anc: &mut [bool]| {
        while !tail_anc[idx] {
            tail_anc[idx] = true;
            let Some(p) = view.node(idx).parent() else {
                break;
            };
            idx = p;
        }
    };
    if view.topo_is_synced() {
        for j in view.exiting_slots() {
            mark(j, tail_anc);
        }
    } else if !view.is_preorder() {
        for j in view.present_len()..view.nodes().len() {
            mark(j, tail_anc);
        }
    }
    if has_exiting {
        for &id in view.exiting_ids() {
            if let Some(j) = view.index_of_id(id)
                && j < tail_anc.len()
            {
                mark(j, tail_anc);
            }
        }
    }
}

/// Returns whether `spans` are strictly ordered and disjoint in `old_start` with at most
/// [`UNCLAIMED_SCAN_LIMIT`] indices of `prev_len` left uncovered, enabling zero-allocation gap
/// scanning instead of building `WalkCache::by_id`.
#[inline]
#[doc(hidden)] pub fn can_scan_unclaimed_gaps(spans: &[A11yReusedSpan], prev_len: usize) -> bool {
    if spans.is_empty() {
        return false;
    }
    let mut covered = 0usize;
    let mut prev_end = 0u32;
    for s in spans {
        if s.old_start < prev_end {
            return false;
        }
        let Some(end) = s.old_start.checked_add(s.len) else {
            return false;
        };
        if end as usize > prev_len {
            return false;
        }
        prev_end = end;
        covered += s.len as usize;
    }
    prev_len.saturating_sub(covered) <= UNCLAIMED_SCAN_LIMIT
}

#[inline]
fn find_in_unclaimed_gaps(
    prev_nodes: &[CachedNode],
    spans: &[A11yReusedSpan],
    target: NodeId,
) -> Option<usize> {
    let mut pos = 0usize;
    for s in spans {
        let os = s.old_start as usize;
        for (off, r) in prev_nodes[pos..os].iter().enumerate() {
            if r.id == target {
                return Some(pos + off);
            }
        }
        pos = os + s.len as usize;
    }
    for (off, r) in prev_nodes[pos..].iter().enumerate() {
        if r.id == target {
            return Some(pos + off);
        }
    }
    None
}

/// Matches current node `i` (`id`) to its index in `prev_nodes`, checking active
/// [`A11yReusedSpan`]s, the monotonic `cursor`, and (when few old slots sit outside reused spans)
/// unclaimed old gaps before lazily building `by_id`.
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn match_old_index(
    prev_nodes: &[CachedNode],
    reused_spans: &[A11yReusedSpan],
    unclaimed_small: bool,
    span_cursor: &mut usize,
    cursor: &mut usize,
    by_id: &mut HashMap<NodeId, u32>,
    i: usize,
    id: NodeId,
) -> Option<usize> {
    while *span_cursor < reused_spans.len()
        && (reused_spans[*span_cursor].new_start + reused_spans[*span_cursor].len) as usize <= i
    {
        *span_cursor += 1;
    }
    if *span_cursor < reused_spans.len() {
        let sp = reused_spans[*span_cursor];
        if i >= sp.new_start as usize {
            let o = sp.old_start as usize + (i - sp.new_start as usize);
            if prev_nodes.get(o).is_some_and(|r| r.id == id) {
                *cursor = o + 1;
                return Some(o);
            }
        }
    }
    if prev_nodes.get(*cursor).is_some_and(|r| r.id == id) {
        let o = *cursor;
        *cursor = o + 1;
        return Some(o);
    }
    if unclaimed_small {
        let found = find_in_unclaimed_gaps(prev_nodes, reused_spans, id);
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
    #[doc(hidden)] pub present_len: usize,
    #[doc(hidden)] pub same_topology: bool,
    #[doc(hidden)] pub modal_clean: bool,
    #[doc(hidden)] pub relations_dirty: bool,
    #[doc(hidden)] pub caret_dirty: bool,
    #[doc(hidden)] pub tree_changed: bool,
    #[doc(hidden)] pub gens_clean: bool,
    #[doc(hidden)] pub drawn_gen_same: bool,
    #[doc(hidden)] pub drawn_scale_empty: bool,
}

/// Attempts to skip Step 1 (and later Step 2) over the interior `(i + 1)..(i + len)` of a clean
/// reused subtree rooted at `i` (matched to `o` inside `span`). Returns `Some(len)` on success
/// after bulk-filling `cache`'s Step 1 arrays and pushing `(i, i + len)` onto
/// `cache.skipped_ranges_scratch`.
#[allow(clippy::too_many_arguments)]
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

#[doc(hidden)] pub fn try_skip_interior(
    view: SemanticView<'_>,
    _nodes: &[Node],
    cache: &mut WalkCache,
    ctx: &SkipCtx,
    reused_spans: &[A11yReusedSpan],
    span_cursor: usize,
    i: usize,
    o: usize,
    child_s1: u8,
    child_shift: [f64; 2],
    has_non_contiguous: bool,
) -> Option<usize> {
    if reused_spans.is_empty()
        || !ctx.modal_clean
        || !ctx.gens_clean
        || !ctx.drawn_scale_empty
        || has_non_contiguous
        || cache.tail_anc[i]
    {
        return None;
    }
    let r = cache.prev.nodes[o];
    let len = (r.end as usize).saturating_sub(o);
    if len <= 1 || i + len > ctx.present_len {
        return None;
    }
    let boundary_ok = if view.topo_is_synced() && view.is_present(i) {
        next_present_after_subtree(view, i).unwrap_or(ctx.present_len) == i + len
    } else {
        i + len >= ctx.present_len || !view.contains_descendant(i, i + len)
    };
    if !boundary_ok {
        return None;
    }
    if (cache.node_flags[i] & (super::F_SUBTREE_GONE | super::F_VIRTUAL_LIST))
        != (r.flags & (super::F_SUBTREE_GONE | super::F_VIRTUAL_LIST))
        || (!cache.walk_clean[i] && view.node(i).elided.is_some())
    {
        return None;
    }
    // Verify that the interior `(i + 1)..(i + len)` lies inside a `box_clean` reused span
    // mapped contiguously to `(o + 1)..(o + len)` (even when root `i` itself shifted).
    let mut k = span_cursor;
    while k < reused_spans.len()
        && (reused_spans[k].new_start + reused_spans[k].len) as usize <= i + 1
    {
        k += 1;
    }
    let sp = *reused_spans.get(k)?;
    if !sp.box_clean
        || (sp.new_start as usize) > i + 1
        || ((sp.new_start + sp.len) as usize) < i + len
        || sp.old_start as usize + ((i + 1) - sp.new_start as usize) != o + 1
    {
        return None;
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
    if ctx.drawn_gen_same && same_shift && o == i {
        if ctx.same_topology {
            for k in 1..len {
                if view.node(i + k).epoch() != prev_nodes[o + k].epoch {
                    return None;
                }
            }
        } else {
            debug_assert!(
                (1..len).all(|k| view.node(i + k).epoch() == prev_nodes[o + k].epoch),
                "box_clean reused span interior epoch diverged"
            );
        }
    } else {
        let drawn = view.drawn();
        let prev_drawn = &cache.prev_drawn;
        if prev_drawn.len() != prev_nodes.len() || drawn.len() < i + len {
            return None;
        }
        if same_shift {
            for k in 1..len {
                let nj = i + k;
                let oj = o + k;
                let pr = &prev_nodes[oj];
                if view.node(nj).epoch() != pr.epoch {
                    return None;
                }
                if (pr.flags & super::F_SUBTREE_GONE) != 0 {
                    continue;
                }
                let dn = view.drawn_at(nj);
                let dp = prev_drawn[oj];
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
                let nj = i + k;
                let oj = o + k;
                let pr = &prev_nodes[oj];
                if view.node(nj).epoch() != pr.epoch {
                    return None;
                }
                if (pr.flags & super::F_SUBTREE_GONE) != 0 {
                    continue;
                }
                let dn = view.drawn_at(nj);
                let dp = prev_drawn[oj];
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
