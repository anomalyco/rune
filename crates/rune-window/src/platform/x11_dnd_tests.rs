use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{
    DND_FEEDBACK_ACCEPTED, DND_FEEDBACK_REJECTED, DND_FEEDBACK_UNKNOWN, DndEnterCleanup,
    PendingStatus, PositionDecision, PositionOutcome, PromisedPositionStatus, X11DndFeedbackState,
    X11PromisedDragGuard, decode_xdnd_position_root, lookup_x11_promised_drag, pack_dnd_drop_root,
    plan_dnd_enter_cleanup, unpack_dnd_drop_root, x11_promised_drop_accepted,
    x11_promised_position_status,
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
fn position_change_rebinds_pending_generation_and_rejects_stale_feedback() {
    let state = X11DndFeedbackState::default();

    // pos1 (gen 1) arrives and defers.
    assert_eq!(
        state.on_position(77, false, true),
        PositionOutcome { displaced: None, decision: PositionDecision::Defer }
    );
    let gen1 = state.generation();
    assert_eq!(gen1, 1);
    assert_eq!(state.pending(), Some(PendingStatus { source: 77, count: 1, generation: gen1 }));

    // pos2 (gen 2, same source) arrives before gen 1 feedback resolves: count becomes 2 and
    // pending rebinds to gen 2.
    assert_eq!(
        state.on_position(77, false, true),
        PositionOutcome { displaced: None, decision: PositionDecision::Defer }
    );
    let gen2 = state.generation();
    assert_eq!(gen2, 2);
    assert_eq!(state.feedback(), DND_FEEDBACK_UNKNOWN);
    assert_eq!(state.pending(), Some(PendingStatus { source: 77, count: 2, generation: gen2 }));

    // Stale accept for gen 1 returns None and leaves pending (count == 2, gen == 2) untouched.
    assert_eq!(state.set_feedback_for_gen(Some(gen1), true), None);
    assert_eq!(state.feedback(), DND_FEEDBACK_UNKNOWN);
    assert_eq!(state.pending(), Some(PendingStatus { source: 77, count: 2, generation: gen2 }));
    assert!(!state.accept_drop(true, true));

    // Fresh reject for gen 2 drains (77, 2, false) so both pos1 and pos2 get Rejected.
    assert_eq!(state.set_feedback_for_gen(Some(gen2), false), Some((77, 2, false)));
    assert_eq!(state.feedback(), DND_FEEDBACK_REJECTED);
    assert_eq!(state.pending(), None);

    // Same-position update preserves REJECTED and replies immediately without deferring.
    assert_eq!(
        state.on_position(77, true, true),
        PositionOutcome {
            displaced: None,
            decision: PositionDecision::Reply { source: 77, count: 1, accepted: false },
        }
    );
    assert_eq!(state.generation(), gen2);

    // Reject -> move -> UNKNOWN -> accept (reverse transition).
    assert_eq!(state.on_position(77, false, true).decision, PositionDecision::Defer);
    let gen3 = state.generation();
    assert_eq!(gen3, 3);
    assert_eq!(state.feedback(), DND_FEEDBACK_UNKNOWN);
    assert_eq!(state.set_feedback_for_gen(Some(gen3), true), Some((77, 1, true)));
    assert_eq!(state.feedback(), DND_FEEDBACK_ACCEPTED);
    assert!(state.accept_drop(true, true));
}

#[test]
fn overlapping_deferred_status_displaces_prior_source_and_clears_on_session_end() {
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

    let state = X11DndFeedbackState::default();
    assert_eq!(state.on_position(77, false, true).decision, PositionDecision::Defer);
    assert_eq!(state.on_position(77, true, true).decision, PositionDecision::Defer);
    assert_eq!(state.on_position(77, true, true).decision, PositionDecision::Defer);
    assert_eq!(state.pending(), Some(PendingStatus { source: 77, count: 3, generation: 1 }));

    // Different source 88 displaces (77, 3) so the caller rejects 77 three times.
    assert_eq!(
        state.on_position(88, false, true),
        PositionOutcome { displaced: Some((77, 3)), decision: PositionDecision::Defer }
    );
    let gen2 = state.generation();
    assert_eq!(state.pending(), Some(PendingStatus { source: 88, count: 1, generation: gen2 }));

    // clear_session returns pending (88, 1), resets feedback to UNKNOWN, and advances generation.
    assert_eq!(state.clear_session(), Some((88, 1)));
    assert_eq!(state.pending(), None);
    assert_eq!(state.feedback(), DND_FEEDBACK_UNKNOWN);
    assert_eq!(state.generation(), gen2 + 1);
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

#[test]
fn feedback_state_tracks_and_resets_chosen_xdnd_action() {
    use super::X11DndAction;
    let state = X11DndFeedbackState::default();
    assert_eq!(state.explicit_action(), None);
    assert_eq!(state.on_position(77, false, true).decision, PositionDecision::Defer);
    let g1 = state.generation();
    assert_eq!(
        state.set_feedback_action_for_gen(Some(g1), Some(X11DndAction::Move)),
        Some((77, 1, Some(X11DndAction::Move))),
    );
    assert_eq!(state.action(), X11DndAction::Move);
    assert_eq!(state.explicit_action(), Some(Some(X11DndAction::Move)));

    // Same-position update keeps the accepted action; moving resets it to unknown/Private.
    assert_eq!(
        state.on_position(77, true, true).decision,
        PositionDecision::Reply { source: 77, count: 1, accepted: true },
    );
    assert_eq!(state.action(), X11DndAction::Move);

    assert_eq!(state.on_position(77, false, true).decision, PositionDecision::Defer);
    assert_eq!(state.explicit_action(), None);
    assert_eq!(state.action(), X11DndAction::Private);
    let g2 = state.generation();
    assert_eq!(
        state.set_feedback_action_for_gen(Some(g2), Some(X11DndAction::Copy)),
        Some((77, 1, Some(X11DndAction::Copy))),
    );
    assert_eq!(state.explicit_action(), Some(Some(X11DndAction::Copy)));

    assert_eq!(state.set_feedback_action_for_gen(Some(g2), None), None);
    assert_eq!(state.explicit_action(), Some(None));
    assert_eq!(state.action(), X11DndAction::Private);

    let _ = state.set_feedback_action_for_gen(None, Some(X11DndAction::Link));
    assert_eq!(state.action(), X11DndAction::Link);
    let _ = state.clear_session();
    assert_eq!(state.explicit_action(), None);
    assert_eq!(state.action(), X11DndAction::Private);
}
