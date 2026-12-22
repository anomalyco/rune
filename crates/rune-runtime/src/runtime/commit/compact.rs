#![forbid(unsafe_code)]
//! Unified layout-and-tree compaction entrypoint shared by commit end, post-commit trim, and
//! idle rest.
//!
//! Because `TreeState` is indexed directly by `SlotId` (`NodeSlot == SlotId.0`), compaction
//! dispatches `compact_if_sparse_with_remap_table` / `trim_with_remap_table` with
//! `remap_mounted_node_idx = true` and forwards the remap table once to
//! `TreeState::apply_slot_remap_table` and every dependent slot-indexed cache.

use rune_layout::LayoutEngine;

use super::{CommitState, RuntimeCore, types};
use crate::runtime::paint::state::PaintState;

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

#[cold]
#[inline(never)]
fn apply_compaction_remap(
    tree: &mut types::TreeState,
    scene: &mut rune_motion::Scene,
    commit: &mut CommitState,
    paint: &mut PaintState,
    table: &[u32],
    new_len: usize,
) {
    if new_len == tree.slot_cap()
        && (table.is_empty()
            || (table.len() == new_len
                && table.iter().enumerate().all(|(i, &r)| u32::try_from(i).is_ok_and(|u| r == u))))
    {
        return;
    }
    tree.apply_slot_remap_table(table, new_len);
    scene.remap_external_slots(table, new_len);
    paint.remap_layer_paint_order(table, new_len, tree);
    commit.memo_reuse.remap_all_slots(table);
    commit.eager_scroll_cull.remap_or_clear(table);
    commit.reuse.remap_above_fit_styles(table);
    commit.apply_scratch.prev_summary.invalidate();
    commit.a11y_reused.clear();
    paint.deferred_width_rows.clear();
    paint.deferred_width_spans.clear();
    crate::runtime::hooks::paint::invalidate_keep_and_idle(paint, true);
}

impl RuntimeCore {
    /// Compacts `self.commit.layout` according to `mode` and remaps `self.tree` plus all
    /// dependent slot-indexed caches when compaction changes slot assignments or capacity.
    #[doc(hidden)]
    pub fn compact_layout_and_tree(&mut self, mode: CompactMode) {
        let Self { tree, scene, commit, paint, .. } = self;
        match mode {
            CompactMode::IfSparseAtCommitEnd => {
                let mut layout = std::mem::replace(&mut commit.layout, LayoutEngine::with_capacity(0));
                layout.compact_if_sparse_with_remap_table(None, true, |_| {}, |table, new_len| {
                    apply_compaction_remap(tree, scene, commit, paint, table, new_len);
                });
                commit.layout = layout;
            }
            CompactMode::TrimAfterCommit => {
                if commit.layout.needs_compact() {
                    let mut layout = std::mem::replace(&mut commit.layout, LayoutEngine::with_capacity(0));
                    layout.trim_with_remap_table(false, None, true, |_| {}, |table, new_len| {
                        apply_compaction_remap(tree, scene, commit, paint, table, new_len);
                    });
                    commit.layout = layout;
                }
            }
            CompactMode::TrimAtRest => {
                if commit.layout.needs_compact_at_rest() {
                    let mut layout = std::mem::replace(&mut commit.layout, LayoutEngine::with_capacity(0));
                    layout.trim_with_remap_table(true, None, true, |_| {}, |table, new_len| {
                        apply_compaction_remap(tree, scene, commit, paint, table, new_len);
                    });
                    commit.layout = layout;
                    commit.sync_layout_gauge();
                }
            }
        }
    }
}
