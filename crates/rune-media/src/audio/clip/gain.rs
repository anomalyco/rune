//! Zero-allocation, stream-frame-indexed linear gain ramping for
//! [`AudioClipPlayer`](super::AudioClipPlayer).

use std::time::Duration;

/// Default linear de-click ramp duration applied to live
/// [`AudioClipPlayer::set_volume`](super::AudioClipPlayer::set_volume) and
/// [`AudioClipPlayer::set_muted`](super::AudioClipPlayer::set_muted) transitions while playing.
pub(super) const DEFAULT_DECLICK_RAMP: Duration = Duration::from_millis(5);

/// Deterministic per-sample linear gain envelope indexed by monotonic output stream frame.
///
/// Because gain is a pure function of the output stream frame `f`, partial OS writes, recoverable
/// underrun retries, and `pause()` rollbacks to `heard_frames()` replay the exact same ramp with
/// zero drift and zero heap allocations.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct GainEnvelope {
    volume: f32,
    muted: bool,
    from_gain: f32,
    to_gain: f32,
    start_frame: u64,
    ramp_frames: u64,
}

impl GainEnvelope {
    /// Creates a settled gain envelope at the initial `(volume, muted)` state.
    pub(super) fn new(volume: f32, muted: bool) -> Self {
        let volume = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 1.0 };
        let gain = if muted { 0.0 } else { volume };
        Self {
            volume,
            muted,
            from_gain: gain,
            to_gain: gain,
            start_frame: 0,
            ramp_frames: 0,
        }
    }

    pub(super) fn volume(&self) -> f32 {
        self.volume
    }

    pub(super) fn muted(&self) -> bool {
        self.muted
    }

    fn effective_target(&self) -> f32 {
        if self.muted { 0.0 } else { self.volume }
    }

    /// Snaps the envelope immediately to its effective target gain (used when flushing / resetting
    /// the output stream frame index back to `0`).
    pub(super) fn snap_to_target(&mut self) {
        let target = self.effective_target();
        self.from_gain = target;
        self.to_gain = target;
        self.start_frame = 0;
        self.ramp_frames = 0;
    }

    /// Updates linear volume gain in `0.0..=1.0`, ignoring non-finite values.
    ///
    /// When `immediate` is `true` or `duration` is zero, snaps to the new gain immediately.
    /// While muted, records the new volume for the next unmute without disturbing any active mute
    /// fade.
    pub(super) fn set_volume(
        &mut self,
        volume: f32,
        anchor: u64,
        duration: Duration,
        sample_rate: u32,
        immediate: bool,
    ) {
        if !volume.is_finite() {
            return;
        }
        self.volume = volume.clamp(0.0, 1.0);
        if self.muted {
            return;
        }
        self.retarget(self.volume, anchor, duration, sample_rate, immediate);
    }

    /// Updates mute state, ramping linearly to `0.0` or `self.volume` unless `immediate` is `true`
    /// or `duration` is zero.
    pub(super) fn set_muted(
        &mut self,
        muted: bool,
        anchor: u64,
        duration: Duration,
        sample_rate: u32,
        immediate: bool,
    ) {
        if self.muted == muted {
            return;
        }
        self.muted = muted;
        let target = self.effective_target();
        self.retarget(target, anchor, duration, sample_rate, immediate);
    }

    fn retarget(
        &mut self,
        target: f32,
        anchor: u64,
        duration: Duration,
        sample_rate: u32,
        immediate: bool,
    ) {
        let ramp_frames = if immediate {
            0
        } else {
            duration_to_frames(duration, sample_rate)
        };
        if ramp_frames == 0 {
            self.from_gain = target;
            self.to_gain = target;
            self.start_frame = 0;
            self.ramp_frames = 0;
            return;
        }
        let current = self.gain_before(anchor);
        if current == target {
            self.from_gain = target;
            self.to_gain = target;
            self.start_frame = 0;
            self.ramp_frames = 0;
            return;
        }
        self.from_gain = current;
        self.to_gain = target;
        self.start_frame = anchor;
        self.ramp_frames = ramp_frames;
    }

    fn gain_before(&self, anchor: u64) -> f32 {
        if self.ramp_frames == 0 || self.from_gain == self.to_gain {
            return self.to_gain;
        }
        if anchor <= self.start_frame {
            self.from_gain
        } else {
            self.gain_at(anchor - 1)
        }
    }

    /// Evaluates the linear gain multiplier at monotonic output stream frame `stream_frame`.
    pub(super) fn gain_at(&self, stream_frame: u64) -> f32 {
        if self.ramp_frames == 0 || self.from_gain == self.to_gain {
            return self.to_gain;
        }
        if stream_frame < self.start_frame {
            return self.from_gain;
        }
        let step = (stream_frame - self.start_frame).saturating_add(1);
        if step >= self.ramp_frames {
            return self.to_gain;
        }
        let t = (step as f64) / (self.ramp_frames as f64);
        let from = f64::from(self.from_gain);
        let to = f64::from(self.to_gain);
        (from + (to - from) * t) as f32
    }

    /// Applies the gain envelope in place to `frames` interleaved output frames starting at
    /// `stream_start`. Skips scaling at unity (`1.0`) and bulk-zeroes at silence (`0.0`).
    pub(super) fn apply_frames(
        &self,
        dst: &mut [f32],
        stream_start: u64,
        frames: usize,
        channels: usize,
    ) {
        if frames == 0 || channels == 0 {
            return;
        }
        let sample_count = frames * channels;
        let slice = &mut dst[..sample_count];

        let ramp_end = self.start_frame.saturating_add(self.ramp_frames);
        let stream_end = stream_start.saturating_add(frames as u64);
        let constant_gain = if self.ramp_frames == 0 || self.from_gain == self.to_gain {
            Some(self.to_gain)
        } else if stream_end <= self.start_frame {
            Some(self.from_gain)
        } else if stream_start >= ramp_end {
            Some(self.to_gain)
        } else {
            None
        };

        if let Some(gain) = constant_gain {
            if gain == 1.0 {
                return;
            }
            if gain == 0.0 {
                slice.fill(0.0);
                return;
            }
            for s in slice {
                *s *= gain;
            }
            return;
        }

        for i in 0..frames {
            let gain = self.gain_at(stream_start.saturating_add(i as u64));
            let off = i * channels;
            if gain == 0.0 {
                slice[off..off + channels].fill(0.0);
            } else if gain != 1.0 {
                for s in &mut slice[off..off + channels] {
                    *s *= gain;
                }
            }
        }
    }
}

fn duration_to_frames(duration: Duration, sample_rate: u32) -> u64 {
    if duration.is_zero() || sample_rate == 0 {
        return 0;
    }
    let frames =
        duration.as_nanos().saturating_mul(u128::from(sample_rate)) / 1_000_000_000;
    frames.clamp(1, u128::from(u64::MAX)) as u64
}
