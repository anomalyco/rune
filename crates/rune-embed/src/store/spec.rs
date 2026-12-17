//! Whole-tree validation and iterative insertion for [`TreeStore::replace_tree`].

use rune_core::fx::{FxHashMap, FxHashSet};

use crate::props::{check_str, sanitize_props, validate_props};
use crate::types::{NodeId, NodeKind, PatchError, TreeSpec};

use super::{ControlledInput, RetainedNode, TreeStore};

impl TreeStore {
    pub(super) fn validate_tree_spec(
        &self,
        root: &TreeSpec,
        seen: &mut FxHashSet<NodeId>,
    ) -> Result<(), PatchError> {
        let mut stack = vec![(root, 0usize)];
        while let Some((spec, depth)) = stack.pop() {
            if depth > self.limits.max_depth {
                return Err(PatchError::LimitExceeded {
                    what: "tree depth",
                    limit: self.limits.max_depth,
                });
            }
            if !seen.insert(spec.id) {
                return Err(PatchError::DuplicateNode(spec.id));
            }
            if seen.len() > self.limits.max_nodes {
                return Err(PatchError::LimitExceeded {
                    what: "nodes",
                    limit: self.limits.max_nodes,
                });
            }
            if !spec.kind.is_container() && !spec.children.is_empty() {
                return Err(PatchError::NotAContainer(spec.id));
            }
            if spec.children.len() > self.limits.max_children_per_node {
                return Err(PatchError::LimitExceeded {
                    what: "children",
                    limit: self.limits.max_children_per_node,
                });
            }
            if let Some(k) = spec.key.as_deref() {
                check_str(k, "key", self.limits)?;
            }
            validate_props(&spec.props, self.limits)?;
            for child in &spec.children {
                stack.push((child, depth.saturating_add(1)));
            }
        }
        Ok(())
    }

    pub(super) fn insert_spec_iterative(
        &self,
        root: TreeSpec,
        expected_nodes: usize,
        rev: u64,
        old_inputs: &FxHashMap<NodeId, ControlledInput>,
        out_nodes: &mut FxHashMap<NodeId, RetainedNode>,
        out_inputs: &mut FxHashMap<NodeId, ControlledInput>,
    ) {
        let mut order = Vec::with_capacity(expected_nodes);
        let mut stack = vec![(root, None)];
        while let Some((mut spec, parent)) = stack.pop() {
            let id = spec.id;
            let kind = spec.kind;
            let child_ids: Vec<NodeId> = spec.children.iter().map(|c| c.id).collect();
            let clean = sanitize_props(&spec.props);
            if kind == NodeKind::TextInput {
                let field = match old_inputs.get(&id) {
                    Some(prev) => {
                        let mut reused = prev.clone();
                        reused.sync_flags(&clean);
                        if let Some(val) = clean.value.as_deref() {
                            reused.sync_value(val, clean.ack_seq, None);
                        }
                        reused
                    }
                    None => ControlledInput::new(&clean),
                };
                out_inputs.insert(id, field);
            }
            out_nodes.insert(
                id,
                RetainedNode {
                    kind,
                    key: spec.key.take(),
                    props: clean,
                    parent,
                    children: child_ids,
                    subtree_version: rev,
                    input_descendants: u32::from(kind == NodeKind::TextInput),
                },
            );
            order.push(id);
            for child in std::mem::take(&mut spec.children).into_iter().rev() {
                stack.push((child, Some(id)));
            }
        }
        // Bottom-up roll-up of `input_descendants`.
        for id in order.into_iter().rev() {
            let Some((parent, count)) = out_nodes
                .get(&id)
                .and_then(|n| n.parent.map(|p| (p, n.input_descendants)))
            else {
                continue;
            };
            if count > 0
                && let Some(p_node) = out_nodes.get_mut(&parent)
            {
                p_node.input_descendants = p_node.input_descendants.saturating_add(count);
            }
        }
    }
}
