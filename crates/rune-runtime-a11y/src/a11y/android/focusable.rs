//! Per-role Android TalkBack `screenReaderFocusable` and `heading` policy, plus live tree
//! indexing for custom actions, collections, and pane titles.
//!
//! Android TalkBack treats a `ScrollView`'s single content child as a list item and merges all
//! non-focusable text descendants into one announcement unless text stops opt into
//! `AccessibilityNodeInfo.setScreenReaderFocusable(true)` (API 28+). Marking every `Label`
//! leaf splits composite rows and cards into separate swipes; instead we follow Chromium's
//! `BrowserAccessibilityAndroid` grouping rule:
//!
//! - `ListItem`, `Article`, `Heading`, and `Paragraph` keep their plain text grouped as one
//!   swipe stop (`screenReaderFocusable = true` on the grouping node when not already actionable,
//!   `false` on plain-text descendants inside them).
//! - `Heading` nodes additionally carry `isHeading = true` (API 28+).
//! - Standalone `Label` leaves (and standalone labelled `Image` leaves) outside any grouping
//!   ancestor or leaf control are marked `screenReaderFocusable = true`, so TalkBack walks them
//!   individually instead of collapsing a scroll viewport's content.
//! - The root `Window` node is never screen-reader focusable (it is made passive on the host).
#![cfg_attr(
    not(any(all(target_os = "android", feature = "accessibility"), test)),
    allow(dead_code)
)]

mod delta;
#[doc(hidden)] pub mod index;
mod ordinal;
mod patch;
mod scan;

use rune_a11y::{ActionRequest, Node, NodeId, Role, SharedA11yTree};
#[cfg(any(test, feature = "test-helpers"))]
use rune_a11y::{A11yTree, TreeUpdate};

pub(crate) use delta::AndroidDelta;
#[cfg(any(all(feature = "accessibility", target_os = "android"), test))]
pub(crate) use delta::TeeChangeHandler;
use index::{CachedNode, IndexScratch, IndexStats};

use super::semantics::{
    ActivePane, AndroidNodeSemantics, CustomActionIdMap, FOCUS_ACCESSIBILITY, FOCUS_INPUT,
    HOST_VIEW_ID, PaneEvent, diff_pane_events, resolve_custom_action_request,
};
use crate::runtime::HashMap;

/// Bitflag returned to `RuneView` for `AccessibilityNodeInfo.setScreenReaderFocusable(true)`.
#[doc(hidden)] pub const FLAG_SCREEN_READER_FOCUSABLE: i32 = 1 << 0;
/// Bitflag returned to `RuneView` for `AccessibilityNodeInfo.setHeading(true)`.
#[doc(hidden)] pub const FLAG_HEADING: i32 = 1 << 1;

/// Per-node Android accessibility presentation overrides computed from an AccessKit tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct AndroidNodeProps {
    /// API 28+ `AccessibilityNodeInfo.setScreenReaderFocusable(true)`.
    #[doc(hidden)] pub screen_reader_focusable: bool,
    /// API 28+ `AccessibilityNodeInfo.setHeading(true)`.
    #[doc(hidden)] pub heading: bool,
}

impl AndroidNodeProps {
    #[inline]
    #[doc(hidden)] pub const fn to_flags(self) -> i32 {
        let mut flags = 0;
        if self.screen_reader_focusable {
            flags |= FLAG_SCREEN_READER_FOCUSABLE;
        }
        if self.heading {
            flags |= FLAG_HEADING;
        }
        flags
    }

    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[inline]
    pub(super) const fn from_flags(flags: i32) -> Self {
        Self {
            screen_reader_focusable: (flags & FLAG_SCREEN_READER_FOCUSABLE) != 0,
            heading: (flags & FLAG_HEADING) != 0,
        }
    }
}

/// Roles that group plain-text descendants into a single TalkBack swipe stop.
#[inline]
#[doc(hidden)] pub const fn is_grouping_role(role: Role) -> bool {
    matches!(role, Role::ListItem | Role::Article | Role::Heading | Role::Paragraph)
}

#[inline]
const fn is_text_input(role: Role) -> bool {
    matches!(
        role,
        Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::EmailInput
            | Role::NumberInput
            | Role::PasswordInput
            | Role::PhoneNumberInput
            | Role::UrlInput
    )
}

