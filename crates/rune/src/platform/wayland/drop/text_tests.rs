//! Tests for plain-text and dual URI+text Wayland drop offers in `platform::wayland::drop::machine`.

use std::borrow::Cow;
use std::path::PathBuf;

use super::machine::{
    self, DND_ACTION_ASK, DND_ACTION_COPY, DND_ACTION_MOVE, DND_ACTION_NONE, Effect, Event,
    MAX_TEXT_DROP_BYTES, MAX_URI_LIST_BYTES, OfferSet, ReadOutcome, ReadPhase, SelectedAction,
    State, URI_LIST_MIME,
};
use crate::platform::wayland::drop::text::{TextEncoding, decode_drop_text, text_mime_priority};
use crate::Mods;
use crate::drag_out::{DragOperation, DragOperations};
use crate::machine::{Attempt, Seq};
use crate::window::FileStep;

fn step_vec(seq: &mut Seq, state: &mut State, event: Event) -> Vec<Effect> {
    machine::step(seq, state, event).into_iter().collect()
}

#[test]
fn text_mime_preference_and_exact_spelling_preserved() {
    assert_eq!(text_mime_priority("text/plain;charset=utf-8"), Some((0, TextEncoding::Utf8)));
    assert_eq!(text_mime_priority("text/plain; charset=\"UTF-8\""), Some((0, TextEncoding::Utf8)));
    assert_eq!(text_mime_priority("UTF8_STRING"), Some((1, TextEncoding::Utf8)));
    assert_eq!(text_mime_priority("text/plain"), Some((2, TextEncoding::Utf8)));
    assert_eq!(text_mime_priority("text/plain; format=flowed"), Some((2, TextEncoding::Utf8)));
    assert_eq!(text_mime_priority("TEXT"), Some((3, TextEncoding::Utf8)));
    assert_eq!(text_mime_priority("STRING"), Some((4, TextEncoding::Latin1)));

    // Unsupported charsets, non-text types, and oversized MIME strings are ignored.
    assert_eq!(text_mime_priority("text/plain;charset=utf-16"), None);
    assert_eq!(text_mime_priority("text/plain;charset=iso-8859-1"), None);
    assert_eq!(text_mime_priority("text/html"), None);
    assert_eq!(text_mime_priority("image/png"), None);
    assert_eq!(text_mime_priority(&format!("text/plain; x={}", "a".repeat(300))), None);

    // OfferSet selects highest priority and retains exact advertised string.
    let mut offers = OfferSet::default();
    offers.insert(1, 3);
    offers.add_mime(1, "STRING");
    offers.add_mime(1, "text/plain");
    offers.add_mime(1, "UTF8_STRING");
    offers.add_mime(1, "text/plain; charset=utf-8");
    offers.add_mime(1, "text/plain;charset=utf-8");
    let info = offers.take(1).expect("offer 1");
    assert!(!info.has_uri_list);
    assert_eq!(info.text_mime.as_ref().map(|t| t.mime.as_str()), Some("text/plain; charset=utf-8"));
}

#[test]
fn decode_drop_text_handles_utf8_latin1_trailing_nuls_and_empty() {
    assert_eq!(decode_drop_text(b"hello\0\0".to_vec(), TextEncoding::Utf8).as_deref(), Some("hello"));
    assert_eq!(decode_drop_text(b"\0\0".to_vec(), TextEncoding::Utf8), None);
    assert_eq!(decode_drop_text(Vec::new(), TextEncoding::Utf8), None);
    assert_eq!(decode_drop_text(vec![0x63, 0x61, 0x66, 0xe9], TextEncoding::Latin1).as_deref(), Some("café"));
    assert_eq!(decode_drop_text(vec![b'o', b'k', 0xff], TextEncoding::Utf8).as_deref(), Some("ok\u{FFFD}"));
}

