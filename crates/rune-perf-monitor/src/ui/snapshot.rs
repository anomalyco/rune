//! Immutable projected snapshots, apples-to-apples memory pairing, and numeric formatters for
//! [`super::PerfPanel`].
//!
//! Zero plugin-runtime types and zero allocator-private ABI reads: every counter comes directly
//! from [`crate::WindowMonitor`], [`crate::ProcessHistory`], and [`procwatch::Usage`].

use std::time::Duration;

use rune::FrameStage;
use rune::time::Instant;
use rune_perf::live::{BinRange, BudgetVerdict, CacheCounts, Quantile};

use crate::ui::ring::{BASE_CEIL_MS, DEFAULT_BUDGET_MS};
use crate::{
    Activity, Capture, FrameSample, MemorySample, ProcessHistory, Readiness, StageGroup,
    StageTimes, WindowMonitor,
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
            frames: Vec::new(),
        }
    }
}

impl WindowMetrics {
    /// Returns `true` when at least one `Drawn` frame sample has been recorded.
    #[inline]
    pub fn has_frames(&self) -> bool {
        self.latency.count > 0 || !self.frames.is_empty()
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

/// Availability status of shared OS process memory sampling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ProcessStatus {
    /// Target does not expose native OS memory counters (e.g. `wasm32`).
    Unsupported,
    /// Native sampler is subscribed and awaiting its first completed read.
    #[default]
    Waiting,
    /// At least one OS process memory sample is available.
    Available,
}

impl ProcessStatus {
    /// Stable lowercase wire identifier (`"unsupported"`, `"waiting"`, `"available"`).
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Waiting => "waiting",
            Self::Available => "available",
        }
    }
}

/// One projected point-in-time process memory sample.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MemoryPoint {
    pub at_ms: f64,
    pub footprint_bytes: Option<u64>,
    pub footprint_peak_bytes: Option<u64>,
    pub resident_bytes: Option<u64>,
    pub resident_peak_bytes: Option<u64>,
    pub private_commit_bytes: Option<u64>,
    pub anonymous_resident_bytes: Option<u64>,
    pub heap_live_bytes: Option<i64>,
    pub fds: Option<u32>,
    pub cpu_secs: Option<f64>,
}

/// Immutable projected shared process memory history.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessMetrics {
    pub revision: u64,
    pub status: ProcessStatus,
    pub samples: Vec<MemoryPoint>,
    pub rss_slope_bytes_per_sec: Option<f64>,
    pub last_rest_reclaim_at_ms: Option<f64>,
    pub last_rest_drop_bytes: Option<i128>,
}

impl Default for ProcessMetrics {
    fn default() -> Self {
        Self::empty()
    }
}

impl ProcessMetrics {
    /// Returns an empty process snapshot (`Unsupported` on `wasm32`, `Waiting` natively).
    pub fn empty() -> Self {
        let status = if cfg!(target_arch = "wasm32") {
            ProcessStatus::Unsupported
        } else {
            ProcessStatus::Waiting
        };
        Self {
            revision: 0,
            status,
            samples: Vec::new(),
            rss_slope_bytes_per_sec: None,
            last_rest_reclaim_at_ms: None,
            last_rest_drop_bytes: None,
        }
    }

    /// Projects [`ProcessHistory`] into an immutable [`ProcessMetrics`] value at `revision`,
    /// measuring timestamps from the first retained sample.
    pub fn from_history(history: &ProcessHistory, revision: u64) -> Self {
        let Some(first) = history.samples().next() else {
            return Self {
                revision,
                ..Self::empty()
            };
        };
        Self::from_history_with_origin(history, first.at, revision)
    }

