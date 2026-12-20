//! Committing and pruning flattened [`MemoReuseCache`] spans across frames.

use super::*;

struct RebaseCtx<'a> {
    #[doc(hidden)] pub nodes: &'a [Node],
    reused: &'a [ReusedSpan],
    new_sorted: bool,
    #[doc(hidden)] pub frozen_texts: Option<&'a crate::runtime::selectable::freeze::FrozenMap>,
}

#[inline]
fn has_frozen_text(
    slice: &[Node],
    frozen_texts: Option<&crate::runtime::selectable::freeze::FrozenMap>,
) -> bool {
    frozen_texts.is_some_and(|fm| {
        slice
            .iter()
            .any(|n| crate::runtime::selectable::freeze::has_frozen_live_node(fm, n))
    })
}

/// Rebases a flattened memo or virtual-list span whose root moved as a single-node `same_path`
/// spine `ReusedSpan` during `CommitKind::Remount` (such as unpinned deferred overscan fill, a
/// scroll window shift, or remounting rows into a previously empty 1-node list inside an enclosing
/// `region`), recomputing its preorder bounds and flags.
///
/// Rejects subtrees without a `virtual_list` (or non-list roots when `require_root_list` is true),
/// subtrees where a freshly emitted child sits directly under a reused non-`virtual_list` node
/// (such as an isolated `CommitKind::Retained` splice), and subtrees that fail `nodes_reusable`
/// (fitted layouts, modal handlers, portals, anchors, secure nodes, or non-virtual growth) or
/// contain actively frozen selection text (matching `flatten.rs`).
fn rebase_spine_split_flat(
    flat: &mut FlattenedMemo,
    span: &ReusedSpan,
    ctx: &RebaseCtx<'_>,
    require_root_list: bool,
) -> bool {
    if !span.same_path || span.old_start != flat.start || span.len != 1 {
        return false;
    }
    let new_start = span.new_start;
    if new_start >= ctx.nodes.len() || ctx.nodes[new_start].id != flat.root_id {
        return false;
    }
    if require_root_list && !ctx.nodes[new_start].virtual_list() {
        return false;
    }
    let mut new_end = new_start + 1;
    while new_end < ctx.nodes.len() && ctx.nodes[new_end].parent().is_some_and(|p| p >= new_start) {
        new_end += 1;
    }
    let slice = &ctx.nodes[new_start..new_end];
    if !require_root_list && !slice.iter().any(Node::virtual_list) {
        return false;
    }
    if !nodes_reusable(slice) || has_frozen_text(slice, ctx.frozen_texts) {
        return false;
    }
    let in_reused = |idx: usize| -> bool {
        if ctx.new_sorted {
            let pos = ctx.reused.partition_point(|s| s.new_start <= idx);
            pos > 0 && idx < ctx.reused[pos - 1].new_start + ctx.reused[pos - 1].len
        } else {
            ctx.reused
                .iter()
                .any(|s| (s.new_start..s.new_start + s.len).contains(&idx))
        }
    };
    for (offset, n) in slice.iter().enumerate().skip(1) {
        let idx = new_start + offset;
        if !in_reused(idx)
            && let Some(p) = n.parent()
            && p >= new_start
            && in_reused(p)
            && !ctx.nodes[p].virtual_list()
        {
            return false;
        }
    }
    flat.start = new_start;
    flat.len = new_end - new_start;
    flat.last_id = ctx.nodes[new_end - 1].id;
    flat.flags = FlattenedMemo::slice_flags(slice);
    true
}

