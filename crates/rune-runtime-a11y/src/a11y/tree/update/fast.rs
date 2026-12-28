//! Fast-path accessibility update classification (`focus_only`, `announce_only`,
//! `range_value_only`, `scrolled_only`, backed by `O(watched)` geometry fingerprinting to skip
//! full tree rebuilds) and lock-free pre-build `BoundsMode::DeferInMotion` slot suppression
//! (zero `SharedA11yTree` locks on the UI thread).

use std::sync::Arc;

use rune_a11y::{Affine, Node as AkNode, NodeId as AkId, Rect as AkRect, Role, UpdateKind};
use rune_runtime::a11y::batch::{
    A11yCommitBatch, BatchGeomPatch, BatchNode, PreparedBatch, RecycledBatchBufs,
    is_collapsed_bounds,
};

use super::super::super::key_index::Relations;
use super::super::super::semantic::SemanticRevision;
use super::super::super::{node, roles, text};
#[cfg(any(test, feature = "test-helpers"))]
use super::super::cache::A11yWalkStats;
use super::super::cache::{self, A11yWalkOutcome, WalkCache};
use super::super::stamp::Stamp;
use super::super::{
    A11yTree, ANNOUNCER, Changes, ROOT, Slot, TOOLTIP, WalkFlags, WalkView, element_id, focus_now,
    is_transform_container, lines_box_id, link_id, mix, rect, round, walk,
};
use super::emit::is_sticky_elem;
use super::{BoundsMode, SentSlotMeta};
use crate::a11y_ext::{SemanticHostA11yExt, SemanticViewA11yExt};
use crate::runtime::semantic::{SemanticHost, SemanticView};

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static LAST_PREBUILD_DEFERRED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LAST_GEOM_PATCHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LAST_ANNOUNCE_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LAST_RANGE_VALUE_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Number of changed slots skipped before `walk::build_with_deferred` on the last committed update.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn last_prebuild_deferred() -> usize {
    LAST_PREBUILD_DEFERRED.get()
}

/// Number of changed slots emitted as in-place `BatchGeomPatch`es on the last committed update.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn last_geom_patched() -> usize {
    LAST_GEOM_PATCHED.get()
}

/// Whether the last committed update took the `announce_only` fast path.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn last_announce_only() -> bool {
    LAST_ANNOUNCE_ONLY.get()
}

/// Whether the last committed update took the `range_value_only` fast path.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn last_range_value_only() -> bool {
    LAST_RANGE_VALUE_ONLY.get()
}

#[cfg(any(test, feature = "test-helpers"))]
pub(super) fn reset_fast_stats() {
    LAST_PREBUILD_DEFERRED.set(0);
    LAST_GEOM_PATCHED.set(0);
    LAST_ANNOUNCE_ONLY.set(false);
    LAST_RANGE_VALUE_ONLY.set(false);
}

pub(super) enum FastOutcome {
    Unchanged,
    UpdateDrawnGen(u64),
    UpdateStampOnly,
    ScrolledOnly,
    FocusOnly {
        prev_live_layout: u64,
        deferred_geom: bool,
    },
    AnnounceOnly {
        deferred_geom: bool,
    },
    RangeValueOnly,
    FullOrIncremental,
}

pub(super) enum RangeOutcome {
    Emitted(PreparedBatch),
    NoChange,
    Fallback,
}

