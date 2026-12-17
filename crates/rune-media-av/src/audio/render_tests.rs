//! Unit tests for pull / render callback mode (`AudioOutputSpec::on_render`), OS buffer-acceptance
//! timing, transparent default-device rebinding (`AudioEvent::DeviceChanged`), format negotiation,
//! non-blocking `Drop`, and automatic headless silent fallback.

use super::render::{RenderState, clamp_target_latency, encode_rendered_f32, resolve_quantum_frames};
use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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

enum ScriptedWrite {
    Accept(usize),
    AcceptAll,
    Err(SinkError),
}

struct MockState {
    frame_bytes: usize,
    captured: Vec<u8>,
    writes: usize,
    flushes: usize,
    flush_pending_calls: usize,
    latency: u64,
    available: Option<usize>,
    script: VecDeque<ScriptedWrite>,
    default_accept_zero: bool,
    block_write: bool,
    in_write: bool,
    block_flush: bool,
    in_flush: bool,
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
                writes: 0,
                flushes: 0,
                flush_pending_calls: 0,
                latency: 0,
                available: None,
                script: VecDeque::new(),
                default_accept_zero: false,
                block_write: false,
                in_write: false,
                block_flush: false,
                in_flush: false,
                dropped: false,
            }),
            Condvar::new(),
        ));
        (Self(state.clone()), Box::new(MockSink(state)))
    }

    fn push_script(&self, item: ScriptedWrite) {
        let mut s = self.0.0.lock().unwrap();
        s.script.push_back(item);
        self.0.1.notify_all();
    }

    fn set_default_accept_zero(&self, v: bool) {
        let mut s = self.0.0.lock().unwrap();
        s.default_accept_zero = v;
        self.0.1.notify_all();
    }

    fn set_latency(&self, latency: u64) {
        let mut s = self.0.0.lock().unwrap();
        s.latency = latency;
        self.0.1.notify_all();
    }

    fn set_available(&self, available: Option<usize>) {
        let mut s = self.0.0.lock().unwrap();
        s.available = available;
        self.0.1.notify_all();
    }

    fn set_block_write(&self, block: bool) {
        let mut s = self.0.0.lock().unwrap();
        s.block_write = block;
        self.0.1.notify_all();
    }

    fn set_block_flush(&self, block: bool) {
        let mut s = self.0.0.lock().unwrap();
        s.block_flush = block;
        self.0.1.notify_all();
    }

    fn captured_f32(&self) -> Vec<f32> {
        let s = self.0.0.lock().unwrap();
        s.captured.as_chunks::<4>().0.iter().map(|&c| f32::from_le_bytes(c)).collect()
    }

    fn captured_i16(&self) -> Vec<i16> {
        let s = self.0.0.lock().unwrap();
        s.captured.as_chunks::<2>().0.iter().map(|&c| i16::from_le_bytes(c)).collect()
    }

    fn wait_for(&self, what: &str, pred: impl Fn(&MockState) -> bool) {
        let deadline = rune_core::time::now() + Duration::from_secs(5);
        let mut s = self.0.0.lock().unwrap();
        while !pred(&s) {
            let left = deadline.saturating_duration_since(rune_core::time::now());
            assert!(!left.is_zero(), "timed out waiting for mock sink: {what}");
            let (guard, _) = self.0.1.wait_timeout(s, left.min(Duration::from_millis(20))).unwrap();
            s = guard;
        }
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

    fn available_frames(&mut self) -> Result<Option<usize>, SinkError> {
        Ok(self.0.0.lock().unwrap().available)
    }

    fn write(&mut self, pcm: &[u8]) -> Result<usize, SinkError> {
        let mut s = self.0.0.lock().unwrap();
        if s.block_write {
            s.in_write = true;
            self.0.1.notify_all();
            while s.block_write {
                let (guard, _) = self.0.1.wait_timeout(s, Duration::from_millis(20)).unwrap();
                s = guard;
            }
            s.in_write = false;
        }
        let max_frames = pcm.len() / s.frame_bytes;
        let action = s.script.pop_front().unwrap_or(if s.default_accept_zero {
            ScriptedWrite::Accept(0)
        } else {
            ScriptedWrite::AcceptAll
        });
        match action {
            ScriptedWrite::Err(err) => {
                self.0.1.notify_all();
                Err(err)
            }
            ScriptedWrite::Accept(n) => {
                let accepted = n.min(max_frames);
                let bytes = accepted * s.frame_bytes;
                s.captured.extend_from_slice(&pcm[..bytes]);
                s.writes += 1;
                self.0.1.notify_all();
                Ok(accepted)
            }
            ScriptedWrite::AcceptAll => {
                s.captured.extend_from_slice(pcm);
                s.writes += 1;
                self.0.1.notify_all();
                Ok(max_frames)
            }
        }
    }

    fn flush_pending(&mut self) -> Result<(), SinkError> {
        let mut s = self.0.0.lock().unwrap();
        s.flush_pending_calls += 1;
        self.0.1.notify_all();
        Ok(())
    }

    fn latency_frames(&mut self) -> Result<u64, SinkError> {
        Ok(self.0.0.lock().unwrap().latency)
    }

    fn flush(&mut self) -> Result<(), SinkError> {
        let mut s = self.0.0.lock().unwrap();
        if s.block_flush {
            s.in_flush = true;
            self.0.1.notify_all();
            while s.block_flush {
                let (guard, _) = self.0.1.wait_timeout(s, Duration::from_millis(20)).unwrap();
                s = guard;
            }
            s.in_flush = false;
        }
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

fn wait_until(what: &str, mut pred: impl FnMut() -> bool) {
    let deadline = rune_core::time::now() + Duration::from_secs(5);
    while !pred() {
        assert!(rune_core::time::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

struct HeadlessGuard;

impl HeadlessGuard {
    fn enable() -> Self {
        set_headless_audio_for_thread(Some(true));
        Self
    }
}

impl Drop for HeadlessGuard {
    fn drop(&mut self) {
        set_headless_audio_for_thread(None);
    }
}

#[test]
fn render_state_advances_only_on_confirmed_acceptance_and_rolls_back() {
    let mut rs = RenderState::default();
    let i0 = rs.info(48_000, 2, 0);
    assert_eq!(i0.frame_index(), 0);
    assert_eq!(i0.timestamp(), Duration::ZERO);
    assert_eq!(i0.sample_rate(), 48_000);
    assert_eq!(i0.channels(), 2);
    assert_eq!(i0.last_accepted_frames(), 0);
    assert!(!i0.discontinuity());

    // Zero acceptance leaves cursor unchanged.
    rs.commit(0);
    assert_eq!(rs.info(48_000, 2, 0).frame_index(), 0);

    // Partial acceptance advances by exact accepted count.
    rs.commit(120);
    let i1 = rs.info(48_000, 2, 120);
    assert_eq!(i1.frame_index(), 120);
    assert_eq!(i1.last_accepted_frames(), 120);
    assert_eq!(i1.latency_frames(), 120);
    assert_eq!(i1.latency(), Duration::from_micros(2_500));
    assert!(!i1.discontinuity());

    // Underrun marks discontinuity without skipping frames; a subsequent 0-accept preserves flag.
    rs.mark_underrun();
    rs.commit(0);
    let i2 = rs.info(48_000, 2, 0);
    assert_eq!(i2.frame_index(), 120);
    assert_eq!(i2.last_accepted_frames(), 0);
    assert!(i2.discontinuity());

    // Positive acceptance clears discontinuity.
    rs.commit(240);
    let i3 = rs.info(48_000, 2, 240);
    assert_eq!(i3.frame_index(), 360);
    assert_eq!(i3.last_accepted_frames(), 240);
    assert!(!i3.discontinuity());

    // Rollback to heard frame on pause/handoff.
    rs.rollback_to(200);
    let i4 = rs.info(48_000, 2, 0);
    assert_eq!(i4.frame_index(), 200);
    assert_eq!(i4.last_accepted_frames(), 0);
    assert!(i4.discontinuity());

    // Explicit flush resets everything cleanly.
    rs.reset();
    let i5 = rs.info(48_000, 2, 0);
    assert_eq!(i5.frame_index(), 0);
    assert_eq!(i5.last_accepted_frames(), 0);
    assert!(!i5.discontinuity());
}

#[test]
fn encode_rendered_f32_scales_mutes_sanitizes_and_quantizes() {
    let src = [1.0f32, -0.5, f32::NAN, f32::INFINITY];

    let mut f32_out = [0u8; 16];
    encode_rendered_f32(SampleFormat::F32, &src, 0.5, false, &mut f32_out);
    let decoded: Vec<f32> = f32_out.as_chunks::<4>().0.iter().map(|&c| f32::from_le_bytes(c)).collect();
    assert_eq!(decoded, vec![0.5, -0.25, 0.0, 0.0]);

    encode_rendered_f32(SampleFormat::F32, &src, 1.0, true, &mut f32_out);
    assert_eq!(f32_out, [0u8; 16]);

    let mut i16_out = [0u8; 8];
    encode_rendered_f32(SampleFormat::I16, &src, 1.0, false, &mut i16_out);
    let decoded_i16: Vec<i16> = i16_out.as_chunks::<2>().0.iter().map(|&c| i16::from_le_bytes(c)).collect();
    assert_eq!(decoded_i16, vec![i16::MAX, -16_384, 0, 0]);
}

#[test]
fn target_latency_clamps_and_resolves_low_latency_pull_quantum() {
    assert_eq!(clamp_target_latency(Duration::from_micros(100)), Duration::from_millis(2));
    assert_eq!(clamp_target_latency(Duration::from_secs(5)), Duration::from_millis(200));
    // Push mode default unchanged: 480 frames (10 ms at 48 kHz).
    assert_eq!(resolve_quantum_frames(48_000, false, None), 480);
    // Pull mode default: 5 ms quantum (240 frames at 48 kHz, half of 10 ms target).
    assert_eq!(resolve_quantum_frames(48_000, true, None), 240);
    // Explicit target latency 4 ms -> 2 ms quantum (96 frames at 48 kHz).
    assert_eq!(resolve_quantum_frames(48_000, true, Some(Duration::from_millis(4))), 96);
}

#[test]
fn pull_mode_rejects_pushes_allocates_no_ring_and_tracks_partial_and_zero_acceptance() {
    let clock = TestClock::new();
    let seen: Arc<Mutex<Vec<AudioRenderInfo>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = seen.clone();

    let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1)
        .on_render(move |out, info| {
            seen_cb.lock().unwrap().push(info);
            for (i, slot) in out.iter_mut().enumerate() {
                *slot = (info.frame_index() + i as u64) as f32;
            }
            out.len()
        })
        .validate()
        .unwrap();
    let (mock, dev) = MockHandle::new(spec.frame_bytes);
    mock.set_default_accept_zero(true);
    // Script: partial 100, rejected 0, full 240, underrun, full 240.
    mock.push_script(ScriptedWrite::Accept(100));
    mock.push_script(ScriptedWrite::Accept(0));
    mock.push_script(ScriptedWrite::Accept(240));
    mock.push_script(ScriptedWrite::Err(SinkError::Underrun));
    mock.push_script(ScriptedWrite::Accept(240));

    let audio = AudioOutput::from_device(spec, dev, clock.clock_fn()).unwrap();
    assert!(audio.is_pull_mode());
    assert_eq!(audio.capacity_frames(), 0);
    assert_eq!(audio.free_frames(), 0);
    assert_eq!(audio.free_bytes(), 0);
    assert_eq!(audio.push_f32(&[0.0]), Err(AudioPushError::PullMode));
    assert_eq!(audio.push_i16(&[0]), Err(AudioPushError::PullMode));
    assert_eq!(audio.push_bytes(&[0u8; 4]), Err(AudioPushError::PullMode));

    mock.set_latency(100);
    audio.play();

    mock.wait_for("four scripted writes after underrun", |s| s.writes >= 4);
    audio.pause();
    wait_until("paused", || audio.state() == AudioOutputState::Paused);

    let history = seen.lock().unwrap().clone();
    assert!(history.len() >= 5, "expected at least 5 render infos, got {history:?}");
    // Call 0: starts at 0 -> accepted 100.
    assert_eq!((history[0].frame_index(), history[0].last_accepted_frames(), history[0].discontinuity()), (0, 0, false));
    // Call 1: starts at 100 -> accepted 0 (full).
    assert_eq!((history[1].frame_index(), history[1].last_accepted_frames(), history[1].discontinuity()), (100, 100, false));
    // Call 2: retries 100 -> accepted 240.
    assert_eq!((history[2].frame_index(), history[2].last_accepted_frames(), history[2].discontinuity()), (100, 0, false));
    // Call 3: starts at 340 -> Err(Underrun), uncommitted!
    assert_eq!((history[3].frame_index(), history[3].last_accepted_frames(), history[3].discontinuity()), (340, 240, false));
    // Call 4: retries 340 with discontinuity == true -> accepted 240.
    assert_eq!((history[4].frame_index(), history[4].last_accepted_frames(), history[4].discontinuity()), (340, 0, true));

    // Captured sample sequence must be strictly contiguous 0..580 with no skipped frames!
    let captured = mock.captured_f32();
    assert_eq!(captured.len(), 580);
    for (idx, &val) in captured.iter().enumerate() {
        assert_eq!(val, idx as f32, "sample discontinuity at index {idx}");
    }

    assert!(audio.take_events().contains(&AudioEvent::Underrun));
}

#[test]
fn pull_mode_pause_rolls_back_to_heard_and_flush_resets_cursor() {
    let clock = TestClock::new();
    // Captures the FIRST render call after each clear so a fast follow-up quantum cannot overwrite
    // the resumed/post-flush `AudioRenderInfo` before the test thread inspects it.
    let first_info: Arc<Mutex<Option<AudioRenderInfo>>> = Arc::new(Mutex::new(None));
    let info_cb = first_info.clone();

    let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1)
        .volume(0.5)
        .on_render(move |out, info| {
            let mut slot = info_cb.lock().unwrap();
            if slot.is_none() {
                *slot = Some(info);
            }
            drop(slot);
            out.fill(1.0);
            out.len()
        })
        .validate()
        .unwrap();
    let (mock, dev) = MockHandle::new(spec.frame_bytes);
    mock.set_default_accept_zero(true);
    mock.push_script(ScriptedWrite::Accept(240));
    mock.set_latency(180); // 60 frames heard, 180 unheard

    let audio = AudioOutput::from_device(spec, dev, clock.clock_fn()).unwrap();
    audio.play();
    mock.wait_for("first write accepted", |s| s.writes >= 1);
    wait_until("first write committed", || audio.accepted_frames() == 240);
    assert_eq!(audio.heard_frames(), 60);
    // Post-render volume 0.5 applied.
    assert_eq!(mock.captured_f32()[0], 0.5);

    // Pause rolls accepted_frames and render cursor back to heard (60).
    audio.pause();
    mock.wait_for("pause flush completed", |s| s.flushes >= 1);
    wait_until("accepted rolled back on pause", || audio.accepted_frames() == 60);

    *first_info.lock().unwrap() = None;
    mock.push_script(ScriptedWrite::Accept(240));
    audio.play();
    wait_until("resumed render observed", || first_info.lock().unwrap().is_some());
    let resumed = first_info.lock().unwrap().unwrap();
    assert_eq!(resumed.frame_index(), 60);
    assert_eq!(resumed.last_accepted_frames(), 0);
    assert!(resumed.discontinuity());

    // Wait for the resumed 240-frame quantum to commit so the second pause arms PauseRewind.
    wait_until("resumed write committed", || audio.accepted_frames() == 300);

    // Flush resets frame_index back to 0 without discontinuity.
    audio.pause();
    mock.wait_for("second pause flush", |s| s.flushes >= 2);
    audio.flush();
    mock.wait_for("explicit flush", |s| s.flushes >= 3);
    assert_eq!(audio.accepted_frames(), 0);
    assert_eq!(audio.heard_frames(), 0);

    *first_info.lock().unwrap() = None;
    audio.play();
    wait_until("post-flush render observed", || first_info.lock().unwrap().is_some());
    let fresh = first_info.lock().unwrap().unwrap();
    assert_eq!(fresh.frame_index(), 0);
    assert!(!fresh.discontinuity());
}

#[test]
fn pull_mode_skips_callback_when_available_zero_and_handles_panic_and_finish() {
    let clock = TestClock::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let should_panic = Arc::new(AtomicBool::new(true));
    let calls_cb = calls.clone();
    let panic_cb = should_panic.clone();

    let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1)
        .on_render(move |out, _info| {
            calls_cb.fetch_add(1, Ordering::SeqCst);
            if panic_cb.swap(false, Ordering::SeqCst) {
                panic!("simulated synth panic");
            }
            out.fill(0.25);
            out.len()
        })
        .validate()
        .unwrap();
    let (mock, dev) = MockHandle::new(spec.frame_bytes);
    mock.set_available(Some(0));

    let audio = AudioOutput::from_device(spec, dev, clock.clock_fn()).unwrap();
    audio.play();
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(calls.load(Ordering::SeqCst), 0, "callback must not run when device reports 0 free frames");

    // Configure mock before opening capacity so the worker cannot accept extra quanta early.
    mock.set_latency(128);
    mock.set_default_accept_zero(true);
    mock.push_script(ScriptedWrite::Accept(128));
    // Allow 128 frames: first call panics safely, second renders 128 frames.
    mock.set_available(Some(128));
    mock.wait_for("recovered after panic", |s| s.writes >= 1);
    wait_until("recovered write committed", || audio.accepted_frames() == 128);
    assert_eq!(mock.captured_f32().len(), 128);

    // Finish drains without calling callback again and emits Ended once.
    audio.finish();
    assert_eq!(audio.state(), AudioOutputState::Draining);
    let calls_at_finish = calls.load(Ordering::SeqCst);
    mock.set_latency(0);
    wait_until("pull stream ended", || audio.state() == AudioOutputState::Ended);
    assert_eq!(audio.take_events(), vec![AudioEvent::Ended]);
    assert!(calls.load(Ordering::SeqCst) <= calls_at_finish + 1);
}

#[test]
fn transparent_rebind_in_pull_mode_negotiates_new_format_and_rolls_back() {
    let clock = TestClock::new();
    let observed: Arc<Mutex<Vec<AudioRenderInfo>>> = Arc::new(Mutex::new(Vec::new()));
    let obs_cb = observed.clone();

    let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 2)
        .negotiate_format(true)
        .on_render(move |out, info| {
            obs_cb.lock().unwrap().push(info);
            out.fill(0.5);
            out.len() / usize::from(info.channels())
        })
        .validate()
        .unwrap();
    let (mock1, dev1) = MockHandle::new(spec.frame_bytes);
    let (mock2, dev2) = MockHandle::new(4); // 44.1 kHz mono f32
    let dev2_slot = Arc::new(Mutex::new(Some(dev2)));
    let reopen: ReopenFn = Arc::new(move |_spec| {
        let dev = dev2_slot
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| AudioOutputError::OpenFailed("no second device".into()))?;
        Ok(OpenedSink { device: dev, sample_rate: 44_100, channels: 1 })
    });

    mock1.set_latency(140); // 100 heard out of 240 accepted
    mock1.push_script(ScriptedWrite::Accept(240));
    mock1.push_script(ScriptedWrite::Err(SinkError::Rebind("headphones plugged in".into())));
    mock2.set_default_accept_zero(true);
    mock2.push_script(ScriptedWrite::Accept(100));

    let audio = AudioOutput::from_device_with_reopen(spec, dev1, reopen, clock.clock_fn()).unwrap();
    audio.play();
    mock2.wait_for("new device received render quantum", |s| s.writes >= 1);

    assert_eq!(audio.state(), AudioOutputState::Playing);
    assert_eq!(audio.sample_rate(), 44_100);
    assert_eq!(audio.channels(), 1);
    assert_eq!(
        audio.take_events(),
        vec![AudioEvent::DeviceChanged { sample_rate: 44_100, channels: 1 }]
    );

    let first_on_new = observed
        .lock()
        .unwrap()
        .iter()
        .copied()
        .find(|i| i.sample_rate() == 44_100 && i.channels() == 1)
        .expect("expected render callback with rebound format");
    assert_eq!(first_on_new.frame_index(), 100);
    assert_eq!(first_on_new.last_accepted_frames(), 0);
    assert!(first_on_new.discontinuity());
    mock1.wait_for("old device dropped during rebind", |s| s.dropped);
}

