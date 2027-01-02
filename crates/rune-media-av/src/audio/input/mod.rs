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

mod config;
mod devices;
mod error;
mod feeder;
mod info;
#[cfg(target_os = "linux")]
pub(super) mod linux;
#[cfg(any(target_os = "linux", test))]
pub(super) mod linux_sources;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
mod ring;
#[cfg(not(any(
    target_os = "macos",
    all(target_os = "windows", feature = "windows-media"),
    target_os = "linux",
    all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio")
)))]
mod unsupported;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio"), test))]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio")), allow(dead_code))]
mod web;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
pub(super) mod windows;

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(not(any(
    target_os = "macos",
    all(target_os = "windows", feature = "windows-media"),
    target_os = "linux",
    all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio")
)))]
use unsupported as platform;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio"))]
use web as platform;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
use windows as platform;

use crate::audio::timestamp::CaptureTiming;
use crate::audio::{MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE};

use crate::lock::lock;
use crate::recorder::{Level, Meter};
use crate::video::WakerSlot;
pub use config::AudioInputConfig;
use config::ValidatedInputConfig;
pub(super) use devices::{clean_device_string, normalize_input_devices};
pub use devices::{AudioInputDevice, list_audio_input_devices, list_audio_input_devices_async};
pub use error::{AudioInputError, AudioInputState};
pub use feeder::AudioInputFeeder;
pub use info::{AudioInputInfo, AudioInputInfoCallback};
use ring::{SampleRing, chunk_rms_peak};
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Default capture sample rate (48 kHz).
pub(crate) const DEFAULT_INPUT_SAMPLE_RATE: u32 = 48_000;
/// Default capture channel count (mono).
pub(crate) const DEFAULT_INPUT_CHANNELS: u16 = 1;

/// Callback invoked whenever a chunk of live interleaved `f32` PCM samples arrives on an
/// [`AudioInputStream`].
pub type AudioInputCallback = Arc<dyn Fn(&[f32]) + Send + Sync>;

