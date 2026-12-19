//! Incremental accessibility updates: scrolled-only, focus-only, and full-walk extraction into
//! `Send`able [`A11yCommitBatch`]es without locking [`SharedA11yTree`] on the UI thread.
//!
//! Headless and mobile callers (`AccessibilityLink::service`, `Runtime::a11y_update`,
//! `sync_in_place`, iOS/Android, and `CHECK_SENT`) commit the batch synchronously in-thread via
//! [`TreeCommitTarget`] / [`HeadlessCommitTarget`]. Desktop hosts submit the batch to the lazy
//! off-thread `rune-a11y` worker via [`prepare_batch`].

use std::sync::Arc;

use rune_a11y::{
    A11yTree as CanonicalTree, BridgeChangeHandler, Node as AkNode, NodeId as AkId,
    NoopChangeHandler, SharedA11yTree, TreeId, TreeUpdate, UpdateKind,
};
use rune_runtime::a11y::batch::{
    A11yCommitBatch, DeferredTextPayload, PreparedBatch, is_collapsed_bounds,
};

use super::super::key_index::Relations;
use super::super::semantic::SemanticRevision;
use super::super::{node, text};
use super::stamp::{self, Stamp};
use super::{
    ANNOUNCER, Changes, ROOT, TOOLTIP, cache, focus_now, lines_box_id, link_id, mix, scroll,
    tree_info, view_changed, walk,
};
use crate::a11y_ext::{SemanticHostA11yExt, SemanticViewA11yExt};
use crate::runtime::semantic::SemanticHost;

mod emit;

#[cfg(any(test, feature = "test-helpers"))]
use emit::check_sent;
use emit::{MirrorState, build_delta_batch, build_full_batch};

#[doc(hidden)]
pub use crate::runtime::semantic::hooks::BoundsMode;

#[doc(hidden)]
pub use crate::runtime::semantic::host_bridge::TreeCommitTarget;

/// Synchronous in-thread [`TreeCommitTarget`] used by headless callers (`update_with_revision`,
/// `AccessibilityLink::service`, `Runtime::a11y_update`) so tests remain 100% deterministic.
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

fn commit_prepared_sync(
    host: &mut SemanticHost<'_>,
    mut prepared: PreparedBatch,
    target: &mut dyn TreeCommitTarget,
    out_delta: Option<&mut Vec<(AkId, AkNode)>>,
) -> (AkId, bool, UpdateKind, SemanticRevision) {
    if let A11yCommitBatch::Delta { deferred_reconcile, .. } = &mut prepared.batch {
        // Synchronous callers apply `outcome.committed_deferred_ids` directly below.
        *deferred_reconcile = None;
    }
    let outcome = prepared
        .batch
        .commit_to_target(&mut prepared.shared, target, out_delta);
    if let Some(tree) = host.a11y_mut() {
        tree.shared = prepared.shared;
        tree.changes = outcome.changes;
        for (id, print) in outcome.committed_deferred_ids {
            tree.sent_prints.insert(id, print);
        }
        if prepared.had_defer_candidates && !outcome.suppressed_bounds {
            tree.drawn_gen = prepared.drawn_gen;
        }
        if prepared.check_shrink {
            tree.sync_gauge();
        }
    }
    #[cfg(any(test, feature = "test-helpers"))]
    check_sent(host.view(), outcome.suppressed_bounds);
    (
        prepared.focus,
        prepared.full,
        prepared.kind,
        prepared.revision,
    )
}

/// Applies the turn's accessibility changes synchronously into the shared canonical
/// [`CanonicalTree`] through `target`, returning the monotonic [`SemanticRevision`] assigned to
/// this emission (or `None` on an unchanged turn).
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
#[doc(hidden)]
pub fn sync_in_place(
    host: &mut SemanticHost<'_>,
    bounds_mode: BoundsMode,
    target: &mut dyn TreeCommitTarget,
    on_revision: &mut dyn FnMut(SemanticRevision),
) -> Option<SemanticRevision> {
    let prepared = prepare_batch(host, bounds_mode, on_revision)?;
    let (_, _, _, rev) = commit_prepared_sync(host, prepared, target, None);
    Some(rev)
}

