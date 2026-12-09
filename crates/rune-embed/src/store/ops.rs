//! Incremental structural and property mutation handlers for [`TreeStore`].

use rustc_hash::FxHashSet;

use crate::props::{
    NodeProps, PropChange, PropsPatch, apply_props_patch, check_str, sanitize_props,
    validate_props, validate_props_patch,
};
use crate::types::{NodeId, NodeKind, PatchError};

use super::{ControlledInput, RetainedNode, TreeStore};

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
            return Err(PatchError::LimitExceeded {
                what: "nodes",
                limit: self.limits.max_nodes,
            });
        }
        if let Some(k) = key {
            check_str(k, "key", self.limits)?;
        }
        let clean = {
            validate_props(props, self.limits)?;
            sanitize_props(props)
        };
        let rev = self.next_revision();
        let input_descendants = u32::from(kind == NodeKind::TextInput);
        if kind == NodeKind::TextInput {
            self.inputs.insert(id, ControlledInput::new(&clean));
        }
        self.nodes.insert(
            id,
            RetainedNode {
                kind,
                key: key.map(str::to_owned),
                props: clean,
                parent: None,
                children: Vec::new(),
                subtree_version: rev,
                input_descendants,
            },
        );
        Ok(true)
    }

    pub(super) fn op_set_props(
        &mut self,
        id: NodeId,
        props: &NodeProps,
    ) -> Result<bool, PatchError> {
        let kind = self.nodes.get(&id).ok_or(PatchError::UnknownNode(id))?.kind;
        let mut clean = {
            validate_props(props, self.limits)?;
            sanitize_props(props)
        };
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
        let Some(node) = self.nodes.get_mut(&id) else {
            return Err(PatchError::UnknownNode(id));
        };
        if stale_value {
            clean.value = node.props.value.clone();
            clean.ack_seq = node.props.ack_seq;
        }
        let props_changed = node.props != clean;
        if props_changed {
            node.props = clean;
        }
        if props_changed || input_changed {
            self.bump_ancestors(id);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub(super) fn op_patch_props(
        &mut self,
        id: NodeId,
        patch: &PropsPatch,
    ) -> Result<bool, PatchError> {
        let kind = self.nodes.get(&id).ok_or(PatchError::UnknownNode(id))?.kind;
        validate_props_patch(patch, self.limits)?;

        let ack = match patch.ack_seq {
            PropChange::Set(s) => Some(s),
            PropChange::Keep | PropChange::Clear => None,
        };
        let stale_value = kind == NodeKind::TextInput
            && matches!(patch.value, PropChange::Set(_))
            && ack.is_some_and(|a| self.inputs.get(&id).is_some_and(|f| a < f.seq));
        let Some(node) = self.nodes.get_mut(&id) else {
            return Err(PatchError::UnknownNode(id));
        };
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
        let p_node = self
            .nodes
            .get(&parent)
            .ok_or(PatchError::UnknownNode(parent))?;
        if !p_node.kind.is_container() {
            return Err(PatchError::NotAContainer(parent));
        }
        if children.len() > self.limits.max_children_per_node {
            return Err(PatchError::LimitExceeded {
                what: "children",
                limit: self.limits.max_children_per_node,
            });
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
            let h = self.max_subtree_height(cid);
            if parent_depth.saturating_add(1).saturating_add(h) > self.limits.max_depth {
                return Err(PatchError::LimitExceeded {
                    what: "tree depth",
                    limit: self.limits.max_depth,
                });
            }
        }
        if self
            .nodes
            .get(&parent)
            .is_some_and(|p| p.children.as_slice() == children)
        {
            return Ok(false);
        }

        // 1. Detach all existing children of `parent` and remove their input_descendants count.
        let old_children = match self.nodes.get_mut(&parent) {
            Some(p) => std::mem::take(&mut p.children),
            None => return Err(PatchError::UnknownNode(parent)),
        };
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
            p.children = children.to_vec();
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
        let (p_is_container, p_len) = {
            let p = self
                .nodes
                .get(&parent)
                .ok_or(PatchError::UnknownNode(parent))?;
            (p.kind.is_container(), p.children.len())
        };
        if !p_is_container {
            return Err(PatchError::NotAContainer(parent));
        }
        let child_parent = self
            .nodes
            .get(&child)
            .ok_or(PatchError::UnknownNode(child))?
            .parent;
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
            let target = index
                .unwrap_or(p_len.saturating_sub(1))
                .min(p_len.saturating_sub(1));
            let Some(p) = self.nodes.get_mut(&parent) else {
                return Err(PatchError::UnknownNode(parent));
            };
            let Some(old_pos) = p.children.iter().position(|&c| c == child) else {
                return Err(PatchError::ChildNotFound { parent, child });
            };
            if old_pos == target {
                return Ok(false);
            }
            p.children.remove(old_pos);
            p.children.insert(target, child);
            self.bump_ancestors(parent);
            return Ok(true);
        }

        if p_len >= self.limits.max_children_per_node {
            return Err(PatchError::LimitExceeded {
                what: "children",
                limit: self.limits.max_children_per_node,
            });
        }
        let depth = self
            .depth_of(parent)
            .saturating_add(1)
            .saturating_add(self.max_subtree_height(child));
        if depth > self.limits.max_depth {
            return Err(PatchError::LimitExceeded {
                what: "tree depth",
                limit: self.limits.max_depth,
            });
        }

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
        let p = self
            .nodes
            .get(&parent)
            .ok_or(PatchError::UnknownNode(parent))?;
        if !p.kind.is_container() {
            return Err(PatchError::NotAContainer(parent));
        }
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
        let p = self
            .nodes
            .get_mut(&parent)
            .ok_or(PatchError::UnknownNode(parent))?;
        if !p.kind.is_container() {
            return Err(PatchError::NotAContainer(parent));
        }
        let len = p.children.len();
        if index >= len {
            return Err(PatchError::IndexOutOfBounds { parent, index, len });
        }
        let Some(old_pos) = p.children.iter().position(|&c| c == child) else {
            return Err(PatchError::ChildNotFound { parent, child });
        };
        if old_pos == index {
            return Ok(false);
        }
        p.children.remove(old_pos);
        p.children.insert(index, child);
        self.bump_ancestors(parent);
        Ok(true)
    }

    pub(super) fn op_remove(&mut self, id: NodeId, recursive: bool) -> Result<bool, PatchError> {
        if !self.nodes.contains_key(&id) {
            return Err(PatchError::UnknownNode(id));
        }
        self.detach_from_parent(id);
        if self.root == Some(id) {
            self.root = None;
            let _rev = self.next_revision();
        }
        if recursive {
            let mut stack = vec![id];
            while let Some(nid) = stack.pop() {
                self.inputs.remove(&nid);
                if let Some(node) = self.nodes.remove(&nid) {
                    stack.extend(node.children);
                }
            }
        } else {
            self.inputs.remove(&id);
            if let Some(node) = self.nodes.remove(&id) {
                for cid in node.children {
                    if let Some(c) = self.nodes.get_mut(&cid) {
                        c.parent = None;
                    }
                }
            }
        }
        Ok(true)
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
        while let Some(id) = cur {
            let Some(node) = self.nodes.get_mut(&id) else {
                break;
            };
            let next = i64::from(node.input_descendants).saturating_add(delta);
            node.input_descendants = next.clamp(0, i64::from(u32::MAX)) as u32;
            cur = node.parent;
        }
    }

    fn is_ancestor(&self, ancestor: NodeId, mut cur: NodeId) -> bool {
        loop {
            if cur == ancestor {
                return true;
            }
            match self.nodes.get(&cur).and_then(|n| n.parent) {
                Some(p) => cur = p,
                None => return false,
            }
        }
    }

    fn depth_of(&self, mut cur: NodeId) -> usize {
        let mut depth = 0usize;
        while let Some(p) = self.nodes.get(&cur).and_then(|n| n.parent) {
            depth = depth.saturating_add(1);
            cur = p;
        }
        depth
    }

    fn max_subtree_height(&self, root: NodeId) -> usize {
        let Some(first) = self.nodes.get(&root) else {
            return 0;
        };
        if first.children.is_empty() {
            return 0;
        }
        let mut max_h = 0usize;
        let mut stack = vec![(root, 0usize)];
        while let Some((id, h)) = stack.pop() {
            max_h = max_h.max(h);
            if let Some(node) = self.nodes.get(&id) {
                for &cid in &node.children {
                    stack.push((cid, h.saturating_add(1)));
                }
            }
        }
        max_h
    }

    pub(super) fn bump_ancestors(&mut self, start: NodeId) {
        let rev = self.next_revision();
        let mut cur = Some(start);
        while let Some(id) = cur {
            let Some(node) = self.nodes.get_mut(&id) else {
                break;
            };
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
