#![forbid(unsafe_code)]
//! Unified layout-and-tree compaction entrypoint shared by commit end, post-commit trim, and
//! idle rest.
//!
//! Because `TreeState` is indexed directly by `SlotId` (`NodeSlot == SlotId.0`), compaction
//! dispatches `compact_if_sparse_with_remap_table` / `trim_with_remap_table` with
//! `remap_mounted_node_idx = true` and forwards the remap table once to
//! `TreeState::apply_slot_remap_table` and every dependent slot-indexed cache.

use rune_paint::NO_CLIP;

use super::{CommitState, RuntimeCore, apply_scratch, eager_scroll_cull, memo_reuse, relayout, types};
use crate::runtime::paint::inh::Inh;
use crate::runtime::paint::state::{BitVec, PaintState};
use crate::runtime::scroll::requests::ScrollTables;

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

/// Disjoint `CommitState` fields updated during compaction so `commit.layout` stays borrowed in
/// place without a temporary swap (preserving `commit.layout` on unwind).
struct CommitRemapTargets<'a> {
    memo_reuse: &'a mut memo_reuse::MemoReuseCache,
    eager_scroll_cull: &'a mut eager_scroll_cull::EagerScrollCullState,
    reuse: &'a mut relayout::Reuse,
    apply_scratch: &'a mut apply_scratch::ApplyScratch,
    a11y_reused: &'a mut memo_reuse::A11yDeltaTracker,
}

#[cold]
#[inline(never)]
fn apply_compaction_remap(
    tree: &mut types::TreeState,
    scene: &mut rune_motion::Scene,
    commit: &mut CommitRemapTargets<'_>,
    paint: &mut PaintState,
    table: &[u32],
    new_len: usize,
) -> bool {
    if new_len == tree.slot_cap()
        && (table.is_empty()
            || (table.len() == new_len
                && table.iter().enumerate().all(|(i, &r)| u32::try_from(i).is_ok_and(|u| r == u))))
    {
        return false;
    }
    tree.apply_slot_remap_table(table, new_len);
    scene.remap_external_slots(table, new_len);
    paint.remap_layer_paint_order(table, new_len, tree);
    commit.memo_reuse.remap_all_slots(table);
    commit.eager_scroll_cull.remap_or_clear(table);
    commit.reuse.remap_above_fit_styles(table);
    commit.apply_scratch.prev_summary.invalidate();
    commit.apply_scratch.layer_order_guard = Default::default();
    commit.a11y_reused.clear();
    paint.deferred_width_rows.clear();
    paint.deferred_width_spans.clear();
    crate::runtime::hooks::paint::invalidate_keep_and_idle(paint, false);
    crate::runtime::hooks::paint::invalidate_cycles(paint);
    true
}

#[inline]
fn remap_live_slot(
    tree: &types::TreeState,
    table: &[u32],
    new_len: usize,
    old: usize,
) -> Option<usize> {
    let raw = *table.get(old)?;
    let new_s = raw as usize;
    (raw != u32::MAX && new_s < new_len && tree.is_alive(new_s)).then_some(new_s)
}

fn remap_slot_vec<T: Clone>(
    buf: &mut Vec<T>,
    tree: &types::TreeState,
    table: &[u32],
    new_len: usize,
    fill: T,
) {
    if buf.is_empty() {
        return;
    }
    if new_len == 0 {
        buf.clear();
        return;
    }
    let mut next = vec![fill; new_len];
    for (old, val) in buf.drain(..).enumerate() {
        if let Some(new_s) = remap_live_slot(tree, table, new_len, old) {
            next[new_s] = val;
        }
    }
    *buf = next;
}

