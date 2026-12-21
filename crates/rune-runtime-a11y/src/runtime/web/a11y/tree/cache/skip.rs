//! Dirty-tracker-assisted `match_old_index`, preorder subtree-end lookup, and clean-subtree skip
//! predicates for [`super::MirrorTreeCache`].
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use rune_motion::NodeId;

use super::super::super::helpers::takes_pointer;
use super::super::super::text::Inline;
use super::super::OWN_NONE;
use super::super::pose::MirrorPose;
use super::buf::{
    CachedWebNode, F_CLEARS_FLOW, F_DESC_ALWAYS_BLOCK, F_DESC_CARET, F_DESC_GROWTH, F_DESC_NO_REUSE, F_DESC_REL,
    F_DESC_VIRTUAL, F_END_INLINE_MASK, F_HAS_RELATION, F_INLINE_CANDIDATE, F_NON_CONTIG,
    F_NO_REUSE_MASK, F_POSITIONED_TEXT, F_SUBTREE_GONE, F_VIRTUAL_LIST, INH_PAGE_SELECT, NONE,
    OpenRec, WebInh,
};
use crate::dirty::{A11yDirtyTracker, DfsMap};
use crate::runtime::{HashMap, Node, RuntimeCore};
use crate::text::Language;

pub(super) const UNCLAIMED_SCAN_LIMIT: usize = 64;
const SMALL_COLLAPSED_LIMIT: usize = 16;

/// Whether node `k` has a strict ancestor whose Rune role is `tablist`. Items inside a
/// tablist can be lifted to the tablist's parent (its close buttons and other non-tab
/// children), so they must be emitted fresh against the current parent indices rather than
/// reused through a segment whose outer parent is the tablist itself.
#[inline]
#[doc(hidden)] pub fn has_tablist_ancestor(core: &RuntimeCore, mut k: usize) -> bool {
    let nodes = &core.tree.nodes;
    for _ in 0..nodes.len() {
        let Some(p) = nodes[k].parent().filter(|&p| p < nodes.len() && p != k) else { return false; };
        if nodes[p].role() == "tablist" { return true; }
        k = p;
    }
    false
}

#[inline]
#[doc(hidden)] pub fn is_descendant_of(nodes: &[Node], mut k: usize, anc: usize) -> bool {
    for _ in 0..nodes.len() {
        let Some(p) = nodes.get(k).and_then(Node::parent).filter(|&p| p < nodes.len() && p != k) else { return false; };
        if p == anc { return true; }
        k = p;
    }
    false
}

/// SlotTopo-backed exclusive DFS end for strict preorder walks, falling back to
/// `find_preorder_end_with` when SlotTopo is stale.
#[inline]
pub(super) fn find_preorder_end_dfs(
    core: &RuntimeCore,
    cur_map: DfsMap<'_>,
    d: usize,
    hint_len: Option<usize>,
) -> usize {
    let n = cur_map.len();
    let slot = cur_map.slot(d);
    if core.tree.topo_is_synced() && core.tree.exiting_slots().is_empty() {
        return core
            .tree
            .subtree_skip_next(slot)
            .and_then(|ns| cur_map.dfs_of(ns))
            .unwrap_or(n);
    }
    find_preorder_end_with(n, d, hint_len, |kd, ancd| {
        core.tree.contains_descendant(cur_map.slot(ancd), cur_map.slot(kd))
    })
}

#[inline]
fn find_preorder_end_with(n: usize, i: usize, hint_len: Option<usize>, is_desc: impl Fn(usize, usize) -> bool) -> usize {
    let next = i + 1;
    if next >= n || !is_desc(next, i) { return next; }
    if is_desc(n - 1, i) { return n; }
    if let Some(hl) = hint_len && hl >= 2 {
        let cand = i.saturating_add(hl);
        if cand < n && is_desc(cand - 1, i) && !is_desc(cand, i) {
            return cand;
        }
    }
    let (mut lo, mut hi) = (next + 1, n - 1);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if is_desc(mid, i) { lo = mid + 1; } else { hi = mid; }
    }
    lo
}

/// Computes node `i`'s strict-preorder subtree end in `O(depth)` (with hint) or `O(depth log N)`.
#[inline]
#[doc(hidden)] pub fn find_preorder_end(nodes: &[Node], i: usize, hint_len: Option<usize>) -> usize {
    find_preorder_end_with(nodes.len(), i, hint_len, |k, anc| is_descendant_of(nodes, k, anc))
}

