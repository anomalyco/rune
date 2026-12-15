//! Zero-allocation reusable transaction scratch engine (`TxScratch`, `TreeTx`) for in-place
//! [`A11yTree`] updates.

#![forbid(unsafe_code)]

use std::collections::VecDeque;

use rune_core::fx::{FxHashMap, FxHashSet};

use crate::model::{Node, NodeId, UpdateKind};
use crate::roles::Role;

use super::{A11yTree, BridgeChangeHandler, ChangeFlags, NodeEntry, NodeRef, TreeView};

/// How detached child subtrees are pruned during [`A11yTree::transact`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetachMode {
    /// Automatically detects removed subtrees by diffing old vs. new children on updated parents
    /// and running a BFS detach sweep (used by [`A11yTree::apply_update`]).
    Auto,
    /// Caller explicitly removes unmounted nodes in `O(unmounted)` via [`TreeTx::remove_known`]
    /// (used by Rune's incremental runtime walk and scroll fast path).
    Explicit,
}

/// Summary returned by [`TreeTx::upsert`] so callers can track structural and movement flags
/// without probing the tree a second time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UpsertOutcome {
    pub inserted: bool,
    pub changed: bool,
    pub structure_changed: bool,
    pub moved: bool,
}

/// Persistent reusable transaction buffers stored on [`A11yTree`] so steady-state incremental
/// updates allocate zero delta maps or child-list clones.
#[derive(Default, Debug)]
pub(super) struct TxScratch {
    pub(super) old_overrides: FxHashMap<NodeId, Option<NodeEntry>>,
    pub(super) old_parent_overrides: FxHashMap<NodeId, Option<(NodeId, usize)>>,
    added: Vec<NodeId>,
    removed: Vec<NodeId>,
    updated: Vec<(NodeId, ChangeFlags)>,
    updated_idx: FxHashMap<NodeId, usize>,
    relink_parents: Vec<NodeId>,
    old_children_to_prune: Vec<(NodeId, usize, usize)>,
    child_ids: Vec<NodeId>,
    detach_queue: VecDeque<NodeId>,
    cur_children_set: FxHashSet<NodeId>,
    link_stack: Vec<NodeId>,
}

impl TxScratch {
    pub(super) fn clear(&mut self) {
        self.old_overrides.clear();
        self.old_parent_overrides.clear();
        self.added.clear();
        self.removed.clear();
        self.updated.clear();
        self.updated_idx.clear();
        self.relink_parents.clear();
        self.old_children_to_prune.clear();
        self.child_ids.clear();
        self.detach_queue.clear();
        self.cur_children_set.clear();
        self.link_stack.clear();
    }

    pub(super) fn heap_bytes(&self) -> usize {
        self.old_overrides.capacity() * core::mem::size_of::<(NodeId, Option<NodeEntry>)>()
            + self.old_parent_overrides.capacity()
                * core::mem::size_of::<(NodeId, Option<(NodeId, usize)>)>()
            + self.added.capacity() * core::mem::size_of::<NodeId>()
            + self.removed.capacity() * core::mem::size_of::<NodeId>()
            + self.updated.capacity() * core::mem::size_of::<(NodeId, ChangeFlags)>()
            + self.updated_idx.capacity() * core::mem::size_of::<(NodeId, usize)>()
            + self.relink_parents.capacity() * core::mem::size_of::<NodeId>()
            + self.old_children_to_prune.capacity() * core::mem::size_of::<(NodeId, usize, usize)>()
            + self.child_ids.capacity() * core::mem::size_of::<NodeId>()
            + self.detach_queue.capacity() * core::mem::size_of::<NodeId>()
            + self.cur_children_set.capacity() * core::mem::size_of::<NodeId>()
            + self.link_stack.capacity() * core::mem::size_of::<NodeId>()
    }