impl MemoReuseCache {
    /// Updates flattened subtree spans once `apply` installs `nodes` (`0..present_len`).
    /// `None` when `relayout` reused the previous commit's node array in place.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn commit_flattened(
        &mut self,
        nodes: &[Node],
        present_len: usize,
        pending: Option<Vec<PendingFlat>>,
        reused: Vec<ReusedSpan>,
    ) {
        self.commit_flattened_with_frozen(nodes, present_len, pending, reused, None);
    }

    /// Updates flattened subtree spans once `apply` installs `nodes` (`0..present_len`),
    /// excluding any remounted or rebased subtree containing actively frozen selection text.
    /// `None` for `pending` when `relayout` reused the previous commit's node array in place.
    #[doc(hidden)] pub fn commit_flattened_with_frozen(
        &mut self,
        nodes: &[Node],
        present_len: usize,
        pending: Option<Vec<PendingFlat>>,
        mut reused: Vec<ReusedSpan>,
        frozen_texts: Option<&crate::runtime::selectable::freeze::FrozenMap>,
    ) {
        if crate::runtime::commit::flatten::plain_reuse::commit_deferred_text_patches(&mut self.defer_patch_undo) {
            self.defer_patch_gen = self.defer_patch_gen.wrapping_add(1);
        }
        self.parked.clear_pending_targets();
        let Some(mut pending) = pending else {
            self.parked.clear_live_cores();
            reused.clear();
            self.reused_scratch = reused;
            return;
        };
        // Reused memos, virtual lists, and nested memos inside them stay live at their rebased
        // index. `reused` spans are pairwise disjoint in `old_start..old_start + len` (each old
        // slot is claimed at most once per commit), so sorting by `old_start` (skipped when
        // already ordered) turns lookup into O(log R) binary search instead of an O(N * R) scan.
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.last_reused_spans = reused.len();
            self.last_reused_nodes = reused
                .iter()
                .map(|s| {
                    nodes
                        .get(s.new_start..s.new_start + s.len)
                        .map_or(0, |slice| slice.iter().filter(|n| !n.rebuilt()).count())
                })
                .sum();
        }
        if !self.flattened.is_empty()
            || !self.flattened_lists.is_empty()
            || !self.flattened_siblings.is_empty()
        {
            if reused.iter().any(|s| s.len == 0) {
                reused.retain(|s| s.len > 0);
            }
            if reused.is_empty() {
                self.flattened.clear();
                self.flattened_lists.clear();
                self.flattened_siblings.clear();
            } else {
                if !reused
                    .windows(2)
                    .all(|w| w[0].old_start + w[0].len <= w[1].old_start)
                {
                    rune_core::sort::small_sort_unstable_by(&mut reused, |a, b| a.old_start < b.old_start);
                }
                debug_assert!(
                    reused
                        .windows(2)
                        .all(|w| w[0].old_start + w[0].len <= w[1].old_start)
                );
                let present_nodes = &nodes[..present_len.min(nodes.len())];
                let new_sorted = reused
                    .windows(2)
                    .all(|w| w[0].new_start + w[0].len <= w[1].new_start);
                let ctx = RebaseCtx {
                    nodes: present_nodes,
                    reused: &reused,
                    new_sorted,
                    frozen_texts,
                };
                let rebase = |map: &mut crate::runtime::HashMap<u64, FlattenedMemo>,
                              require_root_list: bool| {
                    if map.is_empty() {
                        return;
                    }
                    map.retain(|_, flat| {
                        let idx = ctx.reused.partition_point(|s| s.old_start <= flat.start);
                        if idx == 0 {
                            return false;
                        }
                        let span = &ctx.reused[idx - 1];
                        if flat.start + flat.len > span.old_start + span.len {
                            return rebase_spine_split_flat(flat, span, &ctx, require_root_list);
                        }
                        let new_start = span.new_start + (flat.start - span.old_start);
                        let expected_end = new_start + flat.len;
                        if expected_end > ctx.nodes.len() {
                            return false;
                        }
                        let subtree_extended = expected_end < ctx.nodes.len()
                            && ctx.nodes[expected_end]
                                .parent()
                                .is_some_and(|p| p >= new_start);
                        if subtree_extended {
                            return rebase_spine_split_flat(flat, span, &ctx, require_root_list);
                        }
                        if has_frozen_text(&ctx.nodes[new_start..expected_end], ctx.frozen_texts) {
                            return false;
                        }
                        if span.new_start != span.old_start {
                            flat.start = new_start;
                        }
                        if !span.same_path {
                            flat.root_id = ctx.nodes[flat.start].id;
                            flat.last_id = ctx.nodes[expected_end - 1].id;
                        }
                        true
                    });
                };
                rebase(&mut self.flattened, false);
                rebase(&mut self.flattened_lists, true);
                siblings::rebase_flattened_siblings(&mut self.flattened_siblings, &reused);
            }
        }
        for p in pending.drain(..) {
            if p.len == 0 || p.start + p.len > present_len {
                continue;
            }
            let slice = &nodes[p.start..p.start + p.len];
            let flat = FlattenedMemo {
                start: p.start,
                len: p.len,
                root_id: slice[0].id,
                last_id: slice[p.len - 1].id,
                inherited: p.inherited,
                hover_within: p.hover_within,
                flags: FlattenedMemo::slice_flags(slice),
            };
            self.parked.note_pending_target(p.target);
            match p.target {
                FlatTarget::Memo(id) => {
                    self.flattened.insert(id, flat);
                }
                FlatTarget::List(id) => {
                    self.flattened_lists.insert(id, flat);
                }
                FlatTarget::Sibling(key) => {
                    self.flattened_siblings.insert(key, flat);
                }
            }
        }
        reused.clear();
        self.pending_scratch = pending;
        self.reused_scratch = reused;
    }

    /// Commits staged unmounted subtrees into `self.parked` after a rebuild `apply`, evicting
    /// any parked entries that just remounted live and stamping newly parked entries with `now_s`.
    #[doc(hidden)] pub fn commit_parked(
        &mut self,
        is_rebuild: bool,
        now_s: f64,
        taffy: &mut LayoutEngine,
    ) {
        self.park_staging_commit = None;
        self.parked.remove_live(
            is_rebuild,
            &self.flattened,
            &self.flattened_lists,
            &self.flattened_siblings,
            taffy,
        );
        if taffy.take_adopted_parked() {
            self.parked.evict_invalid_slots(taffy);
        }
        if is_rebuild && !self.park_staging.is_empty() {
            for entry in self.park_staging.drain(..) {
                self.parked.park(entry, taffy);
            }
            self.parked.stamp_pending(now_s);
        } else {
            for entry in self.park_staging.drain(..) {
                taffy.release_staged_park_slots(entry.id_slot_pairs());
            }
        }
        debug_assert_eq!(taffy.staged_parked_count(), 0);
        debug_assert_eq!(taffy.parked_count(), self.parked.total_nodes);
    }

    /// Rebases flattened subtree indices after `prune_exited` compacts `self.nodes`.
    #[doc(hidden)] pub fn on_prune(&mut self, remap: &[Option<usize>]) {
        let rebase = |map: &mut crate::runtime::HashMap<u64, FlattenedMemo>| {
            map.retain(|_, flat| {
                let Some(new_start) = remap.get(flat.start).copied().flatten() else {
                    return false;
                };
                let Some(new_last) = remap.get(flat.start + flat.len - 1).copied().flatten() else {
                    return false;
                };
                if new_last + 1 != new_start + flat.len {
                    return false;
                }
                flat.start = new_start;
                true
            });
        };
        rebase(&mut self.flattened);
        rebase(&mut self.flattened_lists);
        siblings::on_prune_siblings(&mut self.flattened_siblings, remap);
    }
}
