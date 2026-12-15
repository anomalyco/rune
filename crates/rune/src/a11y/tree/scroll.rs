//! Scroll-only and lazy-paragraph-fill incremental AccessKit tree updates.
//! Rebuilds scroll viewports, sticky subtree nodes (plus any owned text/link/icon sub-nodes),
//! and affected long-field `lines_box_id` containers without walking regular scrolling rows.

use std::hash::{Hash, Hasher};

use rune_a11y::{Node as AkNode, NodeId as AkId, Rect as AkRect, Role, TreeId, TreeUpdate, UpdateKind};

use super::super::key_index::Relations;
use super::super::semantic::SemanticRevision;
use super::super::{node, text};
use super::sent;
use super::{Changes, Sent, Stamp, Walk, element_id, focus_now, lines_box_id, rect, split_id};
use crate::runtime::semantic::{SemanticHost, SemanticView};

impl Walk {
    /// Active `El::a11y_clip` viewport in the node's content space.
    /// `None` when unclipped, `Some(None)` when nested viewports are disjoint.
    fn content_clip(&self, shift: [f64; 2]) -> Option<Option<AkRect>> {
        let r = self.clip?;
        if r.x0 > r.x1 || r.y0 > r.y1 {
            return Some(None);
        }
        Some(Some(rect([r.x0 as f32, r.y0 as f32, r.width() as f32, r.height() as f32], shift)))
    }

    pub(in crate::a11y) fn clip_bounds(&self, bounds: AkRect, shift: [f64; 2]) -> Option<AkRect> {
        let Some(clip) = self.content_clip(shift) else { return Some(bounds) };
        let clip = clip?;
        let clipped = bounds.intersect(clip);
        // The intersection of disjoint boxes can also collapse onto the node's origin.
        (!clipped.is_empty() || (clipped == bounds && clip.contains(bounds.origin()))).then_some(clipped)
    }

    pub(in crate::a11y) fn hash_clip(&self, h: &mut impl Hasher) {
        self.content_clip(self.shift)
            .map(|opt| opt.map(|r| [r.x0, r.y0, r.x1, r.y1].map(f64::to_bits)))
            .hash(h);
    }
}

