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
use crate::time::Instant;

/// Upper bound on Choreographer lag (timestamp behind `CLOCK_MONOTONIC` now) accepted before
/// discarding the timestamp as stale.
pub(crate) const MAX_CHOREOGRAPHER_LAG_NANOS: i128 = 100_000_000;
/// Upper bound on Choreographer frame-start lead (timestamp ahead of `CLOCK_MONOTONIC` now).
pub(crate) const MAX_CHOREOGRAPHER_LEAD_NANOS: i128 = 50_000_000;
/// Upper bound on Choreographer expected presentation lead (timestamp ahead of `CLOCK_MONOTONIC`
/// now), covering multi-refresh `BufferQueue` and compositor pipelines.
pub(crate) const MAX_EXPECTED_PRESENT_LEAD_NANOS: i128 = 250_000_000;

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

#[cfg(test)]
#[path = "choreographer_tests.rs"]
mod tests;
