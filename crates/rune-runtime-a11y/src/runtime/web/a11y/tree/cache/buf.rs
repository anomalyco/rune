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
use crate::dirty::{A11yDirtyTracker, DfsMap};
use crate::runtime::types::SlotTopo;
use crate::runtime::{HashMap, HashSet};
use crate::text::Language;
use crate::tok::TextStyle;

#[doc(hidden)] pub const NONE: u32 = u32::MAX;
#[doc(hidden)] pub const OUTER_NODE: u32 = u32::MAX - 1;
#[doc(hidden)] pub const NO_SCROLL: [u32; 2] = [u32::MAX, u32::MAX];
#[doc(hidden)] pub const OVERSIZED_FLOOR: usize = 512;

#[doc(hidden)] pub const F_SUBTREE_GONE: u32 = 1 << 0;
#[doc(hidden)] pub const F_DYNAMIC: u32 = 1 << 1;
#[doc(hidden)] pub const F_HAS_RELATION: u32 = 1 << 2;
#[doc(hidden)] pub const F_VIRTUAL: u32 = 1 << 3;
#[doc(hidden)] pub const F_VIRTUAL_LIST: u32 = 1 << 4;
#[doc(hidden)] pub const F_SCROLLER: u32 = 1 << 5;
#[doc(hidden)] pub const F_POSITIONED_TEXT: u32 = 1 << 6;
#[doc(hidden)] pub const F_CARET_MAYBE: u32 = 1 << 7;
#[doc(hidden)] pub const F_CARET_BROWSABLE: u32 = 1 << 8;
#[doc(hidden)] pub const F_FLOW_WORD: u32 = 1 << 9;
#[doc(hidden)] pub const F_NON_CONTIG: u32 = 1 << 10;
#[doc(hidden)] pub const F_PASS1_MASK: u32 = (1 << 11) - 1;
#[doc(hidden)] pub const F_MERGED_INTO_PREV: u32 = 1 << 11;
#[doc(hidden)] pub const F_EXTENDED_BY_NEXT: u32 = 1 << 12;
#[doc(hidden)] pub const F_CLEARS_FLOW: u32 = 1 << 13;
#[doc(hidden)] pub const F_INLINE_CANDIDATE: u32 = 1 << 14;
#[doc(hidden)] pub const F_ID_COLLIDES: u32 = 1 << 15;
#[doc(hidden)] pub const F_EVAL_MASK: u32 = F_PASS1_MASK | F_ID_COLLIDES;
#[doc(hidden)] pub const F_NO_REUSE_MASK: u32 = F_MERGED_INTO_PREV | F_EXTENDED_BY_NEXT | F_FLOW_WORD;
#[doc(hidden)] pub const F_END_INLINE_NONE: u32 = 1 << 16;
#[doc(hidden)] pub const F_END_INLINE_SOME: u32 = 1 << 17;
#[doc(hidden)] pub const F_END_INLINE_MASK: u32 = F_END_INLINE_NONE | F_END_INLINE_SOME;
#[doc(hidden)] pub const F_DESC_SCROLLER: u32 = 1 << 18;
#[doc(hidden)] pub const F_DESC_STICKY: u32 = 1 << 19;
#[doc(hidden)] pub const F_DESC_FORCE_DRAWN: u32 = 1 << 20;
#[doc(hidden)] pub const F_DESC_DYNAMIC: u32 = 1 << 21;
#[doc(hidden)] pub const F_DESC_REL: u32 = 1 << 22;
#[doc(hidden)] pub const F_DESC_CARET: u32 = 1 << 23;
#[doc(hidden)] pub const F_DESC_VIRTUAL: u32 = 1 << 24;
#[doc(hidden)] pub const F_DESC_RETAINED: u32 = 1 << 25;
#[doc(hidden)] pub const F_DESC_GROWTH_OR_SCALE: u32 = 1 << 26;
#[doc(hidden)] pub const F_DESC_NO_REUSE: u32 = 1 << 27;
#[doc(hidden)] pub const F_DESC_GROWTH: u32 = 1 << 28;
#[doc(hidden)] pub const F_DESC_MASK: u32 = F_DESC_SCROLLER | F_DESC_STICKY | F_DESC_FORCE_DRAWN
    | F_DESC_DYNAMIC | F_DESC_REL | F_DESC_CARET | F_DESC_VIRTUAL | F_DESC_RETAINED
    | F_DESC_GROWTH_OR_SCALE | F_DESC_NO_REUSE | F_DESC_GROWTH;