/// A turn that only scrolled or filled waiting paragraphs: updates scroll viewports, sticky
/// subtree nodes (plus any text/link/icon sub-nodes they own), and affected long fields'
/// `lines_box_id` containers alone, without walking regular scrolling rows.
pub(super) fn scrolled(
    host: &mut SemanticHost<'_>,
    stamp: Stamp,
) -> Option<(TreeUpdate, SemanticRevision)> {
    let (scrollers, mut sticky_nodes, long_fields, scroll_rels) = {
        let tree = host.a11y_mut()?;
        (
            std::mem::take(&mut tree.scrollers),
            std::mem::take(&mut tree.sticky_nodes),
            std::mem::take(&mut tree.long_fields),
            std::mem::take(&mut tree.scroll_rels),
        )
    };
    let rels = Relations::precomputed(&scroll_rels);
    let mut changed = Vec::new();
    let (mut structure, mut moved) = (false, false);
    for &(i, w) in &scrollers {
        let view = host.view();
        if i >= view.nodes().len() { continue; }
        let was_sticky = w.in_sticky;
        let is_own_sticky = view.has_anchor(i) || (view.has_sticky() && view.has_sticky_at(i));
        let w = if w.scrolled || was_sticky || is_own_sticky || w.in_transform || w.clip.is_some() {
            walk_at(view, i)
        } else {
            w
        };
        let Some(resolved_role) = node::role(view, i) else { continue };
        let mut built = node::build_node(view, i, resolved_role, &w, &rels);
        let nid = view.nodes()[i].id;
        let id = element_id(nid);
        let lbox = lines_box_id(nid);
        let has_text_kids = {
            let tree = host.a11y_mut()?;
            let Some(old) = tree.sent.get_mut(&id.0) else { continue };
            let has_text = was_sticky
                && old.children().iter().any(|&c| split_id(c).1 != 0 && c != lbox);
            old.apply_scroll_extras(&mut built);
            let new_hash = sent::hash_node(&built);
            let next_print = old.print.wrapping_add(1);
            if !old.matches_hash(new_hash) {
                moved = true;
                let old_pass = old.pass;
                let before = old.heap_bytes();
                old.update_from_node_hashed(next_print, old_pass, &built, new_hash);
                let after = old.heap_bytes();
                tree.sent_heap_bytes = tree.sent_heap_bytes - before + after;
                changed.push((id, built));
            } else {
                // Its fingerprint no longer matches what was sent: the next walk rebuilds it.
                old.print = next_print;
            }
            has_text
        };
        if has_text_kids {
            sync_sticky_text(host, i, id, resolved_role, &w, &rels, None, lbox, &mut changed, &mut structure, &mut moved);
        }
    }
    for &mut (i, ref mut last_origin) in &mut sticky_nodes {
        let view = host.view();
        if i >= view.nodes().len() { continue; }
        let w = walk_at(view, i);
        let d = view.drawn()[i];
        let origin = [f64::from(d[0]) + w.shift[0], f64::from(d[1]) + w.shift[1]];
        let omit = view.nodes()[i].a11y.more.as_deref().is_some_and(|m| m.proxy.omit_bounds);
        // Clipped by an `El::a11y_clip` viewport or omitted via `El::a11y_omit_bounds`.
        let new_bounds = (!omit).then(|| w.clip_bounds(rect(d, w.shift), w.shift)).flatten();
        let nid = view.nodes()[i].id;
        let id = element_id(nid);
        let lbox = lines_box_id(nid);
        enum StickyAction {
            None,
            RebuildBounds(Role),
            SyncText(Role),
        }
        let action = {
            let tree = host.a11y()?;
            let Some(old) = tree.sent.get(&id.0) else { continue };
            let has_text = old.children().iter().any(|&c| split_id(c).1 != 0 && c != lbox);
            let bounds_same = old.bounds() == new_bounds;
            if !has_text {
                if !bounds_same { StickyAction::RebuildBounds(old.role()) } else { StickyAction::None }
            } else if bounds_same
                && origin[0].to_bits() == last_origin[0].to_bits()
                && origin[1].to_bits() == last_origin[1].to_bits()
            {
                StickyAction::None
            } else {
                StickyAction::SyncText(old.role())
            }
        };
        match action {
            StickyAction::None => {}
            StickyAction::RebuildBounds(resolved_role) => {
                let mut built = node::build_node(host.view(), i, resolved_role, &w, &rels);
                match new_bounds { Some(b) => built.set_bounds(b), None => built.clear_bounds() }
                let tree = host.a11y_mut()?;
                if let Some(old) = tree.sent.get_mut(&id.0) {
                    old.apply_scroll_extras(&mut built);
                    let next_print = old.print.wrapping_add(1);
                    let old_pass = old.pass;
                    let before = old.heap_bytes();
                    old.update_from_node(next_print, old_pass, &built);
                    let after = old.heap_bytes();
                    tree.sent_heap_bytes = tree.sent_heap_bytes - before + after;
                    changed.push((id, built));
                    moved = true;
                }
            }
            StickyAction::SyncText(resolved_role) => {
                sync_sticky_text(host, i, id, resolved_role, &w, &rels, Some(new_bounds), lbox, &mut changed, &mut structure, &mut moved);
            }
        }
        *last_origin = origin;
    }
    for &i in &long_fields {
        let view = host.view();
        if i >= view.nodes().len() || !text::uses_long_field(view, i) { continue; }
        let w = walk_at(view, i);
        let box_print = text::lines_box_print(view, i, &w);
        let box_id = lines_box_id(view.nodes()[i].id);
        let same = view.a11y().is_some_and(|t| t.sent.get(&box_id.0).is_some_and(|o| o.print == box_print));
        if same { continue; }
        let built = text::build_lines_box(view, i, &w);
        let Some(tree) = host.a11y_mut() else { break };
        let old_kids: Vec<AkId> = tree.sent.get(&box_id.0).map(|o| o.children().to_vec()).unwrap_or_default();
        // Borrows the new children in place (no `to_vec`); `built` is moved only after this loop.
        let new_kids: &[AkId] = built.first().map_or(&[][..], |(_, b)| b.children());
        for old_kid in old_kids {
            if !new_kids.contains(&old_kid) {
                tree.sent_remove(old_kid.0);
                structure = true;
            }
        }
        let pass = tree.pass;
        for (id, built_node) in built {
            let built_hash = sent::hash_node(&built_node);
            match tree.sent.get_mut(&id.0) {
                Some(old) => {
                    if !old.matches_hash(built_hash) {
                        structure |= old.children() != built_node.children();
                        moved |= old.bounds() != built_node.bounds();
                        let before = old.heap_bytes();
                        old.update_from_node_hashed(box_print, pass, &built_node, built_hash);
                        let after = old.heap_bytes();
                        tree.sent_heap_bytes = tree.sent_heap_bytes - before + after;
                        changed.push((id, built_node));
                    } else {
                        old.print = box_print;
                        old.pass = pass;
                    }
                }
                None => {
                    structure = true;
                    tree.sent_insert(id.0, Sent::from_node_hashed(box_print, pass, None, &built_node, built_hash));
                    changed.push((id, built_node));
                }
            }
        }
    }
    #[cfg(test)]
    let built_key_index = rels.is_built();
    let revision = host.next_semantic_revision();
    let (focus, drawn_gen) = {
        let view = host.view();
        (focus_now(view), view.drawn_gen())
    };
    let tree = host.a11y_mut()?;
    tree.scrollers = scrollers;
    tree.sticky_nodes = sticky_nodes;
    tree.long_fields = long_fields;
    tree.scroll_rels = scroll_rels;
    #[cfg(test)]
    { tree.last_scroll_built_key_index = built_key_index; }
    tree.stamp = Some(stamp);
    tree.drawn_gen = drawn_gen;
    tree.changes = Changes { structure, moved };
    tree.revision = revision;
    Some((TreeUpdate { nodes: changed, tree: None, tree_id: TreeId::ROOT, focus, kind: UpdateKind::ScrolledOnly }, revision))
}

