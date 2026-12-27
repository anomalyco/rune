//! Accessibility on the OS side: each window and overlay gets an AccessKit platform adapter
//! (UI Automation on Windows, NSAccessibility on macOS, AT-SPI on Linux, TalkBack on Android,
//! UIAccessibility on iOS). The adapter's handlers run wherever the OS calls them; they only
//! queue what they heard and wake the host, whose thread then activates the runtime's tree
//! (`a11y/tree.rs`), runs the actions and sends tree updates. Until a client asks, the runtime
//! builds nothing.
#![cfg_attr(not(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android", target_os = "ios"))), allow(dead_code))]

#[doc(hidden)] pub use semantic::{SemanticActionFence, SemanticActionRejection, SemanticRevision};

#[doc(hidden)] pub mod actions;
#[cfg(any(target_os = "android", target_os = "ios", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod android;
#[doc(hidden)] pub mod audit;
pub use audit::{A11yAuditOptions, A11yAuditRule, A11yIssue, A11ySourceLocation};
#[doc(hidden)] pub mod config;
#[doc(hidden)]
pub use config::env_a11y_disabled;
use config::log;
#[doc(hidden)] pub use rune_runtime::a11y::covered;
#[doc(hidden)] pub mod dump;
#[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod ios;
#[doc(hidden)] pub mod key_index;
#[doc(hidden)] pub mod node;
#[doc(hidden)] pub mod roles;
#[doc(hidden)] pub mod semantic;
#[doc(hidden)] pub mod text;
#[doc(hidden)]
pub use rune_runtime::runtime::semantic::throttle;
#[doc(hidden)]
pub mod tree;


#[doc(hidden)] pub use rune_runtime::a11y::announcement;
#[doc(hidden)] pub use announcement::Announcement;
#[cfg(any(test, feature = "test-helpers"))]
use announcement::MAX_QUEUED_PER_LANE;
pub use rune_a11y::{
    A11yTree, Action, ActionData, ActionHandler, ActionMask, ActionRequest, ActivationHandler,
    Affine, AriaCurrent, AutoComplete, BridgeChangeHandler, ChangeFlags, CustomAction,
    DeactivationHandler, FilterResult, HasPopup, Invalid, ListStyle, Live, Node, NodeEntry,
    NodeFlags, NodeId, NodeRef, Orientation, Point, Rect, Role, ScrollHint, ScrollUnit,
    SharedA11yTree, Size, SortDirection, TextDirection, TextPosition, TextSelection, Toggled,
    Tree, TreeId, TreeInfo, TreeUpdate, UpdateKind, Vec2, common_filter,
    common_filter_with_root_exception,
};
pub use roles::intern_role;
pub use rune_el::a11y::A11yTextAction;

#[cfg(any(
    test,
    feature = "test-helpers",
    all(
        feature = "accessibility",
        any(
            target_os = "windows",
            target_os = "macos",
            target_os = "linux",
            target_os = "android",
        ),
    ),
))]
#[doc(hidden)]
pub use crate::runtime::semantic::host_bridge::{Actions, Activation};
#[doc(hidden)]
pub use crate::runtime::semantic::host_bridge::{Deactivation, Inbox, Shared};

pub use rune_runtime::runtime::semantic::AccessibilityLink;

/// Whether slot `i` has at least one direct child inside the same presence domain (skipping
/// retained exiting tail slots when `i` is present), falling back to an `i + 1` probe when
/// `SlotTopo` is stale.
#[inline]
#[allow(dead_code)]
pub(crate) fn has_present_child(view: crate::runtime::semantic::SemanticView<'_>, i: usize) -> bool {
    if view.topo_is_synced() {
        let root_present = view.is_present(i);
        view.children(i).any(|c| !(root_present && view.is_slot_exiting(c)))
    } else {
        i.checked_add(1)
            .and_then(|next| view.get_node(next))
            .is_some_and(|c| c.parent() == Some(i))
    }
}

/// Visits every present slot in pre-order followed by retained exiting slots (or `0..len` when
/// `SlotTopo` is stale).
#[inline]
#[allow(dead_code)]
pub(crate) fn for_each_preorder_all(
    view: crate::runtime::semantic::SemanticView<'_>,
    mut visit: impl FnMut(usize),
) {
    if view.topo_is_synced() {
        for i in view.walk_present().chain(view.exiting_slots()) {
            visit(i);
        }
    } else {
        for (i, _) in view.walk_nodes() {
            visit(i);
        }
    }
}

/// Stackless reverse pre-order walk of `root`'s subtree, skipping retained exiting tail subtrees
/// when `root` is present. Caller must ensure `view.topo_is_synced()` holds.
#[allow(dead_code)]
pub(crate) fn for_each_rev_preorder(
    view: crate::runtime::semantic::SemanticView<'_>,
    root: usize,
    mut visit: impl FnMut(usize),
) {
    debug_assert!(view.topo_is_synced(), "for_each_rev_preorder requires synced SlotTopo");
    if view.get_node(root).is_none() {
        return;
    }
    let root_present = view.is_present(root);
    let skip = |s: usize| root_present && view.is_slot_exiting(s);
    let descend_right = |mut u: usize| -> usize {
        while let Some(c) = view.children_rev(u).find(|&c| !skip(c)) {
            u = c;
        }
        u
    };
    let mut cur = descend_right(root);
    loop {
        visit(cur);
        if cur == root {
            return;
        }
        let mut prev = view.prev_sibling(cur);
        while let Some(s) = prev {
            if !skip(s) {
                break;
            }
            prev = view.prev_sibling(s);
        }
        let Some(next) = (match prev {
            Some(p) => Some(descend_right(p)),
            None => view.node(cur).parent(),
        }) else {
            return;
        };
        cur = next;
    }
}