#[doc(hidden)] pub const F_DESC_ALWAYS_BLOCK: u32 = F_DESC_SCROLLER | F_DESC_STICKY | F_DESC_FORCE_DRAWN
    | F_DESC_DYNAMIC | F_DESC_RETAINED | F_DESC_GROWTH_OR_SCALE;

#[doc(hidden)] pub const INH_IN_CONTROL: u16 = 1 << 0;
#[doc(hidden)] pub const INH_A11Y_DISABLED: u16 = 1 << 1;
#[doc(hidden)] pub const INH_FOCUS_DISABLED: u16 = 1 << 2;
#[doc(hidden)] pub const INH_PRESS_DISABLED: u16 = 1 << 3;
#[doc(hidden)] pub const INH_READ_ONLY: u16 = 1 << 4;
#[doc(hidden)] pub const INH_SECURE: u16 = 1 << 5;
#[doc(hidden)] pub const INH_DELEGATED_A11Y: u16 = 1 << 6;
#[doc(hidden)] pub const INH_CARET_GROUP: u16 = 1 << 7;
#[doc(hidden)] pub const INH_PARENT_INLINE_WIDGETS: u16 = 1 << 8;
#[doc(hidden)] pub const INH_PARENT_UNKEYED: u16 = 1 << 9;
#[doc(hidden)] pub const INH_PAGE_SELECT: u16 = 1 << 10;
#[doc(hidden)] pub const INH_IN_TABLIST: u16 = 1 << 11;

/// Deterministic walk counters for unit tests verifying clean-subtree reuse and `O(dirty)` work.
#[cfg(any(test, feature = "test-helpers"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct MirrorWalkStats {
    #[doc(hidden)] pub items_rebuilt: usize,
    #[doc(hidden)] pub items_reused: usize,
    #[doc(hidden)] pub subtrees_reused: usize,
    #[doc(hidden)] pub nodes_visited: usize,
    #[doc(hidden)] pub probe_steps: usize,
    #[doc(hidden)] pub pose_steps: usize,
    #[doc(hidden)] pub geom_hashes: usize,
    #[doc(hidden)] pub items_cloned: usize,
    #[doc(hidden)] pub same_topology: bool,
    #[doc(hidden)] pub unchanged: bool,
}

/// Shared cached mirror item. `item.parent` stays `None` inside `Rc<A11yItem>` so parent-index
/// shifts never clone `A11yItem` or its strings; `key` is precomputed once on build.
#[doc(hidden)] pub struct CachedItem {
    #[doc(hidden)] pub item: Rc<A11yItem>,
    #[doc(hidden)] pub parent: Option<usize>,
    #[doc(hidden)] pub key: Rc<str>,
    #[doc(hidden)] pub flow: Flow,
    #[doc(hidden)] pub lang: Option<Language>,
    #[doc(hidden)] pub rev: u64,
    #[doc(hidden)] pub owner: u32,
    /// Total items covered by this container's `open` scope (including itself), or `1` for leaves.
    #[doc(hidden)] pub skip_len: u32,
    /// Whether a descendant inside this container's `open` scope was lifted to an outer parent
    /// (for example, a non-tab child or custom action lifted out of a `tablist`).
    #[doc(hidden)] pub has_lifted: bool,
}

#[inline]
#[doc(hidden)] pub fn clone_cached_item(ci: &CachedItem) -> CachedItem {
    CachedItem {
        item: Rc::clone(&ci.item),
        parent: ci.parent,
        key: Rc::clone(&ci.key),
        flow: ci.flow,
        lang: ci.lang,
        rev: ci.rev,
        owner: ci.owner,
        skip_len: ci.skip_len,
        has_lifted: ci.has_lifted,
    }
}