fn remap_slot_bitvec(bits: &mut BitVec, tree: &types::TreeState, table: &[u32], new_len: usize) {
    if bits.len() == 0 {
        return;
    }
    if new_len == 0 {
        bits.clear();
        return;
    }
    let mut next = BitVec::new();
    next.clear_and_resize(new_len);
    for old in bits.iter_ones() {
        if let Some(new_s) = remap_live_slot(tree, table, new_len, old) {
            next.set(new_s, true);
        }
    }
    *bits = next;
}

#[cold]
#[inline(never)]
fn remap_built_slot_buffers(
    tree: &types::TreeState,
    paint: &mut PaintState,
    scroll: &mut ScrollTables,
    table: &[u32],
    new_len: usize,
) {
    remap_slot_vec(&mut paint.drawn, tree, table, new_len, [0.0; 4]);
    remap_slot_vec(&mut paint.drawn_scale, tree, table, new_len, 1.0);
    remap_slot_vec(&mut paint.inh_scratch, tree, table, new_len, Inh::default());
    remap_slot_bitvec(&mut paint.seen, tree, table, new_len);
    remap_slot_vec(&mut paint.unturned_drawn, tree, table, new_len, ([0.0; 4], NO_CLIP));
    remap_slot_vec(&mut paint.row_dy, tree, table, new_len, 0.0);
    remap_slot_vec(&mut paint.row_h, tree, table, new_len, -1.0);
    remap_slot_vec(&mut paint.row_mask, tree, table, new_len, -1.0);
    remap_slot_vec(&mut paint.row_phase_pt, tree, table, new_len, 0.0);
    remap_slot_vec(&mut paint.row_after_phase_pt, tree, table, new_len, 0.0);
    remap_slot_vec(&mut paint.row_dy_exact, tree, table, new_len, 0.0);
    if !paint.growth_dirty_nodes.is_empty() {
        paint.growth_dirty_nodes.clear();
        paint.growth_dirty_overflow = true;
    }
    if !paint.row_lifts.is_empty() {
        paint.row_lifts.retain_mut(|(ri, _)| {
            if let Some(new_s) = remap_live_slot(tree, table, new_len, *ri) {
                *ri = new_s;
                true
            } else {
                false
            }
        });
    }
    if let Some(rank) = paint.paint_rank.as_mut() {
        remap_slot_vec(rank, tree, table, new_len, 0);
    }
    crate::runtime::hooks::paint::remap_pixel_probes(paint, tree, table, new_len);
    paint.self_origin_delta.clear();
    paint.offset_snap_now.clear();
    paint.dissolve_scratch.clear();
    remap_slot_vec(&mut paint.spatial.cur_node_sid, tree, table, new_len, 0);
    paint.spatial.prev_node_sid.clear();
    paint.spatial.prev_had_spatial = false;
    for entry in paint.spatial.entries.iter_mut().skip(1) {
        entry.node_idx = remap_live_slot(tree, table, new_len, entry.node_idx).unwrap_or(usize::MAX);
    }
    remap_slot_vec(&mut scroll.stuck, tree, table, new_len, [0.0; 2]);
    scroll.sticky_nodes.clear_painted();
    scroll.sticky_frame.remap_slots(table, new_len, |s| tree.is_alive(s));
    if !scroll.sticky_bands.is_empty() {
        scroll.sticky_bands.retain_mut(|band| {
            if let Some(new_s) = remap_live_slot(tree, table, new_len, band.parent) {
                band.parent = new_s;
                true
            } else {
                false
            }
        });
        scroll.sticky_bands.sort_unstable_by_key(|band| band.parent);
    }
}