#[inline]
const fn resets_grouping_scope(role: Role) -> bool {
    matches!(role, Role::Window | Role::Dialog | Role::AlertDialog | Role::ScrollView)
}

/// Whether `rune_a11y::android` maps `class_name` from a role that can ever carry Android focus
/// or heading overrides (`Label`, `Image`, or a grouping role mapped to `android.view.View`).
#[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn needs_flag_lookup(class_name: &str) -> bool {
    matches!(
        class_name,
        "android.widget.TextView" | "android.view.View" | "android.widget.ImageView"
    )
}

/// Android class name matching `rune_a11y::android::node::NodeWrapper::class_name`.
#[doc(hidden)] pub fn android_class_name(node: &Node) -> &'static str {
    match node.role() {
        Role::TextInput
        | Role::MultilineTextInput
        | Role::SearchInput
        | Role::EmailInput
        | Role::NumberInput
        | Role::PasswordInput
        | Role::PhoneNumberInput
        | Role::UrlInput => "android.widget.EditText",
        Role::Slider => "android.widget.SeekBar",
        Role::ColorWell
        | Role::ComboBox
        | Role::EditableComboBox
        | Role::DateInput
        | Role::DateTimeInput
        | Role::WeekInput
        | Role::MonthInput
        | Role::TimeInput => "android.widget.Spinner",
        Role::Button => {
            if node.toggled().is_some() {
                "android.widget.ToggleButton"
            } else {
                "android.widget.Button"
            }
        }
        Role::CheckBox => "android.widget.CheckBox",
        Role::RadioButton => "android.widget.RadioButton",
        Role::RadioGroup => "android.widget.RadioGroup",
        Role::Switch => "android.widget.ToggleButton",
        Role::Canvas | Role::Image | Role::SvgRoot => "android.widget.ImageView",
        Role::Meter | Role::ProgressIndicator => "android.widget.ProgressBar",
        Role::TabList => "android.widget.TabWidget",
        Role::Grid | Role::Table | Role::TreeGrid => "android.widget.GridView",
        Role::DescriptionList | Role::List | Role::ListBox | Role::ScrollView => {
            "android.widget.ListView"
        }
        Role::Dialog => "android.app.Dialog",
        Role::RootWebArea => "android.webkit.WebView",
        Role::MenuItem | Role::MenuItemCheckBox | Role::MenuItemRadio => "android.view.MenuItem",
        Role::Label => "android.widget.TextView",
        _ => "android.view.View",
    }
}

/// Lookup key extracted from an `AccessibilityNodeInfo` produced by `rune_a11y::android`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct NodeQuery<'a> {
    #[doc(hidden)] pub class_name: &'a str,
    #[doc(hidden)] pub bounds_px: Option<[i32; 4]>,
    #[doc(hidden)] pub content_description: Option<&'a str>,
    #[doc(hidden)] pub text: Option<&'a str>,
    #[doc(hidden)] pub child_count: usize,
    #[doc(hidden)] pub focusable: bool,
    #[doc(hidden)] pub clickable: bool,
}

#[derive(Clone, Debug)]
struct IndexedNode {
    id: NodeId,
    class_name: &'static str,
    bounds_px: Option<[i32; 4]>,
    content_description: Option<String>,
    text: Option<String>,
    child_count: usize,
    focusable: bool,
    clickable: bool,
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    props: AndroidNodeProps,
}

/// Live mirror of the active AccessKit tree used to compute per-role `screenReaderFocusable` /
/// `isHeading` flags, custom actions, collection metadata, and pane titles without patching
/// `rune_a11y::android`.
#[derive(Default)]
#[doc(hidden)] pub struct AndroidTreeIndex {
    shared: Option<SharedA11yTree>,
    dirty: bool,
    indexed: bool,
    full_dirty: bool,
    has_shared_edges: bool,
    last_root_id: Option<NodeId>,
    last_focus_id: Option<NodeId>,
    cached: HashMap<u64, CachedNode>,
    semantics_by_id: HashMap<u64, AndroidNodeSemantics>,
    entries_by_id: HashMap<u64, IndexedNode>,
    panes_by_id: HashMap<u64, ActivePane>,
    labelled_by_fwd: HashMap<u64, Vec<NodeId>>,
    labelled_by_rev: HashMap<u64, Vec<NodeId>>,
    pending_delta: AndroidDelta,
    scratch: IndexScratch,
    removed_ids: Vec<NodeId>,
    needs_full_prune: bool,
    vvid_to_node: HashMap<i32, NodeId>,
    node_to_vvid: HashMap<u64, i32>,
    custom_action_ids: CustomActionIdMap,
    accessibility_focus: Option<i32>,
    active_panes: Vec<(NodeId, ActivePane)>,
    pending_panes: Vec<(NodeId, ActivePane)>,
    panes_dirty: bool,
    panes_changed_since_diff: bool,
    has_initial_panes: bool,
    stats: IndexStats,
}

