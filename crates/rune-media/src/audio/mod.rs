//! Cross-platform streaming PCM audio output: a cheap, cloneable [`AudioOutput`] handle
//! supporting both non-blocking buffered push (`i16` / `f32` interleaved PCM) and low-latency
//! real-time pull / render callbacks ([`AudioOutputSpec::on_render`]), with device format
//! negotiation, OS buffer-acceptance tracking, transparent default-device rebind, post-buffer
//! volume/mute, monotonic latency-adjusted playback timing, non-blocking `Drop`, and automatic
//! headless silent fallback.
//!
//! Callers normally reach these types through `rune`, which re-exports them.

mod buffer;
pub(crate) mod clip;
#[cfg(any(target_os = "macos", target_os = "ios", test))]
pub(crate) mod coreaudio;
pub(crate) mod input;
#[cfg(target_os = "linux")]
mod linux;
mod machine;
#[cfg(target_os = "macos")]
mod macos;
pub(crate) mod mixer;
mod render;
pub(crate) mod scrub;
mod silent;
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
mod unsupported;
#[cfg(any(target_os = "windows", test))]
pub(crate) mod wasapi;
pub(crate) mod waveform;
#[cfg(target_os = "windows")]
mod windows;
mod worker;

pub use clip::AudioClip;
pub use clip::AudioClipError;
pub use clip::AudioClipPlayer;
pub use clip::AudioLoopBounds;
pub use clip::AudioTrim;
pub use input::AudioInputCallback;
pub use input::AudioInputConfig;
pub use input::AudioInputDevice;
pub use input::AudioInputError;
pub use input::AudioInputFeeder;
pub use input::AudioInputState;
pub use input::AudioInputStream;
pub use input::list_audio_input_devices;
pub use mixer::AudioMixerOutput;
pub use mixer::MixerConfig;
pub use mixer::MixerError;
pub use mixer::MixerEvent;
pub use mixer::MixerEventKind;
pub use mixer::MultiTrackMixer;
pub use mixer::OutputLimiter;
pub use mixer::SoloMode;
pub use mixer::TrackConfig;
pub use mixer::TrackHandle;
pub use mixer::TrackId;
pub use mixer::TrackRole;
pub use render::AudioRenderCallback;
pub use render::AudioRenderInfo;
pub use scrub::CallbackPcmSource;
pub use scrub::PcmWindowSource;
pub use scrub::PcmWindowStreamer;
pub use scrub::ScrubError;
pub use scrub::ShuttleConfig;
pub use scrub::ShuttleEffect;
pub use scrub::ShuttleEffects;
pub use scrub::ShuttleEvent;
pub use scrub::ShuttleRate;
pub use scrub::ShuttleState;
pub use scrub::ShuttleTransport;
pub use scrub::StreamingPcmRing;
pub use scrub::WindowStreamConfig;
pub use scrub::step_shuttle;
pub use waveform::BeatMarker;
pub use waveform::WaveformBin;
pub use waveform::WaveformBuilder;
pub use waveform::WaveformConfig;
pub use waveform::WaveformError;
pub use waveform::WaveformJob;
pub use waveform::WaveformLevel;
pub use waveform::WaveformMipmap;
pub use waveform::WaveformProgress;
pub use waveform::WaveformState;

use buffer::{DEFAULT_BUFFER_DURATION, bounded_capacity_frames};
use machine::{Event, frames_to_duration, step};
use render::{DEFAULT_PULL_TARGET_LATENCY, clamp_target_latency};
use rune_core::time::Instant;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::Duration;
use worker::{Shared, apply_event};

#[cfg(target_os = "linux")]
use linux as backend;
#[cfg(target_os = "macos")]
use macos as backend;
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
use unsupported as backend;
#[cfg(target_os = "windows")]
use windows as backend;

/// Minimum supported sample rate in Hz.
pub(crate) const MIN_SAMPLE_RATE: u32 = 8_000;
/// Maximum supported sample rate in Hz.
pub(crate) const MAX_SAMPLE_RATE: u32 = 192_000;
/// Minimum supported channel count.
pub(crate) const MIN_CHANNELS: u16 = 1;
/// Maximum supported channel count.
pub(crate) const MAX_CHANNELS: u16 = 8;
/// Maximum unread events retained before dropping the oldest.
pub(super) const MAX_EVENTS: usize = 64;
/// Latency-polling cadence during non-blocking drain or while waiting for device dry-out.
pub(super) const DRAIN_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Injectable monotonic clock used by the state machine and silent sink.
pub(crate) type ClockFn = Arc<dyn Fn() -> Instant + Send + Sync>;

