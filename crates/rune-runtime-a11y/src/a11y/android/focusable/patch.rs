//! Incremental delta application, ancestor dependency propagation, eviction, and localized
//! recomputation for [`super::AndroidTreeIndex`].

use rune_a11y::{A11yTree, Affine, NodeId, Role};
use rune_core::fx::FxHashMap;

use super::AndroidTreeIndex;
use super::delta::{
    AndroidDelta, UPD_BOUNDS, UPD_CHILDREN, UPD_COLLECTION_ATTR, UPD_HIDDEN_FALSE,
    UPD_HIDDEN_TRUE, UPD_LABEL_SOURCE, UPD_REPARENTED, UPD_SELF_ONLY, UPD_SPOKEN, UPD_STRUCTURE,
    UPD_TEXT_RUN_ROLE, UPD_TRANSFORM, affine_bits_eq,
};
use super::index::{IndexScratch, NodeInput, cmp_preorder};
use super::scan::{is_actionable_without_focus, is_collection_or_row, is_collection_passthrough, mul_affine, transform_rect_px};
use super::{is_grouping_role, resets_grouping_scope};

const RECOMPUTE_MASK: u16 = UPD_SELF_ONLY
    | UPD_SPOKEN
    | UPD_COLLECTION_ATTR
    | UPD_STRUCTURE
    | UPD_CHILDREN
    | UPD_HIDDEN_TRUE
    | UPD_HIDDEN_FALSE
    | UPD_REPARENTED;

