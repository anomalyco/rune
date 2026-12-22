#![forbid(unsafe_code)]
//! Unified layout-and-tree compaction entrypoint shared by commit end, post-commit trim, and
//! idle rest.
//!
//! While `TreeState::nodes: Vec<Node>` stays densely backed (`SlotId != NodeSlot`), compaction
//! delegates to the existing `compact_if_sparse_with_parked` / `trim_with_parked` helpers that
//! rewrite `Node::taffy` and parked slot tables in place without changing behavior. Once
//! `TreeState` flips to sparse `SlotId == NodeSlot` storage, this helper becomes the single site
//! dispatching `TreeState::apply_slot_remap_table` and dependent slot-table remaps.

use super::RuntimeCore;

/// Compaction trigger passed to [`RuntimeCore::compact_layout_and_tree`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum CompactMode {
    /// End of `finalize_apply`: compact immediately when layout storage is sparse.
    IfSparseAtCommitEnd,
    /// End of `RuntimeCore::commit`: trim when `LayoutStore::needs_compact()` is true.
    TrimAfterCommit,
    /// Idle rest (`rest.rs`): trim when `LayoutStore::needs_compact_at_rest()` is true and sync
    /// the layout gauge.
    TrimAtRest,
}

impl RuntimeCore {
    /// Compacts `self.commit.layout` according to `mode` and updates `Node::taffy` plus parked
    /// memo slot references.
    #[doc(hidden)]
    pub fn compact_layout_and_tree(&mut self, mode: CompactMode) {
        match mode {
            CompactMode::IfSparseAtCommitEnd => {
                let (nodes, memo_reuse) = (&mut self.tree.nodes, &mut self.commit.memo_reuse);
                self.commit.layout.compact_if_sparse_with_parked(
                    |me, slot| nodes[me as usize].taffy = slot,
                    |table| memo_reuse.remap_parked_slots(table),
                );
            }
            CompactMode::TrimAfterCommit => {
                if self.commit.layout.needs_compact() {
                    let (nodes, memo_reuse) = (&mut self.tree.nodes, &mut self.commit.memo_reuse);
                    self.commit.layout.trim_with_parked(
                        false,
                        None,
                        |me, slot| {
                            debug_assert!((me as usize) < nodes.len());
                            if let Some(n) = nodes.get_mut(me as usize) {
                                n.taffy = slot;
                            }
                        },
                        |table| memo_reuse.remap_parked_slots(table),
                    );
                }
            }
            CompactMode::TrimAtRest => {
                if self.commit.layout.needs_compact_at_rest() {
                    let (nodes, memo_reuse) = (&mut self.tree.nodes, &mut self.commit.memo_reuse);
                    self.commit.layout.trim_with_parked(
                        true,
                        None,
                        |me, slot| {
                            debug_assert!((me as usize) < nodes.len());
                            if let Some(n) = nodes.get_mut(me as usize) {
                                n.taffy = slot;
                            }
                        },
                        |table| memo_reuse.remap_parked_slots(table),
                    );
                    self.commit.sync_layout_gauge();
                }
            }
        }
    }
}