#[test]
fn transparent_rebind_in_push_mode_rewinds_unheard_and_failure_falls_back_to_device_lost() {
    let clock = TestClock::new();
    let spec = AudioOutputSpec::new(SampleFormat::I16, 48_000, 1)
        .buffer_duration(Duration::from_millis(200))
        .validate()
        .unwrap();
    let (mock1, dev1) = MockHandle::new(spec.frame_bytes);
    let (mock2, dev2) = MockHandle::new(spec.frame_bytes);
    let dev2_slot = Arc::new(Mutex::new(Some(dev2)));
    let reopen: ReopenFn = Arc::new(move |s| {
        let dev = dev2_slot
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| AudioOutputError::OpenFailed("no device left".into()))?;
        Ok(OpenedSink { device: dev, sample_rate: s.sample_rate, channels: s.channels })
    });

    // Push 960 mono samples with distinct values 1..=960.
    let pcm: Vec<i16> = (1..=960).collect();
    mock1.set_latency(280); // 480 written -> 200 heard, 280 unheard
    mock1.push_script(ScriptedWrite::Accept(480));
    mock1.push_script(ScriptedWrite::Err(SinkError::Rebind("switched default output".into())));
    // Keep mock2 non-dry once it accepts the rewound + remaining frames so the worker does not
    // race a legitimate DryPoll(latency=0) Underrun before take_events().
    mock2.set_latency(760);

    let audio = AudioOutput::from_device_with_reopen(spec, dev1, reopen, clock.clock_fn()).unwrap();
    assert_eq!(audio.push_i16(&pcm), Ok(960));
    // App ring accepted 960, OS accepted 0 before play.
    assert_eq!(audio.accepted_frames(), 0);

    audio.play();
    mock2.wait_for("rewound + remaining samples written to new device", |s| s.captured.len() >= 760 * 2);
    assert_eq!(
        audio.take_events(),
        vec![AudioEvent::DeviceChanged { sample_rate: 48_000, channels: 1 }]
    );
    // Samples 201..=960 should replay cleanly on mock2.
    assert_eq!(&mock2.captured_i16()[..4], &[201, 202, 203, 204]);
    assert_eq!(mock2.captured_i16().last().copied(), Some(960));

    // Second rebind fails -> terminal DeviceLost.
    mock2.push_script(ScriptedWrite::Err(SinkError::Rebind("unplugged".into())));
    assert_eq!(audio.push_i16(&[42; 480]), Ok(480));
    wait_until("device lost after failed rebind", || {
        matches!(audio.state(), AudioOutputState::DeviceLost(_))
    });
    assert!(matches!(audio.take_events().last(), Some(AudioEvent::DeviceLost(_))));
}