/// Contiguous slice of [`CachedItem`]s preserved unchanged from the previous walk into the current one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ReusedItemSpan {
    #[doc(hidden)] pub old_start: usize,
    #[doc(hidden)] pub new_start: usize,
    #[doc(hidden)] pub len: usize,
    #[doc(hidden)] pub old_outer_parent: Option<usize>,
    #[doc(hidden)] pub new_outer_parent: Option<usize>,
    #[doc(hidden)] pub parent_same: bool,
}

/// Compact summary of the snapshot immediately preceding an in-place update of [`CachedBuf`].
#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct PrevMeta {
    #[doc(hidden)] pub build_id: u64,
    #[doc(hidden)] pub has_dup_keys: bool,
    #[doc(hidden)] pub items_len: usize,
}

/// Sparse metadata retained for an old item index not covered by `reused_spans`, sorted ascending.
#[doc(hidden)] pub struct PrevGapItem {
    #[doc(hidden)] pub old_idx: usize,
    #[doc(hidden)] pub key: Rc<str>,
    #[doc(hidden)] pub parent_key: Rc<str>,
    #[doc(hidden)] pub rect_origin: [f32; 2],
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct GlobalStamp {
    #[doc(hidden)] pub zoom_bits: u32,
    #[doc(hidden)] pub env_scale_bits: u32,
    #[doc(hidden)] pub page_offset_bits: u32,
    #[doc(hidden)] pub labels_epoch: u64,
    #[doc(hidden)] pub root_flow: Flow,
    #[doc(hidden)] pub root_lang: Option<Language>,
    #[doc(hidden)] pub is_page: bool,
    #[doc(hidden)] pub web_automation: bool,
    #[doc(hidden)] pub web_focus_default: bool,
    #[doc(hidden)] pub labelled_buttons_keep_text: bool,
    #[doc(hidden)] pub has_portal: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct WebInh {
    #[doc(hidden)] pub bits: u16,
    #[doc(hidden)] pub parent_flow: Flow,
    #[doc(hidden)] pub parent_lang: Option<Language>,
    #[doc(hidden)] pub anc_semantic_role: Option<Role>,
}

impl WebInh {
    #[inline]
    #[doc(hidden)] pub fn set(&mut self, bit: u16, on: bool) {
        if on { self.bits |= bit; } else { self.bits &= !bit; }
    }
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct CachedInline {
    /// `NONE` -> `None`, `OUTER_NODE` -> `tree.parent_of(slot)`, else `Some(dfs_to_slot[dfs + rel_parent])`.
    #[doc(hidden)] pub rel_parent: u32,
    #[doc(hidden)] pub rel_item: u32,
    #[doc(hidden)] pub right: f32,
    #[doc(hidden)] pub top: f32,
    #[doc(hidden)] pub bottom: f32,
    #[doc(hidden)] pub style: TextStyle,
    #[doc(hidden)] pub case: Option<TextCase>,
    #[doc(hidden)] pub selectable: bool,
    #[doc(hidden)] pub flow: Flow,
    #[doc(hidden)] pub lang: Option<Language>,
}