impl AndroidTreeIndex {
    pub(super) fn apply_delta(&mut self, tree: &A11yTree, delta: &AndroidDelta, scratch: &mut IndexScratch) -> bool {
        let root = tree.root_id();
        let new_focus = tree.focus_id();
        let old_focus = self.last_focus_id.unwrap_or(root);
        if delta.is_empty() && new_focus == old_focus {
            return true;
        }
        if !delta.added.is_empty() && !delta.removed.is_empty() {
            scratch.visited.clear();
            for r in &delta.removed {
                scratch.visited.insert(r.id.0);
            }
            if delta.added.iter().any(|id| scratch.visited.contains(&id.0)) {
                return false;
            }
            scratch.visited.clear();
        }
        for u in &delta.updated {
            if (u.bits & UPD_CHILDREN) != 0 {
                scratch.children_updated_ids.insert(u.id.0);
            }
        }
        self.panes_dirty = false;

        // Step 1: Evict removed, detached, reparented, and newly hidden subtrees.
        for r in &delta.removed {
            if r.id == root {
                return false;
            }
            self.notify_label_dependents(tree, r.id, scratch);
            if self.cached.contains_key(&r.id.0) {
                self.evict_subtree(tree, r.id, scratch);
            } else {
                self.clear_labelled_by(r.id);
            }
            if let Some((pid, old_idx)) = r.old_parent {
                if !scratch.children_updated_ids.contains(&pid.0) {
                    merge_dirty_child(&mut scratch.dirty_children, pid, old_idx, old_idx + 1);
                    scratch.dirty_recompute.insert(pid.0);
                }
                if r.old_role == Role::TextRun {
                    scratch.dirty_recompute.insert(pid.0);
                    self.propagate_spoken_from(tree, Some(pid), scratch);
                }
                self.propagate_structure_from(tree, Some(pid), scratch);
            }
        }
        for &cid in &delta.detached_children {
            if self.cached.contains_key(&cid.0) {
                self.evict_subtree(tree, cid, scratch);
            }
        }
        for u in &delta.updated {
            if (u.bits & UPD_REPARENTED) != 0 {
                if self.cached.contains_key(&u.id.0) {
                    self.evict_subtree(tree, u.id, scratch);
                }
                if let Some((old_pid, old_idx)) = u.old_parent {
                    if !scratch.children_updated_ids.contains(&old_pid.0) {
                        merge_dirty_child(&mut scratch.dirty_children, old_pid, old_idx, old_idx + 1);
                        scratch.dirty_recompute.insert(old_pid.0);
                    }
                    self.propagate_structure_from(tree, Some(old_pid), scratch);
                }
            }
            if (u.bits & UPD_HIDDEN_TRUE) != 0 && u.id != root && u.id != new_focus {
                if self.cached.contains_key(&u.id.0) {
                    self.evict_subtree(tree, u.id, scratch);
                }
                if let Some((pid, idx)) = tree.entry(u.id).and_then(|e| e.parent()) {
                    merge_dirty_child(&mut scratch.dirty_children, pid, idx, idx + 1);
                    scratch.dirty_recompute.insert(pid.0);
                }
            }
        }

        // Step 2: Raw `focus_id()` changes (independent of host focus / active_descendant).
        if new_focus != old_focus {
            self.last_focus_id = Some(new_focus);
            for fid in [old_focus, new_focus] {
                if fid == root {
                    continue;
                }
                let Some(entry) = tree.entry(fid) else {
                    continue;
                };
                if entry.node.is_hidden() {
                    if fid == old_focus && self.cached.contains_key(&fid.0) {
                        self.evict_subtree(tree, fid, scratch);
                    }
                    if let Some((pid, idx)) = entry.parent() {
                        merge_dirty_child(&mut scratch.dirty_children, pid, idx, idx + 1);
                        scratch.dirty_recompute.insert(pid.0);
                        self.propagate_structure_from(tree, Some(pid), scratch);
                    }
                } else if self.cached.contains_key(&fid.0) {
                    scratch.dirty_recompute.insert(fid.0);
                    if entry.node.role() != Role::ScrollView
                        && !is_actionable_without_focus(&entry.node)
                    {
                        self.propagate_spoken_from(tree, entry.parent().map(|(p, _)| p), scratch);
                    }
                }
            }
        }

        // Step 3: Newly added nodes may resolve existing `labelled_by` references.
        for &aid in &delta.added {
            self.notify_label_dependents(tree, aid, scratch);
        }

        // Step 4: Queue updated nodes and upward ancestor dependencies.
        for u in &delta.updated {
            if (u.bits & UPD_LABEL_SOURCE) != 0 {
                self.notify_label_dependents(tree, u.id, scratch);
            }
            if (u.bits & UPD_CHILDREN) != 0 {
                merge_dirty_child(&mut scratch.dirty_children, u.id, u.child_diff_start, u.child_diff_end);
                if self.panes_by_id.len() > 1 {
                    self.panes_dirty = true;
                }
            }
            if (u.bits & UPD_HIDDEN_FALSE) != 0 && u.id != root {
                if let Some((pid, idx)) = tree.entry(u.id).and_then(|e| e.parent()) {
                    merge_dirty_child(&mut scratch.dirty_children, pid, idx, idx + 1);
                    scratch.dirty_recompute.insert(pid.0);
                }
            }
            if (u.bits & RECOMPUTE_MASK) != 0 {
                scratch.dirty_recompute.insert(u.id.0);
                let new_pid = tree.entry(u.id).and_then(|e| e.parent()).map(|(p, _)| p);
                if (u.bits & UPD_TEXT_RUN_ROLE) != 0 {
                    for pid in [new_pid, u.old_parent.map(|(p, _)| p)].into_iter().flatten() {
                        scratch.dirty_recompute.insert(pid.0);
                        let gp = tree.entry(pid).and_then(|e| e.parent()).map(|(p, _)| p);
                        self.propagate_spoken_from(tree, gp, scratch);
                    }
                }
                if (u.bits & UPD_STRUCTURE) != 0 {
                    self.propagate_structure_from(tree, new_pid, scratch);
                } else if (u.bits & UPD_COLLECTION_ATTR) != 0 {
                    self.propagate_collection_from(tree, new_pid, scratch);
                }
                if (u.bits & UPD_SPOKEN) != 0 {
                    self.propagate_spoken_from(tree, new_pid, scratch);
                }
            } else {
                if (u.bits & UPD_TRANSFORM) != 0 && self.cached.contains_key(&u.id.0) {
                    let Some(depth) = depth_of(tree, root, u.id) else {
                        return false;
                    };
                    scratch.dirty_transform.push((depth, u.id));
                }
                if (u.bits & UPD_BOUNDS) != 0 && self.entries_by_id.contains_key(&u.id.0) {
                    scratch.dirty_bounds.push(u.id);
                }
            }
        }

        // Step 5: Recompute dirty nodes strictly top-down (depth ascending, pre-order tie-break).
        let max_depth = tree.node_count();
        for &raw in &scratch.dirty_recompute {
            let id = NodeId(raw);
            let Some(depth) = depth_of_capped(tree, root, id, max_depth) else {
                continue;
            };
            scratch.ordered.push((depth, id));
        }
        if scratch.ordered.len() > 1 {
            let mut path_a = std::mem::take(&mut scratch.path_a);
            let mut path_b = std::mem::take(&mut scratch.path_b);
            scratch.ordered.sort_unstable_by(|a, b| {
                a.0.cmp(&b.0)
                    .then_with(|| cmp_preorder(tree, a.1, b.1, &mut path_a, &mut path_b))
            });
            scratch.path_a = path_a;
            scratch.path_b = path_b;
        }
        let ordered_len = scratch.ordered.len();
        for i in 0..ordered_len {
            let id = scratch.ordered[i].1;
            if !self.recompute_node(tree, id, None, true, scratch) {
                return false;
            }
        }

        // Step 6: Lightweight transform-only subtree cascades.
        if !scratch.dirty_transform.is_empty() {
            scratch.visited.clear();
            if scratch.dirty_transform.len() > 1 {
                scratch.dirty_transform.sort_unstable_by_key(|&(d, id)| (d, id.0));
            }
            let len = scratch.dirty_transform.len();
            for i in 0..len {
                let id = scratch.dirty_transform[i].1;
                if scratch.processed.contains(&id.0) || !scratch.visited.insert(id.0) {
                    continue;
                }
                self.update_transform_node(tree, id, scratch);
            }
        }

        // Step 7: O(1) bounds-only updates.
        for i in 0..scratch.dirty_bounds.len() {
            let id = scratch.dirty_bounds[i];
            if scratch.processed.contains(&id.0) {
                continue;
            }
            if let Some(c) = self.cached.get(&id.0)
                && let Some(node) = tree.entry(id).map(|e| &e.node)
                && let Some(entry) = self.entries_by_id.get_mut(&id.0)
            {
                scratch.stats.bump_visited();
                entry.bounds_px = node.bounds().map(|r| transform_rect_px(c.transform, r));
            }
        }

        // Step 8: Rebuild `pending_panes` in deterministic pre-order only when panes changed.
        if self.panes_dirty {
            self.panes_dirty = false;
            self.panes_changed_since_diff = true;
            self.pending_panes.clear();
            self.pending_panes.extend(
                self.panes_by_id
                    .iter()
                    .map(|(&raw, pane)| (NodeId(raw), pane.clone())),
            );
            if self.pending_panes.len() > 1 {
                let mut path_a = std::mem::take(&mut scratch.path_a);
                let mut path_b = std::mem::take(&mut scratch.path_b);
                self.pending_panes
                    .sort_unstable_by(|a, b| cmp_preorder(tree, a.0, b.0, &mut path_a, &mut path_b));
                scratch.path_a = path_a;
                scratch.path_b = path_b;
            }
        }
        true
    }

