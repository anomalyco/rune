//! Stream configuration builder ([`AudioOutputSpec`]), validated internal specs, and the platform
//! [`SinkDevice`] seam implemented by OS audio backends, `silent`, and deterministic test fakes.

use super::buffer::{DEFAULT_BUFFER_DURATION, bounded_capacity_frames};
use super::render::{AudioRenderCallback, DEFAULT_PULL_TARGET_LATENCY, clamp_target_latency};
use super::{
    AudioBackend, AudioOutputError, MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE,
    SampleFormat,
};
#[cfg(not(target_arch = "wasm32"))]
use super::worker::Inner;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Condvar, Mutex, Weak};
use std::time::Duration;

/// Configuration builder for opening an [`AudioOutput`](super::AudioOutput).
///
/// Defaults to buffered push mode (2.5 s ring, volume `1.0`, unmuted, app name `"Rune"`, stream
/// name `"Audio"`). Install a real-time render callback with [`on_render`](Self::on_render) for
/// low-latency clocked procedural audio.
#[derive(Clone)]
pub struct AudioOutputSpec {
    device_id: Option<String>,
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
            .field("device_id", &self.device_id)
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
            device_id: None,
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

    /// Selects a specific output device by [`AudioOutputDevice::id`](super::AudioOutputDevice::id).
    /// Empty or whitespace-only IDs fall back to the system default output and transparently
    /// rebind when the default changes.
    ///
    /// Opening a missing or inactive explicit device returns
    /// [`AudioOutputError::DeviceNotFound`](super::AudioOutputError::DeviceNotFound). If a pinned
    /// output disconnects while open, the stream emits
    /// [`AudioEvent::DeviceLost`](super::AudioEvent::DeviceLost) instead of silently switching to
    /// the system default.
    pub fn device_id(mut self, id: impl Into<String>) -> Self {
        let cleaned = super::input::clean_device_string(&id.into());
        self.device_id = (!cleaned.is_empty()).then_some(cleaned);
        self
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

    /// Allows [`AudioOutput::open`](super::AudioOutput::open) (and transparent default-device
    /// rebinds) to adopt the output device's native mix sample rate and channel count (clamped to
    /// supported bounds) instead of forcing OS resampling. Read the negotiated values via
    /// [`AudioOutput::sample_rate`](super::AudioOutput::sample_rate),
    /// [`AudioOutput::channels`](super::AudioOutput::channels),
    /// [`AudioRenderInfo`](super::AudioRenderInfo), and
    /// [`AudioEvent::DeviceChanged`](super::AudioEvent::DeviceChanged).
    pub fn negotiate_format(mut self, negotiate: bool) -> Self {
        self.negotiate_format = negotiate;
        self
    }

    /// Enables real-time pull / render callback mode on the stream (mirroring
    /// [`AudioInputConfig::on_samples`](super::AudioInputConfig::on_samples)).
    ///
    /// While playing, the audio worker invokes `callback` outside internal locks with a
    /// pre-allocated, pre-zeroed interleaved `f32` buffer and
    /// [`AudioRenderInfo`](super::AudioRenderInfo) timing whose `frame_index` advances only when
    /// the OS output confirms acceptance. Post-buffer volume and mute are applied automatically
    /// after `callback` returns. Calling `push_*` on a pull-mode stream returns
    /// [`AudioPushError::PullMode`](super::AudioPushError::PullMode).
    pub fn on_render(
        mut self,
        callback: impl Fn(&mut [f32], super::AudioRenderInfo) -> usize + Send + Sync + 'static,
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

    /// Returns the configured initial `(volume, muted)` pair so wrappers that own per-sample
    /// gain ramping can capture it before opening the underlying output at unity gain.
    pub(super) fn configured_gain(&self) -> (f32, bool) {
        (self.volume, self.muted)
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

    /// Installs a waker notified when discrete [`AudioEvent`](super::AudioEvent) transitions
    /// occur.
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
            device_id: self.device_id,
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

fn effective_target_latency(target_latency: Option<Duration>, pull_mode: bool) -> Option<Duration> {
    target_latency.or_else(|| pull_mode.then_some(DEFAULT_PULL_TARGET_LATENCY))
}

fn resolve_target_latency_ms(
    target_latency: Option<Duration>,
    pull_mode: bool,
    push_default_ms: u64,
) -> u64 {
    match effective_target_latency(target_latency, pull_mode) {
        Some(d) => (d.as_millis() as u64).max(1),
        None => push_default_ms,
    }
}

/// Cloneable backend-open parameters preserved across transparent default-device rebinds.
#[allow(dead_code)] // Platform backends read the subset of fields they support.
#[derive(Clone)]
pub(crate) struct ReopenSpec {
    pub(crate) device_id: Option<String>,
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
        resolve_target_latency_ms(self.target_latency, self.pull_mode, push_default_ms)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn to_backend_spec(&self) -> ValidatedSpec {
        let frame_bytes = self.format.bytes_per_sample() * usize::from(self.channels);
        ValidatedSpec {
            device_id: self.device_id.clone(),
            format: self.format,
            sample_rate: self.sample_rate,
            channels: self.channels,
            frame_bytes,
            capacity_frames: 0,
            buffer_duration: DEFAULT_BUFFER_DURATION,
            target_latency: effective_target_latency(self.target_latency, self.pull_mode),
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

/// Validated stream parameters passed to [`Shared`](super::worker::Shared) and platform
/// [`SinkDevice`] constructors.
#[allow(dead_code)] // Fields like `app_name` and `stream_name` are read by platform backends.
pub(crate) struct ValidatedSpec {
    pub(crate) device_id: Option<String>,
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
            device_id: self.device_id.clone(),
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
        resolve_target_latency_ms(self.target_latency, self.render.is_some(), push_default_ms)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn target_latency_us(&self, push_default_us: u32) -> u32 {
        match effective_target_latency(self.target_latency, self.render.is_some()) {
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

/// Lock-free / condvar wake handle installed on a [`SinkDevice`] via [`SinkDevice::set_waker`]
/// so asynchronous OS callbacks (such as iOS `AVAudioSession` interruption notifications or macOS
/// CoreAudio HAL route listeners) can wake a parked audio worker with zero idle polling.
#[derive(Clone)]
pub(crate) struct SinkWaker {
    pending: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    inner: Weak<Mutex<Inner>>,
    #[cfg(not(target_arch = "wasm32"))]
    condvar: Weak<Condvar>,
}

impl SinkWaker {
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn new(
        pending: Arc<AtomicBool>,
        inner: Weak<Mutex<Inner>>,
        condvar: Weak<Condvar>,
    ) -> Self {
        Self {
            pending,
            inner,
            condvar,
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn new(pending: Arc<AtomicBool>) -> Self {
        Self { pending }
    }

    /// Marks an asynchronous backend wake pending and notifies the parked worker condvar,
    /// fencing on the worker mutex so a wake raised concurrently with parking is never lost.
    #[allow(dead_code)] // Invoked by Apple/iOS observers and deterministic unit tests.
    pub(crate) fn wake(&self) {
        self.pending.store(true, Ordering::Release);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(condvar) = self.condvar.upgrade() {
            if let Some(inner) = self.inner.upgrade() {
                drop(crate::lock::lock(&inner));
            }
            condvar.notify_all();
        }
    }

    /// Clears and returns whether an asynchronous backend wake was pending.
    pub(crate) fn take_pending(&self) -> bool {
        self.pending.swap(false, Ordering::AcqRel)
    }

    /// Returns whether an asynchronous backend wake is pending without clearing it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn is_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }
}

/// Internal platform audio sink seam implemented by `silent`, OS backends (Linux PulseAudio/ALSA,
/// Windows WASAPI, macOS/iOS Core Audio), and deterministic test fakes.
pub(crate) trait SinkDevice: Send {
    /// Which backend drives this sink.
    fn backend(&self) -> AudioBackend;

    /// Installs a [`SinkWaker`] so asynchronous OS callbacks (such as iOS `AVAudioSession`
    /// interruptions or route changes) wake a parked worker with zero idle polling.
    fn set_waker(&mut self, _waker: SinkWaker) {}

    /// Checks whether an asynchronous backend disconnect or route change occurred after waking
    /// from an idle or parked state (paused, ended, or waiting for audio).
    fn poll_status(&mut self) -> Result<(), SinkError> {
        Ok(())
    }

    /// Returns `true` while the sink is suspended by an OS audio-session interruption (for
    /// example an incoming iOS call or another app reclaiming `AVAudioSession`).
    fn is_interrupted(&self) -> bool {
        false
    }

    /// Polls an interrupted sink once after waking. Returns `Ok(true)` while the interruption or
    /// post-interruption hold remains active (worker parks with zero idle wakeups), `Ok(false)`
    /// when the sink resumed in place, `Err(SinkError::Rebind(..))` when the sink must be
    /// reopened, or `Err(SinkError::Lost(..))` on terminal failure.
    fn poll_interrupted(&mut self) -> Result<bool, SinkError> {
        Ok(self.is_interrupted())
    }

    /// Optional pre-query of free device frames for pull mode so callbacks only run when the OS
    /// ring can accept frames. Returns `Ok(None)` when the backend paces inside
    /// [`write`](Self::write).
    fn available_frames(&mut self) -> Result<Option<usize>, SinkError> {
        Ok(None)
    }

    /// Writes interleaved post-gain PCM bytes (a whole number of frames). Returns the number of
    /// frames confirmed accepted by the OS device.
    fn write(&mut self, pcm: &[u8]) -> Result<usize, SinkError>;

    /// Flushes any sub-buffer PCM frames staged inside the sink into the OS device so short clips
    /// and trailing stream tails start and drain cleanly.
    fn flush_pending(&mut self) -> Result<(), SinkError> {
        Ok(())
    }

    /// Frames already accepted by [`write`](Self::write) that have not yet reached the speakers.
    fn latency_frames(&mut self) -> Result<u64, SinkError>;

    /// Monotonic presentation timestamp for the first frame of the next [`write`](Self::write),
    /// together with any downstream hardware latency included in it.
    ///
    /// Backends without a shared-clock hardware timestamp (or before playback has started) return
    /// `presentation_time: None`.
    fn next_presentation_timing(&mut self) -> super::timestamp::OutputTiming {
        super::timestamp::OutputTiming::default()
    }

    /// Discards all buffered unheard audio inside the device immediately.
    fn flush(&mut self) -> Result<(), SinkError>;

    /// Notifies the sink that the caller explicitly called
    /// [`AudioOutput::play`](super::AudioOutput::play), allowing backends held after an OS audio
    /// interruption (such as iOS `AVAudioSession` ending without `ShouldResume`) to clear their
    /// hold and rebind cleanly.
    fn resume(&mut self) -> Result<(), SinkError> {
        Ok(())
    }

    /// Optional sleep duration when the sink does not pace writes by blocking on its own.
    fn pace(&self) -> Duration {
        Duration::ZERO
    }
}