    pub(super) fn shrink_if_oversized(&mut self) {
        const MAP_CAP: usize = 64;
        const VEC_CAP: usize = 128;
        if self.old_overrides.capacity() > MAP_CAP {
            self.old_overrides.shrink_to(MAP_CAP);
        }
        if self.old_parent_overrides.capacity() > MAP_CAP {
            self.old_parent_overrides.shrink_to(MAP_CAP);
        }
        if self.updated_idx.capacity() > MAP_CAP {
            self.updated_idx.shrink_to(MAP_CAP);
        }
        if self.cur_children_set.capacity() > MAP_CAP {
            self.cur_children_set.shrink_to(MAP_CAP);
        }
        if self.added.capacity() > VEC_CAP {
            self.added.shrink_to(VEC_CAP);
        }
        if self.removed.capacity() > VEC_CAP {
            self.removed.shrink_to(VEC_CAP);
        }
        if self.updated.capacity() > VEC_CAP {
            self.updated.shrink_to(VEC_CAP);
        }
        if self.relink_parents.capacity() > VEC_CAP {
            self.relink_parents.shrink_to(VEC_CAP);
        }
        if self.old_children_to_prune.capacity() > VEC_CAP {
            self.old_children_to_prune.shrink_to(VEC_CAP);
        }
        if self.child_ids.capacity() > VEC_CAP {
            self.child_ids.shrink_to(VEC_CAP);
        }
        if self.detach_queue.capacity() > VEC_CAP {
            self.detach_queue.shrink_to(VEC_CAP);
        }
        if self.link_stack.capacity() > VEC_CAP {
            self.link_stack.shrink_to(VEC_CAP);
        }
    }
}

/// Active in-place mutation handle passed to [`A11yTree::transact`].
pub struct TreeTx<'a> {
    nodes: &'a mut FxHashMap<NodeId, NodeEntry>,
    node_heap_bytes: &'a mut usize,
    tx: &'a mut TxScratch,
    kind: UpdateKind,
    detach_mode: DetachMode,
}

impl<'a> TreeTx<'a> {
    #[inline]
    pub fn entry(&self, id: NodeId) -> Option<&NodeEntry> {
        self.nodes.get(&id)
    }

    #[inline]
    pub fn contains_node(&self, id: NodeId) -> bool {
        self.nodes.contains_key(&id)
    }

    #[inline]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Updates `pass` on an unchanged kept node in `O(1)`. Returns `true` if `id` exists.
    #[inline]
    pub fn mark_pass(&mut self, id: NodeId, pass: u32) -> bool {
        if let Some(entry) = self.nodes.get_mut(&id) {
            entry.pass = pass;
            true
        } else {
            false
        }
    }

    /// Updates `print` (and optionally `pass`) on an unchanged node in `O(1)`.
    #[inline]
    pub fn set_print(&mut self, id: NodeId, print: u64) -> bool {
        if let Some(entry) = self.nodes.get_mut(&id) {
            entry.print = print;
            true
        } else {
            false
        }
    }

    /// Updates both `print` and `pass` on an unchanged node in `O(1)`.
    #[inline]
    pub fn set_print_and_pass(&mut self, id: NodeId, print: u64, pass: u32) -> bool {
        if let Some(entry) = self.nodes.get_mut(&id) {
            entry.print = print;
            entry.pass = pass;
            true
        } else {
            false
        }
    }