    fn notify_label_dependents(&self, tree: &A11yTree, target: NodeId, scratch: &mut IndexScratch) {
        let Some(refs) = self.labelled_by_rev.get(&target.0) else {
            return;
        };
        scratch.label_refs.clear();
        scratch.label_refs.extend_from_slice(refs);
        let len = scratch.label_refs.len();
        for i in 0..len {
            let ref_id = scratch.label_refs[i];
            scratch.dirty_recompute.insert(ref_id.0);
            let pid = tree.entry(ref_id).and_then(|e| e.parent()).map(|(p, _)| p);
            self.propagate_spoken_from(tree, pid, scratch);
        }
    }

    fn propagate_spoken_from(&self, tree: &A11yTree, mut cur: Option<NodeId>, scratch: &mut IndexScratch) {
        let root = self.last_root_id;
        while let Some(id) = cur {
            if Some(id) == root {
                break;
            }
            let Some(entry) = tree.entry(id) else {
                break;
            };
            let role = entry.node.role();
            if resets_grouping_scope(role) {
                break;
            }
            if is_grouping_role(role) {
                scratch.dirty_recompute.insert(id.0);
                break;
            }
            cur = entry.parent().map(|(p, _)| p);
        }
    }

    fn propagate_collection_from(&self, tree: &A11yTree, mut cur: Option<NodeId>, scratch: &mut IndexScratch) {
        let root = self.last_root_id;
        while let Some(id) = cur {
            let Some(entry) = tree.entry(id) else {
                break;
            };
            let role = entry.node.role();
            if is_collection_or_row(role) {
                scratch.dirty_recompute.insert(id.0);
            }
            if Some(id) == root || !is_collection_passthrough(role) {
                break;
            }
            cur = entry.parent().map(|(p, _)| p);
        }
    }

