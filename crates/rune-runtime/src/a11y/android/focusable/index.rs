//! Rebuild the TalkBack focus and semantics index directly from the shared canonical
//! [`rune_a11y::A11yTree`] (zero mirror node map, zero node clones).

use std::borrow::Cow;

use rune_a11y::{A11yTree, Action, Affine, Node, NodeId, Rect, Role};

use super::super::semantics::{
    ActivePane, AndroidNodeSemantics, CollectionContext, custom_actions_for_node,
    derive_collection_info, derive_collection_item, pane_event_class_name, pane_title_for_node,
};
use super::{
    AndroidNodeProps, AndroidTreeIndex, IndexedNode, android_class_name, is_grouping_role,
    is_text_input, resets_grouping_scope,
};
use crate::a11y::roles;

impl AndroidTreeIndex {
    #[doc(hidden)] pub fn ensure_indexed(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        self.props_by_id.clear();
        self.semantics_by_id.clear();
        self.entries.clear();
        self.pending_panes.clear();
        let Some(shared) = self.shared.clone() else {
            return;
        };
        let tree = shared.read();
        if tree.is_empty() {
            return;
        }
        let root = tree.root_id();
        let mut visited = rune_core::fx::FxHashSet::default();
        let mut root_ordinal = 0i32;
        self.walk(
            &tree,
            root,
            Affine::IDENTITY,
            false,
            true,
            None,
            &mut root_ordinal,
            &mut visited,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn walk(
        &mut self,
        tree: &A11yTree,
        id: NodeId,
        parent_transform: Affine,
        in_group: bool,
        is_root: bool,
        collection_ctx: Option<CollectionContext>,
        ordinal: &mut i32,
        visited: &mut rune_core::fx::FxHashSet<u64>,
    ) {
        if !visited.insert(id.0) {
            return;
        }
        let Some(node) = tree.entry(id).map(|e| &e.node) else {
            return;
        };
        let is_focused = tree.focus_id() == id;
        if !is_root && !is_focused && node.is_hidden() {
            return;
        }

        let transform = match node.transform() {
            Some(local) => mul_affine(parent_transform, *local),
            None => parent_transform,
        };

        let role = node.role();
        if !is_root && matches!(role, Role::GenericContainer | Role::TextRun) {
            for &child in node.children() {
                self.walk(
                    tree,
                    child,
                    transform,
                    in_group,
                    false,
                    collection_ctx,
                    ordinal,
                    visited,
                );
            }
            return;
        }

        let filtered_children = filtered_children(tree, node);
        let focusable =
            (node.supports_action(Action::Focus) || (is_focused && !is_root)) && role != Role::ScrollView;
        let clickable = node.supports_action(Action::Click);
        let range_control =
            node.supports_action(Action::Increment) || node.supports_action(Action::Decrement);
        let actionable = focusable || clickable || range_control || is_text_input(role);

        let content_description = android_content_description(tree, node).map(Cow::into_owned);
        let text = android_text(tree, node).map(Cow::into_owned);
        let has_own_spoken = content_description.as_deref().is_some_and(non_blank)
            || text.as_deref().is_some_and(non_blank);

        let props = if is_root || role == Role::Window {
            AndroidNodeProps::default()
        } else if is_grouping_role(role) {
            let srf = if actionable {
                false
            } else if filtered_children.is_empty() {
                has_own_spoken
            } else if has_ungrouped_speaking_descendant(tree, &filtered_children) {
                true
            } else if has_own_spoken && !has_grouping_descendant(tree, &filtered_children) {
                let own = content_description
                    .as_deref()
                    .filter(|s| non_blank(s))
                    .or_else(|| text.as_deref().filter(|s| non_blank(s)))
                    .map(str::trim)
                    .unwrap_or("");
                let child_words = actionable_descendant_words(tree, &filtered_children);
                !own.is_empty() && own != child_words
            } else {
                false
            };
            AndroidNodeProps {
                screen_reader_focusable: srf,
                heading: role == Role::Heading,
            }
        } else if role == Role::Label {
            AndroidNodeProps {
                screen_reader_focusable: !in_group && !actionable && has_own_spoken,
                heading: false,
            }
        } else if role == Role::Image {
            AndroidNodeProps {
                screen_reader_focusable: !in_group
                    && !actionable
                    && filtered_children.is_empty()
                    && has_own_spoken,
                heading: false,
            }
        } else {
            AndroidNodeProps::default()
        };

        self.props_by_id.insert(id.0, props);

        let custom_actions = custom_actions_for_node(node, &mut self.custom_action_ids);
        let pane_title = pane_title_for_node(node, tree);
        if let Some(ref title) = pane_title {
            self.pending_panes.push((
                id,
                ActivePane {
                    title: title.clone(),
                    is_root,
                    class_name: pane_event_class_name(role),
                },
            ));
        }

        let (collection, collection_item, child_collection_ctx, fresh_child_ordinal) =
            if let Some((col_info, new_ctx)) =
                derive_collection_info(role, node, tree, Some(tree.focus_id()), collection_ctx)
            {
                (Some(col_info), None, Some(new_ctx), true)
            } else {
                let (item, child_ctx, fresh) = derive_collection_item(
                    role,
                    node,
                    &filtered_children,
                    tree,
                    collection_ctx,
                    ordinal,
                );
                (None, item, child_ctx, fresh)
            };

        let semantics = AndroidNodeSemantics {
            flags: props.to_flags(),
            collection,
            collection_item,
            pane_title,
            custom_actions,
        };
        self.semantics_by_id.insert(id.0, semantics);

        let class_name = android_class_name(node);
        if !is_root {
            let bounds_px = node.bounds().map(|r| transform_rect_px(transform, r));
            let android_clickable = clickable || (focusable && !is_focused && !range_control);
            self.entries.push(IndexedNode {
                id,
                class_name,
                bounds_px,
                content_description,
                text,
                child_count: filtered_children.len(),
                focusable,
                clickable: android_clickable,
                props,
            });
        }

        let child_in_group = if is_root || resets_grouping_scope(role) {
            false
        } else if is_grouping_role(role) || roles::leaf_control(role) {
            true
        } else {
            in_group
        };

        if fresh_child_ordinal {
            let mut next_ordinal = 0i32;
            for &child in node.children() {
                self.walk(
                    tree,
                    child,
                    transform,
                    child_in_group,
                    false,
                    child_collection_ctx,
                    &mut next_ordinal,
                    visited,
                );
            }
        } else {
            for &child in node.children() {
                self.walk(
                    tree,
                    child,
                    transform,
                    child_in_group,
                    false,
                    child_collection_ctx,
                    ordinal,
                    visited,
                );
            }
        }
    }
}

fn filtered_children(tree: &A11yTree, node: &Node) -> Vec<NodeId> {
    let mut out = Vec::with_capacity(node.children().len());
    for &child in node.children() {
        collect_filtered(tree, child, &mut out);
    }
    out
}

fn collect_filtered(tree: &A11yTree, id: NodeId, out: &mut Vec<NodeId>) {
    let Some(node) = tree.entry(id).map(|e| &e.node) else {
        return;
    };
    let is_focused = tree.focus_id() == id;
    if !is_focused && node.is_hidden() {
        return;
    }
    if matches!(node.role(), Role::GenericContainer | Role::TextRun) {
        for &child in node.children() {
            collect_filtered(tree, child, out);
        }
        return;
    }
    out.push(id);
}

fn is_node_actionable(tree: &A11yTree, id: NodeId, node: &Node) -> bool {
    let role = node.role();
    let is_focused = tree.focus_id() == id;
    let is_root = tree.root_id() == id;
    let focusable =
        (node.supports_action(Action::Focus) || (is_focused && !is_root)) && role != Role::ScrollView;
    let clickable = node.supports_action(Action::Click);
    let range =
        node.supports_action(Action::Increment) || node.supports_action(Action::Decrement);
    focusable || clickable || range || is_text_input(role)
}

fn has_ungrouped_speaking_descendant(tree: &A11yTree, children: &[NodeId]) -> bool {
    for &cid in children {
        let Some(child) = tree.entry(cid).map(|e| &e.node) else {
            continue;
        };
        let role = child.role();
        if is_grouping_role(role)
            || resets_grouping_scope(role)
            || roles::leaf_control(role)
            || is_node_actionable(tree, cid, child)
        {
            continue;
        }
        if role == Role::Label {
            if android_content_description(tree, child)
                .as_deref()
                .is_some_and(non_blank)
                || android_text(tree, child).as_deref().is_some_and(non_blank)
            {
                return true;
            }
            continue;
        }
        if role == Role::Image {
            let grand = filtered_children(tree, child);
            if grand.is_empty()
                && android_content_description(tree, child)
                    .as_deref()
                    .is_some_and(non_blank)
            {
                return true;
            }
            continue;
        }
        let grand = filtered_children(tree, child);
        if has_ungrouped_speaking_descendant(tree, &grand) {
            return true;
        }
    }
    false
}

fn has_grouping_descendant(tree: &A11yTree, children: &[NodeId]) -> bool {
    for &cid in children {
        let Some(child) = tree.entry(cid).map(|e| &e.node) else {
            continue;
        };
        let role = child.role();
        if is_grouping_role(role) {
            return true;
        }
        if resets_grouping_scope(role) || roles::leaf_control(role) {
            continue;
        }
        let grand = filtered_children(tree, child);
        if has_grouping_descendant(tree, &grand) {
            return true;
        }
    }
    false
}

fn actionable_descendant_words(tree: &A11yTree, children: &[NodeId]) -> String {
    let mut out = String::new();
    collect_actionable_words(tree, children, &mut out);
    out
}

fn collect_actionable_words(tree: &A11yTree, children: &[NodeId], out: &mut String) {
    for &cid in children {
        let Some(child) = tree.entry(cid).map(|e| &e.node) else {
            continue;
        };
        let role = child.role();
        if is_grouping_role(role) || resets_grouping_scope(role) {
            continue;
        }
        if is_node_actionable(tree, cid, child) {
            if let Some(text) = android_content_description(tree, child)
                .or_else(|| android_text(tree, child))
            {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    out.push_str(trimmed);
                }
            }
            continue;
        }
        let grand = filtered_children(tree, child);
        collect_actionable_words(tree, &grand, out);
    }
}

