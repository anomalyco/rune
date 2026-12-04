//! Audio input device enumeration and live PCM microphone capture.
//!
//! Provides:
//! - [`list_audio_input_devices`] and [`AudioInputDevice`] for discovering system microphones.
//! - [`AudioInputStream`] and [`AudioInputConfig`] for receiving live interleaved `f32` PCM
//!   samples via a bounded drop-oldest ring buffer ([`AudioInputStream::try_read_samples`]), an
//!   optional real-time callback ([`AudioInputConfig::on_samples`]), and lock-free peak/RMS level
//!   meters ([`AudioInputStream::rms_level`], [`AudioInputStream::peak_level`],
//!   [`AudioInputStream::level`]).
//! - [`AudioInputStream::open_silent`] and [`AudioInputStream::open_synthetic`] for deterministic
//!   headless and CI testing without microphone hardware.

mod devices;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", test))]
mod linux_sources;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
mod ring;
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod unsupported;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
use unsupported as platform;
#[cfg(target_os = "windows")]
use windows as platform;

use super::{MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE};
use crate::recorder::{Level, Meter};
use crate::video::WakerSlot;
use rune_core::sync::lock_unpoisoned;
pub use devices::{AudioInputDevice, list_audio_input_devices};
#[cfg(test)]
use devices::normalize_input_devices;
use devices::clean_device_string;
use ring::{DEFAULT_INPUT_BUFFER_SAMPLES, MAX_INPUT_BUFFER_SAMPLES, SampleRing, chunk_rms_peak};
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// Default capture sample rate (48 kHz).
pub(crate) const DEFAULT_INPUT_SAMPLE_RATE: u32 = 48_000;
/// Default capture channel count (mono).
pub(crate) const DEFAULT_INPUT_CHANNELS: u16 = 1;

/// Callback invoked whenever a chunk of live interleaved `f32` PCM samples arrives on an
/// [`AudioInputStream`].
pub type AudioInputCallback = Arc<dyn Fn(&[f32]) + Send + Sync>;

/// Error returned when opening an [`AudioInputStream`] fails.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioInputError {
    /// Sample rate, channel count, or buffer capacity is outside the supported range.
    InvalidConfig(String),
    /// The requested input device ID was not found or is not an active capture device.
    DeviceNotFound(String),
    /// Microphone access was denied or restricted by the operating system.
    PermissionDenied(String),
    /// No native live audio capture backend is available on this platform yet.
    Unsupported,
    /// Opening or starting the platform audio input device failed.
    OpenFailed(String),
}

impl fmt::Display for AudioInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid audio input config: {msg}"),
            Self::DeviceNotFound(msg) => write!(f, "audio input device not found: {msg}"),
            Self::PermissionDenied(msg) => write!(f, "microphone permission denied: {msg}"),
            Self::Unsupported => write!(f, "live audio input isn't supported on this platform yet"),
            Self::OpenFailed(msg) => write!(f, "couldn't open audio input: {msg}"),
        }
    }
}

impl std::error::Error for AudioInputError {}

/// Lifecycle state of an [`AudioInputStream`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioInputState {
    /// Actively capturing live PCM samples.
    Running,
    /// Cleanly stopped via [`AudioInputStream::stop`].
    Stopped,
    /// The input device disconnected or failed unrecoverably.
    DeviceLost(String),
}

#[derive(Clone, Copy, Debug)]
enum BufferSizing {
    Samples(usize),
    Duration(Duration),
}

impl BufferSizing {
    fn resolve(self, sample_rate: u32, channels: u16) -> usize {
        match self {
            Self::Samples(samples) => samples.min(MAX_INPUT_BUFFER_SAMPLES),
            Self::Duration(duration) => {
                let frames = duration
                    .as_nanos()
                    .saturating_mul(u128::from(sample_rate.max(1)))
                    / 1_000_000_000;
                frames
                    .saturating_mul(u128::from(channels.max(1)))
                    .clamp(1, MAX_INPUT_BUFFER_SAMPLES as u128) as usize
            }
        }
    }
}

/// Configuration builder for opening an [`AudioInputStream`].
///
/// Defaults to 48 kHz mono with a 24 000-sample (~0.5 s) bounded drop-oldest ring buffer on the
/// system default input device.
#[derive(Clone)]
pub struct AudioInputConfig {
    device_id: Option<String>,
    sample_rate: u32,
    channels: u16,
    buffer_sizing: BufferSizing,
    callback: Option<AudioInputCallback>,
    waker: Option<rune_core::Waker>,
}