#[test]
fn pure_text_offer_hovers_immediately_and_reads_on_drop() {
    let mut seq = Seq::default();
    let mut offers = OfferSet::default();
    let mut state = State::Idle;

    offers.insert(10, 3);
    offers.add_mime(10, "UTF8_STRING");
    offers.set_action(10, SelectedAction::Copy);
    let info = offers.take(10);

    let enter = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 4,
        surface: 10,
        target: Some(1),
        x: 24.0,
        y: 12.0,
        offer: info,
    });
    assert_eq!(enter, vec![
        Effect::AcceptOffer { offer: 10, serial: 4, mime: Some(Cow::Owned("UTF8_STRING".into())) },
        Effect::SetActions { offer: 10, actions: DND_ACTION_COPY, preferred: DND_ACTION_COPY },
        Effect::EnqueueStep {
            surface: 10,
            token: 1,
            step: FileStep::EnterTextWith {
                at: (24.0, 12.0),
                mods: Mods::default(),
                allowed: DragOperations::COPY,
                operation: Some(DragOperation::Copy),
            },
        },
        Effect::Flush,
    ]);

    let moved = step_vec(&mut seq, &mut state, Event::Motion { x: 50.0, y: 18.0 });
    assert_eq!(moved, vec![Effect::EnqueueStep {
        surface: 10,
        token: 1,
        step: FileStep::MoveWith {
            at: (50.0, 18.0),
            mods: Mods::default(),
            allowed: DragOperations::COPY,
            operation: Some(DragOperation::Copy),
        },
    }]);

    // SetFeedback false -> accept(None); SetFeedback true -> restores exact "UTF8_STRING" MIME.
    let refuse = step_vec(&mut seq, &mut state, Event::SetFeedback {
        surface: 10, token: 1, accepted: false, actions: DND_ACTION_NONE, preferred: DND_ACTION_NONE,
    });
    assert_eq!(refuse, vec![
        Effect::AcceptOffer { offer: 10, serial: 4, mime: None },
        Effect::SetActions { offer: 10, actions: DND_ACTION_NONE, preferred: DND_ACTION_NONE },
        Effect::Flush,
    ]);
    let accept = step_vec(&mut seq, &mut state, Event::SetFeedback {
        surface: 10, token: 1, accepted: true, actions: DND_ACTION_COPY, preferred: DND_ACTION_COPY,
    });
    assert_eq!(accept, vec![
        Effect::AcceptOffer { offer: 10, serial: 4, mime: Some(Cow::Owned("UTF8_STRING".into())) },
        Effect::SetActions { offer: 10, actions: DND_ACTION_COPY, preferred: DND_ACTION_COPY },
        Effect::Flush,
    ]);

    // Drop initiates drop-time pipe read and ignores immediate post-drop Leave.
    let drop_effects = step_vec(&mut seq, &mut state, Event::Drop);
    assert_eq!(drop_effects, vec![
        Effect::StartRead {
            offer: 10,
            mime: Cow::Owned("UTF8_STRING".into()),
            max_bytes: MAX_TEXT_DROP_BYTES,
            attempt: Attempt(1),
            phase: ReadPhase::Drop,
        },
        Effect::Flush,
    ]);
    assert!(step_vec(&mut seq, &mut state, Event::Leave).is_empty());

    let done = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: Attempt(1),
        outcome: ReadOutcome::Bytes(b"dragged text".to_vec()),
    });
    assert_eq!(done, vec![
        Effect::EnqueueStep {
            surface: 10,
            token: 1,
            step: FileStep::DropTextWith {
                text: "dragged text".into(),
                at: (50.0, 18.0),
                mods: Mods::default(),
                allowed: DragOperations::COPY,
                operation: Some(DragOperation::Copy),
            },
        },
        Effect::FinishOffer(10),
        Effect::DestroyOffer(10),
        Effect::Flush,
    ]);
    assert_eq!(state, State::Idle);
}

