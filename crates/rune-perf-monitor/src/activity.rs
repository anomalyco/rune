//! Per-window frame activity classifier without per-event queues or idle timers.

use std::time::Duration;

use rune::time::Instant;
use rune::{FrameOutcome, SurfaceCounts};

use crate::MonitorConfig;

const BUCKETS: usize = 8;
const BUCKET_DURATION: Duration = Duration::from_millis(250);
const WINDOW_DURATION: Duration = Duration::from_secs(2);
const MIN_COVERAGE: Duration = Duration::from_millis(500);

/// Observed per-window drawing activity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Activity {
    /// Not enough elapsed observation coverage yet to classify activity.
    Unknown,
    /// The window entered real lifecycle rest (`App::on_rest`) and has not drawn since.
    Rest,
    /// Quiet window with no recent frames (distinct from lifecycle [`Self::Rest`]).
    Idle,
    /// Window is drawing frames at `drawn_hz`.
    Active { drawn_hz: f64 },
    /// Repeated unchanged attempts at or above `unchanged_hz_threshold` with low drawing.
    /// Indicates a symptom, not proof of the wake's cause.
    PhantomWake { unchanged_hz: f64 },
}

#[derive(Clone, Copy, Debug, Default)]
struct RateBucket {
    drawn: u32,
    unchanged: u32,
}

#[derive(Clone, Copy, Debug)]
struct SurfaceWindow {
    at: Instant,
    totals: SurfaceCounts,
    drawn_delta: u64,
    span: Duration,
}

#[derive(Clone, Copy, Debug, Default)]
enum RestMode {
    #[default]
    Awake,
    Resting,
}

/// Fixed-memory per-window activity tracker using 8 × 250 ms rolling buckets (no 256-event cap).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ActivityTracker {
    mode: RestMode,
    started_at: Option<Instant>,
    head_bucket_start: Option<Instant>,
    head_index: usize,
    buckets: [RateBucket; BUCKETS],
    surface: Option<SurfaceWindow>,
}

impl ActivityTracker {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn on_rest(&mut self, at: Instant) {
        self.mode = RestMode::Resting;
        self.buckets = [RateBucket::default(); BUCKETS];
        self.head_bucket_start = Some(at);
        self.started_at.get_or_insert(at);
        if let Some(surf) = &mut self.surface {
            surf.drawn_delta = 0;
        }
    }

    pub(crate) fn on_outcome(&mut self, at: Instant, outcome: FrameOutcome) {
        self.started_at.get_or_insert(at);
        if matches!(outcome, FrameOutcome::Drawn | FrameOutcome::Unchanged) {
            self.mode = RestMode::Awake;
        }
        self.advance_to(at);
        let bucket = &mut self.buckets[self.head_index];
        match outcome {
            FrameOutcome::Drawn => bucket.drawn = bucket.drawn.saturating_add(1),
            FrameOutcome::Unchanged => bucket.unchanged = bucket.unchanged.saturating_add(1),
            _ => {}
        }
    }

    pub(crate) fn on_surface(&mut self, at: Instant, totals: SurfaceCounts) {
        self.started_at.get_or_insert(at);
        let (drawn_delta, span) = match self.surface {
            Some(prev) if at > prev.at && totals.presents >= prev.totals.presents => (
                totals.presents - prev.totals.presents,
                at.saturating_duration_since(prev.at),
            ),
            _ => (0, Duration::ZERO),
        };
        if drawn_delta > 0 {
            self.mode = RestMode::Awake;
        }
        self.surface = Some(SurfaceWindow { at, totals, drawn_delta, span });
    }