    /// Inserts or replaces `id` in place.
    ///
    /// When `skip_if_equal` is `true` and `entry.node == node`, updates `entry.print` and
    /// `entry.pass` in place and returns `changed: false` without diffing, cloning, or emitting
    /// any change callback.
    pub fn upsert(
        &mut self,
        id: NodeId,
        node: Node,
        print: u64,
        pass: u32,
        skip_if_equal: bool,
    ) -> UpsertOutcome {
        if let Some(entry) = self.nodes.get_mut(&id) {
            if skip_if_equal && entry.node == node {
                entry.print = print;
                entry.pass = pass;
                return UpsertOutcome::default();
            }
            let new_bytes = node.heap_bytes();
            let old_bytes = entry.heap_bytes();
            *self.node_heap_bytes = *self.node_heap_bytes - old_bytes + new_bytes;

            let prev_node = core::mem::replace(&mut entry.node, node);
            let prev_print = core::mem::replace(&mut entry.print, print);
            let prev_pass = core::mem::replace(&mut entry.pass, pass);
            let prev_parent = entry.parent();

            let kids_changed = prev_node.children() != entry.node.children();
            let moved = prev_node.bounds() != entry.node.bounds()
                || prev_node.transform() != entry.node.transform();
            if kids_changed {
                self.tx.relink_parents.push(id);
                if self.detach_mode == DetachMode::Auto {
                    let start = self.tx.child_ids.len();
                    self.tx.child_ids.extend_from_slice(prev_node.children());
                    let len = self.tx.child_ids.len() - start;
                    self.tx.old_children_to_prune.push((id, start, len));
                }
            }
            let scrolled_only = self.kind == UpdateKind::ScrolledOnly;
            let flags = if scrolled_only
                && !kids_changed
                && prev_node.role() == entry.node.role()
                && prev_node.flags() == entry.node.flags()
                && prev_node.action_mask() == entry.node.action_mask()
                && prev_node.child_action_mask() == entry.node.child_action_mask()
                && prev_node.label() == entry.node.label()
                && prev_node.value() == entry.node.value()
                && prev_node.text_direction() == entry.node.text_direction()
                && prev_node.text_run_ref() == entry.node.text_run_ref()
            {
                ChangeFlags::BOUNDS_OR_TRANSFORM.union(ChangeFlags::NUMERIC_OR_SCROLL)
            } else {
                diff_node(&prev_node, &entry.node)
            };
            self.tx.old_overrides.entry(id).or_insert_with(|| {
                let mut prev_entry = NodeEntry::new(prev_node, prev_print, prev_pass);
                prev_entry.set_parent(prev_parent);
                Some(prev_entry)
            });
            if !flags.is_empty() {
                if let Some(&idx) = self.tx.updated_idx.get(&id) {
                    self.tx.updated[idx].1 = self.tx.updated[idx].1.union(flags);
                } else if self.tx.old_overrides.get(&id).is_some_and(Option::is_some) {
                    self.tx.updated_idx.insert(id, self.tx.updated.len());
                    self.tx.updated.push((id, flags));
                }
            }
            UpsertOutcome {
                inserted: false,
                changed: true,
                structure_changed: kids_changed,
                moved,
            }
        } else {
            *self.node_heap_bytes += node.heap_bytes();
            self.nodes.insert(id, NodeEntry::new(node, print, pass));
            self.tx.old_overrides.entry(id).or_insert(None);
            self.tx.added.push(id);
            UpsertOutcome {
                inserted: true,
                changed: true,
                structure_changed: true,
                moved: false,
            }
        }
    }

    /// Removes an explicitly known unmounted node in `O(1)` without cloning it, stashing its
    /// pre-transaction state for `BridgeChangeHandler::node_removed`.
    pub fn remove_known(&mut self, id: NodeId) -> bool {
        let Some(mut rem_entry) = self.nodes.remove(&id) else {
            return false;
        };
        *self.node_heap_bytes -= rem_entry.heap_bytes();
        let was_in_old = match self.tx.old_overrides.get(&id) {
            Some(Some(_)) => true,
            Some(None) => false,
            None => {
                if let Some(orig_parent) = self.tx.old_parent_overrides.get(&id).copied() {
                    rem_entry.set_parent(orig_parent);
                }
                self.tx.old_overrides.insert(id, Some(rem_entry));
                true
            }
        };
        if was_in_old {
            self.tx.removed.push(id);
        }
        true
    }

    /// Fallback sweep removing any node whose `pass != keep_pass`, invoking `on_removed(id)` for
    /// each removed node.
    pub fn retain_pass(&mut self, keep_pass: u32, mut on_removed: impl FnMut(NodeId)) -> bool {
        let start = self.tx.child_ids.len();
        for (&id, entry) in self.nodes.iter() {
            if entry.pass != keep_pass {
                self.tx.child_ids.push(id);
            }
        }
        let end = self.tx.child_ids.len();
        if start == end {
            return false;
        }
        for idx in start..end {
            let id = self.tx.child_ids[idx];
            if self.remove_known(id) {
                on_removed(id);
            }
        }
        self.tx.child_ids.truncate(start);
        true
    }
}

struct TxRollbackGuard<'a> {
    nodes: &'a mut FxHashMap<NodeId, NodeEntry>,
    node_heap_bytes: &'a mut usize,
    tx: &'a mut TxScratch,
    committed: bool,
}

