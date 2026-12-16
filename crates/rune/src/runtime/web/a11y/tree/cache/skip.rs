//! Span-assisted `match_old_index`, preorder subtree-end lookup, and clean-subtree skip predicates
//! for [`super::MirrorTreeCache`].
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use rune_motion::NodeId;

use super::super::super::helpers::takes_pointer;
use super::super::super::text::Inline;
use super::super::OWN_NONE;
use super::super::pose::MirrorPose;
use super::buf::{
    CachedWebNode, F_DESC_ALWAYS_BLOCK, F_DESC_CARET, F_DESC_REL, F_DESC_VIRTUAL,
    F_HAS_RELATION, F_INLINE_CANDIDATE, F_NON_CONTIG, F_NO_REUSE_MASK, F_POSITIONED_TEXT,
    F_SUBTREE_GONE, INH_PAGE_SELECT, NONE, WebInh,
};
use crate::runtime::memo_reuse::A11yReusedSpan;
use crate::runtime::{HashMap, Node, RuntimeCore};
use crate::text::Language;

const UNCLAIMED_SCAN_LIMIT: usize = 64;
const SMALL_COLLAPSED_LIMIT: usize = 16;

#[inline]
pub(super) fn is_descendant_of(nodes: &[Node], mut k: usize, anc: usize) -> bool {
    while let Some(p) = nodes[k].parent() {
        if p == anc { return true; }
        if p < anc { return false; }
        k = p;
    }
    false
}

/// Computes node `i`'s strict-preorder subtree end in `O(depth)` (with hint) or `O(depth log N)`.
#[inline]
pub(super) fn find_preorder_end(nodes: &[Node], i: usize, hint_len: Option<usize>) -> usize {
    let n = nodes.len();
    let next = i + 1;
    if next >= n || nodes[next].parent().is_none_or(|p| p < i) { return next; }
    if is_descendant_of(nodes, n - 1, i) { return n; }
    if let Some(hl) = hint_len && hl >= 2 {
        let cand = i.saturating_add(hl);
        if cand < n && is_descendant_of(nodes, cand - 1, i) && !is_descendant_of(nodes, cand, i) {
            return cand;
        }
    }
    let (mut lo, mut hi) = (next + 1, n - 1);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if is_descendant_of(nodes, mid, i) { lo = mid + 1; } else { hi = mid; }
    }
    lo
}

#[inline]
pub(super) fn can_scan_unclaimed_gaps(spans: &[A11yReusedSpan], prev_len: usize) -> bool {
    if spans.is_empty() { return false; }
    let (mut covered, mut prev_end) = (0usize, 0u32);
    for s in spans {
        if s.old_start < prev_end { return false; }
        let Some(end) = s.old_start.checked_add(s.len) else { return false; };
        if end as usize > prev_len { return false; }
        prev_end = end;
        covered += s.len as usize;
    }
    prev_len.saturating_sub(covered) <= UNCLAIMED_SCAN_LIMIT
}

#[inline]
fn find_in_unclaimed_gaps(prev_nodes: &[CachedWebNode], spans: &[A11yReusedSpan], target: NodeId) -> Option<usize> {
    let mut pos = 0usize;
    for s in spans {
        let os = s.old_start as usize;
        for (off, r) in prev_nodes[pos..os].iter().enumerate() {
            if r.id == target { return Some(pos + off); }
        }
        pos = os + s.len as usize;
    }
    for (off, r) in prev_nodes[pos..].iter().enumerate() {
        if r.id == target { return Some(pos + off); }
    }
    None
}

