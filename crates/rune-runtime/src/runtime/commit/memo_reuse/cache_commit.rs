//! Committing flattened [`MemoReuseCache`] entries across frames in sparse `TreeState` storage.

use super::*;

#[inline]
fn has_frozen_subtree(
    tree: &types::TreeState,
    root: types::NodeSlot,
    frozen_texts: &crate::runtime::selectable::freeze::FrozenMap,
) -> bool {
    tree.walk_present_from(root)
        .any(|s| crate::runtime::selectable::freeze::has_frozen_live_node(frozen_texts, tree.node(s)))
}

#[inline]
fn has_frozen_roots(
    tree: &types::TreeState,
    roots: &[types::NodeSlot],
    frozen_texts: &crate::runtime::selectable::freeze::FrozenMap,
) -> bool {
    roots
        .iter()
        .any(|&r| has_frozen_subtree(tree, r, frozen_texts))
}

/// Refreshes a surviving cached memo or virtual-list entry whose subtree holds a `virtual_list`,
/// recomputing `node_count` and `flags` after `CommitKind::Remount` row changes and dropping the
/// entry if any node fails [`node_reusable`] or carries actively frozen selection text.
fn refresh_virtual_flat(
    tree: &types::TreeState,
    flat: &mut FlattenedMemo,
    require_root_list: bool,
    frozen_texts: Option<&crate::runtime::selectable::freeze::FrozenMap>,
) -> bool {
    if !tree.is_present(flat.root_slot) {
        return false;
    }
    let root_node = tree.node(flat.root_slot);
    if root_node.id != flat.root_id || (require_root_list && !root_node.virtual_list()) {
        return false;
    }
    let mut count = 0usize;
    let mut flags = 0u8;
    let mut has_vlist = false;
    for s in tree.walk_present_from(flat.root_slot) {
        let n = tree.node(s);
        if !node_reusable(n)
            || frozen_texts.is_some_and(|fm| {
                crate::runtime::selectable::freeze::has_frozen_live_node(fm, n)
            })
        {
            return false;
        }
        has_vlist |= n.virtual_list();
        flags |= FlattenedMemo::node_flags(n);
        count += 1;
    }
    if count == 0 || !has_vlist {
        return false;
    }
    flat.node_count = count;
    flat.flags = flags;
    true
}