#[test]
fn rebind_with_format_change_in_push_mode_does_not_emit_spurious_underrun() {
    let clock = TestClock::new();
    let spec = AudioOutputSpec::new(SampleFormat::I16, 48_000, 2)
        .buffer_duration(Duration::from_millis(200))
        .negotiate_format(true)
        .validate()
        .unwrap();
    let (mock1, dev1) = MockHandle::new(spec.frame_bytes);
    let (_mock2, dev2) = MockHandle::new(2); // 44.1 kHz mono i16
    let dev2_slot = Arc::new(Mutex::new(Some(dev2)));
    let reopen: ReopenFn = Arc::new(move |_| {
        let dev = dev2_slot
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| AudioOutputError::OpenFailed("no device left".into()))?;
        Ok(OpenedSink { device: dev, sample_rate: 44_100, channels: 1 })
    });
    mock1.set_latency(240);
    mock1.push_script(ScriptedWrite::Accept(480));
    mock1.push_script(ScriptedWrite::Err(SinkError::Rebind("switched to mono headset".into())));

    let audio = AudioOutput::from_device_with_reopen(spec, dev1, reopen, clock.clock_fn()).unwrap();
    assert_eq!(audio.push_i16(&vec![1i16; 960 * 2]), Ok(960));
    audio.play();
    wait_until("rebound to mono 44.1k", || audio.sample_rate() == 44_100 && audio.channels() == 1);
    std::thread::sleep(Duration::from_millis(25));
    assert_eq!(
        audio.take_events(),
        vec![AudioEvent::DeviceChanged { sample_rate: 44_100, channels: 1 }]
    );
}

