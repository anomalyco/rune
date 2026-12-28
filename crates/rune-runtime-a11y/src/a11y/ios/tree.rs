//! Shared canonical accessibility tree walk, announcement diffing, and UIKit action synthesis
//! for [`super::IosAdapter`].

mod delta;
mod groups;
#[doc(hidden)] pub mod walk;

#[doc(hidden)] pub use groups::IosGroup;

use rune_a11y::{
    A11yTree, Action, ActionData, ActionRequest, Affine, BridgeChangeHandler, Node, NodeId, Role,
    ScrollUnit, SharedA11yTree, TreeId,
};
#[cfg(any(test, feature = "test-helpers"))]
use rune_a11y::TreeUpdate;
use rune_core::fx::{FxHashMap, FxHashSet};

use crate::a11y::roles;
use crate::runtime::HashMap;

use delta::{ElementCtx, IosDelta, IosStats, read_announcer};

use super::{
    IosElement, IosFrame, IosNotification, IosUpdateOutcome, clean_announcement, non_blank,
    scroll_direction_to_action,
};

#[derive(Clone, Copy)]
struct WalkCtx {
    transform: Affine,
    clip: Option<IosFrame>,
    #[doc(hidden)] pub scroll: Option<(NodeId, (bool, bool))>,
    in_modal: bool,
    is_root: bool,
    flags: u8,
}

#[derive(Default)]
struct WalkAcc {
    reachable: FxHashSet<u64>,
    interactive_desc: FxHashMap<u64, Option<bool>>,
    seen: FxHashSet<u64>,
    #[doc(hidden)] pub elements: Vec<IosElement>,
    #[doc(hidden)] pub groups: Vec<IosGroup>,
    element_ctx: Vec<ElementCtx>,
    live_now: HashMap<u64, String>,
    labelled_by_fwd: FxHashMap<u64, Vec<NodeId>>,
    labelled_by_rev: FxHashMap<u64, Vec<NodeId>>,
    first_scroll: Option<(NodeId, (bool, bool))>,
    has_modal: bool,
    has_shared_edges: bool,
}

impl WalkAcc {
    fn clear(&mut self) {
        self.reachable.clear();
        self.interactive_desc.clear();
        self.seen.clear();
        self.elements.clear();
        self.groups.clear();
        self.element_ctx.clear();
        self.live_now.clear();
        self.labelled_by_fwd.clear();
        self.labelled_by_rev.clear();
        self.first_scroll = None;
        self.has_modal = false;
        self.has_shared_edges = false;
    }

    #[inline]
    fn record_labelled_by(&mut self, id: NodeId, targets: &[NodeId]) {
        delta::record_labelled_by(&mut self.labelled_by_fwd, &mut self.labelled_by_rev, id, targets);
    }
}

/// Zero-copy read view over the canonical [`A11yTree`] used during the iOS reading-order walk.
#[doc(hidden)] pub struct IosWalker<'a>(#[doc(hidden)] pub &'a A11yTree);

