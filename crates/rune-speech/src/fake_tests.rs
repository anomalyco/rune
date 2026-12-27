//! Unit tests for [`FakeSpeech`] deterministic test driver.

#![forbid(unsafe_code)]

use crate::{
    FakeSpeech, Speech, SpeechEvent, SpeechOptions, SpeechState, SpeechVoice, SpeechVoiceQuality,
};

#[test]
fn fake_speech_voices_step_word_pause_resume_and_utf16() {
    let fake = FakeSpeech::new();
    let speech = Speech::fake(&fake);
    assert!(speech.is_available());

    fake.set_voices(vec![
        SpeechVoice::new("en-us-1", "Alex", "en-US")
            .quality(SpeechVoiceQuality::Enhanced)
            .is_default(true),
    ]);
    assert_eq!(speech.voices().len(), 1);
    assert_eq!(speech.voices()[0].name, "Alex");
    assert_eq!(speech.take_events(), vec![SpeechEvent::VoicesChanged]);

    let text = "Hello 😀 world";
    let opts = SpeechOptions::new().voice("en-us-1").rate(1.25).pitch(1.1).volume(0.8);
    let id = speech.speak(text, &opts);
    assert_eq!(speech.state(), SpeechState::Speaking);
    assert!(speech.is_speaking());
    assert!(speech.is_active());

    // Step through words deterministically.
    let w1 = fake.step_word().expect("word 1");
    assert_eq!(&text[w1.clone()], "Hello");
    assert_eq!(speech.active_word(), Some((id, w1.clone())));

    let w2 = fake.step_word().expect("word 2");
    assert_eq!(&text[w2.clone()], "😀");

    // Pause / resume cycle.
    speech.pause();
    assert_eq!(speech.state(), SpeechState::Paused);
    assert!(speech.is_paused());
    speech.resume();
    assert_eq!(speech.state(), SpeechState::Speaking);

    // Explicit UTF-16 word callback (points at "world" after 2-unit emoji: 6 + 2 + 1 = 9).
    assert!(fake.emit_word_utf16(9, 5));
    assert_eq!(speech.active_word(), Some((id, 11..16)));
    assert_eq!(&text[11..16], "world");

    // Sentence boundary tracking.
    assert!(fake.emit_sentence(0..text.len()));
    assert_eq!(speech.active_sentence(), Some((id, 0..text.len())));

    let w3 = fake.step_word().expect("word 3");
    assert_eq!(&text[w3], "world");
    assert_eq!(fake.step_word(), None);

    assert!(fake.finish_active());
    assert_eq!(speech.state(), SpeechState::Idle);
    assert_eq!(speech.active_word(), None);
    assert_eq!(speech.active_sentence(), None);
}

#[test]
fn fake_speech_voices_loaded_distinguishes_pending_from_empty() {
    let fake = FakeSpeech::new();
    let speech = Speech::fake(&fake);
    assert!(speech.voices_loaded());
    assert!(speech.voices().is_empty());

    fake.set_voices_loaded(false);
    assert!(!speech.voices_loaded());
    assert!(speech.voices().is_empty());

    fake.set_voices(Vec::new());
    assert!(speech.voices_loaded());
    assert!(speech.voices().is_empty());
    assert_eq!(speech.take_events(), vec![SpeechEvent::VoicesChanged]);

    fake.set_voices_loaded(false);
    speech.refresh_voices();
    assert!(speech.voices_loaded());
    assert_eq!(speech.take_events(), vec![SpeechEvent::VoicesChanged]);
}