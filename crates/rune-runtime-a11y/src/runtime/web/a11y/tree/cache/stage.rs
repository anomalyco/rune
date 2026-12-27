//! Staged delta segments, in-place [`MirrorTreeCache::apply_staged`], and [`StagedSink`].
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::rc::Rc;

use rune_motion::NodeId;

use super::super::super::text::Inline;
use super::super::super::{A11yItem, patch};
use super::super::MirrorSink;
use super::super::pose::MirrorPose;
use super::buf::{
    CachedInline, CachedItem, CachedWebNode, F_CLEARS_FLOW, F_DESC_CARET, F_DESC_MASK,
    F_DESC_NO_REUSE, F_END_INLINE_MASK, F_END_INLINE_NONE, F_END_INLINE_SOME, F_EXTENDED_BY_NEXT,
    F_NON_CONTIG, F_NO_REUSE_MASK, MirrorTreeCache, NONE, OVERSIZED_FLOOR, OpenRec, PrevMeta,
    ReusedItemSpan, clear_if_over, clone_cached_item, opt_to_u32, push_prev_gaps, push_reused_span,
    remap_parent, restore_inline, u32_to_opt,
};
use crate::runtime::HashMap;
#[cfg(any(test, feature = "test-helpers"))]
use super::buf::MirrorWalkStats;
use crate::el::Flow;
use crate::runtime::Node;
use crate::text::Language;

/// One staged slice of the next `cur.items` sequence.
#[derive(Clone, Copy)]
#[doc(hidden)] pub enum ItemSeg {
    Reused { old_start: u32, len: u32, old_outer: u32, new_outer: u32, node_delta: i32 },
    Fresh { len: u32 },
}

/// One staged slice of the next `cur.nodes` / `cur.poses` sequence.
#[derive(Clone, Copy)]
#[doc(hidden)] pub enum NodeSeg {
    Reused {
        old_start: u32,
        len: u32,
        item_delta: i32,
        old_outer: u32,
        new_outer: u32,
        old_parent: u32,
        new_parent: u32,
    },
    Fresh { len: u32 },
}

/// Reusable delta-staging buffers applied in place onto `CachedBuf` after a Stage 2 walk.
#[derive(Default)]
#[doc(hidden)] pub struct StageBuf {
    #[doc(hidden)] pub staged_items: Vec<CachedItem>,
    #[doc(hidden)] pub item_segs: Vec<ItemSeg>,
    #[doc(hidden)] pub item_seg_ends: Vec<u32>,
    #[doc(hidden)] pub item_fresh_starts: Vec<u32>,
    #[doc(hidden)] pub new_items_len: usize,
    #[doc(hidden)] pub staged_nodes: Vec<CachedWebNode>,
    #[doc(hidden)] pub staged_poses: Vec<MirrorPose>,
    #[doc(hidden)] pub node_segs: Vec<NodeSeg>,
    #[doc(hidden)] pub staged_inlines: Vec<(NodeId, CachedInline)>,
    #[doc(hidden)] pub staged_skip_patches: Vec<(u32, u32)>,
    #[doc(hidden)] pub staged_lifted: Vec<u32>,
    #[doc(hidden)] pub staged_node_flags_or: Vec<(u32, u32)>,
    #[doc(hidden)] pub next_scroller_nodes: Vec<u32>,
    #[doc(hidden)] pub next_scroll_subtrees: Vec<u32>,
    #[doc(hidden)] pub next_has_unpushed_scroller: bool,
    #[doc(hidden)] pub saw_caret: bool,
    item_tail_opt: Vec<Option<CachedItem>>,
    node_tail: Vec<CachedWebNode>,
    pose_tail: Vec<MirrorPose>,
    old_node_spans: Vec<(usize, usize)>,
}