impl AndroidTreeIndex {
    #[inline]
    fn mark_full_dirty(&mut self) {
        self.dirty = true;
        self.full_dirty = true;
        self.pending_delta.full_rebuild = true;
    }

    /// Takes the reusable delta collector before an in-place `A11yTree` delta transaction.
    /// Marks `full_dirty` upfront so an unwound transaction falls back cleanly to a full rebuild.
    pub(crate) fn begin_delta(&mut self, shared: &SharedA11yTree) -> AndroidDelta {
        let eligible = self.indexed
            && !self.dirty
            && !self.full_dirty
            && !self.has_shared_edges
            && self.shared.as_ref().is_some_and(|s| s.ptr_eq(shared));
        self.dirty = true;
        self.full_dirty = true;
        let mut delta = std::mem::take(&mut self.pending_delta);
        delta.reset(eligible, self.cached.len());
        delta
    }

    #[inline]
    fn finish_delta(&mut self, delta: AndroidDelta) {
        if !delta.full_rebuild {
            self.full_dirty = false;
        }
        self.pending_delta = delta;
    }

    /// Binds `shared`, applies the captured transaction `delta` incrementally when eligible, and
    /// returns any pane transition events since the previous synced tree.
    pub(crate) fn sync_shared_delta_and_pane_events(
        &mut self,
        shared: SharedA11yTree,
        mut delta: AndroidDelta,
    ) -> Vec<PaneEvent> {
        if !self.shared.as_ref().is_some_and(|s| s.ptr_eq(&shared)) {
            delta.full_rebuild = true;
        }
        self.shared = Some(shared);
        self.finish_delta(delta);
        self.refresh_pane_events()
    }

