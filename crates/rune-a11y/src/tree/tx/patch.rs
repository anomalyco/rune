//! In-place geometry patching ([`TreeTx::patch_geometry`]) for bounds/transform-only deltas.

#![forbid(unsafe_code)]

use crate::geometry::{Affine, Rect};
use crate::model::NodeId;

use super::{ChangeFlags, NodeEntry, NodeStats, TreeTx};

impl TreeTx<'_> {
    /// Updates an existing node's `bounds`, `transform`, `print`, and `pass` in place without
    /// rebuilding or reallocating the [`crate::model::Node`].
    ///
    /// Returns `None` when `id` is absent from the tree. Otherwise returns `Some(moved)` where
    /// `moved` is `true` when `bounds` or `transform` changed, preserving the earliest
    /// pre-transaction [`NodeEntry`] in `old_overrides` and recording
    /// [`ChangeFlags::BOUNDS_OR_TRANSFORM`] (plus [`ChangeFlags::ROLE_OR_FLAGS`] when `HAS_BOUNDS`
    /// toggles between `Some` and `None`, matching `diff_node`) for
    /// `BridgeChangeHandler::node_updated`. When `transform` is `None`, any newly empty
    /// out-of-line `NodeMore` box is pruned and `stats` is updated around the mutation so tracked
    /// and exact heap bytes remain identical.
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
        let moved = old_bounds != bounds || entry.node.transform() != transform.as_ref();
        if !moved {
            return Some(false);
        }
        let prev_parent = entry.parent();
        self.tx.old_overrides.entry(id).or_insert_with(|| {
            let mut prev_entry = NodeEntry::new(entry.node.clone(), prev_print, prev_pass);
            prev_entry.set_parent(prev_parent);
            Some(prev_entry)
        });
        self.stats.sub(NodeStats::of(&entry.node));
        match bounds {
            Some(r) => entry.node.set_bounds(r),
            None => entry.node.clear_bounds(),
        }
        match transform {
            Some(tf) => entry.node.set_transform(tf),
            None => {
                entry.node.clear_transform();
                entry.node.prune_empty_more();
            }
        }
        self.stats.add(NodeStats::of(&entry.node));
        let mut flags = ChangeFlags::BOUNDS_OR_TRANSFORM;
        if old_bounds.is_some() != bounds.is_some() {
            flags = flags.union(ChangeFlags::ROLE_OR_FLAGS);
        }
        if let Some(&idx) = self.tx.updated_idx.get(&id) {
            self.tx.updated[idx].1 = self.tx.updated[idx].1.union(flags);
        } else if self.tx.old_overrides.get(&id).is_some_and(Option::is_some) {
            self.tx.updated_idx.insert(id, self.tx.updated.len());
            self.tx.updated.push((id, flags));
        }
        Some(true)
    }
}

#[cfg(test)]
#[path = "patch_tests.rs"]
mod tests;
