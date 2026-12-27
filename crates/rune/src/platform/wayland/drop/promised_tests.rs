//! Cross-platform tests for deferred Linux/Wayland `within_app()` promised-file drops:
//! private hover-preview token registration, `AwaitingPromisedFeedback`, `ReadPhase::PromisedDrop`,
//! `hover_emitted` cleanup, text-only routing, and forged/expired token handling.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::machine::{
    self, DND_ACTION_COPY, DND_ACTION_MOVE, DND_ACTION_NONE, DropInterest, Effect, Event,
    MAX_TEXT_DROP_BYTES, MAX_URI_LIST_BYTES, OfferInfo, OfferSet, PROMISED_DROP_READ_TIMEOUT,
    PROMISED_FEEDBACK_TIMEOUT, ReadOutcome, ReadPhase, SelectedAction, State, URI_LIST_MIME,
    WindowMap, route_enter,
};
use crate::Mods;
use crate::drag_out::{DragItem, DragOperation, DragOperations};
use crate::machine::{Attempt, Seq};
use crate::platform::wayland::drag_source::mime::{
    MIME_URI_LIST, offers_from_item, session_offers_from_item,
};
use crate::platform::wayland::drag_source::promised::{
    PROMISED_HOVER_MIME_PREFIX, PromisedDragGuard, lookup_promised_hover_paths,
    promised_hover_paths,
};
use crate::window::FileStep;

fn step_vec(seq: &mut Seq, state: &mut State, event: Event) -> Vec<Effect> {
    machine::step(seq, state, event).into_iter().collect()
}

fn make_offer(id: u32, version: u32, mimes: &[&str]) -> OfferInfo {
    let mut set = OfferSet::default();
    assert_eq!(set.insert(id, version), None);
    for mime in mimes {
        set.add_mime(id, mime);
    }
    set.set_source_actions(id, DragOperations::COPY | DragOperations::MOVE);
    set.set_action(id, SelectedAction::Copy);
    set.take(id).expect("offer present")
}

