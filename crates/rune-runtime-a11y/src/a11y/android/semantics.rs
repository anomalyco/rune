//! Android TalkBack node semantics derived from an AccessKit tree:
//! - Custom accessibility actions (`El::a11y_action`) mapped into a non-colliding Android
//!   `AccessibilityAction` ID range (`0x3F00_0000..=0x3FFF_FFFF`) and routed back to
//!   `rune_a11y::Action::CustomAction`.
//! - Collection container metadata (`AccessibilityNodeInfo.CollectionInfo`) and item positions
//!   (`AccessibilityNodeInfo.CollectionItemInfo`) from AccessKit `size_of_set`, `position_in_set`,
//!   and table/grid row/column attributes.
//! - Pane titles (`AccessibilityNodeInfo.setPaneTitle`, API 28+) and pane transition events
//!   (`TYPE_WINDOW_STATE_CHANGED` with `CONTENT_CHANGE_TYPE_PANE_*`, API 28+) for dialogs, sheets,
//!   panes, and titled pages/windows.
#![cfg_attr(
    not(any(all(target_os = "android", feature = "accessibility"), test)),
    allow(dead_code)
)]

use std::fmt::Write as _;

use rune_a11y::{A11yTree, Action, ActionData, ActionRequest, Node, NodeId, Orientation, Role, TreeId};

use crate::a11y::roles;
use crate::runtime::HashMap;

/// Top-byte namespace (`0x3F`) for Rune's Android custom `AccessibilityAction` IDs.
///
/// Android's `AccessibilityNodeInfo.AccessibilityAction(int, CharSequence)` throws
/// `IllegalArgumentException` whenever `(id & 0xFF00_0000) == 0 && id.count_ones() != 1`.
/// Keeping Rune custom action IDs in `0x3F00_0000..=0x3FFF_FFFF` guarantees:
/// - Non-zero top byte (`0x3F`), always accepted by `AccessibilityAction(int, CharSequence)`.
/// - Strictly positive signed 32-bit values (`> 0`).
/// - Disjoint from legacy bitmask actions (`0x00xxxxxx`), Android framework
///   `android.R.id.accessibilityAction*` constants (`0x01xxxxxx`), and app `R.id.*` IDs
///   (`0x7Fxxxxxx`).
#[doc(hidden)] pub const CUSTOM_ACTION_ID_PREFIX: i32 = 0x3F00_0000;
/// Low 24-bit payload mask within [`CUSTOM_ACTION_ID_PREFIX`].
#[doc(hidden)] pub const CUSTOM_ACTION_ID_MASK: i32 = 0x00FF_FFFF;
/// Maximum number of distinct Android custom action IDs in `0x3F00_0000..=0x3FFF_FFFF`.
#[doc(hidden)] pub const CUSTOM_ACTION_ID_CAPACITY: u32 = (CUSTOM_ACTION_ID_MASK as u32) + 1;

/// Android `AccessibilityNodeInfo.CollectionInfo.SELECTION_MODE_NONE`.
#[doc(hidden)] pub const SELECTION_MODE_NONE: i32 = 0;
/// Android `AccessibilityNodeInfo.CollectionInfo.SELECTION_MODE_SINGLE`.
#[doc(hidden)] pub const SELECTION_MODE_SINGLE: i32 = 1;
/// Android `AccessibilityNodeInfo.CollectionInfo.SELECTION_MODE_MULTIPLE`.
#[doc(hidden)] pub const SELECTION_MODE_MULTIPLE: i32 = 2;
/// Android `AccessibilityNodeInfo.CollectionInfo` sentinel for an unknown count (`-1`).
#[doc(hidden)] pub const COLLECTION_COUNT_UNKNOWN: i32 = -1;

/// Android `AccessibilityEvent.CONTENT_CHANGE_TYPE_PANE_TITLE` (API 28+).
#[doc(hidden)] pub const CONTENT_CHANGE_TYPE_PANE_TITLE: i32 = 1 << 3;
/// Android `AccessibilityEvent.CONTENT_CHANGE_TYPE_PANE_APPEARED` (API 28+).
#[doc(hidden)] pub const CONTENT_CHANGE_TYPE_PANE_APPEARED: i32 = 1 << 4;
/// Android `AccessibilityEvent.CONTENT_CHANGE_TYPE_PANE_DISAPPEARED` (API 28+).
#[doc(hidden)] pub const CONTENT_CHANGE_TYPE_PANE_DISAPPEARED: i32 = 1 << 5;

