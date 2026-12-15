//! Canonical accessibility tree (`A11yTree`), in-place delta updates, and [`NodeRef`] queries.

#![forbid(unsafe_code)]

use std::collections::VecDeque;

use rune_core::fx::{FxHashMap, FxHashSet};

use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::Role;

pub(crate) const PASSWORD_MASKING_CHARACTER: char = '\u{2022}';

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

/// Callback interface notified during [`A11yTree::apply_update`] and [`A11yTree::update_host_focus`].
pub trait BridgeChangeHandler {
    fn node_added(&mut self, node: &NodeRef<'_>);
    fn node_updated(&mut self, old_node: &NodeRef<'_>, new_node: &NodeRef<'_>, flags: ChangeFlags);
    fn focus_moved(&mut self, old_node: Option<&NodeRef<'_>>, new_node: Option<&NodeRef<'_>>);
    fn node_removed(&mut self, node: &NodeRef<'_>);
}

/// Canonical entry stored per live node in [`A11yTree`].
#[derive(Clone, Debug)]
pub struct NodeEntry {
    pub node: Node,
    pub parent: Option<(NodeId, usize)>,
}

/// Canonical mutable accessibility tree owned by a platform bridge.
///
/// Updates swap nodes in place and keep only an `O(delta)` overlay map for pre-update
/// comparison during change callbacks, avoiding full-tree clones.
#[derive(Debug)]
pub struct A11yTree {
    nodes: FxHashMap<NodeId, NodeEntry>,
    root_id: NodeId,
    focus_id: NodeId,
    is_host_focused: bool,
    tree_info: TreeInfo,
    tree_id: TreeId,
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
            Self::Delta { is_host_focused, .. } => is_host_focused,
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
            Self::Live(t) => t.nodes.get(&id).map(|e| (&e.node, e.parent)),
            Self::Delta {
                live,
                overrides,
                parent_overrides,
                ..
            } => {
                if let Some(opt) = overrides.get(&id) {
                    opt.as_ref().map(|e| (&e.node, e.parent))
                } else {
                    let e = live.nodes.get(&id)?;
                    let parent = parent_overrides.get(&id).copied().unwrap_or(e.parent);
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
    /// links from `focus_id` (cycle-safe, matching AccessKit focus semantics).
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
}

fn diff_node(old: &Node, new: &Node) -> ChangeFlags {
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

impl A11yTree {
    /// Builds a new tree from an initial full [`TreeUpdate`].
    pub fn new(update: TreeUpdate, is_host_focused: bool) -> Self {
        let tree_info = update
            .tree
            .expect("initial TreeUpdate must include TreeInfo");
        let root_id = tree_info.root;
        let focus_id = update.focus;
        let tree_id = update.tree_id;
        let mut nodes = FxHashMap::with_capacity_and_hasher(update.nodes.len(), Default::default());
        for (id, node) in update.nodes {
            nodes.insert(id, NodeEntry { node, parent: None });
        }
        link_parents(&mut nodes, root_id);
        Self {
            nodes,
            root_id,
            focus_id,
            is_host_focused,
            tree_info,
            tree_id,
        }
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

    #[inline] pub fn toolkit_name(&self) -> &str { self.tree_info.toolkit_name.as_deref().unwrap_or("Rune") }
    #[inline] pub fn toolkit_version(&self) -> Option<&str> { self.tree_info.toolkit_version.as_deref().filter(|_| self.tree_info.toolkit_name.is_some()) }

    #[inline]
    pub fn is_host_focused(&self) -> bool {
        self.is_host_focused
    }

    #[inline]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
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

    /// Applies `update` in place and notifies `handler` of additions, updates, removals, and focus
    /// changes without cloning unchanged nodes.
    pub fn apply_update(&mut self, update: TreeUpdate, handler: &mut impl BridgeChangeHandler) {
        if let Some(tree_info) = update.tree {
            self.apply_full_update(tree_info, update.tree_id, update.focus, update.nodes, handler);
            return;
        }

        // O(1) focus-only fast path.
        if update.kind == UpdateKind::FocusOnly || update.nodes.is_empty() {
            let old_focus_id = self.focus_id;
            if old_focus_id == update.focus {
                return;
            }
            self.focus_id = update.focus;
            let empty_overrides = FxHashMap::default();
            let empty_parents = FxHashMap::default();
            let old_view = TreeView::Delta {
                live: self,
                overrides: &empty_overrides,
                parent_overrides: &empty_parents,
                root_id: self.root_id,
                focus_id: old_focus_id,
                is_host_focused: self.is_host_focused,
            };
            emit_focus_change(old_view, TreeView::Live(self), |_| false, handler);
            return;
        }

        let old_root = self.root_id;
        let old_focus_id = self.focus_id;
        let old_host_focused = self.is_host_focused;

        let mut old_overrides: FxHashMap<NodeId, Option<NodeEntry>> =
            FxHashMap::with_capacity_and_hasher(update.nodes.len(), Default::default());
        let mut old_parent_overrides: FxHashMap<NodeId, Option<(NodeId, usize)>> =
            FxHashMap::default();
        let mut added: Vec<NodeId> = Vec::new();
        let mut updated: Vec<(NodeId, ChangeFlags)> = Vec::new();
        let mut updated_idx: FxHashMap<NodeId, usize> = FxHashMap::default();
        let mut children_changed: Vec<(NodeId, Box<[NodeId]>)> = Vec::new();

        let scrolled_only = update.kind == UpdateKind::ScrolledOnly;
        for (id, new_node) in update.nodes {
            if let Some(entry) = self.nodes.get_mut(&id) {
                let prev_node = core::mem::replace(&mut entry.node, new_node);
                let kids_changed = prev_node.children() != entry.node.children();
                if kids_changed {
                    children_changed.push((id, prev_node.children().into()));
                }
                // True ScrolledOnly fast path: skip full NodeMore property diffing on pure
                // scroll/sticky bounds updates when structural/text fields are unchanged.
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
                let prev_parent = entry.parent;
                old_overrides
                    .entry(id)
                    .or_insert_with(|| Some(NodeEntry { node: prev_node, parent: prev_parent }));
                if !flags.is_empty() {
                    if let Some(&idx) = updated_idx.get(&id) {
                        updated[idx].1 = updated[idx].1.union(flags);
                    } else if old_overrides.get(&id).is_some_and(Option::is_some) {
                        updated_idx.insert(id, updated.len());
                        updated.push((id, flags));
                    }
                }
            } else {
                self.nodes.insert(id, NodeEntry { node: new_node, parent: None });
                old_overrides.entry(id).or_insert(None);
                added.push(id);
            }
        }

        // Re-link parents for every updated parent AND every newly added parent BEFORE pruning
        // detached subtrees, so wrapping an existing child inside a brand-new container updates
        // its parent pointer instead of falsely deleting it.
        let mut relink_parents = |parent_id: NodeId| {
            let Some(kids_ref) = self.nodes.get(&parent_id).map(|e| e.node.children()) else {
                return;
            };
            if kids_ref.is_empty() {
                return;
            }
            let new_children: Box<[NodeId]> = kids_ref.into();
            for (idx, &child_id) in new_children.iter().enumerate() {
                if let Some(child_entry) = self.nodes.get_mut(&child_id) {
                    let new_parent = Some((parent_id, idx));
                    if child_entry.parent != new_parent {
                        let old_parent_id = child_entry.parent.map(|(p, _)| p);
                        if !old_overrides.contains_key(&child_id) {
                            old_parent_overrides.entry(child_id).or_insert(child_entry.parent);
                        }
                        child_entry.parent = new_parent;
                        if old_parent_id != Some(parent_id) && !matches!(old_overrides.get(&child_id), Some(None)) {
                            if let Some(&u_idx) = updated_idx.get(&child_id) {
                                updated[u_idx].1 = updated[u_idx].1.union(ChangeFlags::RELATIONS_OR_META);
                            } else {
                                updated_idx.insert(child_id, updated.len());
                                updated.push((child_id, ChangeFlags::RELATIONS_OR_META));
                            }
                        }
                    }
                }
            }
        };
        for (parent_id, _) in &children_changed {
            relink_parents(*parent_id);
        }
        for &new_id in &added {
            relink_parents(new_id);
        }

        let mut removed: Vec<NodeId> = Vec::new();
        if !children_changed.is_empty() {
            // Collect detached subtrees: old children whose parent is still pointing at an updated
            // parent that no longer lists them. Switch to an O(1) FxHashSet past 8 children.
            let mut detach_queue: VecDeque<NodeId> = VecDeque::new();
            for (parent_id, old_children) in &children_changed {
                let cur_children = self
                    .nodes
                    .get(parent_id)
                    .map(|e| e.node.children())
                    .unwrap_or(&[]);
                let cur_set: Option<FxHashSet<NodeId>> = (cur_children.len() > 8)
                    .then(|| cur_children.iter().copied().collect());
                for &old_child in old_children.iter() {
                    let still_present = match &cur_set {
                        Some(set) => set.contains(&old_child),
                        None => cur_children.contains(&old_child),
                    };
                    if !still_present
                        && self
                            .nodes
                            .get(&old_child)
                            .is_some_and(|e| e.parent.map(|(p, _)| p) == Some(*parent_id))
                    {
                        detach_queue.push_back(old_child);
                    }
                }
            }

            while let Some(rem_id) = detach_queue.pop_front() {
                if let Some(rem_entry) = self.nodes.remove(&rem_id) {
                    for &child_id in rem_entry.node.children() {
                        if self
                            .nodes
                            .get(&child_id)
                            .is_some_and(|e| e.parent.map(|(p, _)| p) == Some(rem_id))
                        {
                            detach_queue.push_back(child_id);
                        }
                    }
                    let was_in_old = match old_overrides.get(&rem_id) {
                        Some(Some(_)) => true,
                        Some(None) => false,
                        None => {
                            let orig_parent = old_parent_overrides
                                .get(&rem_id)
                                .copied()
                                .unwrap_or(rem_entry.parent);
                            old_overrides.insert(
                                rem_id,
                                Some(NodeEntry {
                                    node: rem_entry.node,
                                    parent: orig_parent,
                                }),
                            );
                            true
                        }
                    };
                    if was_in_old {
                        removed.push(rem_id);
                    }
                }
            }
        }

        // Emit TextRun updates before their parent TextInput so EventGenerator records
        // text_changed hints before deriving AXSelectedTextChanged metadata.
        updated.sort_by_key(|&(id, _)| {
            usize::from(
                self.nodes
                    .get(&id)
                    .is_none_or(|e| e.node.role() != Role::TextRun),
            )
        });

        self.focus_id = update.focus;
        let old_view = TreeView::Delta {
            live: self,
            overrides: &old_overrides,
            parent_overrides: &old_parent_overrides,
            root_id: old_root,
            focus_id: old_focus_id,
            is_host_focused: old_host_focused,
        };
        let new_view = TreeView::Live(self);

        for &id in &added {
            if let Some(node) = new_view.node_by_id(id) {
                handler.node_added(&node);
            }
        }
        for &id in &removed {
            if let Some(old_node) = old_view.node_by_id(id) {
                handler.node_removed(&old_node);
            }
        }
        for &(id, flags) in &updated {
            if let (Some(old_node), Some(new_node)) =
                (old_view.node_by_id(id), new_view.node_by_id(id))
            {
                handler.node_updated(&old_node, &new_node, flags);
            }
        }
        emit_focus_change(
            old_view,
            new_view,
            |id| updated_idx.contains_key(&id) || matches!(old_overrides.get(&id), Some(None)) || !self.nodes.contains_key(&id),
            handler,
        );
    }

    fn apply_full_update(
        &mut self,
        tree_info: TreeInfo,
        tree_id: TreeId,
        focus: NodeId,
        nodes_vec: Vec<(NodeId, Node)>,
        handler: &mut impl BridgeChangeHandler,
    ) {
        let old_tree = Self {
            nodes: core::mem::take(&mut self.nodes),
            root_id: self.root_id,
            focus_id: self.focus_id,
            is_host_focused: self.is_host_focused,
            tree_info: self.tree_info.clone(),
            tree_id: self.tree_id,
        };
        self.root_id = tree_info.root;
        self.focus_id = focus;
        self.tree_info = tree_info;
        self.tree_id = tree_id;
        self.nodes.reserve(nodes_vec.len());
        for (id, node) in nodes_vec {
            self.nodes.insert(id, NodeEntry { node, parent: None });
        }
        link_parents(&mut self.nodes, self.root_id);

        let old_view = TreeView::Live(&old_tree);
        let new_view = TreeView::Live(self);
        let mut updated_ids: FxHashSet<NodeId> = FxHashSet::default();
        let diff_entry = |old_e: &NodeEntry, new_e: &NodeEntry| {
            let f = diff_node(&old_e.node, &new_e.node);
            if old_e.parent.map(|(p, _)| p) != new_e.parent.map(|(p, _)| p) { f.union(ChangeFlags::RELATIONS_OR_META) } else { f }
        };
        for (&id, entry) in &self.nodes {
            if !old_tree.nodes.contains_key(&id) {
                if let Some(n) = new_view.node_by_id(id) { handler.node_added(&n); }
            } else if entry.node.role() == Role::TextRun {
                let flags = diff_entry(&old_tree.nodes[&id], entry);
                if !flags.is_empty() && let (Some(o), Some(n)) = (old_view.node_by_id(id), new_view.node_by_id(id)) {
                    updated_ids.insert(id);
                    handler.node_updated(&o, &n, flags);
                }
            }
        }
        for &id in old_tree.nodes.keys() {
            if !self.nodes.contains_key(&id) && let Some(o) = old_view.node_by_id(id) { handler.node_removed(&o); }
        }
        for (&id, entry) in &self.nodes {
            if entry.node.role() != Role::TextRun && let Some(old_entry) = old_tree.nodes.get(&id) {
                let flags = diff_entry(old_entry, entry);
                if !flags.is_empty() && let (Some(o), Some(n)) = (old_view.node_by_id(id), new_view.node_by_id(id)) {
                    updated_ids.insert(id);
                    handler.node_updated(&o, &n, flags);
                }
            }
        }
        emit_focus_change(
            old_view,
            new_view,
            |id| !old_tree.nodes.contains_key(&id) || !self.nodes.contains_key(&id) || updated_ids.contains(&id),
            handler,
        );
    }

    /// Updates whether the host window holds keyboard focus and fires `focus_moved` if effective
    /// focus changed.
    pub fn update_host_focus(&mut self, is_focused: bool, handler: &mut impl BridgeChangeHandler) {
        let old_host_focused = self.is_host_focused;
        if old_host_focused == is_focused {
            return;
        }
        self.is_host_focused = is_focused;
        let empty_overrides = FxHashMap::default();
        let empty_parents = FxHashMap::default();
        let old_view = TreeView::Delta {
            live: self,
            overrides: &empty_overrides,
            parent_overrides: &empty_parents,
            root_id: self.root_id,
            focus_id: self.focus_id,
            is_host_focused: old_host_focused,
        };
        emit_focus_change(old_view, TreeView::Live(self), |_| false, handler);
    }
}

fn emit_focus_change(
    old_view: TreeView<'_>,
    new_view: TreeView<'_>,
    already_emitted: impl Fn(NodeId) -> bool,
    handler: &mut impl BridgeChangeHandler,
) {
    let (old_focus, new_focus) = (old_view.focus(), new_view.focus());
    let (old_id, new_id) = (old_focus.as_ref().map(NodeRef::id), new_focus.as_ref().map(NodeRef::id));
    if old_id == new_id { return; }
    for id in [old_id, new_id].into_iter().flatten() {
        if !already_emitted(id) && let (Some(o), Some(n)) = (old_view.node_by_id(id), new_view.node_by_id(id)) {
            handler.node_updated(&o, &n, ChangeFlags::SELECTION_OR_STATE);
        }
    }
    handler.focus_moved(old_focus.as_ref(), new_focus.as_ref());
}

fn link_parents(nodes: &mut FxHashMap<NodeId, NodeEntry>, root_id: NodeId) {
    let mut stack = vec![root_id];
    while let Some(parent_id) = stack.pop() {
        let children: Box<[NodeId]> = match nodes.get(&parent_id) {
            Some(e) => e.node.children().into(),
            None => continue,
        };
        for (idx, &child_id) in children.iter().enumerate() {
            if let Some(child_entry) = nodes.get_mut(&child_id) {
                child_entry.parent = Some((parent_id, idx));
                stack.push(child_id);
            }
        }
    }
}

mod iter;
mod node_ref;

pub use node_ref::NodeRef;
pub(crate) use node_ref::has_distinct_items;

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;