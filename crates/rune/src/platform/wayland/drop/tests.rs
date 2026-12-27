use std::path::PathBuf;
use std::time::Duration;

use super::machine::{
    self, DND_ACTION_ASK, DND_ACTION_COPY, DND_ACTION_MOVE, DND_ACTION_NONE, DROP_READ_TIMEOUT,
    ENTER_READ_TIMEOUT, Effect, Event, MAX_PENDING_OFFERS, MAX_URI_LIST_BYTES, OfferInfo,
    OfferSet, ReadOutcome, ReadPhase, SelectedAction, State, WindowMap, parse_uri_list, pipe_read,
};
use crate::machine::{Attempt, Seq};
use crate::time::Instant;
use crate::window::FileStep;

use crate::drag_out::{DragOperation, DragOperations};
use crate::Mods;

use std::borrow::Cow;

#[path = "pipe_tests.rs"]
mod pipe;
#[path = "action_tests.rs"]
mod actions;
#[path = "text_tests.rs"]
mod text;
#[path = "promised_tests.rs"]
mod promised;
#[path = "offer_tests.rs"]
mod offer;

fn uri_offer(id: u32, version: u32) -> OfferInfo {
    OfferInfo { id, version, has_uri_list: true, text_mime: None, promised_hover_paths: None, source_actions: None, selected_action: SelectedAction::None, mimes: Vec::new(), wants_mimes: false }
}

fn non_uri_offer(id: u32, version: u32) -> OfferInfo {
    OfferInfo { id, version, has_uri_list: false, text_mime: None, promised_hover_paths: None, source_actions: None, selected_action: SelectedAction::None, mimes: Vec::new(), wants_mimes: false }
}

fn step_vec(seq: &mut Seq, state: &mut State, event: Event) -> Vec<Effect> {
    machine::step(seq, state, event).into_iter().collect()
}

#[test]
fn enter_accepts_uri_list_copy_only_and_starts_eager_read() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let effects = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 7,
        surface: 10,
        target: Some(1),
        x: 42.5,
        y: 18.0,
        offer: Some(uri_offer(99, 3)),
    });
    assert_eq!(effects, vec![
        Effect::AcceptOffer { offer: 99, serial: 7, mime: Some(Cow::Borrowed("text/uri-list")) },
        Effect::SetActions { offer: 99, actions: DND_ACTION_COPY, preferred: DND_ACTION_COPY },
        Effect::StartRead { offer: 99, mime: Cow::Borrowed("text/uri-list"), max_bytes: MAX_URI_LIST_BYTES, attempt: Attempt(1), phase: ReadPhase::Enter },
        Effect::Flush,
    ]);
    assert!(matches!(state, State::Fetching { ref active, attempt: Attempt(1), .. } if active.offer == 99 && active.pos == (42.5, 18.0)));

    // On protocol v2, set_actions is not sent.
    let mut state_v2 = State::Idle;
    let effects_v2 = step_vec(&mut seq, &mut state_v2, Event::Enter {
        serial: 8,
        surface: 10,
        target: Some(1),
        x: 5.0,
        y: 6.0,
        offer: Some(uri_offer(100, 2)),
    });
    assert_eq!(effects_v2, vec![
        Effect::AcceptOffer { offer: 100, serial: 8, mime: Some(Cow::Borrowed("text/uri-list")) },
        Effect::StartRead { offer: 100, mime: Cow::Borrowed("text/uri-list"), max_bytes: MAX_URI_LIST_BYTES, attempt: Attempt(2), phase: ReadPhase::Enter },
        Effect::Flush,
    ]);
}

#[test]
fn enter_motion_drop_delivers_latest_position_and_finishes_v3_offer() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 1,
        surface: 10,
        target: Some(1),
        x: 10.0,
        y: 20.0,
        offer: Some(uri_offer(50, 3)),
    });
    // Action arrives asynchronously after set_actions.
    assert!(step_vec(&mut seq, &mut state, Event::OfferAction { offer: 50, action: SelectedAction::Copy }).is_empty());
    // Motion during fetch updates the point without emitting Move before Enter.
    assert!(step_vec(&mut seq, &mut state, Event::Motion { x: 30.0, y: 40.0 }).is_empty());

    let effects = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: Attempt(1),
        outcome: ReadOutcome::Bytes(b"file:///tmp/photo.png\r\n".to_vec()),
    });
    assert_eq!(effects, vec![Effect::EnqueueStep {
        surface: 10,
        token: 1,
        step: FileStep::EnterWith {
            paths: vec![PathBuf::from("/tmp/photo.png")],
            at: (30.0, 40.0),
            mods: Mods::default(),
            allowed: DragOperations::COPY,
            operation: Some(DragOperation::Copy),
        },
    }]);

    let effects = step_vec(&mut seq, &mut state, Event::Motion { x: 64.0, y: 72.0 });
    assert_eq!(effects, vec![Effect::EnqueueStep {
        surface: 10,
        token: 1,
        step: FileStep::MoveWith {
            at: (64.0, 72.0),
            mods: Mods::default(),
            allowed: DragOperations::COPY,
            operation: Some(DragOperation::Copy),
        },
    }]);

    let effects = step_vec(&mut seq, &mut state, Event::Drop);
    assert_eq!(effects, vec![
        Effect::EnqueueStep {
            surface: 10,
            token: 1,
            step: FileStep::DropWith {
                paths: vec![PathBuf::from("/tmp/photo.png")],
                at: (64.0, 72.0),
                mods: Mods::default(),
                allowed: DragOperations::COPY,
                operation: Some(DragOperation::Copy),
            },
        },
        Effect::FinishOffer(50),
        Effect::DestroyOffer(50),
        Effect::Flush,
    ]);
    assert_eq!(state, State::Idle);

    // Immediate post-drop leave must not emit a spurious FileStep::Leave.
    assert!(step_vec(&mut seq, &mut state, Event::Leave).is_empty());
}

