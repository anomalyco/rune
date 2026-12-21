//! In-place geometry patching ([`TreeTx::patch_geometry`]) and [`TxScratch`] delta-recording
//! helpers.

#![forbid(unsafe_code)]

use std::collections::hash_map::Entry;

use crate::geometry::{Affine, Rect};
use crate::model::{Node, NodeId};
use crate::roles::Role;

use super::{ChangeFlags, NodeEntry, NodeStats, TreeTx, TxScratch};

impl TxScratch {
    /// Preserves the earliest pre-transaction snapshot for `id` in a single `old_overrides` probe,
    /// returning `true` when `id` existed before this transaction.
    #[inline]
    pub(super) fn record_old_override(
        &mut self,
        id: NodeId,
        print: u64,
        pass: u32,
        parent: Option<(NodeId, usize)>,
        make_node: impl FnOnce() -> Node,
    ) -> bool {
        self.old_overrides
            .entry(id)
            .or_insert_with(|| {
                let mut prev_entry = NodeEntry::new(make_node(), print, pass);
                prev_entry.set_parent(parent);
                Some(prev_entry)
            })
            .is_some()
    }

    /// Records a mutation of a pre-existing node `id` in `updated` / `updated_idx`, unioning
    /// `flags` if `id` was already touched in this transaction and latching `updated_has_text_run`
    /// whenever the post-mutation live role is [`Role::TextRun`].
    #[inline]
    pub(super) fn record_updated(&mut self, id: NodeId, flags: ChangeFlags, is_text_run: bool) {
        if is_text_run {
            self.updated_has_text_run = true;
        }
        match self.updated_idx.entry(id) {
            Entry::Occupied(occ) => {
                let slot = &mut self.updated[*occ.get()];
                slot.1 = slot.1.union(flags);
            }
            Entry::Vacant(vac) => {
                vac.insert(self.updated.len());
                self.updated.push((id, flags));
            }
        }
    }

    /// Stashes `rem_entry` on the first removal of a pre-existing node in a single `old_overrides`
    /// probe (restoring any overridden pre-transaction parent) and queues `id` for `node_removed`.
    pub(super) fn record_removed(&mut self, id: NodeId, mut rem_entry: NodeEntry) {
        let was_in_old = match self.old_overrides.entry(id) {
            Entry::Occupied(occ) => occ.get().is_some(),
            Entry::Vacant(vac) => {
                if let Some(orig_parent) = self.old_parent_overrides.get(&id).copied() {
                    rem_entry.set_parent(orig_parent);
                }
                vac.insert(Some(rem_entry));
                true
            }
        };
        if was_in_old {
            self.removed.push(id);
        }
    }
}

/// Stably partitions `updated` in `O(n)` using reusable scratch `non_text_runs` so every
/// `TextRun` precedes all non-`TextRun` entries while preserving relative order in both groups.
///
/// Queries `is_text_run` once per entry and returns without touching `non_text_runs` when every
/// `TextRun` already sits before every non-`TextRun` (zero steady-state allocation once warmed).
pub(super) fn partition_text_runs_first(
    updated: &mut [(NodeId, ChangeFlags)],
    non_text_runs: &mut Vec<(NodeId, ChangeFlags)>,
    mut is_text_run: impl FnMut(NodeId) -> bool,
) {
    let len = updated.len();
    let mut write = 0;
    while write < len && is_text_run(updated[write].0) {
        write += 1;
    }
    if write == len {
        return;
    }
    let mut read = write + 1;
    while read < len && !is_text_run(updated[read].0) {
        read += 1;
    }
    if read == len {
        return;
    }
    non_text_runs.clear();
    non_text_runs.extend_from_slice(&updated[write..read]);
    updated[write] = updated[read];
    write += 1;
    for pos in (read + 1)..len {
        let item = updated[pos];
        if is_text_run(item.0) {
            updated[write] = item;
            write += 1;
        } else {
            non_text_runs.push(item);
        }
    }
    updated[write..].copy_from_slice(non_text_runs);
    non_text_runs.clear();
}

impl TreeTx<'_> {
    /// Updates an existing node's `bounds`, `transform`, `print`, and `pass` in place without
    /// rebuilding or reallocating the [`crate::model::Node`].
    ///
    /// Returns `None` when `id` is absent from the tree. Otherwise returns `Some(moved)` where
    /// `moved` is `true` when `bounds` or `transform` changed, preserving the earliest
    /// pre-transaction [`NodeEntry`] in `old_overrides` and recording
    /// [`ChangeFlags::BOUNDS_OR_TRANSFORM`] (plus [`ChangeFlags::ROLE_OR_FLAGS`] when `HAS_BOUNDS`
    /// toggles between `Some` and `None`, matching `diff_node`) for
    /// `BridgeChangeHandler::node_updated`. When either the old or new `transform` is `Some`, or
    /// `transform` is `None` on a node holding an already-empty out-of-line `NodeMore` box,
    /// `stats` is updated around the mutation and any empty `NodeMore` box is pruned; `None ->
    /// None` bounds-only patches on nodes without an empty `NodeMore` skip recomputing `NodeStats`.
    #[doc(hidden)]
    pub fn patch_geometry(
        &mut self,
        id: NodeId,
        bounds: Option<Rect>,
        transform: Option<Affine>,
        print: u64,
        pass: u32,
    ) -> Option<bool> {
        let entry = self.nodes.get_mut(&id)?;
        let prev_print = core::mem::replace(&mut entry.print, print);
        let prev_pass = core::mem::replace(&mut entry.pass, pass);
        let old_bounds = entry.node.bounds();
        let old_transform = entry.node.transform();
        let had_transform = old_transform.is_some();
        let moved = old_bounds != bounds || old_transform != transform.as_ref();
        if !moved {
            return Some(false);
        }
        let prev_parent = entry.parent();
        let was_in_old = self.tx.record_old_override(
            id,
            prev_print,
            prev_pass,
            prev_parent,
            || entry.node.clone(),
        );
        match bounds {
            Some(r) => entry.node.set_bounds(r),
            None => entry.node.clear_bounds(),
        }
        // Inline `bounds` and `HAS_BOUNDS` do not affect `NodeStats`, so skip recomputing `stats`
        // on `None -> None` patches unless a pre-existing empty `NodeMore` can be pruned.
        if had_transform || transform.is_some() || entry.node.has_empty_more() {
            self.stats.sub(NodeStats::of(&entry.node));
            match transform {
                Some(tf) => entry.node.set_transform(tf),
                None => {
                    entry.node.clear_transform();
                    entry.node.prune_empty_more();
                }
            }
            self.stats.add(NodeStats::of(&entry.node));
        }
        let mut flags = ChangeFlags::BOUNDS_OR_TRANSFORM;
        if old_bounds.is_some() != bounds.is_some() {
            flags = flags.union(ChangeFlags::ROLE_OR_FLAGS);
        }
        if was_in_old {
            self.tx.record_updated(id, flags, entry.node.role() == Role::TextRun);
        }
        Some(true)
    }
}

#[cfg(test)]
#[path = "patch_tests.rs"]
mod tests;