/// Matches current node `i` (`id`) against `prev_nodes` via `reused_spans` in `O(1)`, monotonic
/// cursor, and bounded linear scan over `<= 64` unclaimed old slots before building `by_id`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn match_old_index(
    prev_nodes: &[CachedWebNode],
    reused_spans: &[A11yReusedSpan],
    unclaimed_small: bool,
    span_cursor: &mut usize,
    cursor: &mut usize,
    by_id_built: &mut bool,
    by_id: &mut HashMap<NodeId, u32>,
    i: usize,
    id: NodeId,
) -> (Option<usize>, Option<A11yReusedSpan>) {
    while *span_cursor < reused_spans.len()
        && (reused_spans[*span_cursor].new_start + reused_spans[*span_cursor].len) as usize <= i
    {
        *span_cursor += 1;
    }
    if let Some(&sp) = reused_spans.get(*span_cursor) && i >= sp.new_start as usize {
        let o = sp.old_start as usize + (i - sp.new_start as usize);
        if prev_nodes.get(o).is_some_and(|r| r.id == id) {
            *cursor = o + 1;
            return (Some(o), Some(sp));
        }
    }
    if prev_nodes.get(*cursor).is_some_and(|r| r.id == id) {
        let o = *cursor;
        *cursor = o + 1;
        return (Some(o), None);
    }
    if unclaimed_small {
        let found = find_in_unclaimed_gaps(prev_nodes, reused_spans, id);
        if let Some(o) = found { *cursor = o + 1; }
        return (found, None);
    }
    if !*by_id_built {
        by_id.reserve(prev_nodes.len());
        for (oi, r) in prev_nodes.iter().enumerate() { by_id.insert(r.id, oi as u32); }
        *by_id_built = true;
    }
    let found = by_id.get(&id).map(|&oi| oi as usize);
    if let Some(o) = found { *cursor = o + 1; }
    (found, None)
}

#[inline]
fn has_index_in_range(sorted: &[usize], lo: usize, hi: usize) -> bool {
    if sorted.is_empty() || lo >= hi { return false; }
    let idx = sorted.partition_point(|&x| x < lo);
    sorted.get(idx).is_some_and(|&x| x < hi)
}

#[derive(Clone, Copy)]
pub(super) struct SkipCtx {
    pub(super) same_topology: bool,
    pub(super) tree_changed: bool,
    pub(super) layout_changed: bool,
    pub(super) text_fill_changed: bool,
    pub(super) rels_dirty: bool,
    pub(super) caret_dirty: bool,
    pub(super) has_virtuals: bool,
    pub(super) has_growth: bool,
    pub(super) has_scale: bool,
    pub(super) all_spatial_dirty: bool,
    pub(super) strict_preorder: bool,
    pub(super) root_lang: Option<Language>,
}

impl SkipCtx {
    #[inline]
    pub(super) fn block_mask(&self) -> u32 {
        let mut m = F_DESC_ALWAYS_BLOCK;
        if self.rels_dirty { m |= F_DESC_REL; }
        if self.tree_changed { m |= F_DESC_VIRTUAL; }
        if self.caret_dirty { m |= F_DESC_CARET; }
        m
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SkipVerdict {
    /// Cannot skip subtree `i` (descend normally).
    No,
    /// Skip entire subtree `i..i + len` without calling `step_mirror_pose` or `web_node_geom_hash`.
    SkipFast(usize),
    /// Interior `(i + 1)..(i + len)` is clean; caller may skip `i..i + len` if root `i` evaluates clean.
    CheckRoot(usize),
}

#[inline]
fn interior_span_clean(spans: &[A11yReusedSpan], span_cursor: usize, i: usize, o: usize, len: usize) -> bool {
    let (start, end) = (i + 1, i + len);
    let mut k = span_cursor;
    while k < spans.len() && (spans[k].new_start + spans[k].len) as usize <= start { k += 1; }
    let Some(&sp) = spans.get(k) else { return false; };
    sp.box_clean
        && sp.local_xy_clean
        && (sp.new_start as usize) <= start
        && ((sp.new_start + sp.len) as usize) >= end
        && sp.old_start as usize + (start - sp.new_start as usize) == o + 1
}

#[inline]
fn verify_small_collapsed(
    core: &RuntimeCore, nodes: &[Node], prev_nodes: &[CachedWebNode],
    i: usize, o: usize, len: usize, rels_dirty: bool,
) -> bool {
    for k in 1..len {
        let (nj, oj) = (i + k, o + k);
        let (n, pr) = (&nodes[nj], &prev_nodes[oj]);
        if n.id != pr.id
            || n.epoch() != pr.epoch
            || n.is_moved_stub()
            || n.parent().map_or(0, |p| nj.saturating_sub(p) as u32) != pr.up
            || n.text_spec().is_some_and(|t| t.cold.live.is_some())
            || (rels_dirty && (pr.flags & F_HAS_RELATION) != 0)
            || !core.scene.contains(n.id)
        {
            return false;
        }
    }
    true
}

#[inline]
fn would_join_inline(
    core: &RuntimeCore, n: &Node, prev_flags: u32, entering: WebInh,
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
                    l.gap(n.target, spec.style, spec.case(), sel, n.flow(), nl).is_some()
                })
        })
}

