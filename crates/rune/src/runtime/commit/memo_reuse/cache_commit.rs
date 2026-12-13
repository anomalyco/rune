//! Committing and pruning flattened [`MemoCache`](crate::memo::MemoCache) spans across frames.

use super::*;

/// Rebases a flattened memo or virtual-list span whose root moved as a single-node `same_path`
/// spine `ReusedSpan` during `CommitKind::Remount` (such as unpinned deferred overscan fill or a
/// scroll window shift inside an enclosing `region`), recomputing its preorder bounds and flags.
///
/// Rejects subtrees without a `virtual_list` (or non-list roots when `require_root_list` is true)
/// and any subtree where a freshly emitted child sits directly under a reused non-`virtual_list`
/// node (such as an isolated `CommitKind::Retained` splice).
fn rebase_spine_split_flat(
    flat: &mut FlattenedMemo,
    span: &ReusedSpan,
    nodes: &[Node],
    reused: &[ReusedSpan],
    new_sorted: bool,
    require_root_list: bool,
) -> bool {
    if !span.same_path || span.old_start != flat.start || span.len != 1 {
        return false;
    }
    let new_start = span.new_start;
    if new_start >= nodes.len() || nodes[new_start].id != flat.root_id {
        return false;
    }
    if require_root_list && !nodes[new_start].virtual_list() {
        return false;
    }
    let mut new_end = new_start + 1;
    while new_end < nodes.len() && nodes[new_end].parent().is_some_and(|p| p >= new_start) {
        new_end += 1;
    }
    let slice = &nodes[new_start..new_end];
    if !require_root_list && !slice.iter().any(Node::virtual_list) {
        return false;
    }
    let in_reused = |idx: usize| -> bool {
        if new_sorted {
            let pos = reused.partition_point(|s| s.new_start <= idx);
            pos > 0 && idx < reused[pos - 1].new_start + reused[pos - 1].len
        } else {
            reused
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
            && !nodes[p].virtual_list()
        {
            return false;
        }
    }
    flat.start = new_start;
    flat.len = new_end - new_start;
    flat.last_id = nodes[new_end - 1].id;
    flat.flags = FlattenedMemo::slice_flags(slice);
    true
}

impl crate::memo::MemoCache {
    /// Updates flattened subtree spans once `apply` installs `nodes` (`0..present_len`).
    /// `None` when `relayout` reused the previous commit's node array in place.
    pub(crate) fn commit_flattened(
        &mut self,
        nodes: &[Node],
        present_len: usize,
        pending: Option<Vec<PendingFlat>>,
        mut reused: Vec<ReusedSpan>,
    ) {
        self.present_len = present_len;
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
        #[cfg(test)]
        {
            self.last_reused_nodes = reused.iter().map(|s| s.len).sum();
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
                    reused.sort_unstable_by_key(|s| s.old_start);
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
                let rebase = |map: &mut crate::runtime::HashMap<u64, FlattenedMemo>,
                              require_root_list: bool| {
                    if map.is_empty() {
                        return;
                    }
                    map.retain(|_, flat| {
                        let idx = reused.partition_point(|s| s.old_start <= flat.start);
                        if idx == 0 {
                            return false;
                        }
                        let span = &reused[idx - 1];
                        if flat.start + flat.len > span.old_start + span.len {
                            return rebase_spine_split_flat(
                                flat,
                                span,
                                present_nodes,
                                &reused,
                                new_sorted,
                                require_root_list,
                            );
                        }
                        if span.new_start != span.old_start {
                            flat.start = span.new_start + (flat.start - span.old_start);
                        }
                        if !span.same_path {
                            flat.root_id = nodes[flat.start].id;
                            flat.last_id = nodes[flat.start + flat.len - 1].id;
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
    pub(crate) fn commit_parked(&mut self, is_rebuild: bool, now_s: f64) {
        self.park_staging_commit = None;
        self.parked.remove_live(
            is_rebuild,
            &self.flattened,
            &self.flattened_lists,
            &self.flattened_siblings,
        );
        if is_rebuild && !self.park_staging.is_empty() {
            for entry in self.park_staging.drain(..) {
                self.parked.park(entry);
            }
            self.parked.stamp_pending(now_s);
        } else {
            self.park_staging.clear();
        }
    }

    /// Rebases flattened subtree indices after `prune_exited` compacts `self.nodes`.
    pub(crate) fn on_prune(&mut self, remap: &[Option<usize>]) {
        self.present_len = remap
            .get(..self.present_len.min(remap.len()))
            .map_or(0, |s| s.iter().filter(|r| r.is_some()).count());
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
