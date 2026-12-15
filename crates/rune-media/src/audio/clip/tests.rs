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
    assert_eq!(player.rate(), 1.0);
    player.set_rate(1.5);
    assert_eq!(player.rate(), 1.5);
    for invalid in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        player.set_rate(invalid);
        assert_eq!(player.rate(), 1.5);
    }
    player.set_rate(0.0001);
    assert_eq!(player.rate(), 0.01);
    player.set_rate(128.0);
    assert_eq!(player.rate(), 64.0);
    player.set_rate(1.0);
    assert_eq!(player.rate(), 1.0);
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
        ReopenFn, SampleFormat, SinkDevice, SinkError, SinkWaker,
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
        waker: Option<SinkWaker>,
        interrupted: bool,
        rebind_on_poll: Option<String>,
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
                    waker: None,
                    interrupted: false,
                    rebind_on_poll: None,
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

        fn accept_total(&self, total: usize, chunk: usize) {
            let mut rem = total;
            while rem > 0 {
                let n = rem.min(chunk);
                self.push(Script::Accept(n));
                rem -= n;
            }
        }

        /// Parks the worker inside `write()` so a live player mutation happens strictly before
        /// the next render quantum and discards the in-flight pre-mutation buffer cleanly.
        fn apply_live(&self, mutate: impl FnOnce()) {
            self.set_block_write(true);
            self.wait_for("worker parked in write", |s| s.in_write);
            mutate();
            self.push(Script::Accept(0));
            self.set_block_write(false);
        }

        fn captured_f32(&self) -> Vec<f32> {
            let s = self.0.0.lock().unwrap();
            s.captured.as_chunks::<4>().0.iter().map(|&c| f32::from_le_bytes(c)).collect()
        }

        fn clear_captured(&self) {
            let mut s = self.0.0.lock().unwrap();
            s.captured.clear();
        }

        fn begin_interruption(&self) {
            let waker = {
                let mut s = self.0.0.lock().unwrap();
                s.interrupted = true;
                self.0.1.notify_all();
                s.waker.clone()
            };
            if let Some(w) = waker {
                w.wake();
            }
        }

        fn end_interruption_rebind(&self, reason: &str) {
            let waker = {
                let mut s = self.0.0.lock().unwrap();
                s.interrupted = false;
                s.rebind_on_poll = Some(reason.to_owned());
                self.0.1.notify_all();
                s.waker.clone()
            };
            if let Some(w) = waker {
                w.wake();
            }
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

        fn set_waker(&mut self, waker: SinkWaker) {
            let mut s = self.0.0.lock().unwrap();
            s.waker = Some(waker);
            self.0.1.notify_all();
        }

        fn is_interrupted(&self) -> bool {
            self.0.0.lock().unwrap().interrupted
        }

        fn poll_interrupted(&mut self) -> Result<bool, SinkError> {
            let mut s = self.0.0.lock().unwrap();
            if s.interrupted {
                return Ok(true);
            }
            if let Some(reason) = s.rebind_on_poll.take() {
                self.0.1.notify_all();
                return Err(SinkError::Rebind(reason));
            }
            Ok(false)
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
            if s.interrupted {
                return Ok(0);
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

    #[test]
    fn set_rate_end_to_end_live_rebase_and_draining_restart() {
        // 1) One-shot 1.5x playback finishes with exact frame count and samples.
        let clip = mono_ramp(12);
        let clock = TestClock::new();
        let (mock, sink) = MockHandle::new(4);
        mock.set_default_accept_all();

        let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1);
        let player = AudioClipPlayer::from_device(clip, spec, sink, clock.clock_fn()).unwrap();
        player.set_rate(1.5);
        assert_eq!(player.rate(), 1.5);
        player.play();

        wait_until("1.5x one-shot ended", || player.state() == AudioOutputState::Ended);
        let got = mock.captured_f32();
        let exp = [0.0f32, 0.015, 0.03, 0.045, 0.06, 0.075, 0.09, 0.105];
        assert_eq!(got.len(), exp.len());
        for (g, e) in got.iter().zip(exp.iter()) {
            assert!((g - e).abs() < 1e-6, "got {got:?}, expected {exp:?}");
        }
        assert_eq!(player.frame_position(), 12);

        // 2) Live mid-stream 0.5x -> 2.0x rebase preserves sub-frame phase across a loop seam.
        let loop_clip = mono_ramp(10);
        let (mock2, sink2) = MockHandle::new(4);
        mock2.push(Script::Accept(3));

        let spec2 = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1);
        let player2 =
            AudioClipPlayer::from_device(loop_clip, spec2, sink2, clock.clock_fn()).unwrap();
        player2
            .set_bounds(AudioLoopBounds::new().with_playable_range(0..10).with_loop_range(2..6))
            .unwrap();
        player2.set_looping(true);
        player2.set_rate(0.5);
        player2.play();

        wait_until("3 frames at 0.5x", || player2.position().accepted_frames() == 3);
        mock2.apply_live(|| player2.set_rate(2.0));
        mock2.push(Script::Accept(4));
        wait_until("7 total accepted frames", || player2.position().accepted_frames() == 7);

        let got2 = mock2.captured_f32();
        let exp2 = [0.0f32, 0.005, 0.01, 0.015, 0.035, 0.035, 0.035];
        assert_eq!(got2.len(), exp2.len());
        for (g, e) in got2.iter().zip(exp2.iter()) {
            assert!((g - e).abs() < 1e-6, "got {got2:?}, expected {exp2:?}");
        }
        assert_eq!(player2.frame_position(), 5);
        assert_eq!(player2.loop_count(), 1);

        // 3) Calling set_rate while Draining flushes unheard tail and restarts at the new speed.
        let drain_clip = mono_ramp(16);
        let (mock3, sink3) = MockHandle::new(4);
        mock3.set_latency(10);
        mock3.push(Script::Accept(16));

        let spec3 = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1);
        let player3 =
            AudioClipPlayer::from_device(drain_clip, spec3, sink3, clock.clock_fn()).unwrap();
        player3.play();

        wait_until("entered draining", || player3.state() == AudioOutputState::Draining);
        assert_eq!(player3.frame_position(), 6);

        mock3.clear_captured();
        // Keep latency > 0 until set_rate observes Draining; set_rate flushes the mock sink
        // (clearing latency to 0) and restarts playback from the heard frame.
        player3.set_rate(2.0);
        mock3.set_default_accept_all();

        wait_until("restarted draining tail ended", || {
            player3.state() == AudioOutputState::Ended
        });
        assert_eq!(player3.rate(), 2.0);
        assert_eq!(mock3.captured_f32(), [6, 8, 10, 12, 14].map(|i| i as f32 / 100.0));
    }

    #[test]
    fn gain_ramp_pre_play_snap_live_declick_ramped_and_rollback() {
        let clip = AudioClip::from_pcm_f32(48_000, 1, vec![1.0; 4_000]).unwrap();
        let clock = TestClock::new();
        let (mock, sink) = MockHandle::new(4);
        mock.push(Script::Accept(20));

        // Initial spec volume is captured by AudioClipPlayer while AudioOutput stays at unity.
        let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1).volume(0.8);
        let player = AudioClipPlayer::from_device(clip, spec, sink, clock.clock_fn()).unwrap();
        assert_eq!(player.volume(), 0.8);
        assert_eq!(player.output().volume(), 1.0);
        assert!(!player.output().muted());

        // Pre-play set_volume_ramped (and set_volume) snap immediately while paused (no fade).
        player.set_volume_ramped(0.5, Duration::from_millis(20));
        assert_eq!(player.volume(), 0.5);
        player.set_looping(true);
        player.play();

        wait_until("20 pre-play snap frames", || player.position().accepted_frames() == 20);
        let pre = mock.captured_f32();
        assert_eq!(pre.len(), 20);
        assert!(pre.iter().all(|&s| (s - 0.5).abs() < 1e-6));

        // Live set_volume(0.0): monotonic 5 ms (240-frame) de-click ramp.
        mock.clear_captured();
        mock.apply_live(|| player.set_volume(0.0));
        mock.accept_total(260, 100);
        wait_until("280 total accepted", || player.position().accepted_frames() == 280);
        let vol_ramp = mock.captured_f32();
        assert_eq!(vol_ramp.len(), 260);
        let mut prev = 0.5f32;
        for (i, &s) in vol_ramp[..240].iter().enumerate() {
            assert!(s <= prev, "volume ramp rose at {i}: {s} > {prev}");
            assert!(prev - s <= 1.0 / 240.0 + 1e-5, "step too large at {i}: {}", prev - s);
            prev = s;
        }
        assert_eq!(vol_ramp[239], 0.0);
        assert!(vol_ramp[240..].iter().all(|&s| s == 0.0));

        // Duration::ZERO snaps immediately to 1.0 while playing.
        mock.clear_captured();
        mock.apply_live(|| player.set_volume_ramped(1.0, Duration::ZERO));
        mock.push(Script::Accept(20));
        wait_until("300 total accepted", || player.position().accepted_frames() == 300);
        let snapped = mock.captured_f32();
        assert_eq!(snapped.len(), 20);
        assert!(snapped.iter().all(|&s| (s - 1.0).abs() < 1e-6));

        // Live set_muted(true): monotonic 5 ms (240-frame) de-click ramp from 1.0 to 0.0.
        mock.clear_captured();
        mock.apply_live(|| player.set_muted(true));
        mock.accept_total(260, 100);
        wait_until("560 total accepted", || player.position().accepted_frames() == 560);
        let mute_ramp = mock.captured_f32();
        assert_eq!(mute_ramp.len(), 260);
        let mut prev_m = 1.0f32;
        for (i, &s) in mute_ramp[..240].iter().enumerate() {
            assert!(s <= prev_m, "mute ramp rose at {i}: {s} > {prev_m}");
            assert!(
                prev_m - s <= 1.0 / 240.0 + 1e-5,
                "mute step too large at {i}: {}",
                prev_m - s
            );
            prev_m = s;
        }
        assert_eq!(mute_ramp[239], 0.0);
        assert!(mute_ramp[240..].iter().all(|&s| s == 0.0));

        // Pause, snap back to unmuted 0.0, resume, and verify explicit 20 ms (960-frame) ramp.
        let prev_flushes = mock.0.0.lock().unwrap().flushes;
        player.pause();
        mock.wait_for("pause flush before 20ms ramp", |s| s.flushes > prev_flushes);
        player.set_muted(false);
        player.set_volume(0.0);
        mock.clear_captured();
        mock.push(Script::Accept(20));
        player.play();
        wait_until("580 total accepted", || player.position().accepted_frames() == 580);
        assert!(mock.captured_f32().iter().all(|&s| s == 0.0));

        mock.clear_captured();
        mock.apply_live(|| player.set_volume_ramped(0.8, Duration::from_millis(20)));
        mock.accept_total(1_000, 200);
        wait_until("1580 total accepted", || player.position().accepted_frames() == 1_580);
        let long_ramp = mock.captured_f32();
        assert_eq!(long_ramp.len(), 1_000);
        assert!(long_ramp[0] > 0.0 && long_ramp[0] < 0.01);
        assert!((long_ramp[479] - 0.4).abs() < 1e-4);
        assert!(long_ramp[958] < 0.8);
        assert!((long_ramp[959] - 0.8).abs() < 1e-6);
        assert!(long_ramp[960..].iter().all(|&s| (s - 0.8).abs() < 1e-6));

        // Partial write + pause rollback replays exact stream-frame-indexed ramp values.
        mock.clear_captured();
        mock.set_latency(40);
        mock.apply_live(|| player.set_volume(0.0));
        mock.push(Script::Accept(60));
        wait_until("1640 total accepted", || player.position().accepted_frames() == 1_640);
        let pre_pause = mock.captured_f32();
        assert_eq!(pre_pause.len(), 60);

        let flushes_before = mock.0.0.lock().unwrap().flushes;
        player.pause();
        mock.wait_for("rollback pause flush", |s| s.flushes > flushes_before);
        wait_until("rolled back to 1600", || player.position().accepted_frames() == 1_600);

        mock.clear_captured();
        mock.set_latency(0);
        mock.push(Script::Accept(40));
        player.play();
        wait_until("replayed 1600..1640", || player.position().accepted_frames() == 1_640);
        assert_eq!(mock.captured_f32(), &pre_pause[20..60]);
    }

    #[test]
    fn in_flight_write_across_set_rate_and_set_volume_never_skips_samples_or_ramps() {
        // 1) In-flight write accepting 240 frames across live set_rate(2.0) must NOT skip frames
        // 240..480 (next render quantum starts seamlessly at source frame 240).
        let samples: Vec<f32> = (0..600).map(|i| (i as f32) / 1_000.0).collect();
        let clip = AudioClip::from_pcm_f32(48_000, 1, samples).unwrap();
        let clock = TestClock::new();
        let (mock, sink) = MockHandle::new(4);
        mock.set_block_write(true);

        let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1);
        let player = AudioClipPlayer::from_device(clip, spec, sink, clock.clock_fn()).unwrap();
        player.play();

        // Wait until worker has rendered frames 0..240 at 1.0x and entered write() (accepted == 0).
        mock.wait_for("rate test in-flight write", |s| s.in_write);
        assert_eq!(player.position().accepted_frames(), 0);
        player.set_rate(2.0);
        assert_eq!(player.rate(), 2.0);
        mock.push(Script::Accept(240));
        mock.push(Script::Accept(10));
        mock.set_block_write(false);

        wait_until("250 accepted across live set_rate", || {
            player.position().accepted_frames() == 250
        });
        let cap = mock.captured_f32();
        assert_eq!(cap.len(), 250);
        for i in 0..240 {
            let exp = (i as f32) / 1_000.0;
            assert!((cap[i] - exp).abs() < 1e-6, "pre-change frame {i}: {} != {exp}", cap[i]);
        }
        for i in 0..10 {
            let exp = ((240 + i * 2) as f32) / 1_000.0;
            assert!(
                (cap[240 + i] - exp).abs() < 1e-6,
                "post-change frame {}: {} != {exp}",
                240 + i,
                cap[240 + i]
            );
        }

        // 2) In-flight write accepting 240 frames across live set_volume(0.0) must NOT skip the
        // 5 ms (240-frame) de-click ramp (full ramp runs on frames 240..480).
        let dc = AudioClip::from_pcm_f32(48_000, 1, vec![1.0; 1_000]).unwrap();
        let (mock2, sink2) = MockHandle::new(4);
        mock2.set_block_write(true);

        let spec2 = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1);
        let player2 = AudioClipPlayer::from_device(dc, spec2, sink2, clock.clock_fn()).unwrap();
        player2.set_looping(true);
        player2.play();

        mock2.wait_for("gain test in-flight write", |s| s.in_write);
        assert_eq!(player2.position().accepted_frames(), 0);
        player2.set_volume(0.0);
        mock2.push(Script::Accept(240));
        mock2.accept_total(260, 130);
        mock2.set_block_write(false);

        wait_until("500 accepted across live set_volume", || {
            player2.position().accepted_frames() == 500
        });
        let cap2 = mock2.captured_f32();
        assert_eq!(cap2.len(), 500);
        assert!(cap2[..240].iter().all(|&s| (s - 1.0).abs() < 1e-6));
        assert!(cap2[240] > 0.99, "ramp skipped on in-flight write: cap2[240]={}", cap2[240]);
        let mut prev = 1.0f32;
        for (i, &s) in cap2[240..480].iter().enumerate() {
            assert!(s <= prev, "in-flight ramp rose at {i}: {s} > {prev}");
            assert!(prev - s <= 1.0 / 240.0 + 1e-5, "step too large at {i}: {}", prev - s);
            prev = s;
        }
        assert_eq!(cap2[479], 0.0);
        assert!(cap2[480..].iter().all(|&s| s == 0.0));
    }

    #[test]
    fn paused_zero_snap_followed_by_play_and_immediate_fade_in_ramps_from_zero() {
        let clip = AudioClip::from_pcm_f32(48_000, 1, vec![1.0; 2_000]).unwrap();
        let clock = TestClock::new();
        let (mock, sink) = MockHandle::new(4);
        // Keep the sink paused on accept-0 until both play() and set_volume_ramped() have run.
        let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1);
        let player = AudioClipPlayer::from_device(clip, spec, sink, clock.clock_fn()).unwrap();
        player.set_looping(true);

        // Paused snap to 0.0 applies synchronously, then play() + set_volume_ramped(1.0, 20ms)
        // before the first callback must ramp cleanly from 0.0 -> 1.0 over 960 frames (not jump
        // straight to 1.0).
        player.set_volume(0.0);
        player.play();
        player.set_volume_ramped(1.0, Duration::from_millis(20));

        // Park and discard any callback that might have raced between play() and set_volume_ramped
        // (remember accepted_frames() is still 0 because default_accept_zero is true!).
        mock.apply_live(|| {});
        mock.accept_total(1_000, 200);
        wait_until("1000 fade-in frames accepted", || player.position().accepted_frames() == 1_000);

        let cap = mock.captured_f32();
        assert_eq!(cap.len(), 1_000);
        assert!(
            cap[0] > 0.0 && cap[0] <= 1.0 / 960.0 + 1e-5,
            "fade-in did not start from 0.0: cap[0]={}",
            cap[0]
        );
        let mut prev = 0.0f32;
        for (i, &s) in cap[..960].iter().enumerate() {
            assert!(s >= prev, "fade-in dropped at {i}: {s} < {prev}");
            assert!(s - prev <= 1.0 / 960.0 + 1e-5, "step too large at {i}: {}", s - prev);
            prev = s;
        }
        assert!((cap[479] - 0.5).abs() < 1e-4);
        assert!((cap[959] - 1.0).abs() < 1e-6);
        assert!(cap[960..].iter().all(|&s| (s - 1.0).abs() < 1e-6));
    }

    #[test]
    fn clip_player_interruption_seek_and_draining_controls_keep_hold() {
        let clip = AudioClip::from_pcm_f32(
            48_000,
            1,
            (0..500).map(|i| (i as f32) / 1_000.0).collect(),
        )
        .unwrap();
        let clock = TestClock::new();
        let (m1, s1) = MockHandle::new(4);
        let (m2, s2) = MockHandle::new(4);
        m1.set_latency(50);
        m1.push(Script::Accept(100));
        m2.set_latency(20);
        m2.push(Script::Accept(20));

        let s2_slot = Arc::new(Mutex::new(Some(s2)));
        let reopen: ReopenFn = Arc::new(move |_| {
            let device = s2_slot
                .lock()
                .unwrap()
                .take()
                .ok_or_else(|| crate::audio::AudioOutputError::OpenFailed("no sink".into()))?;
            Ok(OpenedSink { device, sample_rate: 48_000, channels: 1 })
        });

        let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1);
        let player =
            AudioClipPlayer::from_device_with_reopen(clip.clone(), spec, s1, reopen, clock.clock_fn())
                .unwrap();
        player.play();
        wait_until("100 frames accepted", || player.position().accepted_frames() == 100);
        assert_eq!(player.frame_position(), 50);

        m1.begin_interruption();
        wait_until("clip player interrupted", || player.is_interrupted());
        assert_eq!(player.state(), AudioOutputState::Interrupted);
        assert!(!player.is_playing());
        assert_eq!(player.take_events(), vec![AudioEvent::Interrupted]);

        // Seeking while interrupted keeps the interruption hold intact and flushes to frame 300.
        player.seek_frame(300);
        m1.wait_for("seek flushed sink", |s| s.flushes == 1);
        assert!(player.is_interrupted());
        assert_eq!(player.frame_position(), 300);

        // Resuming via rebind emits Resumed and renders from the sought frame 300.
        m1.end_interruption_rebind("iOS audio session interruption ended");
        m2.wait_for("20 frames after seek", |s| s.captured.len() == 20 * 4);
        wait_until("clip player resumed", || player.state() == AudioOutputState::Playing);
        assert!(!player.is_interrupted());
        assert_eq!(player.take_events(), vec![AudioEvent::Resumed]);
        let cap = m2.captured_f32();
        assert!((cap[0] - 0.300).abs() < 1e-6, "got {}", cap[0]);
        assert!((cap[19] - 0.319).abs() < 1e-6, "got {}", cap[19]);

        // Mid-draining interruption: set_looping(true) and set_rate(2.0) reset cursor & flush
        // WITHOUT calling play(), keeping the interruption hold intact.
        let short_clip = AudioClip::from_pcm_f32(
            48_000,
            1,
            (0..60).map(|i| (i as f32) / 100.0).collect(),
        )
        .unwrap();
        let (m3, s3) = MockHandle::new(4);
        m3.set_latency(40);
        m3.push(Script::Accept(60));
        let p2 = AudioClipPlayer::from_device(
            short_clip.clone(),
            AudioOutputSpec::new(SampleFormat::F32, 48_000, 1),
            s3,
            clock.clock_fn(),
        )
        .unwrap();
        p2.play();
        wait_until("short clip draining", || p2.state() == AudioOutputState::Draining);
        m3.begin_interruption();
        wait_until("draining clip interrupted", || p2.is_interrupted());

        p2.set_rate(2.0);
        m3.wait_for("set_rate flushed while interrupted-draining", |s| s.flushes == 1);
        assert!(p2.is_interrupted());
        assert_eq!(p2.rate(), 2.0);

        let (m4, s4) = MockHandle::new(4);
        m4.set_latency(40);
        m4.push(Script::Accept(60));
        let p3 = AudioClipPlayer::from_device(
            short_clip,
            AudioOutputSpec::new(SampleFormat::F32, 48_000, 1),
            s4,
            clock.clock_fn(),
        )
        .unwrap();
        p3.play();
        wait_until("second short clip draining", || p3.state() == AudioOutputState::Draining);
        m4.begin_interruption();
        wait_until("second draining clip interrupted", || p3.is_interrupted());

        p3.set_looping(true);
        m4.wait_for("set_looping flushed while interrupted-draining", |s| s.flushes == 1);
        assert!(p3.is_interrupted());
        assert!(p3.is_looping());
    }
}