impl Drop for TxRollbackGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            // Roll back all node mutations recorded in `old_overrides` so a panicking transaction
            // body never leaves unlinked parent pointers, divergent `node_heap_bytes`, or dirty
            // scratch buffers.
            for (id, prev) in self.tx.old_overrides.drain() {
                match prev {
                    Some(prev_entry) => {
                        let prev_bytes = prev_entry.heap_bytes();
                        if let Some(cur) = self.nodes.insert(id, prev_entry) {
                            *self.node_heap_bytes = *self.node_heap_bytes - cur.heap_bytes() + prev_bytes;
                        } else {
                            *self.node_heap_bytes += prev_bytes;
                        }
                    }
                    None => {
                        if let Some(cur) = self.nodes.remove(&id) {
                            *self.node_heap_bytes -= cur.heap_bytes();
                        }
                    }
                }
            }
            for (id, prev_parent) in self.tx.old_parent_overrides.drain() {
                if let Some(entry) = self.nodes.get_mut(&id) {
                    entry.set_parent(prev_parent);
                }
            }
        }
        self.tx.clear();
    }
}

struct ScratchClearGuard<'a>(&'a mut TxScratch);

impl Drop for ScratchClearGuard<'_> {
    fn drop(&mut self) {
        self.0.clear();
    }
}

impl A11yTree {
    /// Executes an in-place transaction on `self` using reusable [`TxScratch`] buffers and
    /// delivers all `BridgeChangeHandler` callbacks over the pre/post views before clearing the
    /// scratch buffers in place.
    pub fn transact<H: BridgeChangeHandler + ?Sized>(
        &mut self,
        kind: UpdateKind,
        detach_mode: DetachMode,
        focus: NodeId,
        body: impl FnOnce(&mut TreeTx<'_>),
        handler: &mut H,
    ) {
        self.tx.clear();
        let old_root = self.root_id;
        let old_focus_id = self.focus_id;
        let old_host_focused = self.is_host_focused;

        {
            let mut guard = TxRollbackGuard {
                nodes: &mut self.nodes,
                node_heap_bytes: &mut self.node_heap_bytes,
                tx: &mut self.tx,
                committed: false,
            };
            {
                let mut tree_tx = TreeTx {
                    nodes: guard.nodes,
                    node_heap_bytes: guard.node_heap_bytes,
                    tx: guard.tx,
                    kind,
                    detach_mode,
                };
                body(&mut tree_tx);
            }

            // Re-link parents for updated parents and newly added parents using `tx.child_ids` as a
            // reusable scratch slice (zero `Box<[NodeId]>` allocations), rejecting root back-edges
            // and ancestor cycles before mutating live parent pointers.
            let relink_count = guard.tx.relink_parents.len();
            let added_count = guard.tx.added.len();
            for i in 0..relink_count {
                let parent_id = guard.tx.relink_parents[i];
                relink_parent(guard.nodes, old_root, guard.tx, parent_id);
            }
            for i in 0..added_count {
                let parent_id = guard.tx.added[i];
                relink_parent(guard.nodes, old_root, guard.tx, parent_id);
            }

            if detach_mode == DetachMode::Auto && !guard.tx.old_children_to_prune.is_empty() {
                prune_detached(guard.nodes, guard.node_heap_bytes, guard.tx);
            }

            // Emit TextRun updates before their parent TextInput with zero heap allocation
            // (`sort_unstable_by_key`) so macOS EventGenerator records text_changed hints first.
            let nodes_ref = &*guard.nodes;
            guard.tx.updated.sort_unstable_by_key(|&(id, _)| {
                usize::from(nodes_ref.get(&id).is_none_or(|e| e.node.role() != Role::TextRun))
            });

            // Disarm rollback while keeping `tx` populated for `TreeView::Delta` callback dispatch.
            guard.committed = true;
            core::mem::forget(guard);
        }

        // Guarantee `self.tx` is cleared even if `handler` unwinds.
        self.focus_id = focus;
        {
            let old_view = TreeView::Delta {
                live: self,
                overrides: &self.tx.old_overrides,
                parent_overrides: &self.tx.old_parent_overrides,
                root_id: old_root,
                focus_id: old_focus_id,
                is_host_focused: old_host_focused,
            };
            let new_view = TreeView::Live(self);

            let mut dispatch = || {
                for &id in &self.tx.added {
                    if let Some(node) = new_view.node_by_id(id) {
                        handler.node_added(&node);
                    }
                }
                for &id in &self.tx.removed {
                    if let Some(old_node) = old_view.node_by_id(id) {
                        handler.node_removed(&old_node);
                    }
                }
                for &(id, flags) in &self.tx.updated {
                    if let (Some(old_node), Some(new_node)) =
                        (old_view.node_by_id(id), new_view.node_by_id(id))
                    {
                        handler.node_updated(&old_node, &new_node, flags);
                    }
                }
                emit_focus_change(
                    old_view,
                    new_view,
                    |id| {
                        self.tx.updated_idx.contains_key(&id)
                            || matches!(self.tx.old_overrides.get(&id), Some(None))
                            || !self.nodes.contains_key(&id)
                    },
                    handler,
                );
            };
            let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut dispatch));
            let _clear_guard = ScratchClearGuard(&mut self.tx);
            if let Err(payload) = unwind {
                drop(_clear_guard);
                std::panic::resume_unwind(payload);
            }
        }
    }
}