/// Visits retained exiting slots in reverse slot order followed by the present tree in reverse
/// pre-order (or `(0..len).rev()` when `SlotTopo` is stale).
#[inline]
#[allow(dead_code)]
pub(crate) fn for_each_rev_preorder_all(
    view: crate::runtime::semantic::SemanticView<'_>,
    mut visit: impl FnMut(usize),
) {
    if view.topo_is_synced() {
        for i in view.exiting_slots().rev() {
            visit(i);
        }
        if let Some(root) = view.root_slot().filter(|&r| view.is_present(r)) {
            for_each_rev_preorder(view, root, visit);
        }
    } else {
        for (i, _) in view.walk_nodes_rev() {
            visit(i);
        }
    }
}

/// Evaluates desktop accessibility sync pacing against `tree` dirty state and returns
/// `Some(bounds_mode)` when a sync should execute now, or `None` when deferred.
pub(crate) fn paced_bounds_mode(
    view: crate::runtime::semantic::SemanticView<'_>,
    throttle: &mut throttle::State,
    now: crate::time::Instant,
    interval: std::time::Duration,
    turn: crate::runtime::semantic::hooks::PacedTurn,
) -> Option<tree::BoundsMode> {
    use crate::a11y_ext::SemanticViewA11yExt;

    let mut streaming = turn.live_visible && tree::streaming_active(view);
    // Keep `motion` active when concurrent spatial non-streaming motion (scroll, drag,
    // `live_size_springs`, window move, unrelated spatial `TRACKS`, or other spatial sources) runs
    // alongside `GROWTH | REVEAL` streaming so it cannot break out of `State::Defer` into a
    // mid-slide `BoundsMode::Emit`, while letting an active `.growth()` stack's or fading
    // `.reveal()` node's own vertical `prop::FRAME` spring take streaming pacing (Frame-0 sync and
    // 80 ms cooldown; commit-free frames still defer).
    let mut motion = turn.live_visible
        && if streaming {
            view.spatial_motion_blocking_streaming()
        } else {
            view.spatial_non_streaming_motion_active()
        };
    let pending_commit = tree::has_pending_commit(view);
    let commit_free_streaming = streaming
        && !motion
        && !pending_commit
        && !matches!(*throttle, throttle::State::Holding { .. });
    let dirty = tree::dirty_state_for_turn(view, turn.dragging);
    if commit_free_streaming {
        if matches!(*throttle, throttle::State::Cooldown { last_sync } if now < last_sync + interval)
            && !dirty.urgent_semantic_dirty
        {
            if let Some(t) = view.a11y() {
                t.pending_paced_geom.set(None);
            }
            return None;
        }
        if !(dirty.urgent_semantic_dirty && matches!(*throttle, throttle::State::Cooldown { .. })) {
            motion = true;
            streaming = false;
        }
    }
    let mut paced_geom = None;
    let geom_changed = view.a11y().is_some_and(|t| {
        let (cur, live_geom_clean) = t.observed_geom_with_clean(view);
        paced_geom = Some((cur, live_geom_clean));
        if t.last_observed_geom.replace(Some(cur)) == Some(cur) {
            return false;
        }
        t.drawn_gen == 0
            || t.drawn_gen != cur.drawn_gen
            || !live_geom_clean
            || t.stamp.as_ref().is_some_and(|last| {
                last.live_layout != cur.live_layout
                    || last.exiting_len != cur.exiting_len
                    || last.presence_gen != cur.presence_gen
                    || last.viewport != cur.viewport
            })
    });
    let geometry_only_dirty = turn.live_visible
        && !dirty.urgent_semantic_dirty
        && !pending_commit
        && (motion || geom_changed);
    let settling_motion = !motion
        && !streaming
        && matches!(
            *throttle,
            throttle::State::Defer { .. }
                | throttle::State::Cooldown { .. }
                | throttle::State::Holding { .. }
        );
    let event = if !motion
        && !streaming
        && !settling_motion
        && tree::is_background_poll_commit(view)
    {
        throttle::Event::PollCommit {
            now,
            urgent: dirty.urgent_semantic_dirty,
        }
    } else {
        let urgent = if motion {
            dirty.urgent_semantic_dirty
        } else if !turn.live_visible {
            true
        } else {
            *throttle != throttle::State::Rest && tree::urgent_from_dirty(view, dirty)
        };
        throttle::Event::Turn {
            now,
            motion,
            streaming,
            urgent,
            geometry_only_dirty,
        }
    };
    let deadline_flush = throttle::is_defer_deadline(*throttle, event);
    let mut sync = false;
    for throttle::Effect::SyncNow in throttle::step_with_interval(throttle, event, interval) {
        sync = true;
    }
    if let Some(t) = view.a11y() {
        t.pending_paced_geom
            .set(if sync { paced_geom } else { None });
    }
    sync.then_some(if deadline_flush {
        tree::BoundsMode::ForceFlush
    } else if matches!(*throttle, throttle::State::Defer { .. }) {
        tree::BoundsMode::DeferInMotion
    } else {
        tree::BoundsMode::Emit
    })
}