/// Android `AccessibilityNodeProvider.HOST_VIEW_ID`.
#[doc(hidden)] pub const HOST_VIEW_ID: i32 = -1;

/// Focus-lookup kind passed from `RuneView`: regular `createAccessibilityNodeInfo`.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub const FOCUS_NONE: i32 = 0;
/// Focus-lookup kind passed from `RuneView`: `AccessibilityNodeInfo.FOCUS_INPUT`.
#[doc(hidden)] pub const FOCUS_INPUT: i32 = 1;
/// Focus-lookup kind passed from `RuneView`: `AccessibilityNodeInfo.FOCUS_ACCESSIBILITY`.
#[doc(hidden)] pub const FOCUS_ACCESSIBILITY: i32 = 2;

/// One custom accessibility action exposed in Android TalkBack's Actions menu.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct AndroidCustomAction {
    /// Non-colliding Android `AccessibilityAction` id in `0x3F00_0000..=0x3FFF_FFFF`.
    #[doc(hidden)] pub android_id: i32,
    /// Original AccessKit `CustomAction::id` sent back in `ActionData::CustomAction`.
    #[doc(hidden)] pub custom_id: i32,
    /// Label announced by TalkBack in the Actions menu.
    #[doc(hidden)] pub label: String,
}

/// Parameters for `AccessibilityNodeInfo.CollectionInfo.obtain(...)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct AndroidCollectionInfo {
    #[doc(hidden)] pub row_count: i32,
    #[doc(hidden)] pub column_count: i32,
    #[doc(hidden)] pub hierarchical: bool,
    #[doc(hidden)] pub selection_mode: i32,
}

/// Parameters for `AccessibilityNodeInfo.CollectionItemInfo.obtain(...)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct AndroidCollectionItemInfo {
    #[doc(hidden)] pub row_index: i32,
    #[doc(hidden)] pub row_span: i32,
    #[doc(hidden)] pub column_index: i32,
    #[doc(hidden)] pub column_span: i32,
    #[doc(hidden)] pub heading: bool,
    #[doc(hidden)] pub selected: bool,
}

/// Pane transition to deliver via `TYPE_WINDOW_STATE_CHANGED` on Android API 28+.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PaneEvent {
    #[doc(hidden)] pub virtual_view_id: i32,
    #[doc(hidden)] pub change_type: i32,
    #[doc(hidden)] pub title: String,
    #[doc(hidden)] pub class_name: &'static str,
}

/// Complete Android TalkBack metadata overlay for one `AccessibilityNodeInfo`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct AndroidNodeSemantics {
    /// Bitflags (`FLAG_SCREEN_READER_FOCUSABLE | FLAG_HEADING`, API 28+).
    #[doc(hidden)] pub flags: i32,
    /// `AccessibilityNodeInfo.setCollectionInfo` for list/grid/table containers.
    #[doc(hidden)] pub collection: Option<AndroidCollectionInfo>,
    /// `AccessibilityNodeInfo.setCollectionItemInfo` for list/grid/table items.
    #[doc(hidden)] pub collection_item: Option<AndroidCollectionItemInfo>,
    /// `AccessibilityNodeInfo.setPaneTitle` for dialogs, sheets, panes, and titled pages (API 28+).
    #[doc(hidden)] pub pane_title: Option<String>,
    /// Custom `AccessibilityAction(id, label)` entries from `El::a11y_action`.
    #[doc(hidden)] pub custom_actions: Vec<AndroidCustomAction>,
}