/// Factory closure opening (or reopening after a default output device change) a platform sink.
pub(crate) type ReopenFn = Arc<dyn Fn(&ReopenSpec) -> Result<OpenedSink, AudioOutputError> + Send + Sync>;

static HEADLESS_AUDIO: AtomicBool = AtomicBool::new(false);
thread_local! {
    static HEADLESS_AUDIO_LOCAL: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Configures whether [`AudioOutput::open`] automatically falls back to [`AudioOutput::open_silent`]
/// instead of touching host audio hardware.
///
/// `rune` enables this automatically during headless runs (`rune::is_headless()`, `--snap`,
/// `--script`, `--tree`, `--html`, and `App::headless_runtime`). Standalone `rune-media` callers
/// default to `false`.
pub fn set_headless_audio(headless: bool) {
    HEADLESS_AUDIO.store(headless, Ordering::Relaxed);
}

/// Returns whether [`AudioOutput::open`] currently falls back to [`AudioOutput::open_silent`].
pub fn is_headless_audio() -> bool {
    HEADLESS_AUDIO_LOCAL
        .try_with(std::cell::Cell::get)
        .ok()
        .flatten()
        .unwrap_or_else(|| HEADLESS_AUDIO.load(Ordering::Relaxed))
}

/// Thread-local headless override so parallel unit tests in `rune` and `rune-media` never leak
/// headless audio state across threads.
#[doc(hidden)]
pub fn set_headless_audio_for_thread(headless: Option<bool>) {
    HEADLESS_AUDIO_LOCAL.with(|cell| cell.set(headless));
}

/// Replaces the thread-local headless override and returns its previous value so scoped runs can
/// restore it on drop (including during unwind).
#[doc(hidden)]
pub fn swap_headless_audio_for_thread(headless: Option<bool>) -> Option<bool> {
    HEADLESS_AUDIO_LOCAL.with(|cell| cell.replace(headless))
}

/// Sample encoding for interleaved PCM frames in an [`AudioOutput`].
///
/// ```
/// use rune_media::SampleFormat;
///
/// assert_eq!(SampleFormat::I16.bytes_per_sample(), 2);
/// assert_eq!(SampleFormat::F32.bytes_per_sample(), 4);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SampleFormat {
    /// Interleaved signed 16-bit little-endian PCM (`i16`).
    I16,
    /// Interleaved 32-bit IEEE 754 float little-endian PCM in `[-1.0, 1.0]` (`f32`).
    F32,
}

impl SampleFormat {
    /// Size in bytes of one channel sample.
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::I16 => 2,
            Self::F32 => 4,
        }
    }
}

/// Which platform audio backend drives an [`AudioOutput`].
///
/// ```
/// use rune_media::{AudioBackend, AudioOutput, AudioOutputSpec, SampleFormat};
///
/// let audio = AudioOutput::open_silent(AudioOutputSpec::new(SampleFormat::I16, 48_000, 2))?;
/// assert_eq!(audio.backend(), AudioBackend::Silent);
/// # Ok::<(), rune_media::AudioOutputError>(())
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AudioBackend {
    /// PulseAudio (including PipeWire via `pipewire-pulse`).
    PulseAudio,
    /// Advanced Linux Sound Architecture (ALSA).
    Alsa,
    /// Windows Audio Session API (shared-mode WASAPI).
    Wasapi,
    /// macOS Core Audio (`AudioToolbox` / `CoreAudio`).
    CoreAudio,
    /// Silent clock-paced virtual sink (no OS audio device).
    Silent,
}

/// Lifecycle state of an [`AudioOutput`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioOutputState {
    /// Output is paused; no audio is being written and the worker is parked.
    Paused,
    /// Actively streaming PCM to the output device.
    Playing,
    /// [`AudioOutput::finish`] was called; draining queued and device-buffered audio.
    Draining,
    /// All queued and device-buffered audio finished playing cleanly.
    Ended,
    /// The output device disconnected or failed unrecoverably.
    DeviceLost(String),
}

