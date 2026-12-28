//! Tests for external MIME-offer routing and bounded multi-read lifecycle in
//! `platform::wayland::drop::machine`.

use std::borrow::Cow;

use super::machine::{
    self, DND_ACTION_ASK, DND_ACTION_COPY, DND_ACTION_MOVE, DND_ACTION_NONE, DropInterest, Effect,
    Event, MAX_URI_LIST_BYTES, OFFER_PREVIEW_IDLE_TIMEOUT, OFFER_READ_IDLE_TIMEOUT, OfferSet,
    ReadOutcome, ReadPhase, SelectedAction, State,
    URI_LIST_MIME, WindowMap, route_enter,
};
use crate::drag_out::{DragOperation, DragOperations};
use crate::el::DropReadError;
use crate::machine::Seq;
use crate::window::FileStep;

fn step_vec(seq: &mut Seq, state: &mut State, event: Event) -> Vec<Effect> {
    machine::step(seq, state, event).into_iter().collect()
}

fn make_offer(id: u32, mimes: &[&str], action: SelectedAction) -> super::machine::OfferInfo {
    let mut set = OfferSet::default();
    set.insert(id, 3);
    for &m in mimes {
        set.add_mime(id, m);
    }
    set.set_source_actions(id, DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK);
    set.set_action(id, action);
    set.take(id).expect("offer")
}

#[test]
fn png_and_text_offer_skips_hover_read_supports_retry_and_finishes() {
    assert!(ReadPhase::Offer.is_idle());
    assert!(!ReadPhase::Drop.is_idle());
    assert_eq!(ReadPhase::Offer.timeout(), OFFER_READ_IDLE_TIMEOUT);

    let mut windows = WindowMap::default();
    let tok = windows.register_with_interest(
        10,
        DropInterest { files: true, text: true, mimes: true },
    );
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let offer = make_offer(7, &["image/png", "text/plain", "image/png"], SelectedAction::Copy);
    assert_eq!(offer.mimes, vec!["image/png".to_owned(), "text/plain".to_owned()]);

    let ev = route_enter(1, 10, (12.0, 34.0), windows.entry_info(10), false, Some(offer));
    let enter = step_vec(&mut seq, &mut state, ev);
    assert!(!enter.iter().any(|e| matches!(e, Effect::StartRead { .. })), "no read during hover");
    assert!(enter.iter().any(|e| matches!(
        e,
        Effect::EnqueueStep { step: FileStep::EnterOfferWith { mimes, at: (12.0, 34.0), .. }, .. }
            if mimes == &["image/png".to_owned(), "text/plain".to_owned()]
    )));

    let drop_fx = step_vec(&mut seq, &mut state, Event::Drop);
    assert!(matches!(state, State::OpenOffer(_)));
    assert!(drop_fx.iter().any(|e| matches!(
        e,
        Effect::EnqueueStep { step: FileStep::DropOfferWith { operation: Some(DragOperation::Copy), .. }, .. }
    )));
    assert!(!drop_fx.iter().any(|e| matches!(e, Effect::FinishOffer(_) | Effect::DestroyOffer(_))));

    // Immediate post-drop leave keeps the offer open.
    assert!(step_vec(&mut seq, &mut state, Event::Leave).is_empty());
    assert!(matches!(state, State::OpenOffer(_)));

    // First read: image/png -> TooLarge, offer stays open.
    let r1 = step_vec(
        &mut seq,
        &mut state,
        Event::ReadOffer { surface: 10, token: tok, read_id: 1, mime: "image/png".into(), max_bytes: 1024 },
    );
    let a1 = r1.iter().find_map(|e| match e {
        Effect::StartRead { offer: 7, mime, max_bytes: 1024, attempt, phase: ReadPhase::Offer }
            if mime == "image/png" => Some(*attempt),
        _ => None,
    }).expect("StartRead for image/png");

    let c1 = step_vec(&mut seq, &mut state, Event::ReadComplete { attempt: a1, outcome: ReadOutcome::TooLarge });
    assert_eq!(
        c1,
        vec![Effect::EnqueueStep {
            surface: 10,
            token: tok,
            step: FileStep::DropReadResult { read_id: 1, result: Err(DropReadError::TooLarge) },
        }]
    );
    assert!(matches!(state, State::OpenOffer(_)));

    // Fallback read: text/plain -> Ok, then finish with Copy.
    let r2 = step_vec(
        &mut seq,
        &mut state,
        Event::ReadOffer { surface: 10, token: tok, read_id: 2, mime: "text/plain".into(), max_bytes: 64 },
    );
    let a2 = r2.iter().find_map(|e| match e {
        Effect::StartRead { attempt, phase: ReadPhase::Offer, .. } => Some(*attempt),
        _ => None,
    }).expect("StartRead for text/plain");
    let c2 = step_vec(&mut seq, &mut state, Event::ReadComplete { attempt: a2, outcome: ReadOutcome::Bytes(b"ok".to_vec()) });
    assert_eq!(
        c2,
        vec![Effect::EnqueueStep {
            surface: 10,
            token: tok,
            step: FileStep::DropReadResult { read_id: 2, result: Ok(b"ok".to_vec()) },
        }]
    );

    let fin = step_vec(&mut seq, &mut state, Event::FinishAsk { surface: 10, token: tok, action: Some(DragOperation::Copy) });
    assert_eq!(fin, vec![Effect::FinishOffer(7), Effect::DestroyOffer(7), Effect::Flush]);
    assert_eq!(state, State::Idle);
}