impl CachedInline {
    #[inline]
    pub(super) fn from_inline_with_parent(
        node_parent: Option<usize>, node_dfs: usize, end_dfs: usize, slot_to_dfs: &[u32], items_start: usize, inl: Inline,
    ) -> Self {
        let rel_parent = match inl.parent {
            None => NONE,
            Some(p) if Some(p) == node_parent => OUTER_NODE,
            Some(p) => match slot_to_dfs.get(p).copied() {
                Some(raw) if raw != NONE && (raw as usize) >= node_dfs && (raw as usize) < end_dfs => {
                    (raw as usize - node_dfs) as u32
                }
                _ => NONE,
            },
        };
        Self {
            rel_parent, rel_item: (inl.item - items_start) as u32,
            right: inl.right, top: inl.top, bottom: inl.bottom,
            style: inl.style, case: inl.case, selectable: inl.selectable, flow: inl.flow, lang: inl.lang,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn same_as(&self, other: &Self) -> bool {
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
#[doc(hidden)] pub struct CachedWebNode {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub epoch: u32,
    #[doc(hidden)] pub up: u32,
    #[doc(hidden)] pub end: u32,
    #[doc(hidden)] pub flags: u32,
    /// `F_DESC_*` bits folded strictly from descendants (excluding this node's own flags).
    #[doc(hidden)] pub child_desc: u32,
    /// Relative preorder offset to the first descendant that folded any `F_DESC_MASK` bit (`NONE` if none).
    #[doc(hidden)] pub first_desc_flag: u32,
    #[doc(hidden)] pub own_kind: u8,
    #[doc(hidden)] pub own_role: Option<Role>,
    #[doc(hidden)] pub rect_bits: [u32; 4],
    #[doc(hidden)] pub scroll_bits: [u32; 2],
    #[doc(hidden)] pub geom_hash: u64,
    #[doc(hidden)] pub inh: WebInh,
    #[doc(hidden)] pub items_start: u32,
    #[doc(hidden)] pub items_end: u32,
    #[doc(hidden)] pub own_items_end: u32,
    #[doc(hidden)] pub outer_parent: u32,
}

impl CachedWebNode {
    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[doc(hidden)] pub fn new_p1(
        id: NodeId, epoch: u32, up: u32, end: u32, flags: u32,
        rect_bits: [u32; 4], scroll_bits: [u32; 2], geom_hash: u64,
    ) -> Self {
        Self {
            id, epoch, up, end, flags, child_desc: 0, first_desc_flag: NONE, own_kind: OWN_NONE, own_role: None,
            rect_bits, scroll_bits, geom_hash, inh: WebInh::default(),
            items_start: NONE, items_end: 0, own_items_end: 0, outer_parent: NONE,
        }
    }
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct OpenRec {
    #[doc(hidden)] pub end: usize,
    #[doc(hidden)] pub node: usize,
    #[doc(hidden)] pub old_node: u32,
    #[doc(hidden)] pub staged_idx: u32,
    #[doc(hidden)] pub entry_inline_gen: u64,
    #[doc(hidden)] pub entry_flow_gen: u64,
}

/// Persistent walk snapshot updated in place by [`crate::runtime::RuntimeCore::sync_web_a11y_cache`].
#[derive(Default)]
#[doc(hidden)] pub struct CachedBuf {
    #[doc(hidden)] pub build_id: u64,
    #[doc(hidden)] pub has_dup_keys: bool,
    #[doc(hidden)] pub global: GlobalStamp,
    #[doc(hidden)] pub commits: u64,
    #[doc(hidden)] pub nodes_gen: u64,
    #[doc(hidden)] pub live_text_gen: u64,
    #[doc(hidden)] pub live_layout_gen: u64,
    #[doc(hidden)] pub text_fill_gen: u64,
    #[doc(hidden)] pub caret_sel_rev: u64,
    #[doc(hidden)] pub retained_count: usize,
    #[doc(hidden)] pub modal_active: bool,
    #[doc(hidden)] pub has_exiting: bool,
    #[doc(hidden)] pub has_non_contig: bool,
    #[doc(hidden)] pub has_unpushed_scroller: bool,
    #[doc(hidden)] pub has_caret: bool,
    #[doc(hidden)] pub root_pose: MirrorPose,
    #[doc(hidden)] pub focused_idx: Option<usize>,
    #[doc(hidden)] pub live_spatial_digest: u64,
    #[doc(hidden)] pub positioned_digest: u64,
    #[doc(hidden)] pub nodes: Vec<CachedWebNode>,
    #[doc(hidden)] pub poses: Vec<MirrorPose>,
    #[doc(hidden)] pub items: Vec<CachedItem>,
    #[doc(hidden)] pub inlines: HashMap<NodeId, CachedInline>,
    #[doc(hidden)] pub scroller_nodes: Vec<u32>,
    #[doc(hidden)] pub scroll_subtrees: Vec<u32>,
    #[doc(hidden)] pub dfs_to_slot: Vec<u32>,
    #[doc(hidden)] pub slot_to_dfs: Vec<u32>,
    #[doc(hidden)] pub topo: Vec<SlotTopo>,
    #[doc(hidden)] pub identity_dfs: bool,
}

impl CachedBuf {
    #[inline(always)]
    pub(crate) fn dfs_map(&self) -> DfsMap<'_> {
        DfsMap::new(&self.dfs_to_slot, &self.slot_to_dfs, self.identity_dfs)
    }
}

/// In-place persistent web mirror walk cache owned by [`super::super::super::A11yMirror`].
#[derive(Default)]
#[doc(hidden)] pub struct MirrorTreeCache {
    #[doc(hidden)] pub cur: CachedBuf,
    #[doc(hidden)] pub prev_meta: PrevMeta,
    #[doc(hidden)] pub prev_gaps: Vec<PrevGapItem>,
    #[doc(hidden)] pub reused_spans: Vec<ReusedItemSpan>,
    #[doc(hidden)] pub reused_old_sorted: bool,
    #[doc(hidden)] pub old_spans_map: Vec<(usize, usize, usize)>,
    #[doc(hidden)] pub next_build_id: u64,
    #[doc(hidden)] pub next_rev: u64,
    #[doc(hidden)] pub content_id: u64,
    #[doc(hidden)] pub unchanged: bool,
    #[doc(hidden)] pub stage: StageBuf,
    #[doc(hidden)] pub dirty: A11yDirtyTracker,
    pub(crate) refresh_slot_cap: usize,
    #[doc(hidden)] pub next_dfs_to_slot: Vec<u32>,
    #[doc(hidden)] pub next_slot_to_dfs: Vec<u32>,
    #[doc(hidden)] pub next_identity_dfs: bool,
    #[doc(hidden)] pub spatial_dirty: Vec<usize>,
    #[doc(hidden)] pub last_touch_seq: u64,
    #[doc(hidden)] pub prev_has_growth: bool,
    #[doc(hidden)] pub ends: Vec<usize>,
    #[doc(hidden)] pub selects: Vec<bool>,
    #[doc(hidden)] pub child_inh: Vec<WebInh>,
    #[doc(hidden)] pub walk_poses: Vec<MirrorPose>,
    #[doc(hidden)] pub walk_flags: Vec<u32>,
    #[doc(hidden)] pub open_tmp: Vec<usize>,
    #[doc(hidden)] pub open_stack: Vec<(usize, usize)>,
    #[doc(hidden)] pub scrollers: Vec<(usize, [f64; 2])>,
    #[doc(hidden)] pub rec_stack: Vec<OpenRec>,
    #[doc(hidden)] pub by_id: HashMap<NodeId, u32>,
    #[doc(hidden)] pub key_buf: String,
    #[doc(hidden)] pub empty_key: Option<Rc<str>>,
    #[doc(hidden)] pub id_counts: IdKeyCounts,
    live_keys: HashSet<Rc<str>>,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub last_stats: MirrorWalkStats,
}

impl MirrorTreeCache {
    #[inline] #[doc(hidden)] pub fn cur_buf(&self) -> &CachedBuf { &self.cur }
    #[inline] #[doc(hidden)] pub fn prev_meta(&self) -> PrevMeta { self.prev_meta }
    #[inline] #[doc(hidden)] pub fn prev_gaps(&self) -> &[PrevGapItem] { &self.prev_gaps }
    #[inline] #[doc(hidden)] pub fn items(&self) -> &[CachedItem] { &self.cur.items }
    #[inline] #[doc(hidden)] pub fn reused_spans(&self) -> &[ReusedItemSpan] { &self.reused_spans }
    #[inline] #[doc(hidden)] pub fn last_sync_unchanged(&self) -> bool { self.unchanged }
    #[inline] #[doc(hidden)] pub fn content_id(&self) -> u64 { self.content_id }
    #[inline] #[doc(hidden)] pub fn fresh_id_counts(&self, commits: u64, nodes_gen: u64, live_layout_gen: u64) -> Option<&IdKeyCounts> {
        self.id_counts.matches_stamp(commits, nodes_gen, live_layout_gen).then_some(&self.id_counts)
    }
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub fn last_stats(&self) -> MirrorWalkStats { self.last_stats }