impl StageBuf {
    #[doc(hidden)] pub fn clear(&mut self) {
        self.staged_items.clear();
        self.item_segs.clear();
        self.item_seg_ends.clear();
        self.item_fresh_starts.clear();
        self.new_items_len = 0;
        self.staged_nodes.clear();
        self.staged_poses.clear();
        self.node_segs.clear();
        self.staged_inlines.clear();
        self.staged_skip_patches.clear();
        self.staged_lifted.clear();
        self.staged_node_flags_or.clear();
        self.next_scroller_nodes.clear();
        self.next_scroll_subtrees.clear();
        self.next_has_unpushed_scroller = false;
        self.saw_caret = false;
    }

    #[doc(hidden)] pub fn trim(&mut self, n_cap: usize, i_cap: usize) {
        clear_if_over(&mut self.staged_items, i_cap);
        clear_if_over(&mut self.item_segs, i_cap);
        clear_if_over(&mut self.item_seg_ends, i_cap);
        clear_if_over(&mut self.item_fresh_starts, i_cap);
        clear_if_over(&mut self.staged_nodes, n_cap);
        clear_if_over(&mut self.staged_poses, n_cap);
        clear_if_over(&mut self.node_segs, n_cap);
        clear_if_over(&mut self.staged_inlines, n_cap);
        clear_if_over(&mut self.staged_skip_patches, i_cap);
        clear_if_over(&mut self.staged_lifted, i_cap);
        clear_if_over(&mut self.staged_node_flags_or, n_cap);
        clear_if_over(&mut self.next_scroller_nodes, n_cap);
        clear_if_over(&mut self.next_scroll_subtrees, n_cap);
        clear_if_over(&mut self.item_tail_opt, i_cap);
        clear_if_over(&mut self.node_tail, n_cap);
        clear_if_over(&mut self.pose_tail, n_cap);
        clear_if_over(&mut self.old_node_spans, n_cap);
    }

    #[inline]
    fn item_seg(&self, idx: usize) -> (usize, usize) {
        let n = self.item_seg_ends.len();
        let seg_i = if n > 0
            && idx < self.item_seg_ends[n - 1] as usize
            && (n == 1 || idx >= self.item_seg_ends[n - 2] as usize)
        {
            n - 1
        } else {
            self.item_seg_ends.partition_point(|&e| e as usize <= idx)
        };
        let seg_start = if seg_i == 0 { 0 } else { self.item_seg_ends[seg_i - 1] as usize };
        (seg_i, seg_start)
    }

    #[inline]
    #[doc(hidden)] pub fn item_at<'a>(&'a self, prev_items: &'a [CachedItem], idx: usize) -> &'a CachedItem {
        let (seg_i, seg_start) = self.item_seg(idx);
        let off = idx - seg_start;
        match self.item_segs[seg_i] {
            ItemSeg::Reused { old_start, .. } => &prev_items[old_start as usize + off],
            ItemSeg::Fresh { .. } => &self.staged_items[self.item_fresh_starts[seg_i] as usize + off],
        }
    }

    #[inline]
    #[doc(hidden)] pub fn parent_at(&self, prev_items: &[CachedItem], idx: usize) -> Option<usize> {
        let (seg_i, seg_start) = self.item_seg(idx);
        let off = idx - seg_start;
        match self.item_segs[seg_i] {
            ItemSeg::Reused { old_start, old_outer, new_outer, .. } => {
                let old_idx = old_start as usize + off;
                remap_parent(
                    prev_items[old_idx].parent,
                    u32_to_opt(old_outer),
                    u32_to_opt(new_outer),
                    old_start as usize,
                    seg_start,
                )
            }
            ItemSeg::Fresh { .. } => self.staged_items[self.item_fresh_starts[seg_i] as usize + off].parent,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn push_fresh_item(&mut self, ci: CachedItem) {
        let staged_start = self.staged_items.len() as u32;
        self.staged_items.push(ci);
        self.new_items_len += 1;
        if let Some(ItemSeg::Fresh { len }) = self.item_segs.last_mut() {
            *len += 1;
            *self.item_seg_ends.last_mut().unwrap() = self.new_items_len as u32;
        } else {
            self.item_segs.push(ItemSeg::Fresh { len: 1 });
            self.item_seg_ends.push(self.new_items_len as u32);
            self.item_fresh_starts.push(staged_start);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn push_reused_items(
        &mut self, old_start: u32, len: u32, old_outer: u32, new_outer: u32, node_delta: i32,
    ) {
        if len == 0 { return; }
        self.new_items_len += len as usize;
        if let Some(ItemSeg::Reused {
            old_start: ls, len: ll, old_outer: loo, new_outer: lno, node_delta: lnd,
        }) = self.item_segs.last_mut()
            && *ls + *ll == old_start
            && *loo == old_outer
            && *lno == new_outer
            && *lnd == node_delta
        {
            *ll += len;
            *self.item_seg_ends.last_mut().unwrap() = self.new_items_len as u32;
        } else {
            self.item_segs.push(ItemSeg::Reused { old_start, len, old_outer, new_outer, node_delta });
            self.item_seg_ends.push(self.new_items_len as u32);
            self.item_fresh_starts.push(0);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn push_fresh_node(&mut self, rec: CachedWebNode, pose: MirrorPose) -> u32 {
        let idx = self.staged_nodes.len() as u32;
        self.staged_nodes.push(rec);
        self.staged_poses.push(pose);
        if let Some(NodeSeg::Fresh { len }) = self.node_segs.last_mut() {
            *len += 1;
        } else {
            self.node_segs.push(NodeSeg::Fresh { len: 1 });
        }
        idx
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[doc(hidden)] pub fn push_reused_nodes(
        &mut self, old_start: u32, len: u32, item_delta: i32, old_outer: u32, new_outer: u32,
        old_parent: u32, new_parent: u32,
    ) {
        if len == 0 { return; }
        if let Some(NodeSeg::Reused {
            old_start: ls, len: ll, item_delta: ld, old_outer: loo, new_outer: lno,
            old_parent: lop, new_parent: lnp,
        }) = self.node_segs.last_mut()
            && *ls + *ll == old_start && *ld == item_delta && *loo == old_outer && *lno == new_outer
            && *lop == old_parent && *lnp == new_parent
        {
            *ll += len;
        } else {
            self.node_segs.push(NodeSeg::Reused { old_start, len, item_delta, old_outer, new_outer, old_parent, new_parent });
        }
    }

    #[doc(hidden)] pub fn materialize_last_item(
        &mut self,
        prev_items: &[CachedItem],
        reused_spans: &mut Vec<ReusedItemSpan>,
        next_rev: &mut u64,
        #[cfg(any(test, feature = "test-helpers"))] items_rebuilt: &mut usize,
        #[cfg(any(test, feature = "test-helpers"))] items_reused: &mut usize,
        #[cfg(any(test, feature = "test-helpers"))] items_cloned: &mut usize,
    ) -> Option<u32> {
        let last_idx = self.new_items_len.checked_sub(1)?;
        if let Some(sp) = reused_spans.last_mut() && sp.new_start + sp.len == last_idx + 1 {
            sp.len -= 1;
            if sp.len == 0 { reused_spans.pop(); }
            #[cfg(any(test, feature = "test-helpers"))] {
                *items_reused = items_reused.saturating_sub(1);
                *items_rebuilt += 1;
            }
        }
        match *self.item_segs.last()? {
            ItemSeg::Fresh { .. } => {
                let ci = self.staged_items.last_mut()?;
                *next_rev = next_rev.wrapping_add(1).max(1);
                ci.rev = *next_rev;
                Some(ci.owner)
            }
            ItemSeg::Reused { old_start, len, old_outer, new_outer, node_delta } => {
                let seg_len = len as usize;
                let old_idx = old_start as usize + seg_len - 1;
                let seg_new_start = last_idx + 1 - seg_len;
                let old_ci = &prev_items[old_idx];
                *next_rev = next_rev.wrapping_add(1).max(1);
                let owner = old_ci.owner.wrapping_add_signed(node_delta);
                let mut cloned = clone_cached_item(old_ci);
                cloned.parent = remap_parent(
                    old_ci.parent, u32_to_opt(old_outer), u32_to_opt(new_outer), old_start as usize, seg_new_start,
                );
                cloned.rev = *next_rev;
                cloned.owner = owner;
                if seg_len == 1 {
                    self.item_segs.pop();
                    self.item_seg_ends.pop();
                    self.item_fresh_starts.pop();
                } else {
                    if let Some(ItemSeg::Reused { len: l, .. }) = self.item_segs.last_mut() { *l -= 1; }
                    if let Some(e) = self.item_seg_ends.last_mut() { *e -= 1; }
                }
                let staged_start = self.staged_items.len() as u32;
                self.staged_items.push(cloned);
                self.item_segs.push(ItemSeg::Fresh { len: 1 });
                self.item_seg_ends.push((last_idx + 1) as u32);
                self.item_fresh_starts.push(staged_start);
                #[cfg(any(test, feature = "test-helpers"))] { *items_cloned += 1; }
                Some(owner)
            }
        }
    }
}

impl MirrorTreeCache {
    /// Commits `self.stage` onto `self.cur` in place after capturing sparse `prev_gaps`.
    #[doc(hidden)] pub fn apply_staged(
        &mut self,
        can_use_prev: bool,
        prev_build_id: u64,
        prev_has_dup_keys: bool,
        unchanged: bool,
        #[cfg(any(test, feature = "test-helpers"))] items_cloned: &mut usize,
    ) {
        self.prev_gaps.clear();
        self.old_spans_map.clear();
        self.reused_old_sorted = true;
        let prev_items_len = self.cur.items.len();
        let items_disjoint = if can_use_prev && prev_build_id != 0 {
            let (mut sorted, mut prev_os) = (true, 0usize);
            for sp in &self.reused_spans {
                if sp.old_start < prev_os { sorted = false; }
                prev_os = sp.old_start;
            }
            self.reused_old_sorted = sorted;
            let disjoint = if sorted {
                let mut end = 0usize;
                self.reused_spans.iter().all(|sp| {
                    let Some(ne) = sp.old_start.checked_add(sp.len) else { return false; };
                    let ok = sp.old_start >= end && ne <= prev_items_len;
                    end = ne;
                    ok
                })
            } else {
                self.old_spans_map.reserve(self.reused_spans.len());
                for sp in &self.reused_spans { self.old_spans_map.push((sp.old_start, sp.len, sp.new_start)); }
                rune_core::sort::small_sort_unstable_by(&mut self.old_spans_map, |a, b| a.0 < b.0);
                let mut end = 0usize;
                self.old_spans_map.iter().all(|&(os, l, _)| {
                    let Some(ne) = os.checked_add(l) else { return false; };
                    let ok = os >= end && ne <= prev_items_len;
                    end = ne;
                    ok
                })
            };
            if disjoint {
                self.prev_meta = PrevMeta { build_id: prev_build_id, has_dup_keys: prev_has_dup_keys, items_len: prev_items_len };
                if !prev_has_dup_keys && !unchanged {
                    let empty = Rc::clone(self.empty_key.get_or_insert_with(|| Rc::from("")));
                    let (cur_items, prev_gaps) = (&self.cur.items, &mut self.prev_gaps);
                    let mut pos = 0usize;
                    if sorted {
                        for sp in &self.reused_spans {
                            push_prev_gaps(cur_items, prev_gaps, &empty, pos, sp.old_start);
                            pos = sp.old_start + sp.len;
                        }
                    } else {
                        for &(os, l, _) in &self.old_spans_map {
                            push_prev_gaps(cur_items, prev_gaps, &empty, pos, os);
                            pos = os + l;
                        }
                    }
                    push_prev_gaps(cur_items, prev_gaps, &empty, pos, prev_items_len);
                }
            } else {
                self.prev_meta = PrevMeta::default();
                self.old_spans_map.clear();
                self.reused_old_sorted = true;
            }
            disjoint
        } else {
            self.prev_meta = PrevMeta::default();
            true
        };

        if !can_use_prev {
            self.cur.inlines.clear();
        } else if !self.cur.inlines.is_empty() {
            let old_ns = &mut self.stage.old_node_spans;
            old_ns.clear();
            let (mut sorted, mut prev_os) = (true, 0usize);
            for &seg in &self.stage.node_segs {
                if let NodeSeg::Reused { old_start, len, .. } = seg {
                    let os = old_start as usize;
                    if os < prev_os { sorted = false; }
                    prev_os = os;
                    old_ns.push((os, len as usize));
                }
            }
            if !sorted {
                rune_core::sort::small_sort_unstable_by(old_ns, |a, b| a.0 < b.0);
            }
            let old_n_len = self.cur.nodes.len();
            let mut pos = 0usize;
            for &(os, l) in old_ns.iter() {
                for oi in pos..os.min(old_n_len) {
                    if (self.cur.nodes[oi].flags & F_END_INLINE_SOME) != 0 {
                        self.cur.inlines.remove(&self.cur.nodes[oi].id);
                    }
                }
                pos = pos.max(os + l);
            }
            for oi in pos..old_n_len {
                if (self.cur.nodes[oi].flags & F_END_INLINE_SOME) != 0 {
                    self.cur.inlines.remove(&self.cur.nodes[oi].id);
                }
            }
        }
        for (id, ci) in self.stage.staged_inlines.drain(..) {
            self.cur.inlines.insert(id, ci);
        }

        if !can_use_prev {
            std::mem::swap(&mut self.cur.items, &mut self.stage.staged_items);
            clear_if_over(&mut self.stage.staged_items, OVERSIZED_FLOOR);
            std::mem::swap(&mut self.cur.nodes, &mut self.stage.staged_nodes);
            clear_if_over(&mut self.stage.staged_nodes, OVERSIZED_FLOOR);
            std::mem::swap(&mut self.cur.poses, &mut self.stage.staged_poses);
            clear_if_over(&mut self.stage.staged_poses, OVERSIZED_FLOOR);
        } else {
            apply_item_segs(&mut self.cur.items, &mut self.stage, items_disjoint, #[cfg(any(test, feature = "test-helpers"))] items_cloned);
            apply_node_segs(&mut self.cur.nodes, &mut self.cur.poses, &mut self.stage);
        }
        for (ii, sl) in self.stage.staged_skip_patches.drain(..) {
            self.cur.items[ii as usize].skip_len = sl;
            self.cur.items[ii as usize].has_lifted = false;
        }
        for ii in self.stage.staged_lifted.drain(..) { self.cur.items[ii as usize].has_lifted = true; }
        for (ni, bits) in self.stage.staged_node_flags_or.drain(..) {
            let idx = ni as usize;
            if idx < self.cur.nodes.len() {
                self.cur.nodes[idx].flags |= bits;
                if (bits & (F_NO_REUSE_MASK | F_NON_CONTIG)) != 0 {
                    let mut cur_i = idx;
                    while self.cur.nodes[cur_i].up != 0
                        && let Some(p) = cur_i.checked_sub(self.cur.nodes[cur_i].up as usize)
                    {
                        let rel = (cur_i - p) as u32;
                        let narrowed = rel < self.cur.nodes[p].first_desc_flag;
                        if narrowed { self.cur.nodes[p].first_desc_flag = rel; }
                        if (self.cur.nodes[p].child_desc & F_DESC_NO_REUSE) != 0 && !narrowed { break; }
                        self.cur.nodes[p].flags |= F_DESC_NO_REUSE;
                        self.cur.nodes[p].child_desc |= F_DESC_NO_REUSE;
                        cur_i = p;
                    }
                }
            }
        }
        std::mem::swap(&mut self.cur.scroller_nodes, &mut self.stage.next_scroller_nodes);
        std::mem::swap(&mut self.cur.scroll_subtrees, &mut self.stage.next_scroll_subtrees);
        self.cur.has_unpushed_scroller = self.stage.next_has_unpushed_scroller;
        self.cur.has_caret = self.stage.saw_caret;
    }
}

fn apply_item_segs(
    cur_items: &mut Vec<CachedItem>,
    stage: &mut StageBuf,
    disjoint: bool,
    #[cfg(any(test, feature = "test-helpers"))] items_cloned: &mut usize,
) {
    if !disjoint {
        let mut next = Vec::with_capacity(stage.new_items_len);
        let mut drain_it = stage.staged_items.drain(..);
        for &seg in &stage.item_segs {
            match seg {
                ItemSeg::Reused { old_start, len, old_outer, new_outer, node_delta } => {
                    let (old_is, new_is) = (old_start as usize, next.len());
                    let (old_o, new_o) = (u32_to_opt(old_outer), u32_to_opt(new_outer));
                    for k in 0..len as usize {
                        let mut ci = clone_cached_item(&cur_items[old_is + k]);
                        ci.parent = remap_parent(ci.parent, old_o, new_o, old_is, new_is);
                        if node_delta != 0 { ci.owner = ci.owner.wrapping_add_signed(node_delta); }
                        next.push(ci);
                        #[cfg(any(test, feature = "test-helpers"))] { *items_cloned += 1; }
                    }
                }
                ItemSeg::Fresh { len } => next.extend(drain_it.by_ref().take(len as usize)),
            }
        }
        *cur_items = next;
        return;
    }
    let (mut seg_i, mut prefix_end) = (0usize, 0usize);
    while let Some(&ItemSeg::Reused { old_start, len, old_outer, new_outer, node_delta }) = stage.item_segs.get(seg_i)
        && old_start as usize == prefix_end
        && old_outer == new_outer
        && node_delta == 0
    {
        prefix_end += len as usize;
        seg_i += 1;
    }
    let (mut all_in_place, mut all_ge_prefix, mut p) = (true, true, prefix_end);
    for &seg in &stage.item_segs[seg_i..] {
        match seg {
            ItemSeg::Reused { old_start, len, old_outer, new_outer, node_delta } => {
                let os = old_start as usize;
                if os != p || old_outer != new_outer || node_delta != 0 { all_in_place = false; }
                if os < prefix_end { all_ge_prefix = false; }
                p += len as usize;
            }
            ItemSeg::Fresh { len } => p += len as usize,
        }
    }
    if all_in_place {
        let mut pos = prefix_end;
        let mut drain_it = stage.staged_items.drain(..);
        for &seg in &stage.item_segs[seg_i..] {
            match seg {
                ItemSeg::Reused { len, .. } => pos += len as usize,
                ItemSeg::Fresh { len } => {
                    for _ in 0..len {
                        let item = drain_it.next().unwrap();
                        if pos < cur_items.len() { cur_items[pos] = item; } else { cur_items.push(item); }
                        pos += 1;
                    }
                }
            }
        }
        cur_items.truncate(pos);
        return;
    }
    if !all_ge_prefix { seg_i = 0; prefix_end = 0; }
    stage.item_tail_opt.clear();
    stage.item_tail_opt.extend(cur_items.drain(prefix_end..).map(Some));
    cur_items.reserve(stage.new_items_len.saturating_sub(cur_items.len()));
    let mut drain_it = stage.staged_items.drain(..);
    for &seg in &stage.item_segs[seg_i..] {
        match seg {
            ItemSeg::Reused { old_start, len, old_outer, new_outer, node_delta } => {
                let (old_is, new_is) = (old_start as usize, cur_items.len());
                let (old_o, new_o) = (u32_to_opt(old_outer), u32_to_opt(new_outer));
                let need_remap = old_is != new_is || old_o != new_o || node_delta != 0;
                for k in 0..len as usize {
                    let mut ci = stage.item_tail_opt[(old_is + k) - prefix_end].take().unwrap();
                    if need_remap {
                        ci.parent = remap_parent(ci.parent, old_o, new_o, old_is, new_is);
                        if node_delta != 0 { ci.owner = ci.owner.wrapping_add_signed(node_delta); }
                    }
                    cur_items.push(ci);
                }
            }
            ItemSeg::Fresh { len } => cur_items.extend(drain_it.by_ref().take(len as usize)),
        }
    }
    stage.item_tail_opt.clear();
}

#[inline]
fn parent_up_changed(old_parent: u32, new_parent: u32, node_delta: i32) -> bool {
    if old_parent == NONE || new_parent == NONE {
        old_parent != new_parent
    } else {
        old_parent.wrapping_add_signed(node_delta) != new_parent
    }
}

fn apply_node_segs(cur_nodes: &mut Vec<CachedWebNode>, cur_poses: &mut Vec<MirrorPose>, stage: &mut StageBuf) {
    let (mut seg_i, mut prefix_end) = (0usize, 0usize);
    while let Some(&NodeSeg::Reused { old_start, len, item_delta, old_outer, new_outer, old_parent, new_parent }) = stage.node_segs.get(seg_i)
        && old_start as usize == prefix_end && item_delta == 0 && old_outer == new_outer && old_parent == new_parent
    {
        prefix_end += len as usize;
        seg_i += 1;
    }
    let (mut all_in_place, mut all_ge_prefix, mut p) = (true, true, prefix_end);
    for &seg in &stage.node_segs[seg_i..] {
        match seg {
            NodeSeg::Reused { old_start, len, item_delta, old_outer, new_outer, old_parent, new_parent } => {
                let os = old_start as usize;
                if os != p || item_delta != 0 || old_outer != new_outer || old_parent != new_parent { all_in_place = false; }
                if os < prefix_end { all_ge_prefix = false; }
                p += len as usize;
            }
            NodeSeg::Fresh { len } => p += len as usize,
        }
    }
    if all_in_place {
        let mut pos = prefix_end;
        let mut nd = stage.staged_nodes.drain(..);
        let mut pd = stage.staged_poses.drain(..);
        for &seg in &stage.node_segs[seg_i..] {
            match seg {
                NodeSeg::Reused { len, .. } => pos += len as usize,
                NodeSeg::Fresh { len } => {
                    for _ in 0..len {
                        let (rec, pose) = (nd.next().unwrap(), pd.next().unwrap());
                        if pos < cur_nodes.len() { cur_nodes[pos] = rec; cur_poses[pos] = pose; }
                        else { cur_nodes.push(rec); cur_poses.push(pose); }
                        pos += 1;
                    }
                }
            }
        }
        cur_nodes.truncate(pos);
        cur_poses.truncate(pos);
        return;
    }
    if !all_ge_prefix { seg_i = 0; prefix_end = 0; }
    stage.node_tail.clear();
    stage.node_tail.extend(cur_nodes.drain(prefix_end..));
    stage.pose_tail.clear();
    stage.pose_tail.extend(cur_poses.drain(prefix_end..));
    let mut nd = stage.staged_nodes.drain(..);
    let mut pd = stage.staged_poses.drain(..);
    for &seg in &stage.node_segs[seg_i..] {
        match seg {
            NodeSeg::Reused { old_start, len, item_delta, old_outer, new_outer, old_parent, new_parent } => {
                let (old_s, new_s) = (old_start as usize, cur_nodes.len());
                let node_delta = new_s as i32 - old_s as i32;
                let up_changed = parent_up_changed(old_parent, new_parent, node_delta);
                let need_remap = node_delta != 0 || item_delta != 0 || old_outer != new_outer || up_changed;
                for k in 0..len as usize {
                    let mut r = stage.node_tail[(old_s + k) - prefix_end];
                    if need_remap {
                        if up_changed && (r.up == 0 || (r.up as usize) > k) {
                            r.up = if new_parent == NONE { 0 } else { (new_s + k).saturating_sub(new_parent as usize) as u32 };
                        }
                        if node_delta != 0 { r.end = r.end.wrapping_add_signed(node_delta); }
                        if r.items_start != NONE {
                            if item_delta != 0 {
                                r.items_start = r.items_start.wrapping_add_signed(item_delta);
                                r.items_end = r.items_end.wrapping_add_signed(item_delta);
                                r.own_items_end = r.own_items_end.wrapping_add_signed(item_delta);
                            }
                            if r.outer_parent == old_outer { r.outer_parent = new_outer; }
                            else if r.outer_parent != NONE && item_delta != 0 {
                                r.outer_parent = r.outer_parent.wrapping_add_signed(item_delta);
                            }
                        }
                    }
                    cur_nodes.push(r);
                    cur_poses.push(stage.pose_tail[(old_s + k) - prefix_end]);
                }
            }
            NodeSeg::Fresh { len } => {
                cur_nodes.extend(nd.by_ref().take(len as usize));
                cur_poses.extend(pd.by_ref().take(len as usize));
            }
        }
    }
    stage.node_tail.clear();
    stage.pose_tail.clear();
}

#[inline]
#[doc(hidden)] pub fn parents_match(prev_items: &[CachedItem], stage: &StageBuf, old_outer: Option<usize>, new_outer: Option<usize>) -> bool {
    match (old_outer, new_outer) {
        (None, None) => true,
        (Some(op), Some(np)) => {
            let (oi, ni) = (&prev_items[op], stage.item_at(prev_items, np));
            oi.rev == ni.rev
                || (oi.key == ni.key
                    && oi.item.rect[0].to_bits() == ni.item.rect[0].to_bits()
                    && oi.item.rect[1].to_bits() == ni.item.rect[1].to_bits())
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn commit_skipped_subtree(
    prev_items: &[CachedItem], prev_inlines: &HashMap<NodeId, CachedInline>, prev_r: CachedWebNode,
    i: usize, o: usize, len: usize, node_parent: Option<usize>, node_parent_dfs: Option<usize>,
    dfs_to_slot: &[u32], outer_parent: Option<usize>, extra_desc: u32,
    stage: &mut StageBuf, reused_spans: &mut Vec<ReusedItemSpan>, parent_rec: Option<&OpenRec>,
    last_flow_parent: &mut Option<usize>, flow_gen: &mut u64,
    inline: &mut Option<Inline>, inline_gen: &mut u64,
    #[cfg(any(test, feature = "test-helpers"))] stats: &mut MirrorWalkStats,
) {
    let (old_is, old_ie) = (prev_r.items_start as usize, prev_r.items_end as usize);
    let (item_len, new_is) = (old_ie - old_is, stage.new_items_len);
    let old_outer = u32_to_opt(prev_r.outer_parent);
    let parent_same = parents_match(prev_items, stage, old_outer, outer_parent);
    let old_parent = if prev_r.up != 0 { o.checked_sub(prev_r.up as usize).map_or(NONE, |p| p as u32) } else { NONE };
    stage.push_reused_items(old_is as u32, item_len as u32, prev_r.outer_parent, opt_to_u32(outer_parent), i as i32 - o as i32);
    stage.push_reused_nodes(o as u32, len as u32, new_is as i32 - old_is as i32, prev_r.outer_parent, opt_to_u32(outer_parent), old_parent, opt_to_u32(node_parent_dfs));
    push_reused_span(reused_spans, old_is, new_is, item_len, old_outer, outer_parent, parent_same);
    fold_desc_flags(stage, parent_rec, i, (prev_r.flags | extra_desc) & F_DESC_MASK);
    if (prev_r.flags & F_CLEARS_FLOW) != 0 { *last_flow_parent = None; *flow_gen = flow_gen.wrapping_add(1); }
    restore_inline(prev_r.flags, prev_r.id, prev_inlines, i, node_parent, dfs_to_slot, new_is, inline, inline_gen);
    #[cfg(any(test, feature = "test-helpers"))] { stats.subtrees_reused += 1; stats.items_reused += item_len; }
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn commit_skipped_sibling_run(
    prev_items: &[CachedItem], prev_inlines: &HashMap<NodeId, CachedInline>,
    i: usize, o: usize, run_len: usize, old_p: usize, p: usize, p_slot: usize, dfs_to_slot: &[u32],
    old_is: usize, old_ie: usize, old_outer_u32: u32, outer_parent: Option<usize>,
    last_sib: usize, last_r: CachedWebNode, child_desc: u32, clears_flow: bool,
    stage: &mut StageBuf, reused_spans: &mut Vec<ReusedItemSpan>, parent_rec: &OpenRec,
    last_flow_parent: &mut Option<usize>, flow_gen: &mut u64,
    inline: &mut Option<Inline>, inline_gen: &mut u64,
    #[cfg(any(test, feature = "test-helpers"))] stats: &mut MirrorWalkStats,
) {
    let (item_len, new_is) = (old_ie - old_is, stage.new_items_len);
    let old_outer = u32_to_opt(old_outer_u32);
    let parent_same = parents_match(prev_items, stage, old_outer, outer_parent);
    stage.push_reused_items(old_is as u32, item_len as u32, old_outer_u32, opt_to_u32(outer_parent), i as i32 - o as i32);
    stage.push_reused_nodes(o as u32, run_len as u32, new_is as i32 - old_is as i32, old_outer_u32, opt_to_u32(outer_parent), old_p as u32, p as u32);
    push_reused_span(reused_spans, old_is, new_is, item_len, old_outer, outer_parent, parent_same);
    fold_desc_flags(stage, Some(parent_rec), i, child_desc & F_DESC_MASK);
    if clears_flow { *last_flow_parent = None; *flow_gen = flow_gen.wrapping_add(1); }
    let new_last_is = new_is + (last_r.items_start as usize - old_is);
    restore_inline(last_r.flags, last_r.id, prev_inlines, i + (last_sib - o), Some(p_slot), dfs_to_slot, new_last_is, inline, inline_gen);
    #[cfg(any(test, feature = "test-helpers"))] { stats.subtrees_reused += 1; stats.items_reused += item_len; }
}

#[inline]
#[doc(hidden)] pub fn fold_desc_flags(stage: &mut StageBuf, parent_rec: Option<&OpenRec>, child_node: usize, desc_bits: u32) {
    if desc_bits == 0 { return; }
    if (desc_bits & F_DESC_CARET) != 0 { stage.saw_caret = true; }
    if let Some(pr) = parent_rec {
        let slot = &mut stage.staged_nodes[pr.staged_idx as usize];
        slot.flags |= desc_bits;
        slot.child_desc |= desc_bits;
        let rel = child_node.saturating_sub(pr.node) as u32;
        if rel < slot.first_desc_flag { slot.first_desc_flag = rel; }
    }
}

#[doc(hidden)] pub fn close_web_node(
    nodes: &[Node], stage: &mut StageBuf, parent_rec: Option<&OpenRec>, r: OpenRec,
    inline: Option<Inline>, inline_gen: u64, flow_gen: u64,
) {
    close_web_node_with_parent(nodes.get(r.node).and_then(Node::parent), &[], stage, parent_rec, r, inline, inline_gen, flow_gen);
}

pub(super) fn close_web_node_with_parent(
    node_parent: Option<usize>, slot_to_dfs: &[u32], stage: &mut StageBuf, parent_rec: Option<&OpenRec>, r: OpenRec,
    inline: Option<Inline>, inline_gen: u64, flow_gen: u64,
) {
    let rec = &mut stage.staged_nodes[r.staged_idx as usize];
    let (items_start, id) = (rec.items_start as usize, rec.id);
    rec.items_end = stage.new_items_len as u32;
    if flow_gen != r.entry_flow_gen { rec.flags |= F_CLEARS_FLOW; }
    rec.flags &= !F_END_INLINE_MASK;
    if inline_gen != r.entry_inline_gen {
        if let Some(inl) = inline && inl.item >= items_start {
            rec.flags |= F_END_INLINE_SOME;
            stage.staged_inlines.push((id, CachedInline::from_inline_with_parent(node_parent, r.node, r.end, slot_to_dfs, items_start, inl)));
        } else {
            rec.flags |= F_END_INLINE_NONE;
        }
    }
    if (rec.flags & (F_NO_REUSE_MASK | F_NON_CONTIG)) != 0 { rec.flags |= F_DESC_NO_REUSE; }
    let desc = rec.flags & F_DESC_MASK;
    fold_desc_flags(stage, parent_rec, r.node, desc);
}

#[doc(hidden)] pub struct StagedSink<'a> {
    #[doc(hidden)] pub prev_items: &'a [CachedItem],
    #[doc(hidden)] pub stage: &'a mut StageBuf,
    #[doc(hidden)] pub reused_spans: &'a mut Vec<ReusedItemSpan>,
    #[doc(hidden)] pub next_rev: &'a mut u64,
    #[doc(hidden)] pub key_buf: &'a mut String,
    #[doc(hidden)] pub node_idx: usize,
    #[doc(hidden)] pub own_kind: u8,
    #[doc(hidden)] pub merged: bool,
    #[doc(hidden)] pub inline_candidate: bool,
    #[doc(hidden)] pub flow_gen: &'a mut u64,
    #[doc(hidden)] pub inline_gen: &'a mut u64,
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub items_rebuilt: &'a mut usize,
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub items_reused: &'a mut usize,
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub items_cloned: &'a mut usize,
}

impl MirrorSink for StagedSink<'_> {
    #[inline] fn len(&self) -> usize { self.stage.new_items_len }
    #[inline] fn flow_at(&self, idx: usize) -> Flow { self.stage.item_at(self.prev_items, idx).flow }
    #[inline] fn last_flow(&self) -> Option<Flow> { self.stage.new_items_len.checked_sub(1).map(|i| self.stage.item_at(self.prev_items, i).flow) }
    #[inline] fn lang_at(&self, idx: usize) -> Option<Language> { self.stage.item_at(self.prev_items, idx).lang }
    #[inline] fn last_lang(&self) -> Option<Option<Language>> { self.stage.new_items_len.checked_sub(1).map(|i| self.stage.item_at(self.prev_items, i).lang) }
    #[inline] fn role_at(&self, idx: usize) -> Option<&str> { self.stage.item_at(self.prev_items, idx).item.role }
    #[inline] fn parent_at(&self, idx: usize) -> Option<usize> { self.stage.parent_at(self.prev_items, idx) }
    #[inline] fn last_item(&self) -> Option<&A11yItem> { self.stage.new_items_len.checked_sub(1).map(|i| self.stage.item_at(self.prev_items, i).item.as_ref()) }
    #[inline] fn note_container(&mut self, kind: u8) { self.own_kind = kind; }
    #[inline] fn note_lifted(&mut self, idx: usize) { self.stage.staged_lifted.push(idx as u32); }
    #[inline] fn note_merged(&mut self) { self.merged = true; }
    #[inline] fn note_inline_candidate(&mut self) { self.inline_candidate = true; }
    #[inline] fn note_flow_write(&mut self) { *self.flow_gen = self.flow_gen.wrapping_add(1); }
    #[inline] fn note_inline_write(&mut self) { *self.inline_gen = self.inline_gen.wrapping_add(1); }

    fn last_item_mut(&mut self) -> Option<&mut A11yItem> {
        let owner = self.stage.materialize_last_item(
            self.prev_items, self.reused_spans, self.next_rev,
            #[cfg(any(test, feature = "test-helpers"))] self.items_rebuilt, #[cfg(any(test, feature = "test-helpers"))] self.items_reused, #[cfg(any(test, feature = "test-helpers"))] self.items_cloned,
        )?;
        self.stage.staged_node_flags_or.push((owner, F_EXTENDED_BY_NEXT));
        Some(Rc::make_mut(&mut self.stage.staged_items.last_mut()?.item))
    }

    fn push(&mut self, mut item: A11yItem, flow: Flow, lang: Option<Language>) {
        let parent = item.parent.take();
        self.key_buf.clear();
        let _ = patch::push_item_key(self.key_buf, &item);
        let key: Rc<str> = Rc::from(self.key_buf.as_str());
        *self.next_rev = self.next_rev.wrapping_add(1).max(1);
        self.stage.push_fresh_item(CachedItem {
            item: Rc::new(item), parent, key, flow, lang, rev: *self.next_rev, owner: self.node_idx as u32, skip_len: 1, has_lifted: false,
        });
        #[cfg(any(test, feature = "test-helpers"))] { *self.items_rebuilt += 1; }
    }
}
