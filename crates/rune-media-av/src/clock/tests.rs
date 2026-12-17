use super::*;
use std::time::Duration;

#[test]
fn realtime_ten_minutes_ntsc_23_976_audio_slaved_drift_free() {
    let rate = FrameRate::NTSC_23_976;
    let frame_dur = rate.frame_duration_rational();
    let sample_rate = 48_000_u32;
    let total_samples = 600_u64 * u64::from(sample_rate); // 10 minutes at 48 kHz
    let quantum = 1_024_u64; // ~21.333 ms audio callbacks (~2x video rate)

    let mut clock = FrameClock::realtime(rate);
    let mut prev_frame = FrameIndex::ZERO;

    let mut samples = 0_u64;
    while samples <= total_samples {
        let step = clock.sync_audio_samples(samples, sample_rate).unwrap();
        assert!(step.frame >= prev_frame);
        assert!(step.av_offset >= RationalTime::ZERO);
        assert!(step.av_offset < frame_dur);
        assert_eq!(step.dropped_frames, 0);
        prev_frame = step.frame;
        samples += quantum;
    }

    // Exact 10-minute mark: floor(600 * 24000 / 1001) = 14385.
    let end = clock.sync_audio_samples(total_samples, sample_rate).unwrap();
    assert_eq!(end.frame, FrameIndex(14_385));
    assert!(end.av_offset >= RationalTime::ZERO);
    assert!(end.av_offset < frame_dur);
    assert_eq!(clock.total_dropped_frames(), 0);
}

#[test]
fn realtime_ten_minutes_ntsc_29_97_audio_slaved_drift_free() {
    let rate = FrameRate::NTSC_29_97;
    let frame_dur = rate.frame_duration_rational();
    let sample_rate = 48_000_u32;
    let total_samples = 600_u64 * u64::from(sample_rate);
    let quantum = 512_u64; // ~10.667 ms audio callbacks (~3x video rate)

    let mut clock = FrameClock::realtime(rate);
    let mut samples = 0_u64;
    while samples <= total_samples {
        let step = clock.sync_audio_samples(samples, sample_rate).unwrap();
        assert!(step.av_offset >= RationalTime::ZERO);
        assert!(step.av_offset < frame_dur);
        assert_eq!(step.dropped_frames, 0);
        samples += quantum;
    }

    // Exact 10-minute mark: floor(600 * 30000 / 1001) = 17982.
    let end = clock.sync_audio_samples(total_samples, sample_rate).unwrap();
    assert_eq!(end.frame, FrameIndex(17_982));
    assert!(end.av_offset >= RationalTime::ZERO);
    assert!(end.av_offset < frame_dur);
    assert_eq!(clock.total_dropped_frames(), 0);
}

#[test]
fn realtime_drops_video_frames_under_load_without_drifting_audio() {
    for (rate, expected_end_frame) in [
        (FrameRate::NTSC_23_976, FrameIndex(14_385)),
        (FrameRate::NTSC_29_97, FrameIndex(17_982)),
    ] {
        let frame_dur = rate.frame_duration_rational();
        let mut clock = FrameClock::realtime(rate);

        // First tick at 0s presents frame 0 with 0 drops.
        let first = clock.sync_audio_duration(Duration::ZERO).unwrap();
        assert_eq!(first.frame, FrameIndex::ZERO);
        assert!(first.frame_changed);
        assert_eq!(first.dropped_frames, 0);

        // Repeat poll inside frame 0 keeps the frame without dropping.
        let repeat = clock.sync_audio_duration(Duration::from_millis(8)).unwrap();
        assert_eq!(repeat.frame, FrameIndex::ZERO);
        assert!(!repeat.frame_changed);
        assert_eq!(repeat.dropped_frames, 0);

        // Simulate 10 minutes with heavy stalls (every 500 ms we jump 250 ms, dropping multiple frames).
        let mut expected_total_dropped = 0_u64;
        let mut prev = FrameIndex::ZERO;
        let mut elapsed_ms = 0_u64;
        let mut stall_countdown = 0_u32;
        while elapsed_ms < 600_000 {
            let advance_ms = if stall_countdown == 0 {
                stall_countdown = 19;
                250
            } else {
                stall_countdown -= 1;
                16
            };
            elapsed_ms = (elapsed_ms + advance_ms).min(600_000);
            let step = clock
                .sync_audio_duration(Duration::from_millis(elapsed_ms))
                .unwrap();

            let expected_drop = if step.frame > prev.next() {
                (step.frame.diff(prev) - 1) as u64
            } else {
                0
            };
            assert_eq!(step.dropped_frames, expected_drop);
            expected_total_dropped += expected_drop;
            assert_eq!(step.total_dropped_frames, expected_total_dropped);
            assert!(step.av_offset >= RationalTime::ZERO);
            assert!(step.av_offset < frame_dur);
            prev = step.frame;
        }

        // Despite hundreds of dropped video frames, minute 10 lands on the exact target frame.
        assert!(expected_total_dropped > 100);
        assert_eq!(clock.current_frame(), expected_end_frame);
        assert_eq!(clock.total_dropped_frames(), expected_total_dropped);
    }
}

