//! Pure Android `Choreographer` timestamp normalization separating frame-start timing from the
//! preferred `FrameTimeline` expected presentation time.
//!
//! `Choreographer.FrameCallback` (API 26–32) reports only `frameTimeNanos` (the frame start). On
//! API 33+, `Choreographer.VsyncCallback` also provides
//! `FrameTimeline.expectedPresentationTimeNanos`. Keeping both values distinct prevents
//! multi-refresh `BufferQueue` and SurfaceFlinger pipeline latency from showing up as artificial
//! lateness in `CompletedPresentTime::target_lag_us` without fabricating a synthetic offset when
//! the expected presentation time is unavailable.

#![forbid(unsafe_code)]
#![cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]

use std::time::Duration;

use crate::frame::stage::FramePacingCode;
#[cfg(any(target_os = "android", all(test, not(target_arch = "wasm32"))))]
use crate::runtime::RuntimeCore;
use crate::time::Instant;

/// Upper bound on Choreographer lag (timestamp behind `CLOCK_MONOTONIC` now) accepted before
/// discarding the timestamp as stale.
pub(crate) const MAX_CHOREOGRAPHER_LAG_NANOS: i128 = 100_000_000;
/// Upper bound on Choreographer frame-start lead (timestamp ahead of `CLOCK_MONOTONIC` now).
pub(crate) const MAX_CHOREOGRAPHER_LEAD_NANOS: i128 = 50_000_000;
/// Upper bound on Choreographer expected presentation lead (timestamp ahead of `CLOCK_MONOTONIC`
/// now), covering multi-refresh `BufferQueue` and compositor pipelines.
pub(crate) const MAX_EXPECTED_PRESENT_LEAD_NANOS: i128 = 250_000_000;

/// Fallback display refresh rate (Hz) when the active panel rate is absent or invalid.
const DEFAULT_REFRESH_HZ: f64 = 60.0;
/// Minimum accepted display refresh rate (Hz), matching `perf_hint::target_duration_nanos_from_hz`.
const MIN_REFRESH_HZ: f64 = 24.0;
/// Maximum accepted display refresh rate (Hz), matching `perf_hint::target_duration_nanos_from_hz`.
const MAX_REFRESH_HZ: f64 = 360.0;
/// Maximum motion-wake span in display refreshes that schedules the next `Choreographer` frame
/// directly instead of sleeping behind `Handler.postDelayed` (matching iOS `KEEP_LINK_WAKE_FACTOR`).
const IMMEDIATE_MOTION_WAKE_FACTOR: f64 = 1.25;
/// Lead time in display refreshes subtracted from multi-refresh motion wakes so
/// `Handler.postDelayed` fires mid-interval ahead of the target vsync edge.
const MOTION_WAKE_LEAD_FACTOR: f64 = 0.5;

/// Separate animation-clock (`frame_start`) and presentation-target (`expected_present`) instants
/// decoded from one Android `Choreographer` callback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChoreographerTarget {
    /// Vsync frame-start edge used to advance `FrameClock`.
    pub(crate) frame_start: Option<Instant>,
    /// Preferred `FrameTimeline` expected presentation instant (API 33+ only), used for
    /// `FrameEncoded::presents_at` and `CompletedPresentTime::target_lag_us`.
    pub(crate) expected_present: Option<Instant>,
}

impl ChoreographerTarget {
    /// Returns the canonical pacing code for an Android frame attempt driven by this target.
    ///
    /// A non-`None` `frame_start` or `expected_present` originates exclusively from a
    /// `Choreographer` vsync callback (unpaced wakes pass `(None, None)`). Stamping
    /// [`FramePacingCode::Tick`] whenever either is present preserves display-paced
    /// classification on API 26–32 (where `expected_present` is `None`) and keeps
    /// `FrameReports` consistent with `rune-perf-monitor`'s `presents_at` fallback when
    /// `frame_start` is absent or out of bounds.
    #[inline]
    pub(crate) const fn pacing_code(self) -> FramePacingCode {
        if self.frame_start.is_some() || self.expected_present.is_some() {
            FramePacingCode::Tick
        } else {
            FramePacingCode::Unknown
        }
    }
}

fn mono_ns_to_instant(
    now: Instant,
    now_mono_ns: u64,
    ts_ns: i64,
    max_lead_ns: i128,
) -> Option<Instant> {
    if ts_ns <= 0 {
        return None;
    }
    let delta = i128::from(ts_ns) - i128::from(now_mono_ns);
    if delta < -MAX_CHOREOGRAPHER_LAG_NANOS || delta > max_lead_ns {
        return None;
    }
    if delta >= 0 {
        now.checked_add(Duration::from_nanos(delta as u64))
    } else {
        now.checked_sub(Duration::from_nanos((-delta) as u64))
    }
}

