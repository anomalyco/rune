//! Exterior-cleanliness preconditions, spine masks, pre-order ordering, and global-fit checks for
//! isolated [`RetainedRegion`](crate::RetainedRegion) splices.

use super::eligibility::path_eq_or_under;
use super::solve::UntouchedScan;
use super::*;

impl RuntimeCore {
    /// Checks `O(1)` and `O(|dirty| + |sparse|)` preconditions proving that exterior nodes outside
    /// `region_id` require zero layout, text, or anchor dependency scanning on this commit, so
    /// [`Measurement::splice_retained`] can skip the full-tree exterior `UntouchedScan`.
    #[doc(hidden)]
    pub fn can_splice_retained_in_place(
        &self,
        tx: &Tx,
        region_id: u64,
        prev_above_fit: &[(usize, CompactStyle)],
    ) -> bool {
        if !retained_splice_enabled() { return false; }
        let present_count = self.tree.present_count();
        let live_len = self.tree.live_len();
        let slot_cap = self.tree.slot_cap();
        if present_count == 0
            || self.commit.commits == 0
            || self.tree.has_exiting()
            || present_count != live_len
            || !self.tree.topo_is_synced()
            || !self.tree.node_index.is_synced_len(live_len)
            || self.commit.text_epoch != self.text.text_epoch()
            || self.commit.layout.needs_children_compact()
            || self.commit.layout.has_any_box_written()
            || self.tree.has_secure_nodes
            || self.tree.has_pixel_aspect
            || self.tree.has_portal
            || self.tree.has_above
            || self.commit.retained.has_non_reusable_global
            || self.commit.retained.has_redacted
            || !prev_above_fit.is_empty()
            || self.commit.apply_scratch.has_revealed
            || !self.motion.reflow_widths.is_empty()
            || !self.motion.flying.is_empty()
            || !self.motion.retreating_shadows.is_empty()
            || self.motion.has_matched()
            || self.motion.launches().pending()
            || !self.motion.stacks.is_empty()
            || self.motion.time_scaled()
            || !self.commit.virtuals.is_empty()
            || !self.commit.virtual_inputs.is_empty()
            || self.commit.virtual_focus.is_some()
            || !self.commit.eager_scroll_cull.viewports().is_empty()
            || !self.commit.layout_seen.reads.is_empty()
            || !self.edit.selectable.frozen_texts.is_empty()
            || self.kbd.focus_owed.is_some()
            || self.kbd.pending_focus_step.is_some()
            || (self.kbd.focus.path().is_none() && self.kbd.focus.handoff())
            || self.edit.link_focus_reported().is_some()
            || self.edit.link_focus().is_some()
            || self.scene.tracing()
            || tx.relayout
            || tx.window_step
            || self.scene.store().reduced_motion() != self.reduced_motion
            || self.host.resize_anchor != self.host.committed_resize_anchor
            || tx
                .cold()
                .and_then(|c| c.resize_anchor)
                .is_some_and(|a| a != self.host.committed_resize_anchor)
            || self.commit.apply_scratch.last_apply_scene_gen != Some(self.scene.presence_gen())
        {
            return false;
        }
        let prev_summary = &self.commit.apply_scratch.prev_summary;
        let flags = &prev_summary.flags;
        if !prev_summary.matches(
            self.tree.nodes_gen(),
            present_count,
            live_len,
            slot_cap,
            self.tree.storage_ptr(),
        ) || !prev_summary.growth.is_empty()
            || !prev_summary.time_scale.is_empty()
            || !prev_summary.matched_or_loop.is_empty()
            || !prev_summary.virtual_list.is_empty()
            || !prev_summary.revealed.is_empty()
            || !flags.above_overlays.is_empty()
            || !flags.above_backdrops.is_empty()
            || !flags.span_y_nodes.is_empty()
        {
            return false;
        }
        let Some(root_slot) = self.tree.root_slot() else {
            return false;
        };
        let Some(entry) = self.commit.retained.mounted.get(&region_id) else {
            return false;
        };
        let Some(&node_id) = self.tree.path_ids.get(entry.path.as_str()) else {
            return false;
        };
        let Some(container_slot) = self.tree.node_index.get(&node_id) else {
            return false;
        };
        if container_slot == root_slot || !self.tree.is_present(container_slot) {
            return false;
        }
        let container = self.tree.node(container_slot);
        if container.has_table_overflow()
            || container.group_fade()
            || container
                .cold
                .get()
                .and_then(|c| c.focus.get())
                .is_some_and(|f| f.return_to.is_some())
            || self.tree.first_present_child(container_slot).is_none()
        {
            return false;
        }
        if !self.commit.virtual_items.is_empty() {
            let focused = self.kbd.focus.path();
            if self.commit.virtual_items.iter().any(|(path, c)| {
                if path_eq_or_under(path, &entry.path) || path_eq_or_under(&entry.path, path) {
                    return true;
                }
                let node_slot = self
                    .tree
                    .id_of_path(path)
                    .and_then(|id| self.tree.index_of_id(id))
                    .filter(|&i| {
                        self.tree
                            .get_node(i)
                            .is_some_and(|n| n.path == path.as_str() && n.virtual_items())
                    });
                if node_slot.is_some_and(|i| {
                    crate::runtime::anchor::in_subtree_tree(&self.tree, container_slot, i)
                }) {
                    return true;
                }
                !node_slot.is_some_and(|i| self.tree.node(i).hidden())
                    && c.wants_window(path, focused)
            }) {
                return false;
            }
        }
        if !prev_summary.hold_landing.is_empty()
            && (prev_summary
                .hold_landing
                .iter()
                .any(|&i| self.tree.contains_descendant(container_slot, i))
                || (!tx.commit.snaps()
                    && !self.reduced_motion
                    && crate::runtime::commit::apply::scan::any_landing_hold_changing(
                        &self.tree,
                        self.tree.geom(&self.commit.layout),
                        None,
                        &self.scene,
                        prev_summary,
                        true,
                        false,
                    )))
        {
            return false;
        }
        if !prev_summary.reveal_text.iter().all(|&ri| {
            !self.tree.contains_descendant(container_slot, ri)
                && self.tree.get_node(ri).is_none_or(|rn| {
                    rn.text().is_none_or(|t| {
                        t.reveal < 0.0
                            || self.motion.reveal_caught_up_content(
                                rn.id,
                                t.display_str(rn.input.as_deref()),
                            )
                    })
                })
        }) {
            return false;
        }
        let in_body = |id: NodeId| {
            self.tree
                .node_index
                .get(&id)
                .is_some_and(|i| i != container_slot && self.tree.contains_descendant(container_slot, i))
        };
        if !self.scene.store().active().all(|(id, _)| in_body(id)) {
            return false;
        }
        if !self
            .commit
            .apply_scratch
            .entering_ids
            .iter()
            .all(|&id| self.scene_phase(id) == Some(PresencePhase::Present) || in_body(id))
        {
            return false;
        }
        let committed_epoch = self.commit.text_epoch;
        for &ii in &flags.inputs {
            if ii != container_slot && self.tree.contains_descendant(container_slot, ii) {
                continue;
            }
            let Some(n) = self.tree.get_node(ii) else {
                continue;
            };
            if !n.deferred_offscreen()
                && (n.text_layout().is_none() || n.text_epoch() != committed_epoch)
            {
                return false;
            }
        }
        if !tx.commit.snaps()
            && self.tree.built
            && self.paint.seen().len() == slot_cap
            && self.paint.inh_scratch.len() == slot_cap
        {
            let seen = self.paint.seen();
            for o in self.tree.walk_present_from(container_slot).skip(1) {
                if self.paint.inh_scratch[o].opacity < 1.0 / 512.0 {
                    return false;
                }
                if seen.get(o).is_some_and(|&b| b) {
                    continue;
                }
                if !self
                    .tree
                    .walk_present_from(o)
                    .any(|d| seen.get(d).is_some_and(|&b| b))
                {
                    return false;
                }
            }
        }
        true
    }
}

