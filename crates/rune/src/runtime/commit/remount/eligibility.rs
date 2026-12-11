//! Per-list eligibility for the cheap `CommitKind::Remount` path.
//!
//! A `virtual_rows` list or `virtual_items` container can remount in place when its container node
//! and scroll viewport satisfy the layout invariants that `remount_virtuals` preserves. Lists that
//! fail these checks fall back to a full `Rebuild` only when their own window wants to move: an
//! untouched ineligible list in another pane does not force a scrolling eligible list to rebuild
//! the whole view.

use super::*;

/// Why a single virtual list or `virtual_items` container cannot remount in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum RemountBlocker {
    /// Eager `El::virtualize` list (or row source count mismatch): rows are built inside `view`.
    EagerVirtualize,
    /// Container node is missing, exiting, or combines unsupported modifiers (e.g. `.scroll(..)`
    /// on the `virtual_rows` list node itself).
    ListNode,
    /// Direct child of a `.growth(..)` stack, whose `child_in_row` depends on `animate_layout`
    /// which `Node` does not retain.
    DirectInGrowth,
    /// Scroll viewport is missing, sets `.growth(..)`, or does not scroll vertically.
    ScrollViewport,
    /// `virtual_rows` list contains a nested `virtual_items` container.
    NestedVirtualItems,
    /// `virtual_items` container itself scrolls horizontally (`scroll_x` / `scroll_xy`), so newly
    /// entering items would need `ScrollXChild` style rewrites during `flatten`.
    VirtualItemsScrollX,
    /// `virtual_items` container contains a nested virtual list or `virtual_items` container.
    NestedVirtual,
    /// Virtual list or `virtual_items` container itself is a mounted `RetainedRegion`.
    ContainsRetained,
}

impl RemountBlocker {
    /// Human-readable debug warning reason when a scroll-only commit falls back to a full view
    /// rebuild because of this blocker. Returns `None` for eager `El::virtualize`, which is
    /// already covered by the >200-row overbuild warning.
    #[cfg(debug_assertions)]
    pub(in crate::runtime) fn warning(self) -> Option<&'static str> {
        match self {
            Self::EagerVirtualize => None,
            Self::ListNode => Some("the list element cannot be remounted in place (e.g. it also sets `.scroll(..)`)"),
            Self::DirectInGrowth => Some("it is a direct child of a `.growth(..)` stack; wrap it in a plain container so its rows can remount without rebuilding the view"),
            Self::ScrollViewport => Some("its scroll viewport is missing, sets `.growth(..)`, or does not scroll vertically"),
            Self::NestedVirtualItems => Some("it contains a nested `.virtual_items(..)` container"),
            Self::VirtualItemsScrollX => Some("the `.virtual_items(..)` container itself scrolls horizontally; put `.virtual_items(..)` on a child inside the scroll viewport so entering items can remount without rebuilding the view"),
            Self::NestedVirtual => Some("the `.virtual_items(..)` container holds a nested virtual list"),
            Self::ContainsRetained => Some("it hosted, mounted, or unmounted a `RetainedRegion` during virtual scroll; falling back to full rebuild so retained regions stay synchronized"),
        }
    }

    /// Emits the debug fallback warning when a scroll-only virtual commit falls back to rebuild.
    #[inline]
    pub(in crate::runtime) fn warn_virtual_fallback(self, cause: u16, path: &str) {
        #[cfg(debug_assertions)]
        if cause == CommitWhy::VIRTUAL
            && let Some(reason) = self.warning()
        {
            crate::tooling::perf_warn::virtual_remount_fallback(path, reason);
        }
        #[cfg(not(debug_assertions))]
        let _ = (cause, path);
    }
}

/// Result of checking whether a scroll-only commit can take `CommitKind::Remount`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::runtime) enum RemountCheck {
    /// Every list needing a window shift can remount in place.
    Ready,
    /// A window-wide precondition failed (hot reload, redacted text, aspect-ratio change, etc.).
    GlobalBlocked,
    /// A list that needs a window shift (or a list in the window when none shifted yet) is blocked.
    ListBlocked(String, RemountBlocker),
}

#[inline]
fn has_nested_items(virtual_items: &virtual_items::VirtualItemsState, path: &str) -> bool {
    virtual_items.keys().any(|other| {
        other != path && other.strip_prefix(path).is_some_and(|r| r.starts_with('/'))
    })
}

#[inline]
fn has_nested_any(
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    virtual_items: &virtual_items::VirtualItemsState,
    path: &str,
) -> bool {
    has_nested_items(virtual_items, path)
        || virtuals.keys().any(|other| {
            other != path && other.strip_prefix(path).is_some_and(|r| r.starts_with('/'))
        })
}

