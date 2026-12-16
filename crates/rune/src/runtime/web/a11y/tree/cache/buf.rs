//! Double-buffered snapshot storage, node records, `CachedInline` helpers, and [`CacheSink`] for
//! [`super::MirrorTreeCache`].
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::rc::Rc;

use crate::a11y::Role;
use rune_motion::NodeId;

use super::super::super::text::Inline;
use super::super::super::{A11yItem, patch};
use super::super::pose::MirrorPose;
use super::super::{MirrorSink, OWN_NONE};
use crate::TextCase;
use crate::el::Flow;
use crate::text::Language;
use crate::runtime::{HashMap, HashSet, Node};
use crate::tok::TextStyle;

pub(super) const NONE: u32 = u32::MAX;
pub(super) const KEEP_INLINE: u32 = u32::MAX - 1;
pub(super) const OUTER_NODE: u32 = u32::MAX - 1;
pub(super) const NO_SCROLL: [u32; 2] = [u32::MAX, u32::MAX];
pub(super) const OVERSIZED_FLOOR: usize = 512;

pub(super) const F_SUBTREE_GONE: u16 = 1 << 0;
pub(super) const F_DYNAMIC: u16 = 1 << 1;
pub(super) const F_HAS_RELATION: u16 = 1 << 2;
pub(super) const F_VIRTUAL: u16 = 1 << 3;
pub(super) const F_VIRTUAL_LIST: u16 = 1 << 4;
pub(super) const F_SCROLLER: u16 = 1 << 5;
pub(super) const F_POSITIONED_TEXT: u16 = 1 << 6;
pub(super) const F_CARET_MAYBE: u16 = 1 << 7;
pub(super) const F_CARET_BROWSABLE: u16 = 1 << 8;
pub(super) const F_FLOW_WORD: u16 = 1 << 9;
pub(super) const F_NON_CONTIG: u16 = 1 << 10;
pub(super) const F_PASS1_MASK: u16 = (1 << 11) - 1;
pub(super) const F_MERGED_INTO_PREV: u16 = 1 << 11;
pub(super) const F_EXTENDED_BY_NEXT: u16 = 1 << 12;
pub(super) const F_CLEARS_FLOW: u16 = 1 << 13;
pub(super) const F_INLINE_CANDIDATE: u16 = 1 << 14;
pub(super) const F_PASS3_MASK: u16 = F_MERGED_INTO_PREV | F_EXTENDED_BY_NEXT | F_CLEARS_FLOW | F_INLINE_CANDIDATE;
pub(super) const F_NO_REUSE_MASK: u16 = F_MERGED_INTO_PREV | F_EXTENDED_BY_NEXT | F_FLOW_WORD;

/// Deterministic walk counters for unit tests verifying clean-subtree reuse.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MirrorWalkStats {
    pub(crate) items_rebuilt: usize,
    pub(crate) items_reused: usize,
    pub(crate) subtrees_reused: usize,
    pub(crate) nodes_visited: usize,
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

/// Contiguous slice of [`CachedItem`]s copied unchanged from the previous walk into the current one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super::super) struct ReusedItemSpan {
    pub(in super::super::super) old_start: usize,
    pub(in super::super::super) new_start: usize,
    pub(in super::super::super) len: usize,
    pub(in super::super::super) old_outer_parent: Option<usize>,
    pub(in super::super::super) new_outer_parent: Option<usize>,
    pub(in super::super::super) parent_same: bool,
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
    rel_parent: u32,
    rel_item: u32,
    right: f32,
    top: f32,
    bottom: f32,
    style: TextStyle,
    case: Option<TextCase>,
    selectable: bool,
    flow: Flow,
    lang: Option<Language>,
}

#[derive(Clone, Copy)]
pub(super) struct CachedWebNode {
    pub(super) id: NodeId,
    pub(super) epoch: u32,
    pub(super) up: u32,
    pub(super) end: u32,
    pub(super) flags: u16,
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
    pub(super) end_inline: u32,
}