    /// Projects [`ProcessHistory`] into an immutable [`ProcessMetrics`] value at `revision`,
    /// measuring `at_ms` and `last_rest_reclaim_at_ms` relative to a shared monotonic `origin`.
    pub fn from_history_with_origin(
        history: &ProcessHistory,
        origin: Instant,
        revision: u64,
    ) -> Self {
        if cfg!(target_arch = "wasm32") {
            return Self {
                revision,
                ..Self::empty()
            };
        }
        let raw: Vec<MemorySample> = history.samples().copied().collect();
        if raw.is_empty() {
            return Self {
                revision,
                status: ProcessStatus::Waiting,
                ..Self::empty()
            };
        }
        let samples = raw
            .iter()
            .map(|s| MemoryPoint {
                at_ms: dur_ms(s.at.saturating_duration_since(origin)),
                footprint_bytes: s.usage.footprint,
                footprint_peak_bytes: s.usage.footprint_peak,
                resident_bytes: s.usage.resident,
                resident_peak_bytes: s.usage.resident_peak,
                private_commit_bytes: s.usage.private_commit,
                anonymous_resident_bytes: s.usage.anonymous_resident,
                heap_live_bytes: s.heap_live_bytes,
                fds: s.usage.fds,
                cpu_secs: s.usage.cpu_time.map(|d| d.as_secs_f64()),
            })
            .collect();
        let (last_rest_reclaim_at_ms, last_rest_drop_bytes) = match history.last_rest_reclaim() {
            Some(r) => {
                let at_ms = if r.at >= origin {
                    Some(dur_ms(r.at.saturating_duration_since(origin)))
                } else {
                    Some(-dur_ms(origin.saturating_duration_since(r.at)))
                };
                (at_ms, Some(r.delta_bytes))
            }
            None => (None, None),
        };
        Self {
            revision,
            status: ProcessStatus::Available,
            samples,
            rss_slope_bytes_per_sec: history.rss_bytes_per_second(),
            last_rest_reclaim_at_ms,
            last_rest_drop_bytes,
        }
    }

    /// Returns the most recent memory sample, if any.
    #[inline]
    pub fn latest(&self) -> Option<&MemoryPoint> {
        self.samples.last()
    }

    /// Returns resident memory OLS slope in MiB/s when finite.
    #[inline]
    pub fn slope_mb_per_sec(&self) -> Option<f64> {
        self.rss_slope_bytes_per_sec
            .filter(|v| v.is_finite())
            .map(|b| b / (1024.0 * 1024.0))
    }

