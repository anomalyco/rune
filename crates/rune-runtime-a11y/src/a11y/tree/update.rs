//! Incremental accessibility updates: scrolled-only, focus-only, announce-only, and full-walk
//! extraction into `Send`able [`A11yCommitBatch`]es without locking [`SharedA11yTree`] on the UI
//! thread.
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
    A11yCommitBatch, DeferredTextPayload, PreparedBatch, RecycledBatchBufs,
};

use super::super::key_index::Relations;
use super::super::semantic::SemanticRevision;
use super::super::{node, text};
use super::stamp;
use super::{Changes, cache, lines_box_id, mix, scroll, tree_info, view_changed, walk};
use crate::a11y_ext::{SemanticHostA11yExt, SemanticViewA11yExt};
use crate::runtime::semantic::SemanticHost;

mod emit;
mod fast;

#[cfg(any(test, feature = "test-helpers"))]
use emit::check_sent;
pub(crate) use emit::{SentSlotMeta, is_sticky_elem};
use emit::{MirrorState, build_delta_batch, build_full_batch};

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub use fast::{
    last_announce_only, last_geom_patched, last_prebuild_deferred, last_range_value_only,
};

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
    let suppressed = prepared.suppressed_bounds || outcome.suppressed_bounds;
    if let Some(tree) = host.a11y_mut() {
        tree.shared = prepared.shared;
        tree.changes = outcome.changes;
        for (id, print) in outcome.committed_deferred_ids {
            tree.sent_prints.insert(id, print);
        }
        if prepared.had_defer_candidates && !suppressed {
            tree.drawn_gen = prepared.drawn_gen;
        }
        if prepared.check_shrink {
            tree.sync_gauge();
        }
    }
    #[cfg(any(test, feature = "test-helpers"))]
    check_sent(host.view(), suppressed);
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
    let mut bufs = RecycledBatchBufs::default();
    prepare_batch_with_bufs(host, bounds_mode, &mut bufs, on_revision)
}

