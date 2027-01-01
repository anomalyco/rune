//! Sample-level raised-cosine fade-out tail for click-free pause and mute/stop on Windows WASAPI.
//!
//! Because Windows' shared-mode audio engine mixes in ~10 ms periods, stepping
//! `IAudioStreamVolume` faster than one period collapses into a single jump to zero. Rendering the
//! fade-out directly into PCM samples after the last written frame — continuing the queued audio
//! waveform while ramping `Playout`'s gain to `0.0` — produces a smooth, engine-period-independent
//! ramp matching the resume fade-in, without mutating `Feed`'s gain, cursor, or retained chunks.

use super::{Feed, Playout, is_audible_rate, is_unity_rate, ramp_frames};
use std::time::Duration;

/// Trailing silence appended after the raised-cosine fade-out ramp so WASAPI's shared-mode engine
/// and `AUTOCONVERTPCM` resampler flush cleanly to zero before `IAudioClient::Stop()`. Kept at
/// least as long as [`super::RAMP_DURATION`] so a mid-ramp EOF decay also finishes at exact zero.
pub(in super::super) const FADE_OUT_SILENCE_PAD: Duration = Duration::from_millis(10);

/// Total frames in a pause/stop fade-out tail at `rate` Hz: one [`ramp_frames`] raised-cosine ramp
/// followed by at least `max(ramp_frames, FADE_OUT_SILENCE_PAD)` frames of trailing silence.
pub(in super::super) fn fade_out_tail_frames(rate: f64) -> usize {
    let ramp = ramp_frames(rate);
    if !rate.is_finite() || rate <= 0.0 {
        return ramp.saturating_mul(2);
    }
    let pad = (rate * FADE_OUT_SILENCE_PAD.as_secs_f64()).round().max(1.0) as usize;
    ramp.saturating_add(pad.max(ramp))
}

impl Playout {
    /// Returns `true` when the last rendered output is already settled at exact silence, with no
    /// active gain ramp or discontinuity/underrun decay remaining.
    ///
    /// A zero-crossing sample during active non-zero-gain playback still returns `false` so
    /// pausing continues to ramp the waveform smoothly instead of cutting its slope abruptly.
    pub(in super::super) fn is_silent(&self) -> bool {
        self.xfade_pos >= self.xfade_len
            && self.last_frame.iter().all(|&s| s == 0.0)
            && (self.in_silence || (self.ramp.current() == 0.0 && !self.ramp.is_active()))
    }
}

impl Feed {
    /// Renders a smooth raised-cosine fade-out tail into `out` starting from `cursor` at playback
    /// multiplier `speed`, without modifying `self.gain`, `self.cursor`, or retained `self.chunks`.
    ///
    /// The first [`ramp_frames`] frames continue queued PCM while ramping `playout`'s gain to
    /// `0.0` (falling back to decaying `playout`'s last frame when `cursor` is `None`, `speed` is
    /// inaudible, or the queue ends mid-ramp). Any remaining frames in `out` finish any active
    /// decay and pad with exact `0.0` silence.
    pub(in super::super) fn fill_fade_out(
        &self,
        playout: &mut Playout,
        out: &mut [f32],
        channels: usize,
        rate: f64,
        cursor: Option<f64>,
        speed: f64,
    ) {
        if channels == 0 || !rate.is_finite() || rate <= 0.0 {
            out.fill(0.0);
            return;
        }
        let frames = out.len() / channels;
        if frames == 0 {
            return;
        }
        if playout.in_silence {
            playout.write_silence(&mut out[..frames * channels]);
            return;
        }
        let ramp = playout.ramp_len.min(frames);
        if let Some(cursor) = cursor.filter(|c| c.is_finite())
            && is_audible_rate(speed)
        {
            let unity = is_unity_rate(speed);
            let speed = if unity { 1.0 } else { speed };
            if unity && playout.is_stretched() {
                playout.reset_stretch();
                playout.arm_discontinuity();
            }
            let head = &mut out[..ramp * channels];
            if unity {
                let _ = self.fill_unity(playout, head, channels, rate, cursor, ramp, 0.0);
            } else {
                let _ =
                    self.fill_stretched(playout, head, channels, rate, cursor, ramp, speed, 0.0);
            }
        } else {
            playout.reset_stretch();
            playout.write_silence(&mut out[..ramp * channels]);
        }
        if ramp < frames {
            playout.write_silence(&mut out[ramp * channels..frames * channels]);
        }
    }
}

#[cfg(test)]
#[path = "fade_tests.rs"]
mod tests;
