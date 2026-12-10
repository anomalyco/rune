//! AccessKit tree mirror, reading-order walk, announcement diffing, and UIKit action synthesis
//! for [`super::IosAdapter`].

use accesskit::{
    Action, ActionData, ActionRequest, Affine, Live, Node, NodeId, Role, ScrollUnit, TreeId,
    TreeUpdate,
};

use crate::a11y::roles;
use crate::a11y::tree::ANNOUNCER;
use crate::runtime::HashMap;

use super::{
    IosCustomAction, IosElement, IosFrame, IosNotification, IosUpdateOutcome, clean_announcement,
    is_atomic_control, is_internal_text_node, is_item_or_text_container, is_node_actionable,
    is_scroll_container, is_status_or_meter, mul_affine, non_blank, resolve_hint, resolve_value,
    scroll_axes_of, scroll_direction_to_action, supports_activate, traits_for_node, transform_rect,
};

#[derive(Clone, Copy)]
struct WalkCtx {
    transform: Affine,
    clip: Option<IosFrame>,
    scroll: Option<(NodeId, (bool, bool))>,
    in_modal: bool,
    is_root: bool,
}

#[derive(Default)]
struct WalkAcc {
    reachable: rustc_hash::FxHashSet<u64>,
    interactive_desc: rustc_hash::FxHashMap<u64, Option<bool>>,
    elements: Vec<IosElement>,
    live_now: HashMap<u64, String>,
    first_scroll: Option<(NodeId, (bool, bool))>,
    has_modal: bool,
}

/// Live mirror of Rune's AccessKit tree converted into iOS [`IosElement`] descriptors.
#[derive(Default)]
pub(crate) struct IosTreeState {
    root: Option<NodeId>,
    focus: Option<NodeId>,
    nodes: HashMap<u64, Node>,
    elements: Vec<IosElement>,
    default_scroll: Option<(NodeId, (bool, bool))>,
    had_modal: bool,
    initialized: bool,
    last_announcer: Option<String>,
    last_live: HashMap<u64, String>,
    last_focus: Option<NodeId>,
}

impl IosTreeState {
    /// Clears all mirrored tree state (used on deactivation or teardown).
    pub(crate) fn clear(&mut self) {
        self.root = None;
        self.focus = None;
        self.nodes.clear();
        self.elements.clear();
        self.default_scroll = None;
        self.had_modal = false;
        self.initialized = false;
        self.last_announcer = None;
        self.last_live.clear();
        self.last_focus = None;
    }

    #[inline]
    pub(crate) fn elements(&self) -> &[IosElement] {
        &self.elements
    }

    #[inline]
    pub(crate) fn element_by_node(&self, id: NodeId) -> Option<&IosElement> {
        self.elements.iter().find(|e| e.node_id == id)
    }

    #[inline]
    pub(crate) fn has_modal(&self) -> bool {
        self.had_modal
    }

    /// Applies an incremental or full [`TreeUpdate`] and returns whether the element list changed
    /// plus any `UIAccessibilityPostNotification` events to post.
    pub(crate) fn apply_update(&mut self, update: &TreeUpdate) -> IosUpdateOutcome {
        if let Some(tree) = &update.tree {
            self.nodes.clear();
            self.root = Some(tree.root);
        }
        self.focus = Some(update.focus);
        for (id, node) in &update.nodes {
            self.nodes.insert(id.0, node.clone());
        }

        let Some(root) = self.root else {
            return IosUpdateOutcome::default();
        };

        let mut acc = WalkAcc::default();
        let ctx = WalkCtx {
            transform: Affine::IDENTITY,
            clip: None,
            scroll: None,
            in_modal: false,
            is_root: true,
        };
        self.walk(root, ctx, &mut acc);

        // Keep `self.nodes` bounded to the reachable tree so removed subtrees don't accumulate.
        self.nodes.retain(|id, _| acc.reachable.contains(id));

        let mut notifications = Vec::new();
        self.collect_announcements(&acc.live_now, &mut notifications);

        let changed = self.elements != acc.elements;
        self.elements = acc.elements;
        self.default_scroll = acc.first_scroll;

        let new_focus = self
            .focus
            .filter(|&id| id != root && self.elements.iter().any(|e| e.node_id == id));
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

        IosUpdateOutcome {
            changed,
            notifications,
        }
    }