/// Discrete state-transition events delivered via [`AudioOutput::take_events`].
///
/// ```
/// use rune_media::{AudioEvent, AudioOutput, AudioOutputSpec, SampleFormat};
///
/// let audio = AudioOutput::open_silent(AudioOutputSpec::new(SampleFormat::I16, 48_000, 2))?;
/// audio.finish();
/// assert_eq!(audio.take_events(), vec![AudioEvent::Ended]);
/// # Ok::<(), rune_media::AudioOutputError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioEvent {
    /// Playback starved because the buffer and device ran dry while playing. Reported once per
    /// underrun transition until new samples arrive and play again.
    Underrun,
    /// The stream transparently rebound to a new default output device after a device handoff.
    /// Reports the active negotiated `sample_rate` and `channels` on the new device.
    DeviceChanged {
        /// Active sample rate in Hz after rebinding.
        sample_rate: u32,
        /// Active interleaved channel count after rebinding.
        channels: u16,
    },
    /// A [`finish`](AudioOutput::finish) drain completed cleanly.
    Ended,
    /// The output device was lost unrecoverably (or rebinding failed).
    DeviceLost(String),
}

/// Monotonic playback position snapshot reported by [`AudioOutput::position`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioPosition {
    pub(crate) heard_frames: u64,
    pub(crate) accepted_frames: u64,
    pub(crate) sample_rate: u32,
    pub(crate) queued_frames: u64,
    pub(crate) latency: Duration,
}

impl AudioPosition {
    /// Monotonic count of frames heard at the speakers since open or the last
    /// [`flush`](AudioOutput::flush).
    pub fn heard_frames(&self) -> u64 {
        self.heard_frames
    }

    /// Cumulative frames confirmed accepted by the OS output device since open or the last
    /// [`flush`](AudioOutput::flush). Distinct from app-ring acceptance in push mode; rolls back
    /// to [`heard_frames`](Self::heard_frames) on pause or default output device handoff.
    pub fn accepted_frames(&self) -> u64 {
        self.accepted_frames
    }

    /// Playback time corresponding to [`heard_frames`](Self::heard_frames).
    pub fn duration(&self) -> Duration {
        frames_to_duration(self.heard_frames, self.sample_rate)
    }

    /// Unread frames still buffered in the app push ring waiting to be written to the device
    /// (always `0` in pull / render callback mode).
    pub fn queued_frames(&self) -> u64 {
        self.queued_frames
    }

    /// Estimated latency of audio already accepted by the device and not yet heard.
    pub fn latency(&self) -> Duration {
        self.latency
    }
}

/// Error returned when opening an [`AudioOutput`] fails.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioOutputError {
    /// Sample rate or channel count is outside the supported range (`8_000..=192_000` Hz, `1..=8`
    /// channels).
    InvalidSpec(String),
    /// No real audio output backend is available on this platform yet.
    Unsupported,
    /// Opening the platform audio device failed.
    OpenFailed(String),
}

impl fmt::Display for AudioOutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(msg) => write!(f, "invalid audio output spec: {msg}"),
            Self::Unsupported => write!(f, "audio output isn't supported on this platform yet"),
            Self::OpenFailed(msg) => write!(f, "couldn't open audio output: {msg}"),
        }
    }
}

impl std::error::Error for AudioOutputError {}

/// Error returned when pushing PCM into an [`AudioOutput`] cannot accept any frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioPushError {
    /// The ring buffer has no room for a whole frame right now; wait for capacity and retry.
    Full,
    /// [`AudioOutput::finish`] has already been called; call [`flush`](AudioOutput::flush) to
    /// reset before pushing again.
    Draining,
    /// The output device was lost unrecoverably.
    DeviceLost,
    /// Typed push (`push_i16` / `push_f32`) did not match the stream's [`SampleFormat`].
    FormatMismatch,
    /// Input slice length was not a whole multiple of one interleaved frame.
    Unaligned,
    /// The stream was opened in pull / render callback mode via [`AudioOutputSpec::on_render`]
    /// and does not accept pushed PCM buffers.
    PullMode,
}

impl fmt::Display for AudioPushError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => write!(f, "audio output buffer is full"),
            Self::Draining => write!(f, "audio output is draining or ended"),
            Self::DeviceLost => write!(f, "audio output device was lost"),
            Self::FormatMismatch => write!(f, "sample format mismatch"),
            Self::Unaligned => write!(f, "PCM slice length is not aligned to whole frames"),
            Self::PullMode => write!(f, "cannot push PCM into a pull-mode audio output stream"),
        }
    }
}

impl std::error::Error for AudioPushError {}