/// Matches current slot `cur_slot` (`id`) against `prev_nodes` via `dirty` in `O(1)`, monotonic
/// cursor, and bounded linear scan over `<= 64` unclaimed old slots before building `by_id`.
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn match_old_index(
    prev_nodes: &[CachedWebNode],
    prev_map: DfsMap<'_>,
    dirty: &A11yDirtyTracker,
    unclaimed_small: bool,
    cursor: &mut usize,
    by_id_built: &mut bool,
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
        if let Some(o) = found { *cursor = o + 1; }
        return found;
    }
    if !*by_id_built {
        by_id.reserve(prev_nodes.len());
        for (oi, r) in prev_nodes.iter().enumerate() { by_id.insert(r.id, oi as u32); }
        *by_id_built = true;
    }
    let found = by_id.get(&id).map(|&oi| oi as usize);
    if let Some(o) = found { *cursor = o + 1; }
    found
}

#[inline]
fn has_index_in_range(sorted: &[usize], lo: usize, hi: usize) -> bool {
    if sorted.is_empty() || lo >= hi { return false; }
    let idx = sorted.partition_point(|&x| x < lo);
    sorted.get(idx).is_some_and(|&x| x < hi)
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct SkipCtx {
    #[doc(hidden)] pub same_topology: bool,
    #[doc(hidden)] pub tree_changed: bool,
    #[doc(hidden)] pub layout_changed: bool,
    #[doc(hidden)] pub text_fill_changed: bool,
    #[doc(hidden)] pub rels_dirty: bool,
    #[doc(hidden)] pub caret_dirty: bool,
    #[doc(hidden)] pub has_virtuals: bool,
    #[doc(hidden)] pub has_growth: bool,
    #[doc(hidden)] pub has_scale: bool,
    #[doc(hidden)] pub all_spatial_dirty: bool,
    #[doc(hidden)] pub strict_preorder: bool,
    #[doc(hidden)] pub root_lang: Option<Language>,
}

impl SkipCtx {
    #[inline]
    #[doc(hidden)] pub fn block_mask(&self) -> u32 {
        let mut m = F_DESC_ALWAYS_BLOCK;
        if self.rels_dirty { m |= F_DESC_REL; }
        if self.tree_changed { m |= F_DESC_VIRTUAL; }
        if self.caret_dirty { m |= F_DESC_CARET; }
        if self.has_growth { m |= F_DESC_GROWTH; }
        m
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub enum SkipVerdict {
    /// Cannot skip subtree `i` (descend normally).
    No,
    /// Skip entire subtree `i..i + len` without calling `step_mirror_pose` or `web_node_geom_hash`.
    SkipFast(usize),
    /// Interior `(i + 1)..(i + len)` is clean; caller may skip `i..i + len` if root `i` evaluates clean.
    CheckRoot(usize),
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn interior_span_clean(
    core: &RuntimeCore,
    prev_nodes: &[CachedWebNode],
    dirty: &A11yDirtyTracker,
    cur_map: DfsMap<'_>,
    prev_map: DfsMap<'_>,
    i: usize,
    o: usize,
    len: usize,
) -> bool {
    if cur_map.identity && prev_map.identity {
        return dirty.range_maps_contiguously(i + 1, o + 1, len - 1, true, true);
    }
    for k in 1..len {
        let ns = cur_map.slot(i + k);
        let os = prev_map.slot(o + k);
        if !dirty.is_box_clean(ns)
            || !dirty.is_local_xy_clean(ns)
            || dirty.prev_slot(ns) != Some(os)
        {
            return false;
        }
        let n = core.tree.node(ns);
        let pr = &prev_nodes[o + k];
        if n.id != pr.id || n.epoch() != pr.epoch {
            return false;
        }
        if cur_map
            .parent_dfs(n.parent())
            .is_none_or(|pd| pd < i || (i + k - pd) as u32 != pr.up)
        {
            return false;
        }
    }
    true
}

#[inline]
fn verify_small_collapsed(
    core: &RuntimeCore,
    cur_map: DfsMap<'_>,
    prev_nodes: &[CachedWebNode],
    i: usize,
    o: usize,
    len: usize,
    rels_dirty: bool,
) -> bool {
    for k in 1..len {
        let (jd, oj) = (i + k, o + k);
        let ns = cur_map.slot(jd);
        let (n, pr) = (core.tree.node(ns), &prev_nodes[oj]);
        if n.id != pr.id
            || n.epoch() != pr.epoch
            || cur_map.parent_dfs(n.parent()).map_or(0, |pd| jd.saturating_sub(pd) as u32) != pr.up
            || n.text_spec().is_some_and(|t| t.cold.live.is_some())
            || (rels_dirty && (pr.flags & F_HAS_RELATION) != 0)
            || !core.scene_contains_at(ns, n.id)
        {
            return false;
        }
    }
    true
}

#[inline]
fn would_join_inline(
    core: &RuntimeCore, slot: usize, n: &Node, prev_flags: u32, entering: WebInh,
    root_lang: Option<Language>, inline: Option<Inline>, new_items_len: usize,
) -> bool {
    (prev_flags & F_INLINE_CANDIDATE) != 0
        && inline.is_some_and(|l| {
            l.item + 1 == new_items_len
                && l.parent == n.parent()
                && n.text_spec().is_some_and(|spec| {
                    let page_sel = (entering.bits & INH_PAGE_SELECT) != 0
                        && !n.a11y.unselectable && !n.selection_off() && !takes_pointer(n);
                    let sel = spec.selectable || page_sel;
                    let nl = (!n.is_secure() && !n.in_secure())
                        .then(|| core.tree.tables.node_lang(n)).flatten().or(root_lang);
                    l.gap(core.node_target(slot), spec.style, spec.case(), sel, n.flow(), nl).is_some()
                })
        })
}

/// Decides whether subtree rooted at dense DFS `i` (matched to old DFS `o`) can be skipped
/// immediately (`SkipFast`), skipped pending a root `eval_web_node` check (`CheckRoot`), or must
/// be walked (`No`).
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn try_skip_subtree(
    core: &RuntimeCore,
    prev_nodes: &[CachedWebNode],
    prev_poses: &[MirrorPose],
    prev_root_pose: MirrorPose,
    dirty: &A11yDirtyTracker,
    cur_map: DfsMap<'_>,
    prev_map: DfsMap<'_>,
    spatial_dirty: &[usize],
    ends: &[usize],
    ctx: &SkipCtx,
    i: usize,
    o: usize,
    entering: WebInh,
    up_pose: MirrorPose,
    parent_is_virtual_list: bool,
    parent_is_growth: bool,
    inline: Option<Inline>,
    new_items_len: usize,
) -> SkipVerdict {
    let slot = cur_map.slot(i);
    let n = core.tree.node(slot);
    let prev_r = prev_nodes[o];
    let len = (prev_r.end as usize).saturating_sub(o);
    let dfs_len = cur_map.len();
    let end_escaped = if core.tree.topo_is_synced() && ctx.strict_preorder && core.tree.exiting_slots().is_empty() {
        core.tree
            .subtree_skip_next(slot)
            .and_then(|ns| cur_map.dfs_of(ns))
            .unwrap_or(dfs_len)
            != i + len
    } else {
        i + len < dfs_len && core.tree.contains_descendant(slot, cur_map.slot(i + len))
    };
    if len == 0
        || i + len > dfs_len
        || end_escaped
        || (len > 1 && !core.tree.contains_descendant(slot, cur_map.slot(i + len - 1)))
        || (!ctx.strict_preorder && ends[i] != i + len)
        || prev_r.id != n.id
        || prev_r.epoch != n.epoch()
        || prev_r.items_start == NONE
        || prev_r.inh != entering
        || (prev_r.flags & (F_NO_REUSE_MASK | F_NON_CONTIG)) != 0
        || has_tablist_ancestor(core, i)
    {
        return SkipVerdict::No;
    }
    if (prev_r.flags & F_SUBTREE_GONE) != 0 {
        let same_interior = len == 1
            || ctx.same_topology
            || interior_span_clean(core, prev_nodes, dirty, cur_map, prev_map, i, o, len);
        return if same_interior && prev_r.items_start == prev_r.items_end {
            SkipVerdict::SkipFast(len)
        } else {
            SkipVerdict::No
        };
    }
    if (prev_r.flags & ctx.block_mask()) != 0
        || ctx.all_spatial_dirty
        || has_index_in_range(spatial_dirty, i, i + len)
    {
        return SkipVerdict::No;
    }
    let interior_ok = if len == 1 {
        true
    } else if ctx.same_topology {
        !ctx.layout_changed && !ctx.text_fill_changed
    } else if !ctx.layout_changed
        && !ctx.text_fill_changed
        && interior_span_clean(core, prev_nodes, dirty, cur_map, prev_map, i, o, len)
    {
        true
    } else if !ctx.layout_changed
        && !ctx.text_fill_changed
        && len <= SMALL_COLLAPSED_LIMIT
        && prev_r.own_kind == OWN_NONE
        && prev_r.own_items_end == prev_r.items_end
        && verify_small_collapsed(core, cur_map, prev_nodes, i, o, len, ctx.rels_dirty)
    {
        true
    } else {
        false
    };
    if !interior_ok || would_join_inline(core, slot, n, prev_r.flags, entering, ctx.root_lang, inline, new_items_len) {
        return SkipVerdict::No;
    }
    let prev_up_pose = if prev_r.up != 0 {
        let Some(op) = o.checked_sub(prev_r.up as usize) else { return SkipVerdict::No; };
        prev_poses[op]
    } else {
        prev_root_pose
    };
    let root_span_clean = dirty.is_box_clean(slot)
        && dirty.is_local_xy_clean(slot)
        && dirty.prev_slot(slot) == Some(prev_map.slot(o));
    let became_virtual = ctx.has_virtuals
        && ctx.tree_changed
        && parent_is_virtual_list
        && !matches!(n.role(), "group" | "text")
        && n.a11y.set().is_none();
    let parent_elided = n.parent().is_some_and(|p| core.tree.node(p).elided.is_some());
    let stuck_now = core.tree.has_sticky && core.scroll.stuck.get(slot).is_some_and(|&s| s[0] != 0.0 || s[1] != 0.0);
    let growth_now = ctx.has_growth
        && (core.paint.row_dy_at(slot) != 0.0 || core.paint.row_dy_exact_at(slot) != 0.0 || core.paint.row_h_at(slot) >= 0.0);
    let scaled_now = ctx.has_scale && core.paint.drawn_scale_at(slot) != 1.0;
    if root_span_clean
        && up_pose == prev_up_pose
        && !ctx.layout_changed
        && !ctx.text_fill_changed
        && !(parent_is_growth && parent_is_virtual_list)
        && !became_virtual
        && !parent_elided
        && !stuck_now
        && !growth_now
        && !scaled_now
        && (prev_r.flags & F_POSITIONED_TEXT) == 0
        && !n.has_live_geometry()
        && (core.scene_is_all_resting() || core.scene_is_pose_settled(n.id))
    {
        SkipVerdict::SkipFast(len)
    } else {
        SkipVerdict::CheckRoot(len)
    }
}

/// Verified contiguous range of clean whole direct-child subtrees under one matched parent.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct SiblingRunSkip {
    #[doc(hidden)] pub run_len: usize,
    #[doc(hidden)] pub old_p: usize,
    #[doc(hidden)] pub p: usize,
    #[doc(hidden)] pub old_is: usize,
    #[doc(hidden)] pub old_ie: usize,
    #[doc(hidden)] pub old_outer_u32: u32,
    #[doc(hidden)] pub last_sib: usize,
    #[doc(hidden)] pub last_r: CachedWebNode,
    #[doc(hidden)] pub child_desc: u32,
    #[doc(hidden)] pub clears_flow: bool,
}

/// Attempts to skip an entire contiguous `box_clean && local_xy_clean` run of whole direct-child
/// subtrees `i..run_end` (in dense DFS order) of `parent_rec` in `O(depth)` when `parent_rec`'s
/// previous descendants carry no disqualifying `F_DESC_*` or `F_DESC_NO_REUSE` flags.
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn try_skip_sibling_run(
    core: &RuntimeCore,
    prev_nodes: &[CachedWebNode],
    prev_poses: &[MirrorPose],
    prev_items_len: usize,
    dirty: &A11yDirtyTracker,
    cur_map: DfsMap<'_>,
    prev_map: DfsMap<'_>,
    spatial_dirty: &[usize],
    ctx: &SkipCtx,
    parent_rec: &OpenRec,
    i: usize,
    o: usize,
    entering: WebInh,
    up_pose: MirrorPose,
    parent_is_virtual_list: bool,
    parent_is_growth: bool,
    inline: Option<Inline>,
) -> Option<SiblingRunSkip> {
    let p = parent_rec.node;
    let p_slot = cur_map.slot(p);
    let slot = cur_map.slot(i);
    if !ctx.strict_preorder
        || ctx.layout_changed
        || ctx.text_fill_changed
        || ctx.all_spatial_dirty
        || ctx.has_growth
        || ctx.has_scale
        || (parent_is_growth && parent_is_virtual_list)
        || !dirty.is_box_clean(slot)
        || !dirty.is_local_xy_clean(slot)
        || dirty.prev_slot(slot) != Some(prev_map.slot(o))
        || parent_rec.old_node == NONE
        || core.tree.node(p_slot).elided.is_some()
        || (core.tree.has_sticky && core.scroll.requests.has_keeps())
        || core.tree.node(p).role() == "tablist"
        || has_tablist_ancestor(core, p)
    {
        return None;
    }
    let old_p = parent_rec.old_node as usize;
    let prev_pr = *prev_nodes.get(old_p)?;
    let prev_p_end = prev_pr.end as usize;
    if prev_pr.items_start == NONE
        || (prev_pr.flags & F_NON_CONTIG) != 0
        || prev_poses[old_p] != up_pose
        || (parent_is_virtual_list && (prev_pr.flags & F_VIRTUAL_LIST) == 0)
    {
        return None;
    }
    if o <= old_p || o >= prev_p_end {
        return None;
    }
    let mut run_end = if cur_map.identity && prev_map.identity {
        dirty.clean_run_end(slot, parent_rec.end, true, true)
    } else if ctx.same_topology && !dirty.is_topo_dirty() && i == o {
        parent_rec.end
    } else {
        return None;
    };
    let desc_blocked = (prev_pr.child_desc & (ctx.block_mask() | F_DESC_NO_REUSE)) != 0;
    let first_dirty = if prev_pr.first_desc_flag == NONE {
        prev_p_end
    } else {
        old_p.saturating_add(prev_pr.first_desc_flag as usize)
    };
    if desc_blocked {
        let clean_len = first_dirty.saturating_sub(o);
        run_end = run_end.min(i.saturating_add(clean_len));
    }
    let run_len = run_end.saturating_sub(i);
    if run_len < 2 || run_end > cur_map.len() {
        return None;
    }
    let old_end = o.checked_add(run_len)?;
    if old_end > prev_p_end || old_end > prev_nodes.len() {
        return None;
    }
    let run_child_desc = if first_dirty >= old_end { 0 } else { prev_pr.child_desc };
    // Verify start and end align strictly with whole direct-child subtrees in both old and new trees.
    let first_r = prev_nodes[o];
    if core.tree.node(slot).parent() != Some(p_slot)
        || first_r.up == 0
        || o.checked_sub(first_r.up as usize) != Some(old_p)
        || run_end - 1 == p
        || !core.tree.contains_descendant(p_slot, cur_map.slot(run_end - 1))
        || (run_end < parent_rec.end && core.tree.node(cur_map.slot(run_end)).parent() != Some(p_slot))
        || (old_end < prev_p_end
            && (prev_nodes[old_end].up == 0 || old_end.checked_sub(prev_nodes[old_end].up as usize) != Some(old_p)))
    {
        return None;
    }
    if first_r.items_start == NONE
        || first_r.inh != entering
        || inline.is_some_and(|l| l.parent == Some(p_slot))
        || has_index_in_range(spatial_dirty, i, run_end)
    {
        return None;
    }
    let old_is = first_r.items_start as usize;
    if (prev_pr.own_items_end as usize) > old_is {
        return None;
    }
    let old_ie = if old_end == prev_p_end {
        prev_pr.items_end as usize
    } else {
        let s = prev_nodes[old_end].items_start;
        if s == NONE { return None; }
        s as usize
    };
    if old_ie < old_is || old_ie > prev_items_len {
        return None;
    }
    // Locate the final direct-child root inside `o..old_end` to recover trailing inline/flow state.
    let mut last_sib = old_end - 1;
    loop {
        let up = prev_nodes[last_sib].up as usize;
        if up == 0 { return None; }
        let lp = last_sib.checked_sub(up)?;
        if lp == old_p { break; }
        if lp < o { return None; }
        last_sib = lp;
    }
    let last_r = prev_nodes[last_sib];
    if last_r.items_start == NONE
        || (last_r.items_start as usize) < old_is
        || ((last_r.flags & F_END_INLINE_MASK) == 0 && (prev_pr.flags & F_END_INLINE_MASK) != 0)
    {
        return None;
    }
    let clears_flow = (last_r.flags & F_CLEARS_FLOW) != 0;
    if !clears_flow && (prev_pr.flags & F_CLEARS_FLOW) != 0 {
        return None;
    }
    Some(SiblingRunSkip {
        run_len,
        old_p,
        p,
        old_is,
        old_ie,
        old_outer_u32: first_r.outer_parent,
        last_sib,
        last_r,
        child_desc: run_child_desc,
        clears_flow,
    })
}
