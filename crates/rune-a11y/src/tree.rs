//! Canonical accessibility tree (`A11yTree`), shared handle (`SharedA11yTree`), in-place
//! transactions (`TreeTx`), and [`NodeRef`] queries.

#![forbid(unsafe_code)]

use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use rune_core::fx::{FxHashMap, FxHashSet};

use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::Role;

pub(crate) const PASSWORD_MASKING_CHARACTER: char = '\u{2022}';
const NO_PARENT_INDEX: u32 = u32::MAX;

/// Coarse bitmask describing which property groups changed on an updated node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct ChangeFlags(pub u32);

impl ChangeFlags {
    pub const NONE: Self = Self(0);
    pub const ROLE_OR_FLAGS: Self = Self(1 << 0);
    pub const CHILDREN: Self = Self(1 << 1);
    pub const TEXT_OR_VALUE: Self = Self(1 << 2);
    pub const BOUNDS_OR_TRANSFORM: Self = Self(1 << 3);
    pub const NUMERIC_OR_SCROLL: Self = Self(1 << 4);
    pub const SELECTION_OR_STATE: Self = Self(1 << 5);
    pub const TEXT_RUN: Self = Self(1 << 6);
    pub const RELATIONS_OR_META: Self = Self(1 << 7);

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Callback interface notified during [`A11yTree::apply_update`], [`A11yTree::transact`],
/// [`A11yTree::apply_focus_only`], and [`A11yTree::update_host_focus`].
pub trait BridgeChangeHandler {
    fn node_added(&mut self, node: &NodeRef<'_>);
    fn node_updated(&mut self, old_node: &NodeRef<'_>, new_node: &NodeRef<'_>, flags: ChangeFlags);
    fn focus_moved(&mut self, old_node: Option<&NodeRef<'_>>, new_node: Option<&NodeRef<'_>>);
    fn node_removed(&mut self, node: &NodeRef<'_>);
}

/// No-op [`BridgeChangeHandler`] for headless snapshots and inactive adapters.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopChangeHandler;

impl BridgeChangeHandler for NoopChangeHandler {
    #[inline]
    fn node_added(&mut self, _node: &NodeRef<'_>) {}
    #[inline]
    fn node_updated(
        &mut self,
        _old_node: &NodeRef<'_>,
        _new_node: &NodeRef<'_>,
        _flags: ChangeFlags,
    ) {
    }
    #[inline]
    fn focus_moved(&mut self, _old_node: Option<&NodeRef<'_>>, _new_node: Option<&NodeRef<'_>>) {}
    #[inline]
    fn node_removed(&mut self, _node: &NodeRef<'_>) {}
}

/// Canonical entry stored per live node in [`A11yTree`].
///
/// Packs `print: u64` and `pass: u32` alongside `parent_id: NodeId` and `parent_index: u32`
/// (`u32::MAX` = `None`) into the exact `24 B` previously used by `Option<(NodeId, usize)>`.
#[derive(Clone, Debug)]
pub struct NodeEntry {
    pub node: Node,
    parent_id: NodeId,
    /// Runtime walk fingerprint last committed for this node (`0` when externally built).
    pub print: u64,
    parent_index: u32,
    /// Monotonic pass counter used for `O(unmounted)` pruning without scanning unchanged nodes.
    pub pass: u32,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<NodeEntry>() <= 152);

impl NodeEntry {
    #[inline]
    pub fn new(node: Node, print: u64, pass: u32) -> Self {
        Self {
            node,
            parent_id: NodeId(0),
            print,
            parent_index: NO_PARENT_INDEX,
            pass,
        }
    }

    #[inline]
    pub fn parent(&self) -> Option<(NodeId, usize)> {
        (self.parent_index != NO_PARENT_INDEX)
            .then_some((self.parent_id, self.parent_index as usize))
    }

    #[inline]
    pub(crate) fn set_parent(&mut self, parent: Option<(NodeId, usize)>) {
        match parent {
            Some((id, idx)) => {
                self.parent_id = id;
                self.parent_index =
                    u32::try_from(idx).expect("A11yTree child count exceeds u32::MAX - 1");
                assert_ne!(self.parent_index, NO_PARENT_INDEX);
            }
            None => {
                self.parent_id = NodeId(0);
                self.parent_index = NO_PARENT_INDEX;
            }
        }
    }

    /// Approximate Rust heap bytes owned by `self.node`.
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        self.node.heap_bytes()
    }
}

/// Thread-safe handle to the single canonical [`A11yTree`] shared between Rune's runtime walk
/// and the active platform accessibility bridge (`macos`, `windows`, `linux`, `android`, `ios`).
#[derive(Clone, Debug)]
pub struct SharedA11yTree(Arc<RwLock<A11yTree>>);

impl Default for SharedA11yTree {
    #[inline]
    fn default() -> Self {
        Self::empty()
    }
}

impl SharedA11yTree {
    #[inline]
    pub fn new(tree: A11yTree) -> Self {
        Self(Arc::new(RwLock::new(tree)))
    }

    /// Empty placeholder tree prior to the initial full build.
    #[inline]
    pub fn empty() -> Self {
        Self::new(A11yTree::empty())
    }

    #[inline]
    pub fn read(&self) -> RwLockReadGuard<'_, A11yTree> {
        self.0.read().unwrap_or_else(|e| e.into_inner())
    }

    #[inline]
    pub fn write(&self) -> RwLockWriteGuard<'_, A11yTree> {
        self.0.write().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(all(test, target_os = "macos", feature = "macos"))]
    #[inline]
    pub(crate) fn try_write(&self) -> Option<RwLockWriteGuard<'_, A11yTree>> {
        self.0.try_write().ok()
    }

    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Canonical mutable accessibility tree shared by Rune's runtime and the active platform bridge.
///
/// Updates swap nodes in place and reuse persistent `O(delta)` transaction scratch buffers for
/// pre-update comparison during change callbacks, avoiding full-tree clones and per-frame
/// delta-map allocations.
#[derive(Debug)]
pub struct A11yTree {
    nodes: FxHashMap<NodeId, NodeEntry>,
    stats: NodeStats,
    root_id: NodeId,
    focus_id: NodeId,
    is_host_focused: bool,
    tree_info: TreeInfo,
    tree_id: TreeId,
    tx: tx::TxScratch,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct NodeStats {
    heap_bytes: usize,
    suppressed_text_runs: usize,
    text_runs: usize,
}

impl NodeStats {
    #[inline]
    pub(super) fn of(node: &Node) -> Self {
        Self {
            heap_bytes: node.heap_bytes(),
            suppressed_text_runs: usize::from(node.is_text_runs_suppressed()),
            text_runs: usize::from(node.role() == Role::TextRun),
        }
    }