impl Default for AudioInputConfig {
    fn default() -> Self {
        Self::new(DEFAULT_INPUT_SAMPLE_RATE, DEFAULT_INPUT_CHANNELS)
    }
}

impl fmt::Debug for AudioInputConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let resolved_samples = self.buffer_sizing.resolve(self.sample_rate, self.channels);
        f.debug_struct("AudioInputConfig")
            .field("device_id", &self.device_id)
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field("buffer_capacity_samples", &resolved_samples)
            .field("callback", &self.callback.is_some())
            .field("waker", &self.waker.is_some())
            .finish()
    }
}

impl AudioInputConfig {
    /// Creates a config with `sample_rate` (`8_000..=192_000` Hz) and interleaved `channels`
    /// (`1..=8`).
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            device_id: None,
            sample_rate,
            channels,
            buffer_sizing: BufferSizing::Samples(DEFAULT_INPUT_BUFFER_SAMPLES),
            callback: None,
            waker: None,
        }
    }

    /// Selects a specific input device by [`AudioInputDevice::id`]. Empty or whitespace-only IDs
    /// fall back to the system default input.
    pub fn device_id(mut self, id: impl Into<String>) -> Self {
        let cleaned = clean_device_string(&id.into());
        self.device_id = (!cleaned.is_empty()).then_some(cleaned);
        self
    }

    /// Sets the target capture sample rate in Hz (`8_000..=192_000`).
    pub fn sample_rate(mut self, hz: u32) -> Self {
        self.sample_rate = hz;
        self
    }

    /// Sets the target interleaved channel count (`1..=8`).
    pub fn channels(mut self, channels: u16) -> Self {
        self.channels = channels;
        self
    }

    /// Sets the bounded ring-buffer capacity in `f32` samples (clamped to `channels..=1_048_576`,
    /// rounded to whole frames).
    pub fn buffer_capacity_samples(mut self, samples: usize) -> Self {
        self.buffer_sizing = BufferSizing::Samples(samples);
        self
    }

    /// Sets the bounded ring-buffer capacity by duration (resolved against the final
    /// `sample_rate` and `channels`, clamped to `1..=1_048_576` samples).
    pub fn buffer_duration(mut self, duration: Duration) -> Self {
        self.buffer_sizing = BufferSizing::Duration(duration);
        self
    }

    /// Installs a real-time callback invoked with each captured chunk of interleaved `f32`
    /// samples. Called outside internal ring locks so reading levels or calling `stop` inside
    /// the callback will not deadlock.
    pub fn on_samples(mut self, callback: impl Fn(&[f32]) + Send + Sync + 'static) -> Self {
        self.callback = Some(Arc::new(callback));
        self
    }

    /// Installs a waker notified when captured samples arrive or the stream state changes.
    pub fn waker(mut self, waker: rune_core::Waker) -> Self {
        self.waker = Some(waker);
        self
    }

    pub(crate) fn validate(self) -> Result<ValidatedInputConfig, AudioInputError> {
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&self.sample_rate) {
            return Err(AudioInputError::InvalidConfig(format!(
                "sample rate {} Hz outside {MIN_SAMPLE_RATE}..={MAX_SAMPLE_RATE}",
                self.sample_rate
            )));
        }
        if !(MIN_CHANNELS..=MAX_CHANNELS).contains(&self.channels) {
            return Err(AudioInputError::InvalidConfig(format!(
                "channel count {} outside {MIN_CHANNELS}..={MAX_CHANNELS}",
                self.channels
            )));
        }
        let buffer_capacity_samples = self.buffer_sizing.resolve(self.sample_rate, self.channels);
        if buffer_capacity_samples == 0 {
            return Err(AudioInputError::InvalidConfig(
                "buffer_capacity_samples must be greater than zero".to_owned(),
            ));
        }
        Ok(ValidatedInputConfig {
            device_id: self.device_id,
            sample_rate: self.sample_rate,
            channels: self.channels,
            buffer_capacity_samples,
            callback: self.callback,
            waker: self.waker,
        })
    }
}

pub(crate) struct ValidatedInputConfig {
    pub(crate) device_id: Option<String>,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
    pub(crate) buffer_capacity_samples: usize,
    pub(crate) callback: Option<AudioInputCallback>,
    pub(crate) waker: Option<rune_core::Waker>,
}