/// Classifies a turn against `tree`'s last published stamp and geometry generations without
/// locking `SharedA11yTree`, reusing a precomputed `O(watched)` `live_geom_clean` result when
/// already evaluated by `paced_bounds_mode`.
pub(super) fn classify(
    view: SemanticView<'_>,
    tree: &A11yTree,
    stamp: &Stamp,
    bounds_mode: BoundsMode,
    mut live_geom_clean_cached: Option<bool>,
) -> FastOutcome {
    let flush_bounds = bounds_mode == BoundsMode::ForceFlush;
    let defer_mode = bounds_mode == BoundsMode::DeferInMotion;
    let drawn_gen = view.drawn_gen();
    let mut check_live_geom_clean =
        || *live_geom_clean_cached.get_or_insert_with(|| tree.cache.live_geom_clean(view));

    if !tree.full && !tree.held {
        if tree.stamp.as_ref() == Some(stamp) {
            if tree.drawn_gen == drawn_gen {
                return FastOutcome::Unchanged;
            }
            if !flush_bounds && check_live_geom_clean() {
                // `live_geom_watch` only covers `Live<T>` bindings, not spring/track motion.
                // Mark `tree.drawn_gen` stale (0) while spatial motion runs so a slide landing
                // before `animating` clears is not skipped by `UpdateStampOnly`.
                if !stamp.animating && tree.drawn_gen != 0 {
                    return FastOutcome::UpdateDrawnGen(drawn_gen);
                }
                if stamp.animating && (defer_mode || view.spatial_non_streaming_motion_active()) {
                    return if tree.drawn_gen == 0 { FastOutcome::Unchanged } else { FastOutcome::UpdateDrawnGen(0) };
                }
            }
        } else if tree
            .stamp
            .as_ref()
            .is_some_and(|s| s.matches_ignoring_animating(stamp))
            && tree.drawn_gen == drawn_gen
        {
            return FastOutcome::UpdateStampOnly;
        }
    }

    if flush_bounds || tree.full || tree.held {
        return FastOutcome::FullOrIncremental;
    }
    let Some(prev) = tree.stamp.as_ref() else {
        return FastOutcome::FullOrIncremental;
    };

    let live_geom_clean = check_live_geom_clean();
    let non_scroll_spatial = stamp.animating && {
        use crate::runtime::AnimSource as A;
        const MASK: u16 = A::TRACKS | A::GROWTH | A::SCALE_SETTLE | A::TEXT_FLIGHT;
        (view.anim_sources() & MASK) != 0
    };
    if tree.drawn_gen != 0
        && live_geom_clean
        && !non_scroll_spatial
        && (Stamp {
            scrolls: stamp.scrolls,
            text_fills: stamp.text_fills,
            ..prev.clone()
        }) == *stamp
    {
        return FastOutcome::ScrolledOnly;
    }

    let geom_clean_at_rest = tree.drawn_gen != 0 && tree.drawn_gen == drawn_gen && live_geom_clean;
    let allow_anim = defer_mode || geom_clean_at_rest;
    let nodes_match = tree.cache.matches_nodes_gen(view.nodes_gen());

    if nodes_match
        && (defer_mode || tree.drawn_gen != 0)
        && prev.focus != stamp.focus
        && !view.announcement().has_queued()
        && match view.link_focus() {
            Some(k) => view
                .focused_index()
                .and_then(|i| view.get_node(i))
                .is_some_and(|n| tree.contains_sent(link_id(n.id, k))),
            None => view.focused_index().is_none_or(|i| {
                view.get_node(i)
                    .is_some_and(|n| tree.contains_sent(element_id(n.id)))
            }),
        }
        && (defer_mode || live_geom_clean)
        && tree.cache.allows_focus_only(view, true)
    {
        let can_defer_live_layout = defer_mode
            && tree.scrollers.is_empty()
            && tree.long_fields.is_empty()
            && tree.sub_prints.is_empty();
        let expected = Stamp {
            focus: stamp.focus,
            animating: if allow_anim { stamp.animating } else { false },
            live_layout: if can_defer_live_layout {
                stamp.live_layout
            } else {
                prev.live_layout
            },
            ..prev.clone()
        };
        if (allow_anim || !prev.animating)
            && expected == *stamp
            && (defer_mode || !stamp.animating || tree.drawn_gen == drawn_gen)
        {
            let deferred_geom = defer_mode
                && (tree.drawn_gen == 0
                    || tree.drawn_gen != drawn_gen
                    || prev.live_layout != stamp.live_layout
                    || !live_geom_clean);
            return FastOutcome::FocusOnly {
                prev_live_layout: prev.live_layout,
                deferred_geom,
            };
        }
    }

    if nodes_match
        && (defer_mode || tree.drawn_gen != 0)
        && prev.announced != stamp.announced
        && (defer_mode || geom_clean_at_rest)
    {
        let expected = Stamp {
            announced: stamp.announced,
            animating: if allow_anim { stamp.animating } else { false },
            ..prev.clone()
        };
        if (allow_anim || !prev.animating)
            && expected == *stamp
            && tree.contains_sent(ROOT)
            && tree.contains_sent(ANNOUNCER)
        {
            let deferred_geom = defer_mode
                && (tree.drawn_gen == 0 || tree.drawn_gen != drawn_gen || !live_geom_clean);
            return FastOutcome::AnnounceOnly { deferred_geom };
        }
    }

    if nodes_match
        && geom_clean_at_rest
        && prev.live_texts != stamp.live_texts
        && prev.live_paint_texts == stamp.live_paint_texts
        && prev.exiting_len == 0
        && stamp.exiting_len == 0
        && !view.announcement().has_queued()
        && !view.has_dirty_range_overflow()
        && !view.dirty_range_nodes().is_empty()
        && tree.cache.allows_range_value_only(view, stamp)
    {
        let expected = Stamp {
            live_texts: stamp.live_texts,
            urgent_props: stamp.urgent_props,
            animating: stamp.animating,
            ..prev.clone()
        };
        if expected == *stamp {
            return FastOutcome::RangeValueOnly;
        }
    }

    FastOutcome::FullOrIncremental
}