#[test]
fn rejected_or_failed_text_drop_emits_leave_and_never_finishes() {
    let mut seq = Seq::default();
    let mut offers = OfferSet::default();
    let mut state = State::Idle;

    // 1. Rejected by SetFeedback before drop -> Leave + Destroy without StartRead or FinishOffer.
    offers.insert(20, 3);
    offers.add_mime(20, "text/plain");
    offers.set_action(20, SelectedAction::Copy);
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 1, surface: 10, target: Some(1), x: 5.0, y: 5.0, offer: offers.take(20),
    });
    let _ = step_vec(&mut seq, &mut state, Event::SetFeedback {
        surface: 10, token: 1, accepted: false, actions: 0, preferred: 0,
    });
    assert_eq!(step_vec(&mut seq, &mut state, Event::Drop), vec![
        Effect::EnqueueStep { surface: 10, token: 1, step: FileStep::Leave },
        Effect::DestroyOffer(20),
        Effect::Flush,
    ]);

    // 2. Drop-time read timeout -> emits Leave to clear hover and destroys without FinishOffer.
    offers.insert(21, 3);
    offers.add_mime(21, "text/plain");
    offers.set_action(21, SelectedAction::Copy);
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 2, surface: 10, target: Some(1), x: 5.0, y: 5.0, offer: offers.take(21),
    });
    let _ = step_vec(&mut seq, &mut state, Event::Drop);
    let attempt = seq.current();
    assert_eq!(step_vec(&mut seq, &mut state, Event::ReadComplete { attempt, outcome: ReadOutcome::TimedOut }), vec![
        Effect::EnqueueStep { surface: 10, token: 1, step: FileStep::Leave },
        Effect::DestroyOffer(21),
        Effect::Flush,
    ]);

    // 3. New Enter interrupting an in-flight text drop read emits Leave + CancelRead + Destroy.
    offers.insert(22, 3);
    offers.add_mime(22, "text/plain");
    offers.set_action(22, SelectedAction::Copy);
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 3, surface: 10, target: Some(1), x: 5.0, y: 5.0, offer: offers.take(22),
    });
    let _ = step_vec(&mut seq, &mut state, Event::Drop);
    let reading = seq.current();
    let interrupted = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 4, surface: 10, target: Some(1), x: 6.0, y: 6.0, offer: None,
    });
    assert_eq!(interrupted, vec![
        Effect::EnqueueStep { surface: 10, token: 1, step: FileStep::Leave },
        Effect::CancelRead(reading),
        Effect::DestroyOffer(22),
        Effect::Flush,
    ]);
}