pub(crate) struct SharedInput {
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
    device_id: Mutex<Option<String>>,
    capacity_samples: usize,
    ring: Mutex<SampleRing>,
    meter: Mutex<Meter>,
    rms_bits: AtomicU32,
    peak_bits: AtomicU32,
    level_bits: AtomicU64,
    dropped: AtomicU64,
    stopped: AtomicBool,
    state: Mutex<AudioInputState>,
    callback: Mutex<Option<AudioInputCallback>>,
    waker: WakerSlot,
    wake_gen: AtomicU64,
    backend: Mutex<Option<platform::PlatformHandle>>,
}

impl SharedInput {
    fn new(config: ValidatedInputConfig) -> Arc<Self> {
        let ring = SampleRing::new(config.buffer_capacity_samples, config.channels);
        let capacity_samples = ring.capacity();
        let waker = WakerSlot::default();
        if let Some(w) = config.waker {
            waker.set(w);
        }
        Arc::new(Self {
            sample_rate: config.sample_rate,
            channels: config.channels,
            device_id: Mutex::new(config.device_id),
            capacity_samples,
            ring: Mutex::new(ring),
            meter: Mutex::new(Meter::default()),
            rms_bits: AtomicU32::new(0.0f32.to_bits()),
            peak_bits: AtomicU32::new(0.0f32.to_bits()),
            level_bits: AtomicU64::new(pack_level(Level::SILENT)),
            dropped: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            state: Mutex::new(AudioInputState::Running),
            callback: Mutex::new(config.callback),
            waker,
            wake_gen: AtomicU64::new(0),
            backend: Mutex::new(None),
        })
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    #[cfg_attr(not(any(target_os = "windows", target_os = "macos", target_os = "linux")), allow(dead_code))]
    pub(crate) fn set_resolved_device_id(&self, id: Option<String>) {
        if id.is_some() {
            *lock_unpoisoned(&self.device_id) = id;
        }
    }

    /// Pushes live interleaved `f32` samples from a capture backend or synthetic source into the
    /// bounded ring buffer, updates lock-free RMS/peak/smoothed meters, invokes any installed
    /// callback outside internal locks, and notifies the waker.
    ///
    /// Returns the number of aligned samples accepted (0 if the stream is already stopped).
    pub(crate) fn push_captured(&self, samples: &[f32]) -> usize {
        if self.is_stopped() {
            return 0;
        }
        let channels = usize::from(self.channels);
        let aligned_len = samples.len() - (samples.len() % channels);
        if aligned_len == 0 {
            return 0;
        }
        let aligned = &samples[..aligned_len];

        let (rms, peak) = chunk_rms_peak(aligned);
        self.rms_bits.store(rms.to_bits(), Ordering::Release);
        self.peak_bits.store(peak.to_bits(), Ordering::Release);

        let level = {
            let mut meter = lock_unpoisoned(&self.meter);
            let effective_rate = self.sample_rate.saturating_mul(u32::from(self.channels)).max(1);
            meter.push_samples(aligned.iter().copied(), effective_rate);
            meter.level()
        };
        self.level_bits.store(pack_level(level), Ordering::Release);

        let total_dropped = {
            let mut ring = lock_unpoisoned(&self.ring);
            if self.is_stopped() {
                return 0;
            }
            ring.push_drop_oldest(aligned);
            ring.dropped()
        };
        self.dropped.store(total_dropped, Ordering::Release);

        let cb = lock_unpoisoned(&self.callback).clone();
        if let Some(cb) = cb {
            catch_unwind(AssertUnwindSafe(|| cb(aligned))).ok();
        }

        let gen_id = self.wake_gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1).max(1);
        catch_unwind(AssertUnwindSafe(|| self.waker.tell(gen_id))).ok();
        aligned_len
    }

    /// Transitions an active stream into [`AudioInputState::DeviceLost`].
    pub(crate) fn mark_device_lost(&self, reason: String) {
        self.stopped.store(true, Ordering::Release);
        self.reset_levels();
        let changed = {
            let mut state = lock_unpoisoned(&self.state);
            if matches!(*state, AudioInputState::Running) {
                *state = AudioInputState::DeviceLost(reason);
                true
            } else {
                false
            }
        };
        if changed {
            let gen_id = self.wake_gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1).max(1);
            catch_unwind(AssertUnwindSafe(|| self.waker.tell(gen_id))).ok();
        }
    }

    fn reset_levels(&self) {
        self.rms_bits.store(0.0f32.to_bits(), Ordering::Release);
        self.peak_bits.store(0.0f32.to_bits(), Ordering::Release);
        self.level_bits.store(pack_level(Level::SILENT), Ordering::Release);
        *lock_unpoisoned(&self.meter) = Meter::default();
    }

    fn stop_internal(&self) {
        self.stopped.store(true, Ordering::Release);
        self.reset_levels();
        let changed = {
            let mut state = lock_unpoisoned(&self.state);
            if matches!(*state, AudioInputState::Running) {
                *state = AudioInputState::Stopped;
                true
            } else {
                false
            }
        };
        let handle = lock_unpoisoned(&self.backend).take();
        if let Some(handle) = handle {
            handle.stop();
        }
        if changed {
            let gen_id = self.wake_gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1).max(1);
            catch_unwind(AssertUnwindSafe(|| self.waker.tell(gen_id))).ok();
        }
    }
}

