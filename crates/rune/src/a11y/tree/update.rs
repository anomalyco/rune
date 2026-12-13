//! Incremental AccessKit updates: the scrolled-only, focus-only and full-walk paths that turn
//! a turn's changes into one [`TreeUpdate`] and its [`SemanticRevision`].

use accesskit::{NodeId as AkId, TreeId, TreeUpdate};

use super::super::key_index::Relations;
use super::super::semantic::SemanticRevision;
use super::super::{node, text};
use super::sent::Sent;
use super::stamp::{self, Stamp};
use super::{
    Changes, cache, focus_now, lines_box_id, link_id, mix, scroll, split_id, tree_info, view_changed, walk,
};
#[cfg(test)]
use super::{CHECK_SENT, accessibility_tree};
use crate::runtime::semantic::SemanticHost;
#[cfg(test)]
use crate::runtime::semantic::SemanticView;

/// Builds the incremental or full AccessKit [`TreeUpdate`] and returns it paired with the
/// monotonic [`SemanticRevision`] assigned to this emission, or `None` on an unchanged turn
/// (zero heap allocations).
pub(in crate::a11y) fn update_with_revision(
    host: &mut SemanticHost<'_>,
) -> Option<(TreeUpdate, SemanticRevision)> {
    {
        let view = host.view();
        let nodes = view.nodes();
        if view.a11y().is_none() || view_changed(view) || view.drawn().len() != nodes.len() || nodes.is_empty() {
            return None;
        }
    }
    if !host.a11y().is_some_and(|t| t.held) {
        host.announcement_mut().advance_if_delivered();
    }
    let stamp = stamp::compute(host);
    let mut animating_only_unchanged = false;
    let (scrolled_only, focus_only) = {
        let view = host.view();
        let tree = view.a11y()?;
        if !tree.full && !tree.held {
            if tree.stamp.as_ref() == Some(&stamp) {
                return None;
            }
            if tree
                .stamp
                .as_ref()
                .is_some_and(|s| s.matches_ignoring_animating(&stamp))
                && tree.drawn_sig == stamp::drawn_geometry_sig(view)
            {
                animating_only_unchanged = true;
            }
        }
        if animating_only_unchanged {
            (false, false)
        } else {
            // Only scrolled or lazily shaped waiting paragraphs: regular rows keep their bounds in
            // their viewport's content space, so only scroll viewports, sticky subtrees, and long
            // fields' drawn-line containers update, with zero work proportional to tree size.
            let scrolled_only = !tree.full && !tree.held
                && tree.stamp.as_ref().is_some_and(|s| Stamp { scrolls: stamp.scrolls, text_fills: stamp.text_fills, ..s.clone() } == stamp);
            // Pure focus move when no watched input, descendant-targeted truncation tooltip, live
            // geometry binding, or queued announcement changed: return the new focus id and skip
            // the full walk.
            let focus_only = !scrolled_only
                && !tree.full
                && !tree.held
                && !stamp.animating
                && tree.cache.matches_nodes_gen(view.nodes_gen())
                && !view.announcement().has_queued()
                && tree.stamp.as_ref().is_some_and(|s| !s.animating && Stamp { focus: stamp.focus, ..s.clone() } == stamp)
                && view.link_focus().is_none_or(|k| {
                    view.focused_index().is_some_and(|i| tree.sent.contains_key(&link_id(view.nodes()[i].id, k).0))
                })
                && tree.cache.allows_focus_only(view);
            (scrolled_only, focus_only)
        }
    };
    if animating_only_unchanged {
        if let Some(tree) = host.a11y_mut() {
            tree.stamp = Some(stamp);
        }
        return None;
    }
    let result = if scrolled_only {
        #[cfg(test)]
        if let Some(tree) = host.a11y_mut() { tree.last_stats = cache::A11yWalkStats::default(); }
        scroll::scrolled(host, stamp)?
    } else if focus_only {
        let (focus, focused_idx) = {
            let view = host.view();
            (focus_now(view), view.focused_index())
        };
        let revision = host.next_semantic_revision();
        let tree = host.a11y_mut()?;
        tree.cache.note_focus_only(focused_idx);
        tree.stamp = Some(stamp);
        tree.changes = Changes::default();
        tree.revision = revision;
        #[cfg(test)]
        { tree.last_stats = cache::A11yWalkStats { focus_only: true, ..Default::default() }; }
        (
            TreeUpdate {
                nodes: Vec::new(),
                tree: None,
                tree_id: TreeId::ROOT,
                focus,
            },
            revision,
        )
    } else {
        let modal_mask = node::modal_mask(host.view());
        let rels = Relations::with_modal_mask(modal_mask.as_ref());
        let (full, held, mut cache, mut changed, mut kept_boxes, mut sub_stack, mut scroll_rels) = {
            let tree = host.a11y_mut()?;
            (
                tree.full,
                // Held words go out with the root, whose node carries the announcer.
                tree.held,
                std::mem::take(&mut tree.cache),
                std::mem::take(&mut tree.changed_scratch),
                std::mem::take(&mut tree.kept_boxes_scratch),
                std::mem::take(&mut tree.sub_stack),
                std::mem::take(&mut tree.scroll_rels),
            )
        };
        let outcome = cache::walk_cached(host.view(), modal_mask.as_ref(), &rels, &mut cache, full, stamp.caret_sel);
        let found = cache.as_view();
        let hold = full && host.view().announcement().recent();
        host.a11y_mut()?.sync_modal_live(found, full);
        let nodes = {
            let view = host.view();
            let tree = view.a11y()?;
            changed.clear();
            changed.reserve(found.slots.len());
            for (k, s) in found.slots.iter().enumerate() {
                let print = if tree.is_live_muted(s.id) { mix(s.print, 1) } else { s.print };
                changed.push(full || (held && k == 0) || tree.sent.get(&s.id.0).is_none_or(|old| old.print != print));
            }
            let mut built = walk::build(view, found, &changed, &tree.name, hold, &rels);
            kept_boxes.clear();
            let rt_nodes = view.nodes();
            for &(i, w, box_print) in found.long_fields {
                let box_id = lines_box_id(rt_nodes[i].id);
                if full || tree.sent.get(&box_id.0).is_none_or(|old| old.print != box_print) {
                    for (id, bnode) in text::build_lines_box(view, i, &w) {
                        built.push((id, bnode, box_print));
                    }
                } else {
                    kept_boxes.push(box_id);
                }
            }
            if outcome.relations_dirty {
                scroll_rels.clear();
            }
            for &i in found.scrollers.iter().map(|(i, _)| i).chain(found.sticky_nodes.iter().map(|(i, _)| i)) {
                if outcome.relations_dirty || !scroll_rels.contains_key(&i) {
                    if let Some(resolved) = Relations::resolve_node(view, i, &rels) {
                        scroll_rels.insert(i, resolved);
                    }
                }
            }
            if !outcome.relations_dirty && !scroll_rels.is_empty() {
                scroll_rels.retain(|&i, _| {
                    found.scrollers.iter().any(|&(s, _)| s == i)
                        || found.sticky_nodes.iter().any(|&(s, _)| s == i)
                });
            }
            built
        };
        if hold {
            host.mark_dirty();
        } else {
            host.announcement_mut().mark_delivered();
            if host.view().announcement().has_queued() {
                host.schedule_immediate_wake();
            }
        }
        let focus = found.focus;
        let drawn_sig = stamp::drawn_geometry_sig(host.view());
        let revision = host.next_semantic_revision();
        let tree = host.a11y_mut()?;
        tree.stamp = Some(stamp);
        tree.drawn_sig = drawn_sig;
        tree.full = false;
        tree.held = hold;
        tree.pass = tree.pass.wrapping_add(1);
        let pass = tree.pass;
        for s in found.slots {
            if let Some(old) = tree.sent.get_mut(&s.id.0) { old.pass = pass; }
        }
        let mut out = Vec::with_capacity(nodes.len());
        let (mut structure, mut moved) = (false, false);
        for (id, built_node, print) in nodes {
            // A text's lines and links come and go with it, and carry its fingerprint.
            match tree.sent.get_mut(&id.0) {
                Some(old) => {
                    structure |= old.children() != built_node.children();
                    moved |= old.bounds() != built_node.bounds()
                        || old.transform() != built_node.transform();
                    old.update_from_node(print, pass, &built_node);
                }
                None => {
                    structure = true;
                    tree.sent.insert(id.0, Sent::from_node(print, pass, None, &built_node));
                }
            }
            out.push((id, built_node));
        }
        for s in found.slots {
            if let Some(old) = tree.sent.get_mut(&s.id.0) { old.set_live_sig(s.live_sig); }
        }
        // Lines, block wrappers and links of unchanged texts stay: mark them seen.
        sub_stack.clear();
        for (s, &is_changed) in found.slots.iter().zip(changed.iter()) {
            if is_changed { continue; }
            if let Some(o) = tree.sent.get(&s.id.0) {
                sub_stack.extend(o.children().iter().map(|c| c.0).filter(|&k| split_id(AkId(k)).1 != 0));
            }
            while let Some(k) = sub_stack.pop() {
                if let Some(old) = tree.sent.get_mut(&k) {
                    old.pass = pass;
                    sub_stack.extend(old.children().iter().map(|c| c.0).filter(|&c| split_id(AkId(c)).1 != 0));
                }
            }
        }
        for &box_id in &kept_boxes {
            sub_stack.clear();
            if let Some(o) = tree.sent.get_mut(&box_id.0) {
                o.pass = pass;
                sub_stack.extend(o.children().iter().map(|c| c.0));
            }
            for &k in &sub_stack {
                if let Some(old) = tree.sent.get_mut(&k) { old.pass = pass; }
            }
        }
        let before = tree.sent.len();
        tree.sent.retain(|_, s| s.pass == pass);
        structure |= tree.sent.len() != before;
        tree.changes = Changes { structure, moved };
        tree.revision = revision;
        if full { tree.reset_revision = revision; }
        tree.scrollers.clear();
        tree.scrollers.extend_from_slice(found.scrollers);
        tree.sticky_nodes.clear();
        tree.sticky_nodes.extend_from_slice(found.sticky_nodes);
        tree.proxy_focus = found.proxy_focus;
        tree.long_fields.clear();
        tree.long_fields.extend(found.long_fields.iter().map(|&(i, _, _)| i));
        #[cfg(test)]
        { tree.last_stats = outcome.stats; }
        tree.cache = cache;
        tree.scroll_rels = scroll_rels;
        tree.changed_scratch = changed;
        tree.kept_boxes_scratch = kept_boxes;
        tree.sub_stack = sub_stack;
        (TreeUpdate { nodes: out, tree: full.then(tree_info), tree_id: TreeId::ROOT, focus }, revision)
    };
    host.clear_a11y_commit_why();
    if !focus_only && !scrolled_only {
        let idle = !host.view().animating() && !host.view().motion_active();
        if let Some(tree) = host.a11y_mut() {
            tree.shrink_if_oversized(idle);
            tree.sync_gauge();
        }
    }
    #[cfg(test)]
    check_sent(host.view());
    Some(result)
}

/// Tests: what was sent is what a whole build gives now.
#[cfg(test)]
fn check_sent(view: SemanticView<'_>) {
    if !CHECK_SENT.get() { return; }
    let Some(tree) = view.a11y() else { return };
    let whole = accessibility_tree(view);
    assert_eq!(whole.nodes.len(), tree.sent.len(), "the sent tree has the whole tree's nodes");
    for (id, node) in &whole.nodes {
        let sent = tree.sent.get(&id.0);
        assert!(
            sent.is_some_and(|s| s.matches_node(node)),
            "node {id:?} changed without its fingerprint"
        );
    }
}
