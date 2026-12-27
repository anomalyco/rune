//! Stage 1 scroll-only `O(1)` fast path for [`super::MirrorTreeCache`].
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::rc::Rc;

use super::super::super::helpers::takes_pointer;
use super::super::super::text::Inline;
use super::super::super::{A11yItem, patch};
use super::super::pose::MirrorPose;
use super::super::{MirrorSink, OWN_APP_SCROLL, OWN_SCROLL_X, WalkState, app_scroll_value};
use super::super::WebA11yTreeHelpers;
#[allow(unused_imports)]
use crate::runtime::web::ext::*;
#[cfg(any(test, feature = "test-helpers"))]
use super::buf::MirrorWalkStats;
use super::buf::{
    CachedInline, CachedItem, CachedWebNode, F_CLEARS_FLOW, F_DESC_FORCE_DRAWN, F_DESC_RETAINED,
    F_DESC_SCROLLER, F_END_INLINE_MASK, F_END_INLINE_NONE, F_END_INLINE_SOME, F_NO_REUSE_MASK,
    INH_IN_CONTROL, INH_PAGE_SELECT, MirrorTreeCache, NONE, PrevGapItem, PrevMeta, ReusedItemSpan,
    clone_cached_item, push_reused_span, sum_shifts, u32_to_opt,
};
use crate::el::{Flow, ScrollAxes};
use crate::runtime::RuntimeCore;
use crate::text::Language;

struct SubSink<'a> {
    prev_items: &'a [CachedItem],
    base_len: usize,
    sub_items: &'a mut Vec<CachedItem>,
    next_rev: &'a mut u64,
    key_buf: &'a mut String,
    node_idx: usize,
    inline_gen: &'a mut u64,
    flow_gen: &'a mut u64,
    aborted: bool,
}

impl MirrorSink for SubSink<'_> {
    #[inline] fn len(&self) -> usize { self.base_len + self.sub_items.len() }
    #[inline] fn flow_at(&self, idx: usize) -> Flow {
        if idx < self.base_len { self.prev_items[idx].flow } else { self.sub_items[idx - self.base_len].flow }
    }
    #[inline] fn last_flow(&self) -> Option<Flow> {
        self.sub_items.last().map(|c| c.flow).or_else(|| self.base_len.checked_sub(1).map(|i| self.prev_items[i].flow))
    }
    #[inline] fn lang_at(&self, idx: usize) -> Option<Language> {
        if idx < self.base_len { self.prev_items[idx].lang } else { self.sub_items[idx - self.base_len].lang }
    }
    #[inline] fn last_lang(&self) -> Option<Option<Language>> {
        self.sub_items.last().map(|c| c.lang).or_else(|| self.base_len.checked_sub(1).map(|i| self.prev_items[i].lang))
    }
    #[inline] fn role_at(&self, idx: usize) -> Option<&str> {
        if idx < self.base_len { self.prev_items[idx].item.role } else { self.sub_items[idx - self.base_len].item.role }
    }
    #[inline] fn parent_at(&self, idx: usize) -> Option<usize> {
        if idx < self.base_len { self.prev_items[idx].parent } else { self.sub_items[idx - self.base_len].parent }
    }
    #[inline] fn last_item(&self) -> Option<&A11yItem> {
        self.sub_items.last().map(|c| c.item.as_ref()).or_else(|| self.base_len.checked_sub(1).map(|i| self.prev_items[i].item.as_ref()))
    }
    #[inline] fn note_flow_write(&mut self) { *self.flow_gen = self.flow_gen.wrapping_add(1); }
    #[inline] fn note_inline_write(&mut self) { *self.inline_gen = self.inline_gen.wrapping_add(1); }
    #[inline] fn note_lifted(&mut self, idx: usize) {
        if idx >= self.base_len { self.sub_items[idx - self.base_len].has_lifted = true; } else { self.aborted = true; }
    }

    fn last_item_mut(&mut self) -> Option<&mut A11yItem> {
        let Some(ci) = self.sub_items.last_mut() else { self.aborted = true; return None; };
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
        self.sub_items.push(CachedItem {
            item: Rc::new(item), parent, key, flow, lang, rev: *self.next_rev, owner: self.node_idx as u32, skip_len: 1, has_lifted: false,
        });
    }
}

