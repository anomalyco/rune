//! Incremental AccessKit updates: the scrolled-only, focus-only and full-walk paths that turn
//! a turn's changes into one [`TreeUpdate`] and its [`SemanticRevision`].

use rune_a11y::{NodeId as AkId, TreeId, TreeUpdate, UpdateKind};

use super::super::key_index::Relations;
use super::super::semantic::SemanticRevision;
use super::super::{node, text};
use super::sent::Sent;
use super::stamp::{self, Stamp};
use super::{
    ANNOUNCER, Changes, ROOT, TOOLTIP, cache, focus_now, lines_box_id, link_id, mix, scroll,
    split_id, tree_info, view_changed, walk,
};
#[cfg(test)]
use super::{CHECK_SENT, accessibility_tree, is_top_sent_id};
use crate::runtime::semantic::SemanticHost;
#[cfg(test)]
use crate::runtime::semantic::SemanticView;

/// Builds the incremental or full AccessKit [`TreeUpdate`] and returns it paired with the
/// monotonic [`SemanticRevision`] assigned to this emission, or `None` on an unchanged turn
/// (zero heap allocations).
pub(in crate::a11y) fn update_with_revision(
    host: &mut SemanticHost<'_>,
    flush_bounds: bool,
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
    let mut live_clean_drawn_gen = None;
    let (scrolled_only, focus_only) = {
        let view = host.view();
        let tree = view.a11y()?;
        if !tree.full && !tree.held {
            let drawn_gen = view.drawn_gen();
            if tree.stamp.as_ref() == Some(&stamp) {
                if tree.drawn_gen == drawn_gen {
                    return None;
                }
                if !flush_bounds && tree.drawn_gen != 0 && tree.cache.live_geom_clean(view) {
                    live_clean_drawn_gen = Some(drawn_gen);
                }
            } else if tree
                .stamp
                .as_ref()
                .is_some_and(|s| s.matches_ignoring_animating(&stamp))
                && tree.drawn_gen == drawn_gen
            {
                animating_only_unchanged = true;
            }
        }
        if animating_only_unchanged || live_clean_drawn_gen.is_some() {
            (false, false)
        } else {
            // Only scrolled or lazily shaped waiting paragraphs: regular rows keep their bounds in
            // their viewport's content space, so only scroll viewports, sticky subtrees, and long
            // fields' drawn-line containers update, with zero work proportional to tree size.
            let scrolled_only = !flush_bounds && !tree.full && !tree.held && tree.drawn_gen != 0
                && tree.cache.live_geom_clean(view)
                && tree.stamp.as_ref().is_some_and(|s| Stamp { scrolls: stamp.scrolls, text_fills: stamp.text_fills, ..s.clone() } == stamp);
            // Pure focus move when no watched input, descendant-targeted truncation tooltip, live
            // geometry binding, or queued announcement changed: return the new focus id and skip
            // the full walk.
            let focus_only = !flush_bounds
                && !scrolled_only
                && !tree.full
                && !tree.held
                && tree.drawn_gen != 0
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
    if let Some(drawn_gen) = live_clean_drawn_gen {
        if let Some(tree) = host.a11y_mut() {
            tree.drawn_gen = drawn_gen;
        }
        return None;
    }
    if animating_only_unchanged {
        if let Some(tree) = host.a11y_mut() {
            tree.stamp = Some(stamp);
        }
        return None;
    }
    let mut suppressed_bounds = false;
    let result = if scrolled_only {
        #[cfg(test)]
        if let Some(tree) = host.a11y_mut() { tree.last_stats = cache::A11yWalkStats::default(); }
        scroll::scrolled(host, stamp)?
    } else if focus_only {
        let (focus, focused_idx, drawn_gen) = {
            let view = host.view();
            (focus_now(view), view.focused_index(), view.drawn_gen())
        };
        let revision = host.next_semantic_revision();
        let tree = host.a11y_mut()?;
        tree.cache.note_focus_only(focused_idx);
        tree.stamp = Some(stamp);
        tree.drawn_gen = drawn_gen;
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
                kind: UpdateKind::FocusOnly,
            },
            revision,
        )
    } else {
        let modal_mask = node::modal_mask(host.view());
        let rels = Relations::with_modal_mask(modal_mask.as_ref());
        let (
            full,
            held,
            mut cache,
            mut changed,
            mut kept_boxes,
            mut sub_stack,
            mut scroll_rels,
            mut scroll_rels_heap_bytes,
            mut hash_nids,
        ) = {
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
                std::mem::take(&mut tree.scroll_rels_heap_bytes),
                std::mem::take(&mut tree.hash_nids_scratch),
            )
        };
        let outcome = cache::walk_cached(host.view(), modal_mask.as_ref(), &rels, &mut cache, full, stamp.caret_sel);
        host.note_a11y_walk_gen(host.view().nodes_gen());
        let found = cache.as_view();
        let hold = full && host.view().announcement().recent();
        host.a11y_mut()?.sync_modal_live(found, full);
        #[cfg(test)]
        let check_sent_all = CHECK_SENT.get();
        #[cfg(not(test))]
        let check_sent_all = false;
        let (nodes, defer_ok) = {
            let view = host.view();
            let tree = view.a11y()?;
            changed.clear();
            changed.reserve(found.slots.len());
            for (k, s) in found.slots.iter().enumerate() {
                let print = if tree.is_live_muted(s.id) { mix(s.print, 1) } else { s.print };
                changed.push(full || (held && k == 0) || tree.sent.get(&s.id.0).is_none_or(|old| old.print != print));
            }
            let mut built = walk::build_with_reuse(
                view,
                found,
                &changed,
                &tree.name,
                hold,
                &rels,
                !full,
            );
            kept_boxes.clear();
            let rt_nodes = view.nodes();
            for &(i, w, box_print) in found.long_fields {
                let box_id = lines_box_id(rt_nodes[i].id);
                if full || tree.sent.get(&box_id.0).is_none_or(|old| old.print != box_print) {
                    for (id, bnode) in text::build_lines_box(view, i, &w) {
                        built.push(walk::BuiltNode {
                            id,
                            element: None,
                            node: bnode,
                            print: box_print,
                            live_sig: None,
                            text_sub_print: 0,
                            reused_subs: false,
                        });
                    }
                } else {
                    kept_boxes.push(box_id);
                }
            }
            hash_nids.clear();
            if !check_sent_all {
                for &(i, w) in found.scrollers {
                    hash_nids.push((rt_nodes[i].id.0, if w.in_sticky { 3 } else { 1 }));
                }
                for &(i, _) in found.sticky_nodes {
                    hash_nids.push((rt_nodes[i].id.0, 3));
                }
                for &(i, _, _) in found.long_fields {
                    hash_nids.push((rt_nodes[i].id.0, 2));
                }
                if hash_nids.len() > 1 {
                    hash_nids.sort_unstable_by_key(|&(nid, _)| nid);
                    let mut write = 0usize;
                    for read in 1..hash_nids.len() {
                        if hash_nids[read].0 == hash_nids[write].0 {
                            hash_nids[write].1 |= hash_nids[read].1;
                        } else {
                            write += 1;
                            hash_nids[write] = hash_nids[read];
                        }
                    }
                    hash_nids.truncate(write + 1);
                }
            }
            if outcome.relations_dirty {
                scroll_rels.clear();
                scroll_rels_heap_bytes = 0;
            }
            for &i in found.scrollers.iter().map(|(i, _)| i).chain(found.sticky_nodes.iter().map(|(i, _)| i)) {
                if outcome.relations_dirty || !scroll_rels.contains_key(&i) {
                    if let Some(resolved) = Relations::resolve_node(view, i, &rels) {
                        let new_bytes = resolved.heap_bytes();
                        if let Some(prev) = scroll_rels.insert(i, resolved) {
                            scroll_rels_heap_bytes =
                                scroll_rels_heap_bytes - prev.heap_bytes() + new_bytes;
                        } else {
                            scroll_rels_heap_bytes += new_bytes;
                        }
                    }
                }
            }
            if !outcome.relations_dirty && !scroll_rels.is_empty() {
                scroll_rels.retain(|&i, rel| {
                    let keep = found.scrollers.iter().any(|&(s, _)| s == i)
                        || found.sticky_nodes.iter().any(|&(s, _)| s == i);
                    if !keep {
                        scroll_rels_heap_bytes -= rel.heap_bytes();
                    }
                    keep
                });
            }
            let defer_bounds = !full && !held && !flush_bounds && view.non_streaming_motion_active();
            let defer_ok: Vec<bool> = if defer_bounds {
                built
                    .iter()
                    .map(|b| {
                        let Some(i) = b.element else { return false };
                        if !cache.is_bounds_only_element(view, i, &outcome) {
                            return false;
                        }
                        let Some(old) = tree.sent.get(&b.id.0) else { return false };
                        is_bounds_only_update(&rt_nodes[i], old, b)
                    })
                    .collect()
            } else {
                Vec::new()
            };
            (built, defer_ok)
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
        let drawn_gen = host.view().drawn_gen();
        let revision = host.next_semantic_revision();
        let tree = host.a11y_mut()?;
        tree.stamp = Some(stamp);
        tree.drawn_gen = drawn_gen;
        tree.full = false;
        tree.held = hold;
        tree.pass = tree.pass.wrapping_add(1);
        let pass = tree.pass;
        let mut prev_top_count = tree.sent_top_count;
        let mut kept_top = 0usize;
        for s in found.slots {
            if let Some(old) = tree.sent.get_mut(&s.id.0) {
                old.pass = pass;
                kept_top += 1;
                if s.live_sig.is_some() || old.live_sig().is_some() {
                    let before = old.heap_bytes();
                    old.set_live_sig(s.live_sig);
                    let after = old.heap_bytes();
                    tree.sent_heap_bytes = tree.sent_heap_bytes - before + after;
                }
            }
        }
        let root_changed = changed.first().copied().unwrap_or(false);
        if !root_changed {
            for top_id in [ANNOUNCER.0, TOOLTIP.0] {
                if let Some(old) = tree.sent.get_mut(&top_id) {
                    old.pass = pass;
                    kept_top += 1;
                }
            }
        }
        let mut out = Vec::with_capacity(nodes.len());
        let (mut structure, mut moved) = (false, false);
        sub_stack.clear();
        for (idx, b) in nodes.into_iter().enumerate() {
            if defer_ok.get(idx).copied().unwrap_or(false) {
                if let Some(old) = tree.sent.get_mut(&b.id.0) {
                    old.pass = pass;
                }
                suppressed_bounds = true;
                continue;
            }
            let needs_hash = check_sent_all
                || (!hash_nids.is_empty() && {
                    let (nid, sub) = split_id(b.id);
                    let bit = if sub == 0 { 1u8 } else { 2u8 };
                    hash_nids
                        .binary_search_by_key(&nid.0, |&(k, _)| k)
                        .is_ok_and(|idx| (hash_nids[idx].1 & bit) != 0)
                });
            if split_id(b.id).1 == 0 && !b.reused_subs {
                let lbox = lines_box_id(split_id(b.id).0);
                if b.text_sub_print != 0
                    && b.node.children().iter().any(|&c| split_id(c).1 != 0 && c != lbox)
                {
                    tree.sub_prints.insert(b.id.0, b.text_sub_print);
                } else {
                    tree.sub_prints.remove(&b.id.0);
                }
            }
            // A text's lines and links come and go with it, and carry its fingerprint.
            match tree.sent.get_mut(&b.id.0) {
                Some(old) => {
                    if root_changed && (b.id == ANNOUNCER || b.id == TOOLTIP) {
                        kept_top += 1;
                    }
                    let kids_changed = old.children() != b.node.children();
                    if kids_changed && b.id != ROOT && !b.reused_subs && old.has_sub_nodes() {
                        sub_stack.extend(
                            old.children()
                                .iter()
                                .map(|c| c.0)
                                .filter(|&k| split_id(AkId(k)).1 != 0),
                        );
                    }
                    structure |= kids_changed;
                    moved |= old.bounds() != b.node.bounds()
                        || old.transform() != b.node.transform();
                    let before = old.heap_bytes();
                    old.update_from_node_lazy(b.print, pass, &b.node, needs_hash);
                    let after = old.heap_bytes();
                    tree.sent_heap_bytes = tree.sent_heap_bytes - before + after;
                }
                None => {
                    structure = true;
                    tree.sent_insert(
                        b.id.0,
                        Sent::from_node_lazy(b.print, pass, b.live_sig, &b.node, needs_hash),
                    );
                }
            }
            out.push((b.id, b.node));
        }
        if root_changed && tree.sent.get(&TOOLTIP.0).is_some_and(|o| o.pass != pass) {
            tree.sent_remove(TOOLTIP.0);
            prev_top_count -= 1;
            structure = true;
        }
        for &box_id in &kept_boxes {
            if let Some(o) = tree.sent.get_mut(&box_id.0) {
                o.pass = pass;
            }
        }
        // Directly prune obsolete sub-nodes of changed elements, heading blocks, and `lines_box_id`.
        while let Some(k) = sub_stack.pop() {
            if tree.sent.get(&k).is_some_and(|o| o.pass != pass)
                && let Some(removed) = tree.sent_remove(k)
            {
                structure = true;
                if removed.has_sub_nodes() {
                    sub_stack.extend(
                        removed
                            .children()
                            .iter()
                            .map(|c| c.0)
                            .filter(|&c| split_id(AkId(c)).1 != 0),
                    );
                }
            }
        }
        // Directly remove unmounted top-level slots and their owned sub-nodes in O(unmounted)
        // using the previous walk's slot list, falling back to a full sweep only if unmatched.
        if kept_top < prev_top_count {
            let mut remaining = prev_top_count - kept_top;
            let prev_slots = cache.prev_walk_slots();
            let mut cur = 0usize;
            sub_stack.clear();
            for ps in prev_slots {
                if found.slots.get(cur).is_some_and(|s| s.id == ps.id) {
                    cur += 1;
                    continue;
                }
                if tree.sent.get(&ps.id.0).is_some_and(|o| o.pass != pass)
                    && let Some(removed) = tree.sent_remove(ps.id.0)
                {
                    tree.sub_prints.remove(&ps.id.0);
                    structure = true;
                    if removed.has_sub_nodes() {
                        sub_stack.extend(
                            removed
                                .children()
                                .iter()
                                .map(|c| c.0)
                                .filter(|&k| split_id(AkId(k)).1 != 0),
                        );
                        while let Some(k) = sub_stack.pop() {
                            if tree.sent.get(&k).is_some_and(|o| o.pass != pass)
                                && let Some(sub_removed) = tree.sent_remove(k)
                                && sub_removed.has_sub_nodes()
                            {
                                sub_stack.extend(
                                    sub_removed
                                        .children()
                                        .iter()
                                        .map(|c| c.0)
                                        .filter(|&c| split_id(AkId(c)).1 != 0),
                                );
                            }
                        }
                    }
                    remaining -= 1;
                    if remaining == 0 {
                        break;
                    }
                }
            }
            debug_assert_eq!(remaining, 0, "prev_walk_slots missed unmounted top-level nodes");
            if remaining != 0 {
                sub_stack.clear();
                for s in found.slots {
                    if let Some(o) = tree.sent.get(&s.id.0)
                        && o.has_sub_nodes()
                    {
                        sub_stack.extend(
                            o.children()
                                .iter()
                                .map(|c| c.0)
                                .filter(|&k| split_id(AkId(k)).1 != 0),
                        );
                    }
                }
                while let Some(k) = sub_stack.pop() {
                    if let Some(old) = tree.sent.get_mut(&k) {
                        old.pass = pass;
                        if old.has_sub_nodes() {
                            sub_stack.extend(
                                old.children()
                                    .iter()
                                    .map(|c| c.0)
                                    .filter(|&c| split_id(AkId(c)).1 != 0),
                            );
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
                        if let Some(old) = tree.sent.get_mut(&k) {
                            old.pass = pass;
                        }
                    }
                }
                let before = tree.sent.len();
                tree.sent_retain(|_, s| s.pass == pass);
                structure |= tree.sent.len() != before;
                if !tree.sub_prints.is_empty() {
                    tree.sub_prints.retain(|id, _| tree.sent.contains_key(id));
                }
            }
        }
        if suppressed_bounds {
            tree.drawn_gen = 0;
        }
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
        tree.scroll_rels_heap_bytes = scroll_rels_heap_bytes;
        tree.changed_scratch = changed;
        tree.kept_boxes_scratch = kept_boxes;
        tree.sub_stack = sub_stack;
        tree.hash_nids_scratch = hash_nids;
        (
            TreeUpdate {
                nodes: out,
                tree: full.then(tree_info),
                tree_id: TreeId::ROOT,
                focus,
                kind: if full { UpdateKind::Full } else { UpdateKind::Incremental },
            },
            revision,
        )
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
    check_sent(host.view(), suppressed_bounds);
    Some(result)
}

/// Whether `b` differs from `old` strictly in bounds and/or transform while all semantic
/// attributes, children, role, and sub-nodes remain identical.
fn is_bounds_only_update(n: &crate::runtime::Node, old: &Sent, b: &walk::BuiltNode) -> bool {
    if b.id == ROOT || b.id == ANNOUNCER || b.id == TOOLTIP {
        return false;
    }
    if old.role() != b.node.role()
        || old.children() != b.node.children()
        || (old.bounds() == b.node.bounds() && old.transform() == b.node.transform())
    {
        return false;
    }
    let collapsed = |r: Option<rune_a11y::Rect>| r.is_some_and(|r| r.x1 <= r.x0 || r.y1 <= r.y0);
    if collapsed(old.bounds()) || collapsed(b.node.bounds()) {
        return false;
    }
    if old.live_sig() != b.live_sig || !old.same_rare_non_transform(&b.node) {
        return false;
    }
    if !(b.reused_subs || b.text_sub_print == 0) {
        return false;
    }
    if n.scroll.is_some() {
        return old.matches_node_ignoring_geometry(&b.node);
    }
    true
}

/// Tests: what was sent is what a whole build gives now.
#[cfg(test)]
fn check_sent(view: SemanticView<'_>, suppressed_bounds: bool) {
    if !CHECK_SENT.get() { return; }
    let Some(tree) = view.a11y() else { return };
    assert_eq!(
        tree.sent_heap_bytes,
        tree.sent.values().map(Sent::heap_bytes).sum::<usize>(),
        "incremental sent_heap_bytes diverged"
    );
    assert_eq!(
        tree.sent_top_count,
        tree.sent.keys().filter(|&&k| is_top_sent_id(k)).count(),
        "incremental sent_top_count diverged"
    );
    assert_eq!(
        tree.scroll_rels_heap_bytes,
        tree.scroll_rels.values().map(crate::a11y::key_index::ResolvedRels::heap_bytes).sum::<usize>(),
        "incremental scroll_rels_heap_bytes diverged"
    );
    assert!(
        tree.cache.spoken_bytes_exact(),
        "incremental SpokenCache string_bytes diverged"
    );
    let whole = accessibility_tree(view);
    assert_eq!(whole.nodes.len(), tree.sent.len(), "the sent tree has the whole tree's nodes");
    for (id, node) in &whole.nodes {
        let sent = tree.sent.get(&id.0);
        assert!(
            sent.is_some_and(|s| {
                s.matches_node(node)
                    || (suppressed_bounds && s.matches_node_ignoring_geometry(node))
            }),
            "node {id:?} changed without its fingerprint"
        );
    }
}