#[test]
fn drop_is_non_blocking_while_sink_write_is_blocked() {
    let clock = TestClock::new();
    let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1)
        .on_render(|out, _| {
            out.fill(0.0);
            out.len()
        })
        .validate()
        .unwrap();
    let (mock, dev) = MockHandle::new(spec.frame_bytes);
    mock.set_block_write(true);

    let audio = AudioOutput::from_device(spec, dev, clock.clock_fn()).unwrap();
    audio.play();
    mock.wait_for("worker entered blocked write", |s| s.in_write);

    let t0 = rune_core::time::now();
    drop(audio);
    let drop_elapsed = rune_core::time::now().saturating_duration_since(t0);
    assert!(
        drop_elapsed < Duration::from_millis(150),
        "Drop blocked for {drop_elapsed:?} while sink write was stalled"
    );

    mock.set_block_write(false);
    mock.wait_for("worker exited and dropped sink asynchronously", |s| s.dropped);
}

#[test]
fn open_falls_back_to_silent_when_headless_and_still_validates_spec() {
    let _guard = HeadlessGuard::enable();
    assert!(is_headless_audio());

    let bad = AudioOutputSpec::new(SampleFormat::F32, 0, 2);
    assert!(matches!(AudioOutput::open(bad), Err(AudioOutputError::InvalidSpec(_))));

    let push = AudioOutput::open(AudioOutputSpec::new(SampleFormat::I16, 48_000, 2)).unwrap();
    assert_eq!(push.backend(), AudioBackend::Silent);
    assert!(!push.is_pull_mode());

    let rendered = Arc::new(AtomicUsize::new(0));
    let rendered_cb = rendered.clone();
    let pull = AudioOutput::open(
        AudioOutputSpec::new(SampleFormat::F32, 48_000, 2)
            .target_latency(Duration::from_millis(10))
            .on_render(move |out, info| {
                rendered_cb.fetch_add(out.len() / usize::from(info.channels()), Ordering::SeqCst);
                out.len() / usize::from(info.channels())
            }),
    )
    .unwrap();
    assert_eq!(pull.backend(), AudioBackend::Silent);
    assert!(pull.is_pull_mode());
    pull.play();
    wait_until("headless silent pull callback invoked", || {
        rendered.load(Ordering::SeqCst) > 0 && pull.accepted_frames() > 0
    });
}

