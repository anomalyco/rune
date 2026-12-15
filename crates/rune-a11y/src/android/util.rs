//! Pure-Rust Android accessibility constants, numeric range conversion, and pruned virtual view ID
//! mapping ([`NodeIdMap`]).

#![forbid(unsafe_code)]

use rune_core::fx::FxHashMap;

use crate::filter::{FilterResult, is_clipped_by_scroll_parent};
use crate::model::NodeId;
use crate::roles::Role;
use crate::tree::NodeRef;

/// Android `AccessibilityNodeProvider.HOST_VIEW_ID` (`-1`).
pub const HOST_VIEW_ID: i32 = -1;

/// Android `AccessibilityNodeInfo.UNDEFINED_ITEM_ID` (`Integer.MAX_VALUE`), reserved by Android.
pub(crate) const UNDEFINED_ITEM_ID: i32 = i32::MAX;

pub(crate) const ACTION_FOCUS: i32 = 1 << 0;
pub(crate) const ACTION_CLICK: i32 = 1 << 4;
pub(crate) const ACTION_ACCESSIBILITY_FOCUS: i32 = 1 << 6;
pub(crate) const ACTION_CLEAR_ACCESSIBILITY_FOCUS: i32 = 1 << 7;
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const ACTION_NEXT_AT_MOVEMENT_GRANULARITY: i32 = 1 << 8;
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const ACTION_PREVIOUS_AT_MOVEMENT_GRANULARITY: i32 = 1 << 9;
pub(crate) const ACTION_SCROLL_FORWARD: i32 = 1 << 12;
pub(crate) const ACTION_SCROLL_BACKWARD: i32 = 1 << 13;
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const ACTION_SET_SELECTION: i32 = 1 << 17;
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const ACTION_SET_PROGRESS: i32 = 0x0102_003d;

#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const ACTION_ARGUMENT_MOVEMENT_GRANULARITY_INT: &str =
    "ACTION_ARGUMENT_MOVEMENT_GRANULARITY_INT";
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const ACTION_ARGUMENT_EXTEND_SELECTION_BOOLEAN: &str =
    "ACTION_ARGUMENT_EXTEND_SELECTION_BOOLEAN";
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const ACTION_ARGUMENT_SELECTION_START_INT: &str =
    "ACTION_ARGUMENT_SELECTION_START_INT";
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const ACTION_ARGUMENT_SELECTION_END_INT: &str = "ACTION_ARGUMENT_SELECTION_END_INT";
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const ACTION_ARGUMENT_PROGRESS_VALUE: &str =
    "android.view.accessibility.action.ARGUMENT_PROGRESS_VALUE";

#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const CONTENT_CHANGE_TYPE_SUBTREE: i32 = 1 << 0;

pub(crate) const EVENT_VIEW_CLICKED: i32 = 1;
pub(crate) const EVENT_VIEW_SELECTED: i32 = 1 << 2;
pub(crate) const EVENT_VIEW_FOCUSED: i32 = 1 << 3;
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const EVENT_VIEW_TEXT_CHANGED: i32 = 1 << 4;
pub(crate) const EVENT_VIEW_HOVER_ENTER: i32 = 1 << 7;
pub(crate) const EVENT_VIEW_HOVER_EXIT: i32 = 1 << 8;
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const EVENT_WINDOW_CONTENT_CHANGED: i32 = 1 << 11;
pub(crate) const EVENT_VIEW_SCROLLED: i32 = 1 << 12;
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const EVENT_VIEW_TEXT_SELECTION_CHANGED: i32 = 1 << 13;
pub(crate) const EVENT_VIEW_ACCESSIBILITY_FOCUSED: i32 = 1 << 15;
pub(crate) const EVENT_VIEW_ACCESSIBILITY_FOCUS_CLEARED: i32 = 1 << 16;
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const EVENT_VIEW_TEXT_TRAVERSED_AT_MOVEMENT_GRANULARITY: i32 = 1 << 17;

#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const FOCUS_INPUT: i32 = 1;
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const FOCUS_ACCESSIBILITY: i32 = 2;

#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const LIVE_REGION_NONE: i32 = 0;
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const LIVE_REGION_POLITE: i32 = 1;
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) const LIVE_REGION_ASSERTIVE: i32 = 2;

pub(crate) const MOTION_ACTION_HOVER_MOVE: i32 = 7;
pub(crate) const MOTION_ACTION_HOVER_ENTER: i32 = 9;
pub(crate) const MOTION_ACTION_HOVER_EXIT: i32 = 10;

pub(crate) const MOVEMENT_GRANULARITY_CHARACTER: i32 = 1 << 0;
pub(crate) const MOVEMENT_GRANULARITY_WORD: i32 = 1 << 1;
pub(crate) const MOVEMENT_GRANULARITY_LINE: i32 = 1 << 2;
pub(crate) const MOVEMENT_GRANULARITY_PARAGRAPH: i32 = 1 << 3;

pub(crate) const RANGE_TYPE_INT: i32 = 0;
pub(crate) const RANGE_TYPE_FLOAT: i32 = 1;

/// Numeric value range exported as `AccessibilityNodeInfo.RangeInfo`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Range {
    pub(crate) current: f64,
    pub(crate) min: f64,
    pub(crate) max: f64,
    pub(crate) step: Option<f64>,
}

impl Range {
    pub(crate) fn from_node(node: &NodeRef<'_>) -> Option<Self> {
        if node.has_value() {
            return None;
        }
        Some(Self {
            current: node.numeric_value()?,
            min: node.min_numeric_value()?,
            max: node.max_numeric_value()?,
            step: node.numeric_value_step(),
        })
    }