fn collect_ancestor_scrollers(
    core: &RuntimeCore, cached_nodes: &[CachedWebNode], slot_to_dfs: &[u32], idx: usize, out: &mut Vec<(usize, [f64; 2])>,
) {
    out.clear();
    let mut cur = core.tree.node(idx).parent();
    while let Some(a) = cur {
        if let Some(&raw) = slot_to_dfs.get(a).filter(|&&d| d != NONE) {
            let ad = raw as usize;
            let ok = cached_nodes[ad].own_kind;
            if ok == OWN_SCROLL_X || ok == OWN_APP_SCROLL {
                out.push((cached_nodes[ad].end as usize, core.node_scroll_shift(a, ok == OWN_SCROLL_X)));
            }
        }
        cur = core.tree.node(a).parent();
    }
    out.reverse();
}

/// Updates only mirrored scrollers and self-contained sticky, anchored, or `screen_box` subtrees
/// in place. Aborts before mutating `cache.cur` whenever any scroller shifts/resizes or any subtree
/// changes emitted item count, keys, parents, or trailing inline state.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_sync_scroll_only(
    core: &RuntimeCore,
    cache: &mut MirrorTreeCache,
    prev_build_id: u64,
    zoom: f32,
    is_page: bool,
    root_flow: Flow,
    root_lang: Option<Language>,
    root_pose: MirrorPose,
    #[cfg(any(test, feature = "test-helpers"))] stats: &mut MirrorWalkStats,
) -> bool {
    let slot_cap = core.tree.slot_cap();
    let cur = &cache.cur;
    let cur_map = cur.dfs_map();
    let dfs_len = cur.nodes.len();
    if cur_map.len() != dfs_len || cur_map.slot_cap() != slot_cap {
        return false;
    }
    let mut next_rev = cache.next_rev;
    let mut dirty_items: Vec<(usize, CachedItem)> = Vec::new();
    let mut dirty_scroll_bits: Vec<(usize, [u32; 2])> = Vec::new();
    let mut dirty_nodes: Vec<(usize, [u32; 4], MirrorPose)> = Vec::new();
    let mut anc_scrollers: Vec<(usize, [f64; 2])> = Vec::new();

    for &sd_u32 in &cur.scroller_nodes {
        #[cfg(any(test, feature = "test-helpers"))] { stats.probe_steps += 1; }
        let sd = sd_u32 as usize;
        let si = cur_map.slot(sd);
        let (n, prev_r) = (core.tree.node(si), cur.nodes[sd]);
        let is_sx = prev_r.own_kind == OWN_SCROLL_X;
        let up_pose = cur_map.parent_dfs(n.parent()).map_or(root_pose, |p| cur.poses[p]);
        collect_ancestor_scrollers(core, &cur.nodes, cur_map.slot_to_dfs, si, &mut anc_scrollers);
        let entering = sum_shifts(&anc_scrollers);
        let (rect, next_pose) = core.step_mirror_pose(si, up_pose, true, entering, true, zoom, is_sx);
        #[cfg(any(test, feature = "test-helpers"))] { stats.pose_steps += 1; }
        if rect.map(f32::to_bits) != prev_r.rect_bits || next_pose != cur.poses[sd] || next_pose.force_drawn {
            return false;
        }
        let (new_scroll_bits, _) = core.scroll_step(si, n, is_page, zoom, entering, true);
        if new_scroll_bits != prev_r.scroll_bits {
            dirty_scroll_bits.push((sd, new_scroll_bits));
            if !is_sx {
                let item_idx = prev_r.items_start as usize;
                let sh = core.node_scroll_shift(si, false);
                let mut ci = clone_cached_item(&cur.items[item_idx]);
                Rc::make_mut(&mut ci.item).scroll = Some(app_scroll_value(sh, zoom));
                next_rev = next_rev.wrapping_add(1).max(1);
                ci.rev = next_rev;
                dirty_items.push((item_idx, ci));
            }
        }
    }

    let mut sub_items: Vec<CachedItem> = Vec::new();
    let mut sub_poses: Vec<MirrorPose> = Vec::new();
    let mut sub_nodes: Vec<(usize, [u32; 4], MirrorPose)> = Vec::new();
    let mut open_stack: Vec<(usize, usize)> = Vec::new();
    let mut sub_moved_parents: Vec<usize> = Vec::new();
    let mut moved_parent_children: Vec<usize> = Vec::new();

    for &sub_u32 in &cur.scroll_subtrees {
        #[cfg(any(test, feature = "test-helpers"))] { stats.probe_steps += 1; }
        let sub = sub_u32 as usize;
        let sub_slot = cur_map.slot(sub);
        let prev_r = cur.nodes[sub];
        if (prev_r.flags & (F_DESC_SCROLLER | F_NO_REUSE_MASK)) != 0 || prev_r.items_start == NONE {
            return false;
        }
        let end = prev_r.end as usize;
        let (old_is, old_ie) = (prev_r.items_start as usize, prev_r.items_end as usize);
        let expected_count = old_ie - old_is;
        collect_ancestor_scrollers(core, &cur.nodes, cur_map.slot_to_dfs, sub_slot, &mut anc_scrollers);
        let entering = sum_shifts(&anc_scrollers);
        let up_pose = cur_map.parent_dfs(core.tree.node(sub_slot).parent()).map_or(root_pose, |p| cur.poses[p]);
        let (r0, p0) = core.step_mirror_pose(sub_slot, up_pose, true, entering, false, zoom, false);
        #[cfg(any(test, feature = "test-helpers"))] { stats.pose_steps += 1; }
        if r0.map(f32::to_bits) == prev_r.rect_bits
            && p0 == cur.poses[sub]
            && (prev_r.flags & (F_DESC_FORCE_DRAWN | F_DESC_RETAINED)) == 0
            && !p0.force_drawn
        {
            continue;
        }
        if p0.force_drawn != cur.poses[sub].force_drawn { return false; }
        if cache.ends.len() < end { cache.ends.resize(dfs_len, 0); }
        for k in sub..end { cache.ends[k] = cur.nodes[k].end as usize; }
        if is_page {
            if cache.selects.len() < slot_cap { cache.selects.resize(slot_cap, false); }
            for k in sub..end {
                let ks = cur_map.slot(k);
                let nk = core.tree.node(ks);
                let inh = if k == sub { (prev_r.inh.bits & INH_PAGE_SELECT) != 0 }
                    else { nk.parent().is_none_or(|p| cache.selects[p]) };
                cache.selects[ks] = inh && !nk.a11y.unselectable && !nk.selection_off() && !takes_pointer(nk);
            }
        }
        sub_items.clear();
        sub_nodes.clear();
        sub_poses.clear();
        sub_poses.resize(end - sub, root_pose);
        open_stack.clear();
        if let Some(op) = u32_to_opt(prev_r.outer_parent) { open_stack.push((end, op)); }
        let mut control_end = if (prev_r.inh.bits & INH_IN_CONTROL) != 0 { end } else { 0 };
        let (mut last_flow_parent, mut inline, mut flow_gen, mut inline_gen) = (None, None::<Inline>, 0u64, 0u64);
        let mut j = sub;
        while j < end {
            while open_stack.last().is_some_and(|&(oe, _)| j >= oe) {
                let (_, host) = open_stack.pop().unwrap();
                if host >= old_is { sub_items[host - old_is].skip_len = (old_is + sub_items.len() - host) as u32; }
            }
            while anc_scrollers.last().is_some_and(|&(se, _)| j >= se) { anc_scrollers.pop(); }
            let js = cur_map.slot(j);
            let (rect, cp) = if j == sub {
                (r0, p0)
            } else {
                let nj = core.tree.node(js);
                let up = cur_map.parent_dfs(nj.parent()).filter(|&p| p >= sub).map_or(root_pose, |p| sub_poses[p - sub]);
                let sh = sum_shifts(&anc_scrollers);
                let res = core.step_mirror_pose(js, up, true, sh, false, zoom, is_page && nj.scroll_axes == ScrollAxes::X);
                #[cfg(any(test, feature = "test-helpers"))] { stats.pose_steps += 1; }
                res
            };
            if cp.force_drawn != cur.poses[j].force_drawn { return false; }
            sub_poses[j - sub] = cp;
            sub_nodes.push((j, rect.map(f32::to_bits), cp));
            let (next_j, aborted) = {
                let mut state = WalkState {
                    ends: &cache.ends, dfs: cur_map, selects: &cache.selects, modal_mask: None,
                    id_counts: Some(&cache.id_counts),
                    open: &mut open_stack, scrollers: &mut anc_scrollers,
                    control_end, last_flow_parent, inline, root_flow, root_lang, zoom,
                };
                let mut sink = SubSink {
                    prev_items: &cur.items, base_len: old_is, sub_items: &mut sub_items,
                    next_rev: &mut next_rev, key_buf: &mut cache.key_buf, node_idx: j,
                    inline_gen: &mut inline_gen, flow_gen: &mut flow_gen, aborted: false,
                };
                let nj = core.emit_web_a11y_node(js, j, rect, &mut state, &mut sink);
                (control_end, last_flow_parent, inline) = (state.control_end, state.last_flow_parent, state.inline);
                (nj, sink.aborted)
            };
            if aborted { return false; }
            #[cfg(any(test, feature = "test-helpers"))] { stats.nodes_visited += 1; stats.probe_steps += 1; }
            j = next_j;
        }
        while let Some((_, host)) = open_stack.pop() {
            if host >= old_is { sub_items[host - old_is].skip_len = (old_is + sub_items.len() - host) as u32; }
        }
        if sub_items.len() != expected_count || (flow_gen != 0) != ((prev_r.flags & F_CLEARS_FLOW) != 0) {
            return false;
        }
        let prev_inl_bits = prev_r.flags & F_END_INLINE_MASK;
        if inline_gen == 0 {
            if prev_inl_bits != 0 { return false; }
        } else if let Some(inl) = inline && inl.item >= old_is {
            let next_ci = CachedInline::from_inline_with_parent(core.tree.parent_of(sub_slot), sub, end, cur_map.slot_to_dfs, old_is, inl);
            if prev_inl_bits != F_END_INLINE_SOME
                || !cur.inlines.get(&prev_r.id).is_some_and(|old_ci| old_ci.same_as(&next_ci))
            {
                return false;
            }
        } else if prev_inl_bits != F_END_INLINE_NONE {
            return false;
        }
        sub_moved_parents.clear();
        for (k, ci) in sub_items.drain(..).enumerate() {
            let idx = old_is + k;
            let old_ci = &cur.items[idx];
            if ci.key != old_ci.key || ci.parent != old_ci.parent { return false; }
            if ci.item.rect[0].to_bits() != old_ci.item.rect[0].to_bits()
                || ci.item.rect[1].to_bits() != old_ci.item.rect[1].to_bits()
            {
                sub_moved_parents.push(idx);
            }
            if *ci.item != *old_ci.item || ci.flow != old_ci.flow || ci.lang != old_ci.lang || ci.skip_len != old_ci.skip_len || ci.has_lifted != old_ci.has_lifted {
                dirty_items.push((idx, ci));
            } else if old_ci.parent.is_some_and(|p| sub_moved_parents.contains(&p)) {
                moved_parent_children.push(idx);
            }
        }
        dirty_nodes.extend(sub_nodes.drain(..));
    }

    if dirty_items.len() > 1 {
        rune_core::sort::small_sort_unstable_by(&mut dirty_items, |a, b| a.0 < b.0);
        if !dirty_items.windows(2).all(|w| w[0].0 < w[1].0) { return false; }
    }
    if moved_parent_children.len() > 1 {
        rune_core::sort::sort_usize(&mut moved_parent_children);
    }

    let items_len = cache.cur.items.len();
    let unchanged = dirty_items.is_empty() && moved_parent_children.is_empty();
    let rebuilt = dirty_items.len();
    cache.prev_meta = PrevMeta { build_id: prev_build_id, has_dup_keys: false, items_len };
    cache.prev_gaps.clear();
    cache.reused_spans.clear();
    cache.old_spans_map.clear();
    cache.reused_old_sorted = true;
    let empty = Rc::clone(cache.empty_key.get_or_insert_with(|| Rc::from("")));
    let (mut pos, mut mc_cur) = (0usize, 0usize);
    for &(idx, _) in &dirty_items {
        if idx > pos {
            emit_clean_range(&mut cache.reused_spans, &cache.cur.items, pos, idx, &moved_parent_children, &mut mc_cur);
        }
        let old_ci = &cache.cur.items[idx];
        let parent_key = old_ci.parent.map_or_else(|| Rc::clone(&empty), |p| Rc::clone(&cache.cur.items[p].key));
        cache.prev_gaps.push(PrevGapItem {
            old_idx: idx, key: Rc::clone(&old_ci.key), parent_key, rect_origin: [old_ci.item.rect[0], old_ci.item.rect[1]],
        });
        pos = idx + 1;
    }
    if pos < items_len {
        emit_clean_range(&mut cache.reused_spans, &cache.cur.items, pos, items_len, &moved_parent_children, &mut mc_cur);
    }
    for (idx, ci) in dirty_items { cache.cur.items[idx] = ci; }
    for (si, sb) in dirty_scroll_bits { cache.cur.nodes[si].scroll_bits = sb; }
    for (ni, rb, cp) in dirty_nodes {
        cache.cur.nodes[ni].rect_bits = rb;
        cache.cur.poses[ni] = cp;
    }
    cache.next_rev = next_rev;
    cache.unchanged = unchanged;
    if !unchanged || cache.content_id == 0 { cache.content_id = cache.content_id.wrapping_add(1).max(1); }
    #[cfg(any(test, feature = "test-helpers"))] {
        stats.items_rebuilt = rebuilt;
        stats.items_reused = items_len - rebuilt;
        stats.unchanged = unchanged;
    }
    true
}

fn emit_clean_range(
    out: &mut Vec<ReusedItemSpan>,
    items: &[CachedItem],
    mut pos: usize,
    end: usize,
    moved_children: &[usize],
    mc_cur: &mut usize,
) {
    while *mc_cur < moved_children.len() && moved_children[*mc_cur] < pos {
        *mc_cur += 1;
    }
    while pos < end {
        if *mc_cur < moved_children.len() && moved_children[*mc_cur] < end {
            let mc = moved_children[*mc_cur];
            if mc > pos {
                let op = items[pos].parent;
                push_reused_span(out, pos, pos, mc - pos, op, op, true);
            }
            let op = items[mc].parent;
            push_reused_span(out, mc, mc, 1, op, op, false);
            pos = mc + 1;
            *mc_cur += 1;
        } else {
            let op = items[pos].parent;
            push_reused_span(out, pos, pos, end - pos, op, op, true);
            break;
        }
    }
}
