//! In-place persistent snapshot storage, node records, sparse [`PrevGapItem`] deltas, and
//! `CachedInline` helpers for [`MirrorTreeCache`].
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::rc::Rc;

use rune_motion::NodeId;

use super::super::super::A11yItem;
use super::super::super::text::Inline;
use super::super::{IdKeyCounts, OWN_NONE};
use super::super::pose::MirrorPose;
use super::stage::StageBuf;
use crate::TextCase;
use crate::a11y::Role;
use crate::el::Flow;
use crate::runtime::memo_reuse::A11yReusedSpan;
use crate::runtime::{HashMap, HashSet, Node};
use crate::text::Language;
use crate::tok::TextStyle;

pub(super) const NONE: u32 = u32::MAX;
pub(super) const OUTER_NODE: u32 = u32::MAX - 1;
pub(super) const NO_SCROLL: [u32; 2] = [u32::MAX, u32::MAX];
pub(super) const OVERSIZED_FLOOR: usize = 512;

pub(super) const F_SUBTREE_GONE: u32 = 1 << 0;
pub(super) const F_DYNAMIC: u32 = 1 << 1;
pub(super) const F_HAS_RELATION: u32 = 1 << 2;
pub(super) const F_VIRTUAL: u32 = 1 << 3;
pub(super) const F_VIRTUAL_LIST: u32 = 1 << 4;
pub(super) const F_SCROLLER: u32 = 1 << 5;
pub(super) const F_POSITIONED_TEXT: u32 = 1 << 6;
pub(super) const F_CARET_MAYBE: u32 = 1 << 7;
pub(super) const F_CARET_BROWSABLE: u32 = 1 << 8;
pub(super) const F_FLOW_WORD: u32 = 1 << 9;
pub(super) const F_NON_CONTIG: u32 = 1 << 10;
pub(super) const F_PASS1_MASK: u32 = (1 << 11) - 1;
pub(super) const F_MERGED_INTO_PREV: u32 = 1 << 11;
pub(super) const F_EXTENDED_BY_NEXT: u32 = 1 << 12;
pub(super) const F_CLEARS_FLOW: u32 = 1 << 13;
pub(super) const F_INLINE_CANDIDATE: u32 = 1 << 14;
pub(super) const F_ID_COLLIDES: u32 = 1 << 15;
pub(super) const F_EVAL_MASK: u32 = F_PASS1_MASK | F_ID_COLLIDES;
pub(super) const F_NO_REUSE_MASK: u32 = F_MERGED_INTO_PREV | F_EXTENDED_BY_NEXT | F_FLOW_WORD;
pub(super) const F_END_INLINE_NONE: u32 = 1 << 16;
pub(super) const F_END_INLINE_SOME: u32 = 1 << 17;
pub(super) const F_END_INLINE_MASK: u32 = F_END_INLINE_NONE | F_END_INLINE_SOME;
pub(super) const F_DESC_SCROLLER: u32 = 1 << 18;
pub(super) const F_DESC_STICKY: u32 = 1 << 19;
pub(super) const F_DESC_FORCE_DRAWN: u32 = 1 << 20;
pub(super) const F_DESC_DYNAMIC: u32 = 1 << 21;
pub(super) const F_DESC_REL: u32 = 1 << 22;
pub(super) const F_DESC_CARET: u32 = 1 << 23;
pub(super) const F_DESC_VIRTUAL: u32 = 1 << 24;
pub(super) const F_DESC_RETAINED: u32 = 1 << 25;
pub(super) const F_DESC_GROWTH_OR_SCALE: u32 = 1 << 26;
pub(super) const F_DESC_NO_REUSE: u32 = 1 << 27;
pub(super) const F_DESC_MASK: u32 = F_DESC_SCROLLER | F_DESC_STICKY | F_DESC_FORCE_DRAWN
    | F_DESC_DYNAMIC | F_DESC_REL | F_DESC_CARET | F_DESC_VIRTUAL | F_DESC_RETAINED
    | F_DESC_GROWTH_OR_SCALE | F_DESC_NO_REUSE;
pub(super) const F_DESC_ALWAYS_BLOCK: u32 = F_DESC_SCROLLER | F_DESC_STICKY | F_DESC_FORCE_DRAWN
    | F_DESC_DYNAMIC | F_DESC_RETAINED | F_DESC_GROWTH_OR_SCALE;