#[test]
fn promised_hover_paths_gates_deduplicates_and_scopes_session_token() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c1 = Arc::clone(&calls);
    let c2 = Arc::clone(&calls);

    let external = DragItem::new().promise_bytes("a.pdf", || Ok(b"a".to_vec()));
    assert_eq!(promised_hover_paths(&external), None);
    assert!(
        !session_offers_from_item(&external)
            .iter()
            .any(|o| o.mime.starts_with(PROMISED_HOVER_MIME_PREFIX))
    );

    let plain = DragItem::new().within_app().file("/tmp/only.txt");
    assert_eq!(promised_hover_paths(&plain), None);

    let custom_uri = DragItem::new()
        .within_app()
        .data(MIME_URI_LIST, "file:///tmp/custom.txt\r\n")
        .promise_bytes("ignored.pdf", || Ok(b"x".to_vec()));
    assert_eq!(promised_hover_paths(&custom_uri), None);

    let item = DragItem::new()
        .within_app()
        .file("/tmp/existing.txt")
        .file("relative-skipped.txt")
        .promise_bytes("../report.pdf", move || {
            c1.fetch_add(1, Ordering::SeqCst);
            Ok(b"1".to_vec())
        })
        .promise_bytes("report.pdf", move || {
            c2.fetch_add(1, Ordering::SeqCst);
            Ok(b"2".to_vec())
        });

    let expected = vec![
        PathBuf::from("/tmp/existing.txt"),
        PathBuf::from("report.pdf"),
        PathBuf::from("report (2).pdf"),
    ];
    let preview = promised_hover_paths(&item).expect("preview paths");
    assert_eq!(preview.as_ref(), expected.as_slice());

    // Pure `offers_from_item` never registers a private session token.
    assert!(
        !offers_from_item(&item).iter().any(|o| o.mime.starts_with(PROMISED_HOVER_MIME_PREFIX))
    );

    let session_offers = session_offers_from_item(&item);
    let token = session_offers
        .iter()
        .find(|o| o.mime.starts_with(PROMISED_HOVER_MIME_PREFIX))
        .expect("session private token");
    assert!(token.lazy.is_none());
    assert!(token.bytes.is_empty());
    let token_mime = token.mime.clone();

    assert_eq!(lookup_promised_hover_paths(&token_mime), Some(expected));
    assert_eq!(
        lookup_promised_hover_paths(&format!("{PROMISED_HOVER_MIME_PREFIX}forged-0-0")),
        None
    );

    drop(session_offers);
    assert_eq!(lookup_promised_hover_paths(&token_mime), None);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn promised_enter_and_leave_never_reads_pipe_or_invokes_writers() {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let item = DragItem::new().within_app().promise_bytes("note.txt", move || {
        c.fetch_add(1, Ordering::SeqCst);
        Ok(b"hello".to_vec())
    });
    let offers = session_offers_from_item(&item);
    let token_mime = offers
        .iter()
        .find(|o| o.mime.starts_with(PROMISED_HOVER_MIME_PREFIX))
        .expect("private token")
        .mime
        .clone();

    let mut seq = Seq::default();
    let mut state = State::Idle;
    let offer = make_offer(10, 3, &[URI_LIST_MIME, &token_mime]);
    let enter = step_vec(
        &mut seq,
        &mut state,
        Event::Enter { serial: 7, surface: 1, target: Some(42), x: 12.0, y: 24.0, offer: Some(offer) },
    );
    assert_eq!(
        enter,
        vec![
            Effect::AcceptOffer { offer: 10, serial: 7, mime: Some(Cow::Borrowed(URI_LIST_MIME)) },
            Effect::SetActions { offer: 10, actions: DND_ACTION_COPY, preferred: DND_ACTION_COPY },
            Effect::EnqueueStep {
                surface: 1,
                token: 42,
                step: FileStep::EnterWith {
                    paths: vec![PathBuf::from("note.txt")],
                    at: (12.0, 24.0),
                    mods: Mods::default(),
                    allowed: DragOperations::COPY | DragOperations::MOVE,
                    operation: Some(DragOperation::Copy),
                },
            },
            Effect::Flush,
        ]
    );
    assert!(!enter.iter().any(|e| matches!(e, Effect::StartRead { .. })));

    let leave = step_vec(&mut seq, &mut state, Event::Leave);
    assert_eq!(
        leave,
        vec![
            Effect::EnqueueStep { surface: 1, token: 42, step: FileStep::Leave },
            Effect::DestroyOffer(10),
            Effect::Flush,
        ]
    );
    assert_eq!(state, State::Idle);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn promised_rejected_feedback_then_drop_never_reads_pipe() {
    let guard = PromisedDragGuard::register(Arc::from([PathBuf::from("doc.pdf")]));
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let offer = make_offer(20, 3, &[URI_LIST_MIME, guard.mime()]);
    let _ = step_vec(
        &mut seq,
        &mut state,
        Event::Enter { serial: 1, surface: 2, target: Some(9), x: 5.0, y: 6.0, offer: Some(offer) },
    );
    let _ = step_vec(
        &mut seq,
        &mut state,
        Event::SetFeedback {
            surface: 2,
            token: 9,
            accepted: false,
            actions: DND_ACTION_NONE,
            preferred: DND_ACTION_NONE,
            position_gen: 1,
        },
    );
    let drop_fx = step_vec(&mut seq, &mut state, Event::Drop);
    assert_eq!(
        drop_fx,
        vec![
            Effect::EnqueueStep { surface: 2, token: 9, step: FileStep::Leave },
            Effect::DestroyOffer(20),
            Effect::Flush,
        ]
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn promised_drop_before_feedback_waits_and_handles_accept_reject_and_teardown() {
    assert_eq!(ReadPhase::PromisedDrop.timeout(), PROMISED_DROP_READ_TIMEOUT);
    assert_eq!(PROMISED_DROP_READ_TIMEOUT, Duration::from_secs(60));

    let guard = PromisedDragGuard::register(Arc::from([PathBuf::from("staged.pdf")]));

    // 1. Accepted after immediate post-drop Leave.
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let offer = make_offer(30, 3, &[URI_LIST_MIME, guard.mime()]);
    let _ = step_vec(
        &mut seq,
        &mut state,
        Event::Enter { serial: 2, surface: 3, target: Some(11), x: 1.0, y: 2.0, offer: Some(offer) },
    );
    assert!(step_vec(&mut seq, &mut state, Event::Drop).is_empty());
    assert!(matches!(state, State::AwaitingPromisedFeedback { .. }));
    assert!(step_vec(&mut seq, &mut state, Event::Leave).is_empty());
    assert!(matches!(state, State::AwaitingPromisedFeedback { .. }));

    let fb_fx = step_vec(
        &mut seq,
        &mut state,
        Event::SetFeedback {
            surface: 3,
            token: 11,
            accepted: true,
            actions: DND_ACTION_COPY,
            preferred: DND_ACTION_COPY,
            position_gen: 1,
        },
    );
    assert_eq!(
        fb_fx,
        vec![
            Effect::StartRead {
                offer: 30,
                mime: Cow::Borrowed(URI_LIST_MIME),
                max_bytes: MAX_URI_LIST_BYTES,
                attempt: Attempt(2),
                phase: ReadPhase::PromisedDrop,
            },
            Effect::Flush,
        ]
    );
    let done = step_vec(
        &mut seq,
        &mut state,
        Event::ReadComplete {
            attempt: Attempt(2),
            outcome: ReadOutcome::Bytes(b"file:///tmp/staged.pdf\r\n".to_vec()),
        },
    );
    assert_eq!(
        done,
        vec![
            Effect::EnqueueStep {
                surface: 3,
                token: 11,
                step: FileStep::DropWith {
                    paths: vec![PathBuf::from("/tmp/staged.pdf")],
                    at: (1.0, 2.0),
                    mods: Mods::default(),
                    allowed: DragOperations::COPY | DragOperations::MOVE,
                    operation: Some(DragOperation::Copy),
                },
            },
            Effect::FinishOffer(30),
            Effect::DestroyOffer(30),
            Effect::Flush,
        ]
    );
    assert_eq!(state, State::Idle);

    // 2. Rejected via SetFeedback (including v3 action mismatch).
    for (id, accepted, actions) in [(31, false, DND_ACTION_NONE), (32, true, DND_ACTION_MOVE)] {
        let offer = make_offer(id, 3, &[URI_LIST_MIME, guard.mime()]);
        let _ = step_vec(
            &mut seq,
            &mut state,
            Event::Enter { serial: id, surface: 3, target: Some(11), x: 0.0, y: 0.0, offer: Some(offer) },
        );
        assert!(step_vec(&mut seq, &mut state, Event::Drop).is_empty());
        let rej = step_vec(
            &mut seq,
            &mut state,
            Event::SetFeedback { surface: 3, token: 11, accepted, actions, preferred: actions, position_gen: 1 },
        );
        assert_eq!(
            rej,
            vec![
                Effect::EnqueueStep { surface: 3, token: 11, step: FileStep::Leave },
                Effect::DestroyOffer(id),
                Effect::Flush,
            ]
        );
        assert_eq!(state, State::Idle);
    }

    // 3. Replacement (tear_down_active with emit_leave = true) emits Leave + Destroy + Flush.
    let offer = make_offer(33, 3, &[URI_LIST_MIME, guard.mime()]);
    let _ = step_vec(
        &mut seq,
        &mut state,
        Event::Enter { serial: 33, surface: 3, target: Some(11), x: 0.0, y: 0.0, offer: Some(offer) },
    );
    assert!(step_vec(&mut seq, &mut state, Event::Drop).is_empty());
    assert_eq!(
        step_vec(&mut seq, &mut state, Event::EnterForeign { offer: None }),
        vec![
            Effect::EnqueueStep { surface: 3, token: 11, step: FileStep::Leave },
            Effect::DestroyOffer(33),
            Effect::Flush,
        ]
    );

    // 4. UnregisterWindow & Gone destroy without Leave.
    for (id, ev) in [
        (34, Event::UnregisterWindow { surface: 3, token: 11 }),
        (35, Event::Gone),
    ] {
        let offer = make_offer(id, 3, &[URI_LIST_MIME, guard.mime()]);
        let _ = step_vec(
            &mut seq,
            &mut state,
            Event::Enter { serial: id, surface: 3, target: Some(11), x: 0.0, y: 0.0, offer: Some(offer) },
        );
        assert!(step_vec(&mut seq, &mut state, Event::Drop).is_empty());
        assert_eq!(step_vec(&mut seq, &mut state, ev), vec![Effect::DestroyOffer(id), Effect::Flush]);
    }
}

#[test]
fn promised_drop_failure_and_teardown_emit_leave_without_finish() {
    let guard = PromisedDragGuard::register(Arc::from([PathBuf::from("big.bin")]));
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let offer = make_offer(40, 3, &[URI_LIST_MIME, guard.mime()]);
    let _ = step_vec(
        &mut seq,
        &mut state,
        Event::Enter { serial: 1, surface: 4, target: Some(7), x: 0.0, y: 0.0, offer: Some(offer) },
    );
    let _ = step_vec(
        &mut seq,
        &mut state,
        Event::SetFeedback {
            surface: 4,
            token: 7,
            accepted: true,
            actions: DND_ACTION_COPY,
            preferred: DND_ACTION_COPY,
            position_gen: 1,
        },
    );
    let drop_fx = step_vec(&mut seq, &mut state, Event::Drop);
    assert_eq!(
        drop_fx,
        vec![
            Effect::StartRead {
                offer: 40,
                mime: Cow::Borrowed(URI_LIST_MIME),
                max_bytes: MAX_URI_LIST_BYTES,
                attempt: Attempt(1),
                phase: ReadPhase::PromisedDrop,
            },
            Effect::Flush,
        ]
    );
    let fail = step_vec(
        &mut seq,
        &mut state,
        Event::ReadComplete { attempt: Attempt(1), outcome: ReadOutcome::TimedOut },
    );
    assert_eq!(
        fail,
        vec![
            Effect::EnqueueStep { surface: 4, token: 7, step: FileStep::Leave },
            Effect::DestroyOffer(40),
            Effect::Flush,
        ]
    );
    assert_eq!(state, State::Idle);

    // Tear-down while Dropping also emits FileStep::Leave before CancelRead + DestroyOffer.
    let offer = make_offer(41, 3, &[URI_LIST_MIME, guard.mime()]);
    let _ = step_vec(
        &mut seq,
        &mut state,
        Event::Enter { serial: 2, surface: 4, target: Some(7), x: 0.0, y: 0.0, offer: Some(offer) },
    );
    let _ = step_vec(
        &mut seq,
        &mut state,
        Event::SetFeedback {
            surface: 4,
            token: 7,
            accepted: true,
            actions: DND_ACTION_COPY,
            preferred: DND_ACTION_COPY,
            position_gen: 1,
        },
    );
    let _ = step_vec(&mut seq, &mut state, Event::Drop);
    assert_eq!(
        step_vec(&mut seq, &mut state, Event::EnterForeign { offer: None }),
        vec![
            Effect::EnqueueStep { surface: 4, token: 7, step: FileStep::Leave },
            Effect::CancelRead(Attempt(2)),
            Effect::DestroyOffer(41),
            Effect::Flush,
        ]
    );
}

#[test]
fn promised_fallback_text_propagates_hover_emitted_and_text_only_window_skips_uri() {
    let guard = PromisedDragGuard::register(Arc::from([PathBuf::from("clip.txt")]));
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let offer = make_offer(50, 3, &[URI_LIST_MIME, guard.mime(), "text/plain;charset=utf-8"]);
    let _ = step_vec(
        &mut seq,
        &mut state,
        Event::Enter { serial: 1, surface: 5, target: Some(3), x: 0.0, y: 0.0, offer: Some(offer) },
    );
    let _ = step_vec(
        &mut seq,
        &mut state,
        Event::SetFeedback {
            surface: 5,
            token: 3,
            accepted: true,
            actions: DND_ACTION_COPY,
            preferred: DND_ACTION_COPY,
            position_gen: 1,
        },
    );
    let _ = step_vec(&mut seq, &mut state, Event::Drop);
    let uri_fail = step_vec(
        &mut seq,
        &mut state,
        Event::ReadComplete { attempt: Attempt(1), outcome: ReadOutcome::Error },
    );
    assert_eq!(
        uri_fail,
        vec![
            Effect::StartRead {
                offer: 50,
                mime: Cow::Owned("text/plain;charset=utf-8".to_owned()),
                max_bytes: MAX_TEXT_DROP_BYTES,
                attempt: Attempt(2),
                phase: ReadPhase::Drop,
            },
            Effect::Flush,
        ]
    );
    let text_fail = step_vec(
        &mut seq,
        &mut state,
        Event::ReadComplete { attempt: Attempt(2), outcome: ReadOutcome::Error },
    );
    assert_eq!(
        text_fail,
        vec![
            Effect::EnqueueStep { surface: 5, token: 3, step: FileStep::Leave },
            Effect::DestroyOffer(50),
            Effect::Flush,
        ]
    );

    // Text-only registered window strips URI/promised fields in `route_enter`.
    let mut windows = WindowMap::default();
    let tok = windows.register_with_interest(9, DropInterest { files: false, text: true, mimes: false });
    let dual = make_offer(51, 3, &[URI_LIST_MIME, guard.mime(), "text/plain"]);
    let ev = route_enter(4, 9, (2.0, 3.0), windows.entry_info(9), false, Some(dual));
    let fx = step_vec(&mut seq, &mut state, ev);
    assert!(fx.iter().any(|e| matches!(
        e,
        Effect::EnqueueStep { surface: 9, token, step: FileStep::EnterTextWith { .. } } if *token == tok
    )));
    assert!(!fx.iter().any(|e| matches!(
        e,
        Effect::EnqueueStep { step: FileStep::EnterWith { .. }, .. } | Effect::StartRead { .. }
    )));
}

#[test]
fn forged_or_expired_token_fetches_normally_and_muted_rejects() {
    let forged = make_offer(60, 3, &[URI_LIST_MIME, &format!("{PROMISED_HOVER_MIME_PREFIX}1-2-3")]);
    assert!(forged.promised_hover_paths.is_none());

    let guard = PromisedDragGuard::register(Arc::from([PathBuf::from("gone.txt")]));
    let expired_mime = guard.mime().to_owned();
    let live_offer = make_offer(61, 3, &[URI_LIST_MIME, guard.mime()]);
    drop(guard);
    let expired = make_offer(62, 3, &[URI_LIST_MIME, &expired_mime]);
    assert!(expired.promised_hover_paths.is_none());

    let mut seq = Seq::default();
    let mut state = State::Idle;
    let fx = step_vec(
        &mut seq,
        &mut state,
        Event::Enter { serial: 1, surface: 6, target: Some(1), x: 0.0, y: 0.0, offer: Some(forged) },
    );
    assert!(fx.iter().any(|e| matches!(e, Effect::StartRead { phase: ReadPhase::Enter, .. })));

    let mut windows = WindowMap::default();
    let _tok = windows.register(6);
    let muted_ev = route_enter(2, 6, (0.0, 0.0), windows.entry_info(6), true, Some(live_offer));
    let muted_fx = step_vec(&mut seq, &mut state, muted_ev);
    assert!(muted_fx.iter().any(|e| matches!(e, Effect::AcceptOffer { offer: 61, mime: None, .. })));
    assert!(!muted_fx.iter().any(|e| matches!(
        e,
        Effect::StartRead { offer: 61, .. } | Effect::EnqueueStep { step: FileStep::EnterWith { .. }, .. }
    )));
}

#[test]
fn promised_motion_invalidates_feedback_and_ignores_stale_generation() {
    let guard = PromisedDragGuard::register(Arc::from([PathBuf::from("secret.pdf")]));
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let offer = make_offer(70, 3, &[URI_LIST_MIME, guard.mime()]);
    let _ = step_vec(
        &mut seq,
        &mut state,
        Event::Enter { serial: 1, surface: 7, target: Some(5), x: 10.0, y: 10.0, offer: Some(offer) },
    );

    // Accept at initial position (position_gen == 1).
    let _ = step_vec(
        &mut seq,
        &mut state,
        Event::SetFeedback {
            surface: 7,
            token: 5,
            accepted: true,
            actions: DND_ACTION_COPY,
            preferred: DND_ACTION_COPY,
            position_gen: 1,
        },
    );

    // Stationary motion preserves feedback_ready and position_gen.
    let _ = step_vec(&mut seq, &mut state, Event::Motion { x: 10.0, y: 10.0 });
    assert!(matches!(
        &state,
        State::Hovering { active, payload: super::machine::HoverPayload::Promised { feedback_ready: true, .. } }
            if active.position_gen == 1
    ));

    // Moving to a new (rejecting) position invalidates feedback_ready and bumps position_gen to 2.
    let _ = step_vec(&mut seq, &mut state, Event::Motion { x: 90.0, y: 90.0 });
    assert!(matches!(
        &state,
        State::Hovering { active, payload: super::machine::HoverPayload::Promised { feedback_ready: false, .. } }
            if active.position_gen == 2
    ));

    // Stale accepting feedback for gen 1 while hovering must be ignored.
    assert!(
        step_vec(
            &mut seq,
            &mut state,
            Event::SetFeedback {
                surface: 7,
                token: 5,
                accepted: true,
                actions: DND_ACTION_COPY,
                preferred: DND_ACTION_COPY,
                position_gen: 1,
            },
        )
        .is_empty()
    );
    assert!(matches!(
        &state,
        State::Hovering { payload: super::machine::HoverPayload::Promised { feedback_ready: false, .. }, .. }
    ));

    // Dropping before gen 2 feedback arrives must wait instead of starting a pipe read.
    let drop_fx = step_vec(&mut seq, &mut state, Event::Drop);
    assert!(drop_fx.is_empty());
    assert!(matches!(state, State::AwaitingPromisedFeedback { ref active, .. } if active.position_gen == 2));

    // Stale accepting feedback for gen 1 while awaiting must still be ignored.
    assert!(
        step_vec(
            &mut seq,
            &mut state,
            Event::SetFeedback {
                surface: 7,
                token: 5,
                accepted: true,
                actions: DND_ACTION_COPY,
                preferred: DND_ACTION_COPY,
                position_gen: 1,
            },
        )
        .is_empty()
    );
    assert!(matches!(state, State::AwaitingPromisedFeedback { .. }));

    // Fresh rejecting feedback for gen 2 cancels cleanly with zero StartRead.
    let reject_fx = step_vec(
        &mut seq,
        &mut state,
        Event::SetFeedback {
            surface: 7,
            token: 5,
            accepted: false,
            actions: DND_ACTION_NONE,
            preferred: DND_ACTION_NONE,
            position_gen: 2,
        },
    );
    assert_eq!(
        reject_fx,
        vec![
            Effect::EnqueueStep { surface: 7, token: 5, step: FileStep::Leave },
            Effect::DestroyOffer(70),
            Effect::Flush,
        ]
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn promised_awaiting_feedback_times_out_and_ignores_stale_timeout() {
    assert_eq!(PROMISED_FEEDBACK_TIMEOUT, Duration::from_secs(2));
    let guard = PromisedDragGuard::register(Arc::from([PathBuf::from("hang.pdf")]));
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let offer = make_offer(80, 3, &[URI_LIST_MIME, guard.mime()]);
    let _ = step_vec(
        &mut seq,
        &mut state,
        Event::Enter { serial: 1, surface: 8, target: Some(6), x: 5.0, y: 5.0, offer: Some(offer) },
    );
    assert!(step_vec(&mut seq, &mut state, Event::Drop).is_empty());
    let attempt = match state {
        State::AwaitingPromisedFeedback { attempt, .. } => attempt,
        ref other => panic!("expected AwaitingPromisedFeedback, got {other:?}"),
    };
    // Immediate post-drop Leave keeps awaiting feedback.
    assert!(step_vec(&mut seq, &mut state, Event::Leave).is_empty());
    assert!(matches!(state, State::AwaitingPromisedFeedback { .. }));

    // Stale timeout attempt is ignored.
    assert!(
        step_vec(&mut seq, &mut state, Event::FeedbackTimeout { attempt: Attempt(attempt.0 + 99) })
            .is_empty()
    );
    assert!(matches!(state, State::AwaitingPromisedFeedback { .. }));

    // Matching timeout cancels without invoking writers.
    let timed_out = step_vec(&mut seq, &mut state, Event::FeedbackTimeout { attempt });
    assert_eq!(
        timed_out,
        vec![
            Effect::EnqueueStep { surface: 8, token: 6, step: FileStep::Leave },
            Effect::DestroyOffer(80),
            Effect::Flush,
        ]
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn dirty_tree_holds_file_move_and_defers_drop_feedback_until_next_frame() {
    #[derive(Default)]
    struct Model {
        tick: u32,
    }

    fn view(m: &Model, _: &mut crate::Cx<Model>) -> crate::El {
        let _ = m.tick;
        crate::el()
            .key("root")
            .size(200.0, 200.0)
            .child(
                crate::el()
                    .key("accept")
                    .size(100.0, 100.0)
                    .on_drop_files(|_: &mut Model, _, _| {}),
            )
    }

    let mut rt =
        crate::Runtime::new(Model::default(), view, (200.0, 200.0), crate::Env::new(true, 1.0));
    rt.frame(0.0);

    rt.drag_files_with(
        vec![PathBuf::from("secret.pdf")],
        Some((40.0, 40.0)),
        Mods::default(),
        DragOperations::COPY,
    );
    rt.frame(0.016);
    assert!(!rt.core().files_held());
    assert!(rt.drop_feedback().is_some_and(|fb| !fb.accepted_operations().is_empty()));

    let guard = PromisedDragGuard::register(Arc::from([PathBuf::from("secret.pdf")]));
    let mut seq = Seq::default();
    let mut wl_state = State::Idle;
    let offer = make_offer(90, 3, &[URI_LIST_MIME, guard.mime()]);
    let _ = step_vec(
        &mut seq,
        &mut wl_state,
        Event::Enter { serial: 1, surface: 9, target: Some(4), x: 40.0, y: 40.0, offer: Some(offer) },
    );
    let _ = step_vec(
        &mut seq,
        &mut wl_state,
        Event::SetFeedback {
            surface: 9,
            token: 4,
            accepted: true,
            actions: DND_ACTION_COPY,
            preferred: DND_ACTION_COPY,
            position_gen: 1,
        },
    );

    // Move to the rejecting empty region while dirtying the tree, and drop before frame 1 finishes.
    assert!(rt.drag_files_to_with(Some((180.0, 180.0)), Mods::default(), DragOperations::COPY));
    rt.update(|m, _| m.tick += 1);
    let _ = step_vec(&mut seq, &mut wl_state, Event::Motion { x: 180.0, y: 180.0 });
    assert!(step_vec(&mut seq, &mut wl_state, Event::Drop).is_empty());

    // Frame 1 rebuilds the dirty tree and holds the move; drop_feedback() still reports Copy.
    rt.frame(0.016);
    assert!(rt.core().files_held(), "move must stay held across dirty tree rebuild");
    assert!(rt.drop_feedback().is_some_and(|fb| !fb.accepted_operations().is_empty()));
    assert!(!crate::window::chrome::platform_sync::should_publish_drop_feedback(
        rt.core().files_held()
    ));
    assert!(matches!(wl_state, State::AwaitingPromisedFeedback { .. }));

    // Frame 2 drains the held move; files_held() clears and drop_feedback() flips to none().
    rt.frame(0.016);
    assert!(!rt.core().files_held());
    assert!(crate::window::chrome::platform_sync::should_publish_drop_feedback(
        rt.core().files_held()
    ));
    let fb = rt.drop_feedback().expect("evaluated rejecting feedback");
    assert_eq!(fb, &crate::DropFeedback::none());
    let (actions, preferred) = machine::wayland_actions_from_feedback(fb);
    let fx = step_vec(
        &mut seq,
        &mut wl_state,
        Event::SetFeedback {
            surface: 9,
            token: 4,
            accepted: !fb.accepted_operations().is_empty(),
            actions,
            preferred,
            position_gen: 2,
        },
    );
    assert_eq!(
        fx,
        vec![
            Effect::EnqueueStep { surface: 9, token: 4, step: FileStep::Leave },
            Effect::DestroyOffer(90),
            Effect::Flush,
        ]
    );
    assert_eq!(wl_state, State::Idle);
}