impl AndroidNodeSemantics {
    /// True when this node requires no Android-specific overlay properties.
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.flags == 0
            && self.collection.is_none()
            && self.collection_item.is_none()
            && self.pane_title.is_none()
            && self.custom_actions.is_empty()
    }

    /// Serializes non-empty semantics into the compact JSON payload consumed by `RuneView.kt`.
    /// Returns `None` when [`Self::is_empty`] is true so plain nodes allocate nothing.
    #[doc(hidden)] pub fn to_json(&self) -> Option<String> {
        if self.is_empty() { return None; }
        let mut out = String::with_capacity(64);
        out.push('{');
        let mut first = true;
        let mut sep = |out: &mut String, key: &str| {
            if !first { out.push(','); }
            first = false;
            out.push_str(key);
        };
        if !self.custom_actions.is_empty() {
            sep(&mut out, "\"a\":[");
            for (idx, a) in self.custom_actions.iter().enumerate() {
                if idx > 0 { out.push(','); }
                write!(out, "[{},", a.android_id).ok();
                super::push_json_str(&mut out, &a.label);
                out.push(']');
            }
            out.push(']');
        }
        if let Some(c) = self.collection {
            sep(&mut out, "\"c\":");
            write!(out, "[{},{},{},{}]", c.row_count, c.column_count, c.hierarchical, c.selection_mode).ok();
        }
        if self.flags != 0 {
            sep(&mut out, "\"f\":");
            write!(out, "{}", self.flags).ok();
        }
        if let Some(i) = self.collection_item {
            sep(&mut out, "\"i\":");
            write!(out, "[{},{},{},{},{},{}]", i.row_index, i.row_span, i.column_index, i.column_span, i.heading, i.selected).ok();
        }
        if let Some(ref title) = self.pane_title {
            sep(&mut out, "\"p\":");
            super::push_json_str(&mut out, title);
        }
        out.push('}');
        Some(out)
    }
}

/// Inherited collection state threaded from container to item nodes during tree indexing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct CollectionContext {
    #[doc(hidden)] pub container_role: Role,
    #[doc(hidden)] pub horizontal: bool,
    #[doc(hidden)] pub is_table: bool,
    #[doc(hidden)] pub row_index: Option<i32>,
}

/// Tracked pane snapshot used to emit pane appear/title/disappear transitions across updates.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ActivePane {
    #[doc(hidden)] pub title: String,
    #[doc(hidden)] pub is_root: bool,
    #[doc(hidden)] pub class_name: &'static str,
}

/// Returns whether `action_id` belongs to Rune's Android custom-action namespace.
#[inline]
#[doc(hidden)] pub const fn is_custom_action_id(action_id: i32) -> bool {
    (action_id & !CUSTOM_ACTION_ID_MASK) == CUSTOM_ACTION_ID_PREFIX
}

/// Persistent bidirectional allocator mapping Rune/AccessKit custom action IDs (`i32`) to stable,
/// non-colliding Android `AccessibilityAction` IDs in `0x3F00_0000..=0x3FFF_FFFF`.
///
/// Unseen AccessKit IDs receive sequential IDs starting at `0x3F00_0000`. Previously seen IDs
/// retain their assigned Android ID regardless of action ordering on a node or across updates.
/// Once the namespace is exhausted, unseen IDs are cleanly refused (`None`) instead of wrapping
/// or emitting duplicates.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct CustomActionIdMap {
    custom_to_android: HashMap<i32, i32>,
    android_to_custom: HashMap<i32, i32>,
    next_offset: u32,
    capacity: u32,
}

impl Default for CustomActionIdMap {
    fn default() -> Self {
        Self::new()
    }
}

impl CustomActionIdMap {
    /// Creates an allocator spanning the full 24-bit Rune Android custom-action namespace.
    #[doc(hidden)] pub fn new() -> Self {
        Self::with_capacity(CUSTOM_ACTION_ID_CAPACITY)
    }

    /// Creates an allocator capped at `capacity` slots (clamped to [`CUSTOM_ACTION_ID_CAPACITY`]).
    #[doc(hidden)] pub fn with_capacity(capacity: u32) -> Self {
        Self {
            custom_to_android: HashMap::default(),
            android_to_custom: HashMap::default(),
            next_offset: 0,
            capacity: capacity.min(CUSTOM_ACTION_ID_CAPACITY),
        }
    }

    /// Returns the stable Android custom action ID for `custom_id`, allocating the next
    /// sequential ID in `0x3F00_0000..=0x3FFF_FFFF` if unseen, or `None` if the namespace is full.
    #[doc(hidden)] pub fn get_or_assign(&mut self, custom_id: i32) -> Option<i32> {
        if let Some(&android_id) = self.custom_to_android.get(&custom_id) {
            return Some(android_id);
        }
        if self.next_offset >= self.capacity {
            return None;
        }
        let android_id = CUSTOM_ACTION_ID_PREFIX | (self.next_offset as i32);
        self.next_offset += 1;
        self.custom_to_android.insert(custom_id, android_id);
        self.android_to_custom.insert(android_id, custom_id);
        Some(android_id)
    }

    /// Looks up the AccessKit custom action ID previously assigned to `android_id`.
    #[inline]
    #[doc(hidden)] pub fn custom_id(&self, android_id: i32) -> Option<i32> {
        if !is_custom_action_id(android_id) {
            return None;
        }
        self.android_to_custom.get(&android_id).copied()
    }

    /// Looks up the Android custom action ID previously assigned to `custom_id`, if any.
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn android_id(&self, custom_id: i32) -> Option<i32> {
        self.custom_to_android.get(&custom_id).copied()
    }
}