/// Configuration builder for opening an [`AudioOutput`].
///
/// Defaults to buffered push mode (2.5 s ring, volume `1.0`, unmuted, app name `"Rune"`, stream
/// name `"Audio"`). Install a real-time render callback with [`on_render`](Self::on_render) for
/// low-latency clocked procedural audio.
#[derive(Clone)]
pub struct AudioOutputSpec {
    format: SampleFormat,
    sample_rate: u32,
    channels: u16,
    buffer_duration: Duration,
    target_latency: Option<Duration>,
    negotiate_format: bool,
    volume: f32,
    muted: bool,
    app_name: String,
    stream_name: String,
    render: Option<AudioRenderCallback>,
    waker: Option<rune_core::Waker>,
}

impl fmt::Debug for AudioOutputSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioOutputSpec")
            .field("format", &self.format)
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field("buffer_duration", &self.buffer_duration)
            .field("target_latency", &self.target_latency)
            .field("negotiate_format", &self.negotiate_format)
            .field("volume", &self.volume)
            .field("muted", &self.muted)
            .field("app_name", &self.app_name)
            .field("stream_name", &self.stream_name)
            .field("on_render", &self.render.is_some())
            .field("waker", &self.waker.is_some())
            .finish()
    }
}

impl AudioOutputSpec {
    /// Creates a spec with the requested PCM format, sample rate (`8_000..=192_000` Hz), and
    /// interleaved channel count (`1..=8`).
    pub fn new(format: SampleFormat, sample_rate: u32, channels: u16) -> Self {
        Self {
            format,
            sample_rate,
            channels,
            buffer_duration: DEFAULT_BUFFER_DURATION,
            target_latency: None,
            negotiate_format: false,
            volume: 1.0,
            muted: false,
            app_name: "Rune".to_owned(),
            stream_name: "Audio".to_owned(),
            render: None,
            waker: None,
        }
    }

    /// Sets the push-mode ring-buffer duration. Clamped to `100 ms..=10 s` and capped at 16 MiB.
    /// Ignored in pull mode ([`on_render`](Self::on_render)), which allocates no push ring.
    pub fn buffer_duration(mut self, duration: Duration) -> Self {
        self.buffer_duration = duration;
        self
    }

    /// Sets the target OS output device buffer latency (clamped to `2 ms..=200 ms`). Pull mode
    /// defaults to 10 ms when unset; push mode preserves each backend's default (~36–60 ms).
    pub fn target_latency(mut self, duration: Duration) -> Self {
        self.target_latency = Some(clamp_target_latency(duration));
        self
    }

    /// Allows [`AudioOutput::open`] (and transparent default-device rebinds) to adopt the output
    /// device's native mix sample rate and channel count (clamped to supported bounds) instead of
    /// forcing OS resampling. Read the negotiated values via [`AudioOutput::sample_rate`],
    /// [`AudioOutput::channels`], [`AudioRenderInfo`], and [`AudioEvent::DeviceChanged`].
    pub fn negotiate_format(mut self, negotiate: bool) -> Self {
        self.negotiate_format = negotiate;
        self
    }

    /// Enables real-time pull / render callback mode on the stream (mirroring
    /// [`AudioInputConfig::on_samples`]).
    ///
    /// While playing, the audio worker invokes `callback` outside internal locks with a
    /// pre-allocated, pre-zeroed interleaved `f32` buffer and [`AudioRenderInfo`] timing whose
    /// `frame_index` advances only when the OS output confirms acceptance. Post-buffer volume and
    /// mute are applied automatically after `callback` returns. Calling `push_*` on a pull-mode
    /// stream returns [`AudioPushError::PullMode`].
    pub fn on_render(
        mut self,
        callback: impl Fn(&mut [f32], AudioRenderInfo) -> usize + Send + Sync + 'static,
    ) -> Self {
        self.render = Some(Arc::new(callback));
        self
    }

    /// Sets the initial linear volume gain in `0.0..=1.0`. Non-finite values are ignored.
    pub fn volume(mut self, volume: f32) -> Self {
        if volume.is_finite() {
            self.volume = volume.clamp(0.0, 1.0);
        }
        self
    }

    /// Sets the initial mute state.
    pub fn muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    /// Sets the application name reported to the system audio mixer.
    pub fn app_name(mut self, name: impl Into<String>) -> Self {
        self.app_name = name.into();
        self
    }

    /// Sets the stream description reported to the system audio mixer.
    pub fn stream_name(mut self, name: impl Into<String>) -> Self {
        self.stream_name = name.into();
        self
    }

    /// Installs a waker notified when discrete [`AudioEvent`] transitions occur.
    pub fn waker(mut self, waker: rune_core::Waker) -> Self {
        self.waker = Some(waker);
        self
    }