#[test]
fn pull_callback_can_query_audio_output_without_deadlock() {
    let clock = TestClock::new();
    let handle_slot: Arc<Mutex<Option<AudioOutput>>> = Arc::new(Mutex::new(None));
    let probed = Arc::new(AtomicBool::new(false));
    let slot_cb = handle_slot.clone();
    let probed_cb = probed.clone();
    let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 2)
        .volume(0.75)
        .on_render(move |out, info| {
            if let Some(audio) = slot_cb.lock().unwrap().clone() {
                assert_eq!(audio.sample_rate(), info.sample_rate());
                assert_eq!(audio.channels(), info.channels());
                assert!((audio.volume() - 0.75).abs() < 1e-6);
                assert_eq!(audio.position().queued_frames(), 0);
                probed_cb.store(true, Ordering::SeqCst);
            }
            out.len() / usize::from(info.channels())
        })
        .validate()
        .unwrap();
    let (mock, dev) = MockHandle::new(spec.frame_bytes);
    mock.set_default_accept_zero(true);
    let audio = AudioOutput::from_device(spec, dev, clock.clock_fn()).unwrap();
    *handle_slot.lock().unwrap() = Some(audio.clone());
    audio.play();
    wait_until("re-entrant audio getter probe", || probed.load(Ordering::SeqCst));
    *handle_slot.lock().unwrap() = None;
}

