//! Incremental structural and property mutation handlers for [`TreeStore`].

use rune_core::fx::FxHashSet;

use crate::props::{
    NodeProps, PropChange, PropsPatch, apply_props_patch, check_str, sanitize_props,
    validate_props, validate_props_patch,
};
use crate::types::{NodeId, NodeKind, PatchError};

use super::{ControlledInput, RetainedNode, TreeStore};

fn limit_exceeded<T>(what: &'static str, limit: usize) -> Result<T, PatchError> {
    Err(PatchError::LimitExceeded { what, limit })
}

impl TreeStore {
    pub(super) fn op_create(
        &mut self,
        id: NodeId,
        kind: NodeKind,
        key: Option<&str>,
        props: &NodeProps,
    ) -> Result<bool, PatchError> {
        if self.nodes.contains_key(&id) {
            return Err(PatchError::DuplicateNode(id));
        }
        if self.nodes.len() >= self.limits.max_nodes {
            return limit_exceeded("nodes", self.limits.max_nodes);
        }
        if let Some(k) = key {
            check_str(k, "key", self.limits)?;
        }
        validate_props(props, self.limits)?;
        let clean = sanitize_props(props);
        let rev = self.next_revision();
        let input_descendants = u32::from(kind == NodeKind::TextInput);
        if kind == NodeKind::TextInput {
            self.inputs.insert(id, ControlledInput::new(&clean));
        }
        let node = RetainedNode {
            kind,
            key: key.map(str::to_owned),
            props: clean,
            parent: None,
            children: Vec::new(),
            subtree_version: rev,
            input_descendants,
        };
        self.nodes.insert(id, node);
        Ok(true)
    }

    pub(super) fn op_set_props(
        &mut self,
        id: NodeId,
        props: &NodeProps,
    ) -> Result<bool, PatchError> {
        let kind = self.existing(id)?.kind;
        validate_props(props, self.limits)?;
        let mut clean = sanitize_props(props);
        let mut input_changed = false;
        let mut stale_value = false;
        if kind == NodeKind::TextInput
            && let Some(field) = self.inputs.get_mut(&id)
        {
            field.sync_flags(&clean);
            if let Some(val) = clean.value.as_deref() {
                if clean.ack_seq.is_some_and(|a| a < field.seq) {
                    stale_value = true;
                } else {
                    input_changed = field.sync_value(val, clean.ack_seq, None);
                }
            }
        }
        let node = self.existing_mut(id)?;
        if stale_value {
            // Reuses `clean.value`'s existing `String` buffer when both sides hold a value.
            clean.value.clone_from(&node.props.value);
            clean.ack_seq = node.props.ack_seq;
        }
        let props_changed = node.props != clean;
        if props_changed {
            node.props = clean;
        }
        let changed = props_changed || input_changed;
        if changed {
            self.bump_ancestors(id);
        }
        Ok(changed)
    }

    pub(super) fn op_patch_props(
        &mut self,
        id: NodeId,
        patch: &PropsPatch,
    ) -> Result<bool, PatchError> {
        let kind = self.existing(id)?.kind;
        validate_props_patch(patch, self.limits)?;

        let ack = match patch.ack_seq {
            PropChange::Set(s) => Some(s),
            PropChange::Keep | PropChange::Clear => None,
        };
        let stale_value = kind == NodeKind::TextInput
            && matches!(patch.value, PropChange::Set(_))
            && ack.is_some_and(|a| self.inputs.get(&id).is_some_and(|f| a < f.seq));
        let node = self.nodes.get_mut(&id).ok_or(PatchError::UnknownNode(id))?;
        let mut changed = apply_props_patch(&mut node.props, patch, !stale_value);
        if kind == NodeKind::TextInput
            && let Some(field) = self.inputs.get_mut(&id)
        {
            field.sync_flags(&node.props);
            if !stale_value
                && let PropChange::Set(val) = &patch.value
                && field.sync_value(val, ack, None)
            {
                changed = true;
            }
        }
        if changed {
            self.bump_ancestors(id);
        }
        Ok(changed)
    }

