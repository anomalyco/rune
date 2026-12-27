//! Two-stage incremental walk cache for the web DOM accessibility mirror.
//!
//! Stage 1 runs a scroll-only `O(1)` fast path updating only mirrored scrollers and self-contained
//! sticky, anchored, or `screen_box` subtrees in place. Stage 2 runs a single top-down `O(dirty)`
//! walk driven by [`crate::runtime::memo_reuse::A11yDeltaTracker`], skipping
//! clean subtrees without cloning or scanning their interior, staging deltas into
//! [`stage::StageBuf`], and applying them in place onto the persistent [`CachedBuf`].
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use super::super::sync::is_spatial_prop;
use super::{OWN_APP_SCROLL, OWN_NONE, OWN_PRES_TEST_ID, OWN_SCROLL_X, WalkState};
use crate::dirty::{DfsMap, DfsMapBuilder};
use super::WebA11yTreeHelpers;
#[allow(unused_imports)]
use crate::runtime::web::ext::*;
use crate::runtime::{AnimSource, RuntimeCore};

#[doc(hidden)] pub mod buf;
#[doc(hidden)] pub mod eval;
#[doc(hidden)] pub mod scroll;
#[doc(hidden)] pub mod skip;
#[doc(hidden)] pub mod stage;

#[doc(hidden)] pub use buf::{CachedBuf, CachedItem, MirrorTreeCache, PrevMeta, ReusedItemSpan};
#[cfg(any(test, feature = "test-helpers"))]
use buf::MirrorWalkStats;
use buf::{
    CachedWebNode, F_DYNAMIC, F_FLOW_WORD, F_HAS_RELATION, F_INLINE_CANDIDATE, F_MERGED_INTO_PREV,
    F_EVAL_MASK, F_NON_CONTIG, F_SCROLLER, F_SUBTREE_GONE, F_VIRTUAL, F_VIRTUAL_LIST, GlobalStamp,
    INH_IN_CONTROL, INH_IN_TABLIST, INH_PAGE_SELECT, NONE, OpenRec, WebInh, covers_all_unchanged, opt_to_u32,
    push_reused_span, sum_shifts, u32_to_opt,
};
use eval::{EvalEnv, stamp_buf_meta};
use scroll::try_sync_scroll_only;
use skip::{
    SkipCtx, SkipVerdict, UNCLAIMED_SCAN_LIMIT, find_preorder_end_dfs, match_old_index,
    try_skip_sibling_run, try_skip_subtree,
};
use stage::{
    StagedSink, close_web_node_with_parent, commit_skipped_sibling_run, commit_skipped_subtree, parents_match,
};

#[allow(dead_code)]
#[doc(hidden)]
pub trait WebA11yTreeCacheCoreExt {
    fn sync_web_a11y_cache(&self, cache: &mut MirrorTreeCache);
    fn sync_web_a11y_cache_with(&self, cache: &mut MirrorTreeCache, digests: Option<(u64, u64)>);
}

impl WebA11yTreeCacheCoreExt for RuntimeCore {
    /// Synchronizes `cache` with the current laid-out scene (disabling Stage 1 scroll-only digest
    /// short-circuiting when callers omit precomputed `(positioned, live_spatial)` digests).
    fn sync_web_a11y_cache(&self, cache: &mut MirrorTreeCache) {
        self.sync_web_a11y_cache_with(cache, None);
    }