struct InputCallbacks {
    plain: Option<AudioInputCallback>,
    info: Option<AudioInputInfoCallback>,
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
    frame_index: AtomicU64,
    pending_discontinuity: AtomicBool,
    stopped: AtomicBool,
    state: Mutex<AudioInputState>,
    callbacks: Mutex<InputCallbacks>,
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
            frame_index: AtomicU64::new(0),
            pending_discontinuity: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            state: Mutex::new(AudioInputState::Running),
            callbacks: Mutex::new(InputCallbacks {
                plain: config.callback,
                info: config.info_callback,
            }),
            waker,
            wake_gen: AtomicU64::new(0),
            backend: Mutex::new(None),
        })
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    #[cfg_attr(
        not(any(
            all(target_os = "windows", feature = "windows-media"),
            target_os = "macos",
            target_os = "linux",
            all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio")
        )),
        allow(dead_code)
    )]
    pub(crate) fn set_resolved_device_id(&self, id: Option<String>) {
        if id.is_some() {
            *lock(&self.device_id) = id;
        }
    }

    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio")), allow(dead_code))]
    pub(crate) fn record_dropped(&self, samples: u64) {
        if samples == 0 {
            return;
        }
        self.pending_discontinuity.store(true, Ordering::Release);
        let total = lock(&self.ring).record_dropped(samples);
        self.dropped.store(total, Ordering::Release);
    }

    /// Pushes live interleaved `f32` samples from a capture backend or synthetic source into the
    /// bounded ring buffer, updates lock-free RMS/peak/smoothed meters, invokes any installed
    /// callback outside internal locks, and notifies the waker.
    ///
    /// Returns the number of aligned samples accepted (0 if the stream is already stopped).
    pub(crate) fn push_captured(&self, samples: &[f32]) -> usize {
        self.push_captured_with_timing(samples, CaptureTiming::default())
    }

    /// Same as [`push_captured`](Self::push_captured), attaching per-chunk [`CaptureTiming`] for
    /// any installed [`AudioInputInfoCallback`].
    pub(crate) fn push_captured_with_timing(
        &self,
        samples: &[f32],
        timing: CaptureTiming,
    ) -> usize {
        if self.is_stopped() {
            return 0;
        }
        let channels = usize::from(self.channels);
        let aligned_len = samples.len() - (samples.len() % channels);
        if aligned_len == 0 {
            if timing.discontinuity {
                self.pending_discontinuity.store(true, Ordering::Release);
            }
            return 0;
        }
        let aligned = &samples[..aligned_len];
        let frames = (aligned_len / channels) as u64;

        let (rms, peak) = chunk_rms_peak(aligned);
        self.rms_bits.store(rms.to_bits(), Ordering::Release);
        self.peak_bits.store(peak.to_bits(), Ordering::Release);

        let level = {
            let mut meter = lock(&self.meter);
            let effective_rate = self.sample_rate.saturating_mul(u32::from(self.channels)).max(1);
            meter.push_samples(aligned.iter().copied(), effective_rate);
            meter.level()
        };
        self.level_bits.store(pack_level(level), Ordering::Release);

        let (total_dropped, frame_index) = {
            let mut ring = lock(&self.ring);
            if self.is_stopped() {
                return 0;
            }
            ring.push_drop_oldest(aligned);
            let idx = self.frame_index.fetch_add(frames, Ordering::AcqRel);
            (ring.dropped(), idx)
        };
        self.dropped.store(total_dropped, Ordering::Release);
        // Bitwise `|` so a latched discontinuity is always consumed even when `timing.discontinuity`
        // is already `true`.
        let discontinuity =
            timing.discontinuity | self.pending_discontinuity.swap(false, Ordering::AcqRel);

        let (cb, info_cb) = {
            let cbs = lock(&self.callbacks);
            (cbs.plain.clone(), cbs.info.clone())
        };
        if let Some(cb) = cb {
            catch_unwind(AssertUnwindSafe(|| cb(aligned))).ok();
        }
        if let Some(info_cb) = info_cb {
            let info = AudioInputInfo {
                frame_index,
                sample_rate: self.sample_rate,
                channels: self.channels,
                capture_time: timing.capture_time,
                hardware_latency: timing.hardware_latency,
                discontinuity,
            };
            catch_unwind(AssertUnwindSafe(|| info_cb(aligned, info))).ok();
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
            let mut state = lock(&self.state);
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
        *lock(&self.meter) = Meter::default();
    }

    fn stop_internal(&self) {
        self.stopped.store(true, Ordering::Release);
        self.reset_levels();
        let changed = {
            let mut state = lock(&self.state);
            if matches!(*state, AudioInputState::Running) {
                *state = AudioInputState::Stopped;
                true
            } else {
                false
            }
        };
        let handle = lock(&self.backend).take();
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
        let loopback = validated.loopback;
        let sample_rate = validated.sample_rate;
        let channels = validated.channels;
        let shared = SharedInput::new(validated);
        let handle = platform::open_stream(&shared, device_id.as_deref(), sample_rate, channels, loopback)?;
        *lock(&shared.backend) = Some(handle);
        if shared.is_stopped()
            && let Some(handle) = lock(&shared.backend).take()
        {
            handle.stop();
        }
        Ok(Self { shared })
    }

    /// Asynchronously opens a live audio capture stream for `config`, invoking `callback` with
    /// the opened stream or a typed [`AudioInputError`].
    ///
    /// On web (`wasm32-unknown-unknown` with `web-audio`), acquires the microphone via
    /// `navigator.mediaDevices.getUserMedia`, loads an inline `AudioWorklet` processor via a
    /// `blob:` URL, and resamples/remixes captured `f32` frames to match `config`. On other
    /// platforms, delegates directly to [`open`](Self::open).
    pub fn open_async(
        config: AudioInputConfig,
        callback: impl FnOnce(Result<Self, AudioInputError>) + Send + 'static,
    ) {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio"))]
        {
            let validated = match config.validate() {
                Ok(v) => v,
                Err(err) => {
                    callback(Err(err));
                    return;
                }
            };
            if validated.loopback {
                callback(Err(AudioInputError::Unsupported));
                return;
            }
            let device_id = validated.device_id.clone();
            let sample_rate = validated.sample_rate;
            let channels = validated.channels;
            let shared = SharedInput::new(validated);
            web::open_stream_async(shared, device_id, sample_rate, channels, Box::new(callback));
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio")))]
        {
            callback(Self::open(config));
        }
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
        lock(&self.shared.device_id).clone()
    }

    /// Bounded ring-buffer capacity in `f32` samples.
    pub fn capacity_samples(&self) -> usize {
        self.shared.capacity_samples
    }

    /// Number of unread `f32` samples currently buffered.
    pub fn available_samples(&self) -> usize {
        lock(&self.shared.ring).len()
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
        lock(&self.shared.ring).try_read(dst)
    }

    /// Discards unread samples currently buffered in the ring without stopping capture.
    pub fn clear(&self) {
        lock(&self.shared.ring).clear();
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
        lock(&self.shared.state).clone()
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
        lock(&self.shared.callbacks).plain = callback;
    }

    /// Installs, replaces, or clears (`None`) the timestamped sample arrival callback receiving
    /// [`AudioInputInfo`] alongside each captured chunk.
    ///
    /// Independent of [`set_callback`](Self::set_callback); if both are installed, both run
    /// outside internal locks before the stream waker fires.
    pub fn set_info_callback(&self, callback: Option<AudioInputInfoCallback>) {
        lock(&self.shared.callbacks).info = callback;
    }

    /// Stops capturing cleanly and releases OS capture resources. Idempotent.
    pub fn stop(&self) {
        self.shared.stop_internal();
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
#[cfg(test)]
mod web_tests;
