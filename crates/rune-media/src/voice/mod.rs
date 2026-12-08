//! Echo-cancelled two-way (full-duplex) voice audio: [`Voice`], [`VoiceMic`], and
//! [`VoiceSpeaker`].
//!
//! On **macOS and iOS**, [`Voice::open`] drives Apple's hardware-assisted
//! `kAudioUnitSubType_VoiceProcessingIO` (`vpio`) audio unit across both directions (and on iOS
//! activates `AVAudioSession` in `PlayAndRecord` + `VoiceChat` mode routed to the loudspeaker or a
//! Bluetooth headset). Real-time CoreAudio input and render callbacks touch only lock-free SPSC
//! ring buffers and atomics — zero heap allocations, zero mutex locks, and zero panics across FFI.
//!
//! On **Linux, Windows, Android, and Web (`wasm32`)**, [`Voice::open`] returns
//! [`VoiceError::Unsupported`]. [`Voice::open_fake`] with [`FakeVoice`] runs on every platform for
//! deterministic headless testing of audio pipelines and the duplex lifecycle state machine.
//!
//! # Lifecycle
//!
//! [`Voice::open`] returns immediately in [`VoiceState::Stopped`] without touching audio hardware
//! or triggering the microphone permission dialog (after validating [`VoiceSpec`] and verifying
//! `NSMicrophoneUsageDescription` in bundled Apple `.app`s). Queue initial speaker audio or toggle
//! mute first, then call [`Voice::start`]. Dropping [`Voice`] stops, uninitializes, and disposes
//! the underlying audio unit cleanly.
//!
//! On iOS, `UIApplicationDidEnterBackgroundNotification` and
//! `UIApplicationWillEnterForegroundNotification` intentionally keep an active call running so
//! apps declaring `UIBackgroundModes: audio` stay live. Apps that want to pause in the background
//! should call [`Voice::stop`] from their lifecycle hook.

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod apple;
mod fake;
#[cfg(target_os = "ios")]
mod ios;
mod machine;
#[cfg(target_os = "macos")]
mod macos;
mod ring;
#[cfg(not(any(target_os = "macos", target_os = "ios")))]
mod unsupported;
mod worker;

#[cfg(test)]
mod machine_tests;
#[cfg(test)]
mod ring_tests;
#[cfg(test)]
mod tests;

#[cfg(any(target_os = "macos", target_os = "ios"))]
use apple as platform;
#[cfg(not(any(target_os = "macos", target_os = "ios")))]
use unsupported as platform;

pub use fake::FakeVoice;

use machine::{DEFAULT_SETTLE_DELAY, Event};
use ring::StreamRings;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use worker::{Shared, WorkerHandle};

/// Default voice sample rate (48 kHz).
pub(crate) const DEFAULT_VOICE_SAMPLE_RATE: u32 = 48_000;
/// Minimum supported sample rate in Hz.
const MIN_SAMPLE_RATE: u32 = 8_000;
/// Maximum supported sample rate in Hz.
const MAX_SAMPLE_RATE: u32 = 192_000;
/// Minimum supported channel count (mono).
const MIN_CHANNELS: u16 = 1;
/// Maximum supported channel count for duplex voice processing (stereo).
const MAX_CHANNELS: u16 = 2;
/// Minimum ring-buffer duration.
const MIN_BUFFER_DURATION: Duration = Duration::from_millis(50);
/// Maximum ring-buffer duration.
const MAX_BUFFER_DURATION: Duration = Duration::from_secs(10);
/// Default microphone ring-buffer duration (500 ms).
const DEFAULT_MIC_BUFFER: Duration = Duration::from_millis(500);
/// Default speaker ring-buffer duration (2 s).
const DEFAULT_SPEAKER_BUFFER: Duration = Duration::from_secs(2);
/// Upper bound on microphone ring capacity in `f32` samples (4 MiB).
const MAX_MIC_SAMPLES: usize = 1_048_576;
/// Upper bound on speaker ring capacity in `f32` samples (16 MiB).
const MAX_SPEAKER_SAMPLES: usize = 4_194_304;

/// Error returned when opening a [`Voice`] session fails.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum VoiceError {
    /// Sample rate or channel count is outside the supported range.
    InvalidSpec(String),
    /// Microphone access is denied, restricted, or missing `NSMicrophoneUsageDescription` in a
    /// bundled Apple `.app`.
    PermissionDenied(String),
    /// No native echo-cancelled duplex voice backend is available on this platform yet.
    Unsupported,
    /// Spawning the control worker or opening the platform audio backend failed.
    OpenFailed(String),
}