    fn propagate_structure_from(&self, tree: &A11yTree, start: Option<NodeId>, scratch: &mut IndexScratch) {
        let root = self.last_root_id;
        let mut cur = start;
        while let Some(id) = cur {
            let Some(entry) = tree.entry(id) else {
                break;
            };
            let role = entry.node.role();
            if Some(id) == root || !matches!(role, Role::GenericContainer | Role::TextRun) {
                scratch.dirty_recompute.insert(id.0);
                break;
            }
            cur = entry.parent().map(|(p, _)| p);
        }
        self.propagate_collection_from(tree, start, scratch);
        self.propagate_spoken_from(tree, start, scratch);
    }

    pub(super) fn evict_subtree(&mut self, tree: &A11yTree, root_id: NodeId, scratch: &mut IndexScratch) {
        scratch.evict_stack.clear();
        scratch.evict_stack.push(root_id);
        while let Some(id) = scratch.evict_stack.pop() {
            if self.cached.remove(&id.0).is_none() {
                continue;
            }
            if self.semantics_by_id.remove(&id.0).is_some() && self.node_to_vvid.contains_key(&id.0) {
                self.removed_ids.push(id);
            }
            self.entries_by_id.remove(&id.0);
            if self.panes_by_id.remove(&id.0).is_some() {
                self.panes_dirty = true;
            }
            self.clear_labelled_by(id);
            if let Some(entry) = tree.entry(id) {
                for &cid in entry.node.children() {
                    if self.cached.get(&cid.0).and_then(|c| c.parent) == Some(id) {
                        scratch.evict_stack.push(cid);
                    }
                }
            }
        }
    }