    pub(crate) fn classify(&self, now: Instant, cfg: &MonitorConfig) -> Activity {
        if matches!(self.mode, RestMode::Resting) {
            return Activity::Rest;
        }
        let Some(started) = self.started_at else {
            return Activity::Unknown;
        };
        let total_coverage = now.saturating_duration_since(started);
        if total_coverage < MIN_COVERAGE {
            return Activity::Unknown;
        }

        let (drawn_count, unchanged_count, covered_span) = self.sum_active_buckets(now, total_coverage);
        let window_secs = covered_span.as_secs_f64().max(1e-6);
        let mut drawn_hz = f64::from(drawn_count) / window_secs;
        let unchanged_hz = f64::from(unchanged_count) / window_secs;

        // Secondary surface evidence: only used when own `Encoded` reports observed no draws in
        // the window (avoids double-counting presents) and the surface sample is fresh.
        if drawn_count == 0
            && let Some(surf) = self.surface
            && surf.drawn_delta > 0
            && !surf.span.is_zero()
            && now.saturating_duration_since(surf.at) < WINDOW_DURATION
        {
            drawn_hz = surf.drawn_delta as f64 / surf.span.as_secs_f64();
        }

        // Measure quietness over the full covered window (`min(total_coverage, 2 s)`) so an
        // 8-bucket edge where the newest 250 ms bucket just opened (`1.75 s` span) does not turn
        // a steady 1 Hz refresh (2 draws -> 1.14 Hz) into a false `Active` flip during wakes.
        let quiet_drawn_hz = if drawn_count > 0 {
            let quiet_secs = total_coverage.min(WINDOW_DURATION).as_secs_f64().max(1e-6);
            f64::from(drawn_count) / quiet_secs
        } else {
            drawn_hz
        };

        if cfg.unchanged_hz_threshold > 0.0
            && unchanged_count > 0
            && unchanged_hz >= cfg.unchanged_hz_threshold
            && quiet_drawn_hz <= cfg.quiet_drawn_hz
        {
            Activity::PhantomWake { unchanged_hz }
        } else if drawn_hz > 0.0 {
            Activity::Active { drawn_hz }
        } else {
            Activity::Idle
        }
    }

    fn advance_to(&mut self, at: Instant) {
        let Some(head_start) = self.head_bucket_start else {
            self.head_bucket_start = Some(at);
            self.head_index = 0;
            return;
        };
        if at < head_start {
            return;
        }
        let elapsed = at.saturating_duration_since(head_start);
        // Most per-frame calls land in the current bucket: skip the 128-bit divide for them.
        if elapsed < BUCKET_DURATION {
            return;
        }
        let steps = (elapsed.as_nanos() / BUCKET_DURATION.as_nanos()) as usize;
        if steps >= BUCKETS {
            self.buckets = [RateBucket::default(); BUCKETS];
            self.head_index = 0;
            self.head_bucket_start = Some(at);
            return;
        }
        for _ in 0..steps {
            self.head_index = (self.head_index + 1) % BUCKETS;
            self.buckets[self.head_index] = RateBucket::default();
        }
        self.head_bucket_start = Some(head_start + BUCKET_DURATION * (steps as u32));
    }

    /// Returns `(drawn, unchanged, covered_span)` using the actual elapsed span covered by the
    /// kept buckets (`(keep - 1) * BUCKET_DURATION + (now - head_start)` clamped to
    /// `total_coverage`) to eliminate bucket-edge sawtooth jumps.
    fn sum_active_buckets(&self, now: Instant, total_coverage: Duration) -> (u32, u32, Duration) {
        let Some(head_start) = self.head_bucket_start else {
            return (0, 0, total_coverage.min(WINDOW_DURATION));
        };
        if now < head_start {
            let (d, u) = self.sum_recent(BUCKETS);
            return (d, u, total_coverage.min(WINDOW_DURATION));
        }
        let since_head = now.saturating_duration_since(head_start);
        let expired = (since_head.as_nanos() / BUCKET_DURATION.as_nanos()) as usize;
        if expired >= BUCKETS {
            return (0, 0, total_coverage.min(WINDOW_DURATION));
        }
        let keep = BUCKETS - expired;
        let (d, u) = self.sum_recent(keep);
        let full_older = BUCKET_DURATION * ((keep - 1) as u32);
        let covered = full_older.saturating_add(since_head).min(total_coverage).min(WINDOW_DURATION);
        (d, u, covered)
    }

    fn sum_recent(&self, keep: usize) -> (u32, u32) {
        let mut drawn = 0u32;
        let mut unchanged = 0u32;
        for offset in 0..keep {
            let idx = (self.head_index + BUCKETS - offset) % BUCKETS;
            drawn = drawn.saturating_add(self.buckets[idx].drawn);
            unchanged = unchanged.saturating_add(self.buckets[idx].unchanged);
        }
        (drawn, unchanged)
    }
}