/// Extracts a focus-only [`PreparedBatch`] without walking or rebuilding the tree, keeping
/// `tree.drawn_gen = 0` and preserving the prior `live_layout` stamp when geometry was deferred
/// under `BoundsMode::DeferInMotion`.
pub(super) fn prepare_focus_only(
    host: &mut SemanticHost<'_>,
    stamp: Stamp,
    prev_live_layout: u64,
    deferred_geom: bool,
    on_revision: &mut dyn FnMut(SemanticRevision),
) -> Option<PreparedBatch> {
    let (focus, focused_idx, drawn_gen) = {
        let view = host.view();
        (focus_now(view), view.focused_index(), view.drawn_gen())
    };
    let revision = host.next_semantic_revision();
    let shared = {
        let tree = host.a11y_mut()?;
        tree.cache.note_focus_only(focused_idx);
        tree.stamp = Some(if deferred_geom {
            Stamp {
                live_layout: prev_live_layout,
                ..stamp
            }
        } else {
            stamp
        });
        tree.drawn_gen = if deferred_geom { 0 } else { drawn_gen };
        tree.changes = Changes::default();
        tree.revision = revision;
        #[cfg(any(test, feature = "test-helpers"))]
        {
            tree.last_stats = A11yWalkStats {
                focus_only: true,
                ..Default::default()
            };
        }
        tree.shared.clone()
    };
    on_revision(revision);
    Some(PreparedBatch {
        batch: A11yCommitBatch::FocusOnly { focus },
        revision,
        focus,
        full: false,
        kind: UpdateKind::FocusOnly,
        shared,
        drawn_gen,
        had_defer_candidates: false,
        suppressed_bounds: deferred_geom,
        check_shrink: false,
    })
}

/// Extracts an announcement-only [`PreparedBatch`] updating only `ANNOUNCER` without walking or
/// rebuilding the tree, keeping `tree.drawn_gen = 0` when geometry was deferred under
/// `BoundsMode::DeferInMotion`.
pub(super) fn prepare_announce_only(
    host: &mut SemanticHost<'_>,
    stamp: Stamp,
    deferred_geom: bool,
    on_revision: &mut dyn FnMut(SemanticRevision),
) -> Option<PreparedBatch> {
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
        tree.drawn_gen = if deferred_geom { 0 } else { drawn_gen };
        tree.changes = Changes::default();
        tree.revision = revision;
        #[cfg(any(test, feature = "test-helpers"))]
        {
            tree.last_stats = A11yWalkStats::default();
            LAST_ANNOUNCE_ONLY.set(true);
        }
        (tree.shared.clone(), pass)
    };
    on_revision(revision);
    Some(PreparedBatch {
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
        suppressed_bounds: deferred_geom,
        check_shrink: false,
    })
}