    fn collect_announcements(
        &mut self,
        live_now: &HashMap<u64, String>,
        out: &mut Vec<IosNotification>,
    ) {
        // Dedicated `Tx::announce` live region (`ANNOUNCER`). Compare raw text (including Rune's
        // alternating `\u{200B}` suffix) so identical repeated announcements still fire.
        let raw_announcer = self
            .nodes
            .get(&ANNOUNCER.0)
            .and_then(|n| n.label())
            .filter(|s| !clean_announcement(s).is_empty())
            .map(str::to_owned);
        if raw_announcer != self.last_announcer {
            if let Some(ref raw) = raw_announcer {
                let spoken = clean_announcement(raw);
                if !spoken.is_empty() && self.initialized {
                    out.push(IosNotification::Announcement(spoken));
                }
            }
            self.last_announcer = raw_announcer;
        }

        // Element-level live regions (`Role::Alert`, `Role::Status`, `El::live_region`).
        if self.initialized {
            for (&id, text) in live_now {
                if !text.is_empty() && self.last_live.get(&id).map(String::as_str) != Some(text) {
                    out.push(IosNotification::Announcement(text.clone()));
                }
            }
        }
        self.last_live.clear();
        self.last_live
            .extend(live_now.iter().map(|(&k, v)| (k, v.clone())));
    }

