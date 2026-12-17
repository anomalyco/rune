//! Deterministic end-to-end interruption tests for [`AudioOutput`] (push and pull modes) and
//! [`AudioClipPlayer`]: frozen clock, zero-idle-wakeup `SinkWaker`, `ShouldResume` lossless
//! rebind, `ShouldResume == false` hold/refusal/reclaim, `pause()` & mid-`Draining` recovery
//! (including pull-mode tail re-render), and rapid begin+end latch ordering.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

struct FakeClock(Mutex<Instant>);

impl FakeClock {
    fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(rune_core::time::now())))
    }

    fn advance(&self, d: Duration) {
        *self.0.lock().unwrap() += d;
    }

    fn clock_fn(self: &Arc<Self>) -> ClockFn {
        let c = self.clone();
        Arc::new(move || *c.0.lock().unwrap())
    }
}

struct FakeState {
    frame_bytes: usize,
    captured: Vec<u8>,
    writes: usize,
    flushes: usize,
    resumes: usize,
    latency_frames: u64,
    write_permits: Option<usize>,
    block_after_writes: Option<usize>,
    block_write: bool,
    in_write: bool,
    fail_resume: Option<SinkError>,
    waker: Option<SinkWaker>,
    interrupted: bool,
    /// Latched on `begin_interruption` and cleared only in `poll_interrupted` (mirroring
    /// `CoreAudioSink`'s iOS `Pool::interruption_pending` latch).
    interruption_pending: bool,
    rebind_on_poll: Option<String>,
    dropped: bool,
}

#[derive(Clone)]
struct FakeHandle(Arc<(Mutex<FakeState>, Condvar)>);

impl FakeHandle {
    fn new(frame_bytes: usize) -> (Self, Box<dyn SinkDevice>) {
        let state = Arc::new((
            Mutex::new(FakeState {
                frame_bytes,
                captured: Vec::new(),
                writes: 0,
                flushes: 0,
                resumes: 0,
                latency_frames: 0,
                write_permits: None,
                block_after_writes: None,
                block_write: false,
                in_write: false,
                fail_resume: None,
                waker: None,
                interrupted: false,
                interruption_pending: false,
                rebind_on_poll: None,
                dropped: false,
            }),
            Condvar::new(),
        ));
        (Self(state.clone()), Box::new(FakeDevice(state)))
    }

    fn set_permits(&self, permits: Option<usize>) {
        let mut s = self.0.0.lock().unwrap();
        s.write_permits = permits;
        self.0.1.notify_all();
    }

    fn set_latency(&self, frames: u64) {
        let mut s = self.0.0.lock().unwrap();
        s.latency_frames = frames;
        self.0.1.notify_all();
    }

    fn block_after_writes(&self, writes: usize) {
        let mut s = self.0.0.lock().unwrap();
        s.block_after_writes = Some(writes);
        s.block_write = true;
        self.0.1.notify_all();
    }

    fn set_block_write(&self, block: bool) {
        let mut s = self.0.0.lock().unwrap();
        s.block_write = block;
        self.0.1.notify_all();
    }

    fn fail_next_resume(&self, err: SinkError) {
        let mut s = self.0.0.lock().unwrap();
        s.fail_resume = Some(err);
        self.0.1.notify_all();
    }

