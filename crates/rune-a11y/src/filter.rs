//! Accessibility tree filtering rules matching platform assistive-technology expectations.

#![forbid(unsafe_code)]

use crate::geometry::Rect;
use crate::model::NodeId;
#[cfg(feature = "windows")]
use crate::model::NodeFlags;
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

/// Clipped screen-space visibility shared by Windows UIA (`IsOffscreen`, `GetVisibleRanges`),
/// macOS `AXVisibleCharacterRange`, Linux AT-SPI2 (`State::Showing`), and Android
/// (`setBoundsInScreen`, `setVisibleToUser`).
#[cfg_attr(
    not(any(
        all(target_os = "windows", feature = "windows"),
        all(target_os = "macos", feature = "macos"),
        test
    )),
    allow(dead_code)
)]
pub(crate) enum VisibleClip {
    Hidden,
    Unbounded,
    Rect(Rect),
}

/// Computes `node`'s visible bounding rectangle clipped against every `clips_children()` ancestor
/// and the root node's bounds, returning `VisibleClip::Unbounded` when neither `node` nor any
/// clipping ancestor carries bounds.
#[cfg_attr(
    not(any(
        all(target_os = "windows", feature = "windows"),
        all(target_os = "macos", feature = "macos"),
        test
    )),
    allow(dead_code)
)]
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

/// Returns whether a `Role::TextRun` or drawn `long_text` line node `run` is visible within its
/// enclosing text container `root_id` (whose own clipped viewport is `doc_clip`).
#[cfg_attr(
    not(any(
        all(target_os = "windows", feature = "windows"),
        all(target_os = "macos", feature = "macos"),
        test
    )),
    allow(dead_code)
)]
pub(crate) fn is_run_visible(run: &NodeRef<'_>, root_id: NodeId, doc_clip: Option<Rect>) -> bool {
    if run.is_hidden() {
        return false;
    }
    // Rune omits bounds for fully clipped runs; treat missing bounds as not visible rather than
    // inheriting a visible ancestor's rect.
    let Some(bounds) = run.bounding_box() else {
        return false;
    };
    if bounds.is_empty() {
        return false;
    }
    let mut visible = match doc_clip {
        Some(clip) => bounds.intersect(clip),
        None => bounds,
    };
    if visible.is_empty() {
        return false;
    }
    let mut cur = run.parent();
    while let Some(ancestor) = cur {
        if ancestor.id() == root_id {
            break;
        }
        if ancestor.is_hidden() {
            return false;
        }
        if ancestor.clips_children()
            && let Some(clip) = ancestor.bounding_box()
        {
            visible = visible.intersect(clip);
            if visible.is_empty() {
                return false;
            }
        }
        cur = ancestor.parent();
    }
    true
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

    let mut cur = *node;
    for _ in 0..MAX_ANCESTOR_DEPTH {
        let Some(parent) = cur.filtered_parent(&common_filter_without_parent_checks) else {
            break;
        };
        let parent_base = common_filter_base(&parent);
        if parent_base == Some(FilterResult::ExcludeSubtree) {
            return FilterResult::ExcludeSubtree;
        }
        if is_clipped_by_scroll_parent(&cur, &common_filter_without_parent_checks)
            && !has_document_ancestor(&cur, &parent)
        {
            return FilterResult::ExcludeSubtree;
        }
        if parent_base.is_some() {
            break;
        }
        cur = parent;
    }

    #[cfg(feature = "windows")]
    if is_bare_group(node) && has_root_web_area_ancestor(node) {
        return FilterResult::ExcludeNode;
    }

    FilterResult::Include
}

#[cfg(feature = "windows")]
fn is_bare_group(node: &NodeRef<'_>) -> bool {
    if node.role() != Role::Group || node.is_root() {
        return false;
    }
    let d = node.data();
    const IGNORED_FLAGS: u32 = NodeFlags::HAS_BOUNDS | NodeFlags::CLIPS_CHILDREN;
    if d.action_mask().0 != 0
        || (d.flags().0 & !IGNORED_FLAGS) != 0
        || d.label().is_some_and(|s| !s.is_empty())
        || d.value().is_some_and(|s| !s.is_empty())
        || d.is_expanded().is_some()
        || d.is_selected().is_some()
    {
        return false;
    }
    d.more_ref().is_none_or(|m| {
        m.controls.is_empty()
            && m.labelled_by.is_empty()
            && m.owns.is_empty()
            && m.active_descendant.is_none()
            && m.description.is_none()
            && m.placeholder.is_none()
            && m.url.is_none()
            && m.rare_strings.is_none()
            && m.scroll_x.is_none()
            && m.scroll_y.is_none()
            && m.numeric_value.is_none()
            && m.row_count.is_none()
            && m.column_count.is_none()
            && m.row_index.is_none()
            && m.column_index.is_none()
            && m.level.is_none()
            && m.size_of_set.is_none()
            && m.position_in_set.is_none()
            && m.invalid.is_none()
            && m.toggled.is_none()
            && m.live.is_none()
            && m.orientation.is_none()
            && m.sort_direction.is_none()
            && m.aria_current.is_none()
            && m.auto_complete.is_none()
            && m.has_popup.is_none()
            && m.list_style.is_none()
            && m.custom_actions.is_empty()
    })
}

#[cfg(feature = "windows")]
fn has_root_web_area_ancestor(node: &NodeRef<'_>) -> bool {
    let mut cur = node.parent();
    for _ in 0..MAX_ANCESTOR_DEPTH {
        let Some(ancestor) = cur else {
            return false;
        };
        if ancestor.role() == Role::RootWebArea {
            return true;
        }
        cur = ancestor.parent();
    }
    false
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