/// Derives Android TalkBack custom actions for `node`, assigning each unseen AccessKit action ID
/// a persistent, non-colliding Android ID in `0x3F00_0000..=0x3FFF_FFFF`.
#[doc(hidden)] pub fn custom_actions_for_node(
    node: &Node,
    id_map: &mut CustomActionIdMap,
) -> Vec<AndroidCustomAction> {
    if node.is_disabled() || !node.supports_action(Action::CustomAction) {
        return Vec::new();
    }
    let actions = node.custom_actions();
    if actions.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(actions.len());
    for ca in actions {
        if ca.description.trim().is_empty() {
            continue;
        }
        let Some(android_id) = id_map.get_or_assign(ca.id) else {
            continue;
        };
        if out.iter().any(|prev: &AndroidCustomAction| prev.android_id == android_id) {
            continue;
        }
        out.push(AndroidCustomAction {
            android_id,
            custom_id: ca.id,
            label: ca.description.clone(),
        });
    }
    out
}

/// Validates and routes an Android `performAction` custom action ID on `node` back to an
/// AccessKit `Action::CustomAction` request using the persistent `id_map`.
#[doc(hidden)] pub fn resolve_custom_action_request(
    target_node: NodeId,
    node: &Node,
    android_action_id: i32,
    id_map: &CustomActionIdMap,
) -> Option<ActionRequest> {
    if node.is_disabled() || !node.supports_action(Action::CustomAction) {
        return None;
    }
    let custom_id = id_map.custom_id(android_action_id)?;
    let active = node
        .custom_actions()
        .iter()
        .any(|ca| ca.id == custom_id && !ca.description.trim().is_empty());
    if !active {
        return None;
    }
    Some(ActionRequest {
        action: Action::CustomAction,
        target_tree: TreeId::ROOT,
        target_node,
        data: Some(ActionData::CustomAction(custom_id)),
    })
}

/// Whether `role` represents a titled Android pane (dialog, alert dialog, sheet, pane, or window).
#[inline]
#[doc(hidden)] pub const fn is_pane_role(role: Role) -> bool {
    matches!(role, Role::Dialog | Role::AlertDialog | Role::Pane | Role::Window)
}

/// Android class name carried on `TYPE_WINDOW_STATE_CHANGED` pane events.
#[inline]
#[doc(hidden)] pub const fn pane_event_class_name(role: Role) -> &'static str {
    match role {
        Role::Dialog | Role::AlertDialog => "android.app.Dialog",
        _ => "android.view.View",
    }
}

