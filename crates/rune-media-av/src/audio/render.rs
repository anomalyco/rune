//! Real-time pull / render callback types and zero-allocation PCM encoding for
//! [`AudioOutput`](super::AudioOutput).

use super::SampleFormat;
use super::machine::frames_to_duration;
use super::timestamp::OutputTiming;
use rune_core::time::Instant;
use std::sync::Arc;
use std::time::Duration;

/// Minimum configurable device target latency (2 ms).
pub(crate) const MIN_TARGET_LATENCY: Duration = Duration::from_millis(2);
/// Maximum configurable device target latency (200 ms).
pub(crate) const MAX_TARGET_LATENCY: Duration = Duration::from_millis(200);
/// Default device target latency in pull / render callback mode (10 ms).
pub(crate) const DEFAULT_PULL_TARGET_LATENCY: Duration = Duration::from_millis(10);
/// Minimum pull-mode write quantum in frames.
const MIN_PULL_QUANTUM_FRAMES: usize = 32;
/// Maximum pull-mode write quantum in frames.
const MAX_PULL_QUANTUM_FRAMES: usize = 2_048;

/// Timing and format context passed to an [`AudioRenderCallback`] for each output quantum.
///
/// Use [`frame_index`](Self::frame_index) (or [`timestamp`](Self::timestamp)) to drive a clocked
/// synthesizer: it advances **only** by frames confirmed accepted by the OS output buffer, so
/// rejected or partial writes replay the uncommitted frames and device handoffs / pauses roll back
/// cleanly to the heard frame count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioRenderInfo {
    pub(crate) frame_index: u64,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
    pub(crate) latency_frames: u64,
    pub(crate) last_accepted_frames: usize,
    pub(crate) discontinuity: bool,
    pub(crate) presentation_time: Option<Instant>,
    pub(crate) hardware_latency: Option<Duration>,
}

impl AudioRenderInfo {
    /// Stream frame index of the first frame in this render buffer. Starts at `0` on open or after
    /// [`AudioOutput::flush`](super::AudioOutput::flush), advances only when the OS output accepts
    /// frames, and rolls back to the heard frame count on pause or default output device handoff.
    pub fn frame_index(&self) -> u64 {
        self.frame_index
    }

    /// Stream timestamp corresponding to [`frame_index`](Self::frame_index) at
    /// [`sample_rate`](Self::sample_rate).
    pub fn timestamp(&self) -> Duration {
        frames_to_duration(self.frame_index, self.sample_rate)
    }

    /// Negotiated output sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Negotiated interleaved channel count (`1..=8`).
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Estimated number of frames already buffered inside the OS output device ahead of this
    /// quantum.
    pub fn latency_frames(&self) -> u64 {
        self.latency_frames
    }

    /// Estimated duration of audio already buffered inside the OS output device ahead of this
    /// quantum.
    pub fn latency(&self) -> Duration {
        frames_to_duration(self.latency_frames, self.sample_rate)
    }

    /// Frames from the immediately preceding render invocation that the OS output confirmed it
    /// accepted (`0` on the first quantum, after [`AudioOutput::flush`](super::AudioOutput::flush),
    /// after pause/handoff rollback, or when the previous write returned `0` / underran).
    pub fn last_accepted_frames(&self) -> usize {
        self.last_accepted_frames
    }

    /// Whether a recoverable underrun, pause/resume, or default output device handoff occurred
    /// since the last confirmed render quantum so synthesizers can smooth envelopes or reset state.
    pub fn discontinuity(&self) -> bool {
        self.discontinuity
    }

    /// Estimated monotonic instant when the first frame of this render quantum will be heard at
    /// the device output, on the same clock as
    /// [`AudioInputInfo::capture_time`](super::AudioInputInfo::capture_time).
    ///
    /// When [`hardware_latency`](Self::hardware_latency) is `Some(lat)`, `lat` has already been
    /// added to the projected stream presentation time. When device latency is unknown, the
    /// uncompensated stream presentation time is returned.
    ///
    /// # Backend timestamp availability
    ///
    /// - **macOS / iOS (CoreAudio / AudioQueue):** projected from `AudioQueueGetCurrentTime`
    ///   (`mSampleTime` and `mHostTime` on `mach_absolute_time`) once the queue has started, plus
    ///   `hardware_latency()` (macOS HAL `kAudioDevicePropertyLatency` +
    ///   `kAudioStreamPropertyLatency`, or iOS `AVAudioSession.outputLatency`). Returns `None`
    ///   before the queue starts or while interrupted.
    /// - **Windows (WASAPI):** projected from `IAudioClock::GetPosition` (`pu64Position` and
    ///   `pu64QPCPosition` in 100 ns QPC units) once started. Because `IAudioClock` reports the
    ///   endpoint position and WASAPI exposes no separate DAC latency, `hardware_latency()` is
    ///   `None`.
    /// - **Linux (PulseAudio simple API / ALSA), silent/headless, and unsupported targets:**
    ///   returns `None` (no hardware presentation timestamp is available).
    pub fn presentation_time(&self) -> Option<Instant> {
        self.presentation_time
    }