    fn begin_interruption(&self) {
        let waker = {
            let mut s = self.0.0.lock().unwrap();
            s.interrupted = true;
            s.interruption_pending = true;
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
            s.rebind_on_poll = Some(reason.to_owned());
            s.interrupted = false;
            self.0.1.notify_all();
            s.waker.clone()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    fn clear_interruption(&self) {
        let waker = {
            let mut s = self.0.0.lock().unwrap();
            s.interrupted = false;
            s.interruption_pending = false;
            self.0.1.notify_all();
            s.waker.clone()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    fn captured_i16(&self) -> Vec<i16> {
        let s = self.0.0.lock().unwrap();
        s.captured
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| i16::from_le_bytes(c))
            .collect()
    }

    fn captured_f32(&self) -> Vec<f32> {
        let s = self.0.0.lock().unwrap();
        s.captured
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| f32::from_le_bytes(c))
            .collect()
    }

    fn clear_captured(&self) {
        self.0.0.lock().unwrap().captured.clear();
    }

    fn wait_for(&self, what: &str, pred: impl Fn(&FakeState) -> bool) {
        let deadline = rune_core::time::now() + Duration::from_secs(5);
        let mut s = self.0.0.lock().unwrap();
        while !pred(&s) {
            let left = deadline.saturating_duration_since(rune_core::time::now());
            assert!(!left.is_zero(), "timed out waiting for fake device: {what}");
            let (guard, _) = self
                .0
                .1
                .wait_timeout(s, left.min(Duration::from_millis(25)))
                .unwrap();
            s = guard;
        }
    }
}

struct FakeDevice(Arc<(Mutex<FakeState>, Condvar)>);

impl Drop for FakeDevice {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().dropped = true;
        self.0.1.notify_all();
    }
}

impl SinkDevice for FakeDevice {
    fn backend(&self) -> AudioBackend {
        AudioBackend::PulseAudio
    }

    fn set_waker(&mut self, waker: SinkWaker) {
        let mut s = self.0.0.lock().unwrap();
        s.waker = Some(waker);
        self.0.1.notify_all();
    }

    fn is_interrupted(&self) -> bool {
        let s = self.0.0.lock().unwrap();
        s.interrupted || s.interruption_pending
    }

    fn poll_interrupted(&mut self) -> Result<bool, SinkError> {
        let mut s = self.0.0.lock().unwrap();
        s.interruption_pending = false;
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
        if s.block_write && s.block_after_writes.is_some_and(|n| s.writes >= n) {
            s.in_write = true;
            self.0.1.notify_all();
            while s.block_write {
                let (guard, _) = self
                    .0
                    .1
                    .wait_timeout(s, Duration::from_millis(20))
                    .unwrap();
                s = guard;
            }
            s.in_write = false;
        }
        if s.interrupted || s.interruption_pending {
            return Ok(0);
        }
        if let Some(permits) = &mut s.write_permits {
            if *permits == 0 {
                return Ok(0);
            }
            *permits -= 1;
        }
        s.writes += 1;
        s.captured.extend_from_slice(pcm);
        let frames = pcm.len() / s.frame_bytes;
        self.0.1.notify_all();
        Ok(frames)
    }

    fn latency_frames(&mut self) -> Result<u64, SinkError> {
        Ok(self.0.0.lock().unwrap().latency_frames)
    }

    fn flush(&mut self) -> Result<(), SinkError> {
        let mut s = self.0.0.lock().unwrap();
        s.flushes += 1;
        s.latency_frames = 0;
        self.0.1.notify_all();
        Ok(())
    }