pub(super) const INH_IN_CONTROL: u16 = 1 << 0;
pub(super) const INH_A11Y_DISABLED: u16 = 1 << 1;
pub(super) const INH_FOCUS_DISABLED: u16 = 1 << 2;
pub(super) const INH_PRESS_DISABLED: u16 = 1 << 3;
pub(super) const INH_READ_ONLY: u16 = 1 << 4;
pub(super) const INH_SECURE: u16 = 1 << 5;
pub(super) const INH_DELEGATED_A11Y: u16 = 1 << 6;
pub(super) const INH_CARET_GROUP: u16 = 1 << 7;
pub(super) const INH_PARENT_INLINE_WIDGETS: u16 = 1 << 8;
pub(super) const INH_PARENT_UNKEYED: u16 = 1 << 9;
pub(super) const INH_PAGE_SELECT: u16 = 1 << 10;

/// Deterministic walk counters for unit tests verifying clean-subtree reuse and `O(dirty)` work.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MirrorWalkStats {
    pub(crate) items_rebuilt: usize,
    pub(crate) items_reused: usize,
    pub(crate) subtrees_reused: usize,
    pub(crate) nodes_visited: usize,
    pub(crate) probe_steps: usize,
    pub(crate) pose_steps: usize,
    pub(crate) geom_hashes: usize,
    pub(crate) items_cloned: usize,
    pub(crate) same_topology: bool,
    pub(crate) unchanged: bool,
}

/// Shared cached mirror item. `item.parent` stays `None` inside `Rc<A11yItem>` so parent-index
/// shifts never clone `A11yItem` or its strings; `key` is precomputed once on build.
pub(in super::super::super) struct CachedItem {
    pub(in super::super::super) item: Rc<A11yItem>,
    pub(in super::super::super) parent: Option<usize>,
    pub(in super::super::super) key: Rc<str>,
    pub(in super::super::super) flow: Flow,
    pub(in super::super::super) lang: Option<Language>,
    pub(in super::super::super) rev: u64,
    pub(super) owner: u32,
    /// Total items covered by this container's `open` scope (including itself), or `1` for leaves.
    pub(in super::super::super) skip_len: u32,
}

#[inline]
pub(super) fn clone_cached_item(ci: &CachedItem) -> CachedItem {
    CachedItem {
        item: Rc::clone(&ci.item),
        parent: ci.parent,
        key: Rc::clone(&ci.key),
        flow: ci.flow,
        lang: ci.lang,
        rev: ci.rev,
        owner: ci.owner,
        skip_len: ci.skip_len,
    }
}

/// Contiguous slice of [`CachedItem`]s preserved unchanged from the previous walk into the current one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super::super) struct ReusedItemSpan {
    pub(in super::super::super) old_start: usize,
    pub(in super::super::super) new_start: usize,
    pub(in super::super::super) len: usize,
    pub(in super::super::super) old_outer_parent: Option<usize>,
    pub(in super::super::super) new_outer_parent: Option<usize>,
    pub(in super::super::super) parent_same: bool,
}

/// Compact summary of the snapshot immediately preceding an in-place update of [`CachedBuf`].
#[derive(Clone, Copy, Default)]
pub(in super::super::super) struct PrevMeta {
    pub(in super::super::super) build_id: u64,
    pub(in super::super::super) has_dup_keys: bool,
    pub(in super::super::super) items_len: usize,
}