    /// Downstream device and stream output latency included in
    /// [`presentation_time`](Self::presentation_time), or `None` when the backend or device
    /// reported none.
    ///
    /// Callers can recover the uncompensated stream presentation time with
    /// `info.presentation_time().and_then(|t| t.checked_sub(lat))`.
    pub fn hardware_latency(&self) -> Option<Duration> {
        self.hardware_latency
    }

    pub(crate) fn with_timing(mut self, timing: OutputTiming) -> Self {
        self.presentation_time = timing.presentation_time;
        self.hardware_latency = timing.hardware_latency;
        self
    }
}

/// Real-time render callback invoked on the audio output worker to synthesize one interleaved
/// `f32` PCM quantum.
///
/// The slice passed to the callback is pre-allocated, pre-zeroed, and contains
/// `frames * info.channels()` interleaved `f32` samples in `[-1.0, 1.0]`. Return the number of
/// frames rendered (`0..=frames`). Post-buffer volume and mute are applied by
/// [`AudioOutput`](super::AudioOutput) after the callback returns, and non-finite samples are
/// sanitized to `0.0`.
///
/// Called outside internal stream locks so querying [`AudioOutput`](super::AudioOutput) getters
/// inside the callback will not deadlock. Avoid heap allocations and blocking I/O in the callback.
pub type AudioRenderCallback = Arc<dyn Fn(&mut [f32], AudioRenderInfo) -> usize + Send + Sync>;

/// Per-stream pull-mode timing cursor synchronized under the worker's `Inner` mutex.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RenderState {
    frame_index: u64,
    last_accepted_frames: usize,
    discontinuity: bool,
    /// Exact accepted-frame boundary recorded when a pull-mode stream enters `Draining` so a
    /// rollback across rebind or pause re-renders only the unheard tail up to `drain_end` before
    /// re-entering `Draining` — even for continuous callbacks that never signal EOF on their own.
    drain_end: Option<u64>,
}

impl RenderState {
    /// Builds the [`AudioRenderInfo`] snapshot for the next callback invocation.
    pub(crate) fn info(&self, sample_rate: u32, channels: u16, latency_frames: u64) -> AudioRenderInfo {
        AudioRenderInfo {
            frame_index: self.frame_index,
            sample_rate,
            channels,
            latency_frames,
            last_accepted_frames: self.last_accepted_frames,
            discontinuity: self.discontinuity,
            presentation_time: None,
            hardware_latency: None,
        }
    }

    /// Confirms that the OS output accepted `accepted` frames from the latest render call.
    /// When `accepted == 0`, preserves `frame_index` and any pending `discontinuity` flag.
    pub(crate) fn commit(&mut self, accepted: usize) {
        self.last_accepted_frames = accepted;
        if accepted > 0 {
            self.frame_index = self.frame_index.saturating_add(accepted as u64);
            self.discontinuity = false;
        }
    }

    /// Records a recoverable underrun before buffer acceptance: preserves `frame_index` so the
    /// failed quantum is retried, resets `last_accepted_frames`, and marks a discontinuity.
    pub(crate) fn mark_underrun(&mut self) {
        self.last_accepted_frames = 0;
        self.discontinuity = true;
    }

    /// Rolls the render cursor back to `heard` (on pause or default output device handoff),
    /// clearing `last_accepted_frames` and marking a discontinuity.
    pub(crate) fn rollback_to(&mut self, heard: u64) {
        self.frame_index = heard;
        self.last_accepted_frames = 0;
        self.discontinuity = true;
    }