    /// Synchronizes `cache` in place via Stage 1 (scroll-only `O(1)`) or Stage 2 (single-pass
    /// `O(dirty)` top-down skip walk).
    fn sync_web_a11y_cache_with(&self, cache: &mut MirrorTreeCache, digests: Option<(u64, u64)>) {
        let (n_nodes, slot_cap) = (self.tree.live_len(), self.tree.slot_cap());
        let (zoom, root_flow, root_lang, is_page, has_portal) = (
            self.zoom(), self.web_a11y_root_flow(), self.web_a11y_root_lang(),
            self.host.page.is_some(), self.tree.has_portal,
        );
        let modal_mask = self.a11y_modal_mask();
        let (modal_active, has_exiting) = (modal_mask.is_some(), !self.scene.exiting().is_empty());
        let (commits, nodes_gen, live_text_gen, live_layout_gen, text_fill_gen) = (
            self.commit.commits, self.tree.nodes_gen(), self.frame.live_text_gen,
            self.frame.live_layout_gen, self.tree.text_fill_gen,
        );
        let focused_idx = self.focused_index();
        let caret_sel_rev = self.edit.selectable.revision;
        let retained_count = 0;
        let global = GlobalStamp {
            zoom_bits: zoom.to_bits(), env_scale_bits: self.env.scale.to_bits(),
            page_offset_bits: self.page_offset().to_bits(), labels_epoch: crate::labels::epoch(),
            root_flow, root_lang, is_page, web_automation: self.host.web_automation,
            web_focus_default: self.commit.defaults.web_focus,
            labelled_buttons_keep_text: self.commit.defaults.labelled_buttons_keep_text, has_portal,
        };
        let prev_build_id = cache.cur.build_id;
        let prev_has_dup_keys = cache.cur.has_dup_keys;
        let can_use_prev = prev_build_id != 0 && cache.cur.global == global && !modal_active && !cache.cur.modal_active;
        let tree_changed = !can_use_prev || commits != cache.cur.commits || nodes_gen != cache.cur.nodes_gen;
        let text_changed = !can_use_prev || live_text_gen != cache.cur.live_text_gen;
        let layout_changed = !can_use_prev || live_layout_gen != cache.cur.live_layout_gen;
        let text_fill_changed = !can_use_prev || text_fill_gen != cache.cur.text_fill_gen;
        let focus_changed = !can_use_prev || focused_idx != cache.cur.focused_idx;
        let is_preorder = self.tree.present_count() == n_nodes;
        let same_topology = can_use_prev && !tree_changed && !has_exiting && !cache.cur.has_exiting
            && !cache.cur.has_non_contig && is_preorder && cache.cur.nodes.len() == n_nodes
            && cache.cur.slot_to_dfs.len() == slot_cap;
        let root_pose = self.root_mirror_pose(is_page);
        let has_growth = !self.paint.row_dy.is_empty() || !self.paint.row_dy_exact.is_empty()
            || !self.paint.row_h.is_empty()
            || self.motion.stacks.values().any(|s| s.moving || s.growing);
        let growth_settled = can_use_prev && cache.prev_has_growth && !has_growth;
        let has_fold = !self.scroll.fold_sections.is_empty() || !self.motion.fold_headers.is_empty();
        let (pd, lsd, digest_changed) = match digests {
            Some((pd, lsd)) => (pd, lsd, !can_use_prev || pd != cache.cur.positioned_digest || lsd != cache.cur.live_spatial_digest),
            None => (0, 0, true),
        };
        let store = self.scene.store();
        let cur_touch_seq = store.touch_seq();
        let scroll_prop = rune_motion::prop::SCROLL.id;
        let (deferred_touches, deferred_overflow) = if can_use_prev && cache.last_touch_seq != cur_touch_seq {
            match store.touches_since(cache.last_touch_seq) {
                Some(slices) => (slices, false),
                None => ((&[][..], &[][..]), true),
            }
        } else {
            ((&[][..], &[][..]), false)
        };
        let has_deferred_non_scroll_track = deferred_overflow
            || deferred_touches.0.iter().chain(deferred_touches.1)
                .any(|&(_, p)| p != scroll_prop && is_spatial_prop(p));
        let has_active_non_scroll_track = has_deferred_non_scroll_track
            || (!self.scene_is_all_resting()
                && store.active().chain(store.touched())
                    .any(|(_, p)| p != scroll_prop && is_spatial_prop(p)));
        let non_scroll_spatial = self.animating && {
            let s = self.motion.anim_sources();
            (s & (AnimSource::GROWTH | AnimSource::SCALE_SETTLE | AnimSource::TEXT_FLIGHT)) != 0
                || ((s & AnimSource::LOOP) != 0 && self.has_any_spatial_loop())
        };
        let spatial_changed = digest_changed || has_active_non_scroll_track || non_scroll_spatial
            || self.paint.drawn_rect_wrote || has_growth || growth_settled || has_fold;
        let caret_changed = can_use_prev && cache.cur.has_caret
            && (caret_sel_rev != cache.cur.caret_sel_rev || (self.animating && !self.scene_is_all_resting()));

        cache.next_build_id = cache.next_build_id.wrapping_add(1).max(1);
        let next_build_id = cache.next_build_id;
        #[cfg(any(test, feature = "test-helpers"))]
        let mut stats = MirrorWalkStats { same_topology, ..Default::default() };

        // Stage 1: scroll-only fast path.
        if same_topology && !text_changed && !layout_changed && !text_fill_changed
            && !focus_changed && !caret_changed && !spatial_changed
            && !root_pose.force_drawn && root_pose == cache.cur.root_pose
            && !cache.cur.has_unpushed_scroller && !cache.cur.has_dup_keys
            && retained_count == cache.cur.retained_count
            && try_sync_scroll_only(
                self, cache, prev_build_id, zoom, is_page, root_flow, root_lang, root_pose,
                #[cfg(any(test, feature = "test-helpers"))] &mut stats,
            )
        {
            stamp_buf_meta(
                &mut cache.cur, next_build_id, global, commits, nodes_gen, live_text_gen,
                live_layout_gen, text_fill_gen, caret_sel_rev, retained_count, false, false,
                false, root_pose, focused_idx, lsd, pd,
            );
            cache.last_touch_seq = cur_touch_seq;
            cache.prev_has_growth = has_growth;
            #[cfg(any(test, feature = "test-helpers"))] { cache.last_stats = stats; }
            return;
        }

        // Stage 2: single-pass top-down `O(dirty)` skip walk.
        #[cfg(any(test, feature = "test-helpers"))] { stats = MirrorWalkStats { same_topology, ..Default::default() }; }
        cache.reused_spans.clear();
        cache.stage.clear();
        cache.by_id.clear();
        cache.open_stack.clear();
        cache.scrollers.clear();
        cache.rec_stack.clear();
        if !same_topology {
            let mut b = DfsMapBuilder::start(
                &mut cache.next_dfs_to_slot, &mut cache.next_slot_to_dfs, slot_cap, n_nodes,
            );
            super::super::helpers::core_for_each_preorder_all(self, |slot| b.push(slot));
            cache.next_identity_dfs = b.finish();
        }
        let prev_slot_cap = cache.cur.slot_to_dfs.len();
        if !can_use_prev {
            cache.dirty.invalidate();
        } else if same_topology {
            cache.dirty.populate_identity(slot_cap, !layout_changed && !text_fill_changed, !layout_changed);
        } else if tree_changed {
            cache.dirty.populate_from_tracker(
                &self.commit.a11y_reused,
                cache.cur.nodes_gen,
                nodes_gen,
                prev_slot_cap,
                slot_cap,
            );
        } else {
            cache.dirty.invalidate();
        }
        let unclaimed_small = can_use_prev && !same_topology
            && cache.dirty.can_scan_unclaimed_gaps(prev_slot_cap, UNCLAIMED_SCAN_LIMIT);
        let strict_preorder = is_preorder && !has_exiting
            && (!can_use_prev || (!cache.cur.has_exiting && !cache.cur.has_non_contig))
            && self.scene_len() == n_nodes;
        cache.spatial_dirty.clear();
        if can_use_prev && !deferred_overflow {
            for &(id, prop) in deferred_touches.0.iter().chain(deferred_touches.1) {
                if is_spatial_prop(prop) && let Some(idx) = self.tree.slot_of_id(id) && idx < slot_cap {
                    cache.spatial_dirty.push(idx);
                }
            }
            if !self.scene_is_all_resting() {
                for (id, prop) in store.active().chain(store.touched()) {
                    if is_spatial_prop(prop) && let Some(idx) = self.tree.slot_of_id(id) && idx < slot_cap {
                        cache.spatial_dirty.push(idx);
                    }
                }
            }
        }
        let cur_identity_dfs = if same_topology { cache.cur.identity_dfs } else { cache.next_identity_dfs };
        let (prev_commits, prev_nodes_gen) = (cache.cur.commits, cache.cur.nodes_gen);
        {
            let can_apply_gaps = strict_preorder && cache.cur.identity_dfs && cur_identity_dfs;
            let (id_counts, prev_nodes_ref, prev_s2d, prev_d2s, dirty_ref, spatial_dirty_mut) = (
                &mut cache.id_counts, &cache.cur.nodes, &cache.cur.slot_to_dfs,
                &cache.cur.dfs_to_slot, &cache.dirty, &mut cache.spatial_dirty,
            );
            id_counts.sync_for_cache(
                self, commits, nodes_gen, live_layout_gen, can_use_prev, tree_changed, prev_commits,
                prev_nodes_gen, can_apply_gaps, prev_slot_cap,
                |old_slot| {
                    let Some(&raw) = prev_s2d.get(old_slot).filter(|&&d| d != NONE) else {
                        return (rune_motion::NodeId(u64::MAX), None);
                    };
                    let od = raw as usize;
                    let r = &prev_nodes_ref[od];
                    let ps = match r.up as usize {
                        0 => None,
                        u => od.checked_sub(u).map(|pd| prev_d2s[pd] as usize),
                    };
                    (r.id, ps)
                },
                dirty_ref, spatial_dirty_mut,
            );
        }
        {
            let cur_s2d = if same_topology { &cache.cur.slot_to_dfs } else { &cache.next_slot_to_dfs };
            cache.spatial_dirty.retain_mut(|slot| {
                if let Some(&raw) = cur_s2d.get(*slot).filter(|&&d| d != NONE) {
                    *slot = raw as usize;
                    true
                } else {
                    false
                }
            });
        }
        if cache.spatial_dirty.len() > 1 {
            rune_core::sort::sort_usize(&mut cache.spatial_dirty);
            cache.spatial_dirty.dedup();
        }
        let dfs_len = if same_topology { cache.cur.dfs_to_slot.len() } else { cache.next_dfs_to_slot.len() };
        if !strict_preorder {
            let d2s = if same_topology { &cache.cur.dfs_to_slot } else { &cache.next_dfs_to_slot };
            self.fill_dfs_ends(d2s, &mut cache.ends, &mut cache.open_tmp);
        } else if cache.ends.len() < dfs_len {
            cache.ends.resize(dfs_len, 0);
        }
        if !is_page {
            cache.selects.clear();
        } else if cache.selects.len() < slot_cap {
            cache.selects.resize(slot_cap, false);
        }
        if cache.child_inh.len() < dfs_len { cache.child_inh.resize(dfs_len, WebInh::default()); }
        if cache.walk_poses.len() < dfs_len { cache.walk_poses.resize(dfs_len, root_pose); }
        if cache.walk_flags.len() < dfs_len { cache.walk_flags.resize(dfs_len, 0); }

        let rels_dirty = tree_changed || text_changed || (can_use_prev && cache.cur.has_exiting);
        let caret_dirty = tree_changed || text_changed || caret_changed;
        let has_virtuals = !self.commit.virtuals.is_empty();
        let has_loops = !self.motion.loops_is_empty();
        let has_scale = !self.paint.drawn_scale.is_empty();
        let id_counts = &cache.id_counts;
        let eval_env = EvalEnv {
            zoom, is_page, has_portal, has_exiting, has_virtuals, has_loops,
            has_growth, has_scale, modal_mask: modal_mask.as_ref(), id_counts, same_topology, layout_changed,
        };
        let skip_ctx = SkipCtx {
            same_topology, tree_changed, layout_changed, text_fill_changed, rels_dirty, caret_dirty,
            has_virtuals, has_growth: has_growth || growth_settled, has_scale,
            all_spatial_dirty: self.paint.drawn_rect_wrote || deferred_overflow,
            strict_preorder, root_lang,
        };
        let skip_allowed = can_use_prev && is_preorder && !has_exiting && !cache.cur.has_exiting
            && !has_fold && !root_pose.force_drawn;
        let block_mask = skip_ctx.block_mask();
        let root_inh = WebInh {
            bits: if is_page { INH_PAGE_SELECT } else { 0 },
            parent_flow: root_flow, parent_lang: root_lang, anc_semantic_role: None,
        };
        let prev_items_len = cache.cur.items.len();
        let (prev_nodes, prev_poses, prev_items, prev_inlines, prev_root_pose) = (
            &cache.cur.nodes, &cache.cur.poses, &cache.cur.items, &cache.cur.inlines, cache.cur.root_pose,
        );
        let prev_map = DfsMap::new(&cache.cur.dfs_to_slot, &cache.cur.slot_to_dfs, cache.cur.identity_dfs);
        let cur_map = if same_topology {
            prev_map
        } else {
            DfsMap::new(&cache.next_dfs_to_slot, &cache.next_slot_to_dfs, cache.next_identity_dfs)
        };
        let (stage, reused_spans, dirty, spatial_dirty) = (
            &mut cache.stage, &mut cache.reused_spans, &cache.dirty, &cache.spatial_dirty,
        );
        let (ends, selects, child_inh, walk_poses, walk_flags) = (
            &mut cache.ends, &mut cache.selects, &mut cache.child_inh, &mut cache.walk_poses, &mut cache.walk_flags,
        );
        let (open_stack, scrollers, rec_stack, by_id, key_buf, next_rev) = (
            &mut cache.open_stack, &mut cache.scrollers, &mut cache.rec_stack,
            &mut cache.by_id, &mut cache.key_buf, &mut cache.next_rev,
        );

        let (mut control_end, mut scroll_sub_end, mut has_non_contig) = (0usize, 0usize, false);
        let (mut last_flow_parent, mut inline, mut flow_gen, mut inline_gen) = (None, None, 0u64, 0u64);
        let (mut old_cursor, mut by_id_built) = (0usize, false);
        let mut i = 0usize;
        while i < dfs_len {
            #[cfg(any(test, feature = "test-helpers"))] { stats.probe_steps += 1; }
            while open_stack.last().is_some_and(|&(oe, _)| i >= oe) {
                let (_, host) = open_stack.pop().unwrap();
                stage.staged_skip_patches.push((host as u32, (stage.new_items_len - host) as u32));
            }
            while scrollers.last().is_some_and(|&(se, _)| i >= se) { scrollers.pop(); }
            while rec_stack.last().is_some_and(|r| i >= r.end) {
                let r = rec_stack.pop().unwrap();
                close_web_node_with_parent(self.tree.parent_of(cur_map.slot(r.node)), cur_map.slot_to_dfs, stage, rec_stack.last(), r, inline, inline_gen, flow_gen);
            }
            if i >= scroll_sub_end { scroll_sub_end = 0; }

            let slot = cur_map.slot(i);
            let n = self.tree.node(slot);
            let parent = n.parent();
            let parent_dfs = cur_map.parent_dfs(parent).filter(|&p| p < i);
            let contiguous = if strict_preorder { true } else { parent.is_none_or(|_| parent_dfs.is_some_and(|p| i < ends[p])) };
            if !contiguous {
                has_non_contig = true;
                let mut anc = cur_map.parent_dfs(parent);
                while let Some(a) = anc && a < i {
                    if (walk_flags[a] & F_NON_CONTIG) != 0 { break; }
                    walk_flags[a] |= F_NON_CONTIG;
                    stage.staged_node_flags_or.push((a as u32, F_NON_CONTIG));
                    anc = cur_map.parent_dfs(self.tree.node(cur_map.slot(a)).parent());
                }
            }
            let cur_in_control = i < control_end;
            let outer_parent = open_stack.last().map(|&(_, item)| item);
            let mut entering = parent_dfs.map_or(root_inh, |p| child_inh[p]);
            entering.set(INH_IN_CONTROL, cur_in_control);
            let up_pose = if contiguous { parent_dfs.map_or(root_pose, |p| walk_poses[p]) } else { root_pose };
            let parent_is_vl = has_virtuals && parent_dfs.is_some_and(|p| contiguous && (walk_flags[p] & F_VIRTUAL_LIST) != 0);
            let parent_is_growth = parent.is_some_and(|p| contiguous && self.tree.node(p).growth.is_some());

            let matched_o = if !can_use_prev || !contiguous {
                None
            } else if same_topology {
                Some(i)
            } else {
                match_old_index(prev_nodes, prev_map, dirty, unclaimed_small, &mut old_cursor, &mut by_id_built, by_id, slot, n.id)
            };

            if skip_allowed
                && contiguous
                && !cur_in_control
                && let Some(o) = matched_o
                && let Some(pd) = parent_dfs
                && let Some(parent_rec) = rec_stack.last().filter(|r| r.node == pd)
                && let Some(run) = try_skip_sibling_run(
                    self, prev_nodes, prev_poses, prev_items_len, dirty, cur_map, prev_map,
                    spatial_dirty, &skip_ctx, parent_rec, i, o, entering, up_pose, parent_is_vl,
                    parent_is_growth, inline,
                )
            {
                commit_skipped_sibling_run(
                    prev_items, prev_inlines, i, o, run.run_len, run.old_p, run.p,
                    cur_map.slot(run.p), cur_map.dfs_to_slot,
                    run.old_is, run.old_ie, run.old_outer_u32, outer_parent, run.last_sib,
                    run.last_r, run.child_desc, run.clears_flow, stage, reused_spans, parent_rec,
                    &mut last_flow_parent, &mut flow_gen, &mut inline, &mut inline_gen,
                    #[cfg(any(test, feature = "test-helpers"))] &mut stats,
                );
                i += run.run_len;
                continue;
            }

            let verdict = if skip_allowed && contiguous && let Some(o) = matched_o {
                try_skip_subtree(
                    self, prev_nodes, prev_poses, prev_root_pose, dirty, cur_map, prev_map,
                    spatial_dirty, ends, &skip_ctx, i, o, entering, up_pose,
                    parent_is_vl, parent_is_growth, inline, stage.new_items_len,
                )
            } else {
                SkipVerdict::No
            };

            if let SkipVerdict::SkipFast(len) = verdict && let Some(o) = matched_o {
                commit_skipped_subtree(
                    prev_items, prev_inlines, prev_nodes[o], i, o, len, parent, parent_dfs,
                    cur_map.dfs_to_slot, outer_parent, 0,
                    stage, reused_spans, rec_stack.last(), &mut last_flow_parent, &mut flow_gen,
                    &mut inline, &mut inline_gen, #[cfg(any(test, feature = "test-helpers"))] &mut stats,
                );
                i += len;
                continue;
            }

            let cur_shift = sum_shifts(scrollers);
            let prev_r_opt = matched_o.map(|o| prev_nodes[o]);
            let ev = self.eval_web_node(
                slot, contiguous, cur_in_control, entering, up_pose, cur_shift, parent_is_vl, prev_r_opt, &eval_env,
                #[cfg(any(test, feature = "test-helpers"))] &mut stats,
            );
            if let SkipVerdict::CheckRoot(len) = verdict && let Some(o) = matched_o {
                let prev_r = prev_nodes[o];
                let pp1 = prev_r.flags & F_EVAL_MASK;
                if !ev.gone && ev.own_flags == pp1 && (ev.own_flags & F_DYNAMIC) == 0
                    && (ev.own_desc_flags & block_mask) == 0
                    && !(rels_dirty && (ev.own_flags & F_HAS_RELATION) != 0)
                    && !(tree_changed && (ev.own_flags & F_VIRTUAL) != 0)
                    && !ev.child_pose.force_drawn
                    && ev.rect_bits == prev_r.rect_bits && ev.scroll_bits == prev_r.scroll_bits
                    && ev.geom_hash == prev_r.geom_hash
                    && (len == 1 || ev.child_pose == prev_poses[o])
                {
                    commit_skipped_subtree(
                        prev_items, prev_inlines, prev_r, i, o, len, parent, parent_dfs,
                        cur_map.dfs_to_slot, outer_parent, ev.own_desc_flags,
                        stage, reused_spans, rec_stack.last(), &mut last_flow_parent, &mut flow_gen,
                        &mut inline, &mut inline_gen, #[cfg(any(test, feature = "test-helpers"))] &mut stats,
                    );
                    i += len;
                    continue;
                }
            }

            let end = if strict_preorder {
                let e = if same_topology { prev_nodes[i].end as usize }
                    else { find_preorder_end_dfs(self, cur_map, i, matched_o.map(|o| (prev_nodes[o].end as usize).saturating_sub(o))) };
                ends[i] = e;
                e
            } else {
                ends[i]
            };
            walk_poses[i] = ev.child_pose;
            walk_flags[i] = ev.own_flags;
            if is_page { selects[slot] = ev.page_select; }
            let up_delta = parent_dfs.map_or(0, |p| i.saturating_sub(p) as u32);
            let mut base_rec = CachedWebNode::new_p1(
                n.id, n.epoch(), up_delta, end as u32, ev.own_flags | ev.own_desc_flags,
                ev.rect_bits, ev.scroll_bits, ev.geom_hash,
            );

            // Reuse unchanged container head while still walking its dirty descendants.
            if contiguous && (entering.bits & INH_IN_TABLIST) == 0 && let Some(o) = matched_o {
                let prev_r = prev_nodes[o];
                let pp1 = prev_r.flags & F_EVAL_MASK;
                if prev_r.id == n.id && prev_r.epoch == n.epoch() && (pp1 & F_NON_CONTIG) == 0
                    && !ev.gone && (pp1 & F_SUBTREE_GONE) == 0
                    && ((ev.own_flags ^ pp1) & !F_FLOW_WORD) == 0
                    && !id_counts.is_suffix_dirty(slot)
                    && (ev.own_flags & F_DYNAMIC) == 0
                    && !(rels_dirty && ((ev.own_flags | pp1) & F_HAS_RELATION) != 0)
                    && !(tree_changed && ((ev.own_flags | pp1) & F_VIRTUAL) != 0)
                    && ev.rect_bits == prev_r.rect_bits && ev.scroll_bits == prev_r.scroll_bits
                    && ev.geom_hash == prev_r.geom_hash
                    && prev_r.items_start != NONE && prev_r.own_kind != OWN_NONE
                    && !(n.role() == "heading" && n.text_spec().is_none())
                    && prev_r.own_items_end > prev_r.items_start && prev_r.inh == entering
                    && (n.role() != "tablist" || prev_r.own_items_end == prev_r.items_start + 1)
                {
                    let (old_is, own_len) = (prev_r.items_start as usize, (prev_r.own_items_end - prev_r.items_start) as usize);
                    let (old_outer, new_is) = (u32_to_opt(prev_r.outer_parent), stage.new_items_len);
                    let parent_same = parents_match(prev_items, stage, old_outer, outer_parent);
                    let nd = i as i32 - o as i32;
                    stage.push_reused_items(old_is as u32, 1, prev_r.outer_parent, opt_to_u32(outer_parent), nd);
                    push_reused_span(reused_spans, old_is, new_is, 1, old_outer, outer_parent, parent_same);
                    if own_len > 1 {
                        stage.push_reused_items((old_is + 1) as u32, (own_len - 1) as u32, old_is as u32, new_is as u32, nd);
                        push_reused_span(reused_spans, old_is + 1, new_is + 1, own_len - 1, Some(old_is), Some(new_is), true);
                    }
                    open_stack.push((end, new_is));
                    if prev_r.own_kind == OWN_SCROLL_X {
                        scrollers.push((end, self.node_scroll_shift(slot, true)));
                        stage.next_scroller_nodes.push(i as u32);
                    } else if prev_r.own_kind == OWN_APP_SCROLL {
                        scrollers.push((end, self.node_scroll_shift(slot, false)));
                        stage.next_scroller_nodes.push(i as u32);
                    }
                    if ev.is_scroll_sub && i >= scroll_sub_end {
                        stage.next_scroll_subtrees.push(i as u32);
                        scroll_sub_end = end;
                    }
                    let (entry_inline_gen, entry_flow_gen) = (inline_gen, flow_gen);
                    last_flow_parent = None; flow_gen = flow_gen.wrapping_add(1);
                    if prev_r.own_kind == OWN_PRES_TEST_ID { inline = None; inline_gen = inline_gen.wrapping_add(1); }
                    (base_rec.items_start, base_rec.own_items_end, base_rec.outer_parent, base_rec.inh, base_rec.own_kind, base_rec.own_role) =
                        (new_is as u32, (new_is + own_len) as u32, opt_to_u32(outer_parent), entering, prev_r.own_kind, prev_r.own_role);
                    let staged_idx = stage.push_fresh_node(base_rec, ev.child_pose);
                    let open_rec = OpenRec { end, node: i, old_node: o as u32, staged_idx, entry_inline_gen, entry_flow_gen };
                    if i + 1 < end {
                        child_inh[i] = self.step_web_child_inh(n, entering, prev_r.own_role, true, root_lang);
                        rec_stack.push(open_rec);
                    } else {
                        close_web_node_with_parent(parent, cur_map.slot_to_dfs, stage, rec_stack.last(), open_rec, inline, inline_gen, flow_gen);
                    }
                    #[cfg(any(test, feature = "test-helpers"))] { stats.items_reused += own_len; }
                    i += 1;
                    continue;
                }
            }

            #[cfg(any(test, feature = "test-helpers"))] { stats.nodes_visited += 1; }
            let (items_start, open_before) = (stage.new_items_len, open_stack.len());
            let staged_idx = stage.push_fresh_node(base_rec, ev.child_pose);
            let open_rec = OpenRec { end, node: i, old_node: opt_to_u32(matched_o), staged_idx, entry_inline_gen: inline_gen, entry_flow_gen: flow_gen };
            let (next_i, own_kind, merged, inline_candidate) = {
                let mut state = WalkState {
                    ends: &*ends, dfs: cur_map, selects: &*selects, modal_mask: modal_mask.as_ref(),
                    id_counts: Some(id_counts),
                    open: &mut *open_stack, scrollers: &mut *scrollers, control_end, last_flow_parent, inline,
                    root_flow, root_lang, zoom,
                };
                let mut sink = StagedSink {
                    prev_items, stage: &mut *stage, reused_spans: &mut *reused_spans,
                    next_rev: &mut *next_rev, key_buf: &mut *key_buf, node_idx: i,
                    own_kind: OWN_NONE, merged: false, inline_candidate: false,
                    flow_gen: &mut flow_gen, inline_gen: &mut inline_gen,
                    #[cfg(any(test, feature = "test-helpers"))] items_rebuilt: &mut stats.items_rebuilt,
                    #[cfg(any(test, feature = "test-helpers"))] items_reused: &mut stats.items_reused,
                    #[cfg(any(test, feature = "test-helpers"))] items_cloned: &mut stats.items_cloned,
                };
                let next_i = self.emit_web_a11y_node(slot, i, ev.rect, &mut state, &mut sink);
                (control_end, last_flow_parent, inline) = (state.control_end, state.last_flow_parent, state.inline);
                (next_i, sink.own_kind, sink.merged, sink.inline_candidate)
            };
            let pushed_container = open_stack.len() > open_before;
            if own_kind == OWN_SCROLL_X || own_kind == OWN_APP_SCROLL {
                stage.next_scroller_nodes.push(i as u32);
            } else if (ev.own_flags & F_SCROLLER) != 0 && !ev.gone {
                stage.next_has_unpushed_scroller = true;
            }
            if ev.is_scroll_sub && i >= scroll_sub_end {
                stage.next_scroll_subtrees.push(i as u32);
                scroll_sub_end = end;
            }
            let rec = &mut stage.staged_nodes[staged_idx as usize];
            (rec.items_start, rec.own_items_end, rec.outer_parent, rec.inh, rec.own_kind) =
                (items_start as u32, stage.new_items_len as u32, opt_to_u32(outer_parent), entering, own_kind);
            if merged { rec.flags |= F_MERGED_INTO_PREV; }
            if inline_candidate { rec.flags |= F_INLINE_CANDIDATE; }
            if (ev.own_flags & F_FLOW_WORD) != 0 && let Some(p) = parent && let Some(pd) = parent_dfs && contiguous && self.tree.node(p).key.is_none() {
                stage.staged_node_flags_or.push((pd as u32, F_FLOW_WORD));
            }
            if next_i < end {
                let own_role = self.a11y_role(slot);
                stage.staged_nodes[staged_idx as usize].own_role = own_role;
                child_inh[i] = self.step_web_child_inh(n, entering, own_role, pushed_container, root_lang);
                rec_stack.push(open_rec);
            } else {
                if next_i > i + 1 {
                    self.push_collapsed_placeholders(
                        cur_map, ends, strict_preorder, i + 1, next_i, ev.gone, modal_active,
                        has_portal, id_counts, ev.child_pose, staged_idx, stage,
                    );
                }
                close_web_node_with_parent(parent, cur_map.slot_to_dfs, stage, rec_stack.last(), open_rec, inline, inline_gen, flow_gen);
            }
            i = next_i;
        }
        while let Some((_, host)) = open_stack.pop() {
            stage.staged_skip_patches.push((host as u32, (stage.new_items_len - host) as u32));
        }
        while let Some(r) = rec_stack.pop() {
            close_web_node_with_parent(self.tree.parent_of(cur_map.slot(r.node)), cur_map.slot_to_dfs, stage, rec_stack.last(), r, inline, inline_gen, flow_gen);
        }
        scrollers.clear();

        let new_items_len = stage.new_items_len;
        let unchanged = can_use_prev && covers_all_unchanged(prev_items_len, new_items_len, reused_spans);
        cache.apply_staged(
            can_use_prev, prev_build_id, prev_has_dup_keys, unchanged,
            #[cfg(any(test, feature = "test-helpers"))] &mut stats.items_cloned,
        );
        if !same_topology {
            std::mem::swap(&mut cache.cur.dfs_to_slot, &mut cache.next_dfs_to_slot);
            std::mem::swap(&mut cache.cur.slot_to_dfs, &mut cache.next_slot_to_dfs);
            cache.cur.identity_dfs = cache.next_identity_dfs;
            cache.cur.topo.clear();
            if self.tree.topo_is_synced() {
                cache.cur.topo.extend_from_slice(self.tree.topo());
            }
        }
        stamp_buf_meta(
            &mut cache.cur, next_build_id, global, commits, nodes_gen, live_text_gen,
            live_layout_gen, text_fill_gen, caret_sel_rev, retained_count, modal_active,
            has_exiting, has_non_contig, root_pose, focused_idx, lsd, pd,
        );
        cache.last_touch_seq = cur_touch_seq;
        cache.prev_has_growth = has_growth;
        cache.unchanged = unchanged;
        cache.update_has_dup_keys(can_use_prev, unchanged);
        if !unchanged || cache.content_id == 0 { cache.content_id = cache.content_id.wrapping_add(1).max(1); }
        #[cfg(any(test, feature = "test-helpers"))] { stats.unchanged = unchanged; cache.last_stats = stats; }
        cache.release_oversized_scratch();
    }
}