impl fmt::Display for VoiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(msg) => write!(f, "invalid voice spec: {msg}"),
            Self::PermissionDenied(msg) => write!(f, "voice microphone permission denied: {msg}"),
            Self::Unsupported => {
                write!(f, "echo-cancelled two-way voice audio isn't supported on this platform yet")
            }
            Self::OpenFailed(msg) => write!(f, "couldn't open voice session: {msg}"),
        }
    }
}

impl std::error::Error for VoiceError {}

/// Error returned when pushing playback frames into [`VoiceSpeaker`] fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum VoicePushError {
    /// The speaker ring buffer has no room for a whole frame right now.
    Full,
    /// Input slice length is not a whole multiple of one interleaved frame.
    Unaligned,
    /// The owning [`Voice`] session has been dropped and closed.
    Closed,
}

impl fmt::Display for VoicePushError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => write!(f, "voice speaker buffer is full"),
            Self::Unaligned => write!(f, "PCM slice length is not aligned to whole frames"),
            Self::Closed => write!(f, "voice session is closed"),
        }
    }
}

impl std::error::Error for VoicePushError {}

/// Lifecycle state of a [`Voice`] duplex audio session.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum VoiceState {
    /// Opened or cleanly stopped; the audio unit is idle.
    Stopped,
    /// Starting or resuming the platform voice-processing audio unit.
    Starting,
    /// Actively capturing echo-cancelled microphone frames and playing speaker frames.
    Running,
    /// Rebuilding the audio unit after a device/route change or media server reset.
    Rebuilding,
    /// Paused by a system audio interruption (such as an incoming call on iOS).
    Interrupted,
    /// Unrecoverable open, start, or rebuild error until [`Voice::start`] or [`Voice::stop`].
    Failed(String),
}

/// Discrete state-transition events delivered via [`Voice::take_events`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum VoiceEvent {
    /// The voice session began streaming.
    Started,
    /// The voice session stopped cleanly.
    Stopped,
    /// The audio unit finished rebuilding after a default-device or route change.
    DeviceChanged,
    /// A system audio interruption paused the stream.
    Interrupted,
    /// A system audio interruption ended. `resumed` is `true` when the stream began restarting.
    InterruptionEnded {
        /// Whether the session automatically resumed streaming.
        resumed: bool,
    },
    /// Apple media services reset; the session rebuilt (or disposed if interrupted).
    MediaServerReset,
    /// The session failed to start or rebuild.
    Failed(String),
}

/// Configuration builder for opening a [`Voice`] duplex session.
///
/// Defaults to 48 kHz mono `f32` PCM with hardware echo cancellation enabled, unmuted microphone,
/// a 500 ms drop-oldest microphone ring, and a 2 s speaker ring.
#[derive(Clone)]
pub struct VoiceSpec {
    sample_rate: u32,
    channels: u16,
    echo_cancellation: bool,
    muted: bool,
    mic_buffer: Duration,
    speaker_buffer: Duration,
    waker: Option<rune_core::Waker>,
}

impl Default for VoiceSpec {
    fn default() -> Self {
        Self::new(DEFAULT_VOICE_SAMPLE_RATE, 1)
    }
}

impl fmt::Debug for VoiceSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VoiceSpec")
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field("echo_cancellation", &self.echo_cancellation)
            .field("muted", &self.muted)
            .field("mic_buffer", &self.mic_buffer)
            .field("speaker_buffer", &self.speaker_buffer)
            .field("waker", &self.waker.is_some())
            .finish()
    }
}