    pub(super) fn op_set_children(
        &mut self,
        parent: NodeId,
        children: &[NodeId],
    ) -> Result<bool, PatchError> {
        self.existing_container(parent)?;
        if children.len() > self.limits.max_children_per_node {
            return limit_exceeded("children", self.limits.max_children_per_node);
        }
        let mut uniq = FxHashSet::with_capacity_and_hasher(children.len(), Default::default());
        let parent_depth = self.depth_of(parent);
        for &cid in children {
            if !uniq.insert(cid) {
                return Err(PatchError::DuplicateChild { parent, child: cid });
            }
            if !self.nodes.contains_key(&cid) {
                return Err(PatchError::UnknownNode(cid));
            }
            if self.is_ancestor(cid, parent) {
                return Err(PatchError::CycleDetected { parent, child: cid });
            }
            self.check_depth(parent_depth, cid)?;
        }
        if self.existing(parent)?.children == children {
            return Ok(false);
        }

        // 1. Detach all existing children of `parent` and remove their input_descendants count.
        let old_children = std::mem::take(&mut self.existing_mut(parent)?.children);
        let mut old_inputs: i64 = 0;
        for cid in old_children {
            if let Some(c) = self.nodes.get_mut(&cid) {
                c.parent = None;
                old_inputs += i64::from(c.input_descendants);
            }
        }
        self.adjust_input_ancestors(Some(parent), -old_inputs);

        // 2. Detach every incoming child from any other parent BEFORE setting `c.parent = Some(parent)`
        //    so lifting a grandchild beside its former parent (e.g. `A -> B -> D` -> `set_children(A, [B, D])`)
        //    never double-counts or double-subtracts `input_descendants`.
        for &cid in children {
            self.detach_from_parent(cid);
        }

        // 3. Attach incoming children and sum their final `input_descendants`.
        let mut new_inputs: i64 = 0;
        for &cid in children {
            if let Some(c) = self.nodes.get_mut(&cid) {
                c.parent = Some(parent);
                new_inputs += i64::from(c.input_descendants);
            }
        }
        if let Some(p) = self.nodes.get_mut(&parent) {
            // Reuses the node's existing child buffer instead of allocating a fresh one.
            children.clone_into(&mut p.children);
        }
        self.adjust_input_ancestors(Some(parent), new_inputs);
        self.bump_ancestors(parent);
        Ok(true)
    }

    pub(super) fn op_insert_child(
        &mut self,
        parent: NodeId,
        child: NodeId,
        index: Option<usize>,
    ) -> Result<bool, PatchError> {
        let p_len = self.existing_container(parent)?.children.len();
        let child_parent = self.existing(child)?.parent;
        if self.is_ancestor(child, parent) {
            return Err(PatchError::CycleDetected { parent, child });
        }
        if let Some(i) = index
            && i > p_len
        {
            return Err(PatchError::IndexOutOfBounds {
                parent,
                index: i,
                len: p_len,
            });
        }

        if child_parent == Some(parent) {
            let last = p_len.saturating_sub(1);
            return self.reorder_child(parent, child, index.unwrap_or(last).min(last));
        }

        if p_len >= self.limits.max_children_per_node {
            return limit_exceeded("children", self.limits.max_children_per_node);
        }
        self.check_depth(self.depth_of(parent), child)?;

        self.detach_from_parent(child);
        let child_inputs = self
            .nodes
            .get(&child)
            .map_or(0, |c| i64::from(c.input_descendants));
        if let Some(p) = self.nodes.get_mut(&parent) {
            let at = index.unwrap_or(p.children.len()).min(p.children.len());
            p.children.insert(at, child);
        }
        if let Some(c) = self.nodes.get_mut(&child) {
            c.parent = Some(parent);
        }
        self.adjust_input_ancestors(Some(parent), child_inputs);
        self.bump_ancestors(parent);
        Ok(true)
    }

    pub(super) fn op_remove_child(
        &mut self,
        parent: NodeId,
        child: NodeId,
    ) -> Result<bool, PatchError> {
        let p = self.existing_container(parent)?;
        if !self.nodes.contains_key(&child) {
            return Err(PatchError::UnknownNode(child));
        }
        if !p.children.contains(&child) {
            return Err(PatchError::ChildNotFound { parent, child });
        }
        self.detach_from_parent(child);
        Ok(true)
    }

    pub(super) fn op_move_child(
        &mut self,
        parent: NodeId,
        child: NodeId,
        index: usize,
    ) -> Result<bool, PatchError> {
        let len = self.existing_container(parent)?.children.len();
        if index >= len {
            return Err(PatchError::IndexOutOfBounds { parent, index, len });
        }
        self.reorder_child(parent, child, index)
    }

    /// Moves `child` (already under `parent`) to `target`, bumping ancestors when it moved.
    fn reorder_child(
        &mut self,
        parent: NodeId,
        child: NodeId,
        target: usize,
    ) -> Result<bool, PatchError> {
        let p = self.existing_mut(parent)?;
        let Some(old_pos) = p.children.iter().position(|&c| c == child) else {
            return Err(PatchError::ChildNotFound { parent, child });
        };
        if old_pos == target {
            return Ok(false);
        }
        p.children.remove(old_pos);
        p.children.insert(target, child);
        self.bump_ancestors(parent);
        Ok(true)
    }