/// Rebuilds the non-`lines_box_id` text sub-nodes (runs, heading blocks, inline links, named
/// icons, grid rows) of a sticky element `i` during [`scrolled`], diffing them into
/// `changed` and `tree.sent` while leaving element children and any `lines_box_id` intact.
#[allow(clippy::too_many_arguments)]
fn sync_sticky_text(
    host: &mut SemanticHost<'_>,
    i: usize,
    id: AkId,
    resolved_role: Role,
    w: &Walk,
    rels: &Relations<'_>,
    new_bounds: Option<Option<AkRect>>,
    lbox: AkId,
    changed: &mut Vec<(AkId, AkNode)>,
    structure: &mut bool,
    moved: &mut bool,
) {
    let (old_sub_ids, elem_kids) = {
        let Some(tree) = host.a11y() else { return };
        let Some(old) = tree.sent.get(&id.0) else { return };
        let elem_kids: Vec<AkId> = old.children().iter().copied().filter(|&c| split_id(c).1 == 0).collect();
        let mut stack: Vec<u64> = old.children().iter()
            .map(|c| c.0)
            .filter(|&k| split_id(AkId(k)).1 != 0 && k != lbox.0)
            .collect();
        let mut old_sub_ids = Vec::new();
        while let Some(k) = stack.pop() {
            old_sub_ids.push(k);
            if let Some(sub) = tree.sent.get(&k) {
                stack.extend(
                    sub.children().iter()
                        .map(|c| c.0)
                        .filter(|&c| split_id(AkId(c)).1 != 0 && c != lbox.0),
                );
            }
        }
        (old_sub_ids, elem_kids)
    };
    let mut built = vec![(id, AkNode::new(resolved_role))];
    text::text_nodes(host.view(), i, w, &mut built);
    let mut built_ids: Vec<u64> = built.iter().skip(1).map(|(sid, _)| sid.0).collect();
    built_ids.sort_unstable();

    let first_kids = built[0].1.children();
    let mut new_kids = Vec::with_capacity(first_kids.len() + elem_kids.len());
    new_kids.extend_from_slice(first_kids);
    new_kids.extend(elem_kids);
    let new_sel = built[0].1.text_selection().copied();
    let (parent_changed, bounds_changed, kids_changed, sel_changed) = {
        let Some(tree) = host.a11y() else { return };
        let Some(old) = tree.sent.get(&id.0) else { return };
        let bc = new_bounds.is_some_and(|bounds| old.bounds() != bounds);
        let kc = old.children() != new_kids.as_slice();
        let sc = new_sel.is_some_and(|sel| old.text_selection() != Some(&sel));
        (bc || kc || sc, bc, kc, sc)
    };
    let rebuilt_parent = parent_changed.then(|| {
        let mut parent = node::build_node(host.view(), i, resolved_role, w, rels);
        if let Some(bounds) = new_bounds {
            match bounds { Some(b) => parent.set_bounds(b), None => parent.clear_bounds() }
        }
        parent
    });

    let Some(tree) = host.a11y_mut() else { return };
    let pass = tree.pass;
    let mut parent_print = 0u64;
    if let Some(old) = tree.sent.get_mut(&id.0) {
        if bounds_changed { *moved = true; }
        if kids_changed { *structure = true; }
        if let Some(mut parent) = rebuilt_parent {
            old.apply_scroll_attrs(&mut parent);
            parent.set_children(new_kids);
            if sel_changed && let Some(sel) = new_sel {
                parent.set_text_selection(sel);
            }
            let next_print = old.print.wrapping_add(1);
            let old_pass = old.pass;
            let before = old.heap_bytes();
            old.update_from_node(next_print, old_pass, &parent);
            let after = old.heap_bytes();
            tree.sent_heap_bytes = tree.sent_heap_bytes - before + after;
            if let Some((_, existing)) = changed.iter_mut().find(|(k, _)| *k == id) {
                *existing = parent;
            } else {
                changed.push((id, parent));
            }
        }
        parent_print = old.print;
    }
    let mut any_sub_changed = false;
    for old_k in old_sub_ids {
        if built_ids.binary_search(&old_k).is_err() {
            tree.sent_remove(old_k);
            *structure = true;
            any_sub_changed = true;
        }
    }
    for (sub_id, sub_node) in built.into_iter().skip(1) {
        let sub_hash = sent::hash_node(&sub_node);
        match tree.sent.get_mut(&sub_id.0) {
            Some(old) => {
                if !old.matches_hash(sub_hash) {
                    *structure |= old.children() != sub_node.children();
                    *moved |= old.bounds() != sub_node.bounds() || old.transform() != sub_node.transform();
                    let before = old.heap_bytes();
                    old.update_from_node_hashed(parent_print, pass, &sub_node, sub_hash);
                    let after = old.heap_bytes();
                    tree.sent_heap_bytes = tree.sent_heap_bytes - before + after;
                    changed.push((sub_id, sub_node));
                    any_sub_changed = true;
                } else {
                    old.print = parent_print;
                    old.pass = pass;
                }
            }
            None => {
                *structure = true;
                tree.sent_insert(sub_id.0, Sent::from_node_hashed(parent_print, pass, None, &sub_node, sub_hash));
                changed.push((sub_id, sub_node));
                any_sub_changed = true;
            }
        }
    }
    if any_sub_changed || parent_changed {
        tree.sub_prints.remove(&id.0);
    }
    if any_sub_changed && !parent_changed && let Some(old) = tree.sent.get_mut(&id.0) {
        old.print = old.print.wrapping_add(1);
    }
}