/// Whether `virtual_rows` list `v` at `path` can remount in place, or the reason it cannot.
///
/// A `virtual_rows` list that sits directly inside a `scroll_xy()` viewport is eligible:
/// `ScrollXChild` only rewrites the list container's own style during the initial full flatten,
/// `remount_virtuals` clones `taffy.style(list_taffy)` (preserving that style) and updates only
/// vertical padding, `list.scroll.is_none()` ensures rows never receive `ScrollXChild`, and
/// `mark_dirty_and_ancestors` + `solve` recomputes `max_content` width and horizontal scroll range.
#[allow(clippy::too_many_arguments)]
pub(super) fn virtual_list_blocker(
    nodes: &[Node],
    path_ids: &HashMap<types::NodePath, NodeId>,
    node_index: &NodeIndex,
    virtual_items: &virtual_items::VirtualItemsState,
    retained: &crate::memo::retained::RetainedRegistry,
    path: &str,
    v: &crate::el::virtual_list::VirtualList,
) -> Option<RemountBlocker> {
    if retained.has_at(path) {
        return Some(RemountBlocker::ContainsRetained);
    }
    if !v.indexed || !v.selection.pins.source().and_then(|s| s.rebuild()).is_some_and(|s| s.count == v.keys.len()) {
        return Some(RemountBlocker::EagerVirtualize);
    }
    let Some(&list_id) = path_ids.get(path) else { return Some(RemountBlocker::ListNode) };
    let Some(&list_idx) = node_index.get(&list_id) else { return Some(RemountBlocker::ListNode) };
    let Some(list_node) = nodes.get(list_idx) else { return Some(RemountBlocker::ListNode) };
    if !(list_node.id == list_id
        && list_node.path == path
        && !list_node.hidden()
        && list_node.virtual_list()
        && (list_node.growth.is_some() || !v.uses_growth_rows())
        && list_node.scroll.is_none())
    {
        return Some(RemountBlocker::ListNode);
    }
    // A list that is itself a direct child of a growth stack computes `child_in_row` from its own
    // `animate_layout` flag in `flatten`, which `Node` does not retain.
    if list_node.in_row() == RowLayout::Free && list_node.parent().is_some_and(|p| nodes[p].growth.is_some()) {
        return Some(RemountBlocker::DirectInGrowth);
    }
    let Some(&scroll_id) = path_ids.get(v.scroll_path.as_str()) else { return Some(RemountBlocker::ScrollViewport) };
    let Some(&scroll_idx) = node_index.get(&scroll_id) else { return Some(RemountBlocker::ScrollViewport) };
    if !nodes.get(scroll_idx).is_some_and(|n| {
        n.id == scroll_id
            && n.path == v.scroll_path
            && !n.hidden()
            && n.scroll.is_some()
            && if v.horizontal { n.scroll_axes.x() } else { n.scroll_axes.y() }
            && n.growth.is_none()
    }) {
        return Some(RemountBlocker::ScrollViewport);
    }
    // Nested `virtual_rows` inside `virtual_rows` remount recursively; `virtual_items` nested
    // inside `virtual_rows` still fall back to a full rebuild.
    if has_nested_items(virtual_items, path) {
        return Some(RemountBlocker::NestedVirtualItems);
    }
    None
}

/// Whether `virtual_items` container at `path` can remount in place, or the reason it cannot.
#[allow(clippy::too_many_arguments)]
pub(super) fn virtual_items_blocker(
    nodes: &[Node],
    path_ids: &HashMap<types::NodePath, NodeId>,
    node_index: &NodeIndex,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    virtual_items: &virtual_items::VirtualItemsState,
    retained: &crate::memo::retained::RetainedRegistry,
    path: &str,
) -> Option<RemountBlocker> {
    if retained.has_at(path) {
        return Some(RemountBlocker::ContainsRetained);
    }
    let Some(&container_id) = path_ids.get(path) else { return Some(RemountBlocker::ListNode) };
    let Some(&container_idx) = node_index.get(&container_id) else { return Some(RemountBlocker::ListNode) };
    let Some(n) = nodes.get(container_idx) else { return Some(RemountBlocker::ListNode) };
    if !(n.id == container_id && n.path == path && !n.hidden() && n.virtual_items() && !n.virtual_list() && n.growth.is_none()) {
        return Some(RemountBlocker::ListNode);
    }
    if n.scroll.is_some() && n.scroll_axes.x() {
        return Some(RemountBlocker::VirtualItemsScrollX);
    }
    if n.in_row() == RowLayout::Free && n.parent().is_some_and(|p| nodes[p].growth.is_some()) {
        return Some(RemountBlocker::DirectInGrowth);
    }
    if has_nested_any(virtuals, virtual_items, path) {
        return Some(RemountBlocker::NestedVirtual);
    }
    None
}