    /// Binds `shared`, refreshes the semantic index directly from the canonical tree, and returns
    /// any pane transition events since the previous synced tree (zero mirror map, zero clones).
    #[cfg_attr(not(all(feature = "accessibility", target_os = "android")), allow(dead_code))]
    #[doc(hidden)] pub fn sync_shared_and_pane_events(&mut self, shared: SharedA11yTree) -> Vec<PaneEvent> {
        self.shared = Some(shared);
        self.mark_full_dirty();
        self.refresh_pane_events()
    }

    /// Applies an incremental or full [`TreeUpdate`] onto a test-owned canonical tree.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn apply_update(&mut self, update: &TreeUpdate) {
        if update.tree.is_some() {
            self.shared = Some(SharedA11yTree::new(A11yTree::new(update.clone(), true)));
            self.mark_full_dirty();
            return;
        }
        let Some(shared) = self.shared.clone() else {
            self.mark_full_dirty();
            return;
        };
        let mut delta = self.begin_delta(&shared);
        {
            let mut tree = shared.write();
            tree.apply_update(update.clone(), &mut delta);
        }
        self.finish_delta(delta);
    }

    /// Applies `update` in tests, refreshes the semantic index, and returns any pane transition
    /// events since the previous synced tree.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn apply_update_and_pane_events(&mut self, update: &TreeUpdate) -> Vec<PaneEvent> {
        self.apply_update(update);
        self.refresh_pane_events()
    }

    fn refresh_pane_events(&mut self) -> Vec<PaneEvent> {
        self.ensure_indexed();
        let events = if !self.panes_changed_since_diff && self.has_initial_panes {
            Vec::new()
        } else {
            self.panes_changed_since_diff = false;
            if !self.has_initial_panes {
                std::mem::swap(&mut self.active_panes, &mut self.pending_panes);
                self.pending_panes.clear();
                self.has_initial_panes = true;
                Vec::new()
            } else {
                let events = diff_pane_events(&self.active_panes, &self.pending_panes, |id| {
                    self.node_to_vvid.get(&id.0).copied()
                });
                std::mem::swap(&mut self.active_panes, &mut self.pending_panes);
                self.pending_panes.clear();
                events
            }
        };
        // Prune removed nodes AFTER deriving pane-disappearance events so disappearing panes
        // keep their bound virtual view ID for `CONTENT_CHANGE_TYPE_PANE_DISAPPEARED`.
        self.prune_removed_mappings();
        events
    }

    fn prune_removed_mappings(&mut self) {
        if self.needs_full_prune {
            self.needs_full_prune = false;
            self.removed_ids.clear();
            let live = &self.semantics_by_id;
            let a11y_focus = self.accessibility_focus;
            let mut pruned_focus = false;
            self.vvid_to_node.retain(|&vvid, node_id| {
                let keep = live.contains_key(&node_id.0);
                if !keep && a11y_focus == Some(vvid) {
                    pruned_focus = true;
                }
                keep
            });
            self.node_to_vvid
                .retain(|node_raw, _| live.contains_key(node_raw));
            if pruned_focus {
                self.accessibility_focus = None;
            }
            return;
        }
        if self.removed_ids.is_empty() {
            return;
        }
        for id in self.removed_ids.drain(..) {
            if self.semantics_by_id.contains_key(&id.0) {
                continue;
            }
            if let Some(vvid) = self.node_to_vvid.remove(&id.0) {
                if self.vvid_to_node.get(&vvid) == Some(&id) {
                    self.vvid_to_node.remove(&vvid);
                }
                if self.accessibility_focus == Some(vvid) {
                    self.accessibility_focus = None;
                }
            }
        }
    }

    fn resolved_focus(&self) -> Option<NodeId> {
        let tree = self.shared.as_ref()?.read();
        if tree.is_empty() {
            return None;
        }
        Some(tree.focus_in_tree().id())
    }

    fn root_id(&self) -> Option<NodeId> {
        let tree = self.shared.as_ref()?.read();
        (!tree.is_empty()).then(|| tree.root_id())
    }

    /// True before the first tree update or while resolved keyboard focus sits on the root `Window`.
    #[inline]
    #[doc(hidden)] pub fn focus_is_root(&self) -> bool {
        let Some(shared) = &self.shared else {
            return true;
        };
        let tree = shared.read();
        if tree.is_empty() {
            return true;
        }
        tree.root_id() == tree.focus_in_tree().id()
    }

    /// Records the Android virtual view ID currently holding TalkBack accessibility focus.
    #[inline]
    #[doc(hidden)] pub fn set_accessibility_focus(&mut self, virtual_view_id: Option<i32>) {
        self.accessibility_focus = virtual_view_id;
    }

    /// Returns the Android virtual view ID currently holding TalkBack accessibility focus.
    #[cfg(all(feature = "accessibility", target_os = "android"))]
    #[inline]
    #[doc(hidden)] pub fn accessibility_focus(&self) -> Option<i32> {
        self.accessibility_focus
    }

    /// Direct per-node classification lookup (primarily for host-side unit tests).
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)] pub fn props_for_node(&mut self, id: NodeId) -> AndroidNodeProps {
        self.ensure_indexed();
        self.semantics_by_id
            .get(&id.0)
            .map(|s| AndroidNodeProps::from_flags(s.flags))
            .unwrap_or_default()
    }

    /// Direct per-node Android semantics lookup (flags, collection, item, pane title, actions).
    #[doc(hidden)] pub fn semantics_for_node(&mut self, id: NodeId) -> AndroidNodeSemantics {
        self.ensure_indexed();
        self.semantics_by_id.get(&id.0).cloned().unwrap_or_default()
    }

    /// Records the authoritative mapping between an Android virtual view ID and its exact
    /// AccessKit [`NodeId`], replacing any stale pairing on either side.
    #[doc(hidden)] pub fn bind_virtual_view(&mut self, virtual_view_id: i32, node_id: NodeId) {
        if virtual_view_id < 0 {
            return;
        }
        if let Some(prev_node) = self.vvid_to_node.insert(virtual_view_id, node_id)
            && prev_node != node_id
        {
            self.node_to_vvid.remove(&prev_node.0);
        }
        if let Some(prev_vvid) = self.node_to_vvid.insert(node_id.0, virtual_view_id)
            && prev_vvid != virtual_view_id
        {
            self.vvid_to_node.remove(&prev_vvid);
        }
    }

    /// Resolves `FLAG_SCREEN_READER_FOCUSABLE | FLAG_HEADING` for an `AccessibilityNodeInfo`
    /// described by `query`.
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)] pub fn flags_for_query(&mut self, query: &NodeQuery<'_>) -> i32 {
        if !needs_flag_lookup(query.class_name) {
            return 0;
        }
        self.ensure_indexed();
        self.lookup_props(query).to_flags()
    }

    /// Resolves the full [`AndroidNodeSemantics`] for an `AccessibilityNodeInfo` produced by
    /// `rune_a11y::android` and caches `virtual_view_id -> NodeId` for custom-action dispatch.
    #[doc(hidden)] pub fn semantics_for_query(
        &mut self,
        virtual_view_id: Option<i32>,
        focus_type: i32,
        query: &NodeQuery<'_>,
    ) -> AndroidNodeSemantics {
        let Some(node_id) = self.resolve_query_node(virtual_view_id, focus_type, query) else {
            return AndroidNodeSemantics::default();
        };
        self.semantics_by_id
            .get(&node_id.0)
            .cloned()
            .unwrap_or_default()
    }

    /// Resolves a TalkBack `performAction` custom action ID directly against an exact AccessKit
    /// [`NodeId`] without heuristic query lookup.
    #[doc(hidden)] pub fn resolve_custom_action_for_node(
        &mut self,
        node_id: NodeId,
        android_action_id: i32,
    ) -> Option<ActionRequest> {
        self.ensure_indexed();
        if !self.semantics_by_id.contains_key(&node_id.0) {
            return None;
        }
        let shared = self.shared.as_ref()?.clone();
        let tree = shared.read();
        let node = &tree.entry(node_id)?.node;
        resolve_custom_action_request(node_id, node, android_action_id, &self.custom_action_ids)
    }

    /// Resolves a TalkBack `performAction(virtual_view_id, action)` custom action ID into an
    /// `Action::CustomAction` request for the exact mapped live node.
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)] pub fn resolve_custom_action(
        &mut self,
        virtual_view_id: i32,
        android_action_id: i32,
    ) -> Option<ActionRequest> {
        self.ensure_indexed();
        let node_id = if virtual_view_id == HOST_VIEW_ID {
            self.root_id()?
        } else {
            *self.vvid_to_node.get(&virtual_view_id)?
        };
        self.resolve_custom_action_for_node(node_id, android_action_id)
    }

    fn resolve_query_node(
        &mut self,
        virtual_view_id: Option<i32>,
        focus_type: i32,
        query: &NodeQuery<'_>,
    ) -> Option<NodeId> {
        self.ensure_indexed();
        let root = self.root_id();
        if focus_type == FOCUS_INPUT {
            return self
                .resolved_focus()
                .filter(|&id| Some(id) != root && self.semantics_by_id.contains_key(&id.0));
        }
        let effective_vvid = if focus_type == FOCUS_ACCESSIBILITY {
            self.accessibility_focus
        } else {
            virtual_view_id
        };
        if let Some(vvid) = effective_vvid {
            if vvid == HOST_VIEW_ID {
                return root;
            }
            if let Some(&cached) = self.vvid_to_node.get(&vvid)
                && self.semantics_by_id.contains_key(&cached.0)
            {
                return Some(cached);
            }
        }
        let matched = self.lookup_node_id(query, effective_vvid)?;
        if let Some(vvid) = effective_vvid
            && vvid >= 0
        {
            self.bind_virtual_view(vvid, matched);
        }
        Some(matched)
    }

    #[inline]
    fn is_claimed_by_other(&self, id: NodeId, vvid: Option<i32>) -> bool {
        let Some(target) = vvid else {
            return false;
        };
        self.node_to_vvid
            .get(&id.0)
            .is_some_and(|&mapped| mapped != target)
    }

    fn lookup_node_id(&self, query: &NodeQuery<'_>, vvid: Option<i32>) -> Option<NodeId> {
        // Pass 1: exact match including child count and actionable flags.
        // Refuse ambiguous matches so identical sibling nodes can never bind a virtual view ID
        // to the wrong row; callers with an exact AccessKit NodeId bind via `bind_virtual_view`.
        let mut exact: Option<NodeId> = None;
        for entry in self.entries_by_id.values() {
            if entry.class_name != query.class_name
                || entry.focusable != query.focusable
                || entry.clickable != query.clickable
                || entry.child_count != query.child_count
                || entry.content_description.as_deref() != query.content_description
                || entry.text.as_deref() != query.text
                || !bounds_match(entry.bounds_px, query.bounds_px)
            {
                continue;
            }
            if self.is_claimed_by_other(entry.id, vvid) {
                continue;
            }
            if exact.is_some() {
                return None;
            }
            exact = Some(entry.id);
        }
        if exact.is_some() {
            return exact;
        }

        // Pass 2: fallback when common_filter clipped offscreen children inside a scroll
        // container, reducing child_count below the unfiltered count.
        let mut relaxed: Option<NodeId> = None;
        for entry in self.entries_by_id.values() {
            if entry.class_name != query.class_name
                || entry.focusable != query.focusable
                || entry.clickable != query.clickable
                || entry.content_description.as_deref() != query.content_description
                || entry.text.as_deref() != query.text
                || !bounds_match(entry.bounds_px, query.bounds_px)
            {
                continue;
            }
            if self.is_claimed_by_other(entry.id, vvid) {
                continue;
            }
            if relaxed.is_some() {
                return None;
            }
            relaxed = Some(entry.id);
        }
        relaxed
    }

    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    fn lookup_props(&self, query: &NodeQuery<'_>) -> AndroidNodeProps {
        // First pass: exact match including child count and actionable flags.
        // On ambiguous exact collision, retain the earliest entry in DFS pre-order.
        let shared = self.shared.as_ref();
        let tree_guard = shared.map(SharedA11yTree::read);
        let mut exact: Option<(NodeId, AndroidNodeProps)> = None;
        let mut path_a = Vec::new();
        let mut path_b = Vec::new();
        for entry in self.entries_by_id.values() {
            if entry.class_name != query.class_name
                || entry.focusable != query.focusable
                || entry.clickable != query.clickable
                || entry.child_count != query.child_count
                || entry.content_description.as_deref() != query.content_description
                || entry.text.as_deref() != query.text
                || !bounds_match(entry.bounds_px, query.bounds_px)
            {
                continue;
            }
            if let Some((prev_id, _)) = exact {
                if self.cmp_node_order(tree_guard.as_deref(), entry.id, prev_id, &mut path_a, &mut path_b)
                    .is_lt()
                {
                    exact = Some((entry.id, entry.props));
                }
            } else {
                exact = Some((entry.id, entry.props));
            }
        }
        drop(tree_guard);
        if let Some((_, props)) = exact {
            return props;
        }

        // Fallback when common_filter clipped offscreen children inside a scroll container,
        // reducing child_count below the unfiltered count.
        let mut relaxed: Option<AndroidNodeProps> = None;
        for entry in self.entries_by_id.values() {
            if entry.class_name != query.class_name
                || entry.focusable != query.focusable
                || entry.clickable != query.clickable
                || entry.content_description.as_deref() != query.content_description
                || entry.text.as_deref() != query.text
                || !bounds_match(entry.bounds_px, query.bounds_px)
            {
                continue;
            }
            if let Some(prev) = relaxed {
                if prev != entry.props {
                    return AndroidNodeProps::default();
                }
            } else {
                relaxed = Some(entry.props);
            }
        }
        relaxed.unwrap_or_default()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn indexed_bounds(&mut self, id: NodeId) -> Option<[i32; 4]> {
        self.ensure_indexed();
        self.entries_by_id.get(&id.0).and_then(|e| e.bounds_px)
    }
}

/// Classifies every node in a full [`TreeUpdate`] for host tests and diagnostics.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn classify_tree(update: &TreeUpdate) -> HashMap<u64, AndroidNodeProps> {
    let mut index = AndroidTreeIndex::default();
    index.apply_update(update);
    index.ensure_indexed();
    index
        .semantics_by_id
        .into_iter()
        .map(|(id, s)| (id, AndroidNodeProps::from_flags(s.flags)))
        .collect()
}

#[inline]
fn bounds_match(entry: Option<[i32; 4]>, query: Option<[i32; 4]>) -> bool {
    match (entry, query) {
        (Some(a), Some(b)) => a == b,
        (None, None) => true,
        // AccessibilityNodeInfo reports an empty (0,0,0,0) rect when bounds were never set.
        (Some([0, 0, 0, 0]), None) => true,
        _ => false,
    }
}

#[cfg(test)]
mod index_tests;