/// Container roles eligible to establish a local AccessKit coordinate frame via
/// `Affine::translate((origin_x, origin_y))`.
#[inline]
pub(super) const fn is_transform_container_role(role: Role) -> bool {
    matches!(
        role,
        Role::Group
            | Role::GenericContainer
            | Role::ScrollView
            | Role::Main
            | Role::Region
            | Role::Navigation
            | Role::Complementary
            | Role::Article
            | Role::Section
            | Role::Dialog
            | Role::AlertDialog
            | Role::List
            | Role::ListBox
            | Role::ListItem
            | Role::Tree
            | Role::TreeItem
            | Role::Row
            | Role::RowGroup
            | Role::Cell
            | Role::GridCell
            | Role::Blockquote
            | Role::Note
            | Role::Comment
            | Role::Details
            | Role::Figure
            | Role::Paragraph
            | Role::Header
            | Role::Footer
            | Role::SectionHeader
            | Role::SectionFooter
            | Role::TabList
            | Role::TabPanel
            | Role::Menu
            | Role::MenuBar
            | Role::RadioGroup
            | Role::Table
            | Role::Grid
            | Role::TreeGrid
            | Role::Log
            | Role::Feed
            | Role::Toolbar
            | Role::Form
            | Role::Search
            | Role::Banner
            | Role::ContentInfo
    )
}

