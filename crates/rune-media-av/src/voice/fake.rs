//! Cross-platform fake duplex voice backend ([`FakeVoice`]) for deterministic headless testing of
//! [`Voice`](super::Voice), [`VoiceMic`](super::VoiceMic), [`VoiceSpeaker`](super::VoiceSpeaker),
//! and the control state machine without touching OS audio hardware or microphone permissions.

use super::ring::StreamRings;
use super::worker::{DeviceFactory, Signal, VoiceDevice};
use crate::lock::lock;
use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Default short settle delay for [`FakeVoice`] so device-change tests finish promptly without
/// long sleeps.
const DEFAULT_FAKE_SETTLE: Duration = Duration::from_millis(10);

struct FakeInner {
    settle_delay: Duration,
    rings: Option<Arc<StreamRings>>,
    signal: Option<Signal>,
    running: bool,
    muted: bool,
    echo_cancellation: bool,
    start_count: usize,
    stop_count: usize,
    rebuild_count: usize,
    dispose_count: usize,
    start_errors: VecDeque<String>,
    rebuild_errors: VecDeque<String>,
}

struct FakeState {
    inner: Mutex<FakeInner>,
    /// Serializes concurrent [`FakeVoice::push_mic`] callers so `StreamRings::mic` (`SpscRing`)
    /// observes strictly one producer at a time without blocking speaker draining or control
    /// worker lifecycle methods. Lock order: `mic_producer` -> `inner`.
    mic_producer: Mutex<()>,
    /// Serializes concurrent [`FakeVoice::drain_speaker`] callers so `StreamRings::speaker`
    /// (`SpscRing`) observes strictly one consumer at a time without blocking mic injection or
    /// control worker lifecycle methods. Lock order: `speaker_consumer` -> `inner`.
    speaker_consumer: Mutex<()>,
}

/// Cross-platform controllable voice backend for [`Voice::open_fake`](super::Voice::open_fake).
///
/// Cloneable handle sharing state with the attached [`Voice`] session so tests can inject
/// microphone frames, drain speaker frames, simulate device changes, interruptions, media server
/// resets, and background/foreground transitions, and inspect backend lifecycle calls.
#[derive(Clone)]
pub struct FakeVoice {
    state: Arc<FakeState>,
}

impl Default for FakeVoice {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for FakeVoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let g = lock(&self.state.inner);
        f.debug_struct("FakeVoice")
            .field("running", &g.running)
            .field("muted", &g.muted)
            .field("echo_cancellation", &g.echo_cancellation)
            .field("start_count", &g.start_count)
            .field("stop_count", &g.stop_count)
            .field("rebuild_count", &g.rebuild_count)
            .field("dispose_count", &g.dispose_count)
            .finish()
    }
}

impl FakeVoice {
    /// Creates a new [`FakeVoice`] controller with a 10 ms device-change settle delay.
    pub fn new() -> Self {
        Self {
            state: Arc::new(FakeState {
                inner: Mutex::new(FakeInner {
                    settle_delay: DEFAULT_FAKE_SETTLE,
                    rings: None,
                    signal: None,
                    running: false,
                    muted: false,
                    echo_cancellation: true,
                    start_count: 0,
                    stop_count: 0,
                    rebuild_count: 0,
                    dispose_count: 0,
                    start_errors: VecDeque::new(),
                    rebuild_errors: VecDeque::new(),
                }),
                mic_producer: Mutex::new(()),
                speaker_consumer: Mutex::new(()),
            }),
        }
    }

    /// Overrides the device-change settle debounce delay used by [`Voice::open_fake`](super::Voice::open_fake).
    pub fn with_settle_delay(self, delay: Duration) -> Self {
        lock(&self.state.inner).settle_delay = delay;
        self
    }

    pub(super) fn settle_delay(&self) -> Duration {
        lock(&self.state.inner).settle_delay
    }

    /// Queues an error message to return from the next backend `start()` attempt.
    pub fn fail_next_start(&self, reason: impl Into<String>) {
        lock(&self.state.inner).start_errors.push_back(reason.into());
    }

    /// Queues an error message to return from the next backend `rebuild()` attempt.
    pub fn fail_next_rebuild(&self, reason: impl Into<String>) {
        lock(&self.state.inner).rebuild_errors.push_back(reason.into());
    }

    /// Simulates the real-time audio input callback delivering interleaved `f32` microphone samples.
    ///
    /// Concurrent callers across cloned [`FakeVoice`] handles are serialized so the underlying
    /// single-producer microphone ring never observes overlapping producers. When the session is
    /// muted, zeroes are pushed instead of `samples`, matching the Apple `VoiceProcessingIO`
    /// callback behavior. Returns the number of **frames** written into
    /// [`VoiceMic`](super::VoiceMic).
    pub fn push_mic(&self, samples: &[f32]) -> usize {
        let _producer = lock(&self.state.mic_producer);
        let rings = lock(&self.state.inner).rings.clone();
        let Some(rings) = rings else {
            return 0;
        };
        if rings.muted.load(Ordering::Relaxed) {
            let channels = usize::from(rings.channels);
            let mut remaining = samples.len() - (samples.len() % channels);
            let chunk_cap = 256 - (256 % channels);
            let zeros = [0.0_f32; 256];
            let mut written = 0_usize;
            while remaining > 0 {
                let n = remaining.min(chunk_cap);
                written += rings.push_mic(&zeros[..n]).0;
                remaining -= n;
            }
            written
        } else {
            rings.push_mic(samples).0
        }
    }

