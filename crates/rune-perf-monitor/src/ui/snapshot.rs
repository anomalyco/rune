//! Immutable projected snapshots, apples-to-apples memory pairing, and numeric formatters for
//! [`super::PerfPanel`].
//!
//! Zero plugin-runtime types and zero allocator-private ABI reads: every counter comes directly
//! from [`crate::WindowMonitor`], [`crate::ProcessHistory`], and [`procwatch::Usage`].

mod memory;

pub use memory::{
    MemoryBreakdown, MemoryPoint, PrimaryMemory, PrimaryMemoryKind, ProcessMetrics, ProcessStatus,
    is_heap_exceeding_primary, memory_breakdown, primary_memory,
};

use std::time::Duration;

use rune::FrameStage;
use rune::time::Instant;
use rune_perf::live::{BinRange, BudgetVerdict, CacheCounts, Quantile};

use crate::ui::ring::{BASE_CEIL_MS, DEFAULT_BUDGET_MS};
use crate::{
    Activity, Capture, FrameSample, Readiness, StageGroup, StageTimes,
    WindowMonitor,
};

/// Converts a [`Duration`] to milliseconds as `f64`.
#[inline]
pub(crate) fn dur_ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1_000.0
}

/// Coarse verdict category derived from [`BudgetVerdict`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum VerdictKind {
    #[default]
    Warming,
    Calm,
    Breach,
}

impl VerdictKind {
    /// Stable lowercase wire identifier (`"warming"`, `"calm"`, `"breach"`).
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Warming => "warming",
            Self::Calm => "calm",
            Self::Breach => "breach",
        }
    }
}

impl From<BudgetVerdict> for VerdictKind {
    fn from(verdict: BudgetVerdict) -> Self {
        match verdict {
            BudgetVerdict::Warming { .. } => Self::Warming,
            BudgetVerdict::Calm => Self::Calm,
            BudgetVerdict::Breach => Self::Breach,
        }
    }
}

/// Projected quantile bin bounds in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BinMetrics {
    pub lower_ms: f64,
    pub upper_exclusive_ms: Option<f64>,
}

impl From<BinRange> for BinMetrics {
    fn from(range: BinRange) -> Self {
        Self {
            lower_ms: dur_ms(range.lower),
            upper_exclusive_ms: range.upper_exclusive.map(dur_ms),
        }
    }
}

/// Projected rolling latency histogram summary.
#[derive(Clone, Debug, PartialEq)]
pub struct LatencyMetrics {
    pub count: usize,
    pub minimum_samples: u16,
    pub budget_ms: f64,
    pub breaches: usize,
    pub verdict: VerdictKind,
    pub p50: Option<BinMetrics>,
    pub p95: Option<BinMetrics>,
    pub p99: Option<BinMetrics>,
    pub p995: Option<BinMetrics>,
    pub mean_ms: Option<f64>,
    pub max_ms: Option<f64>,
}

impl Default for LatencyMetrics {
    fn default() -> Self {
        Self {
            count: 0,
            minimum_samples: 200,
            budget_ms: f64::from(DEFAULT_BUDGET_MS),
            breaches: 0,
            verdict: VerdictKind::Warming,
            p50: None,
            p95: None,
            p99: None,
            p995: None,
            mean_ms: None,
            max_ms: None,
        }
    }
}

/// Grouped exclusive stage durations in milliseconds matching [`StageGroup`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StageBreakdown {
    pub group_ms: [(&'static str, f64); 8],
}

impl StageBreakdown {
    /// Projects exclusive per-group stage milliseconds from [`StageTimes`].
    pub fn from_stage_times(times: &StageTimes) -> Self {
        Self {
            group_ms: [
                ("host", dur_ms(times.group(StageGroup::Host))),
                ("view", dur_ms(times.group(StageGroup::View))),
                ("layout", dur_ms(times.group(StageGroup::Layout))),
                ("text", dur_ms(times.group(StageGroup::Text))),
                ("paint", dur_ms(times.group(StageGroup::Paint))),
                (
                    "encodeSubmit",
                    dur_ms(times.group(StageGroup::EncodeSubmit)),
                ),
                ("pacing", dur_ms(times.group(StageGroup::Pacing))),
                ("other", dur_ms(times.group(StageGroup::Other))),
            ],
        }
    }

    /// Looks up a group duration by canonical key, returning `0.0` when absent or non-finite.
    #[inline]
    pub fn group_lookup(&self, key: &str) -> f64 {
        self.group_ms
            .iter()
            .find(|&&(k, _)| k == key)
            .map_or(0.0, |&(_, v)| if v.is_finite() { v.max(0.0) } else { 0.0 })
    }
}

/// One projected `Drawn` frame bar sample in [`WindowMetrics::frames`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FramePoint {
    pub seq: u64,
    pub at_ms: f64,
    pub work_ms: Option<f64>,
    pub input_to_frame_ms: Option<f64>,
    pub ui_alloc_bytes: Option<u64>,
    pub rolling_p995: Option<BinMetrics>,
}