#[test]
fn ask_action_on_drop_never_sends_finish_and_dismisses_cleanly() {
    // Reporter's case (#1857): compositor selects DndAction::Ask under wl_data_offer v3.
    // Calling finish() while Ask is active is a fatal invalid_finish protocol error.
    let ask = SelectedAction::from_wayland_mask(DND_ACTION_ASK);
    assert_eq!(ask, SelectedAction::Ask);
    assert!(!ask.is_final_action());
    assert!(!ask.allows_copy_finish());

    // Hovering + Ask -> Drop must clear hover (Leave) and destroy without FinishOffer.
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 1, surface: 10, target: Some(1), x: 1.0, y: 2.0, offer: Some(uri_offer(51, 3)),
    });
    let _ = step_vec(&mut seq, &mut state, Event::OfferAction { offer: 51, action: ask });
    let _ = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: Attempt(1), outcome: ReadOutcome::Bytes(b"file:///tmp/a.txt\n".to_vec()),
    });
    let effects = step_vec(&mut seq, &mut state, Event::Drop);
    assert_eq!(effects, vec![
        Effect::EnqueueStep { surface: 10, token: 1, step: FileStep::Leave },
        Effect::DestroyOffer(51),
        Effect::Flush,
    ]);
    assert_eq!(state, State::Idle);

    // Fetching + Ask -> Drop cancels in-flight read and destroys without FinishOffer.
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 2, surface: 10, target: Some(1), x: 1.0, y: 2.0, offer: Some(uri_offer(52, 3)),
    });
    let _ = step_vec(&mut seq, &mut state, Event::OfferAction { offer: 52, action: ask });
    let attempt = seq.current();
    assert_eq!(step_vec(&mut seq, &mut state, Event::Drop), vec![
        Effect::CancelRead(attempt),
        Effect::DestroyOffer(52),
        Effect::Flush,
    ]);
    assert_eq!(state, State::Idle);

    // Deferred + Ask -> Drop destroys immediately without a fallback read or FinishOffer.
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 3, surface: 10, target: Some(1), x: 1.0, y: 2.0, offer: Some(uri_offer(53, 3)),
    });
    let _ = step_vec(&mut seq, &mut state, Event::OfferAction { offer: 53, action: ask });
    let attempt = seq.current();
    assert!(step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt, outcome: ReadOutcome::TimedOut,
    }).is_empty());
    assert_eq!(step_vec(&mut seq, &mut state, Event::Drop), vec![
        Effect::DestroyOffer(53),
        Effect::Flush,
    ]);
    assert_eq!(state, State::Idle);
}

#[test]
fn protocol_version_and_action_matrix_table() {
    // Mask decoding and protocol-vs-copy-only finish predicates.
    for (mask, expected, is_final, copy_ok) in [
        (DND_ACTION_NONE, SelectedAction::None, false, false),
        (DND_ACTION_COPY, SelectedAction::Copy, true, true),
        (DND_ACTION_MOVE, SelectedAction::Move, true, false),
        (DND_ACTION_ASK, SelectedAction::Ask, false, false),
        (DND_ACTION_COPY | DND_ACTION_MOVE, SelectedAction::None, false, false),
        (DND_ACTION_COPY | DND_ACTION_ASK, SelectedAction::None, false, false),
        (0xff, SelectedAction::None, false, false),
    ] {
        let action = SelectedAction::from_wayland_mask(mask);
        assert_eq!(action, expected, "mask {mask:#x}");
        assert_eq!(action.is_final_action(), is_final, "is_final {mask:#x}");
        assert_eq!(action.allows_copy_finish(), copy_ok, "allows_copy_finish {mask:#x}");
    }

    type ActionCase = (u32, Option<SelectedAction>, Option<SelectedAction>, bool, bool);
    // Protocol version x action x mid-drag action change between last motion and drop.
    let cases: &[ActionCase] = &[
        // (version, initial_action, after_motion_action, expect_drop, expect_finish)
        (1, None, None, true, false),
        (2, None, None, true, false),
        (3, None, None, false, false),
        (3, Some(SelectedAction::None), None, false, false),
        (3, Some(SelectedAction::Copy), None, true, true),
        (3, Some(SelectedAction::Move), None, false, false),
        (3, Some(SelectedAction::Ask), None, false, false),
        (4, Some(SelectedAction::Copy), None, true, true),
        (4, Some(SelectedAction::Ask), None, false, false),
        // Action changes between last motion and drop:
        (3, Some(SelectedAction::Copy), Some(SelectedAction::Ask), false, false),
        (3, Some(SelectedAction::Copy), Some(SelectedAction::Move), false, false),
        (3, Some(SelectedAction::Copy), Some(SelectedAction::None), false, false),
        (3, Some(SelectedAction::Ask), Some(SelectedAction::Copy), true, true),
        (3, Some(SelectedAction::None), Some(SelectedAction::Copy), true, true),
    ];
    for (idx, &(version, first, after_motion, expect_drop, expect_finish)) in cases.iter().enumerate() {
        let mut seq = Seq::default();
        let mut state = State::Idle;
        let offer = 200 + idx as u32;
        let enter_eff = step_vec(&mut seq, &mut state, Event::Enter {
            serial: 1, surface: 10, target: Some(1), x: 5.0, y: 6.0, offer: Some(uri_offer(offer, version)),
        });
        assert_eq!(
            enter_eff.iter().any(|e| matches!(e, Effect::SetActions { actions: DND_ACTION_COPY, preferred: DND_ACTION_COPY, .. })),
            version >= 3,
        );
        if let Some(action) = first {
            assert!(step_vec(&mut seq, &mut state, Event::OfferAction { offer, action }).is_empty());
        }
        let _ = step_vec(&mut seq, &mut state, Event::ReadComplete {
            attempt: Attempt(1), outcome: ReadOutcome::Bytes(b"file:///tmp/t.txt\n".to_vec()),
        });
        let _ = step_vec(&mut seq, &mut state, Event::Motion { x: 22.0, y: 33.0 });
        if let Some(action) = after_motion {
            let eff = step_vec(&mut seq, &mut state, Event::OfferAction { offer, action });
            if first != Some(action) {
                assert_eq!(eff.len(), 1, "case #{idx}: mid-hover action change emits MoveWith");
            }
        }
        let final_action = after_motion.or(first).unwrap_or(SelectedAction::None);
        let effects = step_vec(&mut seq, &mut state, Event::Drop);
        let mut expected = Vec::new();
        if expect_drop {
            expected.push(Effect::EnqueueStep {
                surface: 10,
                token: 1,
                step: FileStep::DropWith {
                    paths: vec![PathBuf::from("/tmp/t.txt")],
                    at: (22.0, 33.0),
                    mods: Mods::default(),
                    allowed: DragOperations::COPY,
                    operation: (version >= 3).then(|| final_action.to_drag_operation()).flatten(),
                },
            });
        } else {
            expected.push(Effect::EnqueueStep { surface: 10, token: 1, step: FileStep::Leave });
        }
        if expect_finish {
            expected.push(Effect::FinishOffer(offer));
        }
        expected.push(Effect::DestroyOffer(offer));
        expected.push(Effect::Flush);
        assert_eq!(effects, expected, "case #{idx}: v{version} {first:?} -> {after_motion:?}");
        assert_eq!(state, State::Idle);
    }
}