    pub(crate) fn validate(self) -> Result<ValidatedSpec, AudioOutputError> {
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&self.sample_rate) {
            return Err(AudioOutputError::InvalidSpec(format!(
                "sample rate {} Hz outside {MIN_SAMPLE_RATE}..={MAX_SAMPLE_RATE}",
                self.sample_rate
            )));
        }
        if !(MIN_CHANNELS..=MAX_CHANNELS).contains(&self.channels) {
            return Err(AudioOutputError::InvalidSpec(format!(
                "channel count {} outside {MIN_CHANNELS}..={MAX_CHANNELS}",
                self.channels
            )));
        }
        let frame_bytes = self.format.bytes_per_sample() * usize::from(self.channels);
        let capacity_frames = if self.render.is_some() {
            0
        } else {
            bounded_capacity_frames(self.sample_rate, frame_bytes, self.buffer_duration)
        };
        Ok(ValidatedSpec {
            format: self.format,
            sample_rate: self.sample_rate,
            channels: self.channels,
            frame_bytes,
            capacity_frames,
            buffer_duration: self.buffer_duration,
            target_latency: self.target_latency,
            negotiate_format: self.negotiate_format,
            volume: self.volume,
            muted: self.muted,
            app_name: self.app_name,
            stream_name: self.stream_name,
            render: self.render,
            waker: self.waker,
        })
    }
}

/// Cloneable backend-open parameters preserved across transparent default-device rebinds.
#[allow(dead_code)] // Platform backends read the subset of fields they support.
#[derive(Clone)]
pub(crate) struct ReopenSpec {
    pub(crate) format: SampleFormat,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
    pub(crate) target_latency: Option<Duration>,
    pub(crate) negotiate_format: bool,
    pub(crate) pull_mode: bool,
    pub(crate) app_name: String,
    pub(crate) stream_name: String,
}