#[test]
fn uri_list_skips_hover_read_without_file_targets_and_falls_back_for_non_local_uris() {
    let mut windows = WindowMap::default();
    let tok_mime = windows.register_with_interest(
        1,
        DropInterest { files: false, text: false, mimes: true },
    );
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let ev = route_enter(
        1,
        1,
        (0.0, 0.0),
        windows.entry_info(1),
        false,
        Some(make_offer(11, &[URI_LIST_MIME], SelectedAction::Copy)),
    );
    let fx = step_vec(&mut seq, &mut state, ev);
    assert!(!fx.iter().any(|e| matches!(e, Effect::StartRead { .. })));
    assert!(fx.iter().any(|e| matches!(
        e,
        Effect::EnqueueStep { token, step: FileStep::EnterOfferWith { mimes, .. }, .. }
            if *token == tok_mime && mimes == &[URI_LIST_MIME.to_owned()]
    )));

    // With file targets mounted, a non-local sftp:// uri-list falls back to MIME-offer mode.
    let tok_both = windows.register_with_interest(
        2,
        DropInterest { files: true, text: false, mimes: true },
    );
    let ev2 = route_enter(
        2,
        2,
        (5.0, 5.0),
        windows.entry_info(2),
        false,
        Some(make_offer(12, &[URI_LIST_MIME], SelectedAction::Copy)),
    );
    let fx2 = step_vec(&mut seq, &mut state, ev2);
    let attempt = fx2.iter().find_map(|e| match e {
        Effect::StartRead { offer: 12, attempt, phase: ReadPhase::Enter, .. } => Some(*attempt),
        _ => None,
    }).expect("enter uri-list read when file target mounted");
    let fb = step_vec(
        &mut seq,
        &mut state,
        Event::ReadComplete { attempt, outcome: ReadOutcome::Bytes(b"sftp://example.com/a.png\r\n".to_vec()) },
    );
    assert!(fb.iter().any(|e| matches!(
        e,
        Effect::EnqueueStep { token, step: FileStep::EnterOfferWith { mimes, .. }, .. }
            if *token == tok_both && mimes == &[URI_LIST_MIME.to_owned()]
    )));
}

