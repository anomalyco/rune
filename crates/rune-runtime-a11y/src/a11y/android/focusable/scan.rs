//! Zero-allocation filtered-child, grouping, text, and transform helpers for Android indexing.

use std::borrow::Cow;

use rune_a11y::{A11yTree, Action, Affine, Node, NodeId, Rect, Role};

use super::{is_grouping_role, is_text_input, resets_grouping_scope};
use crate::a11y::roles;

#[inline]
pub(super) fn is_collection_or_row(role: Role) -> bool {
    roles::table_container(role)
        || matches!(
            role,
            Role::Row
                | Role::List
                | Role::ListBox
                | Role::DescriptionList
                | Role::Feed
                | Role::Menu
                | Role::MenuBar
                | Role::RadioGroup
                | Role::TabList
                | Role::Tree
                | Role::Group
                | Role::Log
                | Role::Region
                | Role::ScrollView
        )
}

#[inline]
pub(super) fn is_collection_passthrough(role: Role) -> bool {
    matches!(
        role,
        Role::GenericContainer | Role::TextRun | Role::RowGroup | Role::Group | Role::Row
    )
}

#[inline]
pub(super) fn fill_filtered_children(tree: &A11yTree, node: &Node, out: &mut Vec<NodeId>) {
    out.clear();
    for &child in node.children() {
        collect_filtered(tree, child, out);
    }
}

fn collect_filtered(tree: &A11yTree, id: NodeId, out: &mut Vec<NodeId>) {
    let Some(node) = tree.entry(id).map(|e| &e.node) else {
        return;
    };
    if tree.focus_id() != id && node.is_hidden() {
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

fn has_any_filtered_child(tree: &A11yTree, children: &[NodeId]) -> bool {
    for &cid in children {
        let Some(node) = tree.entry(cid).map(|e| &e.node) else {
            continue;
        };
        if tree.focus_id() != cid && node.is_hidden() {
            continue;
        }
        if matches!(node.role(), Role::GenericContainer | Role::TextRun) {
            if has_any_filtered_child(tree, node.children()) {
                return true;
            }
            continue;
        }
        return true;
    }
    false
}

#[inline]
pub(super) fn is_actionable_without_focus(node: &Node) -> bool {
    let role = node.role();
    let focusable = node.supports_action(Action::Focus) && role != Role::ScrollView;
    focusable
        || node.supports_action(Action::Click)
        || node.supports_action(Action::Increment)
        || node.supports_action(Action::Decrement)
        || is_text_input(role)
}

fn is_node_actionable(tree: &A11yTree, id: NodeId, node: &Node) -> bool {
    if is_actionable_without_focus(node) {
        return true;
    }
    tree.focus_id() == id && tree.root_id() != id && node.role() != Role::ScrollView
}

pub(super) fn has_ungrouped_speaking_descendant(tree: &A11yTree, children: &[NodeId]) -> bool {
    for &cid in children {
        let Some(child) = tree.entry(cid).map(|e| &e.node) else {
            continue;
        };
        if tree.focus_id() != cid && child.is_hidden() {
            continue;
        }
        let role = child.role();
        if matches!(role, Role::GenericContainer | Role::TextRun) {
            if has_ungrouped_speaking_descendant(tree, child.children()) {
                return true;
            }
            continue;
        }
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
            if !has_any_filtered_child(tree, child.children())
                && android_content_description(tree, child)
                    .as_deref()
                    .is_some_and(non_blank)
            {
                return true;
            }
            continue;
        }
        if has_ungrouped_speaking_descendant(tree, child.children()) {
            return true;
        }
    }
    false
}

pub(super) fn has_grouping_descendant(tree: &A11yTree, children: &[NodeId]) -> bool {
    for &cid in children {
        let Some(child) = tree.entry(cid).map(|e| &e.node) else {
            continue;
        };
        if tree.focus_id() != cid && child.is_hidden() {
            continue;
        }
        let role = child.role();
        if matches!(role, Role::GenericContainer | Role::TextRun) {
            if has_grouping_descendant(tree, child.children()) {
                return true;
            }
            continue;
        }
        if is_grouping_role(role) {
            return true;
        }
        if resets_grouping_scope(role) || roles::leaf_control(role) {
            continue;
        }
        if has_grouping_descendant(tree, child.children()) {
            return true;
        }
    }
    false
}

pub(super) fn actionable_descendant_words(tree: &A11yTree, children: &[NodeId]) -> String {
    let mut out = String::new();
    collect_actionable_words(tree, children, &mut out);
    out
}

fn collect_actionable_words(tree: &A11yTree, children: &[NodeId], out: &mut String) {
    for &cid in children {
        let Some(child) = tree.entry(cid).map(|e| &e.node) else {
            continue;
        };
        if tree.focus_id() != cid && child.is_hidden() {
            continue;
        }
        let role = child.role();
        if matches!(role, Role::GenericContainer | Role::TextRun) {
            collect_actionable_words(tree, child.children(), out);
            continue;
        }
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
        collect_actionable_words(tree, child.children(), out);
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
        if let Some(p) = piece.filter(|s| !s.is_empty()) {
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

pub(super) fn android_content_description<'a>(tree: &'a A11yTree, node: &'a Node) -> Option<Cow<'a, str>> {
    if node.role() == Role::Label {
        node.value()
            .map(Cow::Borrowed)
            .or_else(|| text_runs_text(tree, node).map(Cow::Owned))
    } else {
        node_label(tree, node)
    }
}

pub(super) fn android_text<'a>(tree: &'a A11yTree, node: &'a Node) -> Option<Cow<'a, str>> {
    if node.role() != Role::Label
        && let Some(value) = node.value()
    {
        return Some(Cow::Borrowed(value));
    }
    text_runs_text(tree, node).map(Cow::Owned)
}

#[inline]
pub(super) fn non_blank(s: &str) -> bool {
    !s.trim().is_empty()
}

#[inline]
pub(super) fn mul_affine(a: Affine, b: Affine) -> Affine {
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
pub(super) fn transform_rect_px(t: Affine, r: Rect) -> [i32; 4] {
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