#[test]
fn realtime_syncs_directly_from_audio_position_and_anchors() {
    let rate = FrameRate::NTSC_23_976;
    let mut clock = FrameClock::realtime(rate);

    // 48 kHz AudioPosition at exactly 10 minutes (28_800_000 heard frames).
    let pos = AudioPosition::new_raw(
        28_800_000,
        28_800_000,
        48_000,
        0,
        Duration::from_millis(10),
    );
    let step = clock.sync_audio_position(pos).unwrap();
    assert_eq!(step.frame, FrameIndex(14_385));
    assert_eq!(step.audio_time, RationalTime::from_secs(600));
    assert!(step.av_offset < rate.frame_duration_rational());

    // Enter stepped mode at current frame, seek to 500, then resume realtime anchored at audio t=10s.
    let receipt = clock.enter_stepped_at_current();
    assert_eq!(receipt.frame(), FrameIndex(14_385));
    let seek500 = clock.seek_frame(FrameIndex(500)).unwrap();
    assert_eq!(seek500.frame(), FrameIndex(500));

    clock.enter_realtime_from_current(RationalTime::from_secs(10));
    let resumed = clock.sync_audio(RationalTime::from_secs(610)).unwrap();
    assert_eq!(resumed.frame, FrameIndex(500 + 14_385));
    assert!(resumed.av_offset >= RationalTime::ZERO);
    assert!(resumed.av_offset < rate.frame_duration_rational());
}

#[test]
fn stepped_zero_to_n_to_zero_round_trip_is_bit_identical() {
    let rates = [
        FrameRate::NTSC_23_976,
        FrameRate::NTSC_29_97,
        FrameRate::FPS_24,
        FrameRate::FPS_30,
        FrameRate::FPS_60,
    ];
    let n = 1_500_usize;

    for rate in rates {
        let mut clock = FrameClock::stepped(rate);

        // Deterministic synthetic decoder keyed on exact frame index and rational timestamp.
        let decode_frame = |r: SeekReceipt| -> (i64, i128, u128) {
            (
                r.frame().get(),
                r.presentation_time().num(),
                r.presentation_time().den(),
            )
        };

        let mut forward = Vec::with_capacity(n + 1);
        let initial = clock.receipt().unwrap();
        forward.push(decode_frame(initial));

        for step_idx in 1..=n {
            let receipt = clock.step_next().unwrap();
            assert_eq!(receipt.frame(), FrameIndex(step_idx as i64));
            assert_eq!(clock.presentation_time(), receipt.presentation_time());
            forward.push(decode_frame(receipt));
        }

        // Step backward N -> 0 and confirm every single frame index, rational timestamp, and
        // decoded frame matches the forward pass identically.
        for step_idx in (0..n).rev() {
            let receipt = clock.step_prev().unwrap();
            assert_eq!(receipt.frame(), FrameIndex(step_idx as i64));
            assert_eq!(decode_frame(receipt), forward[step_idx]);
        }

        assert_eq!(clock.current_frame(), FrameIndex::ZERO);
        assert_eq!(clock.presentation_time(), RationalTime::ZERO);
    }
}

#[test]
fn stepped_barrier_waits_for_decoders_images_and_fonts() {
    let mut clock = FrameClock::stepped(FrameRate::NTSC_23_976);
    let receipt = clock.seek_frame(FrameIndex(42)).unwrap();
    assert_eq!(receipt.frame(), FrameIndex(42));
    assert_eq!(
        receipt.presentation_time(),
        FrameRate::NTSC_23_976.frame_time(FrameIndex(42))
    );
    // An empty barrier with zero pending resources is ready.
    assert!(clock.is_stepped_frame_ready());

    let tokens = clock
        .register_readiness_many(&[
            ReadinessKind::VideoDecoder,
            ReadinessKind::VideoDecoder,
            ReadinessKind::Image,
            ReadinessKind::Font,
        ])
        .unwrap();
    let [dec_a, dec_b, img, font] = tokens.as_slice() else {
        panic!("expected 4 tokens");
    };

    assert!(!clock.is_stepped_frame_ready());
    let barrier = clock.barrier().unwrap();
    assert_eq!(barrier.total_count(), 4);
    assert_eq!(barrier.pending_count(), 4);
    assert_eq!(barrier.pending_by_kind(ReadinessKind::VideoDecoder), 2);
    assert_eq!(barrier.pending_by_kind(ReadinessKind::Image), 1);
    assert_eq!(barrier.pending_by_kind(ReadinessKind::Font), 1);

    assert_eq!(
        clock.mark_ready(*dec_a).unwrap(),
        TokenResolution::Applied(BarrierStatus::Pending { remaining: 3 })
    );
    // Duplicate completion is idempotent and does not decrement pending count again.
    assert_eq!(
        clock.mark_ready(*dec_a).unwrap(),
        TokenResolution::Duplicate(BarrierStatus::Pending { remaining: 3 })
    );
    assert_eq!(
        clock.mark_ready(*img).unwrap(),
        TokenResolution::Applied(BarrierStatus::Pending { remaining: 2 })
    );
    assert_eq!(
        clock.mark_ready(*dec_b).unwrap(),
        TokenResolution::Applied(BarrierStatus::Pending { remaining: 1 })
    );
    assert!(!clock.is_stepped_frame_ready());

    // Final font settles: barrier resolves to Ready.
    assert_eq!(
        clock.mark_ready(*font).unwrap(),
        TokenResolution::Applied(BarrierStatus::Ready)
    );
    assert!(clock.is_stepped_frame_ready());
    assert_eq!(clock.barrier_status(), Some(BarrierStatus::Ready));
}

