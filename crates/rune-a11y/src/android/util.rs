//! Pure-Rust Android accessibility constants, numeric range conversion, and pruned virtual view ID
//! mapping ([`NodeIdMap`]).

#![forbid(unsafe_code)]

use rune_core::fx::FxHashMap;

use crate::filter::FilterResult;
use crate::geometry::Rect;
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
pub(crate) const ACTION_SET_TEXT: i32 = 1 << 21;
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
pub(crate) const ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE: &str =
    "ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE";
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

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.node_to_java.is_empty()
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.java_to_node.len()
    }

    /// Removes every entry for which `keep` returns `false` from both directions of the map.
    pub(crate) fn retain_nodes(&mut self, mut keep: impl FnMut(NodeId) -> bool) {
        let java_to_node = &mut self.java_to_node;
        self.node_to_java.retain(|&node_id, &mut java_id| {
            if keep(node_id) {
                true
            } else {
                java_to_node.remove(&java_id);
                false
            }
        });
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

/// Local `O(1)` filter classification for `node` without walking ancestors for inherited
/// `hidden` or scroll-clipping checks.
#[inline]
pub(crate) fn android_filter_local(node: &NodeRef<'_>) -> FilterResult {
    if node.data().is_hidden() {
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

fn is_first_sibling_in_bbox<'a>(
    mut siblings: impl Iterator<Item = NodeRef<'a>>,
    parent_bbox: Rect,
) -> bool {
    siblings.next().is_some_and(|sibling| {
        sibling
            .bounding_box()
            .is_some_and(|bbox| !bbox.intersect(parent_bbox).is_empty())
    })
}

fn is_clipped_by_known_parent(node: &NodeRef<'_>, parent_bbox: Rect) -> bool {
    let Some(bbox) = node.bounding_box() else {
        return false;
    };
    if !bbox.intersect(parent_bbox).is_empty() {
        return false;
    }
    !(is_first_sibling_in_bbox(
        node.following_filtered_siblings(android_filter_local),
        parent_bbox,
    ) || is_first_sibling_in_bbox(
        node.preceding_filtered_siblings(android_filter_local),
        parent_bbox,
    ))
}

fn android_filter_inner(node: &NodeRef<'_>, need_hidden: bool) -> (FilterResult, bool) {
    let local = android_filter_local(node);
    if local == FilterResult::ExcludeSubtree {
        return (FilterResult::ExcludeSubtree, true);
    }
    let mut pending_included = (local == FilterResult::Include).then_some(*node);
    let mut clipped = false;
    let mut cur = node.parent();
    while let Some(anc) = cur {
        let anc_local = android_filter_local(&anc);
        if anc_local == FilterResult::ExcludeSubtree {
            return (FilterResult::ExcludeSubtree, true);
        }
        if anc_local == FilterResult::Include {
            if !clipped
                && let Some(child) = pending_included
                && anc.clips_children()
                && let Some(parent_bbox) = anc.bounding_box()
                && is_clipped_by_known_parent(&child, parent_bbox)
            {
                if !need_hidden {
                    return (FilterResult::ExcludeSubtree, false);
                }
                clipped = true;
            }
            pending_included = (!anc.is_root()).then_some(anc);
        }
        cur = anc.parent();
    }
    if clipped {
        (FilterResult::ExcludeSubtree, false)
    } else {
        (local, false)
    }
}

/// Returns `(android_filter(node), node.is_hidden())` in a single upward ancestor walk.
#[inline]
pub(crate) fn android_filter_with_hidden(node: &NodeRef<'_>) -> (FilterResult, bool) {
    android_filter_inner(node, true)
}

/// Android TalkBack node filter: excludes hidden and scroll-clipped nodes even when they still
/// retain input focus, and propagates `ExcludeSubtree` through transparent wrappers along the
/// full ancestor chain in a single upward walk (`O(depth)` when no clipping ancestor triggers a
/// sibling check).
#[inline]
pub(crate) fn android_filter(node: &NodeRef<'_>) -> FilterResult {
    android_filter_inner(node, false).0
}

/// Returns the nearest ancestor with `android_filter == FilterResult::Include` (or `None` when an
/// ancestor excludes the subtree), scanning transparent wrappers once before validating the first
/// candidate ancestor.
pub(crate) fn android_filtered_parent<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    let mut cur = node.parent();
    while let Some(anc) = cur {
        match android_filter_local(&anc) {
            FilterResult::Include => {
                return (android_filter(&anc) == FilterResult::Include).then_some(anc);
            }
            FilterResult::ExcludeNode => cur = anc.parent(),
            FilterResult::ExcludeSubtree => return None,
        }
    }
    None
}

/// Filters a descendant of an already-verified unhidden, exposed parent without re-walking the
/// ancestor chain above the parent.
#[cfg(any(all(target_os = "android", feature = "android"), test))]
pub(crate) fn android_filter_under_exposed_parent(
    child: &NodeRef<'_>,
    parent_clip_bbox: Option<Rect>,
) -> FilterResult {
    let local = android_filter_local(child);
    if local == FilterResult::Include
        && let Some(parent_bbox) = parent_clip_bbox
        && is_clipped_by_known_parent(child, parent_bbox)
    {
        return FilterResult::ExcludeSubtree;
    }
    local
}

/// Returns `true` if `node` is exposed in Android's virtual view hierarchy.
#[inline]
pub(crate) fn is_android_exposed(node: &NodeRef<'_>) -> bool {
    node.is_root() || android_filter(node) == FilterResult::Include
}