    /// Simulates the real-time audio render callback pulling interleaved `f32` frames from
    /// [`VoiceSpeaker`](super::VoiceSpeaker) into `dst`, zero-filling any trailing underrun
    /// samples and advancing [`VoiceSpeaker::played_frames`](super::VoiceSpeaker::played_frames).
    /// Concurrent callers across cloned [`FakeVoice`] handles are serialized so the underlying
    /// single-consumer speaker ring never observes overlapping consumers. Returns the number of
    /// non-underrun **frames** pulled.
    pub fn drain_speaker(&self, dst: &mut [f32]) -> usize {
        let popped = {
            let _consumer = lock(&self.state.speaker_consumer);
            let rings = lock(&self.state.inner).rings.clone();
            rings.map(|rings| {
                let frames = rings.pop_speaker(dst);
                if frames > 0 {
                    rings
                        .played_frames
                        .fetch_add(frames as u64, Ordering::Relaxed);
                }
                (frames, usize::from(rings.channels))
            })
        };
        let Some((frames, channels)) = popped else {
            dst.fill(0.0);
            return 0;
        };
        let filled = frames * channels;
        if filled < dst.len() {
            dst[filled..].fill(0.0);
        }
        frames
    }

    /// Raises a default-device / audio-route change notification.
    pub fn trigger_device_change(&self) {
        let signal = lock(&self.state.inner).signal.clone();
        if let Some(signal) = signal {
            signal.device_changed();
        }
    }

    /// Raises a system audio interruption-began notification (e.g., incoming call on iOS).
    pub fn begin_interruption(&self) {
        let signal = lock(&self.state.inner).signal.clone();
        if let Some(signal) = signal {
            signal.interruption_began();
        }
    }

    /// Raises a system audio interruption-ended notification.
    pub fn end_interruption(&self, should_resume: bool) {
        let signal = lock(&self.state.inner).signal.clone();
        if let Some(signal) = signal {
            signal.interruption_ended(should_resume);
        }
    }

    /// Raises a media-services-were-reset notification.
    pub fn trigger_media_server_reset(&self) {
        let signal = lock(&self.state.inner).signal.clone();
        if let Some(signal) = signal {
            signal.media_server_reset();
        }
    }

    /// Raises an application-entered-background notification.
    pub fn enter_background(&self) {
        let signal = lock(&self.state.inner).signal.clone();
        if let Some(signal) = signal {
            signal.enter_background();
        }
    }

    /// Raises an application-will-enter-foreground notification.
    pub fn enter_foreground(&self) {
        let signal = lock(&self.state.inner).signal.clone();
        if let Some(signal) = signal {
            signal.enter_foreground();
        }
    }

    /// Returns whether the fake audio unit is currently running.
    pub fn is_running(&self) -> bool {
        lock(&self.state.inner).running
    }

    /// Returns the last mute value synced to the fake audio unit.
    pub fn muted(&self) -> bool {
        lock(&self.state.inner).muted
    }

    /// Returns the last echo-cancellation flag synced to the fake audio unit.
    pub fn echo_cancellation(&self) -> bool {
        lock(&self.state.inner).echo_cancellation
    }

    /// Number of times the control worker invoked `start()` on the fake device.
    pub fn start_count(&self) -> usize {
        lock(&self.state.inner).start_count
    }

    /// Number of times the control worker invoked `stop()` on the fake device.
    pub fn stop_count(&self) -> usize {
        lock(&self.state.inner).stop_count
    }

    /// Number of times the control worker invoked `rebuild()` on the fake device.
    pub fn rebuild_count(&self) -> usize {
        lock(&self.state.inner).rebuild_count
    }

    /// Number of times the control worker invoked `dispose()` on the fake device.
    pub fn dispose_count(&self) -> usize {
        lock(&self.state.inner).dispose_count
    }

    pub(super) fn into_factory(&self) -> DeviceFactory {
        let state = Arc::clone(&self.state);
        Box::new(move |spec, rings, signal| {
            {
                let mut g = lock(&state.inner);
                g.rings = Some(rings);
                g.signal = Some(signal);
                g.muted = spec.muted;
                g.echo_cancellation = spec.echo_cancellation;
                g.running = false;
            }
            Box::new(FakeDevice { state })
        })
    }
}

struct FakeDevice {
    state: Arc<FakeState>,
}

impl VoiceDevice for FakeDevice {
    fn start(&mut self) -> Result<(), String> {
        let mut g = lock(&self.state.inner);
        g.start_count += 1;
        if let Some(err) = g.start_errors.pop_front() {
            g.running = false;
            return Err(err);
        }
        g.running = true;
        Ok(())
    }

    fn stop(&mut self) {
        let mut g = lock(&self.state.inner);
        g.stop_count += 1;
        g.running = false;
    }

    fn rebuild(&mut self) -> Result<(), String> {
        let mut g = lock(&self.state.inner);
        g.rebuild_count += 1;
        if let Some(err) = g.rebuild_errors.pop_front() {
            g.running = false;
            return Err(err);
        }
        g.running = true;
        Ok(())
    }

    fn set_muted(&mut self, muted: bool) {
        lock(&self.state.inner).muted = muted;
    }

    fn set_echo_cancellation(&mut self, enabled: bool) {
        lock(&self.state.inner).echo_cancellation = enabled;
    }

    fn dispose(&mut self) {
        let mut g = lock(&self.state.inner);
        g.dispose_count += 1;
        g.running = false;
    }
}
