//! Single-operation dispatch for [`TreeStore`].

use crate::props::check_str;
use crate::types::{NodeKind, PatchError, TreeOp};

use super::{TreeStore, TxCmd};

impl TreeStore {
    /// Applies a single [`TreeOp`], returning `Ok(true)` when node data or structure changed.
    pub fn apply_op(&mut self, op: &TreeOp) -> Result<bool, PatchError> {
        match op {
            TreeOp::Clear => {
                if self.nodes.is_empty() && self.root.is_none() && self.want_rects.is_empty() {
                    return Ok(false);
                }
                self.nodes.clear();
                self.inputs.clear();
                self.want_rects.clear();
                self.root = None;
                let _rev = self.next_revision();
                Ok(true)
            }
            TreeOp::SetRoot { id } => {
                if let Some(root_id) = id
                    && !self.nodes.contains_key(root_id)
                {
                    return Err(PatchError::UnknownNode(*root_id));
                }
                if self.root == *id {
                    return Ok(false);
                }
                self.root = *id;
                let _rev = self.next_revision();
                Ok(true)
            }
            TreeOp::Create {
                id,
                kind,
                key,
                props,
            } => self.op_create(*id, *kind, key.as_deref(), props),
            TreeOp::SetKey { id, key } => {
                if let Some(k) = key {
                    check_str(k, "key", self.limits)?;
                }
                let node = self.nodes.get_mut(id).ok_or(PatchError::UnknownNode(*id))?;
                if node.key == *key {
                    return Ok(false);
                }
                node.key.clone_from(key);
                self.bump_ancestors(*id);
                Ok(true)
            }
            TreeOp::SetProps { id, props } => self.op_set_props(*id, props),
            TreeOp::PatchProps { id, patch } => self.op_patch_props(*id, patch),
            TreeOp::SetText { id, text } => {
                check_str(text, "text", self.limits)?;
                let node = self.nodes.get_mut(id).ok_or(PatchError::UnknownNode(*id))?;
                if node.kind != NodeKind::Text {
                    return Err(PatchError::NotText(*id));
                }
                if node.props.text.as_deref() == Some(text.as_str()) {
                    return Ok(false);
                }
                // Reuse the old text's buffer when it has room.
                node.props.text.get_or_insert_default().clone_from(text);
                self.bump_ancestors(*id);
                Ok(true)
            }
            TreeOp::SetValue {
                id,
                value,
                ack_seq,
                selection,
            } => {
                check_str(value, "value", self.limits)?;
                let kind = self.nodes.get(id).ok_or(PatchError::UnknownNode(*id))?.kind;
                if kind != NodeKind::TextInput {
                    return Err(PatchError::NotTextInput(*id));
                }
                let accepted =
                    ack_seq.is_none_or(|a| self.inputs.get(id).is_some_and(|f| a >= f.seq));
                let changed = self
                    .inputs
                    .get_mut(id)
                    .is_some_and(|field| field.sync_value(value, *ack_seq, *selection));
                if accepted && let Some(node) = self.nodes.get_mut(id) {
                    node.props.value.get_or_insert_default().clone_from(value);
                    node.props.ack_seq = *ack_seq;
                }
                if changed {
                    self.bump_ancestors(*id);
                }
                Ok(changed)
            }
            TreeOp::SetChildren { parent, children } => self.op_set_children(*parent, children),
            TreeOp::InsertChild {
                parent,
                child,
                index,
            } => self.op_insert_child(*parent, *child, *index),
            TreeOp::RemoveChild { parent, child } => self.op_remove_child(*parent, *child),
            TreeOp::MoveChild {
                parent,
                child,
                index,
            } => self.op_move_child(*parent, *child, *index),
            TreeOp::Remove { id, recursive } => self.op_remove(*id, *recursive),
            TreeOp::WantRects { ids } => self.set_want_rects(ids.iter().copied()),
            TreeOp::Focus { id, ring } => {
                if !self.nodes.contains_key(id) {
                    return Err(PatchError::UnknownNode(*id));
                }
                self.pending_tx.push(TxCmd::Focus {
                    id: *id,
                    ring: *ring,
                });
                Ok(false)
            }
            TreeOp::Blur => {
                self.pending_tx.push(TxCmd::Blur);
                Ok(false)
            }
            TreeOp::ScrollTo { id, x, y, instant } => {
                if !self.nodes.contains_key(id) {
                    return Err(PatchError::UnknownNode(*id));
                }
                let x = if x.is_finite() { *x } else { 0.0 };
                let y = if y.is_finite() { *y } else { 0.0 };
                self.pending_tx.push(TxCmd::ScrollTo {
                    id: *id,
                    x,
                    y,
                    instant: *instant,
                });
                Ok(false)
            }
            TreeOp::ScrollIntoView { id } => {
                if !self.nodes.contains_key(id) {
                    return Err(PatchError::UnknownNode(*id));
                }
                self.pending_tx.push(TxCmd::ScrollIntoView { id: *id });
                Ok(false)
            }
        }
    }
}