#[test]
fn dual_offer_prefers_local_files_and_falls_back_to_text_for_web_urls() {
    let mut seq = Seq::default();
    let mut offers = OfferSet::default();
    let mut state = State::Idle;

    // 1. Browser link: text/uri-list has https:// (zero local paths) + text/plain;charset=utf-8.
    offers.insert(30, 3);
    offers.add_mime(30, URI_LIST_MIME);
    offers.add_mime(30, "text/plain;charset=utf-8");
    offers.set_action(30, SelectedAction::Copy);
    let enter = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 1, surface: 10, target: Some(1), x: 10.0, y: 20.0, offer: offers.take(30),
    });
    assert!(enter.iter().any(|e| matches!(e, Effect::StartRead { max_bytes, .. } if *max_bytes == MAX_URI_LIST_BYTES)));
    let a1 = seq.current();

    let fallback = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: a1,
        outcome: ReadOutcome::Bytes(b"https://example.com/page\r\n".to_vec()),
    });
    assert_eq!(fallback, vec![
        Effect::AcceptOffer { offer: 30, serial: 1, mime: Some(Cow::Owned("text/plain;charset=utf-8".into())) },
        Effect::EnqueueStep {
            surface: 10,
            token: 1,
            step: FileStep::EnterTextWith {
                at: (10.0, 20.0),
                mods: Mods::default(),
                allowed: DragOperations::COPY,
                operation: Some(DragOperation::Copy),
            },
        },
        Effect::Flush,
    ]);

    let _ = step_vec(&mut seq, &mut state, Event::Drop);
    let a2 = seq.current();
    let delivered = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: a2,
        outcome: ReadOutcome::Bytes(b"https://example.com/page".to_vec()),
    });
    assert!(delivered.iter().any(|e| matches!(
        e,
        Effect::EnqueueStep { step: FileStep::DropTextWith { text, .. }, .. } if text == "https://example.com/page"
    )));

    // 2. Local file + text/plain -> local file wins.
    offers.insert(31, 3);
    offers.add_mime(31, URI_LIST_MIME);
    offers.add_mime(31, "text/plain;charset=utf-8");
    offers.set_action(31, SelectedAction::Copy);
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 2, surface: 10, target: Some(1), x: 10.0, y: 20.0, offer: offers.take(31),
    });
    let a3 = seq.current();
    let files_hover = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: a3,
        outcome: ReadOutcome::Bytes(b"file:///tmp/report.pdf\r\n".to_vec()),
    });
    assert!(matches!(
        files_hover.as_slice(),
        [Effect::EnqueueStep { step: FileStep::EnterWith { paths, .. }, .. }] if paths == &[PathBuf::from("/tmp/report.pdf")]
    ));

    // 3. Fast drop of browser URL while fetching uri-list -> falls back to drop-time text read.
    offers.insert(32, 3);
    offers.add_mime(32, URI_LIST_MIME);
    offers.add_mime(32, "text/plain");
    offers.set_action(32, SelectedAction::Copy);
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 3, surface: 10, target: Some(1), x: 1.0, y: 2.0, offer: offers.take(32),
    });
    let a4 = seq.current();
    assert!(step_vec(&mut seq, &mut state, Event::Drop).is_empty());
    let next = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: a4,
        outcome: ReadOutcome::Bytes(b"https://example.org/\r\n".to_vec()),
    });
    let a5 = seq.current();
    assert_eq!(next, vec![
        Effect::StartRead {
            offer: 32,
            mime: Cow::Owned("text/plain".into()),
            max_bytes: MAX_TEXT_DROP_BYTES,
            attempt: a5,
            phase: ReadPhase::Drop,
        },
        Effect::Flush,
    ]);
    let done = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt: a5,
        outcome: ReadOutcome::Bytes(b"https://example.org/".to_vec()),
    });
    assert!(done.iter().any(|e| matches!(
        e,
        Effect::EnqueueStep { step: FileStep::DropTextWith { text, .. }, .. } if text == "https://example.org/"
    )));
}

#[test]
fn text_ask_drop_waits_for_finish_ask() {
    let mut seq = Seq::default();
    let mut offers = OfferSet::default();
    let mut state = State::Idle;

    let all = DragOperations::COPY | DragOperations::MOVE | DragOperations::ASK;
    offers.insert(40, 3);
    offers.add_mime(40, "text/plain;charset=utf-8");
    offers.set_source_actions(40, all);
    offers.set_action(40, SelectedAction::Ask);
    let _ = step_vec(&mut seq, &mut state, Event::Enter {
        serial: 1, surface: 10, target: Some(1), x: 8.0, y: 9.0, offer: offers.take(40),
    });
    let _ = step_vec(&mut seq, &mut state, Event::SetFeedback {
        surface: 10,
        token: 1,
        accepted: true,
        actions: DND_ACTION_COPY | DND_ACTION_MOVE | DND_ACTION_ASK,
        preferred: DND_ACTION_ASK,
    });
    let _ = step_vec(&mut seq, &mut state, Event::Drop);
    let attempt = seq.current();
    let delivered = step_vec(&mut seq, &mut state, Event::ReadComplete {
        attempt,
        outcome: ReadOutcome::Bytes(b"ask-text".to_vec()),
    });
    assert!(!delivered.iter().any(|e| matches!(e, Effect::FinishOffer(_) | Effect::DestroyOffer(_))));
    assert!(matches!(state, State::AwaitingFinish { offer: 40, .. }));

    let finished = step_vec(&mut seq, &mut state, Event::FinishAsk {
        surface: 10,
        token: 1,
        action: Some(DragOperation::Move),
    });
    assert_eq!(finished, vec![
        Effect::SetActions { offer: 40, actions: DND_ACTION_MOVE, preferred: DND_ACTION_MOVE },
        Effect::FinishOffer(40),
        Effect::DestroyOffer(40),
        Effect::Flush,
    ]);
    assert_eq!(state, State::Idle);
}