#[test]
fn stepped_barrier_rejects_stale_tokens_after_new_seek_or_rate_change() {
    let mut clock = FrameClock::stepped(FrameRate::NTSC_29_97);
    let r10 = clock.seek_frame(FrameIndex(10)).unwrap();
    let stale_dec = clock.register_readiness(ReadinessKind::VideoDecoder).unwrap();
    let stale_img = clock.register_readiness(ReadinessKind::Image).unwrap();
    assert_eq!(stale_dec.generation(), r10.generation());

    // Scrub forward to frame 11 before frame 10 finishes.
    let r11 = clock.step_next().unwrap();
    assert_eq!(r11.frame(), FrameIndex(11));
    assert!(r11.generation() > r10.generation());
    let live_dec = clock.register_readiness(ReadinessKind::VideoDecoder).unwrap();
    let live_font = clock.register_readiness(ReadinessKind::Font).unwrap();

    // Late completions from frame 10 are ignored as stale.
    assert_eq!(clock.mark_ready(stale_dec).unwrap(), TokenResolution::Stale);
    assert_eq!(
        clock.mark_failed(stale_img, "cancelled").unwrap(),
        TokenResolution::Stale
    );
    assert_eq!(
        clock.barrier_status(),
        Some(BarrierStatus::Pending { remaining: 2 })
    );

    // Changing frame rate supersedes the active barrier too.
    clock.set_rate(FrameRate::FPS_24);
    assert_eq!(clock.current_frame(), FrameIndex(11));
    assert_eq!(clock.mark_ready(live_dec).unwrap(), TokenResolution::Stale);
    assert_eq!(clock.mark_ready(live_font).unwrap(), TokenResolution::Stale);
}

#[test]
fn stepped_barrier_records_failures_without_hanging() {
    let mut clock = FrameClock::stepped(FrameRate::FPS_24);
    let receipt = clock.seek_frame(FrameIndex(7)).unwrap();
    assert_eq!(receipt.frame(), FrameIndex(7));

    let img = clock.register_readiness(ReadinessKind::Image).unwrap();
    let font = clock.register_readiness(ReadinessKind::Font).unwrap();

    let first = clock.mark_failed(img, "corrupt PNG header").unwrap();
    assert_eq!(
        first,
        TokenResolution::Applied(BarrierStatus::Failed {
            failed: 1,
            remaining: 1,
        })
    );
    assert!(!clock.is_stepped_frame_ready());
    assert!(!clock.barrier().unwrap().is_finished());

    let second = clock.mark_ready(font).unwrap();
    assert_eq!(
        second,
        TokenResolution::Applied(BarrierStatus::Failed {
            failed: 1,
            remaining: 0,
        })
    );
    assert!(!clock.is_stepped_frame_ready());
    assert!(clock.barrier().unwrap().is_finished());

    let failures = clock.barrier().unwrap().failures();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].token(), img);
    assert_eq!(failures[0].reason(), "corrupt PNG header");
}

#[test]
fn mode_guards_and_error_reporting() {
    let mut rt = FrameClock::realtime(FrameRate::FPS_30);
    assert_eq!(rt.mode(), ClockMode::Realtime);
    assert!(rt.barrier().is_none());
    assert_eq!(rt.receipt(), None);
    assert!(!rt.is_stepped_frame_ready());

    assert_eq!(
        rt.seek_frame(FrameIndex(1)),
        Err(ClockError::WrongMode {
            expected: ClockMode::Stepped,
            actual: ClockMode::Realtime,
        })
    );
    assert_eq!(
        rt.register_readiness(ReadinessKind::VideoDecoder),
        Err(ClockError::WrongMode {
            expected: ClockMode::Stepped,
            actual: ClockMode::Realtime,
        })
    );
    assert_eq!(rt.sync_audio_samples(100, 0), Err(ClockError::ZeroSampleRate));

    let mut stepped = FrameClock::stepped(FrameRate::FPS_30);
    assert_eq!(stepped.mode(), ClockMode::Stepped);
    assert_eq!(
        stepped.sync_audio(RationalTime::from_secs(1)),
        Err(ClockError::WrongMode {
            expected: ClockMode::Realtime,
            actual: ClockMode::Stepped,
        })
    );
    assert_eq!(
        stepped.sync_audio_duration(Duration::from_secs(1)),
        Err(ClockError::WrongMode {
            expected: ClockMode::Realtime,
            actual: ClockMode::Stepped,
        })
    );
}