impl<'a> IosWalker<'a> {
    #[inline]
    #[doc(hidden)] pub fn node(&self, id: NodeId) -> Option<&'a Node> {
        self.0.entry(id).map(|e| &e.node)
    }

    #[inline]
    #[doc(hidden)] pub fn focus(&self) -> NodeId {
        self.0.focus_id()
    }

    #[doc(hidden)] pub fn direct_label(&self, node: &Node) -> Option<String> {
        if let Some(l) = node.label().filter(|s| non_blank(s)) {
            return Some(l.to_owned());
        }
        let mut out = String::new();
        for &ref_id in node.labelled_by() {
            let Some(other) = self.node(ref_id) else {
                continue;
            };
            let piece = if other.role() == Role::Label {
                other.value().or_else(|| other.label())
            } else {
                other.label()
            };
            if let Some(p) = piece.filter(|s| non_blank(s)) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(p.trim());
            }
        }
        (!out.is_empty()).then_some(out)
    }

    #[doc(hidden)] pub fn text_runs_text(&self, node: &Node) -> Option<String> {
        let mut out = String::new();
        for &cid in node.children() {
            if let Some(child) = self.node(cid)
                && child.role() == Role::TextRun
                && let Some(v) = child.value()
            {
                out.push_str(v);
            }
        }
        non_blank(&out).then_some(out)
    }

    pub(super) fn has_direct_label(&self, node: &Node) -> bool {
        if node.label().is_some_and(non_blank) {
            return true;
        }
        for &ref_id in node.labelled_by() {
            let Some(other) = self.node(ref_id) else {
                continue;
            };
            let piece = if other.role() == Role::Label {
                other.value().or_else(|| other.label())
            } else {
                other.label()
            };
            if piece.is_some_and(non_blank) {
                return true;
            }
        }
        false
    }

    pub(super) fn has_text_runs_text(&self, node: &Node) -> bool {
        for &cid in node.children() {
            if let Some(child) = self.node(cid)
                && child.role() == Role::TextRun
                && child.value().is_some_and(non_blank)
            {
                return true;
            }
        }
        false
    }

    #[doc(hidden)] pub fn resolve_label(&self, node: &Node) -> Option<String> {
        let mut seen = FxHashSet::default();
        self.resolve_label_with_seen(node, &mut seen)
    }

    pub(super) fn resolve_label_with_seen(
        &self,
        node: &Node,
        seen: &mut FxHashSet<u64>,
    ) -> Option<String> {
        if node.role() == Role::Label {
            return self
                .direct_label(node)
                .or_else(|| node.value().filter(|s| non_blank(s)).map(str::to_owned))
                .or_else(|| self.text_runs_text(node));
        }
        if let Some(l) = self.direct_label(node) {
            return Some(l);
        }
        if roles::named_from_content(node.role())
            || roles::named_by_bridge(node.role())
            || matches!(
                node.role(),
                Role::Heading
                    | Role::ListItem
                    | Role::TreeItem
                    | Role::Paragraph
                    | Role::Article
                    | Role::Status
                    | Role::Alert
                    | Role::Tooltip
                    | Role::Note
                    | Role::Code
                    | Role::Mark
                    | Role::Blockquote
                    | Role::Cell
                    | Role::GridCell
                    | Role::ColumnHeader
                    | Role::RowHeader
            )
        {
            if let Some(runs) = self.text_runs_text(node) {
                return Some(runs);
            }
            if matches!(
                node.role(),
                Role::Heading
                    | Role::Paragraph
                    | Role::Article
                    | Role::Status
                    | Role::Alert
                    | Role::Tooltip
                    | Role::Note
                    | Role::Code
                    | Role::Mark
                    | Role::Blockquote
            ) && let Some(v) = node.value().filter(|s| non_blank(s))
            {
                return Some(v.to_owned());
            }
            return self.collect_descendant_text_with_seen(node, seen);
        }
        None
    }

    #[doc(hidden)] pub fn resolve_spoken_text(&self, node: &Node) -> Option<String> {
        let mut seen = FxHashSet::default();
        self.resolve_spoken_text_with_seen(node, &mut seen)
    }

    pub(super) fn resolve_spoken_text_with_seen(
        &self,
        node: &Node,
        seen: &mut FxHashSet<u64>,
    ) -> Option<String> {
        self.resolve_label_with_seen(node, seen)
            .or_else(|| node.value().filter(|s| non_blank(s)).map(str::to_owned))
            .or_else(|| self.collect_descendant_text_with_seen(node, seen))
    }

    fn collect_descendant_text_with_seen(
        &self,
        node: &Node,
        seen: &mut FxHashSet<u64>,
    ) -> Option<String> {
        if node.children().is_empty() {
            return None;
        }
        let mut out = String::new();
        seen.clear();
        self.collect_descendant_text_inner(node, &mut out, seen);
        non_blank(&out).then_some(out)
    }

    fn collect_descendant_text_inner(
        &self,
        node: &Node,
        out: &mut String,
        seen: &mut rune_core::fx::FxHashSet<u64>,
    ) {
        let mut stack: Vec<NodeId> = node.children().iter().copied().rev().collect();
        while let Some(cid) = stack.pop() {
            if !seen.insert(cid.0) {
                continue;
            }
            let Some(child) = self.node(cid) else {
                continue;
            };
            if child.is_hidden() || child.role() == Role::ListMarker {
                continue;
            }
            if child.role() == Role::Label || child.role() == Role::TextRun {
                if let Some(t) = child
                    .value()
                    .or_else(|| child.label())
                    .filter(|s| non_blank(s))
                {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    out.push_str(t.trim());
                } else {
                    stack.extend(child.children().iter().copied().rev());
                }
            } else if let Some(l) = child.label().filter(|s| non_blank(s)) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(l.trim());
            } else {
                stack.extend(child.children().iter().copied().rev());
            }
        }
    }
}

