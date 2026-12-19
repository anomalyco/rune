//! `O(1)` accessibility update classification (`focus_only`, `announce_only`, `scrolled_only`)
//! and pre-build `BoundsMode::DeferInMotion` slot suppression.

use rune_a11y::{
    A11yTree as CanonicalTree, Affine, DetachMode, Live, Node as AkNode, NodeId as AkId,
    Rect as AkRect, Role, UpdateKind,
};

use super::super::super::semantic::SemanticRevision;
use super::super::super::{roles, text};
use super::super::cache::{A11yWalkOutcome, WalkCache};
use super::super::stamp::Stamp;
use super::super::{
    A11yTree, ANNOUNCER, Changes, ROOT, Slot, TOOLTIP, WalkView, focus_now,
    is_transform_container, lines_box_id, link_id, mix, rect, split_id, walk,
};
#[cfg(any(test, feature = "test-helpers"))]
use super::super::cache::A11yWalkStats;
#[cfg(any(test, feature = "test-helpers"))]
use super::super::{CHECK_SENT, accessibility_tree, is_top_sent_id};
use super::{BoundsMode, TreeCommitTarget};
use crate::a11y_ext::{SemanticHostA11yExt, SemanticViewA11yExt};
use crate::runtime::semantic::{SemanticHost, SemanticView};

#[cfg(any(test, feature = "test-helpers"))]
thread_local! {
    static LAST_PREBUILD_DEFERRED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LAST_ANNOUNCE_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Number of changed slots skipped before `walk::build_with_reuse` on the last committed update.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn last_prebuild_deferred() -> usize {
    LAST_PREBUILD_DEFERRED.get()
}

/// Whether the last committed update took the `O(1)` `announce_only` fast path.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn last_announce_only() -> bool {
    LAST_ANNOUNCE_ONLY.get()
}

#[cfg(any(test, feature = "test-helpers"))]
pub(super) fn reset_fast_stats() {
    LAST_PREBUILD_DEFERRED.set(0);
    LAST_ANNOUNCE_ONLY.set(false);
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
    FullOrIncremental,
}

