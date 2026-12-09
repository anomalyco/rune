//! Scroll-only and lazy-paragraph-fill incremental accessibility tree updates.
//! Rebuilds scroll viewports, sticky subtree nodes (plus any owned text/link/icon sub-nodes),
//! and affected long-field `lines_box_id` containers without walking regular scrolling rows.

use std::hash::{Hash, Hasher};

use accesskit::{Node as AkNode, NodeId as AkId, Rect as AkRect, Role};

use super::super::key_index::Relations;
use super::super::semantic::{DeltaBuf, ProducedUpdate, SemanticRevision};
use super::super::{node, text};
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
    semantic: bool,
) -> Option<(ProducedUpdate, SemanticRevision)> {
    let (scrollers, mut sticky_nodes, long_fields, base, prev_focus) = {
        let tree = host.a11y_mut()?;
        (
            std::mem::take(&mut tree.scrollers),
            std::mem::take(&mut tree.sticky_nodes),
            std::mem::take(&mut tree.long_fields),
            tree.revision,
            tree.last_focus,
        )
    };
    let revision = host.next_semantic_revision();
    let rels = Relations::lazy();
    let mut changed = DeltaBuf::new(semantic);
    let (mut structure, mut moved) = (false, false);
    for &(i, w) in &scrollers {
        let view = host.view();
        if i >= view.nodes().len() { continue; }
        let was_sticky = w.in_sticky;
        let w = if w.scrolled || was_sticky || w.clip.is_some() { walk_at(view, i) } else { w };
        let Some(resolved_role) = node::role(view, i) else { continue };
        let mut built = node::build_node(view, i, resolved_role, &w, &rels);
        let nid = view.nodes()[i].id;
        let id = element_id(nid);
        let lbox = lines_box_id(nid);
        let has_text_kids = {
            let tree = host.a11y_mut()?;
            let Some(old) = tree.sent.get_mut(&id.0) else { continue };
            let has_text = was_sticky
                && old.node.children().iter().any(|&c| split_id(c).1 != 0 && c != lbox);
            built.set_children(old.node.children().to_vec());
            if let Some(size) = old.node.size_of_set() { built.set_size_of_set(size); }
            if let Some(pos) = old.node.position_in_set() { built.set_position_in_set(pos); }
            if let Some(ls) = old.node.list_style() { built.set_list_style(ls); }
            if let Some(rows) = old.node.row_count() { built.set_row_count(rows); }
            if let Some(row) = old.node.row_index() { built.set_row_index(row); }
            if built.text_selection().is_none() && let Some(sel) = old.node.text_selection().copied() {
                built.set_text_selection(sel);
            }
            if old.node != built {
                moved = true;
                changed.push_change(id, built.clone());
                old.node = built;
                old.revision = revision;
            }
            // Its fingerprint no longer matches what was sent: the next walk rebuilds it.
            old.print = old.print.wrapping_add(1);
            has_text
        };
        if has_text_kids {
            sync_sticky_text(host, i, id, resolved_role, &w, None, lbox, revision, &mut changed, &mut structure, &mut moved);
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
        let text_role = {
            let tree = host.a11y_mut()?;
            let Some(old) = tree.sent.get_mut(&id.0) else { continue };
            let has_text = old.node.children().iter().any(|&c| split_id(c).1 != 0 && c != lbox);
            let bounds_same = old.node.bounds() == new_bounds;
            if !has_text {
                if !bounds_same {
                    match new_bounds { Some(b) => old.node.set_bounds(b), None => old.node.clear_bounds() }
                    old.print = old.print.wrapping_add(1);
                    old.revision = revision;
                    changed.push_change(id, old.node.clone());
                    moved = true;
                }
                None
            } else if bounds_same
                && origin[0].to_bits() == last_origin[0].to_bits()
                && origin[1].to_bits() == last_origin[1].to_bits()
            {
                None
            } else {
                Some(old.node.role())
            }
        };
        if let Some(resolved_role) = text_role {
            sync_sticky_text(host, i, id, resolved_role, &w, Some(new_bounds), lbox, revision, &mut changed, &mut structure, &mut moved);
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
        let old_kids: Vec<AkId> = tree.sent.get(&box_id.0).map(|o| o.node.children().to_vec()).unwrap_or_default();
        let new_kids: Vec<AkId> = built.first().map(|(_, b)| b.children().to_vec()).unwrap_or_default();
        for old_kid in old_kids {
            if !new_kids.contains(&old_kid) {
                tree.sent.remove(&old_kid.0);
                changed.push_remove(old_kid);
                structure = true;
            }
        }
        let pass = tree.pass;
        for (id, built_node) in built {
            match tree.sent.get_mut(&id.0) {
                Some(old) => {
                    if old.node != built_node {
                        structure |= old.node.children() != built_node.children();
                        moved |= old.node.bounds() != built_node.bounds();
                        changed.push_change(id, built_node.clone());
                        old.node = built_node;
                        old.revision = revision;
                    }
                    old.print = box_print;
                    old.pass = pass;
                }
                None => {
                    structure = true;
                    tree.sent.insert(id.0, Sent { print: box_print, pass, revision, live_sig: None, node: built_node.clone() });
                    changed.push_insert(id, built_node);
                }
            }
        }
    }
    let changes = Changes { structure, moved };
    let focus = focus_now(host.view());
    if prev_focus != Some(focus) {
        changed.push_focus(focus);
    }
    let tree = host.a11y_mut()?;
    tree.scrollers = scrollers;
    tree.sticky_nodes = sticky_nodes;
    tree.long_fields = long_fields;
    tree.stamp = Some(stamp);
    tree.changes = changes;
    tree.revision = revision;
    tree.last_focus = Some(focus);
    Some((changed.finish(revision, None, base, focus, changes), revision))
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
    new_bounds: Option<Option<AkRect>>,
    lbox: AkId,
    revision: SemanticRevision,
    changed: &mut DeltaBuf,
    structure: &mut bool,
    moved: &mut bool,
) {
    let (old_sub_ids, elem_kids) = {
        let Some(tree) = host.a11y() else { return };
        let Some(old) = tree.sent.get(&id.0) else { return };
        let elem_kids: Vec<AkId> = old.node.children().iter().copied().filter(|&c| split_id(c).1 == 0).collect();
        let mut stack: Vec<u64> = old.node.children().iter()
            .map(|c| c.0)
            .filter(|&k| split_id(AkId(k)).1 != 0 && k != lbox.0)
            .collect();
        let mut old_sub_ids = Vec::new();
        while let Some(k) = stack.pop() {
            old_sub_ids.push(k);
            if let Some(sub) = tree.sent.get(&k) {
                stack.extend(
                    sub.node.children().iter()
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
    let Some(tree) = host.a11y_mut() else { return };
    let pass = tree.pass;
    let mut parent_changed = false;
    let mut parent_print = 0u64;
    if let Some(old) = tree.sent.get_mut(&id.0) {
        if let Some(bounds) = new_bounds && old.node.bounds() != bounds {
            match bounds { Some(b) => old.node.set_bounds(b), None => old.node.clear_bounds() }
            *moved = true;
            parent_changed = true;
        }
        let mut new_kids = built[0].1.children().to_vec();
        new_kids.extend(elem_kids);
        if old.node.children() != new_kids.as_slice() {
            old.node.set_children(new_kids);
            *structure = true;
            parent_changed = true;
        }
        if let Some(sel) = built[0].1.text_selection() && old.node.text_selection() != Some(sel) {
            old.node.set_text_selection(*sel);
            parent_changed = true;
        }
        if parent_changed {
            old.print = old.print.wrapping_add(1);
            old.revision = revision;
            changed.upsert_change(id, old.node.clone());
        }
        parent_print = old.print;
    }
    let mut any_sub_changed = false;
    for old_k in old_sub_ids {
        if built_ids.binary_search(&old_k).is_err() {
            tree.sent.remove(&old_k);
            changed.push_remove(AkId(old_k));
            *structure = true;
            any_sub_changed = true;
        }
    }
    for (sub_id, sub_node) in built.into_iter().skip(1) {
        match tree.sent.get_mut(&sub_id.0) {
            Some(old) => {
                if old.node != sub_node {
                    *structure |= old.node.children() != sub_node.children();
                    *moved |= old.node.bounds() != sub_node.bounds() || old.node.transform() != sub_node.transform();
                    changed.push_change(sub_id, sub_node.clone());
                    old.node = sub_node;
                    old.revision = revision;
                    any_sub_changed = true;
                }
                old.print = parent_print;
                old.pass = pass;
            }
            None => {
                *structure = true;
                tree.sent.insert(sub_id.0, Sent { print: parent_print, pass, revision, live_sig: None, node: sub_node.clone() });
                changed.push_insert(sub_id, sub_node);
                any_sub_changed = true;
            }
        }
    }
    if any_sub_changed && !parent_changed && let Some(old) = tree.sent.get_mut(&id.0) {
        old.print = old.print.wrapping_add(1);
    }
}

fn walk_at(view: SemanticView<'_>, i: usize) -> Walk {
    let nodes = view.nodes();
    let mut ancs = Vec::new();
    let mut cur = nodes[i].parent;
    while let Some(p) = cur {
        ancs.push(p);
        cur = nodes[p].parent;
    }
    let mut w = Walk { clip_y: [0.0, view.viewport().1], ..Walk::default() };
    for p in ancs.into_iter().rev() { enter(view, p, &mut w); }
    w
}

pub(super) fn scroll_shift(view: SemanticView<'_>, i: usize) -> Option<[f64; 2]> {
    let st = view.scroll_state(view.nodes()[i].id)?;
    Some(view.content_to_window_f64(i, [f64::from(st.drawn_x), st.drawn.y()]))
}

/// Steps a walk from parent `p` into one of its children: delegated actions, the vertical
/// clip, an `El::a11y_clip` viewport, and a scroller's shift.
pub(super) fn enter(view: SemanticView<'_>, p: usize, w: &mut Walk) {
    let pn = &view.nodes()[p];
    if !view.allowed(p) || view.subtree_exiting(p) {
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
    if let Some([x, y]) = scroll_shift(view, p) {
        w.shift = [w.shift[0] + x, w.shift[1] + y];
        w.scrolled = true;
    }
}