    #[inline]
    pub(super) fn add(&mut self, delta: Self) {
        self.heap_bytes += delta.heap_bytes;
        self.suppressed_text_runs += delta.suppressed_text_runs;
        self.text_runs += delta.text_runs;
    }

    #[inline]
    pub(super) fn sub(&mut self, delta: Self) {
        self.heap_bytes -= delta.heap_bytes;
        self.suppressed_text_runs -= delta.suppressed_text_runs;
        self.text_runs -= delta.text_runs;
    }
}

#[derive(Clone, Copy)]
pub(crate) enum TreeView<'a> {
    Live(&'a A11yTree),
    Delta {
        live: &'a A11yTree,
        overrides: &'a FxHashMap<NodeId, Option<NodeEntry>>,
        parent_overrides: &'a FxHashMap<NodeId, Option<(NodeId, usize)>>,
        root_id: NodeId,
        focus_id: NodeId,
        is_host_focused: bool,
    },
}

impl<'a> TreeView<'a> {
    #[inline]
    pub(super) fn root_id(self) -> NodeId {
        match self {
            Self::Live(t) => t.root_id,
            Self::Delta { root_id, .. } => root_id,
        }
    }

    #[inline]
    pub(super) fn focus_id(self) -> NodeId {
        match self {
            Self::Live(t) => t.focus_id,
            Self::Delta { focus_id, .. } => focus_id,
        }
    }

    #[inline]
    pub(super) fn is_host_focused(self) -> bool {
        match self {
            Self::Live(t) => t.is_host_focused,
            Self::Delta {
                is_host_focused, ..
            } => is_host_focused,
        }
    }

    #[inline]
    pub(super) fn tree_id(self) -> TreeId {
        match self {
            Self::Live(t) => t.tree_id,
            Self::Delta { live, .. } => live.tree_id,
        }
    }