    /// Records the stream-frame endpoint of a pull-mode drain if not already set.
    pub(crate) fn set_drain_end(&mut self, end: u64) {
        if self.drain_end.is_none() {
            self.drain_end = Some(end);
        }
    }

    /// Current pull-mode drain endpoint, if armed.
    pub(crate) fn drain_end(&self) -> Option<u64> {
        self.drain_end
    }

    /// Remaining frames allowed before a pull-mode drain endpoint is reached (`None` when no
    /// drain has been requested).
    pub(crate) fn remaining_before_drain(&self) -> Option<u64> {
        self.drain_end.map(|end| end.saturating_sub(self.frame_index))
    }

    /// Resets the cursor back to frame `0` after an explicit [`AudioOutput::flush`](super::AudioOutput::flush).
    pub(crate) fn reset(&mut self) {
        self.frame_index = 0;
        self.last_accepted_frames = 0;
        self.discontinuity = false;
        self.drain_end = None;
    }
}

/// Clamps an optional user-requested target latency to `MIN_TARGET_LATENCY..=MAX_TARGET_LATENCY`.
pub(crate) fn clamp_target_latency(duration: Duration) -> Duration {
    duration.clamp(MIN_TARGET_LATENCY, MAX_TARGET_LATENCY)
}

/// Computes the worker write quantum in frames for the active mode and optional target latency.
pub(crate) fn resolve_quantum_frames(
    sample_rate: u32,
    pull_mode: bool,
    target_latency: Option<Duration>,
) -> usize {
    if let Some(target) = target_latency {
        let clamped = clamp_target_latency(target);
        // Target half the OS buffer duration per quantum so two quanta fit comfortably inside the
        // ring without starving on scheduling jitter.
        let quantum_nanos = (clamped.as_nanos() / 2).max(1_000_000);
        let frames = ((quantum_nanos * u128::from(sample_rate)) / 1_000_000_000) as usize;
        return frames.clamp(MIN_PULL_QUANTUM_FRAMES, MAX_PULL_QUANTUM_FRAMES);
    }
    if pull_mode {
        let quantum_nanos = DEFAULT_PULL_TARGET_LATENCY.as_nanos() / 2;
        let frames = ((quantum_nanos * u128::from(sample_rate)) / 1_000_000_000) as usize;
        frames.clamp(MIN_PULL_QUANTUM_FRAMES, MAX_PULL_QUANTUM_FRAMES)
    } else {
        super::buffer::quantum_frames(sample_rate)
    }
}

/// Computes the short idle sleep used in pull mode when the callback returns `0` frames while
/// `Playing`, so a synthesizer armed by an external atomic cue flag wakes promptly without spinning.
pub(crate) fn pull_idle_pace(sample_rate: u32, quantum_frames: usize) -> Duration {
    frames_to_duration(quantum_frames as u64, sample_rate)
        .clamp(Duration::from_millis(2), Duration::from_millis(10))
}

/// Scales pre-gain interleaved `f32` samples by linear `volume` / `muted`, sanitizes non-finite
/// values to `0.0`, and encodes them into little-endian bytes matching `format` with zero
/// allocations.
pub(crate) fn encode_rendered_f32(
    format: SampleFormat,
    src: &[f32],
    volume: f32,
    muted: bool,
    dst: &mut [u8],
) {
    let gain = if muted || !volume.is_finite() { 0.0 } else { volume.clamp(0.0, 1.0) };
    let sample_bytes = format.bytes_per_sample();
    let count = src.len().min(dst.len() / sample_bytes);
    let byte_len = count * sample_bytes;
    if gain == 0.0 {
        dst[..byte_len].fill(0);
        return;
    }
    match format {
        SampleFormat::F32 => {
            for (&sample, chunk) in src[..count].iter().zip(dst[..byte_len].as_chunks_mut::<4>().0) {
                let scaled = if sample.is_finite() { sample * gain } else { 0.0 };
                *chunk = scaled.to_le_bytes();
            }
        }
        SampleFormat::I16 => {
            for (&sample, chunk) in src[..count].iter().zip(dst[..byte_len].as_chunks_mut::<2>().0) {
                let unit = if sample.is_finite() { (sample * gain).clamp(-1.0, 1.0) } else { 0.0 };
                let quantized = (unit * f32::from(i16::MAX))
                    .round()
                    .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
                *chunk = quantized.to_le_bytes();
            }
        }
    }
}