#[test]
fn leave_while_hovering_emits_leave_and_destroys_without_finish() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 1,
        surface: 10,
        target: Some(1),
        x: 10.0,
        y: 10.0,
        offer: Some(uri_offer(60, 3)),
    });
    let _ = step_vec(&mut seq, &mut state, Event::OfferAction { offer: 60, action: SelectedAction::Copy });
    let _ = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: Attempt(1),
        outcome: ReadOutcome::Bytes(b"file:///tmp/doc.pdf\n".to_vec()),
    });
    let effects = step_vec(&mut seq, &mut state, Event::Leave);
    assert_eq!(effects, vec![
        Effect::EnqueueStep { surface: 10, token: 1, step: FileStep::Leave },
        Effect::DestroyOffer(60),
        Effect::Flush,
    ]);
    assert_eq!(state, State::Idle);
}

#[test]
fn leave_while_fetching_cancels_read_and_discards_stale_reply() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 1,
        surface: 10,
        target: Some(1),
        x: 10.0,
        y: 10.0,
        offer: Some(uri_offer(61, 3)),
    });
    let leave = step_vec(&mut seq, &mut state, Event::Leave);
    assert_eq!(leave, vec![
        Effect::CancelRead(Attempt(1)),
        Effect::DestroyOffer(61),
        Effect::Flush,
    ]);
    assert_eq!(state, State::Idle);

    // Late worker reply from cancelled read is silently discarded.
    let stale = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: Attempt(1),
        outcome: ReadOutcome::Bytes(b"file:///tmp/late.txt\n".to_vec()),
    });
    assert!(stale.is_empty());
    assert_eq!(state, State::Idle);
}

#[test]
fn reenter_invalidates_previous_attempt_and_discards_stale_reply() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 1,
        surface: 10,
        target: Some(1),
        x: 10.0,
        y: 10.0,
        offer: Some(uri_offer(70, 3)),
    });
    let effects = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 2,
        surface: 20,
        target: Some(2),
        x: 50.0,
        y: 60.0,
        offer: Some(uri_offer(71, 3)),
    });
    assert_eq!(effects, vec![
        Effect::CancelRead(Attempt(1)),
        Effect::DestroyOffer(70),
        Effect::Flush,
        Effect::AcceptOffer { offer: 71, serial: 2, mime: Some(Cow::Borrowed("text/uri-list")) },
        Effect::SetActions { offer: 71, actions: DND_ACTION_COPY, preferred: DND_ACTION_COPY },
        Effect::StartRead { offer: 71, mime: Cow::Borrowed("text/uri-list"), max_bytes: MAX_URI_LIST_BYTES, attempt: Attempt(2), phase: ReadPhase::Enter },
        Effect::Flush,
    ]);

    // Stale reply for Attempt(1) does not disturb Attempt(2).
    assert!(step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: Attempt(1),
        outcome: ReadOutcome::Bytes(b"file:///tmp/stale.txt\n".to_vec()),
    }).is_empty());

    // Real reply for Attempt(2) lands on surface 20 / token 2.
    let active = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: Attempt(2),
        outcome: ReadOutcome::Bytes(b"file:///tmp/fresh.txt\n".to_vec()),
    });
    assert_eq!(active, vec![Effect::EnqueueStep {
        surface: 20,
        token: 2,
        step: FileStep::EnterWith {
            paths: vec![PathBuf::from("/tmp/fresh.txt")],
            at: (50.0, 60.0),
            mods: Mods::default(),
            allowed: DragOperations::COPY,
            operation: None,
        },
    }]);
}