/// Returns whether linking `child_id` under `parent_id` would create a root back-edge, self-loop,
/// or ancestor cycle in the live parent-pointer graph.
fn would_create_parent_cycle(
    nodes: &FxHashMap<NodeId, NodeEntry>,
    root_id: NodeId,
    parent_id: NodeId,
    child_id: NodeId,
) -> bool {
    if child_id == root_id || child_id == parent_id {
        return true;
    }
    let mut cur = nodes.get(&parent_id).and_then(|e| e.parent().map(|(p, _)| p));
    let mut steps = 0usize;
    let limit = nodes.len();
    while let Some(anc) = cur {
        if anc == child_id {
            return true;
        }
        steps += 1;
        if steps > limit {
            return true;
        }
        cur = nodes.get(&anc).and_then(|e| e.parent().map(|(p, _)| p));
    }
    false
}

fn relink_parent(
    nodes: &mut FxHashMap<NodeId, NodeEntry>,
    root_id: NodeId,
    tx: &mut TxScratch,
    parent_id: NodeId,
) {
    let start = tx.child_ids.len();
    if let Some(e) = nodes.get(&parent_id) {
        let kids = e.node.children();
        if kids.is_empty() {
            return;
        }
        tx.child_ids.extend_from_slice(kids);
    } else {
        return;
    }
    let end = tx.child_ids.len();
    for (idx, pos) in (start..end).enumerate() {
        let child_id = tx.child_ids[pos];
        if would_create_parent_cycle(nodes, root_id, parent_id, child_id) {
            continue;
        }
        if let Some(child_entry) = nodes.get_mut(&child_id) {
            let new_parent = Some((parent_id, idx));
            let old_parent = child_entry.parent();
            if old_parent != new_parent {
                let old_parent_id = old_parent.map(|(p, _)| p);
                if !tx.old_overrides.contains_key(&child_id) {
                    tx.old_parent_overrides.entry(child_id).or_insert(old_parent);
                }
                child_entry.set_parent(new_parent);
                if old_parent_id != Some(parent_id)
                    && !matches!(tx.old_overrides.get(&child_id), Some(None))
                {
                    if let Some(&u_idx) = tx.updated_idx.get(&child_id) {
                        tx.updated[u_idx].1 = tx.updated[u_idx].1.union(ChangeFlags::RELATIONS_OR_META);
                    } else {
                        tx.updated_idx.insert(child_id, tx.updated.len());
                        tx.updated.push((child_id, ChangeFlags::RELATIONS_OR_META));
                    }
                }
            }
        }
    }
    tx.child_ids.truncate(start);
}
fn prune_detached(
    nodes: &mut FxHashMap<NodeId, NodeEntry>,
    node_heap_bytes: &mut usize,
    tx: &mut TxScratch,
) {
    for &(parent_id, start, len) in &tx.old_children_to_prune {
        let cur_children = nodes
            .get(&parent_id)
            .map(|e| e.node.children())
            .unwrap_or(&[]);
        let use_set = cur_children.len() > 8;
        if use_set {
            tx.cur_children_set.clear();
            tx.cur_children_set.extend(cur_children.iter().copied());
        }
        for &old_child in &tx.child_ids[start..start + len] {
            let still_present = if use_set {
                tx.cur_children_set.contains(&old_child)
            } else {
                cur_children.contains(&old_child)
            };
            if !still_present
                && nodes
                    .get(&old_child)
                    .is_some_and(|e| e.parent().map(|(p, _)| p) == Some(parent_id))
            {
                tx.detach_queue.push_back(old_child);
            }
        }
    }

    while let Some(rem_id) = tx.detach_queue.pop_front() {
        if let Some(mut rem_entry) = nodes.remove(&rem_id) {
            *node_heap_bytes -= rem_entry.heap_bytes();
            for &child_id in rem_entry.node.children() {
                if nodes
                    .get(&child_id)
                    .is_some_and(|e| e.parent().map(|(p, _)| p) == Some(rem_id))
                {
                    tx.detach_queue.push_back(child_id);
                }
            }
            let was_in_old = match tx.old_overrides.get(&rem_id) {
                Some(Some(_)) => true,
                Some(None) => false,
                None => {
                    if let Some(orig_parent) = tx.old_parent_overrides.get(&rem_id).copied() {
                        rem_entry.set_parent(orig_parent);
                    }
                    tx.old_overrides.insert(rem_id, Some(rem_entry));
                    true
                }
            };
            if was_in_old {
                tx.removed.push(rem_id);
            }
        }
    }
}