impl VoiceSpec {
    /// Creates a spec for `sample_rate` (`8_000..=192_000` Hz) and interleaved `channels`
    /// (`1..=2`, typically `1` mono for voice processing).
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            sample_rate,
            channels,
            echo_cancellation: true,
            muted: false,
            mic_buffer: DEFAULT_MIC_BUFFER,
            speaker_buffer: DEFAULT_SPEAKER_BUFFER,
            waker: None,
        }
    }

    /// Sets the requested sample rate in Hz (`8_000..=192_000`).
    pub fn sample_rate(mut self, sample_rate: u32) -> Self {
        self.sample_rate = sample_rate;
        self
    }

    /// Sets the requested interleaved channel count (`1..=2`).
    pub fn channels(mut self, channels: u16) -> Self {
        self.channels = channels;
        self
    }

    /// Enables or bypasses hardware voice processing / acoustic echo cancellation
    /// (`kAUVoiceIOProperty_BypassVoiceProcessing`). Defaults to `true`.
    pub fn echo_cancellation(mut self, enabled: bool) -> Self {
        self.echo_cancellation = enabled;
        self
    }

    /// Sets the initial microphone mute state. Defaults to `false`.
    pub fn muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    /// Sets the microphone capture ring duration (clamped to `50 ms..=10 s` and capped at 4 MiB).
    pub fn mic_buffer(mut self, duration: Duration) -> Self {
        self.mic_buffer = duration;
        self
    }

    /// Sets the speaker playback ring duration (clamped to `50 ms..=10 s` and capped at 16 MiB).
    pub fn speaker_buffer(mut self, duration: Duration) -> Self {
        self.speaker_buffer = duration;
        self
    }

    /// Installs a waker invoked (outside internal locks) whenever [`Voice::state`] changes or a
    /// [`VoiceEvent`] is queued.
    pub fn waker(mut self, waker: rune_core::Waker) -> Self {
        self.waker = Some(waker);
        self
    }

    pub(super) fn validate(self) -> Result<ValidatedSpec, VoiceError> {
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&self.sample_rate) {
            return Err(VoiceError::InvalidSpec(format!(
                "sample rate {} Hz is outside {}..={} Hz",
                self.sample_rate, MIN_SAMPLE_RATE, MAX_SAMPLE_RATE
            )));
        }
        if !(MIN_CHANNELS..=MAX_CHANNELS).contains(&self.channels) {
            return Err(VoiceError::InvalidSpec(format!(
                "channel count {} is outside {}..={}",
                self.channels, MIN_CHANNELS, MAX_CHANNELS
            )));
        }
        let mic_frames = duration_to_frames(
            self.mic_buffer.clamp(MIN_BUFFER_DURATION, MAX_BUFFER_DURATION),
            self.sample_rate,
            self.channels,
            MAX_MIC_SAMPLES,
        );
        let speaker_frames = duration_to_frames(
            self.speaker_buffer
                .clamp(MIN_BUFFER_DURATION, MAX_BUFFER_DURATION),
            self.sample_rate,
            self.channels,
            MAX_SPEAKER_SAMPLES,
        );
        Ok(ValidatedSpec {
            sample_rate: self.sample_rate,
            channels: self.channels,
            echo_cancellation: self.echo_cancellation,
            muted: self.muted,
            mic_frames,
            speaker_frames,
            waker: self.waker,
        })
    }
}

fn duration_to_frames(
    duration: Duration,
    sample_rate: u32,
    channels: u16,
    max_samples: usize,
) -> usize {
    let ch = usize::from(channels.max(1));
    let max_frames = (max_samples / ch).max(1);
    let nanos = duration.as_nanos();
    let frames = nanos
        .saturating_mul(u128::from(sample_rate))
        .div_ceil(1_000_000_000);
    frames.clamp(1, max_frames as u128) as usize
}

#[derive(Clone)]
pub(super) struct ValidatedSpec {
    pub(super) sample_rate: u32,
    pub(super) channels: u16,
    pub(super) echo_cancellation: bool,
    pub(super) muted: bool,
    pub(super) mic_frames: usize,
    pub(super) speaker_frames: usize,
    pub(super) waker: Option<rune_core::Waker>,
}

/// Control handle for an echo-cancelled two-way voice audio session.
///
/// Paired with lock-free [`VoiceMic`] (receive end) and [`VoiceSpeaker`] (send end) handles
/// returned by [`Voice::open`] or [`Voice::open_fake`]. Dropping [`Voice`] stops, uninitializes,
/// and disposes the audio unit and marks the paired stream ends closed.
pub struct Voice {
    worker: WorkerHandle,
}

impl fmt::Debug for Voice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Voice")
            .field("sample_rate", &self.sample_rate())
            .field("channels", &self.channels())
            .field("state", &self.state())
            .field("muted", &self.muted())
            .field("echo_cancellation", &self.echo_cancellation())
            .finish()
    }
}

