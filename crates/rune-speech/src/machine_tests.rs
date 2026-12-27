//! Unit tests for the single-active-utterance FIFO speech state machine.

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::machine::MAX_EVENTS;
use crate::{
    FakeSpeech, MAX_UTTERANCE_BYTES, Speech, SpeechError, SpeechEvent, SpeechOptions, SpeechState,
};

#[test]
fn options_clamping_and_non_finite_ignored() {
    let opts = SpeechOptions::new()
        .rate(10.0)
        .pitch(0.1)
        .volume(2.5)
        .rate(f32::NAN)
        .pitch(f32::INFINITY)
        .volume(f32::NEG_INFINITY);
    assert_eq!(opts.rate_value(), 4.0);
    assert_eq!(opts.pitch_value(), 0.5);
    assert_eq!(opts.volume_value(), 1.0);

    let cleared = SpeechOptions::new().voice("v1").voice("").language("en-US").language("");
    assert_eq!(cleared.voice_id(), None);
    assert_eq!(cleared.language_tag(), None);
}

#[test]
fn speak_replaces_active_and_queued_utterances() {
    let fake = FakeSpeech::new();
    let speech = Speech::fake(&fake);
    let opts = SpeechOptions::new();

    let id1 = speech.enqueue("first", &opts);
    let id2 = speech.enqueue("second", &opts);
    assert_eq!(speech.active_utterance(), Some(id1));
    assert_eq!(speech.queued_count(), 1);

    let id3 = speech.speak("replacement", &opts);
    assert_eq!(speech.active_utterance(), Some(id3));
    assert_eq!(speech.queued_count(), 0);
    assert_eq!(speech.state(), SpeechState::Speaking);

    let events = speech.take_events();
    assert_eq!(
        events,
        vec![
            SpeechEvent::Cancelled { id: id1 },
            SpeechEvent::Cancelled { id: id2 },
        ]
    );
    assert_eq!(fake.spoken().len(), 2);
    assert_eq!(fake.spoken()[1].id, id3);
}

#[test]
fn enqueue_fifo_advances_on_finish_and_fail() {
    let fake = FakeSpeech::new();
    let speech = Speech::fake(&fake);
    let opts = SpeechOptions::new();

    let id1 = speech.enqueue("one", &opts);
    let id2 = speech.enqueue("two", &opts);
    let id3 = speech.enqueue("three", &opts);
    assert_eq!(speech.active_utterance(), Some(id1));
    assert_eq!(speech.queued_count(), 2);

    assert!(fake.emit_started());
    assert!(fake.finish_active());
    assert_eq!(speech.active_utterance(), Some(id2));
    assert_eq!(speech.queued_count(), 1);

    assert!(fake.fail_active(SpeechError::Backend("boom".into())));
    assert_eq!(speech.active_utterance(), Some(id3));
    assert_eq!(speech.queued_count(), 0);

    assert!(fake.finish_active());
    assert_eq!(speech.active_utterance(), None);
    assert_eq!(speech.state(), SpeechState::Idle);

    assert_eq!(
        speech.take_events(),
        vec![
            SpeechEvent::Started { id: id1 },
            SpeechEvent::Finished { id: id1 },
            SpeechEvent::Failed { id: id2, error: SpeechError::Backend("boom".into()) },
            SpeechEvent::Finished { id: id3 },
        ]
    );
}

#[test]
fn cancel_queued_and_active_utterances() {
    let fake = FakeSpeech::new();
    let speech = Speech::fake(&fake);
    let opts = SpeechOptions::new();

    let id1 = speech.enqueue("one", &opts);
    let id2 = speech.enqueue("two", &opts);
    let id3 = speech.enqueue("three", &opts);

    // Cancel queued utterance without disturbing active.
    assert!(speech.cancel(id2));
    assert!(!speech.cancel(id2));
    assert_eq!(speech.active_utterance(), Some(id1));
    assert_eq!(speech.queued_count(), 1);

    // Cancel active utterance -> advances immediately to id3.
    assert!(speech.cancel(id1));
    assert_eq!(speech.active_utterance(), Some(id3));
    assert_eq!(speech.queued_count(), 0);

    assert_eq!(
        speech.take_events(),
        vec![
            SpeechEvent::Cancelled { id: id2 },
            SpeechEvent::Cancelled { id: id1 },
        ]
    );
}

#[test]
fn max_utterance_bytes_and_empty_whitespace_handling() {
    let fake = FakeSpeech::new();
    let speech = Speech::fake(&fake);
    let opts = SpeechOptions::new();

    let huge = "a".repeat(MAX_UTTERANCE_BYTES + 1);
    let bad_id = speech.speak(huge, &opts);
    assert_eq!(speech.state(), SpeechState::Idle);
    assert!(fake.spoken().is_empty());
    let events = speech.take_events();
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        SpeechEvent::Failed { id, error: SpeechError::InvalidInput(_) } if *id == bad_id
    ));

    let empty_id = speech.speak("   \t\n  ", &opts);
    assert_eq!(speech.state(), SpeechState::Idle);
    assert!(fake.spoken().is_empty());
    assert_eq!(speech.take_events(), vec![SpeechEvent::Finished { id: empty_id }]);

    // Queued empty utterance finishes deterministically in FIFO order when its turn comes.
    let real_id = speech.enqueue("hi", &opts);
    let ws_id = speech.enqueue("   ", &opts);
    let tail_id = speech.enqueue("bye", &opts);
    assert!(fake.finish_active());
    assert_eq!(speech.active_utterance(), Some(tail_id));
    assert_eq!(
        speech.take_events(),
        vec![
            SpeechEvent::Finished { id: real_id },
            SpeechEvent::Finished { id: ws_id },
        ]
    );
}