/// Classifies a turn against `tree`'s last published stamp and geometry generations.
pub(super) fn classify(
    view: SemanticView<'_>,
    tree: &A11yTree,
    stamp: &Stamp,
    bounds_mode: BoundsMode,
) -> FastOutcome {
    let flush_bounds = bounds_mode == BoundsMode::ForceFlush;
    let defer_mode = bounds_mode == BoundsMode::DeferInMotion;
    let drawn_gen = view.drawn_gen();

    if !tree.full && !tree.held {
        if tree.stamp.as_ref() == Some(stamp) {
            if tree.drawn_gen == drawn_gen {
                return FastOutcome::Unchanged;
            }
            if !flush_bounds && tree.drawn_gen != 0 && tree.cache.live_geom_clean(view) {
                return FastOutcome::UpdateDrawnGen(drawn_gen);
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

    let live_geom_clean = tree.cache.live_geom_clean(view);
    if tree.drawn_gen != 0
        && live_geom_clean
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
        && view.link_focus().is_none_or(|k| {
            view.focused_index()
                .is_some_and(|i| tree.contains_sent(link_id(view.nodes()[i].id, k)))
        })
        && tree.cache.allows_focus_only(view)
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
                    || prev.live_layout != stamp.live_layout);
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
            && {
                let shared = tree.shared.read();
                shared.contains_node(ROOT) && shared.contains_node(ANNOUNCER)
            }
        {
            let deferred_geom = defer_mode
                && (tree.drawn_gen == 0 || tree.drawn_gen != drawn_gen || !live_geom_clean);
            return FastOutcome::AnnounceOnly { deferred_geom };
        }
    }

    FastOutcome::FullOrIncremental
}

/// Applies an `O(1)` focus-only update, keeping `tree.drawn_gen = 0` and preserving the prior
/// `live_layout` stamp when geometry was deferred under `BoundsMode::DeferInMotion`.
pub(super) fn apply_focus_only(
    host: &mut SemanticHost<'_>,
    stamp: Stamp,
    prev_live_layout: u64,
    deferred_geom: bool,
    target: &mut dyn TreeCommitTarget,
    on_revision: &mut dyn FnMut(SemanticRevision),
) -> Option<(AkId, bool, UpdateKind, SemanticRevision)> {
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
    Some((focus, false, UpdateKind::FocusOnly, revision))
}

/// Applies an `O(1)` announcement-only update touching only `ROOT`'s stored print and
/// `ANNOUNCER`'s node entry, keeping `tree.drawn_gen = 0` when geometry was deferred.
pub(super) fn apply_announce_only(
    host: &mut SemanticHost<'_>,
    stamp: Stamp,
    deferred_geom: bool,
    target: &mut dyn TreeCommitTarget,
    on_revision: &mut dyn FnMut(SemanticRevision),
    mut out_delta: Option<&mut Vec<(AkId, AkNode)>>,
) -> Option<(AkId, bool, UpdateKind, SemanticRevision)> {
    let (focus, drawn_gen, ann_node, next_root_print, mut shared, pass) = {
        let view = host.view();
        let tree = view.a11y()?;
        let shared_guard = tree.shared.read();
        let old_root = shared_guard.entry(ROOT)?;
        let kid_print = old_root
            .node
            .children()
            .iter()
            .copied()
            .filter(|&id| id != TOOLTIP && id != ANNOUNCER)
            .fold(0u64, |h, id| mix(h, id.0));
        let next_root_print = mix(
            mix(walk::root_print(view), kid_print),
            old_root.node.size_of_set().map_or(0, |n| n as u64 + 1),
        );
        let mut ann_node = AkNode::new(Role::Status);
        let (words, how) = view.announcement().words().unwrap_or_default();
        if !words.is_empty() {
            ann_node.set_label(words);
        }
        ann_node.set_live(if how == crate::LiveRegion::Assertive {
            Live::Assertive
        } else {
            Live::Polite
        });
        ann_node.set_bounds(AkRect {
            x0: 0.0,
            y0: 0.0,
            x1: 1.0,
            y1: 1.0,
        });
        drop(shared_guard);
        (
            focus_now(view),
            view.drawn_gen(),
            ann_node,
            next_root_print,
            tree.shared.clone(),
            tree.pass,
        )
    };
    host.announcement_mut().mark_delivered();
    if host.view().announcement().has_queued() {
        host.schedule_immediate_wake();
    }
    if let Some(out) = out_delta.as_deref_mut() {
        out.push((ANNOUNCER, ann_node.clone()));
    }
    let revision = host.next_semantic_revision();
    on_revision(revision);
    let mut pending_ann = Some(ann_node);
    let (mut structure, mut moved) = (false, false);
    target.commit_delta(&mut shared, &mut |a11y_tree, handler| {
        let Some(ann) = pending_ann.take() else {
            return;
        };
        a11y_tree.transact(
            UpdateKind::Incremental,
            DetachMode::Explicit,
            focus,
            |tx| {
                tx.set_print(ROOT, next_root_print);
                let outcome = tx.upsert(ANNOUNCER, ann, next_root_print, pass, false);
                structure = outcome.structure_changed;
                moved = outcome.moved;
            },
            handler,
        );
    });
    let tree = host.a11y_mut()?;
    tree.shared = shared;
    tree.stamp = Some(stamp);
    tree.drawn_gen = if deferred_geom { 0 } else { drawn_gen };
    tree.changes = Changes { structure, moved };
    tree.revision = revision;
    #[cfg(any(test, feature = "test-helpers"))]
    {
        tree.last_stats = A11yWalkStats::default();
        LAST_ANNOUNCE_ONLY.set(true);
    }
    Some((focus, false, UpdateKind::Incremental, revision))
}

/// Clears `changed[k]` for slots proven strictly bounds/transform-only before
/// `walk::build_with_reuse` runs so zero `AkNode`s or `TextRun`s are allocated for sliding
/// subtrees during mid-motion urgent flushes. Returns `true` if any slot was suppressed.
#[allow(clippy::too_many_arguments)]
pub(super) fn suppress_bounds_only_slots(
    view: SemanticView<'_>,
    tree: &A11yTree,
    cache: &WalkCache,
    outcome: &A11yWalkOutcome,
    found: WalkView<'_>,
    shared: &CanonicalTree,
    stamp: &Stamp,
    changed: &mut [bool],
) -> bool {
    let text_meta_clean = tree.stamp.as_ref().is_some_and(|prev| {
        prev.text_settled == stamp.text_settled
            && prev.live_texts == stamp.live_texts
            && prev.text_fills == stamp.text_fills
            && prev.spell_rev == stamp.spell_rev
            && prev.spell_pause == stamp.spell_pause
            && prev.viewport == stamp.viewport
    });
    let mut elem_kids: Vec<(u64, u32)> = Vec::new();
    let mut any_suppressed = false;
    #[cfg(any(test, feature = "test-helpers"))]
    let mut deferred_count = 0usize;
    for (k, s) in found.slots.iter().enumerate() {
        if !changed[k] {
            continue;
        }
        if elem_kids.is_empty() && !found.kids.is_empty() {
            elem_kids.resize(found.slots.len(), (0, 0));
            for &(parent, id) in found.kids {
                let entry = &mut elem_kids[parent];
                entry.0 = mix(entry.0, id.0);
                entry.1 += 1;
            }
        }
        let expected_kids = elem_kids.get(k).copied().unwrap_or((0, 0));
        if can_skip_slot_prebuild(
            view,
            tree,
            cache,
            outcome,
            found,
            shared,
            s,
            text_meta_clean,
            expected_kids,
        ) {
            changed[k] = false;
            any_suppressed = true;
            #[cfg(any(test, feature = "test-helpers"))]
            {
                deferred_count += 1;
            }
        }
    }
    #[cfg(any(test, feature = "test-helpers"))]
    LAST_PREBUILD_DEFERRED.set(deferred_count);
    any_suppressed
}

#[allow(clippy::too_many_arguments)]
fn can_skip_slot_prebuild(
    view: SemanticView<'_>,
    tree: &A11yTree,
    cache: &WalkCache,
    outcome: &A11yWalkOutcome,
    found: WalkView<'_>,
    shared: &CanonicalTree,
    s: &Slot,
    text_meta_clean: bool,
    expected_elem_kids: (u64, u32),
) -> bool {
    if s.id == ROOT || s.id == ANNOUNCER || s.id == TOOLTIP {
        return false;
    }
    let Some(i) = s.element else {
        return false;
    };
    if s.walk.clip.is_some() || !cache.is_bounds_only_element(view, i, outcome) {
        return false;
    }
    let Some(old) = shared.entry(s.id) else {
        return false;
    };
    if old.node.role() != s.role || tree.live_sigs.get(&s.id.0).copied() != s.live_sig {
        return false;
    }
    if let Some((sz, _)) = s.set_size
        && old.node.size_of_set() != Some(sz)
    {
        return false;
    }
    if !outcome.same_commits && roles::ordered_set_item_in(s.role, found.slots[s.walk.slot].role) {
        return false;
    }
    let n = &view.nodes()[i];
    if n.scroll.is_some() || text::uses_long_field(view, i) {
        return false;
    }
    let lbox = lines_box_id(n.id);
    let mut old_kids_print = 0u64;
    let mut old_kids_count = 0u32;
    for &c in old.node.children() {
        if c == lbox {
            return false;
        }
        if split_id(c).1 == 0 {
            old_kids_print = mix(old_kids_print, c.0);
            old_kids_count += 1;
        }
    }
    if (old_kids_print, old_kids_count) != expected_elem_kids {
        return false;
    }
    let d = view.drawn()[i];
    let (new_shift, new_transform) = if is_transform_container(view, i, s.role, &s.walk) {
        let ox = f64::from(d[0]) + s.walk.shift[0];
        let oy = f64::from(d[1]) + s.walk.shift[1];
        let tf = (ox != 0.0 || oy != 0.0).then(|| Affine::translate((ox, oy)));
        ([-f64::from(d[0]), -f64::from(d[1])], tf)
    } else {
        (s.walk.shift, None)
    };
    let omit_bounds = n.a11y.more.as_deref().is_some_and(|m| m.proxy.omit_bounds);
    let new_bounds = (!omit_bounds).then(|| rect(d, new_shift));
    if old.node.bounds() == new_bounds && old.node.transform().copied() == new_transform {
        return false;
    }
    let collapsed = |r: Option<AkRect>| r.is_some_and(|r| r.x1 <= r.x0 || r.y1 <= r.y0);
    if collapsed(old.node.bounds()) || collapsed(new_bounds) {
        return false;
    }
    let prev_sub = tree.sub_prints.get(&s.id.0).copied();
    if s.text_sub_print == 0 {
        prev_sub.is_none()
    } else {
        prev_sub.is_some_and(|prev| {
            prev == s.text_sub_print
                || (text_meta_clean
                    && old.node.bounds().zip(new_bounds).is_some_and(|(o, nb)| {
                        (o.width() - nb.width()).abs() < 1e-6
                            && (o.height() - nb.height()).abs() < 1e-6
                    })
                    && view.drawn_scale().get(i).copied().unwrap_or(1.0).to_bits()
                        == 1.0_f32.to_bits()
                    && n.text_spec().is_some_and(|t| t.positioned().is_none()))
        })
    }
}

/// Whether `b` differs from `old_node` strictly in bounds and/or transform while all semantic
/// attributes, children, role, live-region signature, and sub-nodes remain identical.
pub(super) fn is_bounds_only_update(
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
    let collapsed = |r: Option<AkRect>| r.is_some_and(|r| r.x1 <= r.x0 || r.y1 <= r.y0);
    if collapsed(old_node.bounds()) || collapsed(b.node.bounds()) {
        return false;
    }
    if old_live_sig != b.live_sig || !(b.reused_subs || b.text_sub_print == 0) {
        return false;
    }
    old_node.eq_ignoring_geometry(&b.node)
}

/// Computes per-node post-build deferral flags for any changed slot not already skipped before
/// `walk::build_with_reuse` (for example scroll viewports or `El::a11y_clip` subtrees).
pub(super) fn build_defer_ok(
    view: SemanticView<'_>,
    tree: &A11yTree,
    cache: &WalkCache,
    outcome: &A11yWalkOutcome,
    shared: &CanonicalTree,
    built: &[walk::BuiltNode],
    defer_bounds: bool,
) -> Vec<bool> {
    if !defer_bounds {
        return Vec::new();
    }
    built
        .iter()
        .map(|b| {
            let Some(i) = b.element else { return false };
            if !cache.is_bounds_only_element(view, i, outcome) {
                return false;
            }
            let Some(old) = shared.entry(b.id) else {
                return false;
            };
            is_bounds_only_update(&old.node, tree.live_sigs.get(&b.id.0).copied(), b)
        })
        .collect()
}

/// Tests: the single canonical shared `A11yTree` matches a full rebuild via exact `Node == Node`.
#[cfg(any(test, feature = "test-helpers"))]
pub(super) fn check_sent(view: SemanticView<'_>, suppressed_bounds: bool) {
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
