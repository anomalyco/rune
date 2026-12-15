//! Accessibility tree filtering rules matching platform assistive-technology expectations.

#![forbid(unsafe_code)]

use crate::geometry::Rect;
use crate::roles::Role;
use crate::tree::NodeRef;

/// Outcome of filtering a node for exposure in a platform accessibility tree.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub enum FilterResult {
    Include,
    ExcludeNode,
    ExcludeSubtree,
}

fn common_filter_base(node: &NodeRef<'_>) -> Option<FilterResult> {
    if node.is_focused() {
        return Some(FilterResult::Include);
    }
    if node.is_hidden() {
        return Some(FilterResult::ExcludeSubtree);
    }
    if node.is_graft() {
        return Some(FilterResult::ExcludeNode);
    }
    let role = node.role();
    if role == Role::GenericContainer || role == Role::TextRun {
        return Some(FilterResult::ExcludeNode);
    }
    None
}

fn common_filter_without_parent_checks(node: &NodeRef<'_>) -> FilterResult {
    common_filter_base(node).unwrap_or(FilterResult::Include)
}

fn is_first_sibling_in_parent_bbox<'a>(
    mut siblings: impl Iterator<Item = NodeRef<'a>>,
    parent_bbox: Rect,
) -> bool {
    siblings.next().is_some_and(|sibling| {
        sibling
            .bounding_box()
            .is_some_and(|bbox| !bbox.intersect(parent_bbox).is_empty())
    })
}

pub(crate) fn is_clipped_by_scroll_parent(
    node: &NodeRef<'_>,
    base_filter: &impl Fn(&NodeRef<'_>) -> FilterResult,
) -> bool {
    if let Some(parent) = node.filtered_parent(base_filter)
        && parent.clips_children()
        && let Some(bbox) = node.bounding_box()
        && let Some(parent_bbox) = parent.bounding_box()
        && bbox.intersect(parent_bbox).is_empty()
        && !(is_first_sibling_in_parent_bbox(
            node.following_filtered_siblings(base_filter),
            parent_bbox,
        ) || is_first_sibling_in_parent_bbox(
            node.preceding_filtered_siblings(base_filter),
            parent_bbox,
        ))
    {
        return true;
    }
    false
}

/// Standard filter excluding hidden subtrees, `GenericContainer` / `TextRun` wrappers,
/// and off-screen clipped items beyond the one-item scroll buffer.
pub fn common_filter(node: &NodeRef<'_>) -> FilterResult {
    if let Some(result) = common_filter_base(node) {
        return result;
    }

    if let Some(parent) = node.filtered_parent(&common_filter_without_parent_checks)
        && common_filter(&parent) == FilterResult::ExcludeSubtree
    {
        return FilterResult::ExcludeSubtree;
    }

    if is_clipped_by_scroll_parent(node, &common_filter_without_parent_checks) {
        return FilterResult::ExcludeSubtree;
    }

    FilterResult::Include
}

/// Same as [`common_filter`], always keeping the tree root included.
pub fn common_filter_with_root_exception(node: &NodeRef<'_>) -> FilterResult {
    if node.is_root() {
        return FilterResult::Include;
    }
    common_filter(node)
}