#[test]
fn drop_while_fetching_waits_ignores_post_drop_leave_and_delivers() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 1,
        surface: 10,
        target: Some(1),
        x: 15.0,
        y: 25.0,
        offer: Some(uri_offer(80, 3)),
    });
    let _ = step_vec(&mut seq, &mut state, Event::OfferAction { offer: 80, action: SelectedAction::Copy });
    let _ = step_vec(&mut seq, &mut state, Event::Motion { x: 88.0, y: 99.0 });

    assert!(step_vec(&mut seq, &mut state, Event::Drop).is_empty());
    // Compositor emits immediate post-drop leave while pipe is still being read.
    assert!(step_vec(&mut seq, &mut state, Event::Leave).is_empty());
    assert!(matches!(state, State::Dropping { ref active, attempt: Attempt(1), fallback_available: true, .. } if active.offer == 80));

    let effects = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: Attempt(1),
        outcome: ReadOutcome::Bytes(b"file:///tmp/fast-drop.txt\n".to_vec()),
    });
    assert_eq!(effects, vec![
        Effect::EnqueueStep {
            surface: 10,
            token: 1,
            step: FileStep::DropWith {
                paths: vec![PathBuf::from("/tmp/fast-drop.txt")],
                at: (88.0, 99.0),
                mods: Mods::default(),
                allowed: DragOperations::COPY,
                operation: Some(DragOperation::Copy),
            },
        },
        Effect::FinishOffer(80),
        Effect::DestroyOffer(80),
        Effect::Flush,
    ]);
    assert_eq!(state, State::Idle);
}

#[test]
fn drop_while_fetching_runs_one_fallback_receive_then_gives_up_on_second_timeout() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 1,
        surface: 10,
        target: Some(1),
        x: 10.0,
        y: 20.0,
        offer: Some(uri_offer(81, 3)),
    });
    let _ = step_vec(&mut seq, &mut state, Event::OfferAction { offer: 81, action: SelectedAction::Copy });
    assert!(step_vec(&mut seq, &mut state, Event::Drop).is_empty());

    // Enter-read timed out: triggers one post-drop fallback receive.
    let fallback = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: Attempt(1),
        outcome: ReadOutcome::TimedOut,
    });
    assert_eq!(fallback, vec![
        Effect::StartRead { offer: 81, mime: Cow::Borrowed("text/uri-list"), max_bytes: MAX_URI_LIST_BYTES, attempt: Attempt(2), phase: ReadPhase::Drop },
        Effect::Flush,
    ]);

    // If the fallback also times out, tear down cleanly without retrying forever or calling finish.
    let done = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: Attempt(2),
        outcome: ReadOutcome::TimedOut,
    });
    assert_eq!(done, vec![Effect::DestroyOffer(81), Effect::Flush]);
    assert_eq!(state, State::Idle);
}

#[test]
fn deferred_source_runs_post_drop_fallback_and_delivers() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 1,
        surface: 10,
        target: Some(1),
        x: 5.0,
        y: 5.0,
        offer: Some(uri_offer(82, 3)),
    });
    let _ = step_vec(&mut seq, &mut state, Event::OfferAction { offer: 82, action: SelectedAction::Copy });

    // Source deferred writing on enter (0 bytes / timeout).
    assert!(step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: Attempt(1),
        outcome: ReadOutcome::Bytes(Vec::new()),
    }).is_empty());
    assert!(matches!(state, State::Deferred { ref active, .. } if active.offer == 82));

    // Motion updates stored drop point without emitting Move.
    assert!(step_vec(&mut seq, &mut state, Event::Motion { x: 120.0, y: 80.0 }).is_empty());

    let drop_effects = step_vec(&mut seq, &mut state, Event::Drop);
    assert_eq!(drop_effects, vec![
        Effect::StartRead { offer: 82, mime: Cow::Borrowed("text/uri-list"), max_bytes: MAX_URI_LIST_BYTES, attempt: Attempt(2), phase: ReadPhase::Drop },
        Effect::Flush,
    ]);

    let done = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: Attempt(2),
        outcome: ReadOutcome::Bytes(b"file:///tmp/deferred.txt\r\n".to_vec()),
    });
    assert_eq!(done, vec![
        Effect::EnqueueStep {
            surface: 10,
            token: 1,
            step: FileStep::DropWith {
                paths: vec![PathBuf::from("/tmp/deferred.txt")],
                at: (120.0, 80.0),
                mods: Mods::default(),
                allowed: DragOperations::COPY,
                operation: Some(DragOperation::Copy),
            },
        },
        Effect::FinishOffer(82),
        Effect::DestroyOffer(82),
        Effect::Flush,
    ]);
    assert_eq!(state, State::Idle);
}