/// Like [`prepare_batch`], drawing `Vec<BatchNode>` and `Vec<BatchGeomPatch>` backing buffers from
/// `bufs` (recycled from the off-thread `rune-a11y` worker) and leaving any unused buffers inside
/// `bufs`.
#[doc(hidden)]
pub fn prepare_batch_with_bufs(
    host: &mut SemanticHost<'_>,
    bounds_mode: BoundsMode,
    bufs: &mut RecycledBatchBufs,
    on_revision: &mut dyn FnMut(SemanticRevision),
) -> Option<PreparedBatch> {
    let paced_geom = {
        let view = host.view();
        let paced = view.a11y().and_then(|t| t.pending_paced_geom.take());
        if view.a11y().is_none()
            || view_changed(view)
            || view.drawn().len() != view.slot_cap()
            || view.is_empty()
        {
            return None;
        }
        paced
    };
    let reconciled = host
        .a11y()
        .map(|t| t.deferred_reconcile.drain())
        .unwrap_or_default();
    if !reconciled.is_empty()
        && let Some(tree) = host.a11y_mut()
    {
        for id in reconciled {
            tree.sent_prints.remove(&id);
            tree.sent_slot_meta.remove(&id.0);
        }
        tree.stamp = None;
        tree.drawn_gen = 0;
        tree.last_observed_geom.set(None);
    }
    if !host.a11y().is_some_and(|t| t.held) {
        host.announcement_mut().advance_if_delivered();
    }
    let stamp = stamp::compute(host);
    let outcome = {
        let view = host.view();
        fast::classify(
            view,
            view.a11y()?,
            &stamp,
            bounds_mode,
            paced_geom.map(|(_, clean)| clean),
        )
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

    let mut full_walk = matches!(outcome, fast::FastOutcome::FullOrIncremental);
    let is_range_only = matches!(outcome, fast::FastOutcome::RangeValueOnly);
    let prepared = match outcome {
        fast::FastOutcome::ScrolledOnly => {
            #[cfg(any(test, feature = "test-helpers"))]
            if let Some(tree) = host.a11y_mut() {
                tree.last_stats = cache::A11yWalkStats::default();
            }
            scroll::prepare_scroll_batch(host, stamp, on_revision)?
        }
        fast::FastOutcome::FocusOnly {
            prev_live_layout,
            deferred_geom,
        } => fast::prepare_focus_only(host, stamp, prev_live_layout, deferred_geom, on_revision)?,
        fast::FastOutcome::AnnounceOnly { deferred_geom } => {
            fast::prepare_announce_only(host, stamp, deferred_geom, on_revision)?
        }
        fast::FastOutcome::RangeValueOnly => {
            match fast::try_prepare_range_value_only(host, &stamp, bufs, on_revision) {
                fast::RangeOutcome::Emitted(batch) => batch,
                fast::RangeOutcome::NoChange => {
                    host.clear_dirty_range_nodes();
                    host.clear_a11y_commit_why();
                    let view = host.view();
                    if let Some(tree) = view.a11y() {
                        tree.last_observed_geom
                            .set(Some(tree.observed_geom_stored(view)));
                    }
                    return None;
                }
                fast::RangeOutcome::Fallback => {
                    full_walk = true;
                    prepare_full_or_incremental(host, stamp, bounds_mode, bufs, on_revision)?
                }
            }
        }
        fast::FastOutcome::FullOrIncremental => {
            prepare_full_or_incremental(host, stamp, bounds_mode, bufs, on_revision)?
        }
        fast::FastOutcome::Unchanged
        | fast::FastOutcome::UpdateDrawnGen(_)
        | fast::FastOutcome::UpdateStampOnly => unreachable!(),
    };

    if full_walk || is_range_only {
        host.clear_dirty_range_nodes();
    }
    host.clear_a11y_commit_why();
    {
        let view = host.view();
        if let Some(tree) = view.a11y() {
            let obs = if full_walk || is_range_only {
                tree.observed_geom_stored(view)
            } else {
                paced_geom
                    .map(|(obs, _)| obs)
                    .unwrap_or_else(|| tree.observed_geom_with_clean(view).0)
            };
            tree.last_observed_geom.set(Some(obs));
        }
    }
    if prepared.check_shrink {
        let idle = !host.view().animating() && !host.view().motion_active();
        if let Some(tree) = host.a11y_mut() {
            tree.shrink_if_oversized(idle);
            tree.sync_gauge();
        }
    }
    Some(prepared)
}

fn prepare_full_or_incremental(
    host: &mut SemanticHost<'_>,
    stamp: stamp::Stamp,
    bounds_mode: BoundsMode,
    bufs: &mut RecycledBatchBufs,
    on_revision: &mut dyn FnMut(SemanticRevision),
) -> Option<PreparedBatch> {
    let modal_mask = node::modal_mask(host.view());
    let (
        full,
        held,
        mut cache,
        key_index,
        mut changed,
        mut kept_boxes,
        mut sub_stack,
        mut build_scratch,
        mut scroll_rels,
        mut scroll_rels_heap_bytes,
    ) = {
        let tree = host.a11y_mut()?;
        (
            tree.full,
            tree.held,
            std::mem::take(&mut tree.cache),
            std::mem::take(&mut tree.key_index),
            std::mem::take(&mut tree.changed_scratch),
            std::mem::take(&mut tree.kept_boxes_scratch),
            std::mem::take(&mut tree.sub_stack),
            std::mem::take(&mut tree.build_scratch),
            std::mem::take(&mut tree.scroll_rels),
            std::mem::take(&mut tree.scroll_rels_heap_bytes),
        )
    };
    let rels = Relations::with_modal_mask_and_cache(modal_mask.as_ref(), key_index);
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
    let dfs_map = cache.dfs_map();
    debug_assert!(
        found
            .sticky_nodes
            .iter()
            .all(|&(si, _)| dfs_map.dfs_of(si).is_some())
            && found
                .sticky_nodes
                .windows(2)
                .all(|w| dfs_map.dfs_of(w[0].0) < dfs_map.dfs_of(w[1].0)),
        "walk_cached sticky_nodes must stay strictly sorted by DFS index"
    );
    let hold = full && host.view().announcement().recent();
    host.a11y_mut()?.sync_modal_live(found, full, &mut build_scratch.modal_keep);
    let defer_bounds = !full && !held && bounds_mode == BoundsMode::DeferInMotion;
    let patch_bounds =
        !full && !held && matches!(bounds_mode, BoundsMode::Emit | BoundsMode::ForceFlush);
    let mut deferred_texts: Vec<Option<DeferredTextPayload>> = Vec::new();
    let (nodes, defer_candidates, prebuild_suppressed, geom_patches, sticky_geom_patches) = {
        let view = host.view();
        let tree = view.a11y()?;
        changed.clear();
        changed.reserve(found.slots.len());
        let has_live_modal = !tree.live_modal.is_empty();
        for (k, s) in found.slots.iter().enumerate() {
            let print = if has_live_modal && tree.is_live_muted(s.id) {
                mix(s.print, 1)
            } else {
                s.print
            };
            changed.push(
                full || (held && k == 0)
                    || tree.sent_prints.get(&s.id).is_none_or(|&old| old != print),
            );
        }
        let (prebuild_suppressed, geom_patches, sticky_geom_patches) = if defer_bounds {
            (
                fast::suppress_bounds_only_slots(
                    view,
                    tree,
                    &cache,
                    &outcome,
                    found,
                    &mut changed,
                    &mut build_scratch.elem_kids,
                ),
                Vec::new(),
                Vec::new(),
            )
        } else if patch_bounds {
            let (patches, sticky) = fast::collect_geom_patch_slots(
                view,
                tree,
                &cache,
                &outcome,
                found,
                &mut changed,
                &mut build_scratch.elem_kids,
                &mut bufs.geom_patches,
            );
            (false, patches, sticky)
        } else {
            (false, Vec::new(), Vec::new())
        };
        let mut built = walk::build_with_scratch(
            view,
            found,
            &changed,
            &tree.name,
            hold,
            &rels,
            !full,
            Some(&mut deferred_texts),
            &mut build_scratch,
        );
        kept_boxes.clear();
        for &(i, w, box_print) in found.long_fields {
            let box_id = lines_box_id(view.node(i).id);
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
                    || is_sticky_elem(found.sticky_nodes, dfs_map, i);
                if !keep {
                    scroll_rels_heap_bytes -= rel.heap_bytes();
                }
                keep
            });
        }
        let defer_candidates =
            fast::build_defer_candidates(view, tree, &cache, &outcome, &built, defer_bounds);
        (built, defer_candidates, prebuild_suppressed, geom_patches, sticky_geom_patches)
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
                sent_slot_meta: std::mem::take(&mut tree.sent_slot_meta),
                sent_text_hashes: std::mem::take(&mut tree.sent_text_hashes),
                sticky_geom: std::mem::take(&mut tree.sticky_geom),
            },
            Arc::clone(&tree.shared_heap_bytes),
            Arc::clone(&tree.deferred_reconcile),
        )
    };
    let heap_bytes = procwatch::gauges_enabled().then_some(heap_bytes_slot);
    let (batch, had_defer_candidates) = {
        let view = host.view();
        if full {
            (
                build_full_batch(
                    &mut mirror,
                    view,
                    found,
                    dfs_map,
                    nodes,
                    deferred_texts,
                    pass,
                    heap_bytes,
                    bufs,
                ),
                false,
            )
        } else {
            let root_changed = changed.first().copied().unwrap_or(false);
            build_delta_batch(
                &mut mirror,
                view,
                found,
                dfs_map,
                cache.prev_walk_slots(),
                root_changed,
                nodes,
                geom_patches,
                &sticky_geom_patches,
                &defer_candidates,
                deferred_texts,
                &kept_boxes,
                &mut sub_stack,
                &mut build_scratch.live_slots,
                &mut build_scratch.remove_stack,
                pass,
                heap_bytes,
                Some(deferred_reconcile_slot),
                bufs,
            )
        }
    };

    {
        let tree = host.a11y_mut()?;
        tree.top_count = mirror.top_count;
        tree.sub_prints = mirror.sub_prints;
        tree.live_sigs = mirror.live_sigs;
        tree.sent_prints = mirror.sent_prints;
        tree.sent_top_ids = mirror.sent_top_ids;
        tree.sent_sub_children = mirror.sent_sub_children;
        tree.sent_slot_meta = mirror.sent_slot_meta;
        tree.sent_text_hashes = mirror.sent_text_hashes;
        tree.sticky_geom = mirror.sticky_geom;
        tree.stamp = Some(stamp);
        tree.drawn_gen = if had_defer_candidates || prebuild_suppressed {
            0
        } else {
            drawn_gen
        };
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
        tree.key_index = rels.into_cache();
        tree.scroll_rels = scroll_rels;
        tree.scroll_rels_heap_bytes = scroll_rels_heap_bytes;
        tree.changed_scratch = changed;
        tree.kept_boxes_scratch = kept_boxes;
        tree.sub_stack = sub_stack;
        tree.build_scratch = build_scratch;
    }
    on_revision(revision);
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
        suppressed_bounds: prebuild_suppressed,
        check_shrink: true,
    })
}
