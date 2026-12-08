use super::{FakeVoice, Voice, VoiceError, VoiceEvent, VoicePushError, VoiceSpec, VoiceState};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn wait_until(mut predicate: impl FnMut() -> bool) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        for _ in 0..400 {
            if predicate() {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    assert!(predicate(), "condition did not become true before timeout");
}

#[test]
fn spec_validation_rejects_out_of_range_rate_and_channels() {
    let fake = FakeVoice::new();

    for bad_rate in [0, 7_999, 192_001, u32::MAX] {
        let err = Voice::open_fake(VoiceSpec::new(bad_rate, 1), &fake).unwrap_err();
        assert!(matches!(err, VoiceError::InvalidSpec(_)), "rate {bad_rate}: {err}");
    }

    for bad_channels in [0, 3, 8] {
        let err = Voice::open_fake(VoiceSpec::new(48_000, bad_channels), &fake).unwrap_err();
        assert!(
            matches!(err, VoiceError::InvalidSpec(_)),
            "channels {bad_channels}: {err}"
        );
    }

    // Valid edge values and extreme buffer durations clamp cleanly instead of failing.
    let (v_lo, mic_lo, spk_lo) = Voice::open_fake(
        VoiceSpec::new(8_000, 1)
            .mic_buffer(Duration::ZERO)
            .speaker_buffer(Duration::from_secs(600)),
        &fake,
    )
    .expect("8 kHz mono valid");
    assert_eq!(v_lo.sample_rate(), 8_000);
    assert_eq!(v_lo.channels(), 1);
    assert!(mic_lo.capacity_frames() >= 400);
    assert!(spk_lo.capacity_frames() >= 80_000);
    drop(v_lo);

    let (v_hi, _, _) = Voice::open_fake(VoiceSpec::new(192_000, 2), &fake).expect("192 kHz stereo");
    assert_eq!(v_hi.sample_rate(), 192_000);
    assert_eq!(v_hi.channels(), 2);
}

#[test]
fn open_fake_starts_stopped_allows_prequeue_and_tracks_played_frames() {
    let fake = FakeVoice::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_clone = Arc::clone(&wakes);
    let waker: rune_core::Waker = Arc::new(move || {
        wakes_clone.fetch_add(1, Ordering::Relaxed);
    });

    let (voice, mut mic, mut speaker) = Voice::open_fake(
        VoiceSpec::default()
            .sample_rate(16_000)
            .channels(1)
            .echo_cancellation(true)
            .muted(false)
            .waker(waker),
        &fake,
    )
    .expect("open_fake succeeds");

    // Starts stopped with zero device starts yet.
    assert_eq!(voice.state(), VoiceState::Stopped);
    assert_eq!(fake.start_count(), 0);
    assert!(!voice.muted());
    assert!(voice.echo_cancellation());

    // App can pre-queue speaker frames while stopped.
    assert_eq!(speaker.push(&[0.25, 0.5, 0.75, 1.0]), Ok(4));
    assert_eq!(speaker.queued_frames(), 4);
    assert_eq!(speaker.played_frames(), 0);

    // Barge-in clear drops queued audio without incrementing played_frames.
    speaker.clear();
    assert_eq!(speaker.queued_frames(), 0);
    assert_eq!(speaker.played_frames(), 0);

    assert_eq!(speaker.push(&[0.1, 0.2, 0.3]), Ok(3));

    voice.start();
    wait_until(|| voice.state() == VoiceState::Running);
    assert_eq!(fake.start_count(), 1);
    assert!(fake.is_running());
    assert!(wakes.load(Ordering::Relaxed) >= 1);
    assert_eq!(voice.take_events(), vec![VoiceEvent::Started]);

    // Simulated render callback drains speaker frames and zero-fills underrun tail.
    let mut rendered = [99.0_f32; 5];
    assert_eq!(fake.drain_speaker(&mut rendered), 3);
    assert_eq!(rendered, [0.1, 0.2, 0.3, 0.0, 0.0]);
    assert_eq!(speaker.played_frames(), 3);
    assert_eq!(speaker.queued_frames(), 0);

    // Simulated input callback feeds echo-cancelled mic frames.
    assert_eq!(fake.push_mic(&[-0.5, 0.5, 0.25]), 3);
    let mut captured = [0.0_f32; 4];
    assert_eq!(mic.read(&mut captured), 3);
    assert_eq!(&captured[..3], &[-0.5, 0.5, 0.25]);

    // Drop cleanly disposes the backend and closes both stream ends.
    drop(voice);
    assert_eq!(fake.dispose_count(), 1);
    assert!(!fake.is_running());
    assert!(mic.is_closed());
    assert!(speaker.is_closed());
    assert_eq!(speaker.push(&[0.1]), Err(VoicePushError::Closed));
}

#[test]
fn mute_zeroes_captured_samples_and_syncs_echo_cancellation() {
    let fake = FakeVoice::new();
    let (voice, mut mic, _speaker) =
        Voice::open_fake(VoiceSpec::default(), &fake).expect("open_fake succeeds");

    voice.start();
    wait_until(|| voice.state() == VoiceState::Running);

    voice.set_muted(true);
    assert!(voice.muted());
    wait_until(|| fake.muted());

    assert_eq!(fake.push_mic(&[0.8, -0.7, 0.6]), 3);
    let mut buf = [1.0_f32; 3];
    assert_eq!(mic.read(&mut buf), 3);
    assert_eq!(buf, [0.0, 0.0, 0.0]);

    voice.set_echo_cancellation(false);
    assert!(!voice.echo_cancellation());
    wait_until(|| !fake.echo_cancellation());

    voice.set_muted(false);
    wait_until(|| !fake.muted());
    assert_eq!(fake.push_mic(&[0.4, -0.4]), 2);
    assert_eq!(mic.read(&mut buf[..2]), 2);
    assert_eq!(&buf[..2], &[0.4, -0.4]);
}

#[test]
fn stereo_push_rejects_unaligned_and_full_buffers() {
    let fake = FakeVoice::new();
    let (_voice, _mic, mut speaker) = Voice::open_fake(
        VoiceSpec::new(8_000, 2).speaker_buffer(Duration::from_millis(50)),
        &fake,
    )
    .expect("open_fake succeeds");

    assert_eq!(speaker.push(&[]), Ok(0));
    assert_eq!(speaker.push(&[0.1, 0.2, 0.3]), Err(VoicePushError::Unaligned));

    let cap = speaker.capacity_frames();
    let fill = vec![0.5_f32; cap * 2];
    assert_eq!(speaker.push(&fill), Ok(cap));
    assert_eq!(speaker.push(&[1.0, 1.0]), Err(VoicePushError::Full));

    speaker.clear();
    assert_eq!(speaker.push(&[1.0, -1.0]), Ok(1));
}

#[test]
fn fake_device_change_interruption_reset_and_background_transitions() {
    let fake = FakeVoice::new().with_settle_delay(Duration::from_millis(5));
    let (voice, _mic, _speaker) =
        Voice::open_fake(VoiceSpec::default(), &fake).expect("open_fake succeeds");

    voice.start();
    wait_until(|| voice.state() == VoiceState::Running);
    let _ = voice.take_events();

    // Going to the background and returning keeps an active call running.
    fake.enter_background();
    fake.enter_foreground();
    assert_eq!(voice.state(), VoiceState::Running);
    assert!(fake.is_running());

    // Device change mid-stream settles and rebuilds.
    fake.trigger_device_change();
    wait_until(|| fake.rebuild_count() == 1 && voice.state() == VoiceState::Running);
    assert_eq!(voice.take_events(), vec![VoiceEvent::DeviceChanged]);

    // Interruption pauses, then resumes when should_resume == true.
    fake.begin_interruption();
    wait_until(|| voice.state() == VoiceState::Interrupted);
    assert!(!fake.is_running());
    fake.end_interruption(true);
    wait_until(|| voice.state() == VoiceState::Running);
    assert_eq!(
        voice.take_events(),
        vec![
            VoiceEvent::Interrupted,
            VoiceEvent::InterruptionEnded { resumed: true },
            VoiceEvent::Started,
        ]
    );

    // Media server reset rebuilds immediately.
    fake.trigger_media_server_reset();
    wait_until(|| fake.rebuild_count() == 2 && voice.state() == VoiceState::Running);
    assert_eq!(voice.take_events(), vec![VoiceEvent::MediaServerReset]);

    // Stop cleanly returns to Stopped.
    voice.stop();
    wait_until(|| voice.state() == VoiceState::Stopped);
    assert_eq!(voice.take_events(), vec![VoiceEvent::Stopped]);
}

#[test]
fn start_failure_reports_failed_state_and_recovers_on_retry() {
    let fake = FakeVoice::new();
    fake.fail_next_start("device busy");
    let (voice, _mic, _speaker) =
        Voice::open_fake(VoiceSpec::default(), &fake).expect("open_fake succeeds");

    voice.start();
    wait_until(|| matches!(voice.state(), VoiceState::Failed(_)));
    assert_eq!(voice.state(), VoiceState::Failed("device busy".to_owned()));
    assert_eq!(
        voice.take_events(),
        vec![VoiceEvent::Failed("device busy".to_owned())]
    );

    // Second start succeeds.
    voice.start();
    wait_until(|| voice.state() == VoiceState::Running);
    assert_eq!(voice.take_events(), vec![VoiceEvent::Started]);
}

#[cfg(not(any(target_os = "macos", target_os = "ios")))]
#[test]
fn open_returns_unsupported_on_non_apple_platforms() {
    let err = Voice::open(VoiceSpec::default()).unwrap_err();
    assert_eq!(err, VoiceError::Unsupported);
    assert!(err.to_string().contains("isn't supported"));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_vpio_component_is_registered_and_preflight_allows_unbundled_binary() {
    assert!(
        super::apple::has_voice_processing_component(),
        "macOS should provide kAudioUnitSubType_VoiceProcessingIO"
    );
    assert!(
        super::apple::preflight().is_ok(),
        "unbundled cargo test binary should pass Info.plist preflight"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_open_and_drop_while_stopped_never_prompts_or_blocks() {
    // `Voice::open` stays stopped until `start()`, so it never invokes TCC mic permission prompts
    // in headless SSH sessions.
    let (voice, mut mic, mut speaker) =
        Voice::open(VoiceSpec::default()).expect("Voice::open succeeds while stopped on macOS");
    assert_eq!(voice.state(), VoiceState::Stopped);
    assert_eq!(voice.sample_rate(), 48_000);
    assert_eq!(voice.channels(), 1);
    assert!(voice.echo_cancellation());
    assert!(!voice.muted());

    voice.set_muted(true);
    voice.set_echo_cancellation(false);
    assert!(voice.muted());
    assert!(!voice.echo_cancellation());

    assert_eq!(speaker.push(&[0.1, 0.2, 0.3, 0.4]), Ok(4));
    speaker.clear();
    assert_eq!(speaker.queued_frames(), 0);
    assert_eq!(speaker.played_frames(), 0);

    let mut dst = [0.0_f32; 8];
    assert_eq!(mic.read(&mut dst), 0);

    drop(voice);
    assert!(mic.is_closed());
    assert!(speaker.is_closed());
}