impl Drop for SharedInput {
    fn drop(&mut self) {
        self.stop_internal();
    }
}

/// Cloneable, thread-safe live PCM microphone input stream.
///
/// Captured samples land in a bounded drop-oldest `f32` ring buffer read via
/// [`try_read_samples`](Self::try_read_samples), and optionally fire a real-time callback
/// installed via [`AudioInputConfig::on_samples`] or [`set_callback`](Self::set_callback).
/// Live levels ([`rms_level`](Self::rms_level), [`peak_level`](Self::peak_level),
/// [`level`](Self::level)) are read lock-free and never allocate.
///
/// Dropping the last clone cleanly stops the underlying capture device and joins any capture
/// thread.
#[derive(Clone)]
pub struct AudioInputStream {
    shared: Arc<SharedInput>,
}

impl fmt::Debug for AudioInputStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioInputStream")
            .field("device_id", &self.device_id())
            .field("sample_rate", &self.shared.sample_rate)
            .field("channels", &self.shared.channels)
            .field("capacity_samples", &self.shared.capacity_samples)
            .field("state", &self.state())
            .finish()
    }
}

impl AudioInputStream {
    /// Opens a live OS audio capture stream for `config`.
    ///
    /// Returns [`AudioInputError::Unsupported`] on platforms without a native capture backend;
    /// use [`open_silent`](Self::open_silent) or [`open_synthetic`](Self::open_synthetic) for
    /// deterministic headless/test runs.
    pub fn open(config: AudioInputConfig) -> Result<Self, AudioInputError> {
        let validated = config.validate()?;
        let device_id = validated.device_id.clone();
        let sample_rate = validated.sample_rate;
        let channels = validated.channels;
        let shared = SharedInput::new(validated);
        let handle = platform::open_stream(&shared, device_id.as_deref(), sample_rate, channels)?;
        *lock_unpoisoned(&shared.backend) = Some(handle);
        if shared.is_stopped()
            && let Some(handle) = lock_unpoisoned(&shared.backend).take()
        {
            handle.stop();
        }
        Ok(Self { shared })
    }

    /// Opens a silent virtual input stream that works on every platform (including `wasm32`)
    /// without touching OS microphone hardware.
    pub fn open_silent(config: AudioInputConfig) -> Result<Self, AudioInputError> {
        let validated = config.validate()?;
        Ok(Self { shared: SharedInput::new(validated) })
    }

    /// Opens a deterministic synthetic input stream paired with an [`AudioInputFeeder`] handle
    /// that pushes test PCM chunks and simulates device loss without OS microphone hardware.
    pub fn open_synthetic(
        config: AudioInputConfig,
    ) -> Result<(Self, AudioInputFeeder), AudioInputError> {
        let validated = config.validate()?;
        let shared = SharedInput::new(validated);
        let feeder = AudioInputFeeder { shared: Arc::downgrade(&shared) };
        Ok((Self { shared }, feeder))
    }