fn node_label<'a>(tree: &'a A11yTree, node: &'a Node) -> Option<Cow<'a, str>> {
    if let Some(label) = node.label() {
        return Some(Cow::Borrowed(label));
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
        if let Some(p) = piece {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(p);
        }
    }
    (!out.is_empty()).then_some(Cow::Owned(out))
}

fn text_runs_text(tree: &A11yTree, node: &Node) -> Option<String> {
    let mut out = String::new();
    let mut any = false;
    for &cid in node.children() {
        if let Some(child) = tree.entry(cid).map(|e| &e.node)
            && child.role() == Role::TextRun
        {
            any = true;
            if let Some(v) = child.value() {
                out.push_str(v);
            }
        }
    }
    any.then_some(out)
}

fn android_content_description<'a>(tree: &'a A11yTree, node: &'a Node) -> Option<Cow<'a, str>> {
    if node.role() == Role::Label {
        node.value()
            .map(Cow::Borrowed)
            .or_else(|| text_runs_text(tree, node).map(Cow::Owned))
    } else {
        node_label(tree, node)
    }
}

fn android_text<'a>(tree: &'a A11yTree, node: &'a Node) -> Option<Cow<'a, str>> {
    if node.role() != Role::Label
        && let Some(value) = node.value()
    {
        return Some(Cow::Borrowed(value));
    }
    text_runs_text(tree, node).map(Cow::Owned)
}

#[inline]
fn non_blank(s: &str) -> bool {
    !s.trim().is_empty()
}

#[inline]
fn mul_affine(a: Affine, b: Affine) -> Affine {
    let a = a.as_coeffs();
    let b = b.as_coeffs();
    Affine::new([
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ])
}

#[inline]
fn transform_rect_px(t: Affine, r: Rect) -> [i32; 4] {
    let c = t.as_coeffs();
    let xform = |x: f64, y: f64| (c[0] * x + c[2] * y + c[4], c[1] * x + c[3] * y + c[5]);
    let p0 = xform(r.x0, r.y0);
    let p1 = xform(r.x1, r.y0);
    let p2 = xform(r.x0, r.y1);
    let p3 = xform(r.x1, r.y1);
    let x0 = p0.0.min(p1.0).min(p2.0).min(p3.0);
    let y0 = p0.1.min(p1.1).min(p2.1).min(p3.1);
    let x1 = p0.0.max(p1.0).max(p2.0).max(p3.0);
    let y1 = p0.1.max(p1.1).max(p2.1).max(p3.1);
    [x0 as i32, y0 as i32, x1 as i32, y1 as i32]
}