    #[inline]
    pub(super) fn entry(self, id: NodeId) -> Option<(&'a Node, Option<(NodeId, usize)>)> {
        match self {
            Self::Live(t) => t.nodes.get(&id).map(|e| (&e.node, e.parent())),
            Self::Delta {
                live,
                overrides,
                parent_overrides,
                ..
            } => {
                if let Some(opt) = overrides.get(&id) {
                    opt.as_ref().map(|e| (&e.node, e.parent()))
                } else {
                    let e = live.nodes.get(&id)?;
                    let parent = parent_overrides.get(&id).copied().unwrap_or_else(|| e.parent());
                    Some((&e.node, parent))
                }
            }
        }
    }

    #[inline]
    pub(crate) fn node_by_id(self, id: NodeId) -> Option<NodeRef<'a>> {
        let (node, parent) = self.entry(id)?;
        Some(NodeRef::new(self, id, node, parent))
    }

    /// Resolves the effective focused node ID inside the tree by following `active_descendant()`
    /// links from `focus_id` (cycle-safe).
    pub(super) fn resolved_focus_id_ignoring_host(self) -> Option<NodeId> {
        let mut cur_id = self.focus_id();
        let (mut cur_node, _) = self.entry(cur_id)?;
        let mut hops = 0u8;
        while let Some(desc_id) = cur_node.active_descendant() {
            if desc_id == cur_id || hops >= 32 {
                break;
            }
            let Some((next_node, _)) = self.entry(desc_id) else {
                break;
            };
            cur_id = desc_id;
            cur_node = next_node;
            hops += 1;
        }
        Some(cur_id)
    }

    #[inline]
    pub(super) fn resolved_focus_id(self) -> Option<NodeId> {
        if !self.is_host_focused() {
            return None;
        }
        self.resolved_focus_id_ignoring_host()
    }

    #[inline]
    pub(super) fn focus(self) -> Option<NodeRef<'a>> {
        self.resolved_focus_id().and_then(|id| self.node_by_id(id))
    }

    #[cfg(all(target_os = "windows", feature = "windows"))]
    #[inline]
    pub(crate) fn has_suppressed_text_runs(self) -> bool {
        match self {
            Self::Live(t) => t.stats.suppressed_text_runs != 0,
            Self::Delta { .. } => true,
        }
    }

    #[cfg(all(target_os = "windows", feature = "windows"))]
    #[inline]
    pub(crate) fn has_text_runs(self) -> bool {
        match self {
            Self::Live(t) => t.stats.text_runs != 0,
            Self::Delta { .. } => true,
        }
    }
}

impl A11yTree {
    /// Empty placeholder tree prior to the initial full build.
    pub fn empty() -> Self {
        Self {
            nodes: FxHashMap::default(),
            stats: NodeStats::default(),
            root_id: NodeId(0),
            focus_id: NodeId(0),
            is_host_focused: false,
            tree_info: TreeInfo::new(NodeId(0)),
            tree_id: TreeId::ROOT,
            tx: tx::TxScratch::default(),
        }
    }

    /// Builds a new tree from an initial full [`TreeUpdate`].
    pub fn new(update: TreeUpdate, is_host_focused: bool) -> Self {
        let tree_info = update
            .tree
            .expect("initial TreeUpdate must include TreeInfo");
        let mut tree = Self::empty();
        tree.is_host_focused = is_host_focused;
        tree.reset_full_with_prints(
            tree_info,
            update.tree_id,
            update.focus,
            0,
            update.nodes.into_iter().map(|(id, node)| (id, node, 0)),
        );
        tree
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    #[inline]
    pub fn root_id(&self) -> NodeId {
        self.root_id
    }

    #[inline]
    pub fn tree_id(&self) -> TreeId {
        self.tree_id
    }

    #[inline]
    pub fn tree_info(&self) -> &TreeInfo {
        &self.tree_info
    }

    #[inline]
    pub fn toolkit_name(&self) -> &'static str {
        self.tree_info.toolkit_name.unwrap_or("Rune")
    }

    #[inline]
    pub fn toolkit_version(&self) -> Option<&'static str> {
        self.tree_info
            .toolkit_version
            .filter(|_| self.tree_info.toolkit_name.is_some())
    }

    #[inline]
    pub fn is_host_focused(&self) -> bool {
        self.is_host_focused
    }

    #[inline]
    pub fn set_host_focused(&mut self, is_focused: bool) {
        self.is_host_focused = is_focused;
    }