#[inline]
fn sanitize_zoom(zoom: f32) -> f64 {
    if zoom.is_finite() && zoom > 0.0 {
        f64::from(zoom)
    } else {
        1.0
    }
}

/// Live view of Rune's canonical [`SharedA11yTree`] converted into iOS [`IosElement`] descriptors.
#[derive(Default)]
#[doc(hidden)] pub struct IosTreeState {
    #[doc(hidden)] pub shared: Option<SharedA11yTree>,
    last_zoom: Option<f64>,
    #[doc(hidden)] pub elements: Vec<IosElement>,
    #[doc(hidden)] pub groups: Vec<IosGroup>,
    element_ctx: Vec<ElementCtx>,
    index_by_node: FxHashMap<u64, usize>,
    last_reachable: FxHashSet<u64>,
    labelled_by_fwd: FxHashMap<u64, Vec<NodeId>>,
    labelled_by_rev: FxHashMap<u64, Vec<NodeId>>,
    walk_scratch: WalkAcc,
    delta_scratch: IosDelta,
    last_root_id: Option<NodeId>,
    last_raw_focus: Option<NodeId>,
    has_shared_edges: bool,
    default_scroll: Option<(NodeId, (bool, bool))>,
    had_modal: bool,
    initialized: bool,
    last_announcer: Option<String>,
    last_live: HashMap<u64, String>,
    last_focus: Option<NodeId>,
    stats: IosStats,
}