    fn walk(&self, id: NodeId, ctx: WalkCtx, acc: &mut WalkAcc) {
        if !acc.reachable.insert(id.0) {
            return;
        }
        let Some(node) = self.nodes.get(&id.0) else {
            return;
        };
        if id == ANNOUNCER {
            return;
        }
        let is_focused = self.focus == Some(id);
        if !ctx.is_root && !is_focused && node.is_hidden() {
            return;
        }
        let role = node.role();
        if !ctx.is_root && is_internal_text_node(node) {
            return;
        }

        // Skip root's scale transform (points -> physical px); UIKit works in logical points.
        let transform = if ctx.is_root {
            ctx.transform
        } else {
            match node.transform() {
                Some(local) => mul_affine(ctx.transform, *local),
                None => ctx.transform,
            }
        };

        if !ctx.is_root
            && matches!(node.live(), Some(Live::Polite | Live::Assertive))
            && let Some(spoken) = self.resolve_spoken_text(node)
        {
            acc.live_now.insert(id.0, spoken);
        }

        let is_modal_dialog = node.is_modal() && matches!(role, Role::Dialog | Role::AlertDialog);
        if is_modal_dialog {
            acc.has_modal = true;
        }
        let in_modal = ctx.in_modal || is_modal_dialog;

        let raw_frame = node.bounds().map(|r| transform_rect(ctx.transform, r));
        let child_clip = if !ctx.is_root && node.clips_children() {
            match (ctx.clip, raw_frame.filter(|f| !f.is_empty())) {
                (Some(parent), Some(mine)) => Some(parent.intersect(mine)),
                (None, Some(mine)) => Some(mine),
                (parent, None) => parent,
            }
        } else {
            ctx.clip
        };

        let scroll = if !ctx.is_root && is_scroll_container(node) {
            let axes = scroll_axes_of(node);
            if axes.0 || axes.1 {
                if acc.first_scroll.is_none() {
                    acc.first_scroll = Some((id, axes));
                }
                Some((id, axes))
            } else {
                ctx.scroll
            }
        } else {
            ctx.scroll
        };

        let child_ctx = WalkCtx {
            transform,
            clip: child_clip,
            scroll,
            in_modal,
            is_root: false,
        };

        if ctx.is_root || role == Role::Window {
            for &child in node.children() {
                self.walk(child, child_ctx, acc);
            }
            return;
        }

        if is_atomic_control(role) || role == Role::Heading {
            let has_interactive_desc =
                self.has_interactive_descendant_cached(id.0, node, &mut acc.interactive_desc);
            self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
            self.finish_leaf_or_interactive_children(node, child_ctx, has_interactive_desc, acc);
            return;
        }

        if role == Role::Label {
            let has_interactive_desc =
                self.has_interactive_descendant_cached(id.0, node, &mut acc.interactive_desc);
            if self.resolve_label(node).is_some() || is_node_actionable(node, is_focused) {
                self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
            }
            self.finish_leaf_or_interactive_children(node, child_ctx, has_interactive_desc, acc);
            return;
        }

        if matches!(role, Role::Image | Role::Canvas | Role::SvgRoot) {
            if self.resolve_label(node).is_some()
                || node.description().is_some_and(non_blank)
                || is_node_actionable(node, is_focused)
            {
                self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
            }
            self.mark_subtree_reachable(node, &mut acc.reachable);
            return;
        }

        if is_item_or_text_container(role) {
            let actionable = is_node_actionable(node, is_focused);
            if actionable
                && !self.has_interactive_descendant_cached(id.0, node, &mut acc.interactive_desc)
            {
                self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
                self.mark_subtree_reachable(node, &mut acc.reachable);
                return;
            }
            let before = acc.elements.len();
            for &child in node.children() {
                self.walk(child, child_ctx, acc);
            }
            if acc.elements.len() == before
                && (actionable
                    || self.resolve_label(node).is_some()
                    || node.value().is_some_and(non_blank))
            {
                self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
            }
            return;
        }

        if is_status_or_meter(role) {
            let before = acc.elements.len();
            if self.has_interactive_descendant_cached(id.0, node, &mut acc.interactive_desc) {
                for &child in node.children() {
                    self.walk(child, child_ctx, acc);
                }
            }
            if acc.elements.len() == before
                && (self.resolve_label(node).is_some()
                    || node.value().is_some_and(non_blank)
                    || node.numeric_value().is_some()
                    || is_node_actionable(node, is_focused))
            {
                self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
                self.mark_subtree_reachable(node, &mut acc.reachable);
            }
            return;
        }

        let before = acc.elements.len();
        for &child in node.children() {
            self.walk(child, child_ctx, acc);
        }
        if acc.elements.len() == before
            && role != Role::GenericContainer
            && role != Role::ScrollView
            && (is_node_actionable(node, is_focused) || self.direct_label(node).is_some())
        {
            self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
        }
    }

    fn finish_leaf_or_interactive_children(
        &self,
        node: &Node,
        child_ctx: WalkCtx,
        has_interactive_desc: bool,
        acc: &mut WalkAcc,
    ) {
        if has_interactive_desc {
            for &child in node.children() {
                self.walk_interactive_only(child, child_ctx, acc);
            }
        } else {
            self.mark_subtree_reachable(node, &mut acc.reachable);
        }
    }

    fn walk_interactive_only(&self, id: NodeId, ctx: WalkCtx, acc: &mut WalkAcc) {
        let Some(node) = self.nodes.get(&id.0) else {
            return;
        };
        let is_focused = self.focus == Some(id);
        if !is_focused && node.is_hidden() {
            return;
        }
        if is_internal_text_node(node) {
            acc.reachable.insert(id.0);
            return;
        }
        if is_node_actionable(node, is_focused) || is_atomic_control(node.role()) {
            self.walk(id, ctx, acc);
            return;
        }
        acc.reachable.insert(id.0);
        let transform = match node.transform() {
            Some(local) => mul_affine(ctx.transform, *local),
            None => ctx.transform,
        };
        let next_ctx = WalkCtx { transform, ..ctx };
        for &child in node.children() {
            self.walk_interactive_only(child, next_ctx, acc);
        }
    }

    fn mark_subtree_reachable(&self, node: &Node, reachable: &mut rustc_hash::FxHashSet<u64>) {
        for &cid in node.children() {
            if reachable.insert(cid.0)
                && let Some(child) = self.nodes.get(&cid.0)
            {
                self.mark_subtree_reachable(child, reachable);
            }
        }
    }