struct BuiltRangeNode {
    slot_idx: usize,
    id: AkId,
    print: u64,
    node: AkNode,
}

/// Extracts an `O(dirty)` delta batch updating only dirty `Property::RangeValue` leaf elements
/// without walking unrelated siblings or locking `SharedA11yTree`. Validates and builds every
/// dirty node before mutating `A11yTree` or minting a revision, returning `Fallback` on any
/// ineligible, hidden, unmounted, secure, inert, relational, live-region, or non-leaf node.
pub(super) fn try_prepare_range_value_only(
    host: &mut SemanticHost<'_>,
    stamp: &Stamp,
    bufs: &mut RecycledBatchBufs,
    on_revision: &mut dyn FnMut(SemanticRevision),
) -> RangeOutcome {
    let (focus, drawn_gen, updates) = {
        let view = host.view();
        let Some(tree) = view.a11y() else {
            return RangeOutcome::Fallback;
        };
        let dirty = view.dirty_range_nodes();
        if dirty.is_empty() || view.has_dirty_range_overflow() {
            return RangeOutcome::Fallback;
        }
        let rels = Relations::lazy();
        let mut updates = Vec::with_capacity(dirty.len());
        for &node_id in dirty {
            let Some(i) = view.index_of_id(node_id) else {
                return RangeOutcome::Fallback;
            };
            let Some(n) = view.get_node(i) else {
                return RangeOutcome::Fallback;
            };
            if n.id != node_id
                || !view.scene_contains(node_id)
                || n.a11y.hidden
                || n.hidden()
                || n.vis.opacity <= 0.01
                || view.is_exiting(node_id)
                || crate::runtime::is_elided_inline_child_tree(view.tree(), view.geom(), i)
                || n.is_secure()
                || view.node_is_secure(i)
                || n.inert()
                || !view.allowed(i)
                || n.text_spec().is_some()
                || n.input.is_some()
                || n.vis.grid.is_some()
                || n.scroll.is_some()
                || view.is_caret_browsing_node(n)
                || n.selection_group()
                || cache::hash::node_has_relation(n)
            {
                return RangeOutcome::Fallback;
            }
            let Some(more) = n.a11y.more.as_deref() else {
                return RangeOutcome::Fallback;
            };
            if more.range.is_none()
                || more.proxy.clip
                || more.proxy.focused
                || more.proxy.modal
                || n.a11y.set().is_some()
                || more.list_start.is_some()
            {
                return RangeOutcome::Fallback;
            }
            let Some((slot_idx, slot, parent_role, content_print)) =
                tree.cache.range_leaf_slot(i, node_id)
            else {
                return RangeOutcome::Fallback;
            };
            if slot.live_sig.is_some()
                || slot.set_size.is_some()
                || slot.text_sub_print != 0
                || slot.walk.flags.has(WalkFlags::GONE)
                || slot.walk.flags.has(WalkFlags::MODAL_GONE)
                || slot.walk.flags.has(WalkFlags::SECURE)
                || slot.walk.flags.has(WalkFlags::IN_LEAF_CONTROL)
                || slot.role == Role::ListItem
                || slot.role == Role::Row
                || roles::ordered_set_item_in(slot.role, parent_role)
                || view.virtual_list(&n.path).is_some()
                || node::role(view, i) != Some(slot.role)
            {
                return RangeOutcome::Fallback;
            }
            let ak_id = slot.id;
            let Some(&old_print) = tree.sent_prints.get(&ak_id) else {
                return RangeOutcome::Fallback;
            };
            let Some(meta) = tree.sent_slot_meta.get(&ak_id.0) else {
                return RangeOutcome::Fallback;
            };
            if meta.role != slot.role
                || meta.has_lbox
                || meta.elem_kids_count != 0
                || tree.sub_prints.contains_key(&ak_id.0)
                || tree.sent_sub_children.contains_key(&ak_id.0)
                || tree.sent_prints.contains_key(&lines_box_id(node_id))
            {
                return RangeOutcome::Fallback;
            }
            let (node_print, text_sub_print) =
                node::print_with_sub(view, i, slot.role, &slot.walk, &rels);
            if text_sub_print != 0 {
                return RangeOutcome::Fallback;
            }
            // Matches walk::visit_node + Step 5 finalization for a childless slot with no set size.
            let new_print = mix(mix(mix(node_print, content_print), 0), 0);
            if new_print == old_print {
                continue;
            }
            let built = node::build_node(view, i, slot.role, &slot.walk, &rels);
            if !built.children().is_empty() {
                return RangeOutcome::Fallback;
            }
            updates.push(BuiltRangeNode {
                slot_idx,
                id: ak_id,
                print: new_print,
                node: built,
            });
        }
        (focus_now(view), view.drawn_gen(), updates)
    };
    if updates.is_empty() {
        let Some(tree) = host.a11y_mut() else {
            return RangeOutcome::Fallback;
        };
        tree.cache.note_range_value_only(stamp.live_texts);
        tree.stamp = Some(stamp.clone());
        tree.drawn_gen = drawn_gen;
        tree.changes = Changes::default();
        #[cfg(any(test, feature = "test-helpers"))]
        {
            tree.last_stats = A11yWalkStats::default();
            LAST_RANGE_VALUE_ONLY.set(true);
        }
        return RangeOutcome::NoChange;
    }
    let revision = host.next_semantic_revision();
    let (shared, pass, heap_bytes, batch_nodes) = {
        let Some(tree) = host.a11y_mut() else {
            return RangeOutcome::Fallback;
        };
        tree.pass = tree.pass.wrapping_add(1);
        let pass = tree.pass;
        let mut batch_nodes = bufs.take_nodes(updates.len());
        for u in updates {
            tree.sent_prints.insert(u.id, u.print);
            tree.sent_slot_meta
                .insert(u.id.0, SentSlotMeta::from_node(u.id, &u.node));
            tree.cache.note_range_slot_print(u.slot_idx, u.print);
            batch_nodes.push(BatchNode::plain(u.id, u.node, u.print));
        }
        tree.cache.note_range_value_only(stamp.live_texts);
        tree.stamp = Some(stamp.clone());
        tree.drawn_gen = drawn_gen;
        tree.changes = Changes::default();
        tree.revision = revision;
        #[cfg(any(test, feature = "test-helpers"))]
        {
            tree.last_stats = A11yWalkStats::default();
            LAST_RANGE_VALUE_ONLY.set(true);
        }
        let heap_bytes =
            procwatch::gauges_enabled().then(|| Arc::clone(&tree.shared_heap_bytes));
        (tree.shared.clone(), pass, heap_bytes, batch_nodes)
    };
    on_revision(revision);
    RangeOutcome::Emitted(PreparedBatch {
        batch: A11yCommitBatch::Delta {
            focus,
            pass,
            nodes: batch_nodes,
            geom_patches: Vec::new(),
            deferred_texts: Vec::new(),
            kept_boxes: Vec::new(),
            removed_top_ids: Vec::new(),
            shrink_if_oversized: false,
            heap_bytes,
            deferred_reconcile: None,
        },
        revision,
        focus,
        full: false,
        kind: UpdateKind::Incremental,
        shared,
        drawn_gen,
        had_defer_candidates: false,
        suppressed_bounds: false,
        check_shrink: false,
    })
}

