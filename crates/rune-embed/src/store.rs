//! Flat retained-node store with incremental patch application, O(depth) subtree-version
//! invalidation, cycle/duplicate guards, resource limits, and `seq`-fenced controlled inputs.

use rune::TextEdit;
use rune_core::fx::{FxHashMap, FxHashSet};

mod apply;
mod ops;
mod spec;

use crate::props::NodeProps;
use crate::types::{Limits, NodeId, NodeKind, Patch, PatchError, TreeOp, TreeSpec};

/// Imperative runtime command queued by patch operations and flushed onto [`rune::Tx`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TxCmd {
    Focus {
        id: NodeId,
        ring: bool,
    },
    Blur,
    ScrollTo {
        id: NodeId,
        x: f32,
        y: f32,
        instant: bool,
    },
    ScrollIntoView {
        id: NodeId,
    },
}

/// Live editing state and monotonic edit counter for one [`NodeKind::TextInput`] node.
#[derive(Clone, Debug)]
pub(crate) struct ControlledInput {
    pub(crate) edit: TextEdit,
    pub(crate) seq: u64,
}

impl ControlledInput {
    fn new(props: &NodeProps) -> Self {
        let mut edit = TextEdit::new(props.value.as_deref().unwrap_or(""));
        edit.set_single_line(props.single_line);
        edit.set_secure(props.secure);
        edit.set_max_len(props.max_len);
        Self { edit, seq: 0 }
    }

    fn sync_flags(&mut self, props: &NodeProps) {
        self.edit.set_single_line(props.single_line);
        self.edit.set_secure(props.secure);
        self.edit.set_max_len(props.max_len);
    }

    /// Synchronizes an external controlled value update against `self.seq`.
    ///
    /// Returns `true` if `self.edit` text or selection actually changed.
    fn sync_value(
        &mut self,
        value: &str,
        ack_seq: Option<u64>,
        selection: Option<[usize; 2]>,
    ) -> bool {
        if let Some(ack) = ack_seq
            && ack < self.seq
        {
            return false;
        }
        if self.edit.text != value {
            self.edit.replace_text(value);
            if let Some([anchor, focus]) = selection {
                self.edit.set_selection(anchor, focus);
            }
            return true;
        }
        if let Some([anchor, focus]) = selection {
            let prev = (self.edit.anchor, self.edit.focus);
            self.edit.set_selection(anchor, focus);
            return (self.edit.anchor, self.edit.focus) != prev;
        }
        false
    }
}

/// One retained node stored inside [`TreeStore`].
#[derive(Clone, Debug)]
pub(crate) struct RetainedNode {
    pub(crate) kind: NodeKind,
    pub(crate) key: Option<String>,
    pub(crate) props: NodeProps,
    pub(crate) parent: Option<NodeId>,
    pub(crate) children: Vec<NodeId>,
    /// Monotonic revision stamped when this node or any descendant changed.
    pub(crate) subtree_version: u64,
    /// Exact count of [`NodeKind::TextInput`] nodes in this subtree (including self).
    pub(crate) input_descendants: u32,
}

/// Retained flat-ID element forest driven by [`TreeSpec`] replacements and [`Patch`] deltas.
#[derive(Clone, Debug)]
pub struct TreeStore {
    limits: Limits,
    revision: u64,
    root: Option<NodeId>,
    nodes: FxHashMap<NodeId, RetainedNode>,
    inputs: FxHashMap<NodeId, ControlledInput>,
    want_rects: FxHashSet<NodeId>,
    pending_tx: Vec<TxCmd>,
}

impl Default for TreeStore {
    fn default() -> Self {
        Self::new(Limits::default())
    }
}