impl CachedWebNode {
    #[inline]
    pub(super) fn new_p1(
        id: NodeId, epoch: u32, up: u32, end: u32, flags: u16,
        rect_bits: [u32; 4], scroll_bits: [u32; 2], geom_hash: u64,
    ) -> Self {
        Self {
            id, epoch, up, end, flags, own_kind: OWN_NONE, own_role: None,
            rect_bits, scroll_bits, geom_hash, inh: WebInh::default(),
            items_start: NONE, items_end: 0, own_items_end: 0, outer_parent: NONE, end_inline: NONE,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct OpenRec {
    pub(super) end: usize,
    pub(super) node: usize,
    pub(super) entry_inline_gen: u64,
    pub(super) entry_flow_gen: u64,
}

/// One double-buffered walk snapshot produced by [`crate::runtime::RuntimeCore::sync_web_a11y_cache`].
#[derive(Default)]
pub(in super::super::super) struct CachedBuf {
    pub(in super::super::super) build_id: u64,
    pub(in super::super::super) has_dup_keys: bool,
    pub(super) global: GlobalStamp,
    pub(super) commits: u64,
    pub(super) nodes_gen: u64,
    pub(super) live_text_gen: u64,
    pub(super) live_layout_gen: u64,
    pub(super) modal_active: bool,
    pub(super) has_exiting: bool,
    pub(super) has_non_contig: bool,
    pub(super) nodes: Vec<CachedWebNode>,
    pub(in super::super::super) items: Vec<CachedItem>,
    pub(super) inlines: Vec<CachedInline>,
}

/// Double-buffered web mirror walk cache owned by [`super::super::super::A11yMirror`].
#[derive(Default)]
pub(in super::super::super) struct MirrorTreeCache {
    pub(super) prev: CachedBuf,
    pub(super) cur: CachedBuf,
    pub(super) reused_spans: Vec<ReusedItemSpan>,
    pub(super) next_build_id: u64,
    pub(super) next_rev: u64,
    pub(super) content_id: u64,
    pub(super) unchanged: bool,
    pub(super) ends: Vec<usize>,
    pub(super) selects: Vec<bool>,
    pub(super) old: Vec<u32>,
    pub(super) own_clean: Vec<bool>,
    pub(super) walk_clean: Vec<bool>,
    pub(super) caret_group: Vec<bool>,
    pub(super) expected_shift: Vec<[f64; 2]>,
    pub(super) child_shift: Vec<[f64; 2]>,
    pub(super) child_pose: Vec<MirrorPose>,
    pub(super) child_inh: Vec<WebInh>,
    pub(super) open_tmp: Vec<usize>,
    pub(super) open_stack: Vec<(usize, usize)>,
    pub(super) scrollers: Vec<(usize, [f64; 2])>,
    pub(super) rec_stack: Vec<OpenRec>,
    pub(super) by_id: HashMap<NodeId, u32>,
    pub(super) key_buf: String,
    live_keys: HashSet<Rc<str>>,
    old_spans: Vec<(usize, usize)>,
    #[cfg(test)]
    pub(super) last_stats: MirrorWalkStats,
}

impl MirrorTreeCache {
    #[inline] pub(in super::super::super) fn prev_buf(&self) -> &CachedBuf { &self.prev }
    #[inline] pub(in super::super::super) fn cur_buf(&self) -> &CachedBuf { &self.cur }
    #[inline] pub(in super::super::super) fn items(&self) -> &[CachedItem] { &self.cur.items }
    #[inline] pub(in super::super::super) fn reused_spans(&self) -> &[ReusedItemSpan] { &self.reused_spans }
    #[inline] pub(in super::super::super) fn last_sync_unchanged(&self) -> bool { self.unchanged }
    #[inline] pub(in super::super::super) fn content_id(&self) -> u64 { self.content_id }
    #[cfg(test)] pub(crate) fn last_stats(&self) -> MirrorWalkStats { self.last_stats }

    /// Releases references held by the two-builds-ago buffer after patch/snapshot consumption and
    /// trims excess backing capacity once a large tree shrinks.
    pub(in super::super::super) fn release_oversized_prev(&mut self) {
        let n_cap = self.cur.nodes.len().saturating_mul(2).max(OVERSIZED_FLOOR);
        let i_cap = self.cur.items.len().saturating_mul(2).max(OVERSIZED_FLOOR);
        let l_cap = self.cur.inlines.len().saturating_mul(2).max(OVERSIZED_FLOOR);
        self.prev.build_id = 0;
        clear_if_over(&mut self.prev.nodes, n_cap);
        clear_if_over(&mut self.prev.items, i_cap);
        clear_if_over(&mut self.prev.inlines, l_cap);
        if self.reused_spans.capacity() > i_cap { clear_if_over(&mut self.reused_spans, 0); }
    }

    pub(super) fn release_oversized_scratch(&mut self) {
        let n_cap = self.cur.nodes.len().saturating_mul(2).max(OVERSIZED_FLOOR);
        clear_if_over(&mut self.old, n_cap);
        clear_if_over(&mut self.own_clean, n_cap);
        clear_if_over(&mut self.walk_clean, n_cap);
        clear_if_over(&mut self.caret_group, n_cap);
        clear_if_over(&mut self.expected_shift, n_cap);
        clear_if_over(&mut self.child_shift, n_cap);
        clear_if_over(&mut self.child_pose, n_cap);
        clear_if_over(&mut self.child_inh, n_cap);
        clear_if_over(&mut self.open_tmp, n_cap);
        clear_if_over(&mut self.open_stack, n_cap);
        clear_if_over(&mut self.scrollers, n_cap);
        clear_if_over(&mut self.rec_stack, n_cap);
        self.by_id.clear();
        if self.by_id.capacity() > n_cap { self.by_id.shrink_to(0); }
        self.key_buf.clear();
        if self.key_buf.capacity() > OVERSIZED_FLOOR { self.key_buf.shrink_to(0); }
        let i_cap = self.cur.items.len().saturating_mul(2).max(OVERSIZED_FLOOR);
        clear_if_over(&mut self.old_spans, i_cap);
        if self.live_keys.capacity() > i_cap {
            let target = self.live_keys.len().saturating_add(self.live_keys.len() / 4).max(64);
            self.live_keys.shrink_to(target);
        }
        trim_keep(&mut self.ends);
        trim_keep(&mut self.selects);
    }

    /// Updates `cur.has_dup_keys` and the incremental `live_keys` set in `O(1)` when unchanged,
    /// `O(K)` when gap keys stay identical, `O(K_old + K_new)` on unique deltas, and `O(N)` only
    /// on cold builds or after a snapshot containing duplicate keys.
    pub(super) fn update_has_dup_keys(&mut self, can_use_prev: bool, unchanged: bool) {
        if unchanged {
            self.cur.has_dup_keys = self.prev.has_dup_keys;
            return;
        }
        if can_use_prev && !self.prev.has_dup_keys {
            if self.prev.items.len() == self.cur.items.len()
                && all_gaps_same_key(&self.prev.items, &self.cur.items, &self.reused_spans)
            {
                self.cur.has_dup_keys = false;
                return;
            }
            self.old_spans.clear();
            self.old_spans.reserve(self.reused_spans.len());
            let (mut sorted, mut prev_os) = (true, 0usize);
            for sp in &self.reused_spans {
                if sp.old_start < prev_os { sorted = false; }
                prev_os = sp.old_start;
                self.old_spans.push((sp.old_start, sp.len));
            }
            if !sorted { self.old_spans.sort_unstable_by_key(|&(s, _)| s); }
            let mut end = 0usize;
            let disjoint = self.old_spans.iter().all(|&(s, l)| {
                let Some(next_end) = s.checked_add(l) else { return false; };
                let ok = s >= end && next_end <= self.prev.items.len();
                end = next_end;
                ok
            });
            if disjoint {
                let mut pos = 0usize;
                for &(s, l) in &self.old_spans {
                    for oi in pos..s {
                        let ks: &str = &self.prev.items[oi].key;
                        self.live_keys.remove(ks);
                    }
                    pos = s + l;
                }
                for oi in pos..self.prev.items.len() {
                    let ks: &str = &self.prev.items[oi].key;
                    self.live_keys.remove(ks);
                }
                let mut dup = false;
                let mut npos = 0usize;
                'outer: for sp in &self.reused_spans {
                    for ni in npos..sp.new_start {
                        if !self.live_keys.insert(Rc::clone(&self.cur.items[ni].key)) {
                            dup = true;
                            break 'outer;
                        }
                    }
                    npos = sp.new_start + sp.len;
                }
                if !dup {
                    for ni in npos..self.cur.items.len() {
                        if !self.live_keys.insert(Rc::clone(&self.cur.items[ni].key)) {
                            dup = true;
                            break;
                        }
                    }
                }
                if dup { self.live_keys.clear(); }
                self.cur.has_dup_keys = dup;
                return;
            }
        }
        self.live_keys.clear();
        self.live_keys.reserve(self.cur.items.len());
        let mut dup = false;
        for ci in &self.cur.items {
            if !self.live_keys.insert(Rc::clone(&ci.key)) {
                dup = true;
                break;
            }
        }
        if dup { self.live_keys.clear(); }
        self.cur.has_dup_keys = dup;
    }
}

fn all_gaps_same_key(prev: &[CachedItem], cur: &[CachedItem], spans: &[ReusedItemSpan]) -> bool {
    let mut pos = 0usize;
    for sp in spans {
        if sp.old_start != sp.new_start { return false; }
        for idx in pos..sp.new_start {
            let (ok, nk): (&str, &str) = (&prev[idx].key, &cur[idx].key);
            if ok != nk { return false; }
        }
        pos = sp.new_start + sp.len;
    }
    for idx in pos..cur.len() {
        let (ok, nk): (&str, &str) = (&prev[idx].key, &cur[idx].key);
        if ok != nk { return false; }
    }
    true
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

#[inline]
fn clear_if_over<T>(v: &mut Vec<T>, max_cap: usize) {
    v.clear();
    if v.capacity() > max_cap { v.shrink_to(0); }
}

#[inline]
fn trim_keep<T>(v: &mut Vec<T>) {
    let target = v.len().saturating_add(v.len() / 4).max(64);
    if v.capacity() > target.max(OVERSIZED_FLOOR) { v.shrink_to(target); }
}

#[inline] pub(super) fn opt_to_u32(v: Option<usize>) -> u32 { v.map_or(NONE, |x| x as u32) }
#[inline] pub(super) fn u32_to_opt(v: u32) -> Option<usize> { (v != NONE).then_some(v as usize) }
#[inline] pub(super) fn same_shift(a: [f64; 2], b: [f64; 2]) -> bool { a[0] == b[0] && a[1] == b[1] }
#[inline] pub(super) fn sum_shifts(scrollers: &[(usize, [f64; 2])]) -> [f64; 2] {
    scrollers.iter().fold([0.0f64; 2], |acc, &(_, off)| [acc[0] + off[0], acc[1] + off[1]])
}

#[inline]
fn remap_parent(p: Option<usize>, old_outer: Option<usize>, new_outer: Option<usize>, old_is: usize, new_is: usize) -> Option<usize> {
    if p == old_outer { new_outer } else { p.map(|idx| new_is + (idx - old_is)) }
}

#[inline]
pub(super) fn parents_match(prev: &[CachedItem], cur: &[CachedItem], old_outer: Option<usize>, new_outer: Option<usize>) -> bool {
    match (old_outer, new_outer) {
        (None, None) => true,
        (Some(op), Some(np)) => {
            let (oi, ni) = (&prev[op], &cur[np]);
            oi.rev == ni.rev
                || (oi.key == ni.key
                    && oi.item.rect[0].to_bits() == ni.item.rect[0].to_bits()
                    && oi.item.rect[1].to_bits() == ni.item.rect[1].to_bits())
        }
        _ => false,
    }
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

pub(super) fn copy_subtree(
    prev: &CachedBuf, cur: &mut CachedBuf, i: usize, o: usize, len: usize,
    old_outer: Option<usize>, new_outer: Option<usize>,
) -> (usize, usize, usize) {
    let (old_is, old_ie) = (prev.nodes[o].items_start as usize, prev.nodes[o].items_end as usize);
    let item_len = old_ie - old_is;
    let new_is = cur.items.len();
    cur.items.reserve(item_len);
    for old_ci in &prev.items[old_is..old_ie] {
        cur.items.push(CachedItem {
            item: Rc::clone(&old_ci.item),
            parent: remap_parent(old_ci.parent, old_outer, new_outer, old_is, new_is),
            key: Rc::clone(&old_ci.key),
            flow: old_ci.flow,
            lang: old_ci.lang,
            rev: old_ci.rev,
            owner: (i + (old_ci.owner as usize - o)) as u32,
            skip_len: old_ci.skip_len,
        });
    }
    for k in 0..len {
        let src = &prev.nodes[o + k];
        if src.items_start == NONE { continue; }
        let dst = &mut cur.nodes[i + k];
        dst.inh = src.inh;
        dst.own_role = src.own_role;
        dst.own_kind = src.own_kind;
        dst.items_start = (new_is + (src.items_start as usize - old_is)) as u32;
        dst.items_end = (new_is + (src.items_end as usize - old_is)) as u32;
        dst.own_items_end = (new_is + (src.own_items_end as usize - old_is)) as u32;
        dst.outer_parent = opt_to_u32(remap_parent(u32_to_opt(src.outer_parent), old_outer, new_outer, old_is, new_is));
        dst.end_inline = if src.end_inline < KEEP_INLINE {
            let idx = cur.inlines.len() as u32;
            cur.inlines.push(prev.inlines[src.end_inline as usize]);
            idx
        } else { src.end_inline };
        dst.flags |= src.flags & F_PASS3_MASK;
    }
    (old_is, new_is, item_len)
}

pub(super) fn close_web_node(
    nodes: &[Node], cur: &mut CachedBuf, r: OpenRec, inline: Option<Inline>, inline_gen: u64, flow_gen: u64,
) {
    let items_start = cur.nodes[r.node].items_start as usize;
    cur.nodes[r.node].items_end = cur.items.len() as u32;
    if flow_gen != r.entry_flow_gen { cur.nodes[r.node].flags |= F_CLEARS_FLOW; }
    cur.nodes[r.node].end_inline = if inline_gen == r.entry_inline_gen {
        KEEP_INLINE
    } else if let Some(inl) = inline && inl.item >= items_start {
        let rel_parent = match inl.parent {
            None => NONE,
            Some(p) if Some(p) == nodes[r.node].parent() => OUTER_NODE,
            Some(p) if p >= r.node && p < r.end => (p - r.node) as u32,
            _ => NONE,
        };
        let idx = cur.inlines.len() as u32;
        cur.inlines.push(CachedInline {
            rel_parent, rel_item: (inl.item - items_start) as u32,
            right: inl.right, top: inl.top, bottom: inl.bottom,
            style: inl.style, case: inl.case, selectable: inl.selectable, flow: inl.flow, lang: inl.lang,
        });
        idx
    } else { NONE };
}

pub(super) fn restore_inline(
    prev_end: u32, inlines: &[CachedInline], i: usize, node_parent: Option<usize>,
    new_is: usize, inline: &mut Option<Inline>, inline_gen: &mut u64,
) {
    if prev_end == NONE {
        *inline = None;
        *inline_gen = inline_gen.wrapping_add(1);
    } else if prev_end < KEEP_INLINE {
        let ci = inlines[prev_end as usize];
        let parent = if ci.rel_parent == NONE { None } else if ci.rel_parent == OUTER_NODE { node_parent } else { Some(i + ci.rel_parent as usize) };
        *inline = Some(Inline {
            parent, item: new_is + ci.rel_item as usize,
            right: ci.right, top: ci.top, bottom: ci.bottom,
            style: ci.style, case: ci.case, selectable: ci.selectable, flow: ci.flow, lang: ci.lang,
        });
        *inline_gen = inline_gen.wrapping_add(1);
    }
}

pub(super) struct CacheSink<'a> {
    pub(super) cur_items: &'a mut Vec<CachedItem>,
    pub(super) cur_nodes: &'a mut [CachedWebNode],
    pub(super) reused_spans: &'a mut Vec<ReusedItemSpan>,
    pub(super) next_rev: &'a mut u64,
    pub(super) key_buf: &'a mut String,
    pub(super) node_idx: usize,
    pub(super) own_kind: u8,
    pub(super) merged: bool,
    pub(super) inline_candidate: bool,
    pub(super) flow_gen: &'a mut u64,
    pub(super) inline_gen: &'a mut u64,
    #[cfg(test)] pub(super) items_rebuilt: &'a mut usize,
    #[cfg(test)] pub(super) items_reused: &'a mut usize,
}

impl MirrorSink for CacheSink<'_> {
    #[inline] fn len(&self) -> usize { self.cur_items.len() }
    #[inline] fn flow_at(&self, idx: usize) -> Flow { self.cur_items[idx].flow }
    #[inline] fn last_flow(&self) -> Option<Flow> { self.cur_items.last().map(|c| c.flow) }
    #[inline] fn lang_at(&self, idx: usize) -> Option<Language> { self.cur_items[idx].lang }
    #[inline] fn last_lang(&self) -> Option<Option<Language>> { self.cur_items.last().map(|c| c.lang) }
    #[inline] fn last_item(&self) -> Option<&A11yItem> { self.cur_items.last().map(|c| c.item.as_ref()) }
    #[inline] fn note_container(&mut self, kind: u8) { self.own_kind = kind; }
    #[inline] fn note_merged(&mut self) { self.merged = true; }
    #[inline] fn note_inline_candidate(&mut self) { self.inline_candidate = true; }
    #[inline] fn note_flow_write(&mut self) { *self.flow_gen = self.flow_gen.wrapping_add(1); }
    #[inline] fn note_inline_write(&mut self) { *self.inline_gen = self.inline_gen.wrapping_add(1); }

    fn last_item_mut(&mut self) -> Option<&mut A11yItem> {
        let last_idx = self.cur_items.len().checked_sub(1)?;
        if let Some(sp) = self.reused_spans.last_mut() && sp.new_start + sp.len == last_idx + 1 {
            sp.len -= 1;
            if sp.len == 0 { self.reused_spans.pop(); }
            #[cfg(test)] { *self.items_reused = self.items_reused.saturating_sub(1); *self.items_rebuilt += 1; }
        }
        let ci = &mut self.cur_items[last_idx];
        let owner = ci.owner as usize;
        if owner < self.cur_nodes.len() { self.cur_nodes[owner].flags |= F_EXTENDED_BY_NEXT; }
        *self.next_rev = self.next_rev.wrapping_add(1).max(1);
        ci.rev = *self.next_rev;
        Some(Rc::make_mut(&mut ci.item))
    }

    fn push(&mut self, mut item: A11yItem, flow: Flow, lang: Option<Language>) {
        let parent = item.parent.take();
        self.key_buf.clear();
        let _ = patch::push_item_key(self.key_buf, &item);
        let key: Rc<str> = Rc::from(self.key_buf.as_str());
        *self.next_rev = self.next_rev.wrapping_add(1).max(1);
        self.cur_items.push(CachedItem {
            item: Rc::new(item), parent, key, flow, lang, rev: *self.next_rev, owner: self.node_idx as u32, skip_len: 1,
        });
        #[cfg(test)] { *self.items_rebuilt += 1; }
    }
}