/// Converts raw Android `CLOCK_MONOTONIC` Choreographer timestamps (`frameTimeNanos` and, on
/// API 33+, `FrameTimeline.expectedPresentationTimeNanos`) into a [`ChoreographerTarget`] anchored
/// to `(now, now_mono_ns)`.
pub(crate) fn choreographer_target_from_mono_ns(
    now: Instant,
    now_mono_ns: u64,
    frame_time_ns: i64,
    expected_present_ns: i64,
) -> ChoreographerTarget {
    let frame_start = mono_ns_to_instant(
        now,
        now_mono_ns,
        frame_time_ns,
        MAX_CHOREOGRAPHER_LEAD_NANOS,
    );
    let expected_present = if frame_time_ns <= 0 || expected_present_ns >= frame_time_ns {
        mono_ns_to_instant(
            now,
            now_mono_ns,
            expected_present_ns,
            MAX_EXPECTED_PRESENT_LEAD_NANOS,
        )
    } else {
        None
    };
    ChoreographerTarget {
        frame_start,
        expected_present,
    }
}

/// Computes Android's next wake delay in seconds for `Choreographer` pacing.
///
/// Single-refresh motion wakes (`due - clock <= 1.25 * period`) return `0.0` so the lifecycle
/// machine requests the next `Choreographer` frame directly without a `Handler.postDelayed` hop.
/// Multi-refresh motion wakes lead the deadline by `0.5 * period`, anchored to `frame_start` (the
/// vsync edge `V0`, in the same monotonic clock domain as `now`) when finite and falling back to
/// `due - elapsed` otherwise. Poll wakes stay strictly unshifted (`(due - elapsed).max(0.0)`) so
/// timed handlers never wake early for a no-op turn.
pub(crate) fn wake_delay_for_choreographer(
    clock: f64,
    elapsed: f64,
    motion_due: Option<f64>,
    poll_due: Option<f64>,
    frame_start: Option<f64>,
    refresh_hz: Option<f64>,
    now: f64,
) -> Option<f64> {
    let motion_delay = motion_due.map(|due| {
        let hz = refresh_hz
            .filter(|hz| hz.is_finite() && (MIN_REFRESH_HZ..=MAX_REFRESH_HZ).contains(hz))
            .unwrap_or(DEFAULT_REFRESH_HZ);
        let period = 1.0 / hz;
        let span = (due - clock).max(0.0);
        if span <= IMMEDIATE_MOTION_WAKE_FACTOR * period {
            0.0
        } else {
            let lead = MOTION_WAKE_LEAD_FACTOR * period;
            match frame_start {
                Some(v0) if v0.is_finite() && now.is_finite() => {
                    ((v0 + (span - lead)) - now).max(0.0)
                }
                _ => ((due - elapsed) - lead).max(0.0),
            }
        }
    });
    let poll_delay = poll_due.map(|due| (due - elapsed).max(0.0));
    match (motion_delay, poll_delay) {
        (Some(m), Some(p)) => Some(m.min(p)),
        (Some(d), None) | (None, Some(d)) => Some(d),
        (None, None) => None,
    }
}

#[cfg(any(target_os = "android", all(test, not(target_arch = "wasm32"))))]
#[inline]
fn signed_secs_between(from: Instant, to: Instant) -> f64 {
    match to.checked_duration_since(from) {
        Some(d) => d.as_secs_f64(),
        None => -from.saturating_duration_since(to).as_secs_f64(),
    }
}

/// Computes Android's `wake_after_secs` for a frame ending at `now`, matching
/// `embed_frame::wake_after_secs`'s `wall_clock` convention while leading motion wakes ahead of
/// their target `Choreographer` vsync edge.
///
/// `frame_start` must be in the same `crate::time::Instant` monotonic domain as `now` and belong
/// to the frame that just updated `rt.clock`; callers that did not step `rt` pass `None`.
#[cfg(any(target_os = "android", all(test, not(target_arch = "wasm32"))))]
pub(crate) fn choreographer_wake_after_secs(
    rt: &RuntimeCore,
    frame_start: Option<Instant>,
    refresh_hz: Option<f64>,
    now: Instant,
) -> Option<f64> {
    let motion_due = rt.motion_wake_deadline();
    let poll_due = rt.poll_wake_deadline();
    if motion_due.is_none() && poll_due.is_none() {
        return None;
    }
    let elapsed = rt.wall_clock()?;
    let frame_start_secs = frame_start.map(|v0| elapsed + signed_secs_between(now, v0));
    wake_delay_for_choreographer(
        rt.clock,
        elapsed,
        motion_due,
        poll_due,
        frame_start_secs,
        refresh_hz,
        elapsed,
    )
}

#[cfg(test)]
#[path = "choreographer_tests.rs"]
mod tests;