    pub(super) fn op_remove(&mut self, id: NodeId, recursive: bool) -> Result<bool, PatchError> {
        self.existing(id)?;
        self.detach_from_parent(id);
        if self.root == Some(id) {
            self.root = None;
            let _rev = self.next_revision();
        }
        if recursive {
            let mut stack = vec![id];
            while let Some(nid) = stack.pop() {
                self.inputs.remove(&nid);
                stack.extend(self.nodes.remove(&nid).into_iter().flat_map(|n| n.children));
            }
        } else {
            self.inputs.remove(&id);
            for cid in self.nodes.remove(&id).into_iter().flat_map(|n| n.children) {
                if let Some(c) = self.nodes.get_mut(&cid) {
                    c.parent = None;
                }
            }
        }
        Ok(true)
    }

    fn existing(&self, id: NodeId) -> Result<&RetainedNode, PatchError> {
        self.nodes.get(&id).ok_or(PatchError::UnknownNode(id))
    }

    fn existing_mut(&mut self, id: NodeId) -> Result<&mut RetainedNode, PatchError> {
        self.nodes.get_mut(&id).ok_or(PatchError::UnknownNode(id))
    }

    fn existing_container(&self, id: NodeId) -> Result<&RetainedNode, PatchError> {
        match self.existing(id)? {
            node if node.kind.is_container() => Ok(node),
            _ => Err(PatchError::NotAContainer(id)),
        }
    }

    /// Rejects attaching `child`'s subtree below a parent at `parent_depth` past `max_depth`.
    fn check_depth(&self, parent_depth: usize, child: NodeId) -> Result<(), PatchError> {
        let h = self.max_subtree_height(child);
        if parent_depth.saturating_add(1).saturating_add(h) > self.limits.max_depth {
            return limit_exceeded("tree depth", self.limits.max_depth);
        }
        Ok(())
    }

    fn detach_from_parent(&mut self, child: NodeId) {
        let Some((old_parent, child_inputs)) = self
            .nodes
            .get(&child)
            .and_then(|c| c.parent.map(|p| (p, i64::from(c.input_descendants))))
        else {
            return;
        };
        if let Some(p) = self.nodes.get_mut(&old_parent)
            && let Some(pos) = p.children.iter().position(|&c| c == child)
        {
            p.children.remove(pos);
        }
        if let Some(c) = self.nodes.get_mut(&child) {
            c.parent = None;
        }
        self.adjust_input_ancestors(Some(old_parent), -child_inputs);
        self.bump_ancestors(old_parent);
    }

    fn adjust_input_ancestors(&mut self, mut cur: Option<NodeId>, delta: i64) {
        if delta == 0 {
            return;
        }
        while let Some(node) = cur.and_then(|id| self.nodes.get_mut(&id)) {
            let next = i64::from(node.input_descendants).saturating_add(delta);
            node.input_descendants = next.clamp(0, i64::from(u32::MAX)) as u32;
            cur = node.parent;
        }
    }

    fn is_ancestor(&self, ancestor: NodeId, cur: NodeId) -> bool {
        std::iter::successors(Some(cur), |&c| self.parent_of(c)).any(|c| c == ancestor)
    }

    fn depth_of(&self, cur: NodeId) -> usize {
        std::iter::successors(self.parent_of(cur), |&p| self.parent_of(p)).count()
    }

    fn max_subtree_height(&self, root: NodeId) -> usize {
        if self.nodes.get(&root).is_none_or(|n| n.children.is_empty()) {
            return 0;
        }
        let mut max_h = 0usize;
        let mut stack = vec![(root, 0usize)];
        while let Some((id, h)) = stack.pop() {
            max_h = max_h.max(h);
            if let Some(node) = self.nodes.get(&id) {
                stack.extend(node.children.iter().map(|&cid| (cid, h.saturating_add(1))));
            }
        }
        max_h
    }

    pub(super) fn bump_ancestors(&mut self, start: NodeId) {
        let rev = self.next_revision();
        let mut cur = Some(start);
        while let Some(node) = cur.and_then(|id| self.nodes.get_mut(&id)) {
            node.subtree_version = rev;
            cur = node.parent;
        }
    }

    #[inline]
    pub(super) fn next_revision(&mut self) -> u64 {
        self.revision = self.revision.wrapping_add(1).max(1);
        self.revision
    }
}