#[test]
fn rejects_non_uri_list_unregistered_surface_non_file_uris_and_oversized_payload() {
    let mut seq = Seq::default();

    // Missing text/uri-list MIME type.
    let mut state = State::Idle;
    let eff = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 3,
        surface: 10,
        target: Some(1),
        x: 0.0,
        y: 0.0,
        offer: Some(non_uri_offer(90, 3)),
    });
    assert_eq!(eff, vec![
        Effect::AcceptOffer { offer: 90, serial: 3, mime: None },
        Effect::SetActions { offer: 90, actions: DND_ACTION_NONE, preferred: DND_ACTION_NONE },
        Effect::Flush,
    ]);
    assert_eq!(state, State::Rejected { offer: 90 });
    assert_eq!(step_vec(&mut seq, &mut state, Event::Leave), vec![Effect::DestroyOffer(90), Effect::Flush]);

    // Owned surface muted by an outgoing `!within_app` drag (explicit reject).
    let eff = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 4,
        surface: 999,
        target: None,
        x: 0.0,
        y: 0.0,
        offer: Some(uri_offer(91, 3)),
    });
    assert_eq!(eff, vec![
        Effect::AcceptOffer { offer: 91, serial: 4, mime: None },
        Effect::SetActions { offer: 91, actions: DND_ACTION_NONE, preferred: DND_ACTION_NONE },
        Effect::Flush,
    ]);
    assert_eq!(step_vec(&mut seq, &mut state, Event::Leave), vec![Effect::DestroyOffer(91), Effect::Flush]);

    // Payload with only non-file URIs rejects the offer.
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 5,
        surface: 10,
        target: Some(1),
        x: 0.0,
        y: 0.0,
        offer: Some(uri_offer(92, 3)),
    });
    let cur = seq.current();
    let eff = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: cur,
        outcome: ReadOutcome::Bytes(b"https://example.com/file.png\r\nfile://remote.example/a.txt\r\n".to_vec()),
    });
    assert_eq!(eff, vec![
        Effect::AcceptOffer { offer: 92, serial: 5, mime: None },
        Effect::SetActions { offer: 92, actions: DND_ACTION_NONE, preferred: DND_ACTION_NONE },
        Effect::Flush,
    ]);
    assert_eq!(state, State::Rejected { offer: 92 });

    // Oversized payload rejects the offer.
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 6,
        surface: 10,
        target: Some(1),
        x: 0.0,
        y: 0.0,
        offer: Some(uri_offer(93, 3)),
    });
    let cur = seq.current();
    let eff = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: cur,
        outcome: ReadOutcome::TooLarge,
    });
    assert_eq!(eff, vec![
        Effect::AcceptOffer { offer: 93, serial: 6, mime: None },
        Effect::SetActions { offer: 93, actions: DND_ACTION_NONE, preferred: DND_ACTION_NONE },
        Effect::Flush,
    ]);
    assert_eq!(state, State::Rejected { offer: 93 });
}