    pub(crate) fn range_type(&self) -> i32 {
        let is_integral = |value: f64| value.fract() == 0.0;
        if is_integral(self.current)
            && is_integral(self.min)
            && is_integral(self.max)
            && self.step.is_none_or(is_integral)
        {
            RANGE_TYPE_INT
        } else {
            RANGE_TYPE_FLOAT
        }
    }

    pub(crate) fn current_item_index(&self) -> i32 {
        if self.max > self.min && self.current >= self.min && self.current <= self.max {
            ((self.current - self.min) * 100.0 / (self.max - self.min)) as i32
        } else {
            0
        }
    }
}

/// Bidirectional map between non-negative Android virtual view IDs (`>= 0`) and [`NodeId`]s.
///
/// Prunes entries on [`Self::remove`] (invoked from `BridgeChangeHandler::node_removed`) so
/// scrolling virtual lists never leaks stale IDs, and wraps around cleanly on `i32::MAX` without
/// colliding with live IDs or [`HOST_VIEW_ID`].
#[derive(Debug, Default)]
pub(crate) struct NodeIdMap {
    java_to_node: FxHashMap<i32, NodeId>,
    node_to_java: FxHashMap<NodeId, i32>,
    next_java_id: i32,
}

impl NodeIdMap {
    #[inline]
    pub(crate) fn get(&self, java_id: i32) -> Option<NodeId> {
        self.java_to_node.get(&java_id).copied()
    }

    #[inline]
    pub(crate) fn get_java_id(&self, node_id: NodeId) -> Option<i32> {
        self.node_to_java.get(&node_id).copied()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.java_to_node.len()
    }

    pub(crate) fn get_or_create_java_id(&mut self, node: &NodeRef<'_>) -> i32 {
        if node.is_root() {
            return HOST_VIEW_ID;
        }
        self.get_or_create_for_id(node.id())
    }

    pub(crate) fn get_or_create_for_id(&mut self, node_id: NodeId) -> i32 {
        if let Some(&id) = self.node_to_java.get(&node_id) {
            return id;
        }
        let java_id = self.alloc_java_id();
        self.node_to_java.insert(node_id, java_id);
        self.java_to_node.insert(java_id, node_id);
        java_id
    }

    fn alloc_java_id(&mut self) -> i32 {
        loop {
            let candidate = self.next_java_id;
            self.next_java_id = if candidate < 0 || candidate >= UNDEFINED_ITEM_ID - 1 {
                0
            } else {
                candidate + 1
            };
            if candidate >= 0
                && candidate != HOST_VIEW_ID
                && candidate != UNDEFINED_ITEM_ID
                && !self.java_to_node.contains_key(&candidate)
            {
                return candidate;
            }
        }
    }

    /// Removes `node_id` from both directions of the map and returns its former virtual view ID.
    pub(crate) fn remove(&mut self, node_id: NodeId) -> Option<i32> {
        let java_id = self.node_to_java.remove(&node_id)?;
        self.java_to_node.remove(&java_id);
        Some(java_id)
    }

    pub(crate) fn clear(&mut self) {
        self.java_to_node.clear();
        self.node_to_java.clear();
    }

    #[cfg(test)]
    pub(crate) fn set_next_id_for_test(&mut self, next: i32) {
        self.next_java_id = next;
    }
}

fn android_filter_without_parent_checks(node: &NodeRef<'_>) -> FilterResult {
    if node.is_hidden() {
        return FilterResult::ExcludeSubtree;
    }
    if node.is_focused() {
        return FilterResult::Include;
    }
    if node.is_graft() || matches!(node.role(), Role::GenericContainer | Role::TextRun) {
        return FilterResult::ExcludeNode;
    }
    FilterResult::Include
}

fn has_excluded_subtree_ancestor(node: &NodeRef<'_>) -> bool {
    let mut cur = node.parent();
    while let Some(anc) = cur {
        if anc.is_root() {
            break;
        }
        if anc.is_hidden() {
            return true;
        }
        if android_filter_without_parent_checks(&anc) == FilterResult::Include
            && is_clipped_by_scroll_parent(&anc, &android_filter_without_parent_checks)
        {
            return true;
        }
        cur = anc.parent();
    }
    false
}

/// Android TalkBack node filter: excludes hidden and scroll-clipped nodes even when they still
/// retain input focus, and propagates `ExcludeSubtree` through transparent wrappers along the
/// full ancestor chain.
pub(crate) fn android_filter(node: &NodeRef<'_>) -> FilterResult {
    if node.is_hidden() {
        return FilterResult::ExcludeSubtree;
    }
    if node.is_focused() {
        if is_clipped_by_scroll_parent(node, &android_filter_without_parent_checks)
            || has_excluded_subtree_ancestor(node)
        {
            return FilterResult::ExcludeSubtree;
        }
        return FilterResult::Include;
    }
    if node.is_graft() || matches!(node.role(), Role::GenericContainer | Role::TextRun) {
        return if has_excluded_subtree_ancestor(node) {
            FilterResult::ExcludeSubtree
        } else {
            FilterResult::ExcludeNode
        };
    }
    if is_clipped_by_scroll_parent(node, &android_filter_without_parent_checks)
        || has_excluded_subtree_ancestor(node)
    {
        return FilterResult::ExcludeSubtree;
    }
    FilterResult::Include
}

/// Returns `true` if `node` is exposed in Android's virtual view hierarchy.
#[inline]
pub(crate) fn is_android_exposed(node: &NodeRef<'_>) -> bool {
    node.is_root() || android_filter(node) == FilterResult::Include
}