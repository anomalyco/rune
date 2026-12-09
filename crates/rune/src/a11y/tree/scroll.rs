//! Scroll-only and lazy-paragraph-fill incremental AccessKit tree updates.
//! Rebuilds scroll viewports, sticky subtree nodes (plus any owned text/link/icon sub-nodes),
//! and affected long-field `lines_box_id` containers without walking regular scrolling rows.

use accesskit::{Node as AkNode, NodeId as AkId, Rect as AkRect, Role, TreeId, TreeUpdate};

use super::super::key_index::Relations;
use super::{Changes, Sent, Stamp, Walk, element_id, lines_box_id, rect, split_id};
use std::hash::{Hash, Hasher};

use crate::runtime::RuntimeCore;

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

impl RuntimeCore {
    /// A turn that only scrolled or filled waiting paragraphs: updates scroll viewports, sticky
    /// subtree nodes (plus any text/link/icon sub-nodes they own), and affected long fields'
    /// `lines_box_id` containers alone, without walking regular scrolling rows.
    pub(super) fn a11y_scrolled(&mut self, stamp: Stamp) -> Option<TreeUpdate> {
        let (scrollers, mut sticky_nodes, long_fields) = {
            let tree = self.host.a11y_mut()?;
            (
                std::mem::take(&mut tree.scrollers),
                std::mem::take(&mut tree.sticky_nodes),
                std::mem::take(&mut tree.long_fields),
            )
        };
        let rels = Relations::lazy();
        let mut changed = Vec::new();
        let (mut structure, mut moved) = (false, false);
        for &(i, w) in &scrollers {
            if i >= self.tree.nodes.len() { continue; }
            let was_sticky = w.in_sticky;
            let w = if w.scrolled || was_sticky || w.clip.is_some() { self.a11y_walk_at(i) } else { w };
            let Some(role) = self.a11y_role(i) else { continue };
            let mut node = self.a11y_node(i, role, &w, &rels);
            let nid = self.tree.nodes[i].id;
            let id = element_id(nid);
            let lbox = lines_box_id(nid);
            let has_text_kids = {
                let tree = self.host.a11y_mut()?;
                let Some(old) = tree.sent.get_mut(&id.0) else { continue };
                let has_text = was_sticky
                    && old.node.children().iter().any(|&c| split_id(c).1 != 0 && c != lbox);
                node.set_children(old.node.children().to_vec());
                if let Some(size) = old.node.size_of_set() { node.set_size_of_set(size); }
                if let Some(pos) = old.node.position_in_set() { node.set_position_in_set(pos); }
                if let Some(ls) = old.node.list_style() { node.set_list_style(ls); }
                if let Some(rows) = old.node.row_count() { node.set_row_count(rows); }
                if let Some(row) = old.node.row_index() { node.set_row_index(row); }
                if node.text_selection().is_none() && let Some(sel) = old.node.text_selection().copied() {
                    node.set_text_selection(sel);
                }
                if old.node != node {
                    moved = true;
                    changed.push((id, node.clone()));
                    old.node = node;
                }
                // Its fingerprint no longer matches what was sent: the next walk rebuilds it.
                old.print = old.print.wrapping_add(1);
                has_text
            };
            if has_text_kids {
                self.a11y_sync_sticky_text(i, id, role, &w, None, lbox, &mut changed, &mut structure, &mut moved);
            }
        }
        for &mut (i, ref mut last_origin) in &mut sticky_nodes {
            if i >= self.tree.nodes.len() { continue; }
            let w = self.a11y_walk_at(i);
            let d = self.paint.drawn[i];
            let origin = [f64::from(d[0]) + w.shift[0], f64::from(d[1]) + w.shift[1]];
            let omit = self.tree.nodes[i].a11y.more.as_deref().is_some_and(|m| m.proxy.omit_bounds);
            // Clipped by an `El::a11y_clip` viewport or omitted via `El::a11y_omit_bounds`.
            let new_bounds = (!omit).then(|| w.clip_bounds(rect(d, w.shift), w.shift)).flatten();
            let nid = self.tree.nodes[i].id;
            let id = element_id(nid);
            let lbox = lines_box_id(nid);
            let text_role = {
                let tree = self.host.a11y_mut()?;
                let Some(old) = tree.sent.get_mut(&id.0) else { continue };
                let has_text = old.node.children().iter().any(|&c| split_id(c).1 != 0 && c != lbox);
                let bounds_same = old.node.bounds() == new_bounds;
                if !has_text {
                    if !bounds_same {
                        match new_bounds { Some(b) => old.node.set_bounds(b), None => old.node.clear_bounds() }
                        old.print = old.print.wrapping_add(1);
                        changed.push((id, old.node.clone()));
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
            if let Some(role) = text_role {
                self.a11y_sync_sticky_text(i, id, role, &w, Some(new_bounds), lbox, &mut changed, &mut structure, &mut moved);
            }
            *last_origin = origin;
        }
        for &i in &long_fields {
            if i >= self.tree.nodes.len() || !self.a11y_uses_long_field(i) { continue; }
            let w = self.a11y_walk_at(i);
            let box_print = self.a11y_lines_box_print(i, &w);
            let box_id = lines_box_id(self.tree.nodes[i].id);
            let same = self.host.a11y().is_some_and(|t| t.sent.get(&box_id.0).is_some_and(|o| o.print == box_print));
            if same { continue; }
            let built = self.a11y_build_lines_box(i, &w);
            let Some(tree) = self.host.a11y_mut() else { break };
            let old_kids: Vec<AkId> = tree.sent.get(&box_id.0).map(|o| o.node.children().to_vec()).unwrap_or_default();
            let new_kids: Vec<AkId> = built.first().map(|(_, b)| b.children().to_vec()).unwrap_or_default();
            for old_kid in old_kids {
                if !new_kids.contains(&old_kid) {
                    tree.sent.remove(&old_kid.0);
                    structure = true;
                }
            }
            let pass = tree.pass;
            for (id, node) in built {
                match tree.sent.get_mut(&id.0) {
                    Some(old) => {
                        if old.node != node {
                            structure |= old.node.children() != node.children();
                            moved |= old.node.bounds() != node.bounds();
                            changed.push((id, node.clone()));
                            old.node = node;
                        }
                        old.print = box_print;
                        old.pass = pass;
                    }
                    None => {
                        structure = true;
                        tree.sent.insert(id.0, Sent { print: box_print, pass, live_sig: None, node: node.clone() });
                        changed.push((id, node));
                    }
                }
            }
        }
        let tree = self.host.a11y_mut()?;
        tree.scrollers = scrollers;
        tree.sticky_nodes = sticky_nodes;
        tree.long_fields = long_fields;
        tree.stamp = Some(stamp);
        tree.changes = Changes { structure, moved };
        let focus = self.a11y_focus_now();
        Some(TreeUpdate { nodes: changed, tree: None, tree_id: TreeId::ROOT, focus })
    }

    /// Rebuilds the non-`lines_box_id` text sub-nodes (runs, heading blocks, inline links, named
    /// icons, grid rows) of a sticky element `i` during `a11y_scrolled`, diffing them into
    /// `changed` and `tree.sent` while leaving element children and any `lines_box_id` intact.
    #[allow(clippy::too_many_arguments)]
    fn a11y_sync_sticky_text(
        &mut self,
        i: usize,
        id: AkId,
        role: Role,
        w: &Walk,
        new_bounds: Option<Option<AkRect>>,
        lbox: AkId,
        changed: &mut Vec<(AkId, AkNode)>,
        structure: &mut bool,
        moved: &mut bool,
    ) {
        let (old_sub_ids, elem_kids) = {
            let Some(tree) = self.host.a11y() else { return };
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
        let mut built = vec![(id, AkNode::new(role))];
        self.a11y_text_nodes(i, w, &mut built);
        let mut built_ids: Vec<u64> = built.iter().skip(1).map(|(sid, _)| sid.0).collect();
        built_ids.sort_unstable();
        let Some(tree) = self.host.a11y_mut() else { return };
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
                if let Some((_, existing)) = changed.iter_mut().find(|(k, _)| *k == id) {
                    *existing = old.node.clone();
                } else {
                    changed.push((id, old.node.clone()));
                }
            }
            parent_print = old.print;
        }
        let mut any_sub_changed = false;
        for old_k in old_sub_ids {
            if built_ids.binary_search(&old_k).is_err() {
                tree.sent.remove(&old_k);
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
                        changed.push((sub_id, sub_node.clone()));
                        old.node = sub_node;
                        any_sub_changed = true;
                    }
                    old.print = parent_print;
                    old.pass = pass;
                }
                None => {
                    *structure = true;
                    tree.sent.insert(sub_id.0, Sent { print: parent_print, pass, live_sig: None, node: sub_node.clone() });
                    changed.push((sub_id, sub_node));
                    any_sub_changed = true;
                }
            }
        }
        if any_sub_changed && !parent_changed && let Some(old) = tree.sent.get_mut(&id.0) {
            old.print = old.print.wrapping_add(1);
        }
    }

