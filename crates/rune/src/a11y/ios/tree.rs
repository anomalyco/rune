//! AccessKit tree mirror, reading-order walk, announcement diffing, and UIKit action synthesis
//! for [`super::IosAdapter`].

mod walk;

use accesskit::{
    Action, ActionData, ActionRequest, Affine, Node, NodeId, Role, ScrollUnit, TreeId,
    TreeUpdate,
};

use crate::a11y::roles;
use crate::a11y::tree::ANNOUNCER;
use crate::runtime::HashMap;

use super::{
    IosElement, IosFrame, IosNotification, IosUpdateOutcome, clean_announcement, non_blank,
    scroll_direction_to_action,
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
    reachable: rune_core::fx::FxHashSet<u64>,
    interactive_desc: rune_core::fx::FxHashMap<u64, Option<bool>>,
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
                    | Role::Blockquote
            ) && let Some(v) = node.value().filter(|s| non_blank(s))
            {
                return Some(v.to_owned());
            }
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
        let mut seen = rune_core::fx::FxHashSet::default();
        self.collect_descendant_text_inner(node, &mut out, &mut seen);
        non_blank(&out).then_some(out)
    }

    fn collect_descendant_text_inner(
        &self,
        node: &Node,
        out: &mut String,
        seen: &mut rune_core::fx::FxHashSet<u64>,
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