impl ReopenSpec {
    #[allow(dead_code)] // Used by Windows, macOS, and Linux backends.
    pub(crate) fn target_latency_ms(&self, push_default_ms: u64) -> u64 {
        let dur = self
            .target_latency
            .or_else(|| self.pull_mode.then_some(DEFAULT_PULL_TARGET_LATENCY));
        match dur {
            Some(d) => (d.as_millis() as u64).max(1),
            None => push_default_ms,
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn to_backend_spec(&self) -> ValidatedSpec {
        let frame_bytes = self.format.bytes_per_sample() * usize::from(self.channels);
        ValidatedSpec {
            format: self.format,
            sample_rate: self.sample_rate,
            channels: self.channels,
            frame_bytes,
            capacity_frames: 0,
            buffer_duration: DEFAULT_BUFFER_DURATION,
            target_latency: self
                .target_latency
                .or_else(|| self.pull_mode.then_some(DEFAULT_PULL_TARGET_LATENCY)),
            negotiate_format: self.negotiate_format,
            volume: 1.0,
            muted: false,
            app_name: self.app_name.clone(),
            stream_name: self.stream_name.clone(),
            render: None,
            waker: None,
        }
    }
}

/// Validated stream parameters passed to [`Shared`] and platform [`SinkDevice`] constructors.
#[allow(dead_code)] // Fields like `app_name` and `stream_name` are read by platform backends.
pub(crate) struct ValidatedSpec {
    pub(crate) format: SampleFormat,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
    pub(crate) frame_bytes: usize,
    pub(crate) capacity_frames: usize,
    pub(crate) buffer_duration: Duration,
    pub(crate) target_latency: Option<Duration>,
    pub(crate) negotiate_format: bool,
    pub(crate) volume: f32,
    pub(crate) muted: bool,
    pub(crate) app_name: String,
    pub(crate) stream_name: String,
    pub(crate) render: Option<AudioRenderCallback>,
    pub(crate) waker: Option<rune_core::Waker>,
}

impl ValidatedSpec {
    pub(crate) fn reopen_spec(&self) -> ReopenSpec {
        ReopenSpec {
            format: self.format,
            sample_rate: self.sample_rate,
            channels: self.channels,
            target_latency: self.target_latency,
            negotiate_format: self.negotiate_format,
            pull_mode: self.render.is_some(),
            app_name: self.app_name.clone(),
            stream_name: self.stream_name.clone(),
        }
    }

    pub(crate) fn target_latency_ms(&self, push_default_ms: u64) -> u64 {
        let dur = self
            .target_latency
            .or_else(|| self.render.is_some().then_some(DEFAULT_PULL_TARGET_LATENCY));
        match dur {
            Some(d) => (d.as_millis() as u64).max(1),
            None => push_default_ms,
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn target_latency_us(&self, push_default_us: u32) -> u32 {
        let dur = self
            .target_latency
            .or_else(|| self.render.is_some().then_some(DEFAULT_PULL_TARGET_LATENCY));
        match dur {
            Some(d) => (d.as_micros().min(u128::from(u32::MAX)) as u32).max(1_000),
            None => push_default_us,
        }
    }
}

/// Platform sink together with its negotiated sample rate and channel count.
pub(crate) struct OpenedSink {
    pub(crate) device: Box<dyn SinkDevice>,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
}

/// Recoverable, handoff, or terminal error returned by a platform [`SinkDevice`].
#[allow(dead_code)] // Variants are produced by platform backends and deterministic test fakes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SinkError {
    /// Recoverable underrun (e.g. ALSA `-EPIPE` after `snd_pcm_prepare`).
    Underrun,
    /// Default output device changed or endpoint was invalidated; worker transparently reopens.
    Rebind(String),
    /// Unrecoverable device loss; the output transitions to `AudioOutputState::DeviceLost`.
    Lost(String),
}

/// Internal platform audio sink seam implemented by `silent`, OS backends (Linux PulseAudio/ALSA,
/// Windows WASAPI, macOS Core Audio), and deterministic test fakes.
pub(crate) trait SinkDevice: Send {
    /// Which backend drives this sink.
    fn backend(&self) -> AudioBackend;

    /// Optional pre-query of free device frames for pull mode so callbacks only run when the OS
    /// ring can accept frames. Returns `Ok(None)` when the backend paces inside [`write`].
    fn available_frames(&mut self) -> Result<Option<usize>, SinkError> {
        Ok(None)
    }

    /// Writes interleaved post-gain PCM bytes (a whole number of frames). Returns the number of
    /// frames confirmed accepted by the OS device.
    fn write(&mut self, pcm: &[u8]) -> Result<usize, SinkError>;

    /// Frames already accepted by [`write`](Self::write) that have not yet reached the speakers.
    fn latency_frames(&mut self) -> Result<u64, SinkError>;

    /// Discards all buffered unheard audio inside the device immediately.
    fn flush(&mut self) -> Result<(), SinkError>;

    /// Optional sleep duration when the sink does not pace writes by blocking on its own.
    fn pace(&self) -> Duration {
        Duration::ZERO
    }
}

/// Cloneable, thread-safe streaming PCM audio output with a monotonic playback clock.
///
/// All post-open methods — including `Drop` — are non-blocking and safe to call from any thread.
/// Volume and mute are applied after buffering/rendering so UI slider changes take effect on the
/// next write quantum.
#[derive(Clone)]
pub struct AudioOutput {
    shared: Arc<Shared>,
}

impl fmt::Debug for AudioOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let g = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("AudioOutput")
            .field("backend", &self.shared.backend)
            .field("format", &self.shared.format)
            .field("sample_rate", &self.shared.sample_rate())
            .field("channels", &self.shared.channels())
            .field("pull_mode", &self.shared.is_pull_mode())
            .field("state", &g.phase.public_state())
            .finish()
    }
}

impl AudioOutput {
    /// Opens a real OS audio output stream for `spec`, or automatically falls back to
    /// [`AudioOutput::open_silent`] when headless ([`is_headless_audio`] / `rune::is_headless()`).
    ///
    /// Returns [`AudioOutputError::Unsupported`] on platforms without a native backend when not
    /// headless.
    pub fn open(spec: AudioOutputSpec) -> Result<Self, AudioOutputError> {
        if is_headless_audio() {
            return Self::open_silent(spec);
        }
        let validated = spec.validate()?;
        if !backend::IS_SUPPORTED {
            return Err(AudioOutputError::Unsupported);
        }
        let opener: ReopenFn = Arc::new(backend::open);
        let shared = Shared::new_from_opener(validated, opener, Arc::new(rune_core::time::now))?;
        Ok(Self { shared })
    }

    /// Opens a silent clock-paced virtual output that works on every platform (including `wasm32`)
    /// without opening any OS audio device or producing sound.
    pub fn open_silent(spec: AudioOutputSpec) -> Result<Self, AudioOutputError> {
        let validated = spec.validate()?;
        let clock: ClockFn = Arc::new(rune_core::time::now);
        let device = Box::new(silent::SilentDevice::new(&validated, clock.clone()));
        Self::from_device(validated, device, clock)
    }