#[test]
fn bounded_ring_evicts_word_events_before_lifecycle_events() {
    let fake = FakeSpeech::new();
    let speech = Speech::fake(&fake);
    let opts = SpeechOptions::new();

    let id = speech.speak("hello world", &opts);
    assert!(fake.emit_started());
    for i in 0..(MAX_EVENTS + 40) {
        let range = if i % 2 == 0 { 0..5 } else { 6..11 };
        assert!(fake.emit_word(range));
    }
    assert!(fake.finish_active());

    let events = speech.take_events();
    assert_eq!(events.len(), MAX_EVENTS);
    assert_eq!(events.first(), Some(&SpeechEvent::Started { id }));
    assert_eq!(events.last(), Some(&SpeechEvent::Finished { id }));
}

#[test]
fn waker_runs_outside_mutex_and_can_reenter_speech() {
    let fake = FakeSpeech::new();
    let speech = Speech::fake(&fake);
    let speech_in_waker = speech.clone();
    let wake_count = Arc::new(AtomicUsize::new(0));
    let count_clone = wake_count.clone();

    speech.set_waker(Arc::new(move || {
        // Re-entering `Speech` from inside the waker would deadlock if mutex were held!
        let _state = speech_in_waker.state();
        let _active = speech_in_waker.active_utterance();
        count_clone.fetch_add(1, Ordering::SeqCst);
    }));

    let _id = speech.speak("hello world", &SpeechOptions::new());
    assert!(fake.emit_started());
    assert!(fake.emit_word(0..5));
    assert!(fake.finish_active());
    assert!(wake_count.load(Ordering::SeqCst) >= 4);
}

#[test]
fn drop_of_last_clone_stops_and_shuts_down_backend() {
    let fake = FakeSpeech::new();
    let speech = Speech::fake(&fake);
    let clone = speech.clone();
    let _id = speech.speak("keep going", &SpeechOptions::new());

    drop(speech);
    assert_eq!(fake.stop_count(), 0);
    assert!(clone.is_active());

    drop(clone);
    assert_eq!(fake.stop_count(), 1);
    // Late fake events after drop are safely ignored.
    assert!(!fake.finish_active());
}

#[test]
fn deep_synchronously_failing_queue_advances_iteratively_without_stack_overflow() {
    let fake = FakeSpeech::new();
    let speech = Speech::fake(&fake);
    let opts = SpeechOptions::new();

    // Keep first utterance active while queuing 2,000 utterances, then mark backend unavailable.
    let first = speech.enqueue("seed", &opts);
    let count = 2_000usize;
    let mut last_id = first;
    for i in 0..count {
        last_id = speech.enqueue(format!("item {i}"), &opts);
    }
    assert_eq!(speech.queued_count(), count);

    fake.set_available(false);
    assert!(fake.finish_active());
    assert_eq!(speech.state(), SpeechState::Idle);
    assert_eq!(speech.queued_count(), 0);
    assert_eq!(speech.active_utterance(), None);

    let events = speech.take_events();
    assert_eq!(events.len(), MAX_EVENTS);
    assert!(matches!(
        events.last(),
        Some(SpeechEvent::Failed { id, error: SpeechError::Unavailable(_) }) if *id == last_id
    ));
}

#[test]
fn concurrent_speak_and_stop_keep_backend_serialized_with_state() {
    use std::thread;

    let fake = FakeSpeech::new();
    let speech = Speech::fake(&fake);
    let mut handles = Vec::new();
    for t in 0..4 {
        let s = speech.clone();
        handles.push(thread::spawn(move || {
            let opts = SpeechOptions::new();
            for i in 0..50 {
                let id = s.speak(format!("t{t}-{i}"), &opts);
                if i % 7 == 0 {
                    s.cancel(id);
                }
            }
        }));
    }
    for h in handles {
        h.join().expect("worker join");
    }
    speech.stop();
    assert_eq!(speech.state(), SpeechState::Idle);
    assert_eq!(speech.active_utterance(), None);
    assert_eq!(speech.queued_count(), 0);
}

#[test]
fn audio_session_option_defaults_to_duck_others_and_round_trips() {
    use crate::SpeechAudioSession;

    let def = SpeechOptions::new();
    assert_eq!(def.audio_session_policy(), SpeechAudioSession::DuckOthers);
    for policy in [
        SpeechAudioSession::DuckOthers,
        SpeechAudioSession::MixWithOthers,
        SpeechAudioSession::InterruptSpokenAudio,
        SpeechAudioSession::Exclusive,
        SpeechAudioSession::Unmanaged,
    ] {
        let opts = SpeechOptions::new().audio_session(policy);
        assert_eq!(opts.audio_session_policy(), policy);
    }
}

#[test]
fn interruption_stays_interrupted_until_explicit_resume() {
    let fake = FakeSpeech::new();
    let speech = Speech::fake(&fake);
    assert!(!fake.interrupt_active());

    let id = speech.speak("hello world", &SpeechOptions::new());
    assert!(fake.emit_started());
    assert_eq!(speech.state(), SpeechState::Speaking);

    assert!(fake.interrupt_active());
    assert_eq!(speech.state(), SpeechState::Interrupted);
    assert!(speech.is_interrupted());
    assert!(!speech.is_paused());
    assert!(speech.is_active());

    // Duplicate interruption does not emit a second event, and a pause does not overwrite it.
    assert!(fake.interrupt_active());
    speech.pause();
    assert_eq!(speech.state(), SpeechState::Interrupted);

    speech.resume();
    assert_eq!(speech.state(), SpeechState::Speaking);
    assert!(!speech.is_interrupted());

    assert_eq!(
        speech.take_events(),
        vec![
            SpeechEvent::Started { id },
            SpeechEvent::Interrupted { id },
            SpeechEvent::Resumed { id },
        ],
    );
}