/// Builds the incremental or full [`TreeUpdate`] for headless callers (`AccessibilityLink::service`,
/// `Runtime::a11y_update`, tests) paired with its monotonic [`SemanticRevision`], or `None` on an
/// unchanged turn.
#[doc(hidden)]
pub fn update_with_revision(
    host: &mut SemanticHost<'_>,
    bounds_mode: BoundsMode,
) -> Option<(TreeUpdate, SemanticRevision)> {
    let prepared = prepare_batch(host, bounds_mode, &mut |_| {})?;
    let mut out_nodes = Vec::new();
    let mut target = HeadlessCommitTarget;
    let (focus, full, kind, revision) =
        commit_prepared_sync(host, prepared, &mut target, Some(&mut out_nodes));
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

/// Extracts the turn's accessibility changes into a `Send`able [`PreparedBatch`] without ever
/// locking [`SharedA11yTree`], invoking `on_revision` with the freshly minted monotonic
/// [`SemanticRevision`] before returning.
#[doc(hidden)]
pub fn prepare_batch(
    host: &mut SemanticHost<'_>,
    bounds_mode: BoundsMode,
    on_revision: &mut dyn FnMut(SemanticRevision),
) -> Option<PreparedBatch> {
    let flush_bounds = bounds_mode == BoundsMode::ForceFlush;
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
    let reconciled = host
        .a11y()
        .map(|t| t.deferred_reconcile.drain())
        .unwrap_or_default();
    if !reconciled.is_empty()
        && let Some(tree) = host.a11y_mut()
    {
        for id in reconciled {
            tree.sent_prints.remove(&id);
        }
        tree.stamp = None;
        tree.drawn_gen = 0;
    }
    if !host.a11y().is_some_and(|t| t.held) {
        host.announcement_mut().advance_if_delivered();
    }
    let stamp = stamp::compute(host);
    let mut animating_only_unchanged = false;
    let mut live_clean_drawn_gen = None;
    let (scrolled_only, focus_only, announce_only) = {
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
            (false, false, false)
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
            let announce_only = !flush_bounds
                && !scrolled_only
                && !focus_only
                && !tree.full
                && !tree.held
                && tree.drawn_gen != 0
                && tree.drawn_gen == view.drawn_gen()
                && !stamp.animating
                && tree.cache.matches_nodes_gen(view.nodes_gen())
                && tree.contains_sent(ANNOUNCER)
                && tree.stamp.as_ref().is_some_and(|s| {
                    !s.animating
                        && s.announced != stamp.announced
                        && Stamp {
                            announced: stamp.announced,
                            ..s.clone()
                        } == stamp
                });
            (scrolled_only, focus_only, announce_only)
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

    if scrolled_only {
        #[cfg(any(test, feature = "test-helpers"))]
        if let Some(tree) = host.a11y_mut() {
            tree.last_stats = cache::A11yWalkStats::default();
        }
        let prepared = scroll::prepare_scroll_batch(host, stamp, on_revision)?;
        host.clear_a11y_commit_why();
        return Some(prepared);
    }

    if focus_only {
        let (focus, focused_idx, drawn_gen) = {
            let view = host.view();
            (focus_now(view), view.focused_index(), view.drawn_gen())
        };
        let revision = host.next_semantic_revision();
        let shared = {
            let tree = host.a11y_mut()?;
            tree.cache.note_focus_only(focused_idx);
            tree.stamp = Some(stamp);
            tree.drawn_gen = drawn_gen;
            tree.changes = Changes::default();
            tree.revision = revision;
            #[cfg(any(test, feature = "test-helpers"))]
            {
                tree.last_stats = cache::A11yWalkStats {
                    focus_only: true,
                    ..Default::default()
                };
            }
            tree.shared.clone()
        };
        on_revision(revision);
        host.clear_a11y_commit_why();
        return Some(PreparedBatch {
            batch: A11yCommitBatch::FocusOnly { focus },
            revision,
            focus,
            full: false,
            kind: UpdateKind::FocusOnly,
            shared,
            drawn_gen,
            had_defer_candidates: false,
            check_shrink: false,
        });
    }

    if announce_only {
        let (focus, drawn_gen, ann_print, announcer) = {
            let view = host.view();
            (
                focus_now(view),
                view.drawn_gen(),
                walk::root_print(view),
                walk::build_announcer_node(view, false),
            )
        };
        host.announcement_mut().mark_delivered();
        if host.view().announcement().has_queued() {
            host.schedule_immediate_wake();
        }
        let revision = host.next_semantic_revision();
        let (shared, pass) = {
            let tree = host.a11y_mut()?;
            tree.pass = tree.pass.wrapping_add(1);
            let pass = tree.pass;
            tree.sent_prints.insert(ANNOUNCER, ann_print);
            tree.stamp = Some(stamp);
            tree.changes = Changes::default();
            tree.revision = revision;
            #[cfg(any(test, feature = "test-helpers"))]
            {
                tree.last_stats = cache::A11yWalkStats::default();
            }
            (tree.shared.clone(), pass)
        };
        on_revision(revision);
        host.clear_a11y_commit_why();
        return Some(PreparedBatch {
            batch: A11yCommitBatch::AnnounceOnly {
                focus,
                pass,
                print: ann_print,
                announcer,
            },
            revision,
            focus,
            full: false,
            kind: UpdateKind::Incremental,
            shared,
            drawn_gen,
            had_defer_candidates: false,
            check_shrink: false,
        });
    }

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
    let outcome = cache::walk_cached(
        host.view(),
        modal_mask.as_ref(),
        &rels,
        &mut cache,
        full,
        stamp.caret_sel,
    );
    host.note_a11y_walk_gen(host.view().nodes_gen());
    let found = cache.as_view();
    let hold = full && host.view().announcement().recent();
    host.a11y_mut()?.sync_modal_live(found, full);
    let mut deferred_texts: Vec<Option<DeferredTextPayload>> = Vec::new();
    let (nodes, defer_candidates) = {
        let view = host.view();
        let tree = view.a11y()?;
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
                    || tree.sent_prints.get(&s.id).is_none_or(|&old| old != print),
            );
        }
        let mut built = walk::build_with_deferred(
            view,
            found,
            &changed,
            &tree.name,
            hold,
            &rels,
            !full,
            Some(&mut deferred_texts),
        );
        kept_boxes.clear();
        let rt_nodes = view.nodes();
        for &(i, w, box_print) in found.long_fields {
            let box_id = lines_box_id(rt_nodes[i].id);
            if full
                || tree
                    .sent_prints
                    .get(&box_id)
                    .is_none_or(|&old| old != box_print)
            {
                for (id, bnode) in text::build_lines_box(view, i, &w) {
                    built.push(walk::BuiltNode::plain(id, bnode, box_print));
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
        let defer_bounds = !full
            && !held
            && bounds_mode == BoundsMode::DeferInMotion
            && view.non_streaming_motion_active();
        let defer_candidates: Vec<bool> = if defer_bounds {
            built
                .iter()
                .map(|b| {
                    if b.id == ROOT
                        || b.id == ANNOUNCER
                        || b.id == TOOLTIP
                        || is_collapsed_bounds(b.node.bounds())
                    {
                        return false;
                    }
                    let Some(i) = b.element else { return false };
                    if !tree.sent_prints.contains_key(&b.id)
                        || !cache.is_bounds_only_element(view, i, &outcome)
                    {
                        return false;
                    }
                    let old_live_sig = tree.live_sigs.get(&b.id.0).copied();
                    old_live_sig == b.live_sig
                        && (b.reused_subs
                            || (b.text_sub_print == 0 && !tree.sub_prints.contains_key(&b.id.0)))
                })
                .collect()
        } else {
            Vec::new()
        };
        (built, defer_candidates)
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
    let (shared, pass, mut mirror, heap_bytes_slot, deferred_reconcile_slot) = {
        let tree = host.a11y_mut()?;
        tree.pass = tree.pass.wrapping_add(1);
        (
            tree.shared.clone(),
            tree.pass,
            MirrorState {
                top_count: tree.top_count,
                sub_prints: std::mem::take(&mut tree.sub_prints),
                live_sigs: std::mem::take(&mut tree.live_sigs),
                sent_prints: std::mem::take(&mut tree.sent_prints),
                sent_top_ids: std::mem::take(&mut tree.sent_top_ids),
                sent_sub_children: std::mem::take(&mut tree.sent_sub_children),
                sticky_geom: std::mem::take(&mut tree.sticky_geom),
            },
            Arc::clone(&tree.shared_heap_bytes),
            Arc::clone(&tree.deferred_reconcile),
        )
    };
    let heap_bytes = procwatch::gauges_enabled().then_some(heap_bytes_slot);
    let (batch, had_defer_candidates) = if full {
        (
            build_full_batch(&mut mirror, found, nodes, deferred_texts, pass, heap_bytes),
            false,
        )
    } else {
        let root_changed = changed.first().copied().unwrap_or(false);
        build_delta_batch(
            &mut mirror,
            found,
            cache.prev_walk_slots(),
            root_changed,
            nodes,
            &defer_candidates,
            deferred_texts,
            &kept_boxes,
            &mut sub_stack,
            pass,
            heap_bytes,
            Some(deferred_reconcile_slot),
        )
    };

    {
        let tree = host.a11y_mut()?;
        tree.top_count = mirror.top_count;
        tree.sub_prints = mirror.sub_prints;
        tree.live_sigs = mirror.live_sigs;
        tree.sent_prints = mirror.sent_prints;
        tree.sent_top_ids = mirror.sent_top_ids;
        tree.sent_sub_children = mirror.sent_sub_children;
        tree.sticky_geom = mirror.sticky_geom;
        tree.stamp = Some(stamp);
        tree.drawn_gen = if had_defer_candidates { 0 } else { drawn_gen };
        tree.full = false;
        tree.held = hold;
        tree.changes = Changes {
            structure: full,
            moved: false,
        };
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
    }
    on_revision(revision);
    host.clear_a11y_commit_why();
    let idle = !host.view().animating() && !host.view().motion_active();
    if let Some(tree) = host.a11y_mut() {
        tree.shrink_if_oversized(idle);
        tree.sync_gauge();
    }
    Some(PreparedBatch {
        batch,
        revision,
        focus,
        full,
        kind: if full {
            UpdateKind::Full
        } else {
            UpdateKind::Incremental
        },
        shared,
        drawn_gen,
        had_defer_candidates,
        check_shrink: true,
    })
}