/// Returns `true` if `a` strictly precedes `b` in `tree`'s pre-order traversal (`O(depth + sibs)`).
pub(super) fn preorder_less(tree: &types::TreeState, a: usize, b: usize) -> bool {
    if a == b {
        return false;
    }
    let mut pa: rune_core::SmallVec<usize, 16> = rune_core::SmallVec::new();
    let mut pb: rune_core::SmallVec<usize, 16> = rune_core::SmallVec::new();
    let mut cur = Some(a);
    let mut limit = tree.live_len();
    while let Some(s) = cur {
        pa.push(s);
        if limit == 0 {
            break;
        }
        cur = tree.parent_of(s);
        limit -= 1;
    }
    let mut cur = Some(b);
    let mut limit = tree.live_len();
    while let Some(s) = cur {
        pb.push(s);
        if limit == 0 {
            break;
        }
        cur = tree.parent_of(s);
        limit -= 1;
    }
    pa.reverse();
    pb.reverse();
    let mut i = 0;
    while i < pa.len() && i < pb.len() && pa[i] == pb[i] {
        i += 1;
    }
    if i == pa.len() {
        return true;
    }
    if i == pb.len() {
        return false;
    }
    let (ca, cb) = (pa[i], pb[i]);
    std::iter::successors(tree.next_sibling(ca), |&s| tree.next_sibling(s)).any(|s| s == cb)
}