/// Extracts the trimmed non-blank pane title for a pane-role `node` from `label` or `labelled_by`.
#[doc(hidden)] pub fn pane_title_for_node(node: &Node, tree: &A11yTree) -> Option<String> {
    if !is_pane_role(node.role()) {
        return None;
    }
    if let Some(label) = node.label() {
        let trimmed = label.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    let mut out = String::new();
    for &ref_id in node.labelled_by() {
        let Some(other) = tree.entry(ref_id).map(|e| &e.node) else {
            continue;
        };
        let piece = if other.role() == Role::Label {
            other.value()
        } else {
            other.label()
        };
        if let Some(text) = piece {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(trimmed);
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Diffs previously live panes against `next_panes` in deterministic tree-walk order to produce
/// `CONTENT_CHANGE_TYPE_PANE_*` events.
#[doc(hidden)] pub fn diff_pane_events(
    prev: &[(NodeId, ActivePane)],
    next: &[(NodeId, ActivePane)],
    vvid_of: impl Fn(NodeId) -> Option<i32>,
) -> Vec<PaneEvent> {
    let mut events = Vec::new();
    for (id, next_pane) in next {
        match prev.iter().find(|(pid, _)| pid == id) {
            None => {
                if !next_pane.is_root {
                    events.push(PaneEvent {
                        virtual_view_id: vvid_of(*id).unwrap_or(HOST_VIEW_ID),
                        change_type: CONTENT_CHANGE_TYPE_PANE_APPEARED,
                        title: next_pane.title.clone(),
                        class_name: next_pane.class_name,
                    });
                }
            }
            Some((_, prev_pane)) if prev_pane.title != next_pane.title => {
                let virtual_view_id = if next_pane.is_root {
                    HOST_VIEW_ID
                } else {
                    vvid_of(*id).unwrap_or(HOST_VIEW_ID)
                };
                events.push(PaneEvent {
                    virtual_view_id,
                    change_type: CONTENT_CHANGE_TYPE_PANE_TITLE,
                    title: next_pane.title.clone(),
                    class_name: next_pane.class_name,
                });
            }
            Some(_) => {}
        }
    }
    for (id, prev_pane) in prev {
        if !prev_pane.is_root && !next.iter().any(|(nid, _)| nid == id) {
            events.push(PaneEvent {
                virtual_view_id: vvid_of(*id).unwrap_or(HOST_VIEW_ID),
                change_type: CONTENT_CHANGE_TYPE_PANE_DISAPPEARED,
                title: prev_pane.title.clone(),
                class_name: prev_pane.class_name,
            });
        }
    }
    events
}

#[inline]
fn clamp_i32(n: usize) -> i32 {
    n.min(i32::MAX as usize) as i32
}

#[inline]
fn clamp_span(n: usize) -> i32 {
    clamp_i32(n.max(1))
}

#[inline]
fn is_cell_role(role: Role) -> bool {
    matches!(
        role,
        Role::Cell | Role::GridCell | Role::ColumnHeader | Role::RowHeader
    )
}

#[inline]
fn is_explicit_list_container(role: Role) -> bool {
    matches!(
        role,
        Role::List
            | Role::ListBox
            | Role::DescriptionList
            | Role::Feed
            | Role::Menu
            | Role::MenuBar
            | Role::RadioGroup
            | Role::TabList
            | Role::Tree
    )
}

#[inline]
fn is_implicit_set_container(role: Role) -> bool {
    matches!(role, Role::Group | Role::Log | Role::Region | Role::ScrollView)
}

#[inline]
#[doc(hidden)] pub fn is_collection_item_in(role: Role, container: Role) -> bool {
    roles::ordered_set_item_in(role, container)
        || (container == Role::DescriptionList && role == Role::Term)
}

#[inline]
fn is_horizontal_list(role: Role, node: &Node) -> bool {
    match node.orientation() {
        Some(Orientation::Horizontal) => true,
        Some(Orientation::Vertical) => false,
        None => matches!(role, Role::TabList | Role::MenuBar),
    }
}

#[inline]
fn selection_mode_for_container(role: Role, node: &Node) -> i32 {
    if node.is_multiselectable() {
        SELECTION_MODE_MULTIPLE
    } else if matches!(
        role,
        Role::ListBox
            | Role::TabList
            | Role::RadioGroup
            | Role::Tree
            | Role::TreeGrid
            | Role::Grid
            | Role::Menu
            | Role::MenuBar
    ) {
        SELECTION_MODE_SINGLE
    } else {
        SELECTION_MODE_NONE
    }
}

fn count_table_rows_and_cols(
    children: &[NodeId],
    tree: &A11yTree,
    focus: Option<NodeId>,
    count_cols: bool,
    row_count: &mut usize,
    max_cols: &mut usize,
) {
    let mut stack: Vec<NodeId> = children.iter().rev().copied().collect();
    while let Some(cid) = stack.pop() {
        let Some(child) = tree.entry(cid).map(|e| &e.node) else {
            continue;
        };
        if focus != Some(cid) && child.is_hidden() {
            continue;
        }
        match child.role() {
            Role::Row => {
                *row_count += 1;
                if count_cols {
                    *max_cols = (*max_cols).max(count_row_cells(child, tree, focus));
                }
            }
            Role::RowGroup | Role::GenericContainer => {
                stack.extend(child.children().iter().rev().copied());
            }
            _ => {}
        }
    }
}

fn count_row_cells(row: &Node, tree: &A11yTree, focus: Option<NodeId>) -> usize {
    let mut total = 0usize;
    let mut stack: Vec<NodeId> = row.children().iter().rev().copied().collect();
    while let Some(cid) = stack.pop() {
        let Some(child) = tree.entry(cid).map(|e| &e.node) else {
            continue;
        };
        if focus != Some(cid) && child.is_hidden() {
            continue;
        }
        if is_cell_role(child.role()) {
            total += child.column_span().unwrap_or(1).max(1);
        } else if child.role() == Role::GenericContainer {
            stack.extend(child.children().iter().rev().copied());
        }
    }
    total
}

fn has_cell_children(children: &[NodeId], tree: &A11yTree) -> bool {
    children.iter().any(|cid| {
        tree
            .entry(*cid)
            .map(|e| &e.node)
            .is_some_and(|child| is_cell_role(child.role()))
    })
}

struct ListScan {
    item_count: usize,
    any_positioned: bool,
    item_set_size: Option<usize>,
}

fn scan_list_items(
    children: &[NodeId],
    container_role: Role,
    tree: &A11yTree,
    focus: Option<NodeId>,
    scan: &mut ListScan,
) {
    let mut stack: Vec<NodeId> = children.iter().rev().copied().collect();
    while let Some(cid) = stack.pop() {
        let Some(child) = tree.entry(cid).map(|e| &e.node) else {
            continue;
        };
        if focus != Some(cid) && child.is_hidden() {
            continue;
        }
        let child_role = child.role();
        if child_role == Role::GenericContainer
            || (child_role == Role::Group && child.size_of_set().is_none())
            || child_role == Role::RowGroup
        {
            stack.extend(child.children().iter().rev().copied());
            continue;
        }
        if is_collection_item_in(child_role, container_role) || child.position_in_set().is_some() {
            scan.item_count += 1;
            if child.position_in_set().is_some() {
                scan.any_positioned = true;
            }
            if scan.item_set_size.is_none() {
                scan.item_set_size = child.size_of_set();
            }
        }
    }
}

/// Derives `CollectionInfo` and child [`CollectionContext`] for a container node, if applicable.
#[doc(hidden)] pub fn derive_collection_info(
    role: Role,
    node: &Node,
    tree: &A11yTree,
    focus: Option<NodeId>,
    parent_ctx: Option<CollectionContext>,
) -> Option<(AndroidCollectionInfo, CollectionContext)> {
    if roles::table_container(role) {
        let explicit_rows = node.row_count().or_else(|| node.size_of_set());
        let explicit_cols = node.column_count();
        let (mut counted_rows, mut counted_cols) = (0usize, 0usize);
        if explicit_rows.is_none() || explicit_cols.is_none() {
            count_table_rows_and_cols(
                node.children(),
                tree,
                focus,
                explicit_cols.is_none(),
                &mut counted_rows,
                &mut counted_cols,
            );
        }
        let row_count = explicit_rows.map(clamp_i32).unwrap_or_else(|| clamp_i32(counted_rows));
        let column_count = explicit_cols.map(clamp_i32).unwrap_or_else(|| {
            if counted_cols > 0 {
                clamp_i32(counted_cols)
            } else if role == Role::TreeGrid && row_count > 0 {
                1
            } else {
                0
            }
        });
        if row_count <= 0 && column_count <= 0 {
            return None;
        }
        let info = AndroidCollectionInfo {
            row_count,
            column_count,
            hierarchical: role == Role::TreeGrid,
            selection_mode: selection_mode_for_container(role, node),
        };
        let ctx = CollectionContext {
            container_role: role,
            horizontal: false,
            is_table: true,
            row_index: None,
        };
        return Some((info, ctx));
    }

    let explicit = is_explicit_list_container(role);
    let implicit = is_implicit_set_container(role)
        && (node.size_of_set().is_some() || parent_ctx.is_none());
    if !explicit && !implicit {
        return None;
    }

    let explicit_size = node.size_of_set();
    let count = if let Some(sz) = explicit_size {
        clamp_i32(sz)
    } else {
        let mut scan = ListScan {
            item_count: 0,
            any_positioned: false,
            item_set_size: None,
        };
        scan_list_items(node.children(), role, tree, focus, &mut scan);
        // Implicit containers (`Group`, `Log`, `Region`, `ScrollView`) only become collections when
        // they carry an explicit `size_of_set` or directly wrap positioned items (virtual lists).
        if !explicit && !scan.any_positioned {
            return None;
        }
        if scan.any_positioned {
        scan.item_set_size
            .map(clamp_i32)
                .unwrap_or(COLLECTION_COUNT_UNKNOWN)
        } else {
            clamp_i32(scan.item_count)
        }
    };
    if count == 0 {
        return None;
    }

    let horizontal = is_horizontal_list(role, node);
    let (row_count, column_count) = if horizontal {
        (1, count)
    } else {
        (count, 1)
    };
    let info = AndroidCollectionInfo {
        row_count,
        column_count,
        hierarchical: role == Role::Tree,
        selection_mode: selection_mode_for_container(role, node),
    };
    let ctx = CollectionContext {
        container_role: role,
        horizontal,
        is_table: false,
        row_index: None,
    };
    Some((info, ctx))
}