    fn resume(&mut self) -> Result<(), SinkError> {
        let mut s = self.0.0.lock().unwrap();
        s.resumes += 1;
        let err = s.fail_resume.take();
        if matches!(err, Some(SinkError::Rebind(_))) {
            s.interrupted = false;
            s.interruption_pending = false;
        }
        self.0.1.notify_all();
        match err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn pace(&self) -> Duration {
        let s = self.0.0.lock().unwrap();
        if s.write_permits == Some(0) {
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

fn mono_spec() -> ValidatedSpec {
    AudioOutputSpec::new(SampleFormat::I16, 48_000, 1)
        .buffer_duration(Duration::from_millis(200))
        .validate()
        .unwrap()
}

fn single_reopen(device: Box<dyn SinkDevice>, sample_rate: u32, channels: u16) -> ReopenFn {
    let slot = Arc::new(Mutex::new(Some(device)));
    Arc::new(move |_| {
        let device = slot
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| AudioOutputError::OpenFailed("no device".into()))?;
        Ok(OpenedSink {
            device,
            sample_rate,
            channels,
        })
    })
}

#[test]
fn interruption_should_resume_rebinds_losslessly_with_frozen_clock() {
    let clock = FakeClock::new();
    let spec = mono_spec();
    let (h1, d1) = FakeHandle::new(spec.frame_bytes);
    let (h2, d2) = FakeHandle::new(spec.frame_bytes);
    h1.set_permits(Some(1));
    h1.set_latency(240);
    // Keep replacement sink latency non-zero so dry polls after streaming never emit Underrun.
    h2.set_latency(240);

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = wakes.clone();
    let audio = AudioOutput::from_device_with_reopen(
        spec,
        d1,
        single_reopen(d2, 48_000, 1),
        clock.clock_fn(),
    )
    .unwrap();
    audio.set_waker(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));

    let samples: Vec<i16> = (1..=960i16).collect();
    assert_eq!(audio.push_i16(&samples), Ok(960));
    audio.play();
    wait_until("first 480-frame quantum committed", || {
        audio.accepted_frames() == 480 && audio.heard_frames() == 240
    });

    // Interruption begins: state enters Interrupted, waker fires, heard_frames freezes.
    h1.begin_interruption();
    wait_until("entered Interrupted", || {
        audio.state() == AudioOutputState::Interrupted && wakes.load(Ordering::SeqCst) >= 1
    });
    assert!(audio.is_interrupted());
    assert!(!audio.is_playing());
    assert_eq!(audio.take_events(), vec![AudioEvent::Interrupted]);

    clock.advance(Duration::from_secs(10));
    assert_eq!(audio.heard_frames(), 240);

    // Interruption ends with ShouldResume -> automatic rebind, zero dropped/duplicated frames.
    h1.end_interruption_rebind("iOS audio session interruption ended");
    h1.wait_for("old sink dropped on rebind", |s| s.dropped);
    h2.wait_for("rebound sink received all 720 unheard+remaining frames", |s| {
        s.captured.len() == 720 * 2
    });
    wait_until("resumed Playing", || {
        audio.state() == AudioOutputState::Playing && wakes.load(Ordering::SeqCst) >= 2
    });
    assert!(!audio.is_interrupted());
    assert!(audio.is_playing());
    assert_eq!(audio.take_events(), vec![AudioEvent::Resumed]);

    let mut combined = h1.captured_i16()[..240].to_vec();
    combined.extend_from_slice(&h2.captured_i16());
    assert_eq!(combined, samples);
}

#[test]
fn interruption_hold_refuses_then_reclaims_on_explicit_play() {
    let clock = FakeClock::new();
    let spec = mono_spec();
    let (h1, d1) = FakeHandle::new(spec.frame_bytes);
    let (h2, d2) = FakeHandle::new(spec.frame_bytes);
    h1.set_permits(Some(1));
    h1.set_latency(240);
    h2.set_latency(240);

    let audio = AudioOutput::from_device_with_reopen(
        spec,
        d1,
        single_reopen(d2, 48_000, 1),
        clock.clock_fn(),
    )
    .unwrap();
    assert_eq!(audio.push_i16(&vec![42i16; 960]), Ok(960));
    audio.play();
    wait_until("initial quantum committed", || audio.accepted_frames() == 480);

    h1.begin_interruption();
    wait_until("interrupted", || audio.is_interrupted());
    assert_eq!(audio.take_events(), vec![AudioEvent::Interrupted]);

    // ShouldResume == false hold where OS refuses AVAudioSession reactivation: stays Interrupted.
    audio.play();
    h1.wait_for("resume attempted while held", |s| s.resumes >= 2);
    std::thread::sleep(Duration::from_millis(10));
    assert_eq!(audio.state(), AudioOutputState::Interrupted);
    assert!(audio.is_interrupted());
    assert!(audio.take_events().is_empty());

    // Subsequent explicit play() succeeds reactivation -> Rebind -> Resumed.
    h1.fail_next_resume(SinkError::Rebind(
        "resuming iOS audio output after interruption".into(),
    ));
    audio.play();
    h1.wait_for("held sink dropped on reclaim", |s| s.dropped);
    h2.wait_for("reclaimed sink playing", |s| s.writes >= 1);
    wait_until("back to Playing", || audio.state() == AudioOutputState::Playing);
    assert!(!audio.is_interrupted());
    assert_eq!(audio.take_events(), vec![AudioEvent::Resumed]);
}

#[test]
fn pause_and_mid_draining_interruption_preserve_unheard_audio() {
    // 1) Pause while Interrupted transitions to Paused and rewinds unheard frames for later play.
    {
        let clock = FakeClock::new();
        let spec = mono_spec();
        let (h1, d1) = FakeHandle::new(spec.frame_bytes);
        h1.set_permits(Some(1));
        h1.set_latency(240);

        let audio = AudioOutput::from_device(spec, d1, clock.clock_fn()).unwrap();
        let samples: Vec<i16> = (1..=480i16).collect();
        assert_eq!(audio.push_i16(&samples), Ok(480));
        audio.play();
        wait_until("480 committed", || {
            audio.accepted_frames() == 480 && audio.heard_frames() == 240
        });

        h1.begin_interruption();
        wait_until("interrupted before pause", || audio.is_interrupted());
        assert_eq!(audio.take_events(), vec![AudioEvent::Interrupted]);

        audio.pause();
        assert_eq!(audio.state(), AudioOutputState::Paused);
        h1.wait_for("device flushed on pause", |s| s.flushes == 1);

        h1.clear_captured();
        h1.set_permits(None);
        h1.set_latency(240);
        h1.clear_interruption();
        audio.play();
        h1.wait_for("rewound 240 unheard frames replayed", |s| {
            s.captured.len() == 240 * 2
        });
        assert_eq!(h1.captured_i16(), (241..=480i16).collect::<Vec<_>>());
    }

    // 2) Push-mode mid-Draining interruption does not prematurely end across long stalls and
    // drains the rewound tail cleanly on resume.
    {
        let clock = FakeClock::new();
        let spec = mono_spec();
        let (h1, d1) = FakeHandle::new(spec.frame_bytes);
        let (h2, d2) = FakeHandle::new(spec.frame_bytes);
        h1.set_latency(240);
        h2.set_latency(240);

        let audio = AudioOutput::from_device_with_reopen(
            spec,
            d1,
            single_reopen(d2, 48_000, 1),
            clock.clock_fn(),
        )
        .unwrap();
        let samples: Vec<i16> = (1..=480i16).collect();
        assert_eq!(audio.push_i16(&samples), Ok(480));
        audio.play();
        wait_until("480 committed before finish", || {
            audio.accepted_frames() == 480 && audio.heard_frames() == 240
        });

        audio.finish();
        assert_eq!(audio.state(), AudioOutputState::Draining);
        h1.begin_interruption();
        wait_until("interrupted mid-drain", || audio.is_interrupted());
        assert_eq!(audio.take_events(), vec![AudioEvent::Interrupted]);

        clock.advance(Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(15));
        assert_eq!(audio.state(), AudioOutputState::Interrupted);

        h1.end_interruption_rebind("iOS audio session interruption ended");
        h2.wait_for("unheard tail written to rebound sink", |s| {
            s.captured.len() == 240 * 2
        });
        assert_eq!(h2.captured_i16(), (241..=480i16).collect::<Vec<_>>());
        assert_eq!(audio.state(), AudioOutputState::Draining);

        h2.set_latency(0);
        wait_until("ended cleanly after resume drain", || {
            audio.state() == AudioOutputState::Ended
        });
        assert_eq!(audio.take_events(), vec![AudioEvent::Resumed, AudioEvent::Ended]);
    }
}

#[test]
fn pull_mode_mid_draining_interruption_rebinds_without_dropping_tail() {
    let clock = FakeClock::new();
    let expected: Vec<f32> = (0..60).map(|i| (i as f32) / 100.0).collect();
    let clip = AudioClip::from_pcm_f32(48_000, 1, expected.clone()).unwrap();
    let (h1, d1) = FakeHandle::new(4);
    let (h2, d2) = FakeHandle::new(4);
    h1.set_latency(40);
    h2.set_latency(40);

    let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1);
    let player = AudioClipPlayer::from_device_with_reopen(
        clip,
        spec,
        d1,
        single_reopen(d2, 48_000, 1),
        clock.clock_fn(),
    )
    .unwrap();
    player.play();

    // First 60 frames accepted with latency 40 -> 20 heard, 40 unheard in device, EOF -> Draining.
    wait_until("pull clip entered Draining", || {
        player.state() == AudioOutputState::Draining
    });
    assert_eq!(player.frame_position(), 20);
    assert_eq!(h1.captured_f32().len(), 60);

    h1.begin_interruption();
    wait_until("pull clip interrupted mid-drain", || player.is_interrupted());
    assert_eq!(player.take_events(), vec![AudioEvent::Interrupted]);

    // Advance well past stall patience: clock stays frozen at frame 20 and does not end early.
    clock.advance(Duration::from_secs(10));
    assert_eq!(player.state(), AudioOutputState::Interrupted);
    assert_eq!(player.frame_position(), 20);

    // Rebind must resume into Playing to re-render exact unheard frames 20..60, then drain to End.
    h1.end_interruption_rebind("iOS audio session interruption ended");
    h1.wait_for("old pull sink dropped", |s| s.dropped);
    h2.wait_for("rebound pull sink rendered 40 unheard frames", |s| {
        s.captured.len() == 40 * 4
    });
    wait_until("pull clip re-entered Draining after re-rendering tail", || {
        player.state() == AudioOutputState::Draining
    });

    h2.set_latency(0);
    wait_until("pull clip ended cleanly", || {
        player.state() == AudioOutputState::Ended
    });
    assert_eq!(player.frame_position(), 60);
    assert_eq!(player.take_events(), vec![AudioEvent::Resumed, AudioEvent::Ended]);

    let mut combined = h1.captured_f32()[..20].to_vec();
    combined.extend_from_slice(&h2.captured_f32());
    assert_eq!(combined.len(), expected.len());
    for (idx, (got, exp)) in combined.iter().zip(expected.iter()).enumerate() {
        assert!((got - exp).abs() < 1e-6, "frame {idx}: {got} != {exp}");
    }
}

#[test]
fn rapid_interruption_begin_and_end_before_worker_polls_emits_both_events() {
    let clock = FakeClock::new();
    let spec = mono_spec();
    let (h1, d1) = FakeHandle::new(spec.frame_bytes);
    let (h2, d2) = FakeHandle::new(spec.frame_bytes);
    h1.set_latency(240);
    h1.block_after_writes(1);
    h2.set_latency(240);

    let audio = AudioOutput::from_device_with_reopen(
        spec,
        d1,
        single_reopen(d2, 48_000, 1),
        clock.clock_fn(),
    )
    .unwrap();
    let samples: Vec<i16> = (1..=960i16).collect();
    assert_eq!(audio.push_i16(&samples), Ok(960));
    audio.play();

    // Wait until quantum #1 is committed and the worker is blocked inside quantum #2's write().
    h1.wait_for("worker blocked in second write", |s| s.in_write);
    assert_eq!(audio.accepted_frames(), 480);
    assert_eq!(audio.heard_frames(), 240);

    // Fire BOTH begin and ShouldResume end BEFORE the worker can observe `is_interrupted()`.
    h1.begin_interruption();
    h1.end_interruption_rebind("iOS audio session interruption ended");
    h1.set_block_write(false);

    // Worker must still emit Interrupted -> Resumed in order and deliver all 960 frames cleanly.
    h1.wait_for("old sink dropped after rapid begin+end", |s| s.dropped);
    h2.wait_for("rebound sink received all 720 unheard+remaining frames", |s| {
        s.captured.len() == 720 * 2
    });
    wait_until("returned to Playing", || audio.state() == AudioOutputState::Playing);
    assert!(!audio.is_interrupted());
    assert_eq!(
        audio.take_events(),
        vec![AudioEvent::Interrupted, AudioEvent::Resumed]
    );

    let mut combined = h1.captured_i16()[..240].to_vec();
    combined.extend_from_slice(&h2.captured_i16());
    assert_eq!(combined, samples);
}

#[test]
fn continuous_pull_callback_explicit_finish_interruption_ends_at_exact_boundary() {
    let clock = FakeClock::new();
    let (h1, d1) = FakeHandle::new(4);
    let (h2, d2) = FakeHandle::new(4);
    // Default 48 kHz pull quantum is 240 frames -> 2 quanta = 480 frames accepted on h1.
    // With latency = 300: 180 heard and 300 unheard (240 + 60 across two quanta on h2, exercising
    // both multi-quantum and sub-quantum drain_end capping).
    h1.set_latency(300);
    h1.set_permits(Some(2));
    h2.set_latency(300);

    let cb_calls = Arc::new(AtomicUsize::new(0));
    let cb_calls_inner = cb_calls.clone();
    let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1)
        .on_render(move |dst, info| {
            cb_calls_inner.fetch_add(1, Ordering::SeqCst);
            // Continuous synthesizer: always fills the entire slice and never calls finish().
            for (i, sample) in dst.iter_mut().enumerate() {
                *sample = ((info.frame_index() + i as u64) as f32) / 1_000.0;
            }
            dst.len()
        })
        .validate()
        .unwrap();