fn populate_elem_kids(found: WalkView<'_>, elem_kids: &mut Vec<(u64, u32)>) {
    elem_kids.clear();
    elem_kids.resize(found.slots.len(), (0, 0));
    for &(parent, id) in found.kids {
        let entry = &mut elem_kids[parent];
        entry.0 = mix(entry.0, id.0);
        entry.1 += 1;
    }
}

/// Clears `changed[k]` for slots proven strictly bounds/transform-only against the UI-thread
/// `sent_slot_meta` mirror before `walk::build_with_scratch` runs so zero `AkNode`s or
/// `TextRun`s are allocated for sliding subtrees during mid-motion urgent flushes.
pub(super) fn suppress_bounds_only_slots(
    view: SemanticView<'_>,
    tree: &A11yTree,
    cache: &WalkCache,
    outcome: &A11yWalkOutcome,
    found: WalkView<'_>,
    changed: &mut [bool],
    elem_kids: &mut Vec<(u64, u32)>,
) -> bool {
    let mut kids_ready = false;
    let mut any_suppressed = false;
    #[cfg(any(test, feature = "test-helpers"))]
    let mut deferred_count = 0usize;
    for (k, s) in found.slots.iter().enumerate() {
        if !changed[k] {
            continue;
        }
        if !kids_ready && !found.kids.is_empty() {
            populate_elem_kids(found, elem_kids);
            kids_ready = true;
        }
        let expected_kids = if kids_ready { elem_kids[k] } else { (0, 0) };
        if classify_bounds_only_slot(view, tree, cache, outcome, found, s, expected_kids, false)
            .is_some()
        {
            changed[k] = false;
            any_suppressed = true;
            #[cfg(any(test, feature = "test-helpers"))]
            {
                deferred_count += 1;
            }
        }
    }
    elem_kids.clear();
    #[cfg(any(test, feature = "test-helpers"))]
    LAST_PREBUILD_DEFERRED.set(deferred_count);
    any_suppressed
}