    fn has_interactive_descendant_cached(
        &self,
        id: u64,
        node: &Node,
        cache: &mut rustc_hash::FxHashMap<u64, Option<bool>>,
    ) -> bool {
        self.has_interactive_descendant_inner(id, node, cache).0
    }

    fn has_interactive_descendant_inner(
        &self,
        id: u64,
        node: &Node,
        cache: &mut rustc_hash::FxHashMap<u64, Option<bool>>,
    ) -> (bool, bool) {
        match cache.get(&id).copied() {
            Some(Some(val)) => return (val, false),
            Some(None) => return (false, true),
            None => {}
        }
        cache.insert(id, None);
        let (mut found, mut hit_cycle) = (false, false);
        for &cid in node.children() {
            let Some(child) = self.nodes.get(&cid.0) else { continue };
            let is_focused = self.focus == Some(cid);
            if (!is_focused && child.is_hidden()) || is_internal_text_node(child) {
                continue;
            }
            if is_node_actionable(child, is_focused) || is_atomic_control(child.role()) {
                found = true;
                break;
            }
            if matches!(cache.get(&cid.0), Some(None)) {
                hit_cycle = true;
                continue;
            }
            let (sub_found, sub_cycle) = self.has_interactive_descendant_inner(cid.0, child, cache);
            if sub_found {
                found = true;
                break;
            }
            hit_cycle |= sub_cycle;
        }
        if found || !hit_cycle {
            cache.insert(id, Some(found));
        } else {
            cache.remove(&id);
        }
        (found, hit_cycle)
    }