impl Voice {
    /// Opens a native echo-cancelled voice session in [`VoiceState::Stopped`].
    ///
    /// Returns immediately without starting hardware capture or prompting for microphone access.
    /// On bundled Apple `.app`s, fails fast with [`VoiceError::PermissionDenied`] when
    /// `NSMicrophoneUsageDescription` is absent from `Info.plist`. Returns
    /// [`VoiceError::Unsupported`] on Linux, Windows, Android, and Web.
    pub fn open(spec: VoiceSpec) -> Result<(Self, VoiceMic, VoiceSpeaker), VoiceError> {
        let validated = spec.validate()?;
        if !platform::IS_SUPPORTED {
            return Err(VoiceError::Unsupported);
        }
        platform::preflight()?;
        Self::open_with_factory(validated, DEFAULT_SETTLE_DELAY, platform::device_factory())
    }

    /// Opens a headless voice session backed by [`FakeVoice`] on any platform (including `wasm32`)
    /// without touching OS audio hardware or permissions.
    pub fn open_fake(
        spec: VoiceSpec,
        fake: &FakeVoice,
    ) -> Result<(Self, VoiceMic, VoiceSpeaker), VoiceError> {
        let validated = spec.validate()?;
        Self::open_with_factory(validated, fake.settle_delay(), fake.into_factory())
    }

    fn open_with_factory(
        spec: ValidatedSpec,
        settle_delay: Duration,
        factory: worker::DeviceFactory,
    ) -> Result<(Self, VoiceMic, VoiceSpeaker), VoiceError> {
        let rings = Arc::new(StreamRings::new(
            spec.sample_rate,
            spec.channels,
            spec.mic_frames,
            spec.speaker_frames,
            spec.muted,
            spec.echo_cancellation,
        ));
        let worker = Shared::spawn(spec, Arc::clone(&rings), settle_delay, factory)?;
        let mic = VoiceMic {
            rings: Arc::clone(&rings),
        };
        let speaker = VoiceSpeaker { rings };
        Ok((Self { worker }, mic, speaker))
    }

    /// Begins (or resumes) duplex echo-cancelled streaming asynchronously on the control worker.
    pub fn start(&self) {
        self.worker.shared.push_event(Event::Start);
    }

    /// Stops duplex streaming and releases the active audio unit asynchronously.
    pub fn stop(&self) {
        self.worker.shared.push_event(Event::Stop);
    }

    /// Sets microphone uplink mute.
    ///
    /// Takes effect immediately inside the real-time input callback (replacing captured samples
    /// with digital silence) and syncs `kAUVoiceIOProperty_MuteOutput` on the audio unit.
    pub fn set_muted(&self, muted: bool) {
        self.worker.shared.rings.muted.store(muted, Ordering::Relaxed);
        self.worker.shared.push_event(Event::SyncMute);
    }

    /// Returns whether microphone uplink mute is enabled.
    pub fn muted(&self) -> bool {
        self.worker.shared.rings.muted.load(Ordering::Relaxed)
    }

    /// Enables or bypasses hardware voice processing / acoustic echo cancellation
    /// (`kAUVoiceIOProperty_BypassVoiceProcessing`).
    pub fn set_echo_cancellation(&self, enabled: bool) {
        self.worker
            .shared
            .rings
            .echo_cancellation
            .store(enabled, Ordering::Relaxed);
        self.worker.shared.push_event(Event::SyncEchoCancellation);
    }

    /// Returns whether echo cancellation / voice processing is enabled.
    pub fn echo_cancellation(&self) -> bool {
        self.worker
            .shared
            .rings
            .echo_cancellation
            .load(Ordering::Relaxed)
    }

    /// Configured sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.worker.shared.rings.sample_rate
    }

    /// Configured interleaved channel count (`1` mono or `2` stereo).
    pub fn channels(&self) -> u16 {
        self.worker.shared.rings.channels
    }

    /// Current lifecycle state snapshot.
    pub fn state(&self) -> VoiceState {
        self.worker.shared.state()
    }

    /// Drains discrete lifecycle events recorded since the last call (oldest first, capped at 64).
    pub fn take_events(&self) -> Vec<VoiceEvent> {
        self.worker.shared.take_events()
    }

    /// Replaces the waker notified on state changes and newly queued [`VoiceEvent`]s.
    pub fn set_waker(&self, waker: rune_core::Waker) {
        self.worker.shared.set_waker(waker);
    }
}

/// Lock-free single-consumer receive end yielding echo-cancelled interleaved `f32` microphone
/// frames from a [`Voice`] session.
pub struct VoiceMic {
    rings: Arc<StreamRings>,
}