    fn a11y_walk_at(&self, i: usize) -> Walk {
        let mut ancs = Vec::new();
        let mut cur = self.tree.nodes[i].parent;
        while let Some(p) = cur {
            ancs.push(p);
            cur = self.tree.nodes[p].parent;
        }
        let mut w = Walk { clip_y: [0.0, self.viewport.1], ..Walk::default() };
        for p in ancs.into_iter().rev() { self.a11y_enter(p, &mut w); }
        w
    }

    pub(super) fn a11y_scroll_shift(&self, i: usize) -> Option<[f64; 2]> {
        let st = self.scroll.scrolls.get(&self.tree.nodes[i].id)?;
        Some(self.content_to_window_f64(i, [f64::from(st.drawn_x), st.drawn.y()]))
    }

    /// Steps a walk from parent `p` into one of its children: delegated actions, the vertical
    /// clip, an `El::a11y_clip` viewport, and a scroller's shift.
    pub(super) fn a11y_enter(&self, p: usize, w: &mut Walk) {
        let pn = &self.tree.nodes[p];
        if !self.allowed(p) || self.subtree_exiting(p) {
            w.delegated_a11y = false;
        } else if !pn.a11y.disabled && pn.handlers.get().is_some_and(|h| h.on_a11y_action.is_some()) {
            w.delegated_a11y = true;
        }
        let pr = self.paint.drawn[p];
        if pn.vis.clip.is_some() || pn.scroll.is_some() {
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
        if let Some([x, y]) = self.a11y_scroll_shift(p) {
            w.shift = [w.shift[0] + x, w.shift[1] + y];
            w.scrolled = true;
        }
    }
}