/// Sparse metadata retained for an old item index not covered by `reused_spans`, sorted ascending.
pub(in super::super::super) struct PrevGapItem {
    pub(in super::super::super) old_idx: usize,
    pub(in super::super::super) key: Rc<str>,
    pub(in super::super::super) parent_key: Rc<str>,
    pub(in super::super::super) rect_origin: [f32; 2],
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct GlobalStamp {
    pub(super) zoom_bits: u32,
    pub(super) env_scale_bits: u32,
    pub(super) page_offset_bits: u32,
    pub(super) labels_epoch: u64,
    pub(super) root_flow: Flow,
    pub(super) root_lang: Option<Language>,
    pub(super) is_page: bool,
    pub(super) web_automation: bool,
    pub(super) web_focus_default: bool,
    pub(super) has_portal: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct WebInh {
    pub(super) bits: u16,
    pub(super) parent_flow: Flow,
    pub(super) parent_lang: Option<Language>,
    pub(super) anc_semantic_role: Option<Role>,
}

impl WebInh {
    #[inline]
    pub(super) fn set(&mut self, bit: u16, on: bool) {
        if on { self.bits |= bit; } else { self.bits &= !bit; }
    }
}

#[derive(Clone, Copy)]
pub(super) struct CachedInline {
    /// `NONE` -> `None`, `OUTER_NODE` -> `nodes[i].parent()`, else `Some(i + rel_parent)`.
    pub(super) rel_parent: u32,
    pub(super) rel_item: u32,
    pub(super) right: f32,
    pub(super) top: f32,
    pub(super) bottom: f32,
    pub(super) style: TextStyle,
    pub(super) case: Option<TextCase>,
    pub(super) selectable: bool,
    pub(super) flow: Flow,
    pub(super) lang: Option<Language>,
}

impl CachedInline {
    #[inline]
    pub(super) fn from_inline(nodes: &[Node], node: usize, end: usize, items_start: usize, inl: Inline) -> Self {
        let rel_parent = match inl.parent {
            None => NONE,
            Some(p) if Some(p) == nodes[node].parent() => OUTER_NODE,
            Some(p) if p >= node && p < end => (p - node) as u32,
            _ => NONE,
        };
        Self {
            rel_parent, rel_item: (inl.item - items_start) as u32,
            right: inl.right, top: inl.top, bottom: inl.bottom,
            style: inl.style, case: inl.case, selectable: inl.selectable, flow: inl.flow, lang: inl.lang,
        }
    }

    #[inline]
    pub(super) fn same_as(&self, other: &Self) -> bool {
        self.rel_parent == other.rel_parent
            && self.rel_item == other.rel_item
            && self.right.to_bits() == other.right.to_bits()
            && self.top.to_bits() == other.top.to_bits()
            && self.bottom.to_bits() == other.bottom.to_bits()
            && self.style.family == other.style.family
            && self.style.size.to_bits() == other.style.size.to_bits()
            && self.style.weight.to_bits() == other.style.weight.to_bits()
            && self.style.tracking.to_bits() == other.style.tracking.to_bits()
            && self.case == other.case
            && self.selectable == other.selectable
            && self.flow == other.flow
            && self.lang == other.lang
    }
}

#[derive(Clone, Copy)]
pub(super) struct CachedWebNode {
    pub(super) id: NodeId,
    pub(super) epoch: u32,
    pub(super) up: u32,
    pub(super) end: u32,
    pub(super) flags: u32,
    /// `F_DESC_*` bits folded strictly from descendants (excluding this node's own flags).
    pub(super) child_desc: u32,
    pub(super) own_kind: u8,
    pub(super) own_role: Option<Role>,
    pub(super) rect_bits: [u32; 4],
    pub(super) scroll_bits: [u32; 2],
    pub(super) geom_hash: u64,
    pub(super) inh: WebInh,
    pub(super) items_start: u32,
    pub(super) items_end: u32,
    pub(super) own_items_end: u32,
    pub(super) outer_parent: u32,
}

impl CachedWebNode {
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn new_p1(
        id: NodeId, epoch: u32, up: u32, end: u32, flags: u32,
        rect_bits: [u32; 4], scroll_bits: [u32; 2], geom_hash: u64,
    ) -> Self {
        Self {
            id, epoch, up, end, flags, child_desc: 0, own_kind: OWN_NONE, own_role: None,
            rect_bits, scroll_bits, geom_hash, inh: WebInh::default(),
            items_start: NONE, items_end: 0, own_items_end: 0, outer_parent: NONE,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct OpenRec {
    pub(super) end: usize,
    pub(super) node: usize,
    pub(super) old_node: u32,
    pub(super) staged_idx: u32,
    pub(super) entry_inline_gen: u64,
    pub(super) entry_flow_gen: u64,
}

/// Persistent walk snapshot updated in place by [`crate::runtime::RuntimeCore::sync_web_a11y_cache`].
#[derive(Default)]
pub(in super::super::super) struct CachedBuf {
    pub(in super::super::super) build_id: u64,
    pub(in super::super::super) has_dup_keys: bool,
    pub(super) global: GlobalStamp,
    pub(super) commits: u64,
    pub(super) nodes_gen: u64,
    pub(super) live_text_gen: u64,
    pub(super) live_layout_gen: u64,
    pub(super) text_fill_gen: u64,
    pub(super) caret_sel_rev: u64,
    pub(super) retained_count: usize,
    pub(super) modal_active: bool,
    pub(super) has_exiting: bool,
    pub(super) has_non_contig: bool,
    pub(super) has_unpushed_scroller: bool,
    pub(super) has_caret: bool,
    pub(super) root_pose: MirrorPose,
    pub(super) focused_idx: Option<usize>,
    pub(super) live_spatial_digest: u64,
    pub(super) positioned_digest: u64,
    pub(super) nodes: Vec<CachedWebNode>,
    pub(super) poses: Vec<MirrorPose>,
    pub(in super::super::super) items: Vec<CachedItem>,
    pub(super) inlines: HashMap<NodeId, CachedInline>,
    pub(super) scroller_nodes: Vec<u32>,
    pub(super) scroll_subtrees: Vec<u32>,
}

/// In-place persistent web mirror walk cache owned by [`super::super::super::A11yMirror`].
#[derive(Default)]
pub(in super::super::super) struct MirrorTreeCache {
    pub(super) cur: CachedBuf,
    pub(super) prev_meta: PrevMeta,
    pub(super) prev_gaps: Vec<PrevGapItem>,
    pub(super) reused_spans: Vec<ReusedItemSpan>,
    pub(super) reused_old_sorted: bool,
    pub(super) old_spans_map: Vec<(usize, usize, usize)>,
    pub(super) next_build_id: u64,
    pub(super) next_rev: u64,
    pub(super) content_id: u64,
    pub(super) unchanged: bool,
    pub(super) stage: StageBuf,
    pub(super) node_spans: Vec<A11yReusedSpan>,
    pub(super) spatial_dirty: Vec<usize>,
    pub(super) ends: Vec<usize>,
    pub(super) selects: Vec<bool>,
    pub(super) child_inh: Vec<WebInh>,
    pub(super) walk_poses: Vec<MirrorPose>,
    pub(super) walk_flags: Vec<u32>,
    pub(super) open_tmp: Vec<usize>,
    pub(super) open_stack: Vec<(usize, usize)>,
    pub(super) scrollers: Vec<(usize, [f64; 2])>,
    pub(super) rec_stack: Vec<OpenRec>,
    pub(super) by_id: HashMap<NodeId, u32>,
    pub(super) key_buf: String,
    pub(super) empty_key: Option<Rc<str>>,
    pub(super) id_counts: IdKeyCounts,
    live_keys: HashSet<Rc<str>>,
    #[cfg(test)]
    pub(super) last_stats: MirrorWalkStats,
}

impl MirrorTreeCache {
    #[inline] pub(in super::super::super) fn cur_buf(&self) -> &CachedBuf { &self.cur }
    #[inline] pub(in super::super::super) fn prev_meta(&self) -> PrevMeta { self.prev_meta }
    #[inline] pub(in super::super::super) fn prev_gaps(&self) -> &[PrevGapItem] { &self.prev_gaps }
    #[inline] pub(in super::super::super) fn items(&self) -> &[CachedItem] { &self.cur.items }
    #[inline] pub(in super::super::super) fn reused_spans(&self) -> &[ReusedItemSpan] { &self.reused_spans }
    #[inline] pub(in super::super::super) fn last_sync_unchanged(&self) -> bool { self.unchanged }
    #[inline] pub(in super::super::super) fn content_id(&self) -> u64 { self.content_id }
    #[inline] pub(in super::super::super) fn scratch_node_spans_mut(&mut self) -> &mut Vec<A11yReusedSpan> { &mut self.node_spans }
    #[inline] pub(in super::super::super) fn fresh_id_counts(&self, commits: u64, nodes_gen: u64, live_layout_gen: u64) -> Option<&IdKeyCounts> {
        self.id_counts.matches_stamp(commits, nodes_gen, live_layout_gen).then_some(&self.id_counts)
    }
    #[cfg(test)] pub(crate) fn last_stats(&self) -> MirrorWalkStats { self.last_stats }

    /// Looks up `(key, rect_origin)` of old item index `old_idx` across `prev_gaps` and reused spans.
    pub(in super::super::super) fn prev_item_meta(&self, old_idx: usize) -> Option<(&Rc<str>, [f32; 2])> {
        if let Ok(g) = self.prev_gaps.binary_search_by_key(&old_idx, |g| g.old_idx) {
            let e = &self.prev_gaps[g];
            return Some((&e.key, e.rect_origin));
        }
        let np = if self.reused_old_sorted {
            let idx = self.reused_spans.partition_point(|sp| sp.old_start + sp.len <= old_idx);
            let sp = self.reused_spans.get(idx)?;
            if old_idx < sp.old_start { return None; }
            sp.new_start + (old_idx - sp.old_start)
        } else {
            let idx = self.old_spans_map.partition_point(|&(os, l, _)| os + l <= old_idx);
            let &(os, _, ns) = self.old_spans_map.get(idx)?;
            if old_idx < os { return None; }
            ns + (old_idx - os)
        };
        let ci = self.cur.items.get(np)?;
        Some((&ci.key, [ci.item.rect[0], ci.item.rect[1]]))
    }

    /// Clears the sparse previous-delta buffer after patch/snapshot consumption without dropping `cur`.
    pub(in super::super::super) fn release_oversized_prev(&mut self) {
        let i_cap = self.cur.items.len().saturating_mul(2).max(OVERSIZED_FLOOR);
        self.prev_meta = PrevMeta::default();
        clear_if_over(&mut self.prev_gaps, i_cap);
        clear_if_over(&mut self.old_spans_map, i_cap);
        if self.reused_spans.capacity() > i_cap { clear_if_over(&mut self.reused_spans, 0); }
    }

    pub(super) fn release_oversized_scratch(&mut self) {
        let n_cap = self.cur.nodes.len().saturating_mul(2).max(OVERSIZED_FLOOR);
        let i_cap = self.cur.items.len().saturating_mul(2).max(OVERSIZED_FLOOR);
        self.stage.trim(n_cap, i_cap);
        self.id_counts.trim(n_cap);
        clear_if_over(&mut self.node_spans, n_cap);
        clear_if_over(&mut self.spatial_dirty, n_cap);
        clear_if_over(&mut self.open_tmp, n_cap);
        clear_if_over(&mut self.open_stack, n_cap);
        clear_if_over(&mut self.scrollers, n_cap);
        clear_if_over(&mut self.rec_stack, n_cap);
        self.by_id.clear();
        if self.by_id.capacity() > n_cap { self.by_id.shrink_to(0); }
        self.key_buf.clear();
        if self.key_buf.capacity() > OVERSIZED_FLOOR { self.key_buf.shrink_to(0); }
        if self.live_keys.capacity() > i_cap {
            let target = self.live_keys.len().saturating_add(self.live_keys.len() / 4).max(64);
            self.live_keys.shrink_to(target);
        }
        trim_keep(&mut self.ends);
        trim_keep(&mut self.selects);
        trim_keep(&mut self.child_inh);
        trim_keep(&mut self.walk_poses);
        trim_keep(&mut self.walk_flags);
    }

    /// Updates `cur.has_dup_keys` and `live_keys` in `O(1)` when unchanged, `O(K)` when gap keys
    /// stay identical, `O(K_old + K_new)` on unique deltas, and `O(N)` only on cold/dup snapshots.
    pub(super) fn update_has_dup_keys(&mut self, can_use_prev: bool, unchanged: bool) {
        if unchanged {
            self.cur.has_dup_keys = self.prev_meta.has_dup_keys;
            return;
        }
        if can_use_prev && !self.prev_meta.has_dup_keys && self.prev_meta.build_id != 0 {
            if self.prev_meta.items_len == self.cur.items.len()
                && self.reused_spans.iter().all(|sp| sp.old_start == sp.new_start)
                && self.prev_gaps.iter().all(|g| {
                    let (ok, nk): (&str, &str) = (&g.key, &self.cur.items[g.old_idx].key);
                    ok == nk
                })
            {
                self.cur.has_dup_keys = false;
                return;
            }
            for g in &self.prev_gaps {
                let ks: &str = &g.key;
                self.live_keys.remove(ks);
            }
            let mut dup = false;
            let mut npos = 0usize;
            'outer: for sp in &self.reused_spans {
                for ni in npos..sp.new_start {
                    if !self.live_keys.insert(Rc::clone(&self.cur.items[ni].key)) { dup = true; break 'outer; }
                }
                npos = sp.new_start + sp.len;
            }
            if !dup {
                for ni in npos..self.cur.items.len() {
                    if !self.live_keys.insert(Rc::clone(&self.cur.items[ni].key)) { dup = true; break; }
                }
            }
            if dup { self.live_keys.clear(); }
            self.cur.has_dup_keys = dup;
            return;
        }
        self.live_keys.clear();
        self.live_keys.reserve(self.cur.items.len());
        let mut dup = false;
        for ci in &self.cur.items {
            if !self.live_keys.insert(Rc::clone(&ci.key)) { dup = true; break; }
        }
        if dup { self.live_keys.clear(); }
        self.cur.has_dup_keys = dup;
    }
}

#[inline]
pub(super) fn push_prev_gaps(
    cur_items: &[CachedItem], prev_gaps: &mut Vec<PrevGapItem>, empty: &Rc<str>, start: usize, end: usize,
) {
    for oi in start..end {
        let ci = &cur_items[oi];
        let parent_key = ci.parent.map_or_else(|| Rc::clone(empty), |p| Rc::clone(&cur_items[p].key));
        prev_gaps.push(PrevGapItem {
            old_idx: oi, key: Rc::clone(&ci.key), parent_key, rect_origin: [ci.item.rect[0], ci.item.rect[1]],
        });
    }
}

/// Returns `true` when `spans` cover `0..next_len` identically with matching outer parents.
pub(super) fn covers_all_unchanged(prev_len: usize, next_len: usize, spans: &[ReusedItemSpan]) -> bool {
    if prev_len != next_len { return false; }
    let mut cur = 0usize;
    for sp in spans {
        if !sp.parent_same || sp.old_start != cur || sp.new_start != cur || sp.old_outer_parent != sp.new_outer_parent {
            return false;
        }
        cur += sp.len;
    }
    cur == next_len
}

#[inline] pub(super) fn clear_if_over<T>(v: &mut Vec<T>, max_cap: usize) { v.clear(); if v.capacity() > max_cap { v.shrink_to(0); } }
#[inline] fn trim_keep<T>(v: &mut Vec<T>) {
    let target = v.len().saturating_add(v.len() / 4).max(64);
    if v.capacity() > target.max(OVERSIZED_FLOOR) { v.shrink_to(target); }
}
#[inline] pub(super) fn opt_to_u32(v: Option<usize>) -> u32 { v.map_or(NONE, |x| x as u32) }
#[inline] pub(super) fn u32_to_opt(v: u32) -> Option<usize> { (v != NONE).then_some(v as usize) }
#[inline] pub(super) fn sum_shifts(scrollers: &[(usize, [f64; 2])]) -> [f64; 2] {
    scrollers.iter().fold([0.0f64; 2], |acc, &(_, off)| [acc[0] + off[0], acc[1] + off[1]])
}
#[inline]
pub(super) fn remap_parent(p: Option<usize>, old_outer: Option<usize>, new_outer: Option<usize>, old_is: usize, new_is: usize) -> Option<usize> {
    if p == old_outer { new_outer } else { p.map(|idx| new_is + (idx - old_is)) }
}

pub(super) fn push_reused_span(
    spans: &mut Vec<ReusedItemSpan>,
    old_start: usize, new_start: usize, len: usize,
    old_outer_parent: Option<usize>, new_outer_parent: Option<usize>, parent_same: bool,
) {
    if len == 0 { return; }
    if let Some(last) = spans.last_mut()
        && last.old_start + last.len == old_start
        && last.new_start + last.len == new_start
        && last.old_outer_parent == old_outer_parent
        && last.new_outer_parent == new_outer_parent
        && last.parent_same == parent_same
    {
        last.len += len;
    } else {
        spans.push(ReusedItemSpan { old_start, new_start, len, old_outer_parent, new_outer_parent, parent_same });
    }
}

pub(super) fn restore_inline(
    prev_flags: u32, prev_id: NodeId, inlines: &HashMap<NodeId, CachedInline>,
    i: usize, node_parent: Option<usize>, new_is: usize, inline: &mut Option<Inline>, inline_gen: &mut u64,
) {
    if (prev_flags & F_END_INLINE_NONE) != 0 {
        *inline = None;
        *inline_gen = inline_gen.wrapping_add(1);
    } else if (prev_flags & F_END_INLINE_SOME) != 0 && let Some(&ci) = inlines.get(&prev_id) {
        let parent = if ci.rel_parent == NONE { None }
            else if ci.rel_parent == OUTER_NODE { node_parent }
            else { Some(i + ci.rel_parent as usize) };
        *inline = Some(Inline {
            parent, item: new_is + ci.rel_item as usize,
            right: ci.right, top: ci.top, bottom: ci.bottom,
            style: ci.style, case: ci.case, selectable: ci.selectable, flow: ci.flow, lang: ci.lang,
        });
        *inline_gen = inline_gen.wrapping_add(1);
    }
}