impl RuntimeCore {
    /// Compacts `self.commit.layout` according to `mode` and remaps `self.tree` plus all
    /// dependent slot-indexed caches when compaction changes slot assignments or capacity.
    #[doc(hidden)]
    pub fn compact_layout_and_tree(&mut self, mode: CompactMode) {
        let layout_needs = match mode {
            CompactMode::IfSparseAtCommitEnd => true,
            CompactMode::TrimAfterCommit => self.commit.layout.needs_compact(),
            CompactMode::TrimAtRest => self.commit.layout.needs_compact_at_rest(),
        };
        // `CommitState::rest` / `trim_unused` call `LayoutStore::trim_in_place` first, which
        // truncates trailing unmounted layout slots without firing `on_remap`; also trim any
        // trailing dead `TreeState` tombstones (and dependent slot-indexed buffers) at rest.
        let tail_stale = matches!(mode, CompactMode::TrimAtRest)
            && self.tree.slot_cap() > self.commit.layout.slot_len();
        if !layout_needs && !tail_stale {
            return;
        }
        let before_gen = self.tree.nodes_gen();
        let mut remapped = false;
        let post_commit = !matches!(mode, CompactMode::IfSparseAtCommitEnd);
        {
            let Self { tree, scene, commit, paint, scroll, .. } = self;
            {
                let CommitState {
                    layout,
                    memo_reuse,
                    eager_scroll_cull,
                    reuse,
                    apply_scratch,
                    a11y_reused,
                    ..
                } = commit;
                let mut targets = CommitRemapTargets {
                    memo_reuse,
                    eager_scroll_cull,
                    reuse,
                    apply_scratch,
                    a11y_reused,
                };
                let on_remap = |table: &[u32], new_len: usize| {
                    if apply_compaction_remap(tree, scene, &mut targets, paint, table, new_len) {
                        remapped = true;
                        if post_commit && tree.built {
                            remap_built_slot_buffers(tree, paint, scroll, table, new_len);
                            tree.note_built();
                        } else {
                            #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
                            {
                                paint.pixel_probes = None;
                            }
                        }
                    }
                };
                if layout_needs {
                    match mode {
                        CompactMode::IfSparseAtCommitEnd => {
                            layout.compact_if_sparse_with_remap_table(None, true, |_| {}, on_remap);
                        }
                        CompactMode::TrimAfterCommit => {
                            layout.trim_with_remap_table(false, None, true, |_| {}, on_remap);
                        }
                        CompactMode::TrimAtRest => {
                            layout.trim_with_remap_table(true, None, true, |_| {}, on_remap);
                        }
                    }
                } else {
                    drop(on_remap);
                }
                if matches!(mode, CompactMode::TrimAtRest) {
                    let (old_len, target_len) = (tree.slot_cap(), layout.slot_len());
                    let mut new_len = old_len;
                    while new_len > target_len
                        && !tree.is_alive(new_len - 1)
                        && !tree.is_parked(new_len - 1)
                    {
                        new_len -= 1;
                    }
                    if new_len < old_len {
                        let mut table = vec![u32::MAX; old_len];
                        for (i, slot) in table[..new_len].iter_mut().enumerate() {
                            *slot = i as u32;
                        }
                        if apply_compaction_remap(tree, scene, &mut targets, paint, &table, new_len) {
                            remapped = true;
                            if post_commit && tree.built {
                                remap_built_slot_buffers(tree, paint, scroll, &table, new_len);
                                tree.note_built();
                            } else {
                                #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
                                {
                                    paint.pixel_probes = None;
                                }
                            }
                        }
                    }
                }
            }
            if matches!(mode, CompactMode::TrimAtRest) {
                commit.sync_layout_gauge();
            }
        }
        if !remapped || !post_commit {
            return;
        }
        self.commit.memo_reuse.on_identity_nodes_gen(
            before_gen,
            self.tree.nodes_gen(),
            Some(self.frame.live_layout_gen),
        );
        let force_layer_order = !self.paint.layer_paint_order().is_empty()
            || !self.paint.lifted_anchors.is_empty()
            || !self.tree.exit_slots.is_empty();
        self.sync_layer_paint_order(force_layer_order, false);
        if self.kbd.modal_scope.is_some() || !self.kbd.focus_index.modal_own_roots.is_empty() {
            self.refresh_modal_index();
        }
    }
}
