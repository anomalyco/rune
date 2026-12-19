use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    DND_FEEDBACK_ACCEPTED, DND_FEEDBACK_REJECTED, DND_FEEDBACK_UNKNOWN, DeferAction, DeferOutcome,
    DndEnterCleanup, PromisedPositionStatus, X11PromisedDragGuard, advance_feedback_gen,
    decode_xdnd_position_root, defer_pending_status, lookup_x11_promised_drag, pack_dnd_drop_root,
    pack_pending_status, plan_dnd_enter_cleanup, store_feedback_for_gen, unpack_dnd_drop_root,
    unpack_dnd_feedback, unpack_dnd_feedback_gen, unpack_pending_status,
    x11_promised_drop_accepted, x11_promised_position_status,
};

#[test]
fn guard_register_lookup_release_and_stale_drop_lifecycle() {
    let xid = 0x55AA_0001;
    assert!(lookup_x11_promised_drag(xid).is_none());

    let first = X11PromisedDragGuard::register(xid, Arc::from([PathBuf::from("a.pdf")]));
    assert_eq!(first.source_window(), xid);
    let (paths, released) = lookup_x11_promised_drag(xid).expect("registered");
    assert_eq!(paths, vec![PathBuf::from("a.pdf")]);
    assert!(!released.load(Ordering::Acquire));

    first.mark_drop_released();
    assert!(released.load(Ordering::Acquire));

    // A newer guard reusing the same XID must not be evicted when the stale guard drops.
    let second = X11PromisedDragGuard::register(xid, Arc::from([PathBuf::from("b.pdf")]));
    drop(first);
    let (paths2, released2) = lookup_x11_promised_drag(xid).expect("second still registered");
    assert_eq!(paths2, vec![PathBuf::from("b.pdf")]);
    assert!(!released2.load(Ordering::Acquire));

    drop(second);
    assert!(lookup_x11_promised_drag(xid).is_none());
}

#[test]
fn promised_drop_acceptance_enforces_release_and_feedback_for_managed_windows() {
    assert!(!x11_promised_drop_accepted(false, DND_FEEDBACK_ACCEPTED, true));
    assert!(!x11_promised_drop_accepted(false, DND_FEEDBACK_UNKNOWN, false));
    assert!(!x11_promised_drop_accepted(true, DND_FEEDBACK_UNKNOWN, true));
    assert!(!x11_promised_drop_accepted(true, DND_FEEDBACK_REJECTED, true));
    assert!(x11_promised_drop_accepted(true, DND_FEEDBACK_ACCEPTED, true));
    assert!(x11_promised_drop_accepted(true, DND_FEEDBACK_UNKNOWN, false));
}

#[test]
fn position_change_invalidates_feedback_and_rejects_stale_generation() {
    let state = AtomicU64::new(0);
    let pending = AtomicU64::new(0);

    // Accept -> move -> UNKNOWN -> reject (and stale accept for gen 1 is dropped).
    let gen1 = advance_feedback_gen(&state);
    assert_eq!(unpack_dnd_feedback_gen(state.load(Ordering::Acquire)), gen1);
    assert_eq!(defer_pending_status(&state, &pending, 77).action, DeferAction::Deferred);
    assert_eq!(store_feedback_for_gen(&state, &pending, true, Some(gen1)), Some((77, 1)));
    assert_eq!(unpack_dnd_feedback(state.load(Ordering::Acquire)), DND_FEEDBACK_ACCEPTED);

    // Same-position update does not call advance_feedback_gen; feedback stays ACCEPTED.
    assert_eq!(unpack_dnd_feedback(state.load(Ordering::Acquire)), DND_FEEDBACK_ACCEPTED);

    // New position bumps gen and resets ACCEPTED -> UNKNOWN.
    let gen2 = advance_feedback_gen(&state);
    assert_ne!(gen2, gen1);
    assert_eq!(unpack_dnd_feedback(state.load(Ordering::Acquire)), DND_FEEDBACK_UNKNOWN);
    assert_eq!(defer_pending_status(&state, &pending, 77).action, DeferAction::Deferred);
    // Stale accept for gen1 must not overwrite gen2 or drain pending.
    assert_eq!(store_feedback_for_gen(&state, &pending, true, Some(gen1)), None);
    assert_eq!(unpack_dnd_feedback(state.load(Ordering::Acquire)), DND_FEEDBACK_UNKNOWN);
    assert_eq!(unpack_pending_status(pending.load(Ordering::Acquire)), Some((77, 1)));
    // Fresh reject for gen2 updates state and drains pending.
    assert_eq!(store_feedback_for_gen(&state, &pending, false, Some(gen2)), Some((77, 1)));
    assert_eq!(unpack_dnd_feedback(state.load(Ordering::Acquire)), DND_FEEDBACK_REJECTED);

    // Reject -> move -> UNKNOWN -> accept (reverse transition).
    let gen3 = advance_feedback_gen(&state);
    assert_eq!(unpack_dnd_feedback(state.load(Ordering::Acquire)), DND_FEEDBACK_UNKNOWN);
    assert_eq!(defer_pending_status(&state, &pending, 77).action, DeferAction::Deferred);
    assert_eq!(store_feedback_for_gen(&state, &pending, true, Some(gen3)), Some((77, 1)));
    assert_eq!(unpack_dnd_feedback(state.load(Ordering::Acquire)), DND_FEEDBACK_ACCEPTED);
}

