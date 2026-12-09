use super::{AudioClip, AudioClipPlayer, AudioLoopBounds};
use crate::audio::{AudioBackend, AudioOutputState};

#[test]
fn silent_clip_player_smoke() {
    let clip = AudioClip::from_pcm_f32(48_000, 2, vec![0.25; 960 * 2]).unwrap();
    let player = AudioClipPlayer::open_silent(clip).unwrap();
    assert_eq!(player.backend(), AudioBackend::Silent);
    assert_eq!(player.sample_rate(), 48_000);
    assert_eq!(player.channels(), 2);
    assert_eq!(player.total_frames(), 960);
    assert_eq!(player.state(), AudioOutputState::Paused);
    assert!(!player.is_looping());
    assert_eq!(player.effective_playable_range(), 0..960);
    assert_eq!(player.effective_loop_range(), 0..960);

    player
        .set_bounds(AudioLoopBounds::new().with_playable_range(100..900).with_loop_range(200..600))
        .unwrap();
    assert_eq!(player.playable_range(), Some(100..900));
    assert_eq!(player.loop_range(), Some(200..600));
    assert_eq!(player.frame_position(), 100);

    player.set_looping(true);
    assert!(player.is_looping());
    player.set_volume(0.5);
    assert_eq!(player.volume(), 0.5);
    player.set_muted(true);
    assert!(player.muted());

    player.play();
    assert!(player.is_playing());
    player.pause();
    assert!(!player.is_playing());
    player.stop();
    assert_eq!(player.frame_position(), 100);
    assert_eq!(player.loop_count(), 0);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod native {
    use super::super::{AudioClip, AudioClipPlayer, AudioLoopBounds};
    use crate::audio::{
        AudioBackend, AudioEvent, AudioOutputSpec, AudioOutputState, ClockFn, OpenedSink,
        ReopenFn, SampleFormat, SinkDevice, SinkError,
    };
    use rune_core::time::Instant;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    struct TestClock(Mutex<Instant>);

    impl TestClock {
        fn new() -> Arc<Self> {
            Arc::new(Self(Mutex::new(rune_core::time::now())))
        }

        fn clock_fn(self: &Arc<Self>) -> ClockFn {
            let c = self.clone();
            Arc::new(move || *c.0.lock().unwrap())
        }
    }

    enum Script {
        Accept(usize),
        AcceptAll,
        Err(SinkError),
    }

    struct MockState {
        frame_bytes: usize,
        captured: Vec<u8>,
        flushes: usize,
        latency: u64,
        script: VecDeque<Script>,
        default_accept_zero: bool,
        block_write: bool,
        in_write: bool,
        dropped: bool,
    }

    #[derive(Clone)]
    struct MockHandle(Arc<(Mutex<MockState>, Condvar)>);

    impl MockHandle {
        fn new(frame_bytes: usize) -> (Self, Box<dyn SinkDevice>) {
            let state = Arc::new((
                Mutex::new(MockState {
                    frame_bytes,
                    captured: Vec::new(),
                    flushes: 0,
                    latency: 0,
                    script: VecDeque::new(),
                    default_accept_zero: true,
                    block_write: false,
                    in_write: false,
                    dropped: false,
                }),
                Condvar::new(),
            ));
            (Self(state.clone()), Box::new(MockSink(state)))
        }

        fn push(&self, item: Script) {
            let mut s = self.0.0.lock().unwrap();
            s.script.push_back(item);
            self.0.1.notify_all();
        }

        fn set_latency(&self, latency: u64) {
            let mut s = self.0.0.lock().unwrap();
            s.latency = latency;
            self.0.1.notify_all();
        }

        fn set_default_accept_all(&self) {
            let mut s = self.0.0.lock().unwrap();
            s.default_accept_zero = false;
            self.0.1.notify_all();
        }

        fn set_block_write(&self, block: bool) {
            let mut s = self.0.0.lock().unwrap();
            s.block_write = block;
            self.0.1.notify_all();
        }

        fn captured_f32(&self) -> Vec<f32> {
            let s = self.0.0.lock().unwrap();
            s.captured.as_chunks::<4>().0.iter().map(|&c| f32::from_le_bytes(c)).collect()
        }

        fn clear_captured(&self) {
            let mut s = self.0.0.lock().unwrap();
            s.captured.clear();
        }

        fn wait_for(&self, what: &str, pred: impl Fn(&MockState) -> bool) {
            let deadline = rune_core::time::now() + Duration::from_secs(5);
            let mut s = self.0.0.lock().unwrap();
            while !pred(&s) {
                let left = deadline.saturating_duration_since(rune_core::time::now());
                assert!(!left.is_zero(), "timed out waiting for mock: {what}");
                let (guard, _) =
                    self.0.1.wait_timeout(s, left.min(Duration::from_millis(20))).unwrap();
                s = guard;
            }
        }
    }

    fn wait_until(what: &str, pred: impl Fn() -> bool) {
        let deadline = rune_core::time::now() + Duration::from_secs(5);
        while !pred() {
            assert!(rune_core::time::now() < deadline, "timed out waiting for: {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    struct MockSink(Arc<(Mutex<MockState>, Condvar)>);

    impl Drop for MockSink {
        fn drop(&mut self) {
            self.0.0.lock().unwrap().dropped = true;
            self.0.1.notify_all();
        }
    }

    impl SinkDevice for MockSink {
        fn backend(&self) -> AudioBackend {
            AudioBackend::Wasapi
        }

        fn write(&mut self, pcm: &[u8]) -> Result<usize, SinkError> {
            let mut s = self.0.0.lock().unwrap();
            if s.block_write {
                s.in_write = true;
                self.0.1.notify_all();
                while s.block_write {
                    let (guard, _) =
                        self.0.1.wait_timeout(s, Duration::from_millis(20)).unwrap();
                    s = guard;
                }
                s.in_write = false;
            }
            let max_frames = pcm.len() / s.frame_bytes;
            let action = s.script.pop_front().unwrap_or(if s.default_accept_zero {
                Script::Accept(0)
            } else {
                Script::AcceptAll
            });
            match action {
                Script::Err(err) => {
                    self.0.1.notify_all();
                    Err(err)
                }
                Script::Accept(n) => {
                    let accepted = n.min(max_frames);
                    let bytes = accepted * s.frame_bytes;
                    s.captured.extend_from_slice(&pcm[..bytes]);
                    self.0.1.notify_all();
                    Ok(accepted)
                }
                Script::AcceptAll => {
                    s.captured.extend_from_slice(pcm);
                    self.0.1.notify_all();
                    Ok(max_frames)
                }
            }
        }

        fn latency_frames(&mut self) -> Result<u64, SinkError> {
            Ok(self.0.0.lock().unwrap().latency)
        }

        fn flush(&mut self) -> Result<(), SinkError> {
            let mut s = self.0.0.lock().unwrap();
            s.flushes += 1;
            s.latency = 0;
            self.0.1.notify_all();
            Ok(())
        }

        fn pace(&self) -> Duration {
            let s = self.0.0.lock().unwrap();
            if s.default_accept_zero && s.script.is_empty() {
                Duration::from_millis(2)
            } else {
                Duration::ZERO
            }
        }
    }

    fn mono_ramp(frames: usize) -> AudioClip {
        // Keep values in [-1.0, 1.0] (f32 encoding passes them verbatim at volume 1.0).
        let samples: Vec<f32> = (0..frames).map(|i| (i as f32) / 100.0).collect();
        AudioClip::from_pcm_f32(48_000, 1, samples).unwrap()
    }

    #[test]
    fn gapless_intro_and_sub_range_loop_under_partial_writes_and_underrun() {
        let clip = mono_ramp(30);
        let clock = TestClock::new();
        let (mock, sink) = MockHandle::new(4);
        // Script prime partial writes plus a recoverable underrun right over a loop seam.
        mock.push(Script::Accept(7));
        mock.push(Script::Err(SinkError::Underrun));
        mock.push(Script::Accept(11));
        mock.push(Script::Accept(13));
        mock.push(Script::Accept(5));

        let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1);
        let player = AudioClipPlayer::from_device(clip, spec, sink, clock.clock_fn()).unwrap();
        // Playable 2..25, intro 2..6 (4 frames), loop 6..13 (7 frames).
        player
            .set_bounds(AudioLoopBounds::new().with_playable_range(2..25).with_loop_range(6..13))
            .unwrap();
        player.set_looping(true);
        player.play();

        wait_until("36 accepted frames", || player.position().accepted_frames() == 36);

        let expected: Vec<f32> = (2..6)
            .chain((6..13).cycle())
            .take(36)
            .map(|i| (i as f32) / 100.0)
            .collect();
        assert_eq!(mock.captured_f32(), expected);
        assert_eq!(player.loop_count(), 4); // 4 intro + 4*7=28 + 4 -> inside 5th pass (4 wraps)
    }

    #[test]
    fn one_shot_finishes_cleanly_without_underrun_and_restarts_on_play() {
        let clip = mono_ramp(12);
        let clock = TestClock::new();
        let (mock, sink) = MockHandle::new(4);
        mock.set_default_accept_all();

        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = wakes.clone();
        let waker: rune_core::Waker = Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::Relaxed);
        });

        let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1).waker(waker);
        let player = AudioClipPlayer::from_device(clip, spec, sink, clock.clock_fn()).unwrap();
        player.set_playable_range(Some(3..9)).unwrap();
        player.play();

        wait_until("clip ended", || player.state() == AudioOutputState::Ended);
        assert_eq!(player.take_events(), vec![AudioEvent::Ended]);
        assert!(wakes.load(Ordering::Relaxed) >= 1);
        let expected: Vec<f32> = (3..9).map(|i| (i as f32) / 100.0).collect();
        assert_eq!(mock.captured_f32(), expected);
        assert_eq!(player.frame_position(), 9);

        // Calling `play()` again after `Ended` restarts from `playable_start` (3).
        mock.clear_captured();
        player.play();
        wait_until("second pass ended", || {
            player.state() == AudioOutputState::Ended && mock.captured_f32().len() == 6
        });
        assert_eq!(mock.captured_f32(), expected);
        assert_eq!(player.take_events(), vec![AudioEvent::Ended]);
    }

    #[test]
    fn pause_rollback_and_seek_preserve_exact_sample_positions() {
        let clip = mono_ramp(20);
        let clock = TestClock::new();
        let (mock, sink) = MockHandle::new(4);
        // Report 4 frames still buffered in the device so pause rolls back from 10 to 6!
        mock.set_latency(4);
        mock.push(Script::Accept(10));

        let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1);
        let player = AudioClipPlayer::from_device(clip, spec, sink, clock.clock_fn()).unwrap();
        player.set_loop_range(Some(4..8)).unwrap();
        player.set_looping(true);
        player.play();

        wait_until("10 accepted frames", || player.position().accepted_frames() == 10);
        assert_eq!(mock.captured_f32(), [0, 1, 2, 3, 4, 5, 6, 7, 4, 5].map(|i| i as f32 / 100.0));

        player.pause();
        mock.wait_for("pause flush", |s| s.flushes >= 1);
        wait_until("pause rollback committed", || player.position().accepted_frames() == 6);
        // After rollback to heard=6, stream frame 6 maps to clip frame 6.
        assert_eq!(player.frame_position(), 6);

        mock.clear_captured();
        mock.set_latency(0);
        mock.push(Script::Accept(6));
        player.play();
        wait_until("resumed 12 accepted frames", || player.position().accepted_frames() == 12);
        assert_eq!(mock.captured_f32(), [6, 7, 4, 5, 6, 7].map(|i| i as f32 / 100.0));

        // Seek to frame 2 while playing: flushes and immediately resumes from 2.
        mock.clear_captured();
        let prev_flushes = mock.0.0.lock().unwrap().flushes;
        player.seek_frame(2);
        assert_eq!(player.frame_position(), 2);
        mock.wait_for("seek flush", |s| s.flushes > prev_flushes);
        mock.push(Script::Accept(5));
        wait_until("post-seek 5 accepted", || player.position().accepted_frames() == 5);
        assert_eq!(mock.captured_f32(), [2, 3, 4, 5, 6].map(|i| i as f32 / 100.0));
    }

    #[test]
    fn disabling_loop_mid_stream_plays_outro_and_ends() {
        let clip = mono_ramp(14);
        let clock = TestClock::new();
        let (mock, sink) = MockHandle::new(4);
        mock.push(Script::Accept(9));

        let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1);
        let player = AudioClipPlayer::from_device(clip, spec, sink, clock.clock_fn()).unwrap();
        // intro 0..2, loop 2..6, outro 6..10 (playable 0..10)
        player
            .set_bounds(AudioLoopBounds::new().with_playable_range(0..10).with_loop_range(2..6))
            .unwrap();
        player.set_looping(true);
        player.play();

        wait_until("9 accepted", || player.position().accepted_frames() == 9);
        // Emitted: 0,1, 2,3,4,5, 2,3,4 (next is 5).
        player.set_looping(false);
        mock.set_default_accept_all();

        wait_until("outro ended", || player.state() == AudioOutputState::Ended);
        let expected: Vec<f32> =
            [0, 1, 2, 3, 4, 5, 2, 3, 4, 5, 6, 7, 8, 9].iter().map(|&i| i as f32 / 100.0).collect();
        assert_eq!(mock.captured_f32(), expected);
        assert_eq!(player.take_events(), vec![AudioEvent::Ended]);
    }

    #[test]
    fn device_rebind_with_format_negotiation_keeps_loop_continuous() {
        let clip = AudioClip::from_pcm_f32(24_000, 1, vec![0.0, 0.2, 0.4, 0.6]).unwrap();
        let clock = TestClock::new();
        let (mock1, sink1) = MockHandle::new(4);
        mock1.push(Script::Accept(2)); // frames 0 (0.0), 1 (0.2)
        mock1.push(Script::Err(SinkError::Rebind("headphones plugged in".into())));

        let (mock2, sink2) = MockHandle::new(8); // 48 kHz stereo (2 * f32 = 8 bytes/frame)
        mock2.push(Script::Accept(4));
        let sink2_slot = Arc::new(Mutex::new(Some(sink2)));
        let reopen: ReopenFn = Arc::new(move |_| {
            let dev = sink2_slot.lock().unwrap().take().unwrap();
            Ok(OpenedSink { device: dev, sample_rate: 48_000, channels: 2 })
        });

        let spec = AudioOutputSpec::new(SampleFormat::F32, 24_000, 1).negotiate_format(true);
        let player =
            AudioClipPlayer::from_device_with_reopen(clip, spec, sink1, reopen, clock.clock_fn())
                .unwrap();
        player.set_looping(true);
        player.play();

        wait_until("rebound and accepted 6 total frames", || {
            player.output_sample_rate() == 48_000
                && player.output_channels() == 2
                && player.position().accepted_frames() == 6
        });
        assert_eq!(mock1.captured_f32(), vec![0.0, 0.2]);
        // At 48 kHz (2x upsample) starting from source frame 2 (0.4): 0.4, 0.5, 0.6, 0.3 duplicated L/R.
        let got2 = mock2.captured_f32();
        let exp2 = [0.4f32, 0.4, 0.5, 0.5, 0.6, 0.6, 0.3, 0.3];
        assert_eq!(got2.len(), exp2.len());
        for (g, e) in got2.iter().zip(exp2.iter()) {
            assert!((g - e).abs() < 1e-5, "got {got2:?}, expected {exp2:?}");
        }
        assert_eq!(
            player.take_events(),
            vec![AudioEvent::DeviceChanged { sample_rate: 48_000, channels: 2 }]
        );
    }

    #[test]
    fn drop_is_non_blocking_and_has_no_reference_cycle() {
        let clip = mono_ramp(16);
        let clock = TestClock::new();
        let (mock, sink) = MockHandle::new(4);
        mock.set_block_write(true);

        let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1);
        let player = AudioClipPlayer::from_device(clip, spec, sink, clock.clock_fn()).unwrap();
        player.set_looping(true);
        player.play();
        mock.wait_for("worker entered write", |s| s.in_write);

        let t0 = rune_core::time::now();
        drop(player);
        let drop_elapsed = rune_core::time::now().saturating_duration_since(t0);
        assert!(drop_elapsed < Duration::from_millis(500), "Drop blocked for {drop_elapsed:?}");

        mock.set_block_write(false);
        mock.wait_for("mock sink dropped (no Arc cycle)", |s| s.dropped);
    }
}