    #[allow(clippy::too_many_arguments)]
    fn push_element(
        &self,
        id: NodeId,
        node: &Node,
        raw_frame: Option<IosFrame>,
        clip: Option<IosFrame>,
        scroll: Option<(NodeId, (bool, bool))>,
        in_modal: bool,
        is_focused: bool,
        acc: &mut WalkAcc,
    ) {
        let frame = match (raw_frame, clip) {
            (Some(f), Some(c)) if !f.is_empty() && !c.is_empty() => {
                let clipped = f.intersect(c);
                if clipped.is_empty() {
                    if !is_focused {
                        return;
                    }
                    c
                } else {
                    clipped
                }
            }
            (Some(f), _) => f,
            (None, _) => IosFrame::default(),
        };

        let disabled = node.is_disabled();
        let label = self.resolve_label(node);
        let value = resolve_value(node, label.as_deref());
        let hint = resolve_hint(node, label.as_deref(), value.as_deref());
        let traits = traits_for_node(node);
        let activatable = !disabled && supports_activate(node);
        let adjustable = !disabled
            && (node.supports_action(Action::Increment)
                || node.supports_action(Action::Decrement));

        let custom_actions = if disabled {
            Vec::new()
        } else {
            node.custom_actions()
                .iter()
                .map(|a| IosCustomAction {
                    id: a.id,
                    name: a.description.clone(),
                })
                .collect()
        };

        let user_input_labels = label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.to_owned()])
            .unwrap_or_default();

        let (scroll_container, scroll_axes) = match scroll {
            Some((sid, axes)) => (Some(sid), axes),
            None => (None, (false, false)),
        };

        acc.elements.push(IosElement {
            node_id: id,
            role: node.role(),
            identifier: node.author_id().map(str::to_owned),
            label,
            value,
            hint,
            user_input_labels,
            traits,
            frame,
            activatable,
            adjustable,
            custom_actions,
            scroll_container,
            scroll_axes,
            in_modal,
            focused: is_focused,
        });
    }

    fn direct_label(&self, node: &Node) -> Option<String> {
        if let Some(l) = node.label().filter(|s| non_blank(s)) {
            return Some(l.to_owned());
        }
        let mut out = String::new();
        for &ref_id in node.labelled_by() {
            let Some(other) = self.nodes.get(&ref_id.0) else {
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

    fn text_runs_text(&self, node: &Node) -> Option<String> {
        let mut out = String::new();
        for &cid in node.children() {
            if let Some(child) = self.nodes.get(&cid.0)
                && child.role() == Role::TextRun
                && let Some(v) = child.value()
            {
                out.push_str(v);
            }
        }
        non_blank(&out).then_some(out)
    }

    fn resolve_label(&self, node: &Node) -> Option<String> {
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
            || roles::named_by_accesskit(node.role())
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
                    | Role::Blockquote
                    | Role::Cell
                    | Role::GridCell
                    | Role::ColumnHeader
                    | Role::RowHeader
            )
        {
            return self.collect_descendant_text(node);
        }
        None
    }

    fn resolve_spoken_text(&self, node: &Node) -> Option<String> {
        self.resolve_label(node)
            .or_else(|| node.value().filter(|s| non_blank(s)).map(str::to_owned))
            .or_else(|| self.collect_descendant_text(node))
    }

    fn collect_descendant_text(&self, node: &Node) -> Option<String> {
        let mut out = String::new();
        let mut seen = rustc_hash::FxHashSet::default();
        self.collect_descendant_text_inner(node, &mut out, &mut seen);
        non_blank(&out).then_some(out)
    }

    fn collect_descendant_text_inner(
        &self,
        node: &Node,
        out: &mut String,
        seen: &mut rustc_hash::FxHashSet<u64>,
    ) {
        for &cid in node.children() {
            if !seen.insert(cid.0) {
                continue;
            }
            let Some(child) = self.nodes.get(&cid.0) else {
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
                    self.collect_descendant_text_inner(child, out, seen);
                }
            } else if let Some(l) = child.label().filter(|s| non_blank(s)) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(l.trim());
            } else {
                self.collect_descendant_text_inner(child, out, seen);
            }
        }
    }

    /// Builds the AccessKit [`ActionRequest`] for UIKit's `accessibilityActivate`.
    pub(crate) fn activate_request(&self, id: NodeId) -> Option<ActionRequest> {
        let node = self.nodes.get(&id.0)?;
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

    /// Builds the AccessKit [`ActionRequest`] for UIKit's `accessibilityIncrement`.
    pub(crate) fn increment_request(&self, id: NodeId) -> Option<ActionRequest> {
        let node = self.nodes.get(&id.0)?;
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

    /// Builds the AccessKit [`ActionRequest`] for UIKit's `accessibilityDecrement`.
    pub(crate) fn decrement_request(&self, id: NodeId) -> Option<ActionRequest> {
        let node = self.nodes.get(&id.0)?;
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

    /// Builds the AccessKit [`ActionRequest`] for one `UIAccessibilityCustomAction`.
    pub(crate) fn custom_action_request(&self, id: NodeId, action_id: i32) -> Option<ActionRequest> {
        let node = self.nodes.get(&id.0)?;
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

    /// Builds AccessKit requests for UIKit's `accessibilityElementDidBecomeFocused`.
    pub(crate) fn focus_requests(&self, id: NodeId) -> Vec<ActionRequest> {
        let Some(node) = self.nodes.get(&id.0) else {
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

    /// Builds the AccessKit page-scroll [`ActionRequest`] for UIKit's `accessibilityScroll:`.
    pub(crate) fn scroll_request(
        &self,
        target: Option<NodeId>,
        raw_direction: isize,
    ) -> Option<ActionRequest> {
        let (scroll_id, (can_y, can_x)) = target
            .and_then(|id| self.element_by_node(id))
            .and_then(|el| el.scroll_container.map(|sid| (sid, el.scroll_axes)))
            .or_else(|| {
                self.focus
                    .and_then(|id| self.element_by_node(id))
                    .and_then(|el| el.scroll_container.map(|sid| (sid, el.scroll_axes)))
            })
            .or(self.default_scroll)?;

        let action = scroll_direction_to_action(raw_direction, can_y, can_x)?;
        let scroll_node = self.nodes.get(&scroll_id.0)?;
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
#[path = "tree_tests.rs"]
mod tree_tests;
