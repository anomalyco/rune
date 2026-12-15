//! Incremental accessibility updates: the scrolled-only, focus-only, and full-walk paths that
//! commit a turn's changes directly onto the single canonical [`rune_a11y::SharedA11yTree`]
//! under a monotonic [`SemanticRevision`].

use rune_a11y::{
    A11yTree as CanonicalTree, BridgeChangeHandler, DetachMode, Node as AkNode, NodeId as AkId,
    NoopChangeHandler, SharedA11yTree, TreeId, TreeUpdate, UpdateKind,
};

use super::super::key_index::Relations;
use super::super::semantic::SemanticRevision;
use super::super::{node, text};
use super::stamp::{self, Stamp};
use super::{
    ANNOUNCER, Changes, ROOT, TOOLTIP, cache, focus_now, is_top_sent_id, lines_box_id, link_id,
    mix, scroll, split_id, tree_info, view_changed, walk,
};
#[cfg(test)]
use super::{CHECK_SENT, accessibility_tree};
use crate::runtime::semantic::SemanticHost;
#[cfg(test)]
use crate::runtime::semantic::SemanticView;

/// Platform-bridge commit target allowing [`sync_in_place`] to mutate the shared canonical
/// [`CanonicalTree`] under the active adapter's change handler without allocating an intermediate
/// [`TreeUpdate`] `Vec`.
pub(in crate::a11y) trait TreeCommitTarget {
    /// Commits a full tree build: `apply_reset` populates a newly adopted tree with no diff
    /// callbacks; `apply_diff` diffs against an already-active tree through `BridgeChangeHandler`.
    fn commit_full(
        &mut self,
        shared: &mut SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut CanonicalTree),
        apply_diff: &mut dyn FnMut(&mut CanonicalTree, &mut dyn BridgeChangeHandler),
    );

    /// Commits an incremental, scroll-only, or focus-only transaction directly onto `shared`.
    fn commit_delta(
        &mut self,
        shared: &mut SharedA11yTree,
        apply: &mut dyn FnMut(&mut CanonicalTree, &mut dyn BridgeChangeHandler),
    );
}

struct HeadlessCommitTarget;

impl TreeCommitTarget for HeadlessCommitTarget {
    fn commit_full(
        &mut self,
        shared: &mut SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut CanonicalTree),
        _apply_diff: &mut dyn FnMut(&mut CanonicalTree, &mut dyn BridgeChangeHandler),
    ) {
        apply_reset(&mut shared.write());
    }

    fn commit_delta(
        &mut self,
        shared: &mut SharedA11yTree,
        apply: &mut dyn FnMut(&mut CanonicalTree, &mut dyn BridgeChangeHandler),
    ) {
        apply(&mut shared.write(), &mut NoopChangeHandler);
    }
}

/// Applies the turn's accessibility changes directly into the shared canonical [`CanonicalTree`]
/// through `target` without allocating a `TreeUpdate` `Vec`, returning the monotonic
/// [`SemanticRevision`] assigned to this emission (or `None` on an unchanged turn).
#[cfg_attr(
    not(any(
        test,
        all(
            feature = "accessibility",
            any(
                target_os = "windows",
                target_os = "macos",
                target_os = "linux",
                target_os = "android",
                target_os = "ios"
            )
        )
    )),
    allow(dead_code)
)]
pub(in crate::a11y) fn sync_in_place(
    host: &mut SemanticHost<'_>,
    flush_bounds: bool,
    target: &mut dyn TreeCommitTarget,
    on_revision: &mut dyn FnMut(SemanticRevision),
) -> Option<SemanticRevision> {
    sync_in_place_inner(host, flush_bounds, target, on_revision, None).map(|(_, _, _, rev)| rev)
}

