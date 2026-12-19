//! Privacy-safe versioned columnar JSON capture exporter (`rune.perf.v1`).

use std::io::{self, Write};
use std::time::Duration;

use rune::render::residency::{LayerSurfacePools, ResidencySample};
use rune::time::Instant;
use rune_perf::live::{BinRange, BudgetVerdict, CacheCounts, Quantile, RssTrend};

use crate::activity::Activity;
use crate::export_ring::{ExportFrame, ExportRing, GateSkipCounts};
use crate::fast_paths::FastPathsReport;
use crate::monitor::{Capture, WindowMonitor};
use crate::process::ProcessHistory;
use crate::spans::{HostSpanTable, nanos_to_us_round_u64};
use crate::stages::stage_name;

mod spikes;

pub(crate) use spikes::{TopHostSpan, TopSystem};
use spikes::{aggregate_top_host_spans, aggregate_top_systems, collect_spikes};

/// Versioned schema identifier written to the top-level `"schema"` JSON property.
pub const EXPORT_SCHEMA_VERSION: &str = "rune.perf.v1";

/// Allowlisted capture metadata composed of trusted, caller-supplied static identifiers and numeric
/// dimensions.
///
/// String fields are exported verbatim in capture JSON; callers must supply compile-time constant
/// identifiers and never pass leaked runtime strings, file paths, PIDs, session IDs, hostnames,
/// URLs, prompts, or hashes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExportMeta {
    pub app: &'static str,
    pub app_version: &'static str,
    pub channel: &'static str,
    pub os: &'static str,
    pub arch: &'static str,
    pub route_kind: &'static str,
    pub window_kind: &'static str,
    pub theme: &'static str,
    /// Optional UTC wall-clock timestamp in Unix epoch milliseconds (formatted as 4-digit-year
    /// RFC 3339 UTC, or `null` if outside `0000..=9999`).
    pub exported_at_ms: Option<u64>,
    pub display_hz: Option<f32>,
    pub scale_factor: f32,
    pub viewport: [u32; 2],
    pub window_count: u16,
    pub tab_count: u16,
    pub running_plugin_count: u16,
    pub server_count: u16,
    /// Optional static application build commit identifier (omitted from JSON when `None`).
    pub app_commit: Option<&'static str>,
    /// Optional static Rune revision identifier (omitted from JSON when `None`).
    pub rune_commit: Option<&'static str>,
    /// Optional window focus state at export time (omitted from JSON when `None`).
    pub window_focused: Option<bool>,
    /// Optional maximum hardware display refresh rate in Hz (omitted from JSON when `None`).
    pub display_max_hz: Option<f32>,
    /// Optional static active pacing mode label (omitted from JSON when `None`).
    pub pacing_mode: Option<&'static str>,
    /// Optional active pacing frame-rate cap in Hz (omitted from JSON when `None`).
    pub pacing_cap: Option<u32>,
    /// Optional static active renderer label (omitted from JSON when `None`).
    pub renderer: Option<&'static str>,
}

impl Default for ExportMeta {
    fn default() -> Self {
        Self {
            app: "unknown",
            app_version: "0.0.0",
            channel: "unknown",
            os: "unknown",
            arch: "unknown",
            route_kind: "unknown",
            window_kind: "unknown",
            theme: "unknown",
            exported_at_ms: None,
            display_hz: None,
            scale_factor: 1.0,
            viewport: [0, 0],
            window_count: 0,
            tab_count: 0,
            running_plugin_count: 0,
            server_count: 0,
            app_commit: None,
            rune_commit: None,
            window_focused: None,
            display_max_hz: None,
            pacing_mode: None,
            pacing_cap: None,
            renderer: None,
        }
    }
}

impl ExportMeta {
    #[inline]
    pub const fn with_app_commit(mut self, commit: Option<&'static str>) -> Self {
        self.app_commit = commit;
        self
    }

    #[inline]
    pub const fn with_rune_commit(mut self, commit: Option<&'static str>) -> Self {
        self.rune_commit = commit;
        self
    }

    #[inline]
    pub const fn with_window_focused(mut self, focused: Option<bool>) -> Self {
        self.window_focused = focused;
        self
    }

    #[inline]
    pub const fn with_display_max_hz(mut self, max_hz: Option<f32>) -> Self {
        self.display_max_hz = max_hz;
        self
    }