    /// Looks up `(key, rect_origin)` of old item index `old_idx` across `prev_gaps` and reused spans.
    #[doc(hidden)] pub fn prev_item_meta(&self, old_idx: usize) -> Option<(&Rc<str>, [f32; 2])> {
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
    #[doc(hidden)] pub fn release_oversized_prev(&mut self) {
        let i_cap = self.cur.items.len().saturating_mul(2).max(OVERSIZED_FLOOR);
        self.prev_meta = PrevMeta::default();
        clear_if_over(&mut self.prev_gaps, i_cap);
        clear_if_over(&mut self.old_spans_map, i_cap);
        if self.reused_spans.capacity() > i_cap { clear_if_over(&mut self.reused_spans, 0); }
    }

    #[doc(hidden)] pub fn release_oversized_scratch(&mut self) {
        let n_cap = self.cur.nodes.len().saturating_mul(2).max(OVERSIZED_FLOOR);
        let s_cap = self.cur.slot_to_dfs.len().saturating_mul(2).max(OVERSIZED_FLOOR);
        let i_cap = self.cur.items.len().saturating_mul(2).max(OVERSIZED_FLOOR);
        self.stage.trim(n_cap, i_cap);
        self.id_counts.trim(n_cap);
        self.dirty.clear_and_cap(s_cap);
        clear_if_over(&mut self.next_dfs_to_slot, n_cap);
        clear_if_over(&mut self.next_slot_to_dfs, s_cap);
        trim_keep(&mut self.cur.dfs_to_slot);
        trim_keep(&mut self.cur.slot_to_dfs);
        trim_keep(&mut self.cur.topo);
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
    #[doc(hidden)] pub fn update_has_dup_keys(&mut self, can_use_prev: bool, unchanged: bool) {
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
#[doc(hidden)] pub fn push_prev_gaps(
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
#[doc(hidden)] pub fn covers_all_unchanged(prev_len: usize, next_len: usize, spans: &[ReusedItemSpan]) -> bool {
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