impl IosTreeState {
    /// Clears all retained iOS accessibility state and releases scratch backing allocations
    /// (used on deactivation or teardown).
    #[doc(hidden)] pub fn clear(&mut self) {
        self.shared = None;
        self.last_zoom = None;
        self.elements.clear();
        self.elements.shrink_to(0);
        self.groups.clear();
        self.groups.shrink_to(0);
        self.element_ctx = Vec::new();
        self.index_by_node = FxHashMap::default();
        self.last_reachable = FxHashSet::default();
        self.labelled_by_fwd = FxHashMap::default();
        self.labelled_by_rev = FxHashMap::default();
        self.walk_scratch = WalkAcc::default();
        self.delta_scratch = IosDelta::default();
        self.last_root_id = None;
        self.last_raw_focus = None;
        self.has_shared_edges = false;
        self.default_scroll = None;
        self.had_modal = false;
        self.initialized = false;
        self.last_announcer = None;
        self.last_live.clear();
        self.last_focus = None;
    }

    #[inline]
    #[doc(hidden)] pub fn elements(&self) -> &[IosElement] {
        &self.elements
    }

    #[inline]
    #[doc(hidden)] pub fn groups(&self) -> &[IosGroup] {
        &self.groups
    }

    #[inline]
    #[doc(hidden)] pub fn element_by_node(&self, id: NodeId) -> Option<&IosElement> {
        self.index_by_node
            .get(&id.0)
            .and_then(|&idx| self.elements.get(idx))
    }

    /// Returns the topmost visible exported element at `(x, y)` in `RuneView` logical points.
    ///
    /// `elements` are stored in forward reading/paint order (earlier siblings before later
    /// siblings, parents before inline/interactive children), so scanning in reverse matches
    /// pointer hit-testing and `rune-a11y`'s `node_at_point` while skipping offscreen focused
    /// elements whose frames were clamped to their enclosing clip viewport.
    #[doc(hidden)] pub fn hit_test(&self, x: f64, y: f64) -> Option<NodeId> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        self.elements
            .iter()
            .enumerate()
            .rev()
            .find(|&(idx, el)| {
                !self.element_ctx.get(idx).is_some_and(|ctx| ctx.clipped_empty)
                    && el.frame.contains(x, y)
            })
            .map(|(_, el)| el.node_id)
    }

    #[inline]
    #[doc(hidden)] pub fn has_modal(&self) -> bool {
        self.had_modal
    }

    /// Rebuilds the iOS element list and UIKit notifications directly from `shared` (zero mirror
    /// map, zero `TreeUpdate` `Vec`), scaling view-point frames by `zoom` into UIKit points.
    #[doc(hidden)] pub fn sync_shared(&mut self, shared: SharedA11yTree, zoom: f32) -> IosUpdateOutcome {
        self.shared = Some(shared);
        self.last_zoom = Some(sanitize_zoom(zoom));
        self.rebuild_from_shared()
    }

    /// Applies an in-place delta transaction to `shared`, patching `elements` in place in
    /// `O(|dirty|)` for eligible non-structural updates and falling back to a scratch-reusing
    /// full rebuild otherwise.
    pub(super) fn apply_shared_delta(
        &mut self,
        shared: &mut SharedA11yTree,
        zoom: f32,
        apply: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) -> IosUpdateOutcome {
        let next_zoom = sanitize_zoom(zoom);
        let eligible = self.initialized
            && !self.has_shared_edges
            && self.shared.as_ref().is_some_and(|s| s.ptr_eq(shared))
            && self
                .last_zoom
                .is_some_and(|prev| prev.to_bits() == next_zoom.to_bits());
        let mut delta = std::mem::take(&mut self.delta_scratch);
        delta.reset(
            eligible,
            self.last_root_id,
            !self.labelled_by_rev.is_empty(),
            (self.elements.len() / 4).max(16),
        );
        let prev_shared_edges = self.has_shared_edges;
        self.has_shared_edges = true;
        {
            let mut tree = shared.write();
            apply(&mut tree, &mut delta);
        }
        self.has_shared_edges = prev_shared_edges;
        self.shared = Some(shared.clone());
        let outcome = if let Some(fast) = self.try_apply_delta(&delta, zoom) {
            self.stats.record(true);
            fast
        } else {
            self.last_zoom = Some(next_zoom);
            self.rebuild_from_shared()
        };
        self.delta_scratch = delta;
        outcome
    }

    /// Rebuilds retained iOS elements when `zoom` changed since the last sync without a new tree
    /// update from the runtime.
    #[doc(hidden)] pub fn resync_zoom(&mut self, zoom: f32) -> Option<IosUpdateOutcome> {
        self.shared.as_ref()?;
        let next = sanitize_zoom(zoom);
        if self.last_zoom.is_some_and(|prev| prev.to_bits() == next.to_bits()) {
            return None;
        }
        self.last_zoom = Some(next);
        Some(self.rebuild_from_shared())
    }

    /// Applies an incremental or full [`TreeUpdate`] in unit tests and returns the resulting
    /// [`IosUpdateOutcome`].
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn apply_update(&mut self, update: &TreeUpdate) -> IosUpdateOutcome {
        if update.tree.is_some() {
            self.shared = Some(SharedA11yTree::new(A11yTree::new(update.clone(), true)));
            self.last_zoom = Some(1.0);
            return self.rebuild_from_shared();
        }
        let Some(mut shared) = self.shared.clone() else {
            return IosUpdateOutcome::default();
        };
        self.apply_shared_delta(&mut shared, 1.0, &mut |tree, handler| {
            tree.apply_update(update.clone(), handler);
        })
    }

    fn rebuild_from_shared(&mut self) -> IosUpdateOutcome {
        let Some(shared) = self.shared.clone() else {
            return IosUpdateOutcome::default();
        };
        let tree = shared.read();
        if tree.is_empty() {
            return IosUpdateOutcome::default();
        }
        let root = tree.root_id();
        let focus = tree.focus_id();

        let zoom = self.last_zoom.unwrap_or(1.0);
        let mut acc = std::mem::take(&mut self.walk_scratch);
        acc.clear();
        let ctx = WalkCtx {
            transform: Affine::scale(zoom),
            clip: None,
            scroll: None,
            in_modal: false,
            is_root: true,
            flags: 0,
        };
        IosWalker(&tree).walk(root, ctx, &mut acc);
        groups::finalize_groups(&mut acc.groups);

        let raw_announcer = read_announcer(&tree);
        drop(tree);

        let mut notifications = Vec::new();
        self.collect_announcements(raw_announcer, &mut acc.live_now, &mut notifications);

        let changed = self.elements != acc.elements || self.groups != acc.groups;
        std::mem::swap(&mut self.elements, &mut acc.elements);
        std::mem::swap(&mut self.groups, &mut acc.groups);
        std::mem::swap(&mut self.element_ctx, &mut acc.element_ctx);
        std::mem::swap(&mut self.last_reachable, &mut acc.reachable);
        std::mem::swap(&mut self.labelled_by_fwd, &mut acc.labelled_by_fwd);
        std::mem::swap(&mut self.labelled_by_rev, &mut acc.labelled_by_rev);
        if changed || !self.initialized {
            self.index_by_node.clear();
            self.index_by_node.reserve(self.elements.len());
            for (idx, el) in self.elements.iter().enumerate() {
                self.index_by_node.insert(el.node_id.0, idx);
            }
        }
        self.default_scroll = acc.first_scroll;
        self.has_shared_edges = acc.has_shared_edges;
        self.last_root_id = Some(root);
        self.last_raw_focus = Some(focus);

        let new_focus =
            (focus != root && self.index_by_node.contains_key(&focus.0)).then_some(focus);
        let focus_moved = self.initialized && new_focus != self.last_focus;
        let modal_toggled = self.initialized && acc.has_modal != self.had_modal;

        if modal_toggled {
            notifications.push(IosNotification::ScreenChanged { focus: new_focus });
        } else if self.initialized && (changed || focus_moved) {
            notifications.push(IosNotification::LayoutChanged {
                focus: focus_moved.then_some(new_focus).flatten(),
            });
        }

        self.had_modal = acc.has_modal;
        self.last_focus = new_focus;
        self.initialized = true;
        acc.clear();
        self.walk_scratch = acc;
        self.stats.record(false);

        IosUpdateOutcome {
            changed,
            notifications,
        }
    }

    fn collect_announcements(
        &mut self,
        raw_announcer: Option<String>,
        live_now: &mut HashMap<u64, String>,
        out: &mut Vec<IosNotification>,
    ) {
        if raw_announcer != self.last_announcer {
            if let Some(ref raw) = raw_announcer {
                let spoken = clean_announcement(raw);
                if !spoken.is_empty() && self.initialized {
                    out.push(IosNotification::Announcement(spoken));
                }
            }
            self.last_announcer = raw_announcer;
        }

        if self.initialized {
            let mut changed_live: Vec<(u64, &str)> = Vec::new();
            for (&id, text) in live_now.iter() {
                if !text.is_empty() && self.last_live.get(&id).map(String::as_str) != Some(text) {
                    changed_live.push((id, text.as_str()));
                }
            }
            if changed_live.len() > 1 {
                changed_live.sort_unstable_by_key(|&(id, _)| id);
            }
            for (_, text) in changed_live {
                out.push(IosNotification::Announcement(text.to_owned()));
            }
        }
        std::mem::swap(&mut self.last_live, live_now);
        live_now.clear();
    }

    /// Builds the [`ActionRequest`] for UIKit's `accessibilityActivate`.
    #[doc(hidden)] pub fn activate_request(&self, id: NodeId) -> Option<ActionRequest> {
        let tree = self.shared.as_ref()?.read();
        let node = &tree.entry(id)?.node;
        if node.is_disabled() {
            return None;
        }
        let action = if node.supports_action(Action::Click) {
            Action::Click
        } else if node.supports_action(Action::Expand) {
            Action::Expand
        } else if node.supports_action(Action::Collapse) {
            Action::Collapse
        } else if node.supports_action(Action::Focus) {
            Action::Focus
        } else {
            return None;
        };
        Some(ActionRequest {
            action,
            target_tree: TreeId::ROOT,
            target_node: id,
            data: None,
        })
    }

    /// Builds the [`ActionRequest`] for UIKit's `accessibilityIncrement`.
    #[doc(hidden)] pub fn increment_request(&self, id: NodeId) -> Option<ActionRequest> {
        let tree = self.shared.as_ref()?.read();
        let node = &tree.entry(id)?.node;
        if node.is_disabled() || !node.supports_action(Action::Increment) {
            return None;
        }
        Some(ActionRequest {
            action: Action::Increment,
            target_tree: TreeId::ROOT,
            target_node: id,
            data: None,
        })
    }

    /// Builds the [`ActionRequest`] for UIKit's `accessibilityDecrement`.
    #[doc(hidden)] pub fn decrement_request(&self, id: NodeId) -> Option<ActionRequest> {
        let tree = self.shared.as_ref()?.read();
        let node = &tree.entry(id)?.node;
        if node.is_disabled() || !node.supports_action(Action::Decrement) {
            return None;
        }
        Some(ActionRequest {
            action: Action::Decrement,
            target_tree: TreeId::ROOT,
            target_node: id,
            data: None,
        })
    }

    /// Builds the [`ActionRequest`] for one `UIAccessibilityCustomAction`.
    #[doc(hidden)] pub fn custom_action_request(&self, id: NodeId, action_id: i32) -> Option<ActionRequest> {
        let tree = self.shared.as_ref()?.read();
        let node = &tree.entry(id)?.node;
        if node.is_disabled() || !node.supports_action(Action::CustomAction) {
            return None;
        }
        if !node.custom_actions().iter().any(|a| a.id == action_id) {
            return None;
        }
        Some(ActionRequest {
            action: Action::CustomAction,
            target_tree: TreeId::ROOT,
            target_node: id,
            data: Some(ActionData::CustomAction(action_id)),
        })
    }

    /// Builds requests for UIKit's `accessibilityElementDidBecomeFocused`.
    #[doc(hidden)] pub fn focus_requests(&self, id: NodeId) -> Vec<ActionRequest> {
        let Some(shared) = self.shared.as_ref() else {
            return Vec::new();
        };
        let tree = shared.read();
        let Some(node) = tree.entry(id).map(|e| &e.node) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if node.supports_action(Action::ScrollIntoView) {
            out.push(ActionRequest {
                action: Action::ScrollIntoView,
                target_tree: TreeId::ROOT,
                target_node: id,
                data: None,
            });
        }
        if node.supports_action(Action::Focus) {
            out.push(ActionRequest {
                action: Action::Focus,
                target_tree: TreeId::ROOT,
                target_node: id,
                data: None,
            });
        }
        out
    }

    /// Builds the page-scroll [`ActionRequest`] for UIKit's `accessibilityScroll:`.
    #[doc(hidden)] pub fn scroll_request(
        &self,
        target: Option<NodeId>,
        raw_direction: isize,
    ) -> Option<ActionRequest> {
        let tree = self.shared.as_ref()?.read();
        let focus = (!tree.is_empty()).then(|| tree.focus_id());
        let (scroll_id, (can_y, can_x)) = target
            .and_then(|id| self.element_by_node(id))
            .and_then(|el| el.scroll_container.map(|sid| (sid, el.scroll_axes)))
            .or_else(|| {
                focus
                    .and_then(|id| self.element_by_node(id))
                    .and_then(|el| el.scroll_container.map(|sid| (sid, el.scroll_axes)))
            })
            .or(self.default_scroll)?;

        let action = scroll_direction_to_action(raw_direction, can_y, can_x)?;
        let scroll_node = &tree.entry(scroll_id)?.node;
        if scroll_node.is_disabled() || !scroll_node.supports_action(action) {
            return None;
        }
        Some(ActionRequest {
            action,
            target_tree: TreeId::ROOT,
            target_node: scroll_id,
            data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
        })
    }
}

#[cfg(test)]
mod delta_tests;
