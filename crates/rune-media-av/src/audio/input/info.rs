//! Per-chunk timing and format metadata passed to [`AudioInputInfoCallback`].

use crate::audio::machine::frames_to_duration;
use rune_core::time::Instant;
use std::sync::Arc;
use std::time::Duration;

/// Timing and format context passed to an [`AudioInputInfoCallback`] for each captured chunk.
///
/// Mirrors [`AudioRenderInfo`](crate::audio::AudioRenderInfo) so callers can align recorded input
/// against pull-mode [`AudioOutput`](crate::audio::AudioOutput) playback on the shared monotonic
/// [`Instant`] clock (`std::time::Instant` on native platforms, `performance.now()` on web).
///
/// # Backend timestamp availability
///
/// - **macOS (CoreAudio / AudioQueue):** `capture_time()` is anchored from
///   `AudioTimeStamp::mHostTime` (`mach_absolute_time`) when `kAudioTimeStampHostTimeValid` is
///   set, minus `hardware_latency()` (`kAudioDevicePropertyLatency` +
///   `kAudioStreamPropertyLatency` at the device's nominal sample rate, or `None` when unreported
///   or zero).
/// - **Windows (WASAPI):** `capture_time()` is anchored from
///   `IAudioCaptureClient::GetBuffer`'s `pu64QPCPosition` (100 ns QPC units) unless
///   `AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR` is set. Because WASAPI stamps `pu64QPCPosition` at the
///   audio endpoint and does not report a separate ADC latency, `hardware_latency()` is `None`.
/// - **Linux (PulseAudio simple API / ALSA), web (`wasm32` `AudioWorklet`), and silent streams:**
///   `capture_time()` and `hardware_latency()` are `None` because these backends do not expose
///   hardware capture timestamps.
/// - **Synthetic streams ([`AudioInputStream::open_synthetic`](super::AudioInputStream::open_synthetic)):**
///   `None` for [`AudioInputFeeder::push_samples`](super::AudioInputFeeder::push_samples) and
///   [`push_sine`](super::AudioInputFeeder::push_sine); caller-supplied via
///   [`push_samples_at`](super::AudioInputFeeder::push_samples_at) and
///   [`push_samples_with_timing`](super::AudioInputFeeder::push_samples_with_timing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioInputInfo {
    pub(crate) frame_index: u64,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
    pub(crate) capture_time: Option<Instant>,
    pub(crate) hardware_latency: Option<Duration>,
    pub(crate) discontinuity: bool,
}

impl AudioInputInfo {
    /// Running stream frame index of the first frame in this captured chunk. Starts at `0` when the
    /// stream opens and advances by the number of whole interleaved frames delivered.
    pub fn frame_index(&self) -> u64 {
        self.frame_index
    }

    /// Stream-relative timestamp corresponding to [`frame_index`](Self::frame_index) at
    /// [`sample_rate`](Self::sample_rate).
    pub fn timestamp(&self) -> Duration {
        frames_to_duration(self.frame_index, self.sample_rate)
    }

    /// Configured capture sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Configured interleaved channel count (`1..=8`).
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Monotonic instant when the first frame of this chunk reached the device input, on the same
    /// clock as [`AudioRenderInfo::presentation_time`](crate::audio::AudioRenderInfo::presentation_time).
    ///
    /// When [`hardware_latency`](Self::hardware_latency) is `Some(lat)`, `lat` has already been
    /// subtracted from the raw buffer timestamp. When device latency is unknown, the raw buffer
    /// timestamp is returned as-is. Returns `None` when no hardware/clock timestamp is available.
    pub fn capture_time(&self) -> Option<Instant> {
        self.capture_time
    }

    /// Device and stream input latency subtracted from the raw buffer timestamp to compute
    /// [`capture_time`](Self::capture_time), or `None` when the backend or device reported none.
    ///
    /// Callers can recover the uncompensated buffer timestamp with
    /// `info.capture_time().and_then(|t| t.checked_add(lat))`.
    pub fn hardware_latency(&self) -> Option<Duration> {
        self.hardware_latency
    }

    /// Whether a capture-side discontinuity or dropped-sample gap occurred since the previous
    /// delivered chunk (for example a CoreAudio sample-time gap, WASAPI
    /// `AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY`, recovered ALSA overrun, or web `AudioWorklet`
    /// drop).
    ///
    /// Does not trigger on consumer-side overflow of the
    /// [`AudioInputStream::try_read_samples`](super::AudioInputStream::try_read_samples) ring
    /// buffer, so callback-only consumers that do not drain the ring do not see false positives;
    /// inspect [`AudioInputStream::dropped_samples`](super::AudioInputStream::dropped_samples) for
    /// ring overflow.
    pub fn discontinuity(&self) -> bool {
        self.discontinuity
    }
}

/// Callback invoked whenever a chunk of live interleaved `f32` PCM samples arrives on an
/// [`AudioInputStream`](super::AudioInputStream), together with its [`AudioInputInfo`] timing
/// snapshot.
pub type AudioInputInfoCallback = Arc<dyn Fn(&[f32], AudioInputInfo) + Send + Sync>;