    /// Configured capture sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.shared.sample_rate
    }

    /// Configured interleaved channel count.
    pub fn channels(&self) -> u16 {
        self.shared.channels
    }

    /// Resolved or requested input device ID, or `None` for the unnamed default input.
    pub fn device_id(&self) -> Option<String> {
        lock_unpoisoned(&self.shared.device_id).clone()
    }

    /// Bounded ring-buffer capacity in `f32` samples.
    pub fn capacity_samples(&self) -> usize {
        self.shared.capacity_samples
    }

    /// Number of unread `f32` samples currently buffered.
    pub fn available_samples(&self) -> usize {
        lock_unpoisoned(&self.shared.ring).len()
    }

    /// Cumulative count of oldest samples dropped due to bounded ring overflow.
    pub fn dropped_samples(&self) -> u64 {
        self.shared.dropped.load(Ordering::Acquire)
    }

    /// Reads up to `dst.len()` interleaved `f32` samples (whole frames) without blocking.
    /// Returns the number of samples written to `dst`.
    pub fn try_read_samples(&self, dst: &mut [f32]) -> usize {
        if dst.is_empty() {
            return 0;
        }
        lock_unpoisoned(&self.shared.ring).try_read(dst)
    }

    /// Discards unread samples currently buffered in the ring without stopping capture.
    pub fn clear(&self) {
        lock_unpoisoned(&self.shared.ring).clear();
    }

    /// Recent linear RMS input amplitude in `0.0..=1.0` (lock-free; `0.0` when silent or stopped).
    pub fn rms_level(&self) -> f32 {
        f32::from_bits(self.shared.rms_bits.load(Ordering::Acquire))
    }

    /// Recent linear peak input amplitude in `0.0..=1.0` (lock-free; `0.0` when silent or stopped).
    pub fn peak_level(&self) -> f32 {
        f32::from_bits(self.shared.peak_bits.load(Ordering::Acquire))
    }

    /// Smoothed dBFS input [`Level`] matching [`Recorder::level`](crate::Recorder::level)
    /// (lock-free).
    pub fn level(&self) -> Level {
        unpack_level(self.shared.level_bits.load(Ordering::Acquire))
    }

    /// Current lifecycle state of this input stream.
    pub fn state(&self) -> AudioInputState {
        lock_unpoisoned(&self.shared.state).clone()
    }

    /// Whether the stream is currently running and accepting captured samples.
    pub fn is_running(&self) -> bool {
        !self.shared.is_stopped() && matches!(self.state(), AudioInputState::Running)
    }

    /// Installs or replaces the waker notified when samples arrive or state changes.
    pub fn set_waker(&self, waker: rune_core::Waker) {
        self.shared.waker.set(waker);
    }

    /// Installs, replaces, or clears (`None`) the sample arrival callback.
    pub fn set_callback(&self, callback: Option<AudioInputCallback>) {
        *lock_unpoisoned(&self.shared.callback) = callback;
    }

    /// Stops capturing cleanly and releases OS capture resources. Idempotent.
    pub fn stop(&self) {
        self.shared.stop_internal();
    }
}

/// Synthetic sample producer paired with an [`AudioInputStream`] created by
/// [`AudioInputStream::open_synthetic`].
#[derive(Clone, Debug)]
pub struct AudioInputFeeder {
    shared: Weak<SharedInput>,
}

impl AudioInputFeeder {
    /// Pushes interleaved `f32` PCM samples into the paired stream. Returns the number of
    /// aligned samples accepted (0 if the stream was stopped or dropped).
    pub fn push_samples(&self, samples: &[f32]) -> usize {
        let Some(shared) = self.shared.upgrade() else {
            return 0;
        };
        shared.push_captured(samples)
    }

    /// Generates and pushes `frames` of a deterministic sine wave across all channels.
    pub fn push_sine(&self, freq_hz: f32, amplitude: f32, frames: usize) -> usize {
        let Some(shared) = self.shared.upgrade() else {
            return 0;
        };
        if shared.is_stopped() || frames == 0 {
            return 0;
        }
        let channels = usize::from(shared.channels);
        let rate = f64::from(shared.sample_rate);
        let amp = if amplitude.is_finite() { amplitude.clamp(0.0, 1.0) } else { 0.0 };
        let freq = if freq_hz.is_finite() { f64::from(freq_hz.max(0.0)) } else { 0.0 };
        let mut buf = Vec::with_capacity(frames.saturating_mul(channels));
        for frame in 0..frames {
            let phase = 2.0 * std::f64::consts::PI * freq * (frame as f64 / rate);
            let sample = (phase.sin() as f32) * amp;
            for _ in 0..channels {
                buf.push(sample);
            }
        }
        shared.push_captured(&buf)
    }

    /// Simulates an unrecoverable device disconnect on the paired stream.
    pub fn disconnect(&self, reason: impl Into<String>) {
        if let Some(shared) = self.shared.upgrade() {
            shared.mark_device_lost(reason.into());
        }
    }

    /// Whether the paired stream is still alive and running.
    pub fn is_active(&self) -> bool {
        self.shared.upgrade().is_some_and(|s| !s.is_stopped())
    }
}

fn pack_level(level: Level) -> u64 {
    (u64::from(level.peak_db().to_bits()) << 32) | u64::from(level.rms_db().to_bits())
}

fn unpack_level(bits: u64) -> Level {
    Level::new(f32::from_bits((bits >> 32) as u32), f32::from_bits(bits as u32))
}

#[cfg(test)]
mod linux_tests;
#[cfg(test)]
mod ring_tests;
#[cfg(test)]
mod tests;