/// Whether emitted node `i` establishes a container-local coordinate origin via
/// `Affine::translate((origin_x, origin_y))`, keeping descendant `WalkCache` geometry hashes,
/// bounds, and `Role::TextRun` rects invariant across rigid translations.
#[inline]
pub(in crate::a11y) fn is_transform_container(
    view: SemanticView<'_>,
    i: usize,
    resolved_role: Role,
    w: &Walk,
) -> bool {
    if w.gone
        || w.modal_gone
        || w.in_sticky
        || w.in_leaf_control
        || w.clip.is_some()
        || view.has_anchor(i)
        || (view.has_sticky() && view.has_sticky_at(i))
    {
        return false;
    }
    if !is_transform_container_role(resolved_role) {
        return false;
    }
    let nodes = view.nodes();
    let n = &nodes[i];
    if n.is_secure()
        || n.text_spec().is_some()
        || n.input.is_some()
        || n.vis.grid.is_some()
        || n.a11y.more.as_deref().is_some_and(|m| {
            m.proxy.clip || m.proxy.scroll_y.is_some() || m.proxy.omit_bounds
        })
    {
        return false;
    }
    nodes.get(i + 1).is_some_and(|c| c.parent() == Some(i))
}

fn walk_at(view: SemanticView<'_>, i: usize) -> Walk {
    let nodes = view.nodes();
    let mut ancs = Vec::new();
    let mut cur = nodes[i].parent();
    while let Some(p) = cur {
        ancs.push(p);
        cur = nodes[p].parent();
    }
    let has_sticky = view.has_sticky();
    let mut w = Walk { clip_y: [0.0, view.viewport().1], ..Walk::default() };
    for p in ancs.into_iter().rev() {
        w.in_sticky = w.in_sticky || view.has_anchor(p) || (has_sticky && view.has_sticky_at(p));
        let p_role = (!w.in_leaf_control).then(|| node::role(view, p)).flatten();
        enter(view, p, p_role, &mut w);
        if p_role.is_some_and(super::super::roles::leaf_control) {
            w.in_leaf_control = true;
        }
    }
    w.in_sticky = w.in_sticky || view.has_anchor(i) || (has_sticky && view.has_sticky_at(i));
    w
}

pub(super) fn scroll_shift(view: SemanticView<'_>, i: usize) -> Option<[f64; 2]> {
    let n = &view.nodes()[i];
    n.scroll.as_ref()?;
    let st = view.scroll_state(n.id)?;
    Some(view.content_to_window_f64(i, [f64::from(st.drawn_x), st.drawn.y()]))
}

/// Steps a walk from parent `p` into one of its children: delegated actions, the vertical
/// clip, an `El::a11y_clip` viewport, a transform-origin container's local frame, and a
/// scroller's shift.
pub(super) fn enter(view: SemanticView<'_>, p: usize, p_role: Option<Role>, w: &mut Walk) {
    let p_subtree_exiting = view.has_exiting() && view.subtree_exiting(p);
    enter_with_exiting(view, p, p_role, p_subtree_exiting, w);
}

pub(super) fn enter_with_exiting(
    view: SemanticView<'_>,
    p: usize,
    p_role: Option<Role>,
    p_subtree_exiting: bool,
    w: &mut Walk,
) {
    let pn = &view.nodes()[p];
    let is_tf = p_role.is_some_and(|r| is_transform_container(view, p, r, w));
    if !view.allowed(p) || p_subtree_exiting {
        w.delegated_a11y = false;
    } else if !pn.a11y.disabled && pn.handlers.get().is_some_and(|h| h.on_a11y_action.is_some()) {
        w.delegated_a11y = true;
    }
    let pr = view.drawn()[p];
    if pn.clips_y() {
        w.clip_y = [w.clip_y[0].max(pr[1]), w.clip_y[1].min(pr[1] + pr[3].max(0.0))];
    }
    if pn.a11y.more.as_deref().is_some_and(|m| m.proxy.clip) {
        let [x, y, width, height] = pr.map(f64::from);
        let vp = AkRect::from_origin_size((x, y), (width.max(0.0), height.max(0.0)));
        w.clip = Some(w.clip.map_or(vp, |r| AkRect {
            x0: r.x0.max(vp.x0),
            y0: r.y0.max(vp.y0),
            x1: r.x1.min(vp.x1),
            y1: r.y1.min(vp.y1),
        }));
    }
    if is_tf {
        w.shift = [-f64::from(pr[0]), -f64::from(pr[1])];
        w.in_transform = true;
    }
    if let Some([x, y]) = scroll_shift(view, p) {
        w.shift = [w.shift[0] + x, w.shift[1] + y];
        w.scrolled = true;
    }
}