    #[inline]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    #[inline]
    pub fn contains_node(&self, id: NodeId) -> bool {
        self.nodes.contains_key(&id)
    }

    #[inline]
    pub fn entry(&self, id: NodeId) -> Option<&NodeEntry> {
        self.nodes.get(&id)
    }

    #[inline]
    pub fn nodes_capacity(&self) -> usize {
        self.nodes.capacity()
    }

    /// Incrementally maintained total Rust heap bytes owned by this tree (`nodes` table +
    /// per-node heap allocations + persistent transaction scratch capacity).
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        self.nodes.capacity() * core::mem::size_of::<(NodeId, NodeEntry)>()
            + self.stats.heap_bytes
            + self.tx.heap_bytes()
    }

    /// Recomputes `node_heap_bytes` by scanning all live nodes (for invariant checks in tests).
    #[inline]
    pub fn exact_node_heap_bytes(&self) -> usize {
        self.nodes.values().map(NodeEntry::heap_bytes).sum()
    }

    /// Incrementally maintained sum of `NodeEntry::heap_bytes()` across live nodes.
    #[inline]
    pub fn tracked_node_heap_bytes(&self) -> usize {
        self.stats.heap_bytes
    }

    /// Whether any live node currently sets `NodeFlags::TEXT_RUNS_SUPPRESSED` (`O(1)`).
    #[inline]
    pub fn has_suppressed_text_runs(&self) -> bool {
        self.stats.suppressed_text_runs != 0
    }

    /// Whether any live node currently has `Role::TextRun` (`O(1)`).
    #[inline]
    pub fn has_text_runs(&self) -> bool {
        self.stats.text_runs != 0
    }

    /// Counts live nodes whose raw `NodeId` satisfies `pred`.
    #[inline]
    pub fn count_nodes_matching(&self, mut pred: impl FnMut(u64) -> bool) -> usize {
        self.nodes.keys().filter(|id| pred(id.0)).count()
    }

    /// Shrinks the live node table down toward `target_cap`.
    #[inline]
    pub fn shrink_nodes_to(&mut self, target_cap: usize) {
        self.nodes.shrink_to(target_cap);
    }

    /// Releases oversized transient capacity from the reusable transaction scratch buffers.
    #[inline]
    pub fn shrink_scratch_if_oversized(&mut self) {
        self.tx.shrink_if_oversized();
    }

    #[inline]
    pub fn root(&self) -> NodeRef<'_> {
        TreeView::Live(self)
            .node_by_id(self.root_id)
            .expect("root node must exist in A11yTree")
    }

    #[inline]
    pub fn node_by_id(&self, id: NodeId) -> Option<NodeRef<'_>> {
        TreeView::Live(self).node_by_id(id)
    }

    #[inline]
    pub fn focus(&self) -> Option<NodeRef<'_>> {
        TreeView::Live(self).focus()
    }

    #[inline]
    pub fn focus_id(&self) -> NodeId {
        self.focus_id
    }

    #[inline]
    pub fn focus_id_in_tree(&self) -> NodeId {
        self.focus_id
    }

    #[inline]
    pub fn focus_in_tree(&self) -> NodeRef<'_> {
        TreeView::Live(self)
            .resolved_focus_id_ignoring_host()
            .and_then(|id| self.node_by_id(id))
            .unwrap_or_else(|| self.root())
    }

    #[inline]
    pub fn locate_node(&self, id: NodeId) -> Option<(NodeId, TreeId)> {
        self.nodes.contains_key(&id).then_some((id, self.tree_id))
    }

    fn populate_nodes_with_prints(
        &mut self,
        tree_info: TreeInfo,
        tree_id: TreeId,
        focus: NodeId,
        pass: u32,
        nodes: &mut dyn Iterator<Item = (NodeId, Node, u64)>,
    ) {
        self.root_id = tree_info.root;
        self.focus_id = focus;
        self.tree_info = tree_info;
        self.tree_id = tree_id;
        let (lower, _) = nodes.size_hint();
        if lower > self.nodes.capacity() {
            self.nodes.reserve(lower);
        }
        for (id, node, print) in nodes {
            let delta = NodeStats::of(&node);
            if let Some(prev) = self.nodes.insert(id, NodeEntry::new(node, print, pass)) {
                self.stats.sub(NodeStats::of(&prev.node));
            }
            self.stats.add(delta);
        }
        tx::link_parents(&mut self.nodes, self.root_id, &mut self.tx);
    }

    /// Populates `self` from a full set of `(id, node, print)` entries in place with zero diff
    /// callbacks and zero per-parent `Box<[NodeId]>` allocations.
    #[inline]
    pub fn reset_full_with_prints(
        &mut self,
        tree_info: TreeInfo,
        tree_id: TreeId,
        focus: NodeId,
        pass: u32,
        nodes: impl IntoIterator<Item = (NodeId, Node, u64)>,
    ) {
        let mut iter = nodes.into_iter();
        self.reset_full_with_prints_inner(tree_info, tree_id, focus, pass, &mut iter);
    }

    #[inline(never)]
    fn reset_full_with_prints_inner(
        &mut self,
        tree_info: TreeInfo,
        tree_id: TreeId,
        focus: NodeId,
        pass: u32,
        nodes: &mut dyn Iterator<Item = (NodeId, Node, u64)>,
    ) {
        self.tx.clear();
        self.nodes.clear();
        self.stats = NodeStats::default();
        self.populate_nodes_with_prints(tree_info, tree_id, focus, pass, nodes);
    }

    /// Replaces `self` with a full set of `(id, node, print)` entries and notifies `handler` of
    /// additions, updates, removals, and focus changes against the prior contents.
    #[inline]
    pub fn apply_full_with_prints<H: BridgeChangeHandler + ?Sized>(
        &mut self,
        tree_info: TreeInfo,
        tree_id: TreeId,
        focus: NodeId,
        pass: u32,
        nodes: impl IntoIterator<Item = (NodeId, Node, u64)>,
        handler: &mut H,
    ) {
        let old_tree = {
            let mut iter = nodes.into_iter();
            self.swap_full_with_prints(tree_info, tree_id, focus, pass, &mut iter)
        };
        self.apply_full_notify(old_tree, &mut HandlerRef(handler));
    }

    #[inline(never)]
    fn swap_full_with_prints(
        &mut self,
        tree_info: TreeInfo,
        tree_id: TreeId,
        focus: NodeId,
        pass: u32,
        nodes: &mut dyn Iterator<Item = (NodeId, Node, u64)>,
    ) -> Self {
        self.tx.clear();
        let old_tree = Self {
            nodes: core::mem::take(&mut self.nodes),
            stats: core::mem::take(&mut self.stats),
            root_id: self.root_id,
            focus_id: self.focus_id,
            is_host_focused: self.is_host_focused,
            tree_info: self.tree_info,
            tree_id: self.tree_id,
            tx: tx::TxScratch::default(),
        };
        self.populate_nodes_with_prints(tree_info, tree_id, focus, pass, nodes);
        old_tree
    }

    #[inline(never)]
    fn apply_full_notify(&self, old_tree: Self, handler: &mut dyn BridgeChangeHandler) {
        let old_view = TreeView::Live(&old_tree);
        let new_view = TreeView::Live(self);
        let mut updated_ids: FxHashSet<NodeId> = FxHashSet::default();
        let diff_entry = |old_e: &NodeEntry, new_e: &NodeEntry| {
            let f = tx::diff_node(&old_e.node, &new_e.node);
            if old_e.parent().map(|(p, _)| p) != new_e.parent().map(|(p, _)| p) {
                f.union(ChangeFlags::RELATIONS_OR_META)
            } else {
                f
            }
        };
        for (&id, entry) in &self.nodes {
            if !old_tree.nodes.contains_key(&id) {
                if let Some(n) = new_view.node_by_id(id) {
                    handler.node_added(&n);
                }
            } else if entry.node.role() == Role::TextRun {
                let flags = diff_entry(&old_tree.nodes[&id], entry);
                if !flags.is_empty()
                    && let (Some(o), Some(n)) = (old_view.node_by_id(id), new_view.node_by_id(id))
                {
                    updated_ids.insert(id);
                    handler.node_updated(&o, &n, flags);
                }
            }
        }
        for &id in old_tree.nodes.keys() {
            if !self.nodes.contains_key(&id)
                && let Some(o) = old_view.node_by_id(id)
            {
                handler.node_removed(&o);
            }
        }
        for (&id, entry) in &self.nodes {
            if entry.node.role() != Role::TextRun
                && let Some(old_entry) = old_tree.nodes.get(&id)
            {
                let flags = diff_entry(old_entry, entry);
                if !flags.is_empty()
                    && let (Some(o), Some(n)) = (old_view.node_by_id(id), new_view.node_by_id(id))
                {
                    updated_ids.insert(id);
                    handler.node_updated(&o, &n, flags);
                }
            }
        }
        tx::emit_focus_change(
            old_view,
            new_view,
            |id| {
                !old_tree.nodes.contains_key(&id)
                    || !self.nodes.contains_key(&id)
                    || updated_ids.contains(&id)
            },
            handler,
        );
    }

    #[inline(never)]
    fn emit_delta_focus_change(
        &mut self,
        old_focus_id: NodeId,
        old_host_focused: bool,
        handler: &mut dyn BridgeChangeHandler,
    ) {
        self.tx.clear();
        let old_view = TreeView::Delta {
            live: self,
            overrides: &self.tx.old_overrides,
            parent_overrides: &self.tx.old_parent_overrides,
            root_id: self.root_id,
            focus_id: old_focus_id,
            is_host_focused: old_host_focused,
        };
        tx::emit_focus_change(old_view, TreeView::Live(self), |_| false, handler);
    }

    /// `O(1)` focus-only swap with zero heap allocations.
    #[inline]
    pub fn apply_focus_only<H: BridgeChangeHandler + ?Sized>(&mut self, focus: NodeId, handler: &mut H) {
        if self.focus_id != focus {
            let old = core::mem::replace(&mut self.focus_id, focus);
            self.emit_delta_focus_change(old, self.is_host_focused, &mut HandlerRef(handler));
        }
    }

    /// Applies `update` in place and notifies `handler` of additions, updates, removals, and focus
    /// changes without cloning unchanged nodes.
    #[inline]
    pub fn apply_update<H: BridgeChangeHandler + ?Sized>(&mut self, update: TreeUpdate, handler: &mut H) {
        self.apply_update_inner(update, &mut HandlerRef(handler));
    }

    #[inline(never)]
    fn apply_update_inner(&mut self, update: TreeUpdate, handler: &mut dyn BridgeChangeHandler) {
        if let Some(tree_info) = update.tree {
            let old_tree = {
                let mut iter = update.nodes.into_iter().map(|(id, node)| (id, node, 0));
                self.swap_full_with_prints(tree_info, update.tree_id, update.focus, 0, &mut iter)
            };
            self.apply_full_notify(old_tree, handler);
            return;
        }
        if update.kind == UpdateKind::FocusOnly || update.nodes.is_empty() {
            if self.focus_id != update.focus {
                let old = core::mem::replace(&mut self.focus_id, update.focus);
                self.emit_delta_focus_change(old, self.is_host_focused, handler);
            }
            return;
        }
        let (kind, focus, nodes) = (update.kind, update.focus, update.nodes);
        self.transact(
            kind,
            DetachMode::Auto,
            focus,
            |tx| {
                for (id, node) in nodes {
                    let _ = tx.upsert(id, node, 0, 0, false);
                }
            },
            handler,
        );
    }

    /// Updates whether the host window holds keyboard focus and fires `focus_moved` if effective
    /// focus changed.
    #[inline]
    pub fn update_host_focus<H: BridgeChangeHandler + ?Sized>(&mut self, is_focused: bool, handler: &mut H) {
        if self.is_host_focused != is_focused {
            let old = core::mem::replace(&mut self.is_host_focused, is_focused);
            self.emit_delta_focus_change(self.focus_id, old, &mut HandlerRef(handler));
        }
    }
}

struct HandlerRef<'a, H: ?Sized>(&'a mut H);
impl<H: BridgeChangeHandler + ?Sized> BridgeChangeHandler for HandlerRef<'_, H> {
    fn node_added(&mut self, n: &NodeRef<'_>) { self.0.node_added(n); }
    fn node_updated(&mut self, o: &NodeRef<'_>, n: &NodeRef<'_>, f: ChangeFlags) { self.0.node_updated(o, n, f); }
    fn focus_moved(&mut self, o: Option<&NodeRef<'_>>, n: Option<&NodeRef<'_>>) { self.0.focus_moved(o, n); }
    fn node_removed(&mut self, n: &NodeRef<'_>) { self.0.node_removed(n); }
}

mod iter;
mod node_ref;
mod tx;

pub use node_ref::NodeRef;
pub(crate) use node_ref::has_distinct_items;
pub use tx::{DetachMode, TreeTx, UpsertOutcome};

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;