/// Clears `changed[k]` and emits compact [`BatchGeomPatch`]es for slots proven strictly
/// bounds/transform-only under `BoundsMode::Emit` / `ForceFlush`, allowing collapsed-bounds
/// transitions because the patch is emitted rather than suppressed. Also returns indices into the
/// returned patch vector that belong to `found.sticky_nodes` so `emit::build_delta_batch` keeps
/// `sticky_geom` aligned.
#[allow(clippy::too_many_arguments)]
pub(super) fn collect_geom_patch_slots(
    view: SemanticView<'_>,
    tree: &A11yTree,
    cache: &WalkCache,
    outcome: &A11yWalkOutcome,
    found: WalkView<'_>,
    changed: &mut [bool],
    elem_kids: &mut Vec<(u64, u32)>,
    recycled_patches: &mut Vec<BatchGeomPatch>,
) -> (Vec<BatchGeomPatch>, Vec<u32>) {
    let dfs_map = cache.dfs_map();
    let mut kids_ready = false;
    let mut patches = Vec::new();
    let mut sticky_indices = Vec::new();
    for (k, s) in found.slots.iter().enumerate() {
        if !changed[k] {
            continue;
        }
        if !kids_ready && !found.kids.is_empty() {
            populate_elem_kids(found, elem_kids);
            kids_ready = true;
        }
        let expected_kids = if kids_ready { elem_kids[k] } else { (0, 0) };
        let Some((bounds, transform)) =
            classify_bounds_only_slot(view, tree, cache, outcome, found, s, expected_kids, true)
        else {
            continue;
        };
        changed[k] = false;
        let print = if tree.is_live_muted(s.id) { mix(s.print, 1) } else { s.print };
        if patches.is_empty() && recycled_patches.capacity() > 0 {
            patches = std::mem::take(recycled_patches);
            patches.clear();
        }
        if s.element.is_some_and(|i| is_sticky_elem(found.sticky_nodes, dfs_map, i)) {
            sticky_indices.push(patches.len() as u32);
        }
        patches.push(BatchGeomPatch {
            id: s.id,
            print,
            bounds,
            transform,
        });
    }
    elem_kids.clear();
    #[cfg(any(test, feature = "test-helpers"))]
    LAST_GEOM_PATCHED.set(patches.len());
    (patches, sticky_indices)
}