    #[inline]
    pub const fn with_pacing_mode(mut self, mode: Option<&'static str>) -> Self {
        self.pacing_mode = mode;
        self
    }

    #[inline]
    pub const fn with_pacing_cap(mut self, cap: Option<u32>) -> Self {
        self.pacing_cap = cap;
        self
    }

    #[inline]
    pub const fn with_renderer(mut self, renderer: &'static str) -> Self {
        self.renderer = Some(renderer);
        self
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct MemoryRow {
    pub(crate) at_us_signed: i128,
    pub(crate) rss: Option<u64>,
    pub(crate) footprint: Option<u64>,
    pub(crate) commit: Option<u64>,
    pub(crate) heap_live: Option<i64>,
    pub(crate) rss_peak: Option<u64>,
    pub(crate) footprint_peak: Option<u64>,
    pub(crate) anon_rss: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RestReclaimExport {
    pub(crate) at_us_signed: i128,
    pub(crate) delta_bytes: i128,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RollingWindowSummary {
    pub(crate) samples: usize,
    pub(crate) breaches: usize,
    pub(crate) p50: Option<BinRange>,
    pub(crate) p95: Option<BinRange>,
    pub(crate) p99: Option<BinRange>,
    pub(crate) p995: Option<BinRange>,
    pub(crate) mean_us: Option<u64>,
    pub(crate) max_us: Option<u64>,
    pub(crate) input_to_frame_p95_us: Option<u64>,
    pub(crate) mean_alloc_bytes: Option<f64>,
    pub(crate) dominant_breach_stage: Option<&'static str>,
}

/// Exclusive UI-thread TLS allocation totals (`gross_bytes`, `net_bytes = alloc - dealloc`) for
/// one stage, accumulated across all attempted frames since the export ring started or cleared
/// (`summary.stageMemoryScope == "attempts"`, including omitted quiet attempts and wrapped frames).
/// Because counters are UI-thread TLS, cross-thread frees from worker threads can leave `net_bytes`
/// positive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StageMemoryRow {
    pub(crate) stage_idx: u8,
    pub(crate) gross_bytes: u64,
    pub(crate) net_bytes: i64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct GpuTimingSummary {
    pub(crate) samples: usize,
    pub(crate) mean_us: u64,
    pub(crate) p50_us: u32,
    pub(crate) p95_us: u32,
    pub(crate) max_us: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RingSummary {
    pub(crate) retained: usize,
    pub(crate) capacity: usize,
    pub(crate) span_us: u64,
    pub(crate) outcome_counts: [u64; 3],
    pub(crate) omitted_quiet_attempts: u64,
    pub(crate) omitted_unchanged: u64,
    pub(crate) omitted_skipped: u64,
    pub(crate) gate_skips: GateSkipCounts,
    pub(crate) memo_cache: CacheCounts,
    pub(crate) paint_cache: CacheCounts,
    pub(crate) host_unavailable_count: u64,
}

/// Owned, `Send + Sync + 'static` capture snapshot suitable for serialization off the UI thread.
#[derive(Clone, Debug)]
pub struct CaptureExport {
    pub(crate) meta: ExportMeta,
    pub(crate) gpu: Option<Box<rune::GpuMeta>>,
    pub(crate) gpu_summary: Option<GpuTimingSummary>,
    pub(crate) host_span_table: HostSpanTable,
    pub(crate) verdict: BudgetVerdict,
    pub(crate) capture_mode: Capture,
    pub(crate) activity: Activity,
    pub(crate) budget_us: u64,
    pub(crate) rolling: RollingWindowSummary,
    pub(crate) cache_window_samples: usize,
    pub(crate) memo_cache: CacheCounts,
    pub(crate) paint_cache: CacheCounts,
    pub(crate) app_cache: CacheCounts,
    pub(crate) ring: RingSummary,
    pub(crate) top_host_spans: Box<[TopHostSpan]>,
    pub(crate) top_systems: Box<[TopSystem]>,
    /// Cumulative across all attempted frames since ring start/clear (`stageMemoryScope: "attempts"`).
    pub(crate) stage_memory: Box<[StageMemoryRow]>,
    pub(crate) top_system_names: Box<[&'static str]>,
    pub(crate) whole_reason_names: Box<[&'static str]>,
    pub(crate) fast_paths: Option<Box<FastPathsReport>>,
    pub(crate) spikes: Box<[ExportFrame]>,
    pub(crate) process_status: &'static str,
    pub(crate) memory_primary: &'static str,
    pub(crate) slope_rss_bytes_per_sec: Option<f64>,
    pub(crate) last_rest_reclaim: Option<RestReclaimExport>,
    pub(crate) memory_breakdown: Vec<(&'static str, u64)>,
    pub(crate) procwatch_keys: Vec<&'static str>,
    pub(crate) residency: Option<rune::render::WindowResidency>,
    /// Boxed: 9 classes of `OwnerResidency` would add 432 B to every export.
    pub(crate) layer_pools: Option<Box<LayerSurfacePools>>,
    /// Boxed: export-time macOS `phys_footprint` VM + libmalloc breakdown (`None` on non-macOS).
    pub(crate) macos_footprint: Option<Box<procwatch::MacosFootprint>>,
    pub(crate) memory_rows: Box<[MemoryRow]>,
    pub(crate) frames: Box<[ExportFrame]>,
}

/// Snapshots every registered [`procwatch::Gauge`] with a positive byte count, summing multiple
/// gauges that share the same static name, ordered largest first (ties broken ascending by key).
/// Keys are compile-time `&'static str` identifiers.
pub fn gauge_breakdown() -> Vec<(&'static str, u64)> {
    let raw = procwatch::gauges();
    let mut summed: Vec<(&'static str, i128)> = Vec::with_capacity(raw.len());
    for (name, bytes) in raw {
        match summed.iter_mut().find(|(k, _)| *k == name) {
            Some(existing) => existing.1 += i128::from(bytes),
            None => summed.push((name, i128::from(bytes))),
        }
    }
    let mut rows: Vec<(&'static str, u64)> = summed
        .into_iter()
        .filter(|&(_, total)| total > 0)
        .map(|(name, total)| (name, u64::try_from(total).unwrap_or(u64::MAX)))
        .collect();
    sort_breakdown(&mut rows);
    rows
}

fn sort_breakdown(rows: &mut [(&'static str, u64)]) {
    rows.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
}

fn upsert_breakdown(target: &mut Vec<(&'static str, u64)>, name: &'static str, bytes: u64) {
    match target.iter_mut().find(|(k, _)| *k == name) {
        Some(existing) => existing.1 = bytes,
        None => target.push((name, bytes)),
    }
}

impl CaptureExport {
    pub const fn schema(&self) -> &'static str {
        EXPORT_SCHEMA_VERSION
    }
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }
    pub fn spike_count(&self) -> usize {
        self.spikes.len()
    }
    pub fn memory_sample_count(&self) -> usize {
        self.memory_rows.len()
    }
    pub fn memory_breakdown(&self) -> &[(&'static str, u64)] {
        &self.memory_breakdown
    }
    pub fn residency(&self) -> Option<rune::render::WindowResidency> {
        self.residency
    }
    pub fn layer_pools(&self) -> Option<LayerSurfacePools> {
        self.layer_pools.as_deref().copied()
    }
    pub fn fast_paths(&self) -> Option<FastPathsReport> {
        self.fast_paths.as_deref().copied()
    }

    pub fn with_fast_paths(mut self, report: FastPathsReport) -> Self {
        self.fast_paths = Some(Box::new(report));
        self
    }

    pub fn set_fast_paths(&mut self, report: Option<FastPathsReport>) {
        self.fast_paths = report.map(Box::new);
    }

    pub fn gpu_meta(&self) -> Option<&rune::GpuMeta> {
        self.gpu.as_deref()
    }

    pub fn with_gpu_meta(mut self, gpu: rune::GpuMeta) -> Self {
        self.gpu = Some(Box::new(gpu));
        self
    }

    pub fn set_gpu_meta(&mut self, gpu: Option<rune::GpuMeta>) {
        self.gpu = gpu.map(Box::new);
    }

    pub fn with_residency(mut self, snapshot: rune::render::WindowResidency) -> Self {
        self.residency = Some(snapshot);
        self
    }

    pub fn set_residency(&mut self, snapshot: Option<rune::render::WindowResidency>) {
        self.residency = snapshot;
    }

    pub fn with_layer_pools(mut self, pools: Option<LayerSurfacePools>) -> Self {
        self.set_layer_pools(pools);
        self
    }

    pub fn set_layer_pools(&mut self, pools: Option<LayerSurfacePools>) {
        self.layer_pools = pools.map(Box::new);
    }

    pub fn with_residency_sample(mut self, sample: ResidencySample) -> Self {
        self.residency = Some(sample.residency());
        self.set_layer_pools(sample.layer_pools());
        self
    }

    pub fn macos_footprint(&self) -> Option<procwatch::MacosFootprint> {
        self.macos_footprint.as_deref().copied()
    }

    pub fn with_macos_footprint(mut self, footprint: Option<procwatch::MacosFootprint>) -> Self {
        self.set_macos_footprint(footprint);
        self
    }

    pub fn set_macos_footprint(&mut self, footprint: Option<procwatch::MacosFootprint>) {
        self.macos_footprint = footprint.map(Box::new);
    }

    /// Attaches the O(1) Metal driver allocation counter (`-[MTLDevice currentAllocatedSize]`)
    /// to an existing [`procwatch::MacosFootprint`] snapshot (no-op when `macos_footprint` is
    /// `None`).
    pub fn with_metal_driver_allocated_bytes(mut self, bytes: u64) -> Self {
        if let Some(fp) = self.macos_footprint.as_deref_mut() {
            fp.metal_driver_allocated_bytes = Some(bytes);
        }
        self
    }

    pub fn with_memory_breakdown(
        mut self,
        entries: impl IntoIterator<Item = (&'static str, u64)>,
    ) -> Self {
        for (name, bytes) in entries {
            self.procwatch_keys.retain(|k| *k != name);
            upsert_breakdown(&mut self.memory_breakdown, name, bytes);
        }
        sort_breakdown(&mut self.memory_breakdown);
        self
    }

    pub fn set_memory_breakdown(&mut self, entries: impl IntoIterator<Item = (&'static str, u64)>) {
        self.memory_breakdown.clear();
        self.procwatch_keys.clear();
        for (name, bytes) in entries {
            upsert_breakdown(&mut self.memory_breakdown, name, bytes);
        }
        sort_breakdown(&mut self.memory_breakdown);
    }

    pub fn with_procwatch_gauges(mut self) -> Self {
        self.memory_breakdown
            .retain(|(k, _)| !self.procwatch_keys.contains(k));
        self.procwatch_keys.clear();
        let gauges = gauge_breakdown();
        self.procwatch_keys.reserve(gauges.len());
        for (name, bytes) in gauges {
            upsert_breakdown(&mut self.memory_breakdown, name, bytes);
            self.procwatch_keys.push(name);
        }
        sort_breakdown(&mut self.memory_breakdown);
        self
    }

    pub fn write_json(&self, out: &mut impl Write) -> io::Result<()> {
        crate::json_fmt::write_capture_json(self, out)
    }

    pub fn to_json_string(&self) -> String {
        let mut buf = Vec::with_capacity(4_096 + self.frames.len().saturating_mul(112));
        if self.write_json(&mut buf).is_err() {
            return String::new();
        }
        String::from_utf8(buf).unwrap_or_default()
    }
}

pub(crate) fn build_export(
    monitor: &WindowMonitor,
    eval_at: Instant,
    meta: ExportMeta,
    process: Option<&ProcessHistory>,
    process_status: &'static str,
) -> CaptureExport {
    let snap = monitor.snapshot(eval_at);
    let latency = snap.latency();
    let cfg = monitor.config_ref();
    let epoch = monitor.epoch();
    let frozen_at = monitor.frozen_at();

    let rolling = RollingWindowSummary {
        samples: latency.len(),
        breaches: latency.breaches(),
        p50: latency.quantile(Quantile::P50),
        p95: latency.quantile(Quantile::P95),
        p99: latency.quantile(Quantile::P99),
        p995: latency.quantile(Quantile::P995),
        mean_us: latency.mean().map(dur_us),
        max_us: latency.max().map(dur_us),
        input_to_frame_p95_us: monitor.input_to_frame_p95().map(dur_us),
        mean_alloc_bytes: monitor.mean_alloc_bytes(),
        dominant_breach_stage: snap.dominant_breach_stage().map(stage_name),
    };

    let caches = snap.cache_summary();
    let ring_ref = monitor.export_ring_ref();
    let frames = ring_ref.map_or_else(Vec::new, |r| r.copy_to_vec());
    let mut top_system_names: Vec<&'static str> =
        ring_ref.map_or_else(Vec::new, |r| r.top_systems().to_vec());
    let mut whole_reason_names: Vec<&'static str> =
        ring_ref.map_or_else(Vec::new, |r| r.whole_reasons().to_vec());
    let ring = RingSummary {
        retained: frames.len(),
        capacity: ring_ref.map_or(cfg.export_capacity, |r| r.capacity()),
        span_us: compute_span_us(&frames),
        outcome_counts: ring_ref.map_or([0; 3], |r| r.outcome_counts()),
        omitted_quiet_attempts: ring_ref.map_or(0, |r| r.omitted_quiet_attempts()),
        omitted_unchanged: ring_ref.map_or(0, |r| r.omitted_unchanged()),
        omitted_skipped: ring_ref.map_or(0, |r| r.omitted_skipped()),
        gate_skips: monitor.export_gate_skips(),
        memo_cache: ring_ref.map_or_else(CacheCounts::default, |r| r.memo_cache()),
        paint_cache: ring_ref.map_or_else(CacheCounts::default, |r| r.paint_cache()),
        host_unavailable_count: ring_ref.map_or(0, |r| r.host_unavailable_count()),
    };

    let spikes = collect_spikes(
        &frames,
        snap.recent_breaches(),
        snap.held_peak(),
        monitor.held_peak_export(frozen_at.unwrap_or(eval_at)),
        epoch,
        cfg.work_budget,
        &mut top_system_names,
        &mut whole_reason_names,
    );
    let (memory_rows, memory_primary, slope_rss_bytes_per_sec, last_rest_reclaim) =
        build_memory(process, epoch, frozen_at);
    let memory_breakdown = monitor
        .frozen_gauges()
        .map_or_else(gauge_breakdown, |frozen| frozen.to_vec());
    let procwatch_keys = memory_breakdown.iter().map(|(k, _)| *k).collect();
    let top_systems = aggregate_top_systems(&frames, &top_system_names);
    let stage_memory = summarize_stage_memory(ring_ref.map(ExportRing::stage_alloc));
    let gpu_summary = summarize_gpu_us(&frames);

    CaptureExport {
        meta,
        gpu: monitor.gpu_meta().cloned().map(Box::new),
        gpu_summary,
        host_span_table: monitor.host_span_table(),
        verdict: snap.verdict(),
        capture_mode: snap.capture(),
        activity: snap.activity(),
        budget_us: dur_us(cfg.work_budget),
        rolling,
        cache_window_samples: monitor.stats_window_len(),
        memo_cache: caches.memo,
        paint_cache: caches.paint,
        app_cache: monitor.total_app_cache(),
        ring,
        top_host_spans: aggregate_top_host_spans(&frames),
        top_systems,
        stage_memory,
        top_system_names: top_system_names.into_boxed_slice(),
        whole_reason_names: whole_reason_names.into_boxed_slice(),
        fast_paths: snap.fast_paths().map(Box::new),
        spikes,
        process_status,
        memory_primary,
        slope_rss_bytes_per_sec,
        last_rest_reclaim,
        memory_breakdown,
        procwatch_keys,
        residency: None,
        layer_pools: None,
        macos_footprint: procwatch::macos_footprint().map(Box::new),
        memory_rows,
        frames: frames.into_boxed_slice(),
    }
}

pub(super) fn dur_us(d: Duration) -> u64 {
    nanos_to_us_round_u64(d.as_nanos())
}

fn summarize_stage_memory(alloc: Option<crate::stages::StageAlloc>) -> Box<[StageMemoryRow]> {
    let Some(alloc) = alloc else {
        return Box::default();
    };
    let mut rows: Vec<StageMemoryRow> = Vec::new();
    for idx in 0..crate::stages::EXPORT_STAGE_COUNT {
        let (gross_bytes, net_bytes) = alloc.slot(idx);
        if gross_bytes != 0 || net_bytes != 0 {
            rows.push(StageMemoryRow {
                stage_idx: idx as u8,
                gross_bytes,
                net_bytes,
            });
        }
    }
    rows.sort_unstable_by(|a, b| {
        b.net_bytes
            .cmp(&a.net_bytes)
            .then_with(|| b.gross_bytes.cmp(&a.gross_bytes))
            .then_with(|| a.stage_idx.cmp(&b.stage_idx))
    });
    rows.into_boxed_slice()
}

fn summarize_gpu_us(frames: &[ExportFrame]) -> Option<GpuTimingSummary> {
    let mut vals: Vec<u32> = frames.iter().filter_map(ExportFrame::gpu_us).collect();
    if vals.is_empty() {
        return None;
    }
    vals.sort_unstable();
    let samples = vals.len();
    let sum: u64 = vals.iter().map(|&v| u64::from(v)).sum();
    let mean_us = (sum + (samples as u64) / 2) / (samples as u64);
    let p50_us = vals[(samples * 50).div_ceil(100).saturating_sub(1)];
    let p95_us = vals[(samples * 95).div_ceil(100).saturating_sub(1)];
    let max_us = vals[samples - 1];
    Some(GpuTimingSummary {
        samples,
        mean_us,
        p50_us,
        p95_us,
        max_us,
    })
}

fn compute_span_us(frames: &[ExportFrame]) -> u64 {
    let mut at = frames.iter().map(|f| f.at_us);
    let Some(first) = at.next() else { return 0 };
    let (min_at, max_at) = at.fold((first, first), |(lo, hi), a| (lo.min(a), hi.max(a)));
    max_at - min_at
}

fn signed_relative_us(at: Instant, origin: Instant) -> i128 {
    let us = |a: Instant, b: Instant| i128::from(dur_us(a.saturating_duration_since(b)));
    us(at, origin) - us(origin, at)
}

/// Selects `memory.primary` matching `ui::snapshot::primary_memory` without depending on the `ui`
/// feature: `footprint` first, then `anonRss` on Windows (`PrivateWorkingSetSize`), else `rss`.
pub(crate) const fn primary_memory_col(
    has_footprint: bool,
    has_anon_rss: bool,
    is_windows: bool,
) -> &'static str {
    if has_footprint {
        "footprint"
    } else if is_windows && has_anon_rss {
        "anonRss"
    } else {
        "rss"
    }
}

fn build_memory(
    process: Option<&ProcessHistory>,
    monitor_epoch: Option<Instant>,
    frozen_at: Option<Instant>,
) -> (
    Box<[MemoryRow]>,
    &'static str,
    Option<f64>,
    Option<RestReclaimExport>,
) {
    let Some(hist) = process else {
        return (Box::default(), "rss", None, None);
    };
    let mut rows = Vec::with_capacity(hist.export_sample_count());
    let mut first_sample_at: Option<Instant> = None;
    let mut has_footprint = false;
    let mut has_anon_rss = false;
    let mut frozen_trend =
        frozen_at.map(|_| RssTrend::new(Duration::from_secs(30), Duration::from_secs(2)));

    for s in hist.export_samples() {
        if frozen_at.is_some_and(|limit| s.at > limit) {
            continue;
        }
        let first = *first_sample_at.get_or_insert(s.at);
        let origin = monitor_epoch.unwrap_or(first);
        has_footprint |= s.usage.footprint.is_some();
        has_anon_rss |= s.usage.anonymous_resident.is_some();
        if let (Some(trend), Some(rss)) = (frozen_trend.as_mut(), s.usage.resident) {
            trend.push(s.at.saturating_duration_since(first), rss);
        }
        rows.push(MemoryRow {
            at_us_signed: signed_relative_us(s.at, origin),
            rss: s.usage.resident,
            footprint: s.usage.footprint,
            commit: s.usage.private_commit,
            heap_live: s.heap_live_bytes,
            rss_peak: s.usage.resident_peak,
            footprint_peak: s.usage.footprint_peak,
            anon_rss: s.usage.anonymous_resident,
        });
    }
    let primary = primary_memory_col(has_footprint, has_anon_rss, cfg!(target_os = "windows"));
    let reclaim_origin = monitor_epoch.or(first_sample_at);
    let slope = frozen_trend.map_or_else(|| hist.rss_bytes_per_second(), |t| t.bytes_per_second());
    let last_rest = hist
        .last_rest_reclaim()
        .filter(|r| frozen_at.is_none_or(|limit| r.at <= limit))
        .map(|r| RestReclaimExport {
            at_us_signed: reclaim_origin.map_or(0, |base| signed_relative_us(r.at, base)),
            delta_bytes: r.delta_bytes,
        });
    (rows.into_boxed_slice(), primary, slope, last_rest)
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<TopHostSpan>() <= 32);
    assert!(std::mem::size_of::<TopSystem>() <= 32);
    assert!(std::mem::size_of::<RestReclaimExport>() <= 32);
    assert!(std::mem::size_of::<GpuTimingSummary>() <= 32);
    assert!(std::mem::size_of::<RingSummary>() <= 160);
    assert!(std::mem::size_of::<MemoryRow>() <= 128);
};