/// Derives `CollectionItemInfo` for a node and returns `(item_info, child_context_override,
/// start_fresh_child_ordinal)`.
#[doc(hidden)] pub fn derive_collection_item(
    role: Role,
    node: &Node,
    filtered_children: &[NodeId],
    tree: &A11yTree,
    parent_ctx: Option<CollectionContext>,
    ordinal: &mut i32,
) -> (Option<AndroidCollectionItemInfo>, Option<CollectionContext>, bool) {
    if is_cell_role(role) {
        let row_index = node
            .row_index()
            .map(clamp_i32)
            .or_else(|| parent_ctx.and_then(|c| c.row_index))
            .unwrap_or(0);
        let row_span = node.row_span().map(clamp_span).unwrap_or(1);
        let col_span = node.column_span().map(clamp_span).unwrap_or(1);
        let column_index = node.column_index().map(clamp_i32).unwrap_or(*ordinal);
        *ordinal = column_index.saturating_add(col_span).max((*ordinal).saturating_add(col_span));
        let item = AndroidCollectionItemInfo {
            row_index,
            row_span,
            column_index,
            column_span: col_span,
            heading: matches!(role, Role::ColumnHeader | Role::RowHeader),
            selected: node.is_selected().unwrap_or(false),
        };
        return (Some(item), None, false);
    }

    if role == Role::Row {
        let resolved_row = node
            .position_in_set()
            .or_else(|| node.row_index())
            .map(clamp_i32)
            .unwrap_or(*ordinal);
        let row_span = node.row_span().map(clamp_span).unwrap_or(1);
        *ordinal = resolved_row.saturating_add(row_span).max((*ordinal).saturating_add(1));
        if has_cell_children(filtered_children, tree) {
            let row_ctx = CollectionContext {
                container_role: parent_ctx.map_or(Role::Table, |c| c.container_role),
                horizontal: false,
                is_table: true,
                row_index: Some(resolved_row),
            };
            return (None, Some(row_ctx), true);
        }
        if parent_ctx.is_some() || node.position_in_set().is_some() || node.row_index().is_some() {
            let item = AndroidCollectionItemInfo {
                row_index: resolved_row,
                row_span,
                column_index: 0,
                column_span: 1,
                heading: false,
                selected: node.is_selected().unwrap_or(false),
            };
            return (Some(item), None, false);
        }
        return (None, None, false);
    }

    if role == Role::RowGroup || (role == Role::Group && parent_ctx.is_some()) {
        return (None, parent_ctx, false);
    }

    let in_set =
        parent_ctx.is_some_and(|c| !c.is_table && is_collection_item_in(role, c.container_role));
    let explicit_pos = node.position_in_set();
    if in_set || explicit_pos.is_some() {
        let index = explicit_pos.map(clamp_i32).unwrap_or(*ordinal);
        *ordinal = index.saturating_add(1).max((*ordinal).saturating_add(1));
        let horizontal = parent_ctx.is_some_and(|c| c.horizontal);
        let (row_index, column_index) = if horizontal { (0, index) } else { (index, 0) };
        let item = AndroidCollectionItemInfo {
            row_index,
            row_span: 1,
            column_index,
            column_span: 1,
            heading: false,
            selected: node.is_selected().unwrap_or(false),
        };
        return (Some(item), None, false);
    }

    (None, None, false)
}
