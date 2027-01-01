//! Pure-Rust raised-cosine gain ramping, PCM fade-out rendering, steady-state WASAPI padding
//! targets, and bounded drain deadlines for Windows video/audio playback.

use super::{Feed, Playout, is_audible_rate, is_unity_rate, sanitize_gain};
use std::time::Duration;

/// Raised-cosine de-click ramp duration (~8 ms: 384 frames at 48 kHz).
pub(super) const RAMP_DURATION: Duration = Duration::from_millis(8);

/// Trailing zero-filled silence written after the raised-cosine fade-out ramp (~12 ms: strictly
/// longer than a standard 10 ms / 10.67 ms shared-mode WASAPI engine period) so the mixer renders
/// pure silence before `IAudioClient::Stop()`.
pub(super) const FADE_OUT_TAIL: Duration = Duration::from_millis(12);

/// Steady-state WASAPI render buffer fill target (~40 ms, matching `audio::windows`'s
/// `DEFAULT_PUSH_BUFFER_MS`), keeping `>= 60 ms` free inside the 100 ms ring so a pause/mute/seek
/// PCM fade-out + silence tail writes in one `GetBuffer` call and drains promptly.
pub(super) const TARGET_PADDING: Duration = Duration::from_millis(40);

/// Extra wall-clock slack added to expected drain time before forcing `Stop()` on a wedged stream.
const DRAIN_DEADLINE_SLACK: Duration = Duration::from_millis(60);

/// Upper bound on the drain deadline so a stalled or disappearing endpoint never blocks teardown.
const MAX_DRAIN_DEADLINE: Duration = Duration::from_millis(250);

/// Frame count for a smooth de-click ramp at `rate` Hz (~8 ms, at least 1 frame).
pub(in crate::video) fn ramp_frames(rate: f64) -> usize {
    if !rate.is_finite() || rate <= 0.0 {
        return 1;
    }
    (rate * RAMP_DURATION.as_secs_f64()).round().max(1.0) as usize
}

/// Smooth raised-cosine weight in `(0.0, 1.0]` for 1-based `step` in `1..=len`.
pub(super) fn raised_cosine(step: usize, len: usize) -> f32 {
    if len == 0 || step >= len {
        return 1.0;
    }
    let t = step as f32 / len as f32;
    0.5 * (1.0 - (std::f32::consts::PI * t).cos())
}

/// Per-frame smooth raised-cosine gain ramp eliminating start/resume, device-switch, pause, and
/// `set_gain` step discontinuities.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::video) struct GainRamp {
    current: f32,
    start: f32,
    target: f32,
    pos: usize,
    len: usize,
}

impl GainRamp {
    pub(super) fn current(&self) -> f32 {
        self.current
    }

    pub(super) fn is_active(&self) -> bool {
        self.pos < self.len
    }

    /// Resets the ramp to silence (`0.0`) so the next audible write fades in smoothly.
    pub(super) fn reset_to_zero(&mut self) {
        self.current = 0.0;
        self.start = 0.0;
        self.target = 0.0;
        self.pos = 0;
        self.len = 0;
    }

    /// Arms a smooth raised-cosine transition from `self.current` to `target` over `ramp_len`
    /// frames. No-op when `target` already matches `self.target`.
    pub(super) fn set_target(&mut self, target: f32, ramp_len: usize) {
        let target = sanitize_gain(target);
        if (target - self.target).abs() <= f32::EPSILON {
            return;
        }
        if (target - self.current).abs() <= f32::EPSILON {
            self.current = target;
            self.start = target;
            self.target = target;
            self.pos = 0;
            self.len = 0;
            return;
        }
        self.start = self.current;
        self.target = target;
        self.pos = 0;
        self.len = ramp_len.max(1);
    }

    /// Advances one frame and returns its smoothed linear gain.
    pub(super) fn next_frame(&mut self) -> f32 {
        if self.pos >= self.len {
            self.current = self.target;
            return self.current;
        }
        self.pos += 1;
        let w = raised_cosine(self.pos, self.len);
        self.current = if self.pos >= self.len {
            self.target
        } else {
            self.start + (self.target - self.start) * w
        };
        self.current
    }
}

/// Target steady-state WASAPI render padding in frames (~40 ms), clamped to `buffer_frames`.
pub(super) fn target_padding_frames(rate: f64, buffer_frames: u32) -> u32 {
    if buffer_frames == 0 || !rate.is_finite() || rate <= 0.0 {
        return buffer_frames;
    }
    let target = (rate * TARGET_PADDING.as_secs_f64()).round().clamp(1.0, f64::from(u32::MAX)) as u32;
    target.min(buffer_frames)
}

/// Frames to write on a normal playback tick to keep WASAPI padding near [`TARGET_PADDING`],
/// bounded by the actual free space in the ring buffer.
pub(in crate::video) fn target_write_frames(rate: f64, buffer_frames: u32, padding: u32) -> u32 {
    let free = buffer_frames.saturating_sub(padding);
    let target = target_padding_frames(rate, buffer_frames);
    target.saturating_sub(padding).min(free)
}

/// Trailing silence frames appended after the raised-cosine fade-out ramp (~12 ms, at least 1).
pub(super) fn fade_out_tail_frames(rate: f64) -> usize {
    if !rate.is_finite() || rate <= 0.0 {
        return 1;
    }
    (rate * FADE_OUT_TAIL.as_secs_f64()).round().max(1.0) as usize
}