#[test]
fn unregister_window_cancels_matching_drag_only() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 1,
        surface: 10,
        target: Some(2),
        x: 10.0,
        y: 10.0,
        offer: Some(uri_offer(95, 3)),
    });
    // Old token on same surface ID does nothing.
    assert!(step_vec(&mut seq, &mut state, Event::UnregisterWindow { surface: 10, token: 1 }).is_empty());
    // Other surface does nothing.
    assert!(step_vec(&mut seq, &mut state, Event::UnregisterWindow { surface: 20, token: 2 }).is_empty());
    // Matching (surface, token) while Fetching cancels read and rejects without mid-drag destroy;
    // DestroyOffer is deferred until Leave/Drop.
    assert_eq!(
        step_vec(&mut seq, &mut state, Event::UnregisterWindow { surface: 10, token: 2 }),
        vec![
            Effect::CancelRead(Attempt(1)),
            Effect::AcceptOffer { offer: 95, serial: 1, mime: None },
            Effect::SetActions { offer: 95, actions: DND_ACTION_NONE, preferred: DND_ACTION_NONE },
            Effect::Flush,
        ],
    );
    assert_eq!(state, State::Rejected { offer: 95 });
    assert_eq!(step_vec(&mut seq, &mut state, Event::Leave), vec![Effect::DestroyOffer(95), Effect::Flush]);
    assert_eq!(state, State::Idle);

    // Matching (surface, token) while Hovering rejects and defers DestroyOffer to Leave.
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 11, surface: 10, target: Some(2), x: 1.0, y: 2.0, offer: Some(uri_offer(97, 3)),
    });
    let cur = seq.current();
    let _ = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: cur, outcome: ReadOutcome::Bytes(b"file:///tmp/a.txt\n".to_vec()),
    });
    assert_eq!(
        step_vec(&mut seq, &mut state, Event::UnregisterWindow { surface: 10, token: 2 }),
        vec![
            Effect::AcceptOffer { offer: 97, serial: 11, mime: None },
            Effect::SetActions { offer: 97, actions: DND_ACTION_NONE, preferred: DND_ACTION_NONE },
            Effect::Flush,
        ],
    );
    assert_eq!(state, State::Rejected { offer: 97 });
    assert_eq!(step_vec(&mut seq, &mut state, Event::Leave), vec![Effect::DestroyOffer(97), Effect::Flush]);

    // Seat/controller teardown (Gone) cancels reads and destroys active offers without Leave.
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 2,
        surface: 10,
        target: Some(2),
        x: 1.0,
        y: 2.0,
        offer: Some(uri_offer(96, 3)),
    });
    assert_eq!(
        step_vec(&mut seq, &mut state, Event::Gone),
        vec![Effect::CancelRead(Attempt(3)), Effect::DestroyOffer(96), Effect::Flush],
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn offer_set_bounds_pending_offers() {
    let mut set = OfferSet::default();
    for i in 1..=(MAX_PENDING_OFFERS as u32) {
        assert_eq!(set.insert(i, 3), None);
    }
    assert_eq!(set.insert(999, 3), Some(1));
    set.add_mime(999, "text/uri-list");
    set.set_action(999, SelectedAction::Copy);
    assert_eq!(set.take(999), Some(OfferInfo { id: 999, version: 3, has_uri_list: true, text_mime: None, promised_hover_paths: None, source_actions: None, selected_action: SelectedAction::Copy, mimes: vec!["text/uri-list".to_owned()], wants_mimes: false }));
    assert_eq!(set.drain_ids().len(), MAX_PENDING_OFFERS - 1);
    assert!(set.drain_ids().is_empty());
    assert_eq!(ReadPhase::Enter.timeout(), ENTER_READ_TIMEOUT);
    assert_eq!(ReadPhase::Drop.timeout(), DROP_READ_TIMEOUT);
    assert_eq!(MAX_URI_LIST_BYTES, 1024 * 1024);
}

#[test]
fn window_map_routes_per_surface_coalesces_moves_and_guards_tokens() {
    let mut map = WindowMap::default();
    let t1 = map.register(10);
    let t2 = map.register(20);
    assert_ne!(t1, t2);
    assert_eq!(map.token(10), Some(t1));
    assert_eq!(map.token(20), Some(t2));

    assert!(map.push(10, t1, FileStep::Enter(vec![PathBuf::from("/a")], Some((1.0, 2.0)))));
    assert!(map.push(10, t1, FileStep::Move((5.0, 6.0))));
    assert!(map.push(10, t1, FileStep::Move((9.0, 12.0))));
    assert!(map.push(20, t2, FileStep::Leave));

    assert_eq!(map.take(10), vec![
        FileStep::Enter(vec![PathBuf::from("/a")], Some((1.0, 2.0))),
        FileStep::Move((9.0, 12.0)),
    ]);
    assert_eq!(map.take(20), vec![FileStep::Leave]);

    // Reusing surface ID 10 issues a new token; the old token cannot push or unregister it.
    let t1_new = map.register(10);
    assert_ne!(t1, t1_new);
    assert!(!map.push(10, t1, FileStep::Leave));
    assert!(!map.unregister(10, t1));
    assert_eq!(map.token(10), Some(t1_new));
    assert!(map.unregister(10, t1_new));
    assert!(map.unregister(20, t2));
    assert!(map.is_empty());
}

#[test]
fn parse_uri_list_handles_rfc2483_encoding_and_rejects_invalid_entries() {
    let payload = concat!(
        "# RFC 2483 comment\r\n",
        "\r\n",
        "   \r\n",
        "file:///tmp/hello%20world.txt\r\n",
        "file://localhost/tmp/caf%C3%A9%231.png\n",
        "FILE:///tmp/query.rs?ignored=1#frag\r\n",
        "file://remote.example/share/foreign.txt\r\n",
        "https://example.com/not-a-file.png\r\n",
        "file:/missing-authority-slashes\r\n",
        "file:///tmp/bad%2\r\n",
        "file:///tmp/bad%ZZ.txt\r\n",
        "file:///tmp/nul%00byte.txt\r\n",
        "\0\0"
    );
    assert_eq!(parse_uri_list(payload.as_bytes()), vec![
        PathBuf::from("/tmp/hello world.txt"),
        PathBuf::from("/tmp/café#1.png"),
        PathBuf::from("/tmp/query.rs"),
    ]);
}

#[test]
fn foreign_enter_never_rejects_destroys_on_leave_and_keeps_offer_past_drop_until_next_enter() {
    let mut seq = Seq::default();
    let mut state = State::Idle;

    // Entering an unowned surface emits zero accept / set_actions / flush effects (#4240).
    assert!(step_vec(&mut seq, &mut state, Event::EnterForeign { offer: Some(200) }).is_empty());
    assert_eq!(state, State::Foreign { offer: 200, dropped: false });

    // Motion, action updates, feedback, and unrelated window unregister are no-ops on foreign drags.
    assert!(step_vec(&mut seq, &mut state, Event::Motion { x: 42.0, y: 18.0 }).is_empty());
    assert!(step_vec(&mut seq, &mut state, Event::OfferSourceActions { offer: 200, actions: DragOperations::COPY }).is_empty());
    assert!(step_vec(&mut seq, &mut state, Event::OfferAction { offer: 200, action: SelectedAction::Copy }).is_empty());
    assert!(step_vec(&mut seq, &mut state, Event::SetFeedback { surface: 10, token: 1, accepted: false, actions: 0, preferred: 0, position_gen: 0 }).is_empty());
    assert!(step_vec(&mut seq, &mut state, Event::FinishAsk { surface: 10, token: 1, action: None }).is_empty());
    assert!(step_vec(&mut seq, &mut state, Event::UnregisterWindow { surface: 10, token: 1 }).is_empty());
    assert_eq!(state, State::Foreign { offer: 200, dropped: false });

    // Leaving before drop destroys the foreign offer cleanly without leaking.
    assert_eq!(step_vec(&mut seq, &mut state, Event::Leave), vec![Effect::DestroyOffer(200), Effect::Flush]);
    assert_eq!(state, State::Idle);

    // Dropping on a foreign surface keeps the offer alive across Drop and the post-drop Leave
    // so wlroots does not cancel the sibling wl_data_device's active transfer.
    assert!(step_vec(&mut seq, &mut state, Event::EnterForeign { offer: Some(201) }).is_empty());
    assert!(step_vec(&mut seq, &mut state, Event::Drop).is_empty());
    assert_eq!(state, State::Foreign { offer: 201, dropped: true });
    assert!(step_vec(&mut seq, &mut state, Event::Drop).is_empty());
    assert!(step_vec(&mut seq, &mut state, Event::Leave).is_empty());
    assert_eq!(state, State::Foreign { offer: 201, dropped: true });

    // Next foreign enter destroys the previous dropped offer and tracks the new one without rejecting.
    assert_eq!(
        step_vec(&mut seq, &mut state, Event::EnterForeign { offer: Some(202) }),
        vec![Effect::DestroyOffer(201), Effect::Flush],
    );
    assert_eq!(state, State::Foreign { offer: 202, dropped: false });

    // Entering a registered window replaces and destroys the foreign offer, then accepts normally.
    let enter_own = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 9, surface: 10, target: Some(1), x: 5.0, y: 6.0, offer: Some(uri_offer(203, 3)),
    });
    assert_eq!(enter_own[0], Effect::DestroyOffer(202));
    assert_eq!(enter_own[1], Effect::Flush);
    assert!(enter_own.iter().any(|e| matches!(e, Effect::AcceptOffer { offer: 203, mime: Some(_), .. })));

    // Dropping onto a foreign surface followed by seat/controller teardown destroys the offer.
    let to_foreign = step_vec(&mut seq, &mut state, Event::EnterForeign { offer: Some(204) });
    assert!(to_foreign.iter().any(|e| matches!(e, Effect::DestroyOffer(203))));
    assert!(!to_foreign.iter().any(|e| matches!(e, Effect::AcceptOffer { offer: 204, .. } | Effect::SetActions { offer: 204, .. })));
    assert!(step_vec(&mut seq, &mut state, Event::Drop).is_empty());
    assert!(step_vec(&mut seq, &mut state, Event::Leave).is_empty());
    assert_eq!(step_vec(&mut seq, &mut state, Event::Gone), vec![Effect::DestroyOffer(204), Effect::Flush]);
    assert_eq!(state, State::Idle);

    // Foreign enter with offer: None stays Idle (and cleans up any prior dropped foreign offer).
    assert!(step_vec(&mut seq, &mut state, Event::EnterForeign { offer: None }).is_empty());
    assert_eq!(state, State::Idle);
    assert!(step_vec(&mut seq, &mut state, Event::EnterForeign { offer: Some(205) }).is_empty());
    assert!(step_vec(&mut seq, &mut state, Event::Drop).is_empty());
    assert_eq!(
        step_vec(&mut seq, &mut state, Event::EnterForeign { offer: None }),
        vec![Effect::DestroyOffer(205), Effect::Flush],
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn foreign_enter_ends_registered_window_hover_and_keeps_registered_rejection_and_clipboard_pending() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let mut offers = OfferSet::default();

    // Pending clipboard selection offer announced on the same device must stay intact when a drag
    // offer is claimed for a foreign surface.
    assert_eq!(offers.insert(500, 3), None);
    offers.add_mime(500, "text/plain;charset=utf-8");
    assert_eq!(offers.insert(300, 3), None);
    offers.add_mime(300, "text/uri-list");
    let hover_info = offers.take(300).expect("drag offer 300");

    // Mixed window + overlay app: drag hovers registered window first.
    let enter_eff = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 1, surface: 10, target: Some(7), x: 1.0, y: 2.0, offer: Some(hover_info),
    });
    assert!(enter_eff.iter().any(|e| matches!(e, Effect::StartRead { offer: 300, .. })));
    let attempt = seq.current();
    let read_eff = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt, outcome: ReadOutcome::Bytes(b"file:///tmp/demo.txt\n".to_vec()),
    });
    assert!(read_eff.iter().any(|e| matches!(e, Effect::EnqueueStep { surface: 10, token: 7, step: FileStep::EnterWith { .. } })));

    // Drag moves from registered window onto unowned layer-shell overlay: ends window hover and
    // destroys the old window offer without sending accept/set_actions for the foreign offer.
    assert_eq!(offers.insert(301, 3), None);
    offers.add_mime(301, "text/plain");
    let foreign_id = offers.take(301).expect("foreign offer 301").id;
    let cross_eff = step_vec(&mut seq, &mut state, Event::EnterForeign { offer: Some(foreign_id) });
    assert_eq!(cross_eff, vec![
        Effect::EnqueueStep { surface: 10, token: 7, step: FileStep::Leave },
        Effect::DestroyOffer(300),
        Effect::Flush,
    ]);
    assert_eq!(state, State::Foreign { offer: 301, dropped: false });

    // Clipboard selection offer 500 is still intact in OfferSet.
    let selection = offers.take(500).expect("clipboard offer 500 preserved");
    assert!(selection.text_mime.is_some());

    // Drag returns to registered window with an unsupported MIME -> still explicitly rejected.
    let rej_eff = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 2, surface: 10, target: Some(7), x: 3.0, y: 4.0, offer: Some(non_uri_offer(302, 3)),
    });
    assert_eq!(rej_eff, vec![
        Effect::DestroyOffer(301),
        Effect::Flush,
        Effect::AcceptOffer { offer: 302, serial: 2, mime: None },
        Effect::SetActions { offer: 302, actions: DND_ACTION_NONE, preferred: DND_ACTION_NONE },
        Effect::Flush,
    ]);
    assert_eq!(state, State::Rejected { offer: 302 });
}