/// Builds the incremental or full [`TreeUpdate`] for headless callers (`AccessibilityLink::service`,
/// `Runtime::a11y_update`, tests) paired with its monotonic [`SemanticRevision`], or `None` on an
/// unchanged turn.
pub(in crate::a11y) fn update_with_revision(
    host: &mut SemanticHost<'_>,
    flush_bounds: bool,
) -> Option<(TreeUpdate, SemanticRevision)> {
    let mut out_nodes = Vec::new();
    let mut target = HeadlessCommitTarget;
    let (focus, full, kind, revision) =
        sync_in_place_inner(host, flush_bounds, &mut target, &mut |_| {}, Some(&mut out_nodes))?;
    Some((
        TreeUpdate {
            nodes: out_nodes,
            tree: full.then(tree_info),
            tree_id: TreeId::ROOT,
            focus,
            kind,
        },
        revision,
    ))
}

fn sync_in_place_inner(
    host: &mut SemanticHost<'_>,
    flush_bounds: bool,
    target: &mut dyn TreeCommitTarget,
    on_revision: &mut dyn FnMut(SemanticRevision),
    mut out_delta: Option<&mut Vec<(AkId, AkNode)>>,
) -> Option<(AkId, bool, UpdateKind, SemanticRevision)> {
    {
        let view = host.view();
        let nodes = view.nodes();
        if view.a11y().is_none()
            || view_changed(view)
            || view.drawn().len() != nodes.len()
            || nodes.is_empty()
        {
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
            let scrolled_only = !flush_bounds
                && !tree.full
                && !tree.held
                && tree.drawn_gen != 0
                && tree.cache.live_geom_clean(view)
                && tree.stamp.as_ref().is_some_and(|s| {
                    Stamp {
                        scrolls: stamp.scrolls,
                        text_fills: stamp.text_fills,
                        ..s.clone()
                    } == stamp
                });
            let focus_only = !flush_bounds
                && !scrolled_only
                && !tree.full
                && !tree.held
                && tree.drawn_gen != 0
                && !stamp.animating
                && tree.cache.matches_nodes_gen(view.nodes_gen())
                && !view.announcement().has_queued()
                && tree.stamp.as_ref().is_some_and(|s| {
                    !s.animating
                        && Stamp {
                            focus: stamp.focus,
                            ..s.clone()
                        } == stamp
                })
                && view.link_focus().is_none_or(|k| {
                    view.focused_index()
                        .is_some_and(|i| tree.contains_sent(link_id(view.nodes()[i].id, k)))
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
        if let Some(tree) = host.a11y_mut() {
            tree.last_stats = cache::A11yWalkStats::default();
        }
        let (focus, revision) =
            scroll::scrolled_in_place(host, stamp, target, on_revision, out_delta)?;
        (focus, false, UpdateKind::ScrolledOnly, revision)
    } else if focus_only {
        let (focus, focused_idx, drawn_gen) = {
            let view = host.view();
            (focus_now(view), view.focused_index(), view.drawn_gen())
        };
        let revision = host.next_semantic_revision();
        on_revision(revision);
        let mut shared = host.a11y()?.shared.clone();
        target.commit_delta(&mut shared, &mut |a11y_tree, handler| {
            a11y_tree.apply_focus_only(focus, handler);
        });
        let tree = host.a11y_mut()?;
        tree.shared = shared;
        tree.cache.note_focus_only(focused_idx);
        tree.stamp = Some(stamp);
        tree.drawn_gen = drawn_gen;
        tree.changes = Changes::default();
        tree.revision = revision;
        #[cfg(test)]
        {
            tree.last_stats = cache::A11yWalkStats {
                focus_only: true,
                ..Default::default()
            };
        }
        (focus, false, UpdateKind::FocusOnly, revision)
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
        ) = {
            let tree = host.a11y_mut()?;
            (
                tree.full,
                tree.held,
                std::mem::take(&mut tree.cache),
                std::mem::take(&mut tree.changed_scratch),
                std::mem::take(&mut tree.kept_boxes_scratch),
                std::mem::take(&mut tree.sub_stack),
                std::mem::take(&mut tree.scroll_rels),
                std::mem::take(&mut tree.scroll_rels_heap_bytes),
            )
        };
        let outcome =
            cache::walk_cached(host.view(), modal_mask.as_ref(), &rels, &mut cache, full, stamp.caret_sel);
        host.note_a11y_walk_gen(host.view().nodes_gen());
        let found = cache.as_view();
        let hold = full && host.view().announcement().recent();
        host.a11y_mut()?.sync_modal_live(found, full);
        let (nodes, defer_ok) = {
            let view = host.view();
            let tree = view.a11y()?;
            let shared_guard = tree.shared.read();
            changed.clear();
            changed.reserve(found.slots.len());
            for (k, s) in found.slots.iter().enumerate() {
                let print = if tree.is_live_muted(s.id) {
                    mix(s.print, 1)
                } else {
                    s.print
                };
                changed.push(
                    full || (held && k == 0)
                        || shared_guard.entry(s.id).is_none_or(|old| old.print != print),
                );
            }
            let mut built = walk::build_with_reuse(
                view,
                found,
                &changed,
                &tree.name,
                hold,
                &rels,
                (!full).then_some(&*shared_guard),
            );
            kept_boxes.clear();
            let rt_nodes = view.nodes();
            for &(i, w, box_print) in found.long_fields {
                let box_id = lines_box_id(rt_nodes[i].id);
                if full || shared_guard.entry(box_id).is_none_or(|old| old.print != box_print) {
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
            if outcome.relations_dirty {
                scroll_rels.clear();
                scroll_rels_heap_bytes = 0;
            }
            for &i in found
                .scrollers
                .iter()
                .map(|(i, _)| i)
                .chain(found.sticky_nodes.iter().map(|(i, _)| i))
            {
                if (outcome.relations_dirty || !scroll_rels.contains_key(&i))
                    && let Some(resolved) = Relations::resolve_node(view, i, &rels)
                {
                    let new_bytes = resolved.heap_bytes();
                    if let Some(prev) = scroll_rels.insert(i, resolved) {
                        scroll_rels_heap_bytes =
                            scroll_rels_heap_bytes - prev.heap_bytes() + new_bytes;
                    } else {
                        scroll_rels_heap_bytes += new_bytes;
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
            let defer_bounds =
                !full && !held && !flush_bounds && view.non_streaming_motion_active();
            let defer_ok: Vec<bool> = if defer_bounds {
                built
                    .iter()
                    .map(|b| {
                        let Some(i) = b.element else { return false };
                        if !cache.is_bounds_only_element(view, i, &outcome) {
                            return false;
                        }
                        let Some(old) = shared_guard.entry(b.id) else {
                            return false;
                        };
                        let old_live_sig = tree.live_sigs.get(&b.id.0).copied();
                        is_bounds_only_update(&old.node, old_live_sig, b)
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
        on_revision(revision);
        let (mut shared, pass, mut top_count, mut sub_prints, mut live_sigs) = {
            let tree = host.a11y_mut()?;
            tree.pass = tree.pass.wrapping_add(1);
            (
                tree.shared.clone(),
                tree.pass,
                tree.top_count,
                std::mem::take(&mut tree.sub_prints),
                std::mem::take(&mut tree.live_sigs),
            )
        };

        let (mut structure, mut moved) = (false, false);
        if full {
            top_count = 0;
            sub_prints.clear();
            live_sigs.clear();
            for s in found.slots {
                if let Some(sig) = s.live_sig {
                    live_sigs.insert(s.id.0, sig);
                }
            }
            for b in &nodes {
                if is_top_sent_id(b.id.0) {
                    top_count += 1;
                }
                if split_id(b.id).1 == 0 && !b.reused_subs {
                    let lbox = lines_box_id(split_id(b.id).0);
                    if b.text_sub_print != 0
                        && b.node
                            .children()
                            .iter()
                            .any(|&c| split_id(c).1 != 0 && c != lbox)
                    {
                        sub_prints.insert(b.id.0, b.text_sub_print);
                    }
                }
                if let Some(out) = out_delta.as_deref_mut() {
                    out.push((b.id, b.node.clone()));
                }
            }
            structure = true;
            let built_nodes = std::cell::Cell::new(nodes);
            let info = tree_info();
            target.commit_full(
                &mut shared,
                &mut |a11y_tree| {
                    let built = built_nodes.take();
                    a11y_tree.reset_full_with_prints(
                        info.clone(),
                        TreeId::ROOT,
                        focus,
                        pass,
                        built.into_iter().map(|b| (b.id, b.node, b.print)),
                    );
                },
                &mut |a11y_tree, handler| {
                    let built = built_nodes.take();
                    a11y_tree.apply_full_with_prints(
                        info.clone(),
                        TreeId::ROOT,
                        focus,
                        pass,
                        built.into_iter().map(|b| (b.id, b.node, b.print)),
                        handler,
                    );
                },
            );
        } else {
            let mut prev_top_count = top_count;
            let root_changed = changed.first().copied().unwrap_or(false);
            let mut built_nodes = Some(nodes);
            target.commit_delta(&mut shared, &mut |a11y_tree, handler| {
                let built = built_nodes.take().unwrap_or_default();
                a11y_tree.transact(
                    UpdateKind::Incremental,
                    DetachMode::Explicit,
                    focus,
                    |tx| {
                        let mut kept_top = 0usize;
                        for s in found.slots {
                            if tx.mark_pass(s.id, pass) {
                                kept_top += 1;
                                if let Some(sig) = s.live_sig {
                                    live_sigs.insert(s.id.0, sig);
                                } else {
                                    live_sigs.remove(&s.id.0);
                                }
                            }
                        }
                        if !root_changed {
                            for top_id in [ANNOUNCER, TOOLTIP] {
                                if tx.mark_pass(top_id, pass) {
                                    kept_top += 1;
                                }
                            }
                        }
                        sub_stack.clear();
                        for (idx, b) in built.into_iter().enumerate() {
                            if defer_ok.get(idx).copied().unwrap_or(false) {
                                tx.mark_pass(b.id, pass);
                                suppressed_bounds = true;
                                continue;
                            }
                            if let Some(sig) = b.live_sig {
                                live_sigs.insert(b.id.0, sig);
                            }
                            if split_id(b.id).1 == 0 && !b.reused_subs {
                                let lbox = lines_box_id(split_id(b.id).0);
                                if b.text_sub_print != 0
                                    && b.node
                                        .children()
                                        .iter()
                                        .any(|&c| split_id(c).1 != 0 && c != lbox)
                                {
                                    sub_prints.insert(b.id.0, b.text_sub_print);
                                } else {
                                    sub_prints.remove(&b.id.0);
                                }
                            }
                            if let Some(old) = tx.entry(b.id) {
                                if root_changed && (b.id == ANNOUNCER || b.id == TOOLTIP) {
                                    kept_top += 1;
                                }
                                if b.id != ROOT
                                    && !b.reused_subs
                                    && old.node.children() != b.node.children()
                                {
                                    sub_stack.extend(
                                        old.node
                                            .children()
                                            .iter()
                                            .map(|c| c.0)
                                            .filter(|&k| split_id(AkId(k)).1 != 0),
                                    );
                                }
                            }
                            if let Some(out) = out_delta.as_deref_mut() {
                                out.push((b.id, b.node.clone()));
                            }
                            let outcome = tx.upsert(b.id, b.node, b.print, pass, false);
                            if outcome.inserted && is_top_sent_id(b.id.0) {
                                top_count += 1;
                            }
                            structure |= outcome.structure_changed;
                            moved |= outcome.moved;
                        }
                        if root_changed
                            && tx.entry(TOOLTIP).is_some_and(|o| o.pass != pass)
                            && tx.remove_known(TOOLTIP)
                        {
                            top_count -= 1;
                            prev_top_count -= 1;
                            structure = true;
                        }
                        for &box_id in &kept_boxes {
                            tx.mark_pass(box_id, pass);
                        }
                        while let Some(k) = sub_stack.pop() {
                            let kid = AkId(k);
                            if let Some(entry) = tx.entry(kid)
                                && entry.pass != pass
                            {
                                sub_stack.extend(
                                    entry
                                        .node
                                        .children()
                                        .iter()
                                        .map(|c| c.0)
                                        .filter(|&c| split_id(AkId(c)).1 != 0),
                                );
                                if tx.remove_known(kid) {
                                    if is_top_sent_id(k) {
                                        top_count -= 1;
                                    }
                                    structure = true;
                                }
                            }
                        }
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
                                if let Some(entry) = tx.entry(ps.id)
                                    && entry.pass != pass
                                {
                                    sub_stack.extend(
                                        entry
                                            .node
                                            .children()
                                            .iter()
                                            .map(|c| c.0)
                                            .filter(|&k| split_id(AkId(k)).1 != 0),
                                    );
                                    if tx.remove_known(ps.id) {
                                        if is_top_sent_id(ps.id.0) {
                                            top_count -= 1;
                                        }
                                        sub_prints.remove(&ps.id.0);
                                        live_sigs.remove(&ps.id.0);
                                        structure = true;
                                        while let Some(k) = sub_stack.pop() {
                                            let kid = AkId(k);
                                            if let Some(sub) = tx.entry(kid)
                                                && sub.pass != pass
                                            {
                                                sub_stack.extend(
                                                    sub.node
                                                        .children()
                                                        .iter()
                                                        .map(|c| c.0)
                                                        .filter(|&c| split_id(AkId(c)).1 != 0),
                                                );
                                                if tx.remove_known(kid) && is_top_sent_id(k) {
                                                    top_count -= 1;
                                                }
                                            }
                                        }
                                        remaining -= 1;
                                        if remaining == 0 {
                                            break;
                                        }
                                    }
                                }
                            }
                            debug_assert_eq!(
                                remaining, 0,
                                "prev_walk_slots missed unmounted top-level nodes"
                            );
                            if remaining != 0 {
                                sub_stack.clear();
                                for s in found.slots {
                                    if let Some(o) = tx.entry(s.id) {
                                        sub_stack.extend(
                                            o.node
                                                .children()
                                                .iter()
                                                .map(|c| c.0)
                                                .filter(|&k| split_id(AkId(k)).1 != 0),
                                        );
                                    }
                                }
                                while let Some(k) = sub_stack.pop() {
                                    let kid = AkId(k);
                                    if let Some(o) = tx.entry(kid) {
                                        sub_stack.extend(
                                            o.node
                                                .children()
                                                .iter()
                                                .map(|c| c.0)
                                                .filter(|&c| split_id(AkId(c)).1 != 0),
                                        );
                                    }
                                    tx.mark_pass(kid, pass);
                                }
                                for &box_id in &kept_boxes {
                                    sub_stack.clear();
                                    if let Some(o) = tx.entry(box_id) {
                                        sub_stack.extend(o.node.children().iter().map(|c| c.0));
                                    }
                                    tx.mark_pass(box_id, pass);
                                    for &k in &sub_stack {
                                        tx.mark_pass(AkId(k), pass);
                                    }
                                }
                                if tx.retain_pass(pass, |id| {
                                    if is_top_sent_id(id.0) {
                                        top_count -= 1;
                                    }
                                    sub_prints.remove(&id.0);
                                    live_sigs.remove(&id.0);
                                }) {
                                    structure = true;
                                }
                            }
                        }
                    },
                    handler,
                );
            });
        }

        let tree = host.a11y_mut()?;
        tree.shared = shared;
        tree.top_count = top_count;
        tree.sub_prints = sub_prints;
        tree.live_sigs = live_sigs;
        tree.stamp = Some(stamp);
        tree.drawn_gen = if suppressed_bounds { 0 } else { drawn_gen };
        tree.full = false;
        tree.held = hold;
        tree.changes = Changes { structure, moved };
        tree.revision = revision;
        if full {
            tree.reset_revision = revision;
        }
        tree.scrollers.clear();
        tree.scrollers.extend_from_slice(found.scrollers);
        tree.sticky_nodes.clear();
        tree.sticky_nodes.extend_from_slice(found.sticky_nodes);
        tree.proxy_focus = found.proxy_focus;
        tree.long_fields.clear();
        tree.long_fields
            .extend(found.long_fields.iter().map(|&(i, _, _)| i));
        #[cfg(test)]
        {
            tree.last_stats = outcome.stats;
        }
        tree.cache = cache;
        tree.scroll_rels = scroll_rels;
        tree.scroll_rels_heap_bytes = scroll_rels_heap_bytes;
        tree.changed_scratch = changed;
        tree.kept_boxes_scratch = kept_boxes;
        tree.sub_stack = sub_stack;
        (
            focus,
            full,
            if full {
                UpdateKind::Full
            } else {
                UpdateKind::Incremental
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

/// Whether `b` differs from `old_node` strictly in bounds and/or transform while all semantic
/// attributes, children, role, live-region signature, and sub-nodes remain identical.
fn is_bounds_only_update(
    old_node: &AkNode,
    old_live_sig: Option<u64>,
    b: &walk::BuiltNode,
) -> bool {
    if b.id == ROOT || b.id == ANNOUNCER || b.id == TOOLTIP {
        return false;
    }
    if old_node.role() != b.node.role()
        || old_node.children() != b.node.children()
        || (old_node.bounds() == b.node.bounds() && old_node.transform() == b.node.transform())
    {
        return false;
    }
    let collapsed = |r: Option<rune_a11y::Rect>| r.is_some_and(|r| r.x1 <= r.x0 || r.y1 <= r.y0);
    if collapsed(old_node.bounds()) || collapsed(b.node.bounds()) {
        return false;
    }
    if old_live_sig != b.live_sig || !(b.reused_subs || b.text_sub_print == 0) {
        return false;
    }
    old_node.eq_ignoring_geometry(&b.node)
}

/// Tests: the single canonical shared `A11yTree` matches a full rebuild via exact `Node == Node`.
#[cfg(test)]
fn check_sent(view: SemanticView<'_>, suppressed_bounds: bool) {
    if !CHECK_SENT.get() {
        return;
    }
    let Some(tree) = view.a11y() else { return };
    let shared = tree.shared.read();
    assert_eq!(
        shared.tracked_node_heap_bytes(),
        shared.exact_node_heap_bytes(),
        "incremental A11yTree node_heap_bytes diverged"
    );
    assert_eq!(
        tree.top_count,
        shared.count_nodes_matching(is_top_sent_id),
        "incremental top_count diverged"
    );
    assert_eq!(
        tree.scroll_rels_heap_bytes,
        tree.scroll_rels
            .values()
            .map(crate::a11y::key_index::ResolvedRels::heap_bytes)
            .sum::<usize>(),
        "incremental scroll_rels_heap_bytes diverged"
    );
    assert!(
        tree.cache.spoken_bytes_exact(),
        "incremental SpokenCache string_bytes diverged"
    );
    let whole = accessibility_tree(view);
    assert_eq!(
        whole.nodes.len(),
        shared.node_count(),
        "the canonical shared tree has the whole tree's nodes"
    );
    for (id, node) in &whole.nodes {
        let live = shared.entry(*id).map(|e| &e.node);
        assert!(
            live.is_some_and(|l| {
                l == node || (suppressed_bounds && l.eq_ignoring_geometry(node))
            }),
            "node {id:?} changed without its fingerprint"
        );
    }
}