    fn recompute_node(
        &mut self,
        tree: &A11yTree,
        id: NodeId,
        ord_override: Option<i32>,
        allow_bubble: bool,
        scratch: &mut IndexScratch,
    ) -> bool {
        if !scratch.processed.insert(id.0) {
            return true;
        }
        let Some(entry) = tree.entry(id) else {
            return true;
        };
        let node = &entry.node;
        let is_root = Some(id) == self.last_root_id;
        let (parent, child_idx, parent_transform, in_group, collection_ctx, ordinal_in, pc_opt) =
            if is_root {
                (None, 0usize, Affine::IDENTITY, false, None, 0i32, None)
            } else {
                let Some((pid, cidx)) = entry.parent() else {
                    if self.cached.contains_key(&id.0) {
                        self.evict_subtree(tree, id, scratch);
                    }
                    return true;
                };
                let Some(pc) = self.cached.get(&pid.0).copied() else {
                    if self.cached.contains_key(&id.0) {
                        self.evict_subtree(tree, id, scratch);
                    }
                    return true;
                };
                let ord = ord_override.unwrap_or_else(|| self.resolve_ordinal_in(id));
                (Some(pid), cidx, pc.transform, pc.child_in_group, pc.child_collection_ctx, ord, Some(pc))
            };

        let is_focused = tree.focus_id() == id;
        if !is_root && !is_focused && node.is_hidden() {
            if self.cached.contains_key(&id.0) {
                self.evict_subtree(tree, id, scratch);
            }
            return true;
        }

        let Some(old) = self.cached.get(&id.0).copied() else {
            scratch.processed.remove(&id.0);
            let ord_before = if let (Some(pid), Some(pc)) = (parent, pc_opt) {
                let kids = tree.entry(pid).map_or(&[][..], |e| e.node.children());
                let base = if pc.fresh_child_ordinal {
                    0
                } else {
                    self.resolve_ordinal_after_self(pid)
                };
                self.ordinal_before_child(kids, pc.children_touch_ordinal, base, child_idx)
            } else {
                0
            };
            let mut ord = ord_before;
            let input = NodeInput {
                parent,
                parent_transform,
                in_group,
                is_root,
                collection_ctx,
                ordinal_in: ord,
            };
            if !self.walk_subtree(tree, id, child_idx, input, &mut ord, false, scratch) {
                return false;
            }
            if allow_bubble && let (Some(pid), Some(pc)) = (parent, pc_opt) {
                if !pc.children_touch_ordinal
                    && self.cached.get(&id.0).is_some_and(|c| c.touches_parent_ordinal())
                    && !self.mark_parent_children_touch(tree, pid, child_idx, ord_before, ord)
                {
                    return false;
                }
                if ord != ord_before
                    && !self.bubble_ordinal(tree, pid, child_idx + 1, ord, scratch)
                {
                    return false;
                }
            }
            return true;
        };

        let input = NodeInput {
            parent,
            parent_transform,
            in_group,
            is_root,
            collection_ctx,
            ordinal_in,
        };
        let mut new_c = self.compute_single_node(tree, id, node, input, false, scratch);
        new_c.full_preorder = old.full_preorder;
        let context_changed = old.transparent != new_c.transparent
            || old.child_in_group != new_c.child_in_group
            || old.child_collection_ctx != new_c.child_collection_ctx
            || old.fresh_child_ordinal != new_c.fresh_child_ordinal;
        let transform_changed = !affine_bits_eq(old.transform, new_c.transform);
        let dirty_range = scratch.dirty_children.get(&id.0).copied();
        let ord_changed_from_self =
            !new_c.fresh_child_ordinal && new_c.ordinal_after_self != old.ordinal_after_self;

        if context_changed {
            self.cached.insert(id.0, new_c);
            let mut child_ord = if new_c.fresh_child_ordinal {
                0
            } else {
                new_c.ordinal_after_self
            };
            let mut any_touch = false;
            for (i, &cid) in node.children().iter().enumerate() {
                let c_input = NodeInput::child(id, new_c, child_ord);
                if !self.walk_subtree(tree, cid, i, c_input, &mut child_ord, false, scratch) {
                    return false;
                }
                if self.cached.get(&cid.0).is_some_and(|c| c.touches_parent_ordinal()) {
                    any_touch = true;
                }
            }
            new_c.children_touch_ordinal = any_touch;
            new_c.ordinal_out = if new_c.fresh_child_ordinal {
                new_c.ordinal_after_self
            } else {
                child_ord
            };
        } else if let Some((start, end)) = dirty_range {
            if transform_changed {
                self.propagate_transform_children(tree, id, new_c.transform, scratch);
            }
            new_c.children_touch_ordinal = old.children_touch_ordinal;
            self.cached.insert(id.0, new_c);
            let kids = node.children();
            let eff_start = if ord_changed_from_self && old.children_touch_ordinal {
                0
            } else {
                start.min(kids.len())
            };
            let clamped_end = end.min(kids.len());
            let base_ord = if new_c.fresh_child_ordinal {
                0
            } else {
                new_c.ordinal_after_self
            };
            let ord_at_start =
                self.ordinal_before_child(kids, old.children_touch_ordinal, base_ord, eff_start);
            let mut ord = ord_at_start;
            let was_touch = old.children_touch_ordinal;
            let mut first_touch_idx: Option<usize> = None;
            let mut broke = false;
            for (i, &cid) in kids.iter().enumerate().skip(eff_start) {
                let Some(ce) = tree.entry(cid) else {
                    continue;
                };
                if ce.parent() != Some((id, i)) {
                    return false;
                }
                let c_focused = tree.focus_id() == cid;
                if !c_focused && ce.node.is_hidden() {
                    if self.cached.contains_key(&cid.0) {
                        self.evict_subtree(tree, cid, scratch);
                    }
                    continue;
                }
                if i >= clamped_end {
                    if !was_touch && first_touch_idx.is_none() {
                        broke = true;
                        break;
                    }
                    if let Some(cc) = self.cached.get(&cid.0).copied()
                        && cc.parent == Some(id)
                    {
                        if first_touch_idx.is_none() && cc.ordinal_in == ord {
                            broke = true;
                            break;
                        }
                        if first_touch_idx.is_some() {
                            if let Some(cm) = self.cached.get_mut(&cid.0) {
                                cm.ordinal_in = ord;
                                cm.ordinal_after_self = ord;
                                cm.ordinal_out = ord;
                            }
                            continue;
                        }
                        let Some(next_ord) = self.shift_ordinal(tree, cid, ord, scratch) else {
                            return false;
                        };
                        ord = next_ord;
                        continue;
                    }
                }
                if let Some(cc) = self.cached.get(&cid.0).copied()
                    && cc.parent == Some(id)
                {
                    if scratch.dirty_recompute.contains(&cid.0) {
                        if !self.recompute_node(tree, cid, Some(ord), false, scratch) {
                            return false;
                        }
                        if let Some(uc) = self.cached.get(&cid.0).copied() {
                            ord = uc.ordinal_out;
                            if !was_touch && uc.touches_parent_ordinal() && first_touch_idx.is_none() {
                                first_touch_idx = Some(i);
                            }
                        }
                    } else if affine_bits_eq(cc.parent_transform, new_c.transform)
                        && cc.in_group == new_c.child_in_group
                        && cc.collection_ctx == new_c.child_collection_ctx
                    {
                        if was_touch {
                            let Some(next_ord) = self.shift_ordinal(tree, cid, ord, scratch) else {
                                return false;
                            };
                            ord = next_ord;
                        } else if first_touch_idx.is_some() {
                            if let Some(cm) = self.cached.get_mut(&cid.0) {
                                cm.ordinal_in = ord;
                                cm.ordinal_after_self = ord;
                                cm.ordinal_out = ord;
                            }
                        }
                    } else {
                        let c_input = NodeInput::child(id, new_c, ord);
                        if !self.walk_subtree(tree, cid, i, c_input, &mut ord, false, scratch) {
                            return false;
                        }
                        if !was_touch
                            && self.cached.get(&cid.0).is_some_and(|c| c.touches_parent_ordinal())
                            && first_touch_idx.is_none()
                        {
                            first_touch_idx = Some(i);
                        }
                    }
                } else {
                    let c_input = NodeInput::child(id, new_c, ord);
                    if !self.walk_subtree(tree, cid, i, c_input, &mut ord, false, scratch) {
                        return false;
                    }
                    if !was_touch
                        && self.cached.get(&cid.0).is_some_and(|c| c.touches_parent_ordinal())
                        && first_touch_idx.is_none()
                    {
                        first_touch_idx = Some(i);
                    }
                }
            }
            if let Some(first_i) = first_touch_idx {
                if !new_c.fresh_child_ordinal {
                    return false;
                }
                for &prev in &kids[..first_i] {
                    if let Some(pm) = self.cached.get_mut(&prev.0) {
                        pm.ordinal_in = ord_at_start;
                        pm.ordinal_after_self = ord_at_start;
                        pm.ordinal_out = ord_at_start;
                    }
                }
                new_c.children_touch_ordinal = true;
            }
            new_c.ordinal_out = if new_c.fresh_child_ordinal {
                new_c.ordinal_after_self
            } else if broke {
                old.ordinal_out
            } else {
                ord
            };
        } else {
            new_c.children_touch_ordinal = old.children_touch_ordinal;
            if transform_changed {
                self.propagate_transform_children(tree, id, new_c.transform, scratch);
            }
            if ord_changed_from_self && old.children_touch_ordinal {
                let mut ord = new_c.ordinal_after_self;
                let mut broke = false;
                for &cid in node.children() {
                    let Some(cc) = self.cached.get(&cid.0) else {
                        continue;
                    };
                    if cc.parent != Some(id) {
                        continue;
                    }
                    if cc.ordinal_in == ord {
                        broke = true;
                        break;
                    }
                    let Some(next_ord) = self.shift_ordinal(tree, cid, ord, scratch) else {
                        return false;
                    };
                    ord = next_ord;
                }
                new_c.ordinal_out = if broke { old.ordinal_out } else { ord };
            } else if ord_changed_from_self {
                new_c.ordinal_out = new_c.ordinal_after_self;
            } else {
                new_c.ordinal_out = old.ordinal_out;
            }
        }

        self.cached.insert(id.0, new_c);
        if allow_bubble && let Some(pid) = parent {
            if !old.touches_parent_ordinal()
                && new_c.touches_parent_ordinal()
                && !self.mark_parent_children_touch(tree, pid, child_idx, ordinal_in, new_c.ordinal_out)
            {
                return false;
            }
            if new_c.ordinal_out != old.ordinal_out
                && !self.bubble_ordinal(tree, pid, child_idx + 1, new_c.ordinal_out, scratch)
            {
                return false;
            }
        }
        true
    }