#[test]
fn zero_render_after_concurrent_pause_or_flush_skips_flush_pending() {
    use std::sync::mpsc;

    for do_flush in [false, true] {
        let clock = TestClock::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let calls_cb = calls.clone();

        let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1)
            .on_render(move |out, _info| {
                let n = calls_cb.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    out.fill(0.25);
                    160.min(out.len())
                } else if n == 1 {
                    entered_tx.send(()).ok();
                    release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .ok();
                    0
                } else {
                    0
                }
            })
            .validate()
            .unwrap();

        let (mock, dev) = MockHandle::new(spec.frame_bytes);
        mock.set_latency(160);
        let audio = AudioOutput::from_device(spec, dev, clock.clock_fn()).unwrap();
        audio.play();

        mock.wait_for("first render quantum accepted", |s| s.writes >= 1);
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("second render callback did not enter");

        if do_flush {
            audio.flush();
        } else {
            audio.pause();
        }
        release_tx.send(()).unwrap();

        mock.wait_for("device flush completed", |s| s.flushes >= 1);
        assert_eq!(
            mock.0.0.lock().unwrap().flush_pending_calls,
            0,
            "concurrent {} before zero-frame render must not call flush_pending()",
            if do_flush { "flush" } else { "pause" }
        );
    }
}