    let audio = AudioOutput::from_device_with_reopen(
        spec,
        d1,
        single_reopen(d2, 48_000, 1),
        clock.clock_fn(),
    )
    .unwrap();
    audio.play();
    wait_until("480 continuous pull frames accepted", || {
        audio.accepted_frames() == 480 && audio.heard_frames() == 180
    });

    // Caller explicitly finishes the continuous stream -> Draining with 300 unheard frames (180..480).
    audio.finish();
    assert_eq!(audio.state(), AudioOutputState::Draining);

    // Mid-drain interruption freezes playback at frame 180.
    h1.begin_interruption();
    wait_until("continuous pull interrupted mid-drain", || audio.is_interrupted());
    assert_eq!(audio.take_events(), vec![AudioEvent::Interrupted]);
    assert_eq!(audio.heard_frames(), 180);

    // Rebind must re-render ONLY frames 180..480 (240 + 60 across two quanta), then re-enter
    // Draining and end cleanly at frame 480 instead of running forever.
    h1.end_interruption_rebind("iOS audio session interruption ended");
    h1.wait_for("old continuous pull sink dropped", |s| s.dropped);
    h2.wait_for("rebound sink received exact 300 unheard tail frames", |s| {
        s.captured.len() == 300 * 4
    });
    wait_until("re-entered Draining at exact 480 boundary", || {
        audio.state() == AudioOutputState::Draining
    });
    let calls_at_drain = cb_calls.load(Ordering::SeqCst);

    h2.set_latency(0);
    wait_until("continuous pull ended cleanly", || {
        audio.state() == AudioOutputState::Ended
    });
    assert_eq!(audio.heard_frames(), 480);
    assert_eq!(cb_calls.load(Ordering::SeqCst), calls_at_drain);
    assert_eq!(audio.take_events(), vec![AudioEvent::Resumed, AudioEvent::Ended]);

    let mut combined = h1.captured_f32()[..180].to_vec();
    combined.extend_from_slice(&h2.captured_f32());
    assert_eq!(combined.len(), 480);
    for (idx, got) in combined.iter().enumerate() {
        let exp = (idx as f32) / 1_000.0;
        assert!((got - exp).abs() < 1e-6, "frame {idx}: {got} != {exp}");
    }
}