/// Total frames written for a click-free PCM stop (`ramp_frames(rate) + fade_out_tail_frames(rate)`).
#[cfg(test)]
pub(in crate::video) fn fade_out_total_frames(rate: f64) -> usize {
    ramp_frames(rate).saturating_add(fade_out_tail_frames(rate))
}

/// Bounded wall-clock deadline for draining `initial_padding + total_fade_frames` frames at `rate`.
pub(in crate::video) fn fade_out_deadline(
    initial_padding: u32,
    total_fade_frames: usize,
    rate: f64,
) -> Duration {
    if !rate.is_finite() || rate <= 0.0 {
        return MAX_DRAIN_DEADLINE;
    }
    let total = f64::from(initial_padding) + total_fade_frames as f64;
    let expected = Duration::try_from_secs_f64((total / rate).max(0.0)).unwrap_or(MAX_DRAIN_DEADLINE);
    expected.saturating_add(DRAIN_DEADLINE_SLACK).min(MAX_DRAIN_DEADLINE)
}

/// Plan for click-free PCM stop on a running WASAPI stream given its current `initial_padding`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::video) struct StopFadePlan {
    /// Additional PCM frames to write (ramp + silence tail, or remaining silence tail only).
    pub(in crate::video) write_frames: usize,
    /// Whether the worker must wait for `GetCurrentPadding()` to reach `0` before `Stop()`.
    pub(in crate::video) drain: bool,
}

impl Playout {
    /// Whether the most recently rendered output is already settled at exact zero (no active gain
    /// ramp or discontinuity crossfade).
    pub(in crate::video) fn is_silent(&self) -> bool {
        let xfade_done = self.xfade_pos >= self.xfade_len;
        if self.in_silence {
            xfade_done
        } else {
            xfade_done
                && !self.ramp.is_active()
                && self.ramp.current() == 0.0
                && self.last_frame.iter().all(|&s| s == 0.0)
        }
    }

    /// Plans how many PCM frames to write and whether to drain `initial_padding` before calling
    /// `IAudioClient::Stop()`.
    ///
    /// Skips both writing and draining only when the write head is already silent AND either
    /// `initial_padding == 0` or `silent_frames` proves that every buffered frame plus a full
    /// trailing silence quantum (`FADE_OUT_TAIL`) is already exact zero. When the write head is
    /// silent while pre-fade audio or the ramp still sits unplayed in WASAPI's buffer, tops up
    /// only the remaining `FADE_OUT_TAIL` zero frames (possibly `0`) and still drains to `0`.
    pub(in crate::video) fn stop_fade_plan(&self, initial_padding: u32, rate: f64) -> StopFadePlan {
        let tail = fade_out_tail_frames(rate);
        if !self.is_silent() {
            return StopFadePlan {
                write_frames: ramp_frames(rate).saturating_add(tail),
                drain: true,
            };
        }
        let settled_frames = u64::from(initial_padding).saturating_add(tail as u64);
        if initial_padding == 0 || self.silent_frames >= settled_frames {
            return StopFadePlan { write_frames: 0, drain: false };
        }
        let extra_tail = usize::try_from((tail as u64).saturating_sub(self.silent_frames))
            .unwrap_or(tail);
        StopFadePlan { write_frames: extra_tail, drain: true }
    }
}

impl Feed {
    /// Renders a raised-cosine PCM fade-out into `out` starting at `cursor` and playback `speed`,
    /// ramping `playout` down to exact `0.0` over [`RAMP_DURATION`] (~8 ms) without modifying
    /// `self.cursor` or pruning retained chunks (so resuming still has every unheard sample).
    ///
    /// Returns the advanced cursor for multi-chunk fade-out writes. When `cursor` is `None`,
    /// `speed` is inaudible, or the queue is empty (e.g. after a seek flush or at EOF), falls back
    /// to [`Playout::write_silence`] to smoothly decay `playout.last_frame` to `0.0`.
    pub(in crate::video) fn fill_fade_out(
        &self,
        playout: &mut Playout,
        out: &mut [f32],
        channels: usize,
        rate: f64,
        cursor: Option<f64>,
        speed: f64,
    ) -> Option<f64> {
        if channels == 0 || !rate.is_finite() || rate <= 0.0 {
            out.fill(0.0);
            return cursor;
        }
        let frames = out.len() / channels;
        if frames == 0 {
            return cursor;
        }
        if playout.is_silent() {
            out[..frames * channels].fill(0.0);
            playout.silent_frames = playout.silent_frames.saturating_add(frames as u64);
            return cursor;
        }
        let Some(c) = cursor.filter(|c| c.is_finite()) else {
            playout.reset_stretch();
            playout.write_silence(&mut out[..frames * channels]);
            return None;
        };
        if !is_audible_rate(speed) {
            playout.reset_stretch();
            playout.write_silence(&mut out[..frames * channels]);
            return cursor;
        }
        let next = if is_unity_rate(speed) {
            self.fill_unity_with_gain(playout, out, channels, rate, c, frames, 0.0)
        } else {
            self.fill_stretched_with_gain(playout, out, channels, rate, c, frames, speed, 0.0)
        };
        next.is_finite().then_some(next)
    }
}

#[cfg(test)]
#[path = "fade_tests.rs"]
mod tests;