    pub(crate) fn from_device(
        spec: ValidatedSpec,
        device: Box<dyn SinkDevice>,
        clock: ClockFn,
    ) -> Result<Self, AudioOutputError> {
        Ok(Self { shared: Shared::new_with_device(spec, device, None, clock)? })
    }

    #[cfg(test)]
    pub(crate) fn from_device_with_reopen(
        spec: ValidatedSpec,
        device: Box<dyn SinkDevice>,
        reopen: ReopenFn,
        clock: ClockFn,
    ) -> Result<Self, AudioOutputError> {
        Ok(Self { shared: Shared::new_with_device(spec, device, Some(reopen), clock)? })
    }

    pub(crate) fn downgrade(&self) -> std::sync::Weak<Shared> {
        Arc::downgrade(&self.shared)
    }

    /// Sample encoding of this stream.
    pub fn format(&self) -> SampleFormat { self.shared.format }

    /// Active (possibly negotiated) sample rate in Hz.
    pub fn sample_rate(&self) -> u32 { self.shared.sample_rate() }

    /// Active (possibly negotiated) interleaved channel count per frame.
    pub fn channels(&self) -> u16 { self.shared.channels() }

    /// Backend driving this output.
    pub fn backend(&self) -> AudioBackend { self.shared.backend }

    /// Whether this output was opened in pull / render callback mode ([`AudioOutputSpec::on_render`]).
    pub fn is_pull_mode(&self) -> bool { self.shared.is_pull_mode() }

    /// Total push ring-buffer capacity in frames (`0` in pull mode).
    pub fn capacity_frames(&self) -> usize { self.shared.capacity_frames() }

    /// Frames that can be pushed right now without returning [`AudioPushError::Full`] (`0` in pull mode).
    pub fn free_frames(&self) -> usize {
        if self.shared.is_pull_mode() {
            return 0;
        }
        self.shared.sync_inline();
        self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner).buffer.free_frames()
    }

