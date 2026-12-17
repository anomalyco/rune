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

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn concurrent_fake_push_mic_serializes_stereo_chunks_without_loss_or_tearing() {
    use std::sync::Barrier;

    const THREADS: usize = 4;
    const ITERS: usize = 250;
    const CHUNK_FRAMES: usize = 8;
    const FRAMES_PER_THREAD: usize = ITERS * CHUNK_FRAMES;
    const TOTAL_FRAMES: usize = THREADS * FRAMES_PER_THREAD;

    let fake = FakeVoice::new();
    let (_voice, mut mic, _speaker) = Voice::open_fake(
        VoiceSpec::new(48_000, 2).mic_buffer(Duration::from_secs(1)),
        &fake,
    )
    .expect("open_fake succeeds");
    assert!(mic.capacity_frames() >= TOTAL_FRAMES);

    let barrier = Arc::new(Barrier::new(THREADS));
    let mut handles = Vec::with_capacity(THREADS);
    for tid in 0..THREADS {
        let fake = fake.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            let mut chunk = [0.0_f32; CHUNK_FRAMES * 2];
            barrier.wait();
            let mut written = 0_usize;
            for iter in 0..ITERS {
                for f in 0..CHUNK_FRAMES {
                    let seq = iter * CHUNK_FRAMES + f;
                    let tag = (tid * FRAMES_PER_THREAD + seq + 1) as f32;
                    chunk[f * 2] = tag;
                    chunk[f * 2 + 1] = -tag;
                }
                let n = fake.push_mic(&chunk);
                assert_eq!(n, CHUNK_FRAMES);
                written += n;
            }
            written
        }));
    }

    let total_written: usize = handles
        .into_iter()
        .map(|h| h.join().expect("mic producer completed"))
        .sum();
    assert_eq!(total_written, TOTAL_FRAMES);
    assert_eq!(mic.dropped_frames(), 0);
    assert_eq!(mic.available_frames(), TOTAL_FRAMES);

    let mut out = vec![0.0_f32; TOTAL_FRAMES * 2];
    let read = mic.read(&mut out);
    assert_eq!(read, TOTAL_FRAMES);
    assert_eq!(mic.available_frames(), 0);

    let mut next_seq = [0_usize; THREADS];
    for chunk in out.chunks_exact(CHUNK_FRAMES * 2) {
        let first_l = chunk[0];
        let first_tag = first_l as usize;
        assert_eq!(first_tag as f32, first_l, "non-integer tag {first_l}");
        assert!((1..=TOTAL_FRAMES).contains(&first_tag));
        let idx = first_tag - 1;
        let tid = idx / FRAMES_PER_THREAD;
        let seq_start = idx % FRAMES_PER_THREAD;
        assert_eq!(
            seq_start, next_seq[tid],
            "out-of-order or duplicated chunk for thread {tid}"
        );
        for (f, pair) in chunk.chunks_exact(2).enumerate() {
            let expected = (tid * FRAMES_PER_THREAD + seq_start + f + 1) as f32;
            assert_eq!(pair[0], expected, "interleaved or torn left sample");
            assert_eq!(pair[1], -expected, "interleaved or torn right sample");
        }
        next_seq[tid] += CHUNK_FRAMES;
    }
    assert_eq!(next_seq, [FRAMES_PER_THREAD; THREADS]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn concurrent_fake_push_mic_overflow_and_muted_preserve_accounting() {
    use std::sync::Barrier;

    const THREADS: usize = 4;
    const ITERS: usize = 200;
    const CHUNK_FRAMES: usize = 24;
    const TOTAL_SUBMITTED: usize = THREADS * ITERS * CHUNK_FRAMES;

    let fake = FakeVoice::new();
    let (voice, mut mic, _speaker) = Voice::open_fake(
        VoiceSpec::new(8_000, 2).mic_buffer(Duration::from_millis(50)),
        &fake,
    )
    .expect("open_fake succeeds");
    let cap = mic.capacity_frames();

    // Unmuted overflow contention alongside a live single consumer.
    let barrier = Arc::new(Barrier::new(THREADS + 1));
    let remaining = Arc::new(AtomicUsize::new(THREADS));
    let mut handles = Vec::with_capacity(THREADS);
    for tid in 0..THREADS {
        let fake = fake.clone();
        let barrier = Arc::clone(&barrier);
        let remaining = Arc::clone(&remaining);
        handles.push(std::thread::spawn(move || {
            let mut chunk = [0.0_f32; CHUNK_FRAMES * 2];
            barrier.wait();
            for iter in 0..ITERS {
                for f in 0..CHUNK_FRAMES {
                    let tag = (tid * ITERS * CHUNK_FRAMES + iter * CHUNK_FRAMES + f + 1) as f32;
                    chunk[f * 2] = tag;
                    chunk[f * 2 + 1] = -tag;
                }
                let _written = fake.push_mic(&chunk);
            }
            remaining.fetch_sub(1, Ordering::Release);
        }));
    }

    barrier.wait();
    let mut read_frames = 0_usize;
    let mut buf = [0.0_f32; 64];
    loop {
        let was_done = remaining.load(Ordering::Acquire) == 0;
        assert!(mic.available_frames() <= cap);
        let n = mic.read(&mut buf);
        if n > 0 {
            for pair in buf[..n * 2].chunks_exact(2) {
                assert_eq!(pair[1], -pair[0], "torn stereo frame under overflow");
                let tag = pair[0] as usize;
                assert!((1..=TOTAL_SUBMITTED).contains(&tag));
            }
            read_frames += n;
            continue;
        }
        if was_done {
            break;
        }
        std::thread::yield_now();
    }
    for h in handles {
        h.join().expect("overflow producer completed");
    }
    assert_eq!(mic.available_frames(), 0);
    assert_eq!(read_frames + mic.dropped_frames() as usize, TOTAL_SUBMITTED);

    // Muted multi-chunk loop (> 256 samples per call) stays serialized and writes pure silence.
    const MUTED_FRAMES: usize = 300;
    const MUTED_ITERS: usize = 16;
    const MUTED_SUBMITTED: usize = THREADS * MUTED_ITERS * MUTED_FRAMES;
    let drops_before = mic.dropped_frames() as usize;
    voice.set_muted(true);

    let mute_barrier = Arc::new(Barrier::new(THREADS + 1));
    let mute_remaining = Arc::new(AtomicUsize::new(THREADS));
    let mut mute_handles = Vec::with_capacity(THREADS);
    for _ in 0..THREADS {
        let fake = fake.clone();
        let barrier = Arc::clone(&mute_barrier);
        let mute_remaining = Arc::clone(&mute_remaining);
        mute_handles.push(std::thread::spawn(move || {
            let noisy = vec![0.75_f32; MUTED_FRAMES * 2];
            barrier.wait();
            for _ in 0..MUTED_ITERS {
                let _written = fake.push_mic(&noisy);
            }
            mute_remaining.fetch_sub(1, Ordering::Release);
        }));
    }

    let mut muted_read = 0_usize;
    mute_barrier.wait();
    loop {
        let was_done = mute_remaining.load(Ordering::Acquire) == 0;
        let n = mic.read(&mut buf);
        if n > 0 {
            for &sample in &buf[..n * 2] {
                assert_eq!(sample.to_bits(), 0.0_f32.to_bits(), "expected muted silence");
            }
            muted_read += n;
            continue;
        }
        if was_done {
            break;
        }
        std::thread::yield_now();
    }
    for h in mute_handles {
        h.join().expect("muted producer completed");
    }
    assert_eq!(mic.available_frames(), 0);
    let muted_dropped = mic.dropped_frames() as usize - drops_before;
    assert_eq!(muted_read + muted_dropped, MUTED_SUBMITTED);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn concurrent_fake_drain_speaker_never_duplicates_or_double_counts() {
    use std::sync::Barrier;

    const THREADS: usize = 4;
    const TOTAL_FRAMES: usize = 4_000;

    let fake = FakeVoice::new();
    let (_voice, _mic, mut speaker) = Voice::open_fake(
        VoiceSpec::new(48_000, 2).speaker_buffer(Duration::from_secs(1)),
        &fake,
    )
    .expect("open_fake succeeds");

    let mut queued = Vec::with_capacity(TOTAL_FRAMES * 2);
    for tag in 1..=TOTAL_FRAMES {
        let v = tag as f32;
        queued.push(v);
        queued.push(-v);
    }
    assert_eq!(speaker.push(&queued), Ok(TOTAL_FRAMES));

    let barrier = Arc::new(Barrier::new(THREADS));
    let mut handles = Vec::with_capacity(THREADS);
    for _ in 0..THREADS {
        let fake = fake.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            // Odd length (7 stereo frames + 1 trailing sample) exercises trailing zero-fill too.
            let mut buf = [0.0_f32; 15];
            let mut tags = Vec::new();
            let mut count = 0_usize;
            barrier.wait();
            loop {
                buf.fill(999.0);
                let n = fake.drain_speaker(&mut buf);
                for &tail in &buf[n * 2..] {
                    assert_eq!(tail.to_bits(), 0.0_f32.to_bits(), "tail not zero-filled");
                }
                if n == 0 {
                    break;
                }
                for pair in buf[..n * 2].chunks_exact(2) {
                    assert_eq!(pair[1], -pair[0], "torn stereo speaker frame");
                    let tag = pair[0] as usize;
                    assert_eq!(tag as f32, pair[0], "corrupted speaker tag");
                    tags.push(tag);
                }
                count += n;
            }
            (count, tags)
        }));
    }

    let mut seen = vec![false; TOTAL_FRAMES];
    let mut total_drained = 0_usize;
    for h in handles {
        let (count, tags) = h.join().expect("speaker drainer completed");
        total_drained += count;
        for tag in tags {
            assert!((1..=TOTAL_FRAMES).contains(&tag), "out-of-range tag {tag}");
            assert!(!seen[tag - 1], "duplicate speaker frame tag {tag}");
            seen[tag - 1] = true;
        }
    }

    assert_eq!(total_drained, TOTAL_FRAMES);
    assert_eq!(speaker.played_frames(), TOTAL_FRAMES as u64);
    assert_eq!(speaker.queued_frames(), 0);
    assert!(seen.into_iter().all(|was_seen| was_seen));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn concurrent_fake_full_duplex_push_mic_and_drain_speaker_never_deadlock() {
    use std::sync::Barrier;
    use std::sync::atomic::AtomicBool;

    const MIC_THREADS: usize = 2;
    const MIC_ITERS: usize = 200;
    const MIC_CHUNK: usize = 10;
    const MIC_TOTAL: usize = MIC_THREADS * MIC_ITERS * MIC_CHUNK;

    const SPK_DRAINERS: usize = 2;
    const SPK_TOTAL: usize = 3_000;

    let fake = FakeVoice::new();
    let (voice, mut mic, mut speaker) = Voice::open_fake(
        VoiceSpec::new(8_000, 2)
            .mic_buffer(Duration::from_millis(50))
            .speaker_buffer(Duration::from_millis(50)),
        &fake,
    )
    .expect("open_fake succeeds");

    voice.start();
    wait_until(|| voice.state() == VoiceState::Running);

    let barrier = Arc::new(Barrier::new(MIC_THREADS + SPK_DRAINERS + 2));
    let mic_remaining = Arc::new(AtomicUsize::new(MIC_THREADS));
    let spk_done = Arc::new(AtomicBool::new(false));

    let mut mic_handles = Vec::with_capacity(MIC_THREADS);
    for tid in 0..MIC_THREADS {
        let fake = fake.clone();
        let barrier = Arc::clone(&barrier);
        let mic_remaining = Arc::clone(&mic_remaining);
        mic_handles.push(std::thread::spawn(move || {
            let mut chunk = [0.0_f32; MIC_CHUNK * 2];
            barrier.wait();
            for iter in 0..MIC_ITERS {
                for f in 0..MIC_CHUNK {
                    let tag = (tid * MIC_ITERS * MIC_CHUNK + iter * MIC_CHUNK + f + 1) as f32;
                    chunk[f * 2] = tag;
                    chunk[f * 2 + 1] = -tag;
                }
                let _written = fake.push_mic(&chunk);
                let _running = fake.is_running();
            }
            mic_remaining.fetch_sub(1, Ordering::Release);
        }));
    }

    let spk_writer_done = Arc::clone(&spk_done);
    let spk_writer_barrier = Arc::clone(&barrier);
    let spk_writer = std::thread::spawn(move || {
        let mut next = 1_usize;
        let mut chunk = [0.0_f32; 32];
        spk_writer_barrier.wait();
        while next <= SPK_TOTAL {
            let frames = (SPK_TOTAL - next + 1).min(chunk.len() / 2);
            for f in 0..frames {
                let v = (next + f) as f32;
                chunk[f * 2] = v;
                chunk[f * 2 + 1] = -v;
            }
            match speaker.push(&chunk[..frames * 2]) {
                Ok(n) => next += n,
                Err(VoicePushError::Full) => std::thread::yield_now(),
                Err(err) => panic!("unexpected speaker push error: {err}"),
            }
        }
        spk_writer_done.store(true, Ordering::Release);
        speaker
    });

    let mut spk_handles = Vec::with_capacity(SPK_DRAINERS);
    for _ in 0..SPK_DRAINERS {
        let fake = fake.clone();
        let barrier = Arc::clone(&barrier);
        let done = Arc::clone(&spk_done);
        spk_handles.push(std::thread::spawn(move || {
            let mut buf = [0.0_f32; 22];
            let mut tags = Vec::new();
            barrier.wait();
            loop {
                let was_done = done.load(Ordering::Acquire);
                let n = fake.drain_speaker(&mut buf);
                if n > 0 {
                    for pair in buf[..n * 2].chunks_exact(2) {
                        assert_eq!(pair[1], -pair[0], "torn duplex speaker frame");
                        tags.push(pair[0] as usize);
                    }
                    continue;
                }
                if was_done {
                    break;
                }
                std::thread::yield_now();
            }
            tags
        }));
    }

    barrier.wait();
    let mut mic_read = 0_usize;
    let mut mic_buf = [0.0_f32; 40];
    loop {
        let was_done = mic_remaining.load(Ordering::Acquire) == 0;
        let n = mic.read(&mut mic_buf);
        if n > 0 {
            for pair in mic_buf[..n * 2].chunks_exact(2) {
                assert_eq!(pair[1], -pair[0], "torn duplex mic frame");
            }
            mic_read += n;
            continue;
        }
        if was_done {
            break;
        }
        std::thread::yield_now();
    }

    for h in mic_handles {
        h.join().expect("duplex mic producer completed");
    }
    let speaker = spk_writer.join().expect("duplex speaker writer completed");
    let mut seen = vec![false; SPK_TOTAL];
    let mut total_spk = 0_usize;
    for h in spk_handles {
        for tag in h.join().expect("duplex speaker drainer completed") {
            assert!((1..=SPK_TOTAL).contains(&tag));
            assert!(!seen[tag - 1], "duplicate duplex speaker frame {tag}");
            seen[tag - 1] = true;
            total_spk += 1;
        }
    }

    assert_eq!(mic_read + mic.dropped_frames() as usize, MIC_TOTAL);
    assert_eq!(total_spk, SPK_TOTAL);
    assert_eq!(speaker.played_frames(), SPK_TOTAL as u64);
    assert!(seen.into_iter().all(|was_seen| was_seen));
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