#[test]
fn rejected_offer_cancel_and_ask_finish_follow_protocol() {
    let mut windows = WindowMap::default();
    let tok = windows.register_with_interest(
        3,
        DropInterest { files: false, text: false, mimes: true },
    );
    let mut seq = Seq::default();
    let mut state = State::Idle;

    // Reject during hover -> drop destroys without delivering or finishing.
    let ev = route_enter(1, 3, (1.0, 1.0), windows.entry_info(3), false, Some(make_offer(20, &["image/webp"], SelectedAction::Copy)));
    let _ = step_vec(&mut seq, &mut state, ev);
    let rej = step_vec(&mut seq, &mut state, Event::SetFeedback {
        surface: 3, token: tok, accepted: false, actions: DND_ACTION_NONE, preferred: DND_ACTION_NONE, position_gen: 1,
    });
    assert!(rej.contains(&Effect::AcceptOffer { offer: 20, serial: 1, mime: None }));
    let drop_rej = step_vec(&mut seq, &mut state, Event::Drop);
    assert_eq!(
        drop_rej,
        vec![
            Effect::EnqueueStep { surface: 3, token: tok, step: FileStep::Leave },
            Effect::DestroyOffer(20),
            Effect::Flush,
        ]
    );

    // Ask offer: cancel in-flight read, then finish with Move (emits SetActions + FinishOffer).
    let ev = route_enter(2, 3, (2.0, 2.0), windows.entry_info(3), false, Some(make_offer(21, &["image/png"], SelectedAction::Ask)));
    let _ = step_vec(&mut seq, &mut state, ev);
    let _ = step_vec(&mut seq, &mut state, Event::SetFeedback {
        surface: 3, token: tok, accepted: true, actions: DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK, preferred: DND_ACTION_ASK, position_gen: 1,
    });
    let _ = step_vec(&mut seq, &mut state, Event::Drop);
    let r = step_vec(&mut seq, &mut state, Event::ReadOffer {
        surface: 3, token: tok, read_id: 9, mime: "image/png".into(), max_bytes: 32,
    });
    let att = r.iter().find_map(|e| match e {
        Effect::StartRead { attempt, mime: Cow::Owned(_), .. } => Some(*attempt),
        _ => None,
    }).expect("read started");
    let cancelled = step_vec(&mut seq, &mut state, Event::CancelOfferRead { surface: 3, token: tok });
    assert_eq!(
        cancelled,
        vec![
            Effect::CancelRead(att),
            Effect::EnqueueStep {
                surface: 3,
                token: tok,
                step: FileStep::DropReadResult { read_id: 9, result: Err(DropReadError::Cancelled) },
            },
        ]
    );
    let fin = step_vec(&mut seq, &mut state, Event::FinishAsk { surface: 3, token: tok, action: Some(DragOperation::Move) });
    assert_eq!(
        fin,
        vec![
            Effect::SetActions { offer: 21, actions: DND_ACTION_MOVE, preferred: DND_ACTION_MOVE },
            Effect::FinishOffer(21),
            Effect::DestroyOffer(21),
            Effect::Flush,
        ]
    );
}
#[test]
fn hover_uri_list_preview_is_bounded_non_committing_and_cancelled_on_leave_or_drop() {
    assert!(ReadPhase::OfferPreview.is_idle());
    assert_eq!(ReadPhase::OfferPreview.timeout(), OFFER_PREVIEW_IDLE_TIMEOUT);

    let mut windows = WindowMap::default();
    let tok = windows.register_with_interest(
        4,
        DropInterest { files: false, text: false, mimes: true },
    );
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let ev = route_enter(
        1,
        4,
        (10.0, 10.0),
        windows.entry_info(4),
        false,
        Some(make_offer(30, &[URI_LIST_MIME, "image/png"], SelectedAction::Copy)),
    );
    let enter = step_vec(&mut seq, &mut state, ev);
    assert!(!enter.iter().any(|e| matches!(e, Effect::StartRead { .. })));

    // Non-uri-list MIME is refused during hover without starting a read.
    let bad = step_vec(
        &mut seq,
        &mut state,
        Event::ReadOffer { surface: 4, token: tok, read_id: 1, mime: "image/png".into(), max_bytes: 64 },
    );
    assert_eq!(
        bad,
        vec![Effect::EnqueueStep {
            surface: 4,
            token: tok,
            step: FileStep::DropReadResult { read_id: 1, result: Err(DropReadError::Unavailable) },
        }]
    );

    // text/uri-list preview clamps max_bytes and never emits AcceptOffer/SetActions/Finish/Destroy.
    let start = step_vec(
        &mut seq,
        &mut state,
        Event::ReadOffer {
            surface: 4,
            token: tok,
            read_id: 2,
            mime: URI_LIST_MIME.into(),
            max_bytes: usize::MAX,
        },
    );
    let att = start.iter().find_map(|e| match e {
        Effect::StartRead {
            offer: 30,
            mime,
            max_bytes,
            attempt,
            phase: ReadPhase::OfferPreview,
        } if mime == URI_LIST_MIME && *max_bytes == MAX_URI_LIST_BYTES => Some(*attempt),
        _ => None,
    }).expect("OfferPreview StartRead");
    assert!(!start.iter().any(|e| matches!(
        e,
        Effect::AcceptOffer { .. } | Effect::SetActions { .. } | Effect::FinishOffer(_) | Effect::DestroyOffer(_)
    )));

    // Completion keeps the offer in Hovering; stationary SetFeedback updates actions.
    let done = step_vec(
        &mut seq,
        &mut state,
        Event::ReadComplete { attempt: att, outcome: ReadOutcome::Bytes(b"sftp://h/a\r\n".to_vec()) },
    );
    assert_eq!(
        done,
        vec![Effect::EnqueueStep {
            surface: 4,
            token: tok,
            step: FileStep::DropReadResult { read_id: 2, result: Ok(b"sftp://h/a\r\n".to_vec()) },
        }]
    );
    assert!(matches!(state, State::Hovering { .. }));
    let fb = step_vec(
        &mut seq,
        &mut state,
        Event::SetFeedback {
            surface: 4,
            token: tok,
            accepted: true,
            actions: DND_ACTION_MOVE,
            preferred: DND_ACTION_MOVE,
            position_gen: 1,
        },
    );
    assert_eq!(
        fb,
        vec![
            Effect::SetActions { offer: 30, actions: DND_ACTION_MOVE, preferred: DND_ACTION_MOVE },
            Effect::Flush,
        ]
    );

    // In-flight preview is cancelled on Leave.
    let s2 = step_vec(
        &mut seq,
        &mut state,
        Event::ReadOffer { surface: 4, token: tok, read_id: 3, mime: URI_LIST_MIME.into(), max_bytes: 128 },
    );
    let att2 = s2.iter().find_map(|e| match e {
        Effect::StartRead { attempt, .. } => Some(*attempt),
        _ => None,
    }).expect("second preview");
    let leave = step_vec(&mut seq, &mut state, Event::Leave);
    assert!(leave.contains(&Effect::CancelRead(att2)));
    assert!(leave.contains(&Effect::EnqueueStep {
        surface: 4,
        token: tok,
        step: FileStep::DropReadResult { read_id: 3, result: Err(DropReadError::Cancelled) },
    }));

    // In-flight preview is cancelled on Drop and transitions cleanly to OpenOffer.
    let ev2 = route_enter(
        2,
        4,
        (10.0, 10.0),
        windows.entry_info(4),
        false,
        Some(make_offer(31, &[URI_LIST_MIME], SelectedAction::Copy)),
    );
    let _ = step_vec(&mut seq, &mut state, ev2);
    let s3 = step_vec(
        &mut seq,
        &mut state,
        Event::ReadOffer { surface: 4, token: tok, read_id: 4, mime: URI_LIST_MIME.into(), max_bytes: 128 },
    );
    let att3 = s3.iter().find_map(|e| match e {
        Effect::StartRead { attempt, .. } => Some(*attempt),
        _ => None,
    }).expect("third preview");
    let drop_fx = step_vec(&mut seq, &mut state, Event::Drop);
    assert!(drop_fx.contains(&Effect::CancelRead(att3)));
    assert!(matches!(state, State::OpenOffer(_)));

    // Non-local fallback from Fetching serves cached bytes without a second pipe read.
    let tok_both = windows.register_with_interest(
        5,
        DropInterest { files: true, text: false, mimes: true },
    );
    let ev3 = route_enter(
        3,
        5,
        (0.0, 0.0),
        windows.entry_info(5),
        false,
        Some(make_offer(32, &[URI_LIST_MIME], SelectedAction::Copy)),
    );
    let enter3 = step_vec(&mut seq, &mut state, ev3);
    let fetch_att = enter3.iter().find_map(|e| match e {
        Effect::StartRead { attempt, phase: ReadPhase::Enter, .. } => Some(*attempt),
        _ => None,
    }).expect("enter fetch");
    let _ = step_vec(
        &mut seq,
        &mut state,
        Event::ReadComplete { attempt: fetch_att, outcome: ReadOutcome::Bytes(b"smb://srv/a\r\n".to_vec()) },
    );
    let too_small = step_vec(
        &mut seq,
        &mut state,
        Event::ReadOffer { surface: 5, token: tok_both, read_id: 5, mime: URI_LIST_MIME.into(), max_bytes: 4 },
    );
    assert_eq!(
        too_small,
        vec![Effect::EnqueueStep {
            surface: 5,
            token: tok_both,
            step: FileStep::DropReadResult { read_id: 5, result: Err(DropReadError::TooLarge) },
        }]
    );
    let cached = step_vec(
        &mut seq,
        &mut state,
        Event::ReadOffer { surface: 5, token: tok_both, read_id: 6, mime: URI_LIST_MIME.into(), max_bytes: 64 },
    );
    assert_eq!(
        cached,
        vec![Effect::EnqueueStep {
            surface: 5,
            token: tok_both,
            step: FileStep::DropReadResult { read_id: 6, result: Ok(b"smb://srv/a\r\n".to_vec()) },
        }]
    );
}