impl MemoReuseCache {
    /// Drops cached flattened entries whose root slot(s) were inserted or overwritten with a
    /// `REBUILT` node in `delta` (for example, a memo replaced in place by a non-memo element at
    /// the same path/slot while the old `Built` remains cold in `MemoCache`). Call right before
    /// [`Self::commit_flattened_with_frozen`] so newly reusable rebuilds are re-inserted from
    /// `pending`.
    #[doc(hidden)] pub fn evict_rebuilt_roots(
        &mut self,
        tree: &types::TreeState,
        delta: &types::CommitDelta,
    ) {
        if (self.flattened.is_empty()
            && self.flattened_lists.is_empty()
            && self.flattened_siblings.is_empty())
            || (delta.inserted.is_empty() && delta.updated.is_empty())
        {
            return;
        }
        let total = delta.inserted.len().saturating_add(delta.updated.len());
        if total <= 16 {
            let is_rebuilt = |slot: types::NodeSlot| -> bool {
                (delta.updated.contains(&slot) || delta.inserted.contains(&slot))
                    && tree.is_present(slot)
                    && tree.node(slot).rebuilt()
            };
            self.flattened.retain(|_, flat| !is_rebuilt(flat.root_slot));
            self.flattened_lists.retain(|_, flat| !is_rebuilt(flat.root_slot));
            self.flattened_siblings
                .retain(|_, span| !span.roots.iter().copied().any(is_rebuilt));
            return;
        }
        let mut rebuilt: HashSet<types::NodeSlot> = HashSet::default();
        for &s in delta.inserted.iter().chain(delta.updated.iter()) {
            if tree.is_present(s) && tree.node(s).rebuilt() {
                rebuilt.insert(s);
            }
        }
        if rebuilt.is_empty() {
            return;
        }
        self.flattened.retain(|_, flat| !rebuilt.contains(&flat.root_slot));
        self.flattened_lists.retain(|_, flat| !rebuilt.contains(&flat.root_slot));
        self.flattened_siblings
            .retain(|_, span| !span.roots.iter().any(|r| rebuilt.contains(r)));
    }

    /// Updates flattened subtree entries once `apply` installs `tree`.
    /// `None` when `relayout` reused the previous commit's tree in place.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn commit_flattened(
        &mut self,
        tree: &types::TreeState,
        pending: Option<Vec<PendingFlat>>,
    ) {
        self.commit_flattened_with_frozen(tree, pending, None);
    }

    /// Updates flattened subtree entries once `apply` installs `tree`, excluding any surviving
    /// subtree containing actively frozen selection text and refreshing virtual-list subtrees.
    /// `None` for `pending` when `relayout` reused the previous commit's tree in place.
    #[doc(hidden)] pub fn commit_flattened_with_frozen(
        &mut self,
        tree: &types::TreeState,
        pending: Option<Vec<PendingFlat>>,
        frozen_texts: Option<&crate::runtime::selectable::freeze::FrozenMap>,
    ) {
        if crate::runtime::commit::flatten::plain_reuse::commit_deferred_text_patches(&mut self.defer_patch_undo) {
            self.defer_patch_gen = self.defer_patch_gen.wrapping_add(1);
        }
        self.parked.clear_pending_targets();
        let Some(mut pending) = pending else {
            self.parked.clear_live_headers();
            return;
        };

        let active_frozen = frozen_texts.filter(|fm| !fm.is_empty());
        self.flattened.retain(|_, flat| {
            if !tree.is_present(flat.root_slot) || tree.node(flat.root_slot).id != flat.root_id {
                return false;
            }
            if flat.has_virtual() {
                return refresh_virtual_flat(tree, flat, false, active_frozen);
            }
            active_frozen.is_none_or(|fm| !has_frozen_subtree(tree, flat.root_slot, fm))
        });
        self.flattened_lists.retain(|_, flat| {
            if !tree.is_present(flat.root_slot) || tree.node(flat.root_slot).id != flat.root_id {
                return false;
            }
            refresh_virtual_flat(tree, flat, true, active_frozen)
        });
        self.flattened_siblings.retain(|_, span| {
            if span.roots.is_empty()
                || span.roots.len() != span.root_ids.len()
                || !span
                    .roots
                    .iter()
                    .zip(span.root_ids.iter())
                    .all(|(&r, &id)| tree.is_present(r) && tree.node(r).id.0 == id)
            {
                return false;
            }
            active_frozen.is_none_or(|fm| !has_frozen_roots(tree, &span.roots, fm))
        });

        for p in pending.drain(..) {
            if p.node_count == 0 {
                continue;
            }
            match p.target {
                FlatTarget::Memo(id) => {
                    if !tree.is_present(p.root_slot) {
                        continue;
                    }
                    let flat = FlattenedMemo {
                        root_slot: p.root_slot,
                        node_count: p.node_count,
                        root_id: tree.node(p.root_slot).id,
                        inherited: p.inherited,
                        hover_within: p.hover_within,
                        flags: FlattenedMemo::subtree_flags(tree, p.root_slot),
                    };
                    self.parked.note_pending_target(p.target);
                    self.flattened.insert(id, flat);
                }
                FlatTarget::List(id) => {
                    if !tree.is_present(p.root_slot) {
                        continue;
                    }
                    let flat = FlattenedMemo {
                        root_slot: p.root_slot,
                        node_count: p.node_count,
                        root_id: tree.node(p.root_slot).id,
                        inherited: p.inherited,
                        hover_within: p.hover_within,
                        flags: FlattenedMemo::subtree_flags(tree, p.root_slot),
                    };
                    self.parked.note_pending_target(p.target);
                    self.flattened_lists.insert(id, flat);
                }
                FlatTarget::Sibling(key) => {
                    if p.sibling_roots.is_empty()
                        || !p.sibling_roots.iter().all(|&r| tree.is_present(r))
                    {
                        continue;
                    }
                    let mut root_ids = rune_core::SmallVec::with_capacity(p.sibling_roots.len());
                    for &r in &p.sibling_roots {
                        root_ids.push(tree.node(r).id.0);
                    }
                    let flags = FlattenedMemo::roots_flags(tree, &p.sibling_roots);
                    self.parked.note_pending_target(p.target);
                    self.flattened_siblings.insert(
                        key,
                        FlattenedSiblingSpan {
                            roots: p.sibling_roots,
                            node_count: p.node_count,
                            root_ids,
                            inherited: p.inherited,
                            hover_within: p.hover_within,
                            flags,
                        },
                    );
                }
            }
        }
        self.pending_scratch = pending;
    }

    /// Commits staged unmounted subtrees into `self.parked` after a rebuild `apply`, evicting
    /// any parked entries that just remounted live and stamping newly parked entries with `now_s`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn commit_parked(
        &mut self,
        is_rebuild: bool,
        now_s: f64,
        taffy: &mut LayoutEngine,
        tree: &mut types::TreeState,
        scene: &mut rune_motion::Scene,
        overwritten_parked: &[(types::NodeSlot, Node, types::SlotTopo)],
    ) {
        self.park_staging_commit = None;
        self.parked.remove_live(
            is_rebuild,
            &self.flattened,
            &self.flattened_lists,
            &self.flattened_siblings,
            taffy,
            tree,
            scene,
            overwritten_parked,
        );
        if taffy.take_adopted_parked() || !overwritten_parked.is_empty() {
            self.parked.evict_invalid_slots(taffy, tree, scene, overwritten_parked);
        }
        if is_rebuild && !self.park_staging.is_empty() {
            for entry in self.park_staging.drain(..) {
                self.parked.park(entry, taffy, tree, scene, overwritten_parked);
            }
            self.parked.stamp_pending(now_s);
        } else {
            for entry in self.park_staging.drain(..) {
                self.parked.release_staged(entry, taffy, tree, Some(scene), overwritten_parked);
            }
        }
        debug_assert_eq!(taffy.staged_parked_count(), 0);
        debug_assert_eq!(taffy.parked_count(), self.parked.total_nodes);
        debug_assert_eq!(tree.parked_count(), self.parked.total_nodes);
        #[cfg(debug_assertions)]
        tree.debug_verify_parked_topo();
    }
}