impl CommitState {
    /// Window-wide preconditions shared by `virtual_only` and `RuntimeCore::remount_check`.
    pub(in crate::runtime) fn nodes_remountable(
        &self,
        tree: &types::TreeState,
        hot: bool,
        checking_live_only: bool,
    ) -> bool {
        if hot || checking_live_only || (self.virtuals.is_empty() && self.virtual_items.is_empty()) || tree.nodes.is_empty() {
            return false;
        }
        if !tree.aspect_snap.is_empty() {
            return false;
        }
        let check_aspect = tree.has_pixel_aspect;
        tree.nodes.iter().all(|n| {
            relayout::reusable(n)
                && n.text().is_none_or(|t| !t.redacted)
                && (!check_aspect
                    || n.cold.get().and_then(|c| c.pixel_aspect).is_none_or(|r| {
                        n.vis.pixels.as_ref().is_some_and(|p| flatten::pixel_ratio(p) == r)
                    }))
        })
    }

    /// Whether every virtual list / `virtual_items` container in the window can remount in place.
    #[cfg(test)]
    pub(in crate::runtime) fn virtual_only(&self, tree: &types::TreeState, hot: bool, checking_live_only: bool) -> bool {
        if !self.nodes_remountable(tree, hot, checking_live_only) {
            return false;
        }
        for (path, v) in &self.virtuals {
            if virtual_list_blocker(&tree.nodes, &tree.path_ids, &tree.node_index, &self.virtual_items, &self.retained, path, v).is_some() {
                return false;
            }
        }
        for path in self.virtual_items.keys() {
            if virtual_items_blocker(&tree.nodes, &tree.path_ids, &tree.node_index, &self.virtuals, &self.virtual_items, &self.retained, path).is_some() {
                return false;
            }
        }
        true
    }
}

impl RuntimeCore {
    /// Checks whether a scroll-only commit can take `CommitKind::Remount`.
    ///
    /// When one or more lists actually want a window shift, only those lists need to be remountable:
    /// an untouched ineligible list in another pane stays moved intact and does not force a full
    /// view rebuild. When no list currently wants a shift (e.g. a direct `commit_kind` query before
    /// scrolling), every list is checked.
    pub(in crate::runtime) fn remount_check(&self) -> RemountCheck {
        if !self.commit.nodes_remountable(&self.tree, self.frame.has_hot(), self.checking_live_only()) {
            return RemountCheck::GlobalBlocked;
        }
        let focused = self.kbd.focus.path();
        let mut any_wanted = false;
        let mut wanted_blocker: Option<(String, RemountBlocker)> = None;
        let mut any_blocker: Option<(String, RemountBlocker)> = None;

        for (path, v) in &self.commit.virtuals {
            let wants = self.wants_window(path, v) || v.anchor_delta() != 0.0;
            any_wanted |= wants;
            if let Some(b) = virtual_list_blocker(
                &self.tree.nodes,
                &self.tree.path_ids,
                &self.tree.node_index,
                &self.commit.virtual_items,
                &self.commit.retained,
                path,
                v,
            ) {
                if wants && wanted_blocker.is_none() {
                    wanted_blocker = Some((path.clone(), b));
                }
                if any_blocker.is_none() {
                    any_blocker = Some((path.clone(), b));
                }
            }
        }
        for (path, c) in self.commit.virtual_items.iter() {
            let wants = self
                .tree
                .id_of_path(path)
                .and_then(|id| self.tree.index_of_id(id))
                .is_some_and(|i| !self.subtree_exiting(i) && c.wants_window(path, focused));
            any_wanted |= wants;
            if let Some(b) = virtual_items_blocker(
                &self.tree.nodes,
                &self.tree.path_ids,
                &self.tree.node_index,
                &self.commit.virtuals,
                &self.commit.virtual_items,
                &self.commit.retained,
                path,
            ) {
                if wants && wanted_blocker.is_none() {
                    wanted_blocker = Some((path.clone(), b));
                }
                if any_blocker.is_none() {
                    any_blocker = Some((path.clone(), b));
                }
            }
        }

        let blocker = if any_wanted { wanted_blocker } else { any_blocker };
        match blocker {
            Some((path, reason)) => RemountCheck::ListBlocked(path, reason),
            None => RemountCheck::Ready,
        }
    }
}
