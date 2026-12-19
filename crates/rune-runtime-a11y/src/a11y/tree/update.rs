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
mod fast;

use super::stamp;
use super::{
    ANNOUNCER, Changes, ROOT, TOOLTIP, cache, is_top_sent_id, lines_box_id, mix, scroll, split_id,
    tree_info, view_changed, walk,
};
use crate::a11y_ext::{SemanticHostA11yExt, SemanticViewA11yExt};
use crate::runtime::semantic::SemanticHost;

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub use fast::{last_announce_only, last_prebuild_deferred};

#[doc(hidden)]
pub use crate::runtime::semantic::hooks::BoundsMode;

#[doc(hidden)]
pub use crate::runtime::semantic::host_bridge::TreeCommitTarget;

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
        any(test, feature = "test-helpers"),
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
#[doc(hidden)] pub fn sync_in_place(
    host: &mut SemanticHost<'_>,
    bounds_mode: BoundsMode,
    target: &mut dyn TreeCommitTarget,
    on_revision: &mut dyn FnMut(SemanticRevision),
) -> Option<SemanticRevision> {
    sync_in_place_inner(host, bounds_mode, target, on_revision, None).map(|(_, _, _, rev)| rev)
}

/// Builds the incremental or full [`TreeUpdate`] for headless callers (`AccessibilityLink::service`,
/// `Runtime::a11y_update`, tests) paired with its monotonic [`SemanticRevision`], or `None` on an
/// unchanged turn.
#[doc(hidden)] pub fn update_with_revision(
    host: &mut SemanticHost<'_>,
    bounds_mode: BoundsMode,
) -> Option<(TreeUpdate, SemanticRevision)> {
    let mut out_nodes = Vec::new();
    let mut target = HeadlessCommitTarget;
    let (focus, full, kind, revision) =
        sync_in_place_inner(host, bounds_mode, &mut target, &mut |_| {}, Some(&mut out_nodes))?;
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
    bounds_mode: BoundsMode,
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
    let outcome = {
        let view = host.view();
        fast::classify(view, view.a11y()?, &stamp, bounds_mode)
    };
    match outcome {
        fast::FastOutcome::Unchanged => return None,
        fast::FastOutcome::UpdateDrawnGen(drawn_gen) => {
            if let Some(tree) = host.a11y_mut() {
                tree.drawn_gen = drawn_gen;
            }
            return None;
        }
        fast::FastOutcome::UpdateStampOnly => {
            if let Some(tree) = host.a11y_mut() {
                tree.stamp = Some(stamp);
            }
            return None;
        }
        _ => {}
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fast::reset_fast_stats();
    let is_fast = !matches!(outcome, fast::FastOutcome::FullOrIncremental);
    let mut suppressed_bounds = false;
    let result = match outcome {
        fast::FastOutcome::ScrolledOnly => {
            #[cfg(any(test, feature = "test-helpers"))]
            if let Some(tree) = host.a11y_mut() {
                tree.last_stats = cache::A11yWalkStats::default();
            }
            let (focus, revision) =
                scroll::scrolled_in_place(host, stamp, target, on_revision, out_delta)?;
            (focus, false, UpdateKind::ScrolledOnly, revision)
        }
        fast::FastOutcome::FocusOnly {
            prev_live_layout,
            deferred_geom,
        } => {
            suppressed_bounds = deferred_geom;
            fast::apply_focus_only(host, stamp, prev_live_layout, deferred_geom, target, on_revision)?
        }
        fast::FastOutcome::AnnounceOnly { deferred_geom } => {
            suppressed_bounds = deferred_geom;
            fast::apply_announce_only(host, stamp, deferred_geom, target, on_revision, out_delta)?
        }
        fast::FastOutcome::FullOrIncremental => {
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
            let defer_bounds = !full && !held && bounds_mode == BoundsMode::DeferInMotion;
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
                if defer_bounds
                    && fast::suppress_bounds_only_slots(
                        view,
                        tree,
                        &cache,
                        &outcome,
                        found,
                        &shared_guard,
                        &mut changed,
                    )
                {
                    suppressed_bounds = true;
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
                let defer_ok = fast::build_defer_ok(
                    view,
                    tree,
                    &cache,
                    &outcome,
                    &shared_guard,
                    &built,
                    defer_bounds,
                );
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
                            info,
                            TreeId::ROOT,
                            focus,
                            pass,
                            built.into_iter().map(|b| (b.id, b.node, b.print)),
                        );
                    },
                    &mut |a11y_tree, handler| {
                        let built = built_nodes.take();
                        a11y_tree.apply_full_with_prints(
                            info,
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
                                        push_owned_sub_ids(&mut sub_stack, &old.node);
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
                                    push_owned_sub_ids(&mut sub_stack, &entry.node);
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
                                        push_owned_sub_ids(&mut sub_stack, &entry.node);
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
                                                    push_owned_sub_ids(&mut sub_stack, &sub.node);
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
                                            push_owned_sub_ids(&mut sub_stack, &o.node);
                                        }
                                    }
                                    while let Some(k) = sub_stack.pop() {
                                        let kid = AkId(k);
                                        if let Some(o) = tx.entry(kid) {
                                            push_owned_sub_ids(&mut sub_stack, &o.node);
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
            #[cfg(any(test, feature = "test-helpers"))]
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
        }
        fast::FastOutcome::Unchanged
        | fast::FastOutcome::UpdateDrawnGen(_)
        | fast::FastOutcome::UpdateStampOnly => unreachable!(),
    };
    host.clear_a11y_commit_why();
    {
        let view = host.view();
        if let Some(tree) = view.a11y() {
            tree.last_observed_geom.set(Some(tree.observed_geom(view)));
        }
    }
    if !is_fast {
        let idle = !host.view().animating() && !host.view().motion_active();
        if let Some(tree) = host.a11y_mut() {
            tree.shrink_if_oversized(idle);
            tree.sync_gauge();
        }
    }
    #[cfg(any(test, feature = "test-helpers"))]
    fast::check_sent(host.view(), suppressed_bounds);
    Some(result)
}

fn push_owned_sub_ids(stack: &mut Vec<u64>, node: &AkNode) {
    stack.extend(node.children().iter().map(|c| c.0).filter(|&k| split_id(AkId(k)).1 != 0));
}