use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{
    DND_FEEDBACK_ACCEPTED, DND_FEEDBACK_REJECTED, DND_FEEDBACK_UNKNOWN, DndEnterCleanup,
    PendingStatus, PositionDecision, PositionOutcome, PromisedPositionStatus, X11DndFeedbackState,
    X11PromisedDragGuard, decode_xdnd_position_root, lookup_x11_promised_drag, pack_dnd_drop_root,
    plan_dnd_enter_cleanup, unpack_dnd_drop_root, x11_promised_drop_accepted,
    x11_promised_position_status, ActiveX11Read, ActiveX11ReadPhase, OpenX11Offer,
    X11_DND_PREVIEW_IDLE_TIMEOUT, X11_DND_READ_IDLE_TIMEOUT, X11DndAction, X11DndOfferChannel,
    X11DndOfferEvent,
    X11DndReadError, X11IncrReceiver, X11IncrStep, matches_x11_offer_notify, x11_dnd_long_length,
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

#[test]
fn incr_receiver_enforces_byte_cap_and_reassembles_chunks() {
    let mut rx = X11IncrReceiver::new(5);
    assert_eq!(rx.push_chunk(b"ab"), X11IncrStep::NeedMore);
    assert_eq!(rx.push_chunk(b"cde"), X11IncrStep::NeedMore);
    assert_eq!(rx.push_chunk(b""), X11IncrStep::Complete);
    assert_eq!(rx.into_bytes(), b"abcde");

    let mut over = X11IncrReceiver::new(4);
    assert_eq!(over.push_chunk(b"abc"), X11IncrStep::NeedMore);
    assert_eq!(over.push_chunk(b"de"), X11IncrStep::TooLarge);
    assert!(over.into_bytes().is_empty());

    let mut empty = X11IncrReceiver::new(0);
    assert_eq!(empty.push_chunk(b""), X11IncrStep::Complete);
    assert!(empty.into_bytes().is_empty());

    assert_eq!(x11_dnd_long_length(0), 1);
    assert_eq!(x11_dnd_long_length(4), 2);
    assert_eq!(x11_dnd_long_length(5), 3);
    assert!(matches_x11_offer_notify(10, 20, 0, 10, 20, 999));
    assert!(matches_x11_offer_notify(10, 20, 50, 10, 0, 50));
    assert!(!matches_x11_offer_notify(10, 20, 50, 10, 21, 50));
    assert!(!matches_x11_offer_notify(10, 20, 50, 10, 20, 51));
}

#[test]
fn offer_channel_coalesces_moves_cancels_and_expires_idle_reads() {
    let mut ch = X11DndOfferChannel::default();
    assert!(ch.wants_files && !ch.wants_mimes);
    ch.push_event(X11DndOfferEvent::Move { root_pos: (1, 2), action: Some(X11DndAction::Copy) });
    ch.push_event(X11DndOfferEvent::Move { root_pos: (3, 4), action: Some(X11DndAction::Ask) });
    assert_eq!(
        ch.events,
        vec![X11DndOfferEvent::Move { root_pos: (3, 4), action: Some(X11DndAction::Ask) }]
    );
    ch.events.clear();

    let now = rune_core::time::now();
    ch.open = Some(OpenX11Offer { source: 42, time: 7, mimes: vec![("image/png".into(), 99)] });
    ch.active_read = Some(ActiveX11Read {
        read_id: 1,
        target: 99,
        prop: 123,
        time: 7,
        max_bytes: 16,
        is_preview: false,
        idle_timeout: X11_DND_READ_IDLE_TIMEOUT,
        phase: ActiveX11ReadPhase::WaitingNotify,
        deadline: now + X11_DND_READ_IDLE_TIMEOUT,
    });
    assert_eq!(ch.poll_timeout(now), None);
    assert_eq!(ch.poll_timeout(now + X11_DND_READ_IDLE_TIMEOUT), Some(123));
    assert!(ch.open.is_some(), "timeout leaves offer open for fallback MIME reads");
    assert_eq!(
        ch.events.pop(),
        Some(X11DndOfferEvent::ReadResult { read_id: 1, result: Err(X11DndReadError::TimedOut) })
    );

    ch.active_read = Some(ActiveX11Read {
        read_id: 2,
        target: 99,
        prop: 124,
        time: 7,
        max_bytes: 16,
        is_preview: false,
        idle_timeout: X11_DND_READ_IDLE_TIMEOUT,
        phase: ActiveX11ReadPhase::Incr(X11IncrReceiver::new(16)),
        deadline: now + X11_DND_READ_IDLE_TIMEOUT,
    });
    assert_eq!(ch.take_open(), (Some(42), Some(124)));
    assert_eq!(
        ch.events.pop(),
        Some(X11DndOfferEvent::ReadResult { read_id: 2, result: Err(X11DndReadError::Cancelled) })
    );
}
#[test]
fn offer_channel_hover_preview_allows_only_uri_list_and_stays_isolated_from_open() {
    let mut ch = X11DndOfferChannel::default();
    let mimes = vec![("text/uri-list".to_owned(), 11), ("image/png".to_owned(), 22)];
    assert_eq!(ch.set_hover(50, 100, mimes.clone()), None);
    assert_eq!(ch.resolve_read_target("text/uri-list"), Some((11, 100, true)));
    assert_eq!(ch.resolve_read_target("image/png"), None);

    ch.update_hover_time(50, 200);
    ch.update_hover_time(50, 0);
    ch.update_hover_time(999, 300);
    assert_eq!(ch.resolve_read_target("text/uri-list"), Some((11, 200, true)));

    let now = rune_core::time::now();
    ch.active_read = Some(ActiveX11Read {
        read_id: 10,
        target: 11,
        prop: 77,
        time: 200,
        max_bytes: 64,
        is_preview: true,
        idle_timeout: X11_DND_PREVIEW_IDLE_TIMEOUT,
        phase: ActiveX11ReadPhase::WaitingNotify,
        deadline: now + X11_DND_PREVIEW_IDLE_TIMEOUT,
    });
    // A stale finish_dnd_offer (take_open) must not cancel a hovering preview or emit a source.
    assert_eq!(ch.take_open(), (None, None));
    assert!(ch.active_read.is_some());

    // Leaving (clear_hover) cancels the in-flight preview read.
    assert_eq!(ch.clear_hover(), Some(77));
    assert!(ch.hover.is_none());
    assert_eq!(
        ch.events.pop(),
        Some(X11DndOfferEvent::ReadResult { read_id: 10, result: Err(X11DndReadError::Cancelled) })
    );

    // Once dropped (open), any advertised MIME resolves as a non-preview read and clear_hover
    // does not cancel it.
    ch.open = Some(OpenX11Offer { source: 50, time: 250, mimes });
    assert_eq!(ch.resolve_read_target("image/png"), Some((22, 250, false)));
    ch.active_read = Some(ActiveX11Read {
        read_id: 11,
        target: 22,
        prop: 78,
        time: 250,
        max_bytes: 64,
        is_preview: false,
        idle_timeout: X11_DND_READ_IDLE_TIMEOUT,
        phase: ActiveX11ReadPhase::WaitingNotify,
        deadline: now + X11_DND_READ_IDLE_TIMEOUT,
    });
    assert_eq!(ch.clear_hover(), None);
    assert!(ch.active_read.is_some());
}
