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

const MAX_ANCESTOR_DEPTH: usize = 4096;

/// Clipped screen-space visibility shared by Windows UIA (`IsOffscreen`, `GetVisibleRanges`)
/// and Linux AT-SPI2 (`State::Showing`).
#[cfg_attr(not(all(target_os = "windows", feature = "windows")), allow(dead_code))]
pub(crate) enum VisibleClip {
    Hidden,
    Unbounded,
    Rect(Rect),
}

/// Computes `node`'s visible bounding rectangle clipped against every `clips_children()` ancestor
/// and the root node's bounds, returning `VisibleClip::Unbounded` when neither `node` nor any
/// clipping ancestor carries bounds.
#[cfg_attr(not(all(target_os = "windows", feature = "windows")), allow(dead_code))]
pub(crate) fn visible_clip_rect(node: &NodeRef<'_>) -> VisibleClip {
    if node.is_hidden() {
        return VisibleClip::Hidden;
    }
    let mut clip = node.bounding_box();
    if clip.is_some_and(|r| r.is_empty()) {
        return VisibleClip::Hidden;
    }
    let mut cur = node.parent();
    while let Some(ancestor) = cur {
        if ancestor.is_hidden() {
            return VisibleClip::Hidden;
        }
        if (ancestor.clips_children() || ancestor.is_root())
            && let Some(bounds) = ancestor.bounding_box()
        {
            let next = match clip {
                Some(existing) => existing.intersect(bounds),
                None => bounds,
            };
            if next.is_empty() {
                return VisibleClip::Hidden;
            }
            clip = Some(next);
        }
        cur = ancestor.parent();
    }
    match clip {
        Some(rect) => VisibleClip::Rect(rect),
        None => VisibleClip::Unbounded,
    }
}

/// Returns `true` when `node` lies strictly inside a `Role::Document` or `Role::Feed` subtree,
/// or is clipped directly by a `Role::RootWebArea` (`clip_parent`). Inner clipping containers
/// (such as sidebars, menus, lists, and pickers) inside a `Role::RootWebArea` outside any
/// `Role::Document` or `Role::Feed` keep the one-item scroll buffer. Returns `false` for
/// `Role::Terminal` itself or across a `Role::Terminal` ancestor, capped against cycles.
fn has_document_ancestor(node: &NodeRef<'_>, clip_parent: &NodeRef<'_>) -> bool {
    if node.role() == Role::Terminal {
        return false;
    }
    if clip_parent.role() == Role::RootWebArea {
        // `common_filter_base` includes `Role::Terminal`, so no terminal can sit between
        // `node` and its filtered clipping parent.
        return true;
    }
    let mut cur = node.parent();
    for _ in 0..MAX_ANCESTOR_DEPTH {
        let Some(ancestor) = cur else {
            return false;
        };
        match ancestor.role() {
            Role::Terminal | Role::RootWebArea => return false,
            Role::Document | Role::Feed => return true,
            _ => cur = ancestor.parent(),
        }
    }
    false
}

/// Standard filter excluding hidden subtrees, `GenericContainer` / `TextRun` wrappers,
/// and off-screen clipped items beyond the one-item scroll buffer (except directly under a
/// clipping `Role::RootWebArea` or strictly inside `Role::Document` / `Role::Feed` subtrees,
/// where mounted off-screen descendants remain exposed for navigation with `IsOffscreen = true`).
pub fn common_filter(node: &NodeRef<'_>) -> FilterResult {
    if let Some(result) = common_filter_base(node) {
        return result;
    }

    if let Some(parent) = node.filtered_parent(&common_filter_without_parent_checks) {
        if common_filter(&parent) == FilterResult::ExcludeSubtree {
            return FilterResult::ExcludeSubtree;
        }
        if is_clipped_by_scroll_parent(node, &common_filter_without_parent_checks)
            && !has_document_ancestor(node, &parent)
        {
            return FilterResult::ExcludeSubtree;
        }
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

#[cfg(test)]
#[path = "filter_tests.rs"]
mod tests;