/// Detailed projected frame sample used for worst-frame and held-peak spike attribution.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameDetail {
    pub point: FramePoint,
    pub stages: Option<StageBreakdown>,
}

/// Rolling cache hit/miss counters across memo, paint-keep, and host-registered app slots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheMetrics {
    pub memo: CacheCounts,
    pub paint: CacheCounts,
    pub app: CacheCounts,
}

/// Immutable projected per-window performance summary.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowMetrics {
    pub revision: u64,
    pub capture: Capture,
    pub readiness: Readiness,
    pub activity: Activity,
    pub latency: LatencyMetrics,
    pub ceil_ms: Option<f32>,
    pub mean_alloc_bytes: Option<f64>,
    pub input_to_frame_p95_ms: Option<f64>,
    pub latest_input_ms: Option<f64>,
    pub dominant_breach_stage: Option<FrameStage>,
    pub eligible_stage_frames: usize,
    pub mean_stages: Option<StageBreakdown>,
    pub held_peak: Option<FrameDetail>,
    pub worst: Option<FrameDetail>,
    pub caches: CacheMetrics,
    /// Number of drawn frames retained in the monitor's plot window (preserved even when
    /// `frames` is omitted in `Capture::Live` so live JSON exports report exact `frameCount`).
    pub drawn_frame_count: usize,
    pub frames: Vec<FramePoint>,
}

impl Default for WindowMetrics {
    fn default() -> Self {
        Self {
            revision: 0,
            capture: Capture::Live,
            readiness: Readiness::Warming {
                seen: 0,
                needed: 200,
            },
            activity: Activity::Unknown,
            latency: LatencyMetrics::default(),
            ceil_ms: Some(BASE_CEIL_MS),
            mean_alloc_bytes: None,
            input_to_frame_p95_ms: None,
            latest_input_ms: None,
            dominant_breach_stage: None,
            eligible_stage_frames: 0,
            mean_stages: None,
            held_peak: None,
            worst: None,
            caches: CacheMetrics::default(),
            drawn_frame_count: 0,
            frames: Vec::new(),
        }
    }
}

impl WindowMetrics {
    /// Returns `true` when at least one `Drawn` frame sample has been recorded.
    #[inline]
    pub fn has_frames(&self) -> bool {
        self.latency.count > 0 || self.drawn_frame_count > 0 || !self.frames.is_empty()
    }

    /// Number of drawn frames in the plot window (preserving the count when `frames` is omitted
    /// in `Capture::Live` and honoring manually populated `frames` in seeded snapshots).
    #[inline]
    pub fn frame_count(&self) -> usize {
        self.drawn_frame_count.max(self.frames.len())
    }

    /// Resolves the active frame Y-axis ceiling, falling back to `max(8.0, budget * 1.6)`.
    #[inline]
    pub fn resolved_ceil_ms(&self) -> f32 {
        let budget = if self.latency.budget_ms.is_finite() && self.latency.budget_ms > 0.0 {
            self.latency.budget_ms as f32
        } else {
            DEFAULT_BUDGET_MS
        };
        match self.ceil_ms {
            Some(c) if c.is_finite() && c >= budget => c,
            _ => BASE_CEIL_MS.max(budget * 1.6),
        }
    }
}

/// Complete immutable snapshot rendered by [`super::PerfPanel`] and exported by [`super::export`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PanelSnapshot {
    pub window: WindowMetrics,
    pub process: ProcessMetrics,
}

fn project_frame_point(sample: &FrameSample, origin: Option<Instant>) -> FramePoint {
    let at_ms = origin.map_or(0.0, |o| dur_ms(sample.at.saturating_duration_since(o)));
    FramePoint {
        seq: sample.seq,
        at_ms,
        work_ms: sample.work.map(dur_ms),
        input_to_frame_ms: sample.input_to_frame.map(dur_ms),
        ui_alloc_bytes: sample.ui_alloc.map(|a| a.bytes),
        rolling_p995: sample.rolling_p995.map(BinMetrics::from),
    }
}