impl TreeStore {
    /// Creates an empty store enforcing `limits`.
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            revision: 1,
            root: None,
            nodes: FxHashMap::default(),
            inputs: FxHashMap::default(),
            want_rects: FxHashSet::default(),
            pending_tx: Vec::new(),
        }
    }

    /// Configured resource ceilings for this store.
    #[inline]
    pub const fn limits(&self) -> Limits {
        self.limits
    }

    /// Monotonic revision bumped on every accepted structural or property mutation.
    ///
    /// Never resets across [`TreeOp::Clear`] or [`Self::replace_tree`] so memo cache keys cannot
    /// collide when a caller reuses a numeric [`NodeId`].
    #[inline]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Current root node ID, if mounted.
    #[inline]
    pub const fn root(&self) -> Option<NodeId> {
        self.root
    }

    /// Number of live nodes currently allocated in the store (attached or detached).
    #[inline]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns `true` when the store holds no nodes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Returns `true` if a node with `id` currently exists.
    #[inline]
    pub fn contains(&self, id: NodeId) -> bool {
        self.nodes.contains_key(&id)
    }

    /// Returns the caller-facing key of `id`, if it exists and has one.
    #[inline]
    pub fn node_key(&self, id: NodeId) -> Option<&str> {
        self.nodes.get(&id).and_then(|n| n.key.as_deref())
    }

    /// Returns the kind of `id`, if present.
    #[inline]
    pub fn node_kind(&self, id: NodeId) -> Option<NodeKind> {
        self.nodes.get(&id).map(|n| n.kind)
    }

    /// Returns the direct parent of `id`, if attached.
    #[inline]
    pub fn parent_of(&self, id: NodeId) -> Option<NodeId> {
        self.nodes.get(&id).and_then(|n| n.parent)
    }

    /// Returns the ordered direct child IDs of `id`, if present.
    #[inline]
    pub fn children_of(&self, id: NodeId) -> Option<&[NodeId]> {
        self.nodes.get(&id).map(|n| n.children.as_slice())
    }

    /// Returns the current `subtree_version` stamp of `id`, if present.
    #[inline]
    pub fn subtree_version(&self, id: NodeId) -> Option<u64> {
        self.nodes.get(&id).map(|n| n.subtree_version)
    }

    /// Returns the current properties of `id`, if present.
    #[inline]
    pub fn props_of(&self, id: NodeId) -> Option<&NodeProps> {
        self.nodes.get(&id).map(|n| &n.props)
    }

    /// Returns the count of [`NodeKind::TextInput`] nodes in `id`'s subtree (including itself).
    #[inline]
    pub fn input_descendants(&self, id: NodeId) -> Option<u32> {
        self.nodes.get(&id).map(|n| n.input_descendants)
    }

    /// Returns whether `id` is observed for [`crate::EmbedEvent::LayoutRect`] reports (either via
    /// [`Self::set_want_rects`] / [`TreeOp::WantRects`] or `NodeProps::want_rect`).
    #[inline]
    pub fn wants_rect(&self, id: NodeId) -> bool {
        self.want_rects.contains(&id) || self.nodes.get(&id).is_some_and(|n| n.props.want_rect)
    }

    /// Returns the current monotonic edit sequence number for text input `id`.
    #[inline]
    pub fn input_seq(&self, id: NodeId) -> Option<u64> {
        self.inputs.get(&id).map(|i| i.seq)
    }

    /// Returns the current live text draft for text input `id`.
    #[inline]
    pub fn input_value(&self, id: NodeId) -> Option<&str> {
        self.inputs.get(&id).map(|i| i.edit.text.as_str())
    }

    #[inline]
    pub(crate) fn node(&self, id: NodeId) -> Option<&RetainedNode> {
        self.nodes.get(&id)
    }

    #[inline]
    pub(crate) fn input(&self, id: NodeId) -> Option<&ControlledInput> {
        self.inputs.get(&id)
    }

    #[inline]
    pub(crate) fn input_edit_mut(&mut self, id: NodeId) -> Option<&mut TextEdit> {
        self.inputs.get_mut(&id).map(|i| &mut i.edit)
    }

    /// Bumps the edit sequence number after a runtime-driven text edit and invalidates `id`'s
    /// ancestor versions. Returns `(key, value, seq, anchor, focus, emit_event)` if `id` exists.
    pub(crate) fn record_input_change(
        &mut self,
        id: NodeId,
    ) -> Option<(Option<String>, String, u64, usize, usize, bool)> {
        let field = self.inputs.get_mut(&id)?;
        field.seq = field.seq.saturating_add(1);
        let value = field.edit.text.clone();
        let seq = field.seq;
        let anchor = field.edit.anchor;
        let focus = field.edit.focus;
        let (key, emit) = self
            .nodes
            .get(&id)
            .map(|n| (n.key.clone(), n.props.on_input))?;
        self.bump_ancestors(id);
        Some((key, value, seq, anchor, focus, emit))
    }

    /// Reads the current snapshot for a submitted text input.
    pub(crate) fn input_submit_snapshot(
        &self,
        id: NodeId,
    ) -> Option<(Option<String>, String, u64)> {
        let field = self.inputs.get(&id)?;
        let key = self.nodes.get(&id).and_then(|n| n.key.clone());
        Some((key, field.edit.text.clone(), field.seq))
    }

    pub(crate) fn drain_tx_cmds(&mut self) -> Vec<TxCmd> {
        std::mem::take(&mut self.pending_tx)
    }

    /// Replaces the entire retained tree atomically from a recursive [`TreeSpec`].
    ///
    /// Validates the entire incoming tree before mutating existing state so a malformed snapshot
    /// leaves the previous tree intact. Preserves live [`TextEdit`] state and monotonic `seq`
    /// counters for any surviving [`NodeKind::TextInput`] keeping the same [`NodeId`], applying
    /// `props.value` through `props.ack_seq` anti-echo fencing.
    pub fn replace_tree(&mut self, tree: TreeSpec) -> Result<(), PatchError> {
        let mut seen = FxHashSet::default();
        self.validate_tree_spec(&tree, &mut seen)?;

        let old_inputs = std::mem::take(&mut self.inputs);
        let mut new_nodes = FxHashMap::with_capacity_and_hasher(seen.len(), Default::default());
        let mut new_inputs = FxHashMap::default();
        let rev = self.next_revision();
        let root_id = tree.id;

        self.insert_spec_iterative(
            tree,
            seen.len(),
            rev,
            &old_inputs,
            &mut new_nodes,
            &mut new_inputs,
        );

        self.nodes = new_nodes;
        self.inputs = new_inputs;
        self.root = Some(root_id);
        Ok(())
    }

    /// Applies an ordered batch of [`TreeOp`]s atomically, returning `Ok(true)` if any visible node
    /// state changed or `Ok(false)` when every operation was a no-op (or pure imperative `Tx`
    /// command).
    pub fn apply_patch(&mut self, patch: &Patch) -> Result<bool, PatchError> {
        self.apply_ops(&patch.ops)
    }

    /// Applies a slice of [`TreeOp`]s atomically in order.
    ///
    /// On failure, earlier mutations to nodes, controlled inputs, watched layout rects, root, and
    /// newly queued `Tx` commands in `ops` are rolled back while `revision` stays monotonic.
    pub fn apply_ops(&mut self, ops: &[TreeOp]) -> Result<bool, PatchError> {
        if ops.len() > self.limits.max_ops_per_patch {
            return Err(PatchError::LimitExceeded {
                what: "patch ops",
                limit: self.limits.max_ops_per_patch,
            });
        }
        let Some((first, rest)) = ops.split_first() else {
            return Ok(false);
        };
        if rest.is_empty() {
            return self.apply_op(first).map_err(|source| PatchError::AtOp {
                index: 0,
                source: Box::new(source),
            });
        }
        let prev_root = self.root;
        let prev_nodes = self.nodes.clone();
        let prev_inputs = self.inputs.clone();
        let prev_want_rects = self.want_rects.clone();
        let prev_tx_len = self.pending_tx.len();
        let mut changed = false;
        for (index, op) in ops.iter().enumerate() {
            match self.apply_op(op) {
                Ok(op_changed) => changed |= op_changed,
                Err(source) => {
                    self.root = prev_root;
                    self.nodes = prev_nodes;
                    self.inputs = prev_inputs;
                    self.want_rects = prev_want_rects;
                    self.pending_tx.truncate(prev_tx_len);
                    return Err(PatchError::AtOp {
                        index,
                        source: Box::new(source),
                    });
                }
            }
        }
        Ok(changed)
    }

    /// Replaces the set of nodes observed for [`crate::EmbedEvent::LayoutRect`] events.
    ///
    /// Invalidates `subtree_version` only for nodes entering or leaving the watched set.
    pub fn set_want_rects(
        &mut self,
        ids: impl IntoIterator<Item = NodeId>,
    ) -> Result<bool, PatchError> {
        let iter = ids.into_iter();
        let mut next = FxHashSet::with_capacity_and_hasher(
            iter.size_hint().0.min(self.limits.max_nodes),
            Default::default(),
        );
        for id in iter {
            if next.len() >= self.limits.max_nodes && !next.contains(&id) {
                return Err(PatchError::LimitExceeded {
                    what: "want_rects",
                    limit: self.limits.max_nodes,
                });
            }
            next.insert(id);
        }
        if next == self.want_rects {
            return Ok(false);
        }
        let mut toggled = Vec::new();
        for &id in self.want_rects.symmetric_difference(&next) {
            if self.nodes.contains_key(&id) {
                toggled.push(id);
            }
        }
        self.want_rects = next;
        let mut changed = false;
        for id in toggled {
            self.bump_ancestors(id);
            changed = true;
        }
        Ok(changed)
    }
}