#[test]
fn pull_mode_flush_during_pause_rewind_keeps_cursor_clean() {
    let clock = TestClock::new();
    let first_info: Arc<Mutex<Option<AudioRenderInfo>>> = Arc::new(Mutex::new(None));
    let info_cb = first_info.clone();

    let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1)
        .on_render(move |out, info| {
            let mut slot = info_cb.lock().unwrap();
            if slot.is_none() {
                *slot = Some(info);
            }
            drop(slot);
            out.fill(0.5);
            out.len()
        })
        .validate()
        .unwrap();
    let (mock, dev) = MockHandle::new(spec.frame_bytes);
    mock.set_default_accept_zero(true);
    mock.push_script(ScriptedWrite::Accept(240));
    mock.set_latency(180);

    let audio = AudioOutput::from_device(spec, dev, clock.clock_fn()).unwrap();
    audio.play();
    mock.wait_for("first write accepted", |s| s.writes >= 1);
    wait_until("first write committed", || audio.accepted_frames() == 240);

    // Hold the worker inside PauseRewind's device flush while flush() resets the stream.
    mock.set_block_flush(true);
    audio.pause();
    mock.wait_for("worker entered PauseRewind flush", |s| s.in_flush);
    audio.flush();
    mock.set_block_flush(false);

    mock.wait_for("pause and explicit flushes completed", |s| s.flushes >= 2);
    assert_eq!(audio.accepted_frames(), 0);
    assert_eq!(audio.heard_frames(), 0);

    *first_info.lock().unwrap() = None;
    audio.play();
    wait_until("post-flush render observed", || first_info.lock().unwrap().is_some());
    let fresh = first_info.lock().unwrap().unwrap();
    assert_eq!(fresh.frame_index(), 0);
    assert_eq!(fresh.last_accepted_frames(), 0);
    assert!(!fresh.discontinuity());
}