pub(super) fn emit_focus_change<H: BridgeChangeHandler + ?Sized>(
    old_view: TreeView<'_>,
    new_view: TreeView<'_>,
    already_emitted: impl Fn(NodeId) -> bool,
    handler: &mut H,
) {
    let (old_focus, new_focus) = (old_view.focus(), new_view.focus());
    let (old_id, new_id) = (
        old_focus.as_ref().map(NodeRef::id),
        new_focus.as_ref().map(NodeRef::id),
    );
    if old_id == new_id {
        return;
    }
    for id in [old_id, new_id].into_iter().flatten() {
        if !already_emitted(id)
            && let (Some(o), Some(n)) = (old_view.node_by_id(id), new_view.node_by_id(id))
        {
            handler.node_updated(&o, &n, ChangeFlags::SELECTION_OR_STATE);
        }
    }
    handler.focus_moved(old_focus.as_ref(), new_focus.as_ref());
}

pub(super) fn link_parents(
    nodes: &mut FxHashMap<NodeId, NodeEntry>,
    root_id: NodeId,
    tx: &mut TxScratch,
) {
    tx.link_stack.clear();
    tx.child_ids.clear();
    tx.link_stack.push(root_id);
    while let Some(parent_id) = tx.link_stack.pop() {
        let start = tx.child_ids.len();
        if let Some(e) = nodes.get(&parent_id) {
            let kids = e.node.children();
            if kids.is_empty() {
                continue;
            }
            tx.child_ids.extend_from_slice(kids);
        } else {
            continue;
        }
        let end = tx.child_ids.len();
        for (idx, pos) in (start..end).enumerate() {
            let child_id = tx.child_ids[pos];
            if child_id != root_id
                && let Some(child_entry) = nodes.get_mut(&child_id)
                && child_entry.parent().is_none()
            {
                child_entry.set_parent(Some((parent_id, idx)));
                tx.link_stack.push(child_id);
            }
        }
        tx.child_ids.truncate(start);
    }
}
pub(super) fn diff_node(old: &Node, new: &Node) -> ChangeFlags {
    let mut f = 0u32;
    if old.role() != new.role()
        || old.flags() != new.flags()
        || old.action_mask() != new.action_mask()
        || old.child_action_mask() != new.child_action_mask()
    {
        f |= ChangeFlags::ROLE_OR_FLAGS.0;
    }
    if old.children() != new.children() {
        f |= ChangeFlags::CHILDREN.0;
    }
    if old.label() != new.label() || old.value() != new.value() {
        f |= ChangeFlags::TEXT_OR_VALUE.0;
    }
    if old.bounds() != new.bounds() {
        f |= ChangeFlags::BOUNDS_OR_TRANSFORM.0;
    }
    if old.is_expanded() != new.is_expanded() || old.is_selected() != new.is_selected() {
        f |= ChangeFlags::SELECTION_OR_STATE.0;
    }
    if old.text_run_ref() != new.text_run_ref() {
        f |= ChangeFlags::TEXT_RUN.0;
    }
    if old.text_direction() != new.text_direction() {
        f |= ChangeFlags::RELATIONS_OR_META.0;
    }
    match (old.more_ref(), new.more_ref()) {
        (None, None) => {}
        (a, b) if a == b => {}
        _ => {
            if old.transform() != new.transform() {
                f |= ChangeFlags::BOUNDS_OR_TRANSFORM.0;
            }
            if old.scroll_x() != new.scroll_x()
                || old.scroll_x_min() != new.scroll_x_min()
                || old.scroll_x_max() != new.scroll_x_max()
                || old.scroll_y() != new.scroll_y()
                || old.scroll_y_min() != new.scroll_y_min()
                || old.scroll_y_max() != new.scroll_y_max()
                || old.numeric_value() != new.numeric_value()
                || old.min_numeric_value() != new.min_numeric_value()
                || old.max_numeric_value() != new.max_numeric_value()
                || old.numeric_value_step() != new.numeric_value_step()
                || old.numeric_value_jump() != new.numeric_value_jump()
            {
                f |= ChangeFlags::NUMERIC_OR_SCROLL.0;
            }
            if old.description() != new.description()
                || old.placeholder() != new.placeholder()
                || old.tooltip() != new.tooltip()
                || old.url() != new.url()
                || old.role_description() != new.role_description()
                || old.state_description() != new.state_description()
                || old.braille_label() != new.braille_label()
                || old.braille_role_description() != new.braille_role_description()
            {
                f |= ChangeFlags::TEXT_OR_VALUE.0;
            }
            if old.text_selection() != new.text_selection()
                || old.toggled() != new.toggled()
                || old.live() != new.live()
                || old.aria_current() != new.aria_current()
                || old.invalid() != new.invalid()
                || old.sort_direction() != new.sort_direction()
                || old.has_popup() != new.has_popup()
                || old.auto_complete() != new.auto_complete()
                || old.custom_actions() != new.custom_actions()
                || old.row_count() != new.row_count()
                || old.column_count() != new.column_count()
                || old.row_index() != new.row_index()
                || old.column_index() != new.column_index()
                || old.row_span() != new.row_span()
                || old.column_span() != new.column_span()
                || old.level() != new.level()
                || old.size_of_set() != new.size_of_set()
                || old.position_in_set() != new.position_in_set()
            {
                f |= ChangeFlags::SELECTION_OR_STATE.0;
            }
            if old.controls() != new.controls()
                || old.details() != new.details()
                || old.described_by() != new.described_by()
                || old.flow_to() != new.flow_to()
                || old.labelled_by() != new.labelled_by()
                || old.owns() != new.owns()
                || old.radio_group() != new.radio_group()
                || old.active_descendant() != new.active_descendant()
                || old.error_message() != new.error_message()
                || old.in_page_link_target() != new.in_page_link_target()
                || old.member_of() != new.member_of()
                || old.popup_for() != new.popup_for()
                || old.access_key() != new.access_key()
                || old.author_id() != new.author_id()
                || old.class_name() != new.class_name()
                || old.font_family() != new.font_family()
                || old.html_id() != new.html_id()
                || old.keyboard_shortcut() != new.keyboard_shortcut()
                || old.language() != new.language()
                || old.row_index_text() != new.row_index_text()
                || old.column_index_text() != new.column_index_text()
                || old.font_size() != new.font_size()
                || old.font_weight() != new.font_weight()
                || old.color_value() != new.color_value()
                || old.background_color() != new.background_color()
                || old.foreground_color() != new.foreground_color()
                || old.overline() != new.overline()
                || old.strikethrough() != new.strikethrough()
                || old.underline() != new.underline()
                || old.orientation() != new.orientation()
                || old.list_style() != new.list_style()
                || old.text_align() != new.text_align()
                || old.vertical_offset() != new.vertical_offset()
                || old.tree_id() != new.tree_id()
            {
                f |= ChangeFlags::RELATIONS_OR_META.0;
            }
        }
    }
    ChangeFlags(f)
}