#[inline] #[doc(hidden)] pub fn clear_if_over<T>(v: &mut Vec<T>, max_cap: usize) { v.clear(); if v.capacity() > max_cap { v.shrink_to(0); } }
#[inline] fn trim_keep<T>(v: &mut Vec<T>) {
    let target = v.len().saturating_add(v.len() / 4).max(64);
    if v.capacity() > target.max(OVERSIZED_FLOOR) { v.shrink_to(target); }
}
#[inline] #[doc(hidden)] pub fn opt_to_u32(v: Option<usize>) -> u32 { v.map_or(NONE, |x| x as u32) }
#[inline] #[doc(hidden)] pub fn u32_to_opt(v: u32) -> Option<usize> { (v != NONE).then_some(v as usize) }
#[inline] #[doc(hidden)] pub fn sum_shifts(scrollers: &[(usize, [f64; 2])]) -> [f64; 2] {
    scrollers.iter().fold([0.0f64; 2], |acc, &(_, off)| [acc[0] + off[0], acc[1] + off[1]])
}
#[inline]
#[doc(hidden)] pub fn remap_parent(p: Option<usize>, old_outer: Option<usize>, new_outer: Option<usize>, old_is: usize, new_is: usize) -> Option<usize> {
    if p == old_outer { new_outer } else { p.map(|idx| new_is + (idx - old_is)) }
}

#[doc(hidden)] pub fn push_reused_span(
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

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn restore_inline(
    prev_flags: u32, prev_id: NodeId, inlines: &HashMap<NodeId, CachedInline>,
    i: usize, node_parent: Option<usize>, dfs_to_slot: &[u32], new_is: usize,
    inline: &mut Option<Inline>, inline_gen: &mut u64,
) {
    if (prev_flags & F_END_INLINE_NONE) != 0 {
        *inline = None;
        *inline_gen = inline_gen.wrapping_add(1);
    } else if (prev_flags & F_END_INLINE_SOME) != 0 && let Some(&ci) = inlines.get(&prev_id) {
        let parent = if ci.rel_parent == NONE { None }
            else if ci.rel_parent == OUTER_NODE { node_parent }
            else { dfs_to_slot.get(i + ci.rel_parent as usize).map(|&s| s as usize) };
        *inline = Some(Inline {
            parent, item: new_is + ci.rel_item as usize,
            right: ci.right, top: ci.top, bottom: ci.bottom,
            style: ci.style, case: ci.case, selectable: ci.selectable, flow: ci.flow, lang: ci.lang,
        });
        *inline_gen = inline_gen.wrapping_add(1);
    }
}