    /// Bytes that can be pushed right now without returning [`AudioPushError::Full`] (`0` in pull mode).
    pub fn free_bytes(&self) -> usize {
        if self.shared.is_pull_mode() {
            return 0;
        }
        self.shared.sync_inline();
        self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner).buffer.free_bytes()
    }

    /// Whether the ring buffer currently has room for at least `frames` whole frames.
    pub fn has_capacity(&self, frames: usize) -> bool {
        self.free_frames() >= frames
    }

    /// Pushes interleaved little-endian PCM bytes without blocking. Returns the number of bytes
    /// accepted (always a whole number of frames).
    pub fn push_bytes(&self, pcm: &[u8]) -> Result<usize, AudioPushError> {
        let frame_bytes = self.shared.frame_bytes();
        self.shared.push_with(
            || pcm.len().is_multiple_of(frame_bytes).then_some(()).ok_or(AudioPushError::Unaligned),
            |buf| buf.push_bytes(pcm),
        )
    }

    /// Pushes interleaved `i16` samples without blocking. Returns the number of frames accepted.
    pub fn push_i16(&self, samples: &[i16]) -> Result<usize, AudioPushError> {
        let format = self.shared.format;
        let channels = usize::from(self.shared.channels());
        self.shared.push_with(
            || {
                if format != SampleFormat::I16 {
                    return Err(AudioPushError::FormatMismatch);
                }
                samples.len().is_multiple_of(channels).then_some(()).ok_or(AudioPushError::Unaligned)
            },
            |buf| buf.push_i16(samples),
        )
    }

    /// Pushes interleaved `f32` samples without blocking. Returns the number of frames accepted.
    pub fn push_f32(&self, samples: &[f32]) -> Result<usize, AudioPushError> {
        let format = self.shared.format;
        let channels = usize::from(self.shared.channels());
        self.shared.push_with(
            || {
                if format != SampleFormat::F32 {
                    return Err(AudioPushError::FormatMismatch);
                }
                samples.len().is_multiple_of(channels).then_some(()).ok_or(AudioPushError::Unaligned)
            },
            |buf| buf.push_f32(samples),
        )
    }

    /// Starts or resumes playback without blocking.
    pub fn play(&self) {
        self.shared.sync_inline();
        let now = (self.shared.clock)();
        let rate = self.shared.sample_rate();
        let outcome = {
            let mut g = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
            apply_event(&mut g, rate, Event::Play { now })
        };
        self.shared.finish_outcome(outcome);
        self.shared.sync_inline();
    }

    /// Pauses playback without dropping queued audio: flushes the device immediately and rewinds
    /// unheard device-buffered frames (or rolls the pull callback cursor back to the heard frame).
    pub fn pause(&self) {
        self.shared.sync_inline();
        let now = (self.shared.clock)();
        let rate = self.shared.sample_rate();
        let outcome = {
            let mut g = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
            apply_event(&mut g, rate, Event::Pause { now })
        };
        self.shared.finish_outcome(outcome);
        self.shared.sync_inline();
    }

    /// Discards all queued and device-buffered audio and resets the playback clock (and pull
    /// render frame index) to zero.
    pub fn flush(&self) {
        self.shared.sync_inline();
        let now = (self.shared.clock)();
        let rate = self.shared.sample_rate();
        let outcome = {
            let mut g = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
            g.flush_seq = g.flush_seq.wrapping_add(1);
            apply_event(&mut g, rate, Event::Flush { now })
        };
        self.shared.finish_outcome(outcome);
        self.shared.sync_inline();
    }

    /// Signals end of stream and drains all queued / device-buffered audio without blocking.
    /// In pull mode, stops invoking the render callback and drains already-accepted OS frames.
    pub fn finish(&self) {
        self.shared.sync_inline();
        let now = (self.shared.clock)();
        let rate = self.shared.sample_rate();
        let outcome = {
            let mut g = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let has_buffered = !self.shared.is_pull_mode() && !g.buffer.is_empty();
            apply_event(&mut g, rate, Event::Finish { now, has_buffered })
        };
        self.shared.finish_outcome(outcome);
        self.shared.sync_inline();
    }

    /// Sets the post-buffer linear gain in `0.0..=1.0`. Non-finite values are ignored.
    pub fn set_volume(&self, volume: f32) {
        if !volume.is_finite() {
            return;
        }
        let mut g = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        g.volume = volume.clamp(0.0, 1.0);
    }

    /// Current linear volume gain in `0.0..=1.0`.
    pub fn volume(&self) -> f32 {
        self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner).volume
    }

    /// Mutes or unmutes playback after buffering/rendering without dropping queued audio.
    pub fn set_muted(&self, muted: bool) {
        let mut g = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        g.muted = muted;
    }

    /// Whether playback is currently muted.
    pub fn muted(&self) -> bool {
        self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner).muted
    }

    /// Current lifecycle state of this output.
    pub fn state(&self) -> AudioOutputState {
        self.shared.sync_inline();
        self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner).phase.public_state()
    }

    /// Whether audio is currently playing or draining out to the device.
    pub fn is_playing(&self) -> bool {
        self.shared.sync_inline();
        self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner).phase.is_playing()
    }

    /// Monotonic playback position snapshot (heard frames, accepted frames, heard duration,
    /// queued frames, and device latency).
    pub fn position(&self) -> AudioPosition {
        self.shared.sync_inline();
        let now = (self.shared.clock)();
        let rate = self.shared.sample_rate();
        let mut g = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        drop(step(&mut g.phase, rate, Event::Observe { now }));
        let queued = g.buffer.queued_frames() as u64;
        g.phase.position(now, rate, queued)
    }

    /// Monotonic count of frames heard at the speakers since open or the last [`flush`](Self::flush).
    pub fn heard_frames(&self) -> u64 {
        self.position().heard_frames()
    }

    /// Cumulative frames confirmed accepted by the OS output device since open or the last
    /// [`flush`](Self::flush).
    pub fn accepted_frames(&self) -> u64 {
        self.position().accepted_frames()
    }

    /// Monotonic playback duration corresponding to [`heard_frames`](Self::heard_frames).
    pub fn heard_duration(&self) -> Duration {
        self.position().duration()
    }

    /// Installs a waker called once per discrete [`AudioEvent`] transition. If unread events are
    /// already queued, the waker is notified once immediately.
    pub fn set_waker(&self, waker: rune_core::Waker) {
        self.shared.waker.set(waker);
        let generation = {
            let g = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
            (!g.events.is_empty()).then_some(g.event_generation)
        };
        if let Some(gen_id) = generation {
            self.shared.waker.tell(gen_id);
        }
    }

    /// Drains and returns all queued discrete [`AudioEvent`] notifications in order.
    pub fn take_events(&self) -> Vec<AudioEvent> {
        self.shared.sync_inline();
        let mut g = self.shared.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if g.events.is_empty() {
            return Vec::new();
        }
        g.events.drain(..).collect()
    }
}

#[cfg(test)]
mod buffer_tests;
#[cfg(test)]
mod coreaudio_tests;
#[cfg(test)]
mod machine_tests;
#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wasapi_tests;