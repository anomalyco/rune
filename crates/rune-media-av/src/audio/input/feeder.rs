use crate::audio::timestamp::CaptureTiming;
use rune_core::time::Instant;
use std::sync::Weak;
use std::time::Duration;

use super::SharedInput;

/// Synthetic sample producer paired with an [`AudioInputStream`](super::AudioInputStream) created by
/// [`AudioInputStream::open_synthetic`](super::AudioInputStream::open_synthetic).
#[derive(Clone, Debug)]
pub struct AudioInputFeeder {
    pub(super) shared: Weak<SharedInput>,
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

    /// Pushes interleaved `f32` PCM samples with an explicit monotonic `capture_time` for the
    /// first frame (delivered to [`AudioInputInfo::capture_time`](super::AudioInputInfo::capture_time)).
    /// Returns the number of aligned samples accepted (0 if the stream was stopped or dropped).
    pub fn push_samples_at(&self, samples: &[f32], capture_time: Option<Instant>) -> usize {
        self.push_samples_with_timing(samples, capture_time, None, false)
    }

    /// Pushes interleaved `f32` PCM samples with explicit timing metadata delivered verbatim to
    /// [`AudioInputInfo`](super::AudioInputInfo) (`capture_time` is not shifted by
    /// `hardware_latency`). Returns the number of aligned samples accepted (0 if the stream was
    /// stopped or dropped).
    pub fn push_samples_with_timing(
        &self,
        samples: &[f32],
        capture_time: Option<Instant>,
        hardware_latency: Option<Duration>,
        discontinuity: bool,
    ) -> usize {
        let Some(shared) = self.shared.upgrade() else {
            return 0;
        };
        shared.push_captured_with_timing(
            samples,
            CaptureTiming { capture_time, hardware_latency, discontinuity },
        )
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