#[test]
fn window_map_and_app_drag_step_map_report_pending_steps() {
    use super::app_drag::{AppDragStep, AppDragStepMap};
    use crate::app_drag::alloc_drag_id;

    let mut windows = WindowMap::default();
    assert!(!windows.has_pending_steps());
    let tok = windows.register(10);
    assert!(!windows.has_pending_steps());
    assert!(windows.push(10, tok, FileStep::Move((4.0, 8.0))));
    assert!(windows.has_pending_steps());
    assert!(windows.push(10, tok, FileStep::Move((12.0, 16.0))));
    assert!(windows.has_pending_steps());
    assert_eq!(windows.take(10).len(), 1);
    assert!(!windows.has_pending_steps());
    assert!(windows.push(10, tok, FileStep::Leave));
    assert!(windows.unregister(10, tok));
    assert!(!windows.has_pending_steps());

    let mut steps = AppDragStepMap::default();
    let drag_id = alloc_drag_id();
    assert!(!steps.has_pending_steps());
    steps.register(10, tok);
    assert!(!steps.has_pending_steps());
    assert!(steps.push(10, tok, AppDragStep::Hover { drag_id, at: (1.0, 2.0) }));
    assert!(steps.has_pending_steps());
    assert_eq!(steps.take(10).len(), 1);
    assert!(!steps.has_pending_steps());
    assert!(steps.push(10, tok, AppDragStep::Leave { drag_id }));
    assert!(steps.unregister(10, tok).is_empty());
    assert!(!steps.has_pending_steps());
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod unix_pipe_tests {
    use std::io::Write;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::time::Duration;

    use rune_wayland::protocol::wl_data_device_manager::DndAction;
    use super::super::machine::{ReadOutcome, SelectedAction};
    use crate::platform::wayland::pipe::unix::{CancelToken, DoneFlag, SignalOnDrop, THREAD_JOIN_BOUND, join_bounded, read_fd_bounded};

    fn nonblocking_pair() -> (OwnedFd, UnixStream) {
        let (rx, tx) = UnixStream::pair().expect("UnixStream::pair");
        rx.set_nonblocking(true).expect("set_nonblocking");
        (OwnedFd::from(rx), tx)
    }

    #[test]
    fn unix_pipe_reads_uri_list_over_socket_pair() {
        let (rx, mut tx) = nonblocking_pair();
        let cancel = CancelToken::new().expect("CancelToken");
        tx.write_all(b"file:///tmp/one.txt\r\nfile:///tmp/two.txt\r\n").unwrap();
        drop(tx);
        let out = read_fd_bounded(rx, &cancel, 1024, Duration::from_millis(500));
        assert_eq!(out, Some(ReadOutcome::Bytes(b"file:///tmp/one.txt\r\nfile:///tmp/two.txt\r\n".to_vec())));
    }

    #[test]
    fn unix_pipe_enforces_size_bound_over_socket_pair() {
        let (rx, mut tx) = nonblocking_pair();
        let cancel = CancelToken::new().expect("CancelToken");
        tx.write_all(&[b'a'; 65]).unwrap();
        drop(tx);
        let out = read_fd_bounded(rx, &cancel, 64, Duration::from_millis(500));
        assert_eq!(out, Some(ReadOutcome::TooLarge));
    }

    #[test]
    fn unix_pipe_times_out_on_silent_peer_over_socket_pair() {
        let (rx, _tx) = nonblocking_pair();
        let cancel = CancelToken::new().expect("CancelToken");
        let start = crate::time::now();
        let out = read_fd_bounded(rx, &cancel, 1024, Duration::from_millis(40));
        assert_eq!(out, Some(ReadOutcome::TimedOut));
        assert!(start.elapsed() >= Duration::from_millis(30));
    }

    #[test]
    fn unix_pipe_cancels_immediately_over_socket_pair() {
        let (rx, _tx) = nonblocking_pair();
        let cancel = Arc::new(CancelToken::new().expect("CancelToken"));
        let killer = cancel.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            killer.cancel();
        });
        let out = read_fd_bounded(rx, &cancel, 1024, Duration::from_secs(60));
        handle.join().unwrap();
        assert_eq!(out, None);
    }

    #[test]
    fn wayland_dnd_action_bits_match_selected_action() {
        assert_eq!(SelectedAction::from_wayland_mask(DndAction::None.bits()), SelectedAction::None);
        assert_eq!(SelectedAction::from_wayland_mask(DndAction::Copy.bits()), SelectedAction::Copy);
        assert_eq!(SelectedAction::from_wayland_mask(DndAction::Move.bits()), SelectedAction::Move);
        assert_eq!(SelectedAction::from_wayland_mask(DndAction::Ask.bits()), SelectedAction::Ask);
        assert_eq!(SelectedAction::from_wayland_mask((DndAction::Copy | DndAction::Move).bits()), SelectedAction::None);
        assert_eq!(SelectedAction::from_wayland_mask((DndAction::Copy | DndAction::Ask).bits()), SelectedAction::None);
    }

    #[test]
    fn unix_join_bounded_reaps_cancelled_thread_within_bound() {
        let (rx, _tx) = nonblocking_pair();
        let cancel = Arc::new(CancelToken::new().expect("CancelToken"));
        let worker_cancel = cancel.clone();
        let (done, signal_done) = DoneFlag::new();
        let handle = std::thread::spawn(move || {
            let _signal = SignalOnDrop(signal_done);
            let _ = read_fd_bounded(rx, &worker_cancel, 1024, Duration::from_secs(10));
        });
        cancel.cancel();
        assert!(join_bounded(handle, &done, THREAD_JOIN_BOUND), "cancelled worker must join within bound");
    }
}