#[allow(clippy::too_many_arguments)]
fn classify_bounds_only_slot(
    view: SemanticView<'_>,
    tree: &A11yTree,
    cache: &WalkCache,
    outcome: &A11yWalkOutcome,
    found: WalkView<'_>,
    s: &Slot,
    expected_elem_kids: (u64, u32),
    allow_collapsed: bool,
) -> Option<(Option<AkRect>, Option<Affine>)> {
    if s.id == ROOT || s.id == ANNOUNCER || s.id == TOOLTIP {
        return None;
    }
    let i = s.element?;
    if s.walk.clip.is_some() || !cache.is_bounds_only_element(view, i, outcome) {
        return None;
    }
    let old = tree.sent_slot_meta.get(&s.id.0)?;
    if old.role != s.role || tree.live_sigs.get(&s.id.0).copied() != s.live_sig {
        return None;
    }
    if let Some((sz, _)) = s.set_size
        && old.size_of_set != Some(sz)
    {
        return None;
    }
    if !outcome.same_commits && roles::ordered_set_item_in(s.role, found.slots[s.walk.slot].role) {
        return None;
    }
    let n = view.node(i);
    if n.scroll.is_some()
        || n.help_cut
        || cache::hash::node_has_relation(n)
        || text::uses_long_field(view, i)
    {
        return None;
    }
    let has_proxy_actions = n.a11y.more.as_deref().is_some_and(|m| m.proxy.actions.is_some());
    let want_focus_action = view.can_focus(i) && !n.inert() && view.allowed(i);
    if (!has_proxy_actions && old.focus_action != want_focus_action)
        || (has_proxy_actions && s.role == Role::ListItem)
    {
        return None;
    }
    if old.has_lbox || (old.elem_kids_print, old.elem_kids_count) != expected_elem_kids {
        return None;
    }
    let d = view.drawn_at(i);
    let (mut new_shift, mut new_transform) = if is_transform_container(view, i, s.role, &s.walk) {
        let ox = f64::from(d[0]) + s.walk.shift[0];
        let oy = f64::from(d[1]) + s.walk.shift[1];
        let tf = (ox != 0.0 || oy != 0.0).then(|| Affine::translate((ox, oy)));
        ([-f64::from(d[0]), -f64::from(d[1])], tf)
    } else {
        (s.walk.shift, None)
    };
    if s.text_sub_print != 0 && text::line_cache::text_uses_local_origin(view, i, &s.walk, false) {
        let bx = round(f64::from(d[0]) + s.walk.shift[0]);
        let by = round(f64::from(d[1]) + s.walk.shift[1]);
        if bx != 0.0 || by != 0.0 {
            new_transform = Some(Affine::translate((bx, by)));
        }
        new_shift = [-f64::from(d[0]), -f64::from(d[1])];
    }
    let omit_bounds = n.a11y.more.as_deref().is_some_and(|m| m.proxy.omit_bounds);
    let new_bounds = (!omit_bounds).then(|| rect(d, new_shift));
    if old.bounds == new_bounds && old.transform == new_transform {
        return None;
    }
    if !allow_collapsed && (is_collapsed_bounds(old.bounds) || is_collapsed_bounds(new_bounds)) {
        return None;
    }
    let prev_sub = tree.sub_prints.get(&s.id.0).copied();
    let subs_ok = if s.text_sub_print == 0 {
        prev_sub.is_none()
    } else {
        prev_sub == Some(s.text_sub_print)
    };
    subs_ok.then_some((new_bounds, new_transform))
}

/// Computes lock-free post-build `defer_if_bounds_only` candidate flags for changed slots not
/// already skipped pre-build (for example scroll viewports, `El::a11y_clip` subtrees, or slots
/// evicted from `sent_slot_meta`).
pub(super) fn build_defer_candidates(
    view: SemanticView<'_>,
    tree: &A11yTree,
    cache: &WalkCache,
    outcome: &A11yWalkOutcome,
    built: &[walk::BuiltNode],
    defer_bounds: bool,
) -> Vec<bool> {
    if !defer_bounds {
        return Vec::new();
    }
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
                || !cache.is_bounds_only_element(view, i, outcome)
            {
                return false;
            }
            let old_live_sig = tree.live_sigs.get(&b.id.0).copied();
            old_live_sig == b.live_sig
                && (b.reused_subs
                    || (b.text_sub_print == 0 && !tree.sub_prints.contains_key(&b.id.0)))
        })
        .collect()
}