/// Marks every dirty plan host and its ancestor chain in `on_spine` (sized to `tree.slot_cap()`).
#[inline(never)]
pub(super) fn build_spine_mask(
    tree: &types::TreeState,
    plans: &[SplicePlan],
    on_spine: &mut Vec<bool>,
) {
    on_spine.clear();
    on_spine.resize(tree.slot_cap(), false);
    for plan in plans {
        let mut cur = Some(plan.container_slot);
        while let Some(p) = cur {
            if on_spine[p] {
                break;
            }
            on_spine[p] = true;
            cur = tree.parent_of(p);
        }
    }
}

/// Walks present nodes strictly outside `plans` (skipping each dirty plan's subtree) to populate
/// `scan`. Returns `false` if an external layout dependency blocks subtree-only solving.
#[inline(never)]
pub(super) fn scan_exterior_for_subtree(
    tree: &types::TreeState,
    plans: &[SplicePlan],
    has_global_fit: bool,
    scan: &mut UntouchedScan,
) -> bool {
    let mut cursor = tree.walk_present_skip();
    while let Some(slot) = cursor.next() {
        if plans.iter().any(|p| p.container_slot == slot) {
            cursor.skip_subtree(slot);
            continue;
        }
        let n = tree.node(slot);
        if has_global_fit
            && n.has_aspect_or_above_fit()
            && plans.iter().any(|p| tree.contains_descendant(slot, p.container_slot))
        {
            return false;
        }
        scan.record(n, slot);
        if scan.has_external_dep {
            return false;
        }
    }
    true
}

/// Clones untouched `prev_above_fit` entries (slot indices stay stable in place), returning
/// `false` if any entry is no longer present, fell on the dirty spine, or lies inside a replaced
/// subtree.
#[cold]
#[inline(never)]
pub(super) fn preserve_above_fit(
    prev_above_fit: &[(usize, CompactStyle)],
    tree: &types::TreeState,
    plans: &[SplicePlan],
) -> (Vec<(usize, CompactStyle)>, bool) {
    if prev_above_fit.is_empty() {
        return (Vec::new(), true);
    }
    let ok = prev_above_fit.iter().all(|&(slot, _)| {
        tree.is_present(slot)
            && !plans.iter().any(|p| {
                tree.contains_descendant(p.container_slot, slot)
                    || tree.contains_descendant(slot, p.container_slot)
            })
    });
    if !ok {
        return (Vec::new(), false);
    }
    (prev_above_fit.to_vec(), true)
}

impl Measurement<'_> {
    /// Checks that every untouched `above(..., fit)` overlay still resolves to its prior placement
    /// and fit box before keeping the subtree-only solve path.
    #[cold]
    #[inline(never)]
    pub(super) fn global_fit_unchanged(&self, taffy: &LayoutEngine, scan: &UntouchedScan) -> bool {
        let tree: &types::TreeState = &self.tree;
        scan.external_dep_nodes.iter().all(|&ni| {
            let n = tree.node(ni);
            let Some(a) = n.above.as_ref().filter(|a| a.fit) else {
                return true;
            };
            if n.deferred_offscreen() {
                return false;
            }
            let j = anchor::anchor_index_tree(tree, ni, a);
            let b = anchor::boundary_index_tree(tree, ni);
            self.above_placement_and_fit_unchanged(self.curr_geom(taffy), ni, a, j, b)
        })
    }
}