    /// Returns the last rest-reclaim delta rounded to signed MiB (`> 0` means RSS dropped).
    #[inline]
    pub fn rest_drop_mb(&self) -> Option<i64> {
        let bytes = self.last_rest_drop_bytes?;
        let mb = (bytes as f64) / (1024.0 * 1024.0);
        mb.is_finite().then_some(mb.round() as i64)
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
    project_window_metrics_inner(monitor, at, monitor.epoch(), revision, ceil_ms)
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
    project_window_metrics_inner(monitor, at, Some(origin), revision, ceil_ms)
}

fn project_window_metrics_inner(
    monitor: &WindowMonitor,
    at: Instant,
    origin: Option<Instant>,
    revision: u64,
    ceil_ms: f32,
) -> WindowMetrics {
    let snap = monitor.snapshot(at);
    let cfg = monitor.config_ref();
    let lat = snap.latency();
    let frames: Vec<FramePoint> = snap
        .frames()
        .map(|s| project_frame_point(s, origin))
        .collect();
    let latest_input_ms = frames.iter().rev().find_map(|f| f.input_to_frame_ms);
    let cache_sum = snap.cache_summary();
    let budget_ms = dur_ms(lat.budget());
    let resolved_ceil = if ceil_ms.is_finite() && ceil_ms >= budget_ms as f32 {
        ceil_ms
    } else {
        BASE_CEIL_MS.max((budget_ms as f32) * 1.6)
    };
    WindowMetrics {
        revision,
        capture: snap.capture(),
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

/// Primary OS memory metric chosen apples-to-apples for the current platform/sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PrimaryMemoryKind {
    /// macOS `ri_phys_footprint`, paired strictly with `footprint_peak`.
    Footprint,
    /// Windows `PrivateWorkingSetSize` (`PROCESS_MEMORY_COUNTERS_EX2`), with explicit RSS peak.
    PrivateWs,
    /// Resident working set (`VmRSS` / `WorkingSetSize`), paired strictly with `resident_peak`.
    Rss,
}

/// Apples-to-apples primary and secondary memory pairing derived from one [`MemoryPoint`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrimaryMemory {
    pub kind: PrimaryMemoryKind,
    pub label: &'static str,
    pub bytes: Option<u64>,
    pub peak_label: &'static str,
    pub peak_bytes: Option<u64>,
    pub rss_bytes: Option<u64>,
    pub shared_bytes: Option<u64>,
    pub commit_bytes: Option<u64>,
    pub anon_bytes: Option<u64>,
    pub heap_bytes: Option<i64>,
    pub secondary_label: &'static str,
    pub secondary_bytes: Option<u64>,
}

/// Resolves the primary resident memory metric and matching peak for `sample`.
pub fn primary_memory(sample: &MemoryPoint, is_windows: bool) -> PrimaryMemory {
    if let Some(fp) = sample.footprint_bytes {
        return PrimaryMemory {
            kind: PrimaryMemoryKind::Footprint,
            label: "Footprint",
            bytes: Some(fp),
            peak_label: "Peak",
            peak_bytes: sample.footprint_peak_bytes,
            rss_bytes: sample.resident_bytes,
            shared_bytes: None,
            commit_bytes: None,
            anon_bytes: None,
            heap_bytes: sample.heap_live_bytes,
            secondary_label: "RSS",
            secondary_bytes: sample.resident_bytes,
        };
    }
    if is_windows && let Some(anon) = sample.anonymous_resident_bytes {
        let shared = sample
            .resident_bytes
            .filter(|&r| r >= anon)
            .map(|r| r - anon);
        return PrimaryMemory {
            kind: PrimaryMemoryKind::PrivateWs,
            label: "Private WS",
            bytes: Some(anon),
            peak_label: "RSS peak",
            peak_bytes: sample.resident_peak_bytes,
            rss_bytes: sample.resident_bytes,
            shared_bytes: shared,
            commit_bytes: sample.private_commit_bytes,
            anon_bytes: Some(anon),
            heap_bytes: sample.heap_live_bytes,
            secondary_label: "RSS",
            secondary_bytes: sample.resident_bytes,
        };
    }
    let (secondary_label, secondary_bytes) = if sample.private_commit_bytes.is_some() {
        ("Commit", sample.private_commit_bytes)
    } else if sample.anonymous_resident_bytes.is_some() {
        ("Anon RSS", sample.anonymous_resident_bytes)
    } else {
        ("Commit", None)
    };
    PrimaryMemory {
        kind: PrimaryMemoryKind::Rss,
        label: "RSS",
        bytes: sample.resident_bytes,
        peak_label: "Peak",
        peak_bytes: sample.resident_peak_bytes,
        rss_bytes: sample.resident_bytes,
        shared_bytes: None,
        commit_bytes: sample.private_commit_bytes,
        anon_bytes: sample.anonymous_resident_bytes,
        heap_bytes: sample.heap_live_bytes,
        secondary_label,
        secondary_bytes,
    }
}

/// Proportional breakdown between counted live heap bytes and remaining primary memory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MemoryBreakdown {
    pub primary_bytes: u64,
    pub heap_bytes: u64,
    pub non_heap_bytes: u64,
    pub heap_pct: u32,
    pub overhead_pct: u32,
    pub heap_frac: f32,
}

/// Returns a proportional live-heap breakdown when `0 <= heap <= primary` and `primary > 0`.
pub fn memory_breakdown(pm: &PrimaryMemory) -> Option<MemoryBreakdown> {
    let primary_bytes = pm.bytes.filter(|&b| b > 0)?;
    let raw_heap = pm.heap_bytes?;
    let heap_bytes = u64::try_from(raw_heap).ok()?;
    if heap_bytes > primary_bytes {
        return None;
    }
    let non_heap_bytes = primary_bytes - heap_bytes;
    let frac = (heap_bytes as f64) / (primary_bytes as f64);
    let heap_pct = (frac * 100.0).round().clamp(0.0, 100.0) as u32;
    Some(MemoryBreakdown {
        primary_bytes,
        heap_bytes,
        non_heap_bytes,
        heap_pct,
        overhead_pct: 100 - heap_pct,
        heap_frac: frac as f32,
    })
}

/// Returns `true` when counted live heap exceeds resident primary memory (trimmed/paged out).
#[inline]
pub fn is_heap_exceeding_primary(pm: &PrimaryMemory) -> bool {
    match (pm.bytes, pm.heap_bytes) {
        (Some(primary), Some(heap)) if heap >= 0 => (heap as u64) > primary,
        _ => false,
    }
}
