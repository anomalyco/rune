//! Fast-path accessibility update classification (`focus_only`, `announce_only`, `scrolled_only`,
//! backed by `O(watched)` geometry fingerprinting to skip full tree rebuilds) and lock-free
//! pre-build `BoundsMode::DeferInMotion` slot suppression (zero `SharedA11yTree` locks on the UI
//! thread).

use rune_a11y::{Affine, UpdateKind};
use rune_runtime::a11y::batch::{A11yCommitBatch, PreparedBatch, is_collapsed_bounds};

use super::super::super::semantic::SemanticRevision;
use super::super::super::{roles, text};
use super::super::cache::{A11yWalkOutcome, WalkCache};
use super::super::stamp::Stamp;
use super::super::{
    A11yTree, ANNOUNCER, Changes, ROOT, Slot, TOOLTIP, WalkView, element_id, focus_now,
    is_transform_container, link_id, mix, rect, round, walk,
};
#[cfg(any(test, feature = "test-helpers"))]
use super::super::cache::A11yWalkStats;
use super::BoundsMode;
use crate::a11y_ext::SemanticHostA11yExt;
use crate::runtime::semantic::{SemanticHost, SemanticView};

#[cfg(any(test, feature = "test-helpers"))]
thread_local! {
    static LAST_PREBUILD_DEFERRED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LAST_ANNOUNCE_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Number of changed slots skipped before `walk::build_with_deferred` on the last committed update.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn last_prebuild_deferred() -> usize {
    LAST_PREBUILD_DEFERRED.get()
}

/// Whether the last committed update took the `announce_only` fast path.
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
            if !flush_bounds && tree.drawn_gen != 0 && check_live_geom_clean() {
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

    let live_geom_clean = check_live_geom_clean();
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
        && match view.link_focus() {
            Some(k) => view
                .focused_index()
                .and_then(|i| view.nodes().get(i))
                .is_some_and(|n| tree.contains_sent(link_id(n.id, k))),
            None => view.focused_index().is_none_or(|i| {
                view.nodes()
                    .get(i)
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

/// Clears `changed[k]` for slots proven strictly bounds/transform-only against the UI-thread
/// `sent_slot_meta` mirror before `walk::build_with_deferred` runs so zero `AkNode`s or
/// `TextRun`s are allocated for sliding subtrees during mid-motion urgent flushes.
pub(super) fn suppress_bounds_only_slots(
    view: SemanticView<'_>,
    tree: &A11yTree,
    cache: &WalkCache,
    outcome: &A11yWalkOutcome,
    found: WalkView<'_>,
    changed: &mut [bool],
) -> bool {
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
        if can_skip_slot_prebuild(view, tree, cache, outcome, found, s, expected_kids) {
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

fn can_skip_slot_prebuild(
    view: SemanticView<'_>,
    tree: &A11yTree,
    cache: &WalkCache,
    outcome: &A11yWalkOutcome,
    found: WalkView<'_>,
    s: &Slot,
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
    let Some(old) = tree.sent_slot_meta.get(&s.id.0) else {
        return false;
    };
    if old.role != s.role || tree.live_sigs.get(&s.id.0).copied() != s.live_sig {
        return false;
    }
    if let Some((sz, _)) = s.set_size
        && old.size_of_set != Some(sz)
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
    if old.has_lbox || (old.elem_kids_print, old.elem_kids_count) != expected_elem_kids {
        return false;
    }
    let d = view.drawn()[i];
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
        return false;
    }
    if is_collapsed_bounds(old.bounds) || is_collapsed_bounds(new_bounds) {
        return false;
    }
    let prev_sub = tree.sub_prints.get(&s.id.0).copied();
    if s.text_sub_print == 0 {
        prev_sub.is_none()
    } else {
        prev_sub == Some(s.text_sub_print)
    }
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