/// Decides whether subtree `i` (matched to `o`) can be skipped immediately (`SkipFast`), skipped
/// pending a root `eval_web_node` check (`CheckRoot`), or must be walked (`No`).
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn try_skip_subtree(
    core: &RuntimeCore,
    nodes: &[Node],
    prev_nodes: &[CachedWebNode],
    prev_poses: &[MirrorPose],
    prev_root_pose: MirrorPose,
    node_spans: &[A11yReusedSpan],
    spatial_dirty: &[usize],
    ends: &[usize],
    span_cursor: usize,
    ctx: &SkipCtx,
    i: usize,
    o: usize,
    root_sp: Option<A11yReusedSpan>,
    entering: WebInh,
    up_pose: MirrorPose,
    parent_is_virtual_list: bool,
    parent_is_growth: bool,
    inline: Option<Inline>,
    new_items_len: usize,
) -> SkipVerdict {
    let n = &nodes[i];
    let prev_r = prev_nodes[o];
    let len = (prev_r.end as usize).saturating_sub(o);
    let n_nodes = nodes.len();
    if len == 0
        || i + len > n_nodes
        || (i + len < n_nodes && nodes[i + len].parent().is_some_and(|p| p >= i))
        || (len > 1 && !is_descendant_of(nodes, i + len - 1, i))
        || (!ctx.strict_preorder && ends[i] != i + len)
        || prev_r.id != n.id
        || prev_r.epoch != n.epoch()
        || prev_r.items_start == NONE
        || prev_r.inh != entering
        || (prev_r.flags & (F_NO_REUSE_MASK | F_NON_CONTIG)) != 0
    {
        return SkipVerdict::No;
    }
    if (prev_r.flags & F_SUBTREE_GONE) != 0 {
        let same_interior = len == 1 || ctx.same_topology || interior_span_clean(node_spans, span_cursor, i, o, len);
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
    } else if !ctx.layout_changed && !ctx.text_fill_changed && interior_span_clean(node_spans, span_cursor, i, o, len) {
        true
    } else if !ctx.layout_changed
        && !ctx.text_fill_changed
        && len <= SMALL_COLLAPSED_LIMIT
        && prev_r.own_kind == OWN_NONE
        && prev_r.own_items_end == prev_r.items_end
        && verify_small_collapsed(core, nodes, prev_nodes, i, o, len, ctx.rels_dirty)
    {
        true
    } else {
        false
    };
    if !interior_ok || would_join_inline(core, n, prev_r.flags, entering, ctx.root_lang, inline, new_items_len) {
        return SkipVerdict::No;
    }
    let prev_up_pose = if prev_r.up != 0 { prev_poses[o - prev_r.up as usize] } else { prev_root_pose };
    let root_span_clean = root_sp.is_some_and(|sp| sp.box_clean && sp.local_xy_clean);
    let became_virtual = ctx.has_virtuals
        && ctx.tree_changed
        && parent_is_virtual_list
        && !matches!(n.role(), "group" | "text")
        && n.a11y.more.as_deref().and_then(|m| m.set).is_none();
    let parent_elided = n.parent().is_some_and(|p| nodes[p].elided.is_some());
    let stuck_now = core.tree.has_sticky && core.scroll.stuck.get(i).is_some_and(|&s| s[0] != 0.0 || s[1] != 0.0);
    let growth_now = ctx.has_growth
        && (core.paint.row_dy_at(i) != 0.0 || core.paint.row_dy_exact_at(i) != 0.0 || core.paint.row_h_at(i) >= 0.0);
    let scaled_now = ctx.has_scale && core.paint.drawn_scale_at(i) != 1.0;
    if root_span_clean
        && up_pose == prev_up_pose
        && !ctx.layout_changed
        && !ctx.text_fill_changed
        && !parent_is_growth
        && !became_virtual
        && !parent_elided
        && !stuck_now
        && !growth_now
        && !scaled_now
        && (prev_r.flags & F_POSITIONED_TEXT) == 0
        && !n.has_live_geometry()
        && (core.scene.is_all_resting() || core.scene.is_resting(n.id))
    {
        SkipVerdict::SkipFast(len)
    } else {
        SkipVerdict::CheckRoot(len)
    }
}