    fn update_transform_node(&mut self, tree: &A11yTree, id: NodeId, scratch: &mut IndexScratch) {
        let Some(c) = self.cached.get(&id.0).copied() else {
            return;
        };
        let parent_tf = c
            .parent
            .and_then(|pid| self.cached.get(&pid.0))
            .map_or(Affine::IDENTITY, |p| p.transform);
        self.propagate_transform_subtree(tree, id, parent_tf, true, scratch);
    }

    fn propagate_transform_children(
        &mut self,
        tree: &A11yTree,
        pid: NodeId,
        parent_tf: Affine,
        scratch: &mut IndexScratch,
    ) {
        let Some(pe) = tree.entry(pid) else {
            return;
        };
        for &cid in pe.node.children() {
            if self.cached.get(&cid.0).and_then(|c| c.parent) == Some(pid) {
                scratch.visited.insert(cid.0);
                self.propagate_transform_subtree(tree, cid, parent_tf, false, scratch);
            }
        }
    }

    fn propagate_transform_subtree(
        &mut self,
        tree: &A11yTree,
        id: NodeId,
        parent_tf: Affine,
        force: bool,
        scratch: &mut IndexScratch,
    ) {
        let Some(mut c) = self.cached.get(&id.0).copied() else {
            return;
        };
        let Some(node) = tree.entry(id).map(|e| &e.node) else {
            return;
        };
        let new_tf = match node.transform() {
            Some(local) => mul_affine(parent_tf, *local),
            None => parent_tf,
        };
        if !force && affine_bits_eq(c.parent_transform, parent_tf) && affine_bits_eq(c.transform, new_tf) {
            return;
        }
        scratch.stats.bump_visited();
        c.parent_transform = parent_tf;
        let changed = !affine_bits_eq(c.transform, new_tf);
        c.transform = new_tf;
        self.cached.insert(id.0, c);
        if (changed || force)
            && !c.is_root
            && let Some(entry) = self.entries_by_id.get_mut(&id.0)
        {
            entry.bounds_px = node.bounds().map(|r| transform_rect_px(new_tf, r));
        }
        if changed || force {
            self.propagate_transform_children(tree, id, new_tf, scratch);
        }
    }
}

fn merge_dirty_child(map: &mut FxHashMap<u64, (usize, usize)>, pid: NodeId, start: usize, end: usize) {
    map.entry(pid.0)
        .and_modify(|range| {
            range.0 = range.0.min(start);
            range.1 = range.1.max(end);
        })
        .or_insert((start, end));
}

#[inline]
fn depth_of(tree: &A11yTree, root: NodeId, id: NodeId) -> Option<usize> {
    depth_of_capped(tree, root, id, tree.node_count())
}

fn depth_of_capped(tree: &A11yTree, root: NodeId, mut cur: NodeId, cap: usize) -> Option<usize> {
    let mut depth = 0usize;
    while cur != root {
        let (pid, _) = tree.entry(cur)?.parent()?;
        depth += 1;
        if depth > cap {
            return None;
        }
        cur = pid;
    }
    Some(depth)
}