impl fmt::Debug for VoiceMic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VoiceMic")
            .field("sample_rate", &self.sample_rate())
            .field("channels", &self.channels())
            .field("available_frames", &self.available_frames())
            .field("dropped_frames", &self.dropped_frames())
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl VoiceMic {
    /// Configured sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.rings.sample_rate
    }

    /// Configured interleaved channel count.
    pub fn channels(&self) -> u16 {
        self.rings.channels
    }

    /// Total ring-buffer capacity in frames (power of two).
    pub fn capacity_frames(&self) -> usize {
        self.rings.mic.capacity_frames()
    }

    /// Unread microphone frames currently buffered.
    pub fn available_frames(&self) -> usize {
        self.rings.mic.queued_frames()
    }

    /// Cumulative frames dropped due to microphone ring overflow.
    pub fn dropped_frames(&self) -> u64 {
        self.rings.mic.dropped_frames()
    }

    /// Returns `true` once the owning [`Voice`] handle has been dropped.
    pub fn is_closed(&self) -> bool {
        self.rings.closed.load(Ordering::Acquire)
    }

    /// Copies up to `dst.len() / channels()` whole interleaved `f32` frames into `dst` without
    /// blocking or allocating. Returns the number of **frames** copied.
    pub fn read(&mut self, dst: &mut [f32]) -> usize {
        self.rings.mic.pop(dst)
    }

    /// Discards all buffered microphone frames without blocking. Returns frames discarded.
    pub fn clear(&mut self) -> usize {
        self.rings.mic.clear_consumer()
    }
}

/// Lock-free single-producer send end queuing interleaved `f32` playback frames for a [`Voice`]
/// session's far-end speaker, with barge-in [`clear`](Self::clear) and
/// [`played_frames`](Self::played_frames) tracking.
pub struct VoiceSpeaker {
    rings: Arc<StreamRings>,
}

impl fmt::Debug for VoiceSpeaker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VoiceSpeaker")
            .field("sample_rate", &self.sample_rate())
            .field("channels", &self.channels())
            .field("queued_frames", &self.queued_frames())
            .field("played_frames", &self.played_frames())
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl VoiceSpeaker {
    /// Configured sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.rings.sample_rate
    }

    /// Configured interleaved channel count.
    pub fn channels(&self) -> u16 {
        self.rings.channels
    }

    /// Total ring-buffer capacity in frames (power of two).
    pub fn capacity_frames(&self) -> usize {
        self.rings.speaker.capacity_frames()
    }

    /// Unread, non-cleared frames currently queued for playback.
    pub fn queued_frames(&self) -> usize {
        self.rings.speaker.queued_frames()
    }

    /// Whole frames that can be pushed immediately without blocking.
    pub fn free_frames(&self) -> usize {
        self.rings.speaker.free_frames()
    }

    /// Cumulative frames actually pulled by the audio render callback for playback. Frames
    /// discarded via [`clear`](Self::clear) are **not** counted.
    pub fn played_frames(&self) -> u64 {
        self.rings.played_frames.load(Ordering::Relaxed)
    }

    /// Returns `true` once the owning [`Voice`] handle has been dropped.
    pub fn is_closed(&self) -> bool {
        self.rings.closed.load(Ordering::Acquire)
    }

    /// Queues whole interleaved `f32` frames without blocking or allocating.
    ///
    /// Returns the number of **frames** accepted (which may be fewer than `samples.len() /
    /// channels()` if the ring is nearly full), `Ok(0)` for an empty slice, or
    /// [`VoicePushError::Full`] when a non-empty push cannot fit a single frame.
    pub fn push(&mut self, samples: &[f32]) -> Result<usize, VoicePushError> {
        if self.is_closed() {
            return Err(VoicePushError::Closed);
        }
        let ch = usize::from(self.rings.channels);
        if !samples.len().is_multiple_of(ch) {
            return Err(VoicePushError::Unaligned);
        }
        if samples.is_empty() {
            return Ok(0);
        }
        let written = self.rings.speaker.push(samples);
        if written == 0 {
            Err(VoicePushError::Full)
        } else {
            Ok(written)
        }
    }

    /// Immediately discards all queued (unplayed) speaker frames for barge-in without blocking.
    ///
    /// Discarded frames are never played and never added to [`played_frames`](Self::played_frames).
    pub fn clear(&mut self) {
        self.rings.speaker.clear_producer();
    }
}