fn project_frame_detail(sample: &FrameSample, origin: Option<Instant>) -> FrameDetail {
    FrameDetail {
        point: project_frame_point(sample, origin),
        stages: sample.stages.as_ref().map(StageBreakdown::from_stage_times),
    }
}

/// Projects a [`WindowMonitor`] at monotonic instant `at` into an immutable [`WindowMetrics`],
/// measuring frame `at_ms` offsets relative to the monitor's first recorded frame epoch.
pub fn project_window_metrics(
    monitor: &WindowMonitor,
    at: Instant,
    revision: u64,
    ceil_ms: f32,
) -> WindowMetrics {
    project_window_metrics_inner(monitor, at, monitor.epoch(), revision, ceil_ms, false)
}

/// Projects a [`WindowMonitor`] at monotonic instant `at` into an immutable [`WindowMetrics`],
/// measuring frame `at_ms` offsets relative to a shared monotonic `origin`.
pub fn project_window_metrics_with_origin(
    monitor: &WindowMonitor,
    at: Instant,
    origin: Instant,
    revision: u64,
    ceil_ms: f32,
) -> WindowMetrics {
    project_window_metrics_inner(monitor, at, Some(origin), revision, ceil_ms, false)
}

fn project_window_metrics_inner(
    monitor: &WindowMonitor,
    at: Instant,
    origin: Option<Instant>,
    revision: u64,
    ceil_ms: f32,
    omit_live_frames: bool,
) -> WindowMetrics {
    let snap = monitor.snapshot(at);
    let cfg = monitor.config_ref();
    let lat = snap.latency();
    let capture = snap.capture();
    let (frames, drawn_frame_count, latest_input_ms) =
        if omit_live_frames && capture == Capture::Live {
            let mut count = 0usize;
            let mut latest = None;
            for s in snap.frames() {
                count += 1;
                if let Some(d) = s.input_to_frame {
                    latest = Some(d);
                }
            }
            (Vec::new(), count, latest.map(dur_ms))
        } else {
            let frames: Vec<FramePoint> = snap
                .frames()
                .map(|s| project_frame_point(s, origin))
                .collect();
            let count = frames.len();
            let latest = frames.iter().rev().find_map(|f| f.input_to_frame_ms);
            (frames, count, latest)
        };
    let cache_sum = snap.cache_summary();
    let budget_ms = dur_ms(lat.budget());
    let resolved_ceil = if ceil_ms.is_finite() && ceil_ms >= budget_ms as f32 {
        ceil_ms
    } else {
        BASE_CEIL_MS.max((budget_ms as f32) * 1.6)
    };
    WindowMetrics {
        revision,
        capture,
        readiness: snap.readiness(),
        activity: snap.activity(),
        latency: LatencyMetrics {
            count: lat.len(),
            minimum_samples: cfg.minimum_samples,
            budget_ms,
            breaches: lat.breaches(),
            verdict: VerdictKind::from(snap.verdict()),
            p50: lat.quantile(Quantile::P50).map(BinMetrics::from),
            p95: lat.quantile(Quantile::P95).map(BinMetrics::from),
            p99: lat.quantile(Quantile::P99).map(BinMetrics::from),
            p995: lat.quantile(Quantile::P995).map(BinMetrics::from),
            mean_ms: lat.mean().map(dur_ms),
            max_ms: lat.max().map(dur_ms),
        },
        ceil_ms: Some(resolved_ceil),
        mean_alloc_bytes: monitor.mean_alloc_bytes(),
        input_to_frame_p95_ms: monitor.input_to_frame_p95().map(dur_ms),
        latest_input_ms,
        dominant_breach_stage: snap.dominant_breach_stage(),
        eligible_stage_frames: snap.eligible_stage_frames(),
        mean_stages: snap
            .mean_stages()
            .as_ref()
            .map(StageBreakdown::from_stage_times),
        held_peak: snap.held_peak().map(|s| project_frame_detail(s, origin)),
        worst: snap.worst().map(|s| project_frame_detail(s, origin)),
        caches: CacheMetrics {
            memo: cache_sum.memo,
            paint: cache_sum.paint,
            app: monitor.total_app_cache(),
        },
        drawn_frame_count,
        frames,
    }
}

/// Projects both window metrics and process metrics into one immutable [`PanelSnapshot`].
pub fn project_snapshot(
    monitor: &WindowMonitor,
    at: Instant,
    win_revision: u64,
    ceil_ms: f32,
    process: ProcessMetrics,
) -> PanelSnapshot {
    PanelSnapshot {
        window: project_window_metrics(monitor, at, win_revision, ceil_ms),
        process,
    }
}