#[test]
fn overlapping_deferred_status_accumulates_count_and_drains_displaced_source() {
    assert_eq!(
        x11_promised_position_status(DND_FEEDBACK_UNKNOWN, true),
        PromisedPositionStatus::Defer
    );
    assert_eq!(
        x11_promised_position_status(DND_FEEDBACK_UNKNOWN, false),
        PromisedPositionStatus::Accept
    );
    assert_eq!(
        x11_promised_position_status(DND_FEEDBACK_ACCEPTED, true),
        PromisedPositionStatus::Accept
    );
    assert_eq!(
        x11_promised_position_status(DND_FEEDBACK_REJECTED, true),
        PromisedPositionStatus::Reject
    );
    assert_eq!(unpack_pending_status(pack_pending_status(0, 3)), None);
    assert_eq!(unpack_pending_status(pack_pending_status(5, 0)), None);

    let state = AtomicU64::new(0);
    let pending = AtomicU64::new(0);
    let gen1 = advance_feedback_gen(&state);

    // Three overlapping XdndPosition deferrals from source 77 accumulate count = 3.
    for _ in 0..3 {
        assert_eq!(
            defer_pending_status(&state, &pending, 77),
            DeferOutcome { displaced: None, action: DeferAction::Deferred }
        );
    }
    assert_eq!(unpack_pending_status(pending.load(Ordering::Acquire)), Some((77, 3)));

    // Different source 88 displaces (77, 3) so the caller rejects 77 three times.
    assert_eq!(
        defer_pending_status(&state, &pending, 88),
        DeferOutcome { displaced: Some((77, 3)), action: DeferAction::Deferred }
    );
    assert_eq!(defer_pending_status(&state, &pending, 88).displaced, None);
    assert_eq!(store_feedback_for_gen(&state, &pending, true, Some(gen1)), Some((88, 2)));
    assert_eq!(store_feedback_for_gen(&state, &pending, true, Some(gen1)), None);

    // Concurrent race: feedback already REJECTED before defer_pending_status runs.
    let gen2 = advance_feedback_gen(&state);
    assert_eq!(store_feedback_for_gen(&state, &pending, false, Some(gen2)), None);
    assert_eq!(
        defer_pending_status(&state, &pending, 99),
        DeferOutcome {
            displaced: None,
            action: DeferAction::SendNow { source: 99, count: 1, accepted: false },
        }
    );
    assert_eq!(pending.load(Ordering::Acquire), 0);
}

#[test]
fn replacement_xdnd_enter_cleanup_rejects_pending_drop_and_cancels_hover() {
    assert_eq!(
        plan_dnd_enter_cleanup(None, None, false),
        DndEnterCleanup { reject_finished: None, cancel_hover_window: None }
    );
    assert_eq!(
        plan_dnd_enter_cleanup(Some((12, 34)), Some(12), true),
        DndEnterCleanup { reject_finished: Some((12, 34)), cancel_hover_window: Some(12) }
    );
    assert_eq!(
        plan_dnd_enter_cleanup(Some((12, 0)), Some(12), false),
        DndEnterCleanup { reject_finished: None, cancel_hover_window: None }
    );
    assert_eq!(
        plan_dnd_enter_cleanup(None, Some(15), true),
        DndEnterCleanup { reject_finished: None, cancel_hover_window: Some(15) }
    );
}

#[test]
fn drop_root_position_packing_preserves_origin_negative_and_extremes() {
    assert_eq!(unpack_dnd_drop_root(0), None);
    for (x, y) in [(0, 0), (123, 456), (-1, -1), (-320, 1080), (i16::MIN, i16::MAX)] {
        let packed = pack_dnd_drop_root(x, y);
        assert_ne!(packed, 0);
        assert_eq!(unpack_dnd_drop_root(packed), Some((i32::from(x), i32::from(y))));

        let wire = ((x as u16 as u32) << 16) | (y as u16 as u32);
        assert_eq!(decode_xdnd_position_root(wire), (x, y));
    }
}