/// Projects both window metrics and process metrics using a shared monotonic `origin` for frame
/// timestamps.
pub fn project_snapshot_with_origin(
    monitor: &WindowMonitor,
    at: Instant,
    origin: Instant,
    win_revision: u64,
    ceil_ms: f32,
    process: ProcessMetrics,
) -> PanelSnapshot {
    PanelSnapshot {
        window: project_window_metrics_with_origin(monitor, at, origin, win_revision, ceil_ms),
        process,
    }
}

/// Projects both window metrics and process metrics using a shared monotonic `origin`, omitting
/// [`WindowMetrics::frames`] while `monitor` is in [`Capture::Live`] (where passive
/// `El::shape_with_rev` bar charts read `LiveRing` directly) while still computing exact
/// `latest_input_ms` and populating full `frames` on [`Capture::Frozen`] (and armed captures).
pub fn project_live_snapshot_with_origin(
    monitor: &WindowMonitor,
    at: Instant,
    origin: Instant,
    win_revision: u64,
    ceil_ms: f32,
    process: ProcessMetrics,
) -> PanelSnapshot {
    PanelSnapshot {
        window: project_window_metrics_inner(
            monitor,
            at,
            Some(origin),
            win_revision,
            ceil_ms,
            true,
        ),
        process,
    }
}

#[cfg(test)]
mod live_snapshot_tests {
    use rune::FrameOutcome;

    use super::*;
    use crate::{Control, MonitorConfig};

    #[test]
    fn project_live_snapshot_omits_frames_when_live_and_populates_when_frozen() {
        let mut mon = WindowMonitor::new(MonitorConfig::default()).unwrap();
        mon.set_visible(true);
        let origin = rune::time::now();
        let t1 = origin + Duration::from_millis(100);
        let t2 = origin + Duration::from_millis(200);
        let t3 = origin + Duration::from_millis(300);

        mon.observe_encoded_parts(
            t1,
            1,
            FrameOutcome::Drawn,
            Some(2.0),
            Some(0.5),
            Some(Duration::from_micros(4_200)),
            None,
        );
        mon.observe_encoded_parts(
            t2,
            2,
            FrameOutcome::Drawn,
            Some(2.5),
            Some(0.5),
            Some(Duration::from_micros(7_800)),
            None,
        );
        mon.observe_encoded_parts(t3, 3, FrameOutcome::Drawn, Some(1.5), Some(0.5), None, None);

        // Live projection skips cloning the frame ring while preserving exact latest_input_ms.
        let live =
            project_live_snapshot_with_origin(&mon, t3, origin, 1, 16.0, ProcessMetrics::default());
        assert_eq!(live.window.capture, Capture::Live);
        assert!(live.window.frames.is_empty());
        assert_eq!(live.window.frames.capacity(), 0);
        assert_eq!(live.window.drawn_frame_count, 3);
        assert_eq!(live.window.frame_count(), 3);
        assert!(live.window.has_frames());
        assert!((live.window.latest_input_ms.unwrap() - 7.8).abs() < 1e-6);
        let live_json =
            crate::ui::format_summary_json(None, &live, crate::ui::PerfAttribution::default());
        assert!(
            live_json.contains("\"frameCount\":3"),
            "live JSON export must preserve frameCount: {live_json}",
        );

        // Backwards-compatible `project_snapshot_with_origin` still emits full frames while live.
        let compat =
            project_snapshot_with_origin(&mon, t3, origin, 1, 16.0, ProcessMetrics::default());
        assert_eq!(compat.window.frames.len(), 3);
        assert_eq!(compat.window.latest_input_ms, live.window.latest_input_ms);

        // Freezing populates full `WindowMetrics::frames` with launch-origin timestamps.
        mon.control(Control::Freeze, t3);
        let frozen =
            project_live_snapshot_with_origin(&mon, t3, origin, 2, 16.0, ProcessMetrics::default());
        assert_eq!(frozen.window.capture, Capture::Frozen);
        assert_eq!(frozen.window.frames.len(), 3);
        assert!((frozen.window.frames[0].at_ms - 100.0).abs() < 1e-3);
        assert!((frozen.window.frames[2].at_ms - 300.0).abs() < 1e-3);
        assert!((frozen.window.latest_input_ms.unwrap() - 7.8).abs() < 1e-6);
    }
}
