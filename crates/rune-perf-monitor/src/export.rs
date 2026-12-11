//! Privacy-safe versioned columnar JSON capture exporter (`rune.perf.v1`).

use std::cmp::Ordering;
use std::io::{self, Write};
use std::time::Duration;

use rune::render::residency::{LayerSurfacePools, ResidencySample};
use rune::time::Instant;
use rune_perf::live::{BinRange, BudgetVerdict, CacheCounts, Quantile, RssTrend};

use crate::activity::Activity;
use crate::export_ring::{
    EXPORT_FLAG_BREACH, EXPORT_FLAG_HAS_ALLOC, EXPORT_FLAG_SATURATED, EXPORT_FLAG_STAGE_VALID,
    ExportFrame, ExportFrameParts, intern_top_system_into, opt_dur_to_us,
};
use crate::fast_paths::FastPathsReport;
use crate::monitor::{Capture, FrameSample, WindowMonitor};
use crate::process::ProcessHistory;
use crate::spans::{
    EXPORT_TOP_SPANS, HostSpanEntry, HostSpanTable, nanos_to_us_round, nanos_to_us_round_u64,
};
use crate::stages::{EXPORT_STAGE_COUNT, KNOWN_STAGES, stage_name};

/// Versioned schema identifier written to the top-level `"schema"` JSON property.
pub const EXPORT_SCHEMA_VERSION: &str = "rune.perf.v1";

const MAX_SPIKES: usize = 16;
const TOP_SYSTEMS_LIMIT: usize = 8;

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
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TopHostSpan {
    pub(crate) stage_idx: u8,
    pub(crate) span_id: u8,
    pub(crate) total_us: u64,
    pub(crate) max_us: u32,
    pub(crate) breach_total_us: u64,
    pub(crate) count: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TopSystem {
    pub(crate) name: &'static str,
    pub(crate) total_us: u64,
    pub(crate) max_us: u32,
    pub(crate) count: u32,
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
    /// Populated from `procwatch::Usage::anonymous_resident`: Linux `RssAnon` bytes and Windows
    /// `PrivateWorkingSetSize` bytes (when `PROCESS_MEMORY_COUNTERS_EX2` is available); `None`
    /// (serialized as JSON `null`) where unavailable (macOS, Android, iOS, `wasm32`, and older
    /// Windows builds).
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
    pub(crate) memo_cache: CacheCounts,
    pub(crate) paint_cache: CacheCounts,
    pub(crate) app_cache: CacheCounts,
    pub(crate) ring: RingSummary,
    pub(crate) top_host_spans: Box<[TopHostSpan]>,
    pub(crate) top_systems: Box<[TopSystem]>,
    pub(crate) top_system_names: Box<[&'static str]>,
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
    /// Returns the schema version string (`"rune.perf.v1"`).
    pub const fn schema(&self) -> &'static str {
        EXPORT_SCHEMA_VERSION
    }
    /// Number of retained frames included in this export.
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }
    /// Number of deduplicated expanded spike entries included in this export.
    pub fn spike_count(&self) -> usize {
        self.spikes.len()
    }
    /// Number of process memory rows included in this export.
    pub fn memory_sample_count(&self) -> usize {
        self.memory_rows.len()
    }
    /// Optional per-subsystem byte counts exported under `memory.breakdown` (omitted from JSON
    /// when empty). Keys are compile-time `&'static str` identifiers.
    pub fn memory_breakdown(&self) -> &[(&'static str, u64)] {
        &self.memory_breakdown
    }
    /// Optional per-window CPU/GPU resource residency snapshot exported under `memory.residency`
    /// (kept strictly separate from `memory.breakdown` and `heapLive`).
    pub fn residency(&self) -> Option<rune::render::WindowResidency> {
        self.residency
    }
    /// Optional `LayerSurfaces` breakdown by allocation class exported under
    /// `memory.residency.layerPools` (written only beside a [`Self::residency`] snapshot).
    pub fn layer_pools(&self) -> Option<LayerSurfacePools> {
        self.layer_pools.as_deref().copied()
    }
    /// Optional per-window cumulative fast-path and blocker interval aggregate exported under
    /// `fastPaths` (omitted from JSON when `None`).
    pub fn fast_paths(&self) -> Option<FastPathsReport> {
        self.fast_paths.as_deref().copied()
    }

    /// Attaches a per-window fast-path interval aggregate to `fastPaths`.
    pub fn with_fast_paths(mut self, report: FastPathsReport) -> Self {
        self.fast_paths = Some(Box::new(report));
        self
    }

    /// Sets or clears the optional `fastPaths` interval aggregate on this export.
    pub fn set_fast_paths(&mut self, report: Option<FastPathsReport>) {
        self.fast_paths = report.map(Box::new);
    }

    /// Optional hardware GPU adapter, driver, and swapchain metadata exported under `meta.gpu`
    /// (omitted from JSON when `None`).
    pub fn gpu_meta(&self) -> Option<&rune::GpuMeta> {
        self.gpu.as_deref()
    }

    /// Attaches hardware GPU adapter, driver, and swapchain metadata to `meta.gpu`.
    pub fn with_gpu_meta(mut self, gpu: rune::GpuMeta) -> Self {
        self.gpu = Some(Box::new(gpu));
        self
    }

    /// Sets or clears the optional `meta.gpu` hardware metadata on this export.
    pub fn set_gpu_meta(&mut self, gpu: Option<rune::GpuMeta>) {
        self.gpu = gpu.map(Box::new);
    }

    /// Attaches a per-window CPU/GPU resource residency snapshot to `memory.residency`.
    /// Logical GPU bytes stay separated from Rust heap (`memory.breakdown` / `heapLive`) and OS
    /// process memory columns.
    pub fn with_residency(mut self, snapshot: rune::render::WindowResidency) -> Self {
        self.residency = Some(snapshot);
        self
    }

    /// Sets or clears the `memory.residency` snapshot on this export.
    pub fn set_residency(&mut self, snapshot: Option<rune::render::WindowResidency>) {
        self.residency = snapshot;
    }

    /// Sets or clears the `LayerSurfaces` breakdown written under `memory.residency.layerPools`.
    ///
    /// `Some` writes each nonzero class in canonical slot order; an all-zero breakdown writes
    /// `{}` (measured zero). `None` leaves `layerPools` out, so the export stays byte-identical
    /// to one without a breakdown. The breakdown is written only beside a [`Self::with_residency`]
    /// snapshot and must come from the same walk; prefer [`Self::with_residency_sample`].
    pub fn with_layer_pools(mut self, pools: Option<LayerSurfacePools>) -> Self {
        self.set_layer_pools(pools);
        self
    }

    /// Sets or clears the `memory.residency.layerPools` breakdown on this export.
    pub fn set_layer_pools(&mut self, pools: Option<LayerSurfacePools>) {
        self.layer_pools = pools.map(Box::new);
    }

    /// Attaches one residency publication: its owner totals to `memory.residency` and its
    /// optional `LayerSurfaces` breakdown to `memory.residency.layerPools`, so both describe the
    /// same walk. An owner-only sample clears any earlier breakdown.
    pub fn with_residency_sample(mut self, sample: ResidencySample) -> Self {
        self.residency = Some(sample.residency());
        self.set_layer_pools(sample.layer_pools());
        self
    }

    /// Merges caller-supplied per-subsystem byte counts into `memory.breakdown` (updating in place
    /// on duplicate keys and sorting largest first). Keys supplied here are treated as manual rows
    /// and preserved across subsequent [`Self::with_procwatch_gauges`] refreshes unless overwritten
    /// by a positive gauge of the same name.
    ///
    /// Keys must be compile-time constant identifiers — never leaked runtime strings, file paths,
    /// URLs, session IDs, or user text.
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

    /// Replaces `memory.breakdown` with `entries` (last value wins on duplicate keys, sorted
    /// largest first). Passing an empty iterator clears the breakdown so JSON omits it.
    ///
    /// Keys must be compile-time constant identifiers — never leaked runtime strings, file paths,
    /// URLs, session IDs, or user text.
    pub fn set_memory_breakdown(&mut self, entries: impl IntoIterator<Item = (&'static str, u64)>) {
        self.memory_breakdown.clear();
        self.procwatch_keys.clear();
        for (name, bytes) in entries {
            upsert_breakdown(&mut self.memory_breakdown, name, bytes);
        }
        sort_breakdown(&mut self.memory_breakdown);
    }

    /// Refreshes the `procwatch` gauge entries in `memory.breakdown` from the current positive
    /// [`procwatch::gauges`] snapshot: prior gauge rows that dropped to zero are removed, while
    /// caller-supplied manual keys are preserved.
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

    /// Serializes this capture snapshot as strictly valid RFC 8259 JSON into `out`.
    pub fn write_json(&self, out: &mut impl Write) -> io::Result<()> {
        crate::json_fmt::write_capture_json(self, out)
    }

    /// Serializes this capture snapshot to an owned JSON `String`.
    pub fn to_json_string(&self) -> String {
        let mut buf = Vec::with_capacity(4_096 + self.frames.len().saturating_mul(96));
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
    let ring = RingSummary {
        retained: frames.len(),
        capacity: ring_ref.map_or(cfg.export_capacity, |r| r.capacity()),
        span_us: compute_span_us(&frames),
        outcome_counts: ring_ref.map_or([0; 3], |r| r.outcome_counts()),
        omitted_quiet_attempts: ring_ref.map_or(0, |r| r.omitted_quiet_attempts()),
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
    );
    let (memory_rows, memory_primary, slope_rss_bytes_per_sec, last_rest_reclaim) =
        build_memory(process, epoch, frozen_at);
    let memory_breakdown = monitor
        .frozen_gauges()
        .map_or_else(gauge_breakdown, |frozen| frozen.to_vec());
    let procwatch_keys = memory_breakdown.iter().map(|(k, _)| *k).collect();
    let top_systems = aggregate_top_systems(&frames, &top_system_names);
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
        memo_cache: caches.memo,
        paint_cache: caches.paint,
        app_cache: monitor.total_app_cache(),
        ring,
        top_host_spans: aggregate_top_host_spans(&frames),
        top_systems,
        top_system_names: top_system_names.into_boxed_slice(),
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
        memory_rows,
        frames: frames.into_boxed_slice(),
    }
}

fn dur_us(d: Duration) -> u64 {
    nanos_to_us_round_u64(d.as_nanos())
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

/// Keeps the `k` best entries of `acc` under `cmp`, sorted best first.
fn top_k<T>(mut acc: Vec<T>, k: usize, cmp: impl Fn(&T, &T) -> Ordering + Copy) -> Box<[T]> {
    if acc.len() > k {
        acc.select_nth_unstable_by(k - 1, cmp);
        acc.truncate(k);
    }
    acc.sort_unstable_by(cmp);
    acc.into_boxed_slice()
}

fn aggregate_top_host_spans(frames: &[ExportFrame]) -> Box<[TopHostSpan]> {
    let mut acc: Vec<TopHostSpan> = Vec::new();
    for f in frames.iter().filter(|f| f.host_valid()) {
        for entry in f.host_spans_iter() {
            let us = u64::from(entry.us);
            let breach_us = if f.is_breach() { us } else { 0 };
            if let Some(ex) = acc
                .iter_mut()
                .find(|t| t.stage_idx == entry.stage_idx && t.span_id == entry.span_id)
            {
                ex.total_us = ex.total_us.saturating_add(us);
                ex.max_us = ex.max_us.max(entry.us);
                ex.breach_total_us = ex.breach_total_us.saturating_add(breach_us);
                ex.count = ex.count.saturating_add(1);
            } else {
                acc.push(TopHostSpan {
                    stage_idx: entry.stage_idx,
                    span_id: entry.span_id,
                    total_us: us,
                    max_us: entry.us,
                    breach_total_us: breach_us,
                    count: 1,
                });
            }
        }
    }
    top_k(acc, EXPORT_TOP_SPANS, |a, b| {
        b.total_us
            .cmp(&a.total_us)
            .then_with(|| b.max_us.cmp(&a.max_us))
            .then_with(|| b.breach_total_us.cmp(&a.breach_total_us))
            .then_with(|| (a.stage_idx, a.span_id).cmp(&(b.stage_idx, b.span_id)))
    })
}

fn aggregate_top_systems(frames: &[ExportFrame], top_system_names: &[&'static str]) -> Box<[TopSystem]> {
    let mut acc: Vec<TopSystem> = Vec::new();
    for f in frames {
        let Some(name) = f.top_system_from(top_system_names).filter(|_| f.host_valid()) else {
            continue;
        };
        let top_us = f.top_system_us();
        if let Some(ex) = acc.iter_mut().find(|s| s.name == name) {
            ex.total_us = ex.total_us.saturating_add(u64::from(top_us));
            ex.max_us = ex.max_us.max(top_us);
            ex.count = ex.count.saturating_add(1);
        } else {
            acc.push(TopSystem {
                name,
                total_us: u64::from(top_us),
                max_us: top_us,
                count: 1,
            });
        }
    }
    top_k(acc, TOP_SYSTEMS_LIMIT, |a, b| {
        b.max_us
            .cmp(&a.max_us)
            .then_with(|| b.total_us.cmp(&a.total_us))
            .then_with(|| a.name.cmp(b.name))
    })
}

fn export_frame_from_sample(
    sample: &FrameSample,
    epoch: Option<Instant>,
    budget: Duration,
) -> ExportFrame {
    let at_us = epoch.map_or(0, |e| dur_us(sample.at.saturating_duration_since(e)));
    let mut stages_us = [0u32; EXPORT_STAGE_COUNT];
    let mut flags = 0;
    let mut saturated = false;
    if sample.work.is_some_and(|w| w >= budget) {
        flags |= EXPORT_FLAG_BREACH;
    }
    let (ui_alloc_bytes, ui_alloc_count) = match sample.ui_alloc {
        Some(a) => {
            flags |= EXPORT_FLAG_HAS_ALLOC;
            if a.requests > u64::from(u32::MAX) {
                saturated = true;
            }
            (a.bytes, a.requests.min(u64::from(u32::MAX)) as u32)
        }
        None => (0, 0),
    };
    let pacing_us = if let Some(st) = sample.stages {
        flags |= EXPORT_FLAG_STAGE_VALID;
        if st.other_ns() == u32::MAX || st.known_ns().contains(&u32::MAX) {
            saturated = true;
        }
        for (dst, &ns) in stages_us[..KNOWN_STAGES].iter_mut().zip(st.known_ns().iter()) {
            *dst = nanos_to_us_round(u128::from(ns));
        }
        stages_us[KNOWN_STAGES] = nanos_to_us_round(u128::from(st.other_ns()));
        nanos_to_us_round(st.pacing_calls().as_nanos())
    } else {
        0
    };
    let work_us = opt_dur_to_us(sample.work, &mut saturated);
    let input_to_frame_us = opt_dur_to_us(sample.input_to_frame, &mut saturated);
    if saturated {
        flags |= EXPORT_FLAG_SATURATED;
    }
    ExportFrame::from_parts(ExportFrameParts {
        seq: sample.seq,
        at_us,
        outcome: rune::FrameOutcome::Drawn,
        work_us,
        pacing_us,
        input_to_frame_us,
        poll_count: 0,
        flags,
        ui_alloc_bytes,
        ui_alloc_count,
        stages_us,
        host_spans: [HostSpanEntry::default(); EXPORT_TOP_SPANS],
        host_span_len: 0,
        omitted_host_us: 0,
        runtime_uninstrumented_us: 0,
        top_system_idx: 0,
        top_system_us: 0,
        gpu_us: None,
        draw_calls: 0,
        render_passes: 0,
        damage_pct: None,
    })
}

#[inline]
fn spike_better(a: &ExportFrame, b: &ExportFrame) -> bool {
    a.work_us() > b.work_us() || (a.work_us() == b.work_us() && a.seq > b.seq)
}

/// Inserts `cand` into bounded top-`MAX_SPIKES` list in `O(MAX_SPIKES)` time, deduplicating by `seq`.
/// With `pin_last`, a candidate ranked below a full list replaces the final slot instead.
fn insert_spike(spikes: &mut Vec<ExportFrame>, cand: ExportFrame, pin_last: bool) {
    if let Some(ex) = spikes.iter_mut().find(|s| s.seq == cand.seq) {
        if !ex.host_valid() && cand.host_valid() {
            *ex = cand;
        }
        return;
    }
    let pos = spikes
        .iter()
        .position(|s| spike_better(&cand, s))
        .unwrap_or(spikes.len());
    if pos >= MAX_SPIKES {
        if pin_last && spikes.len() == MAX_SPIKES {
            spikes[MAX_SPIKES - 1] = cand;
        }
        return;
    }
    if spikes.len() == MAX_SPIKES {
        spikes.pop();
    }
    spikes.insert(pos, cand);
}

fn collect_spikes<'a>(
    frames: &[ExportFrame],
    recent_breaches: impl Iterator<Item = &'a FrameSample>,
    held_peak: Option<&'a FrameSample>,
    held_peak_export: Option<(ExportFrame, Option<&'static str>)>,
    epoch: Option<Instant>,
    budget: Duration,
    top_system_names: &mut Vec<&'static str>,
) -> Box<[ExportFrame]> {
    let mut spikes = Vec::with_capacity(MAX_SPIKES);
    for f in frames.iter().rev().filter(|f| f.is_breach()) {
        insert_spike(&mut spikes, *f, false);
    }
    let find = |seq: u64| frames.iter().rev().find(|f| f.seq == seq).copied();
    let from_sample = |s: &FrameSample| export_frame_from_sample(s, epoch, budget);
    for sample in recent_breaches {
        let cand = find(sample.seq).unwrap_or_else(|| from_sample(sample));
        insert_spike(&mut spikes, cand, false);
    }
    if let Some(peak) = held_peak {
        let peak_frame = held_peak_export
            .filter(|(f, _)| f.seq == peak.seq)
            .map(|(mut f, sys)| {
                let mut sat = false;
                let idx = intern_top_system_into(top_system_names, sys, &mut sat);
                f.set_top_system_idx(idx, sat);
                f
            })
            .or_else(|| find(peak.seq))
            .unwrap_or_else(|| from_sample(peak));
        // Pin active heldPeak in the final slot so it never disappears behind 16 older spikes.
        insert_spike(&mut spikes, peak_frame, true);
    }
    spikes.into_boxed_slice()
}

fn signed_relative_us(at: Instant, origin: Instant) -> i128 {
    // One side always saturates to zero, so the difference carries the sign.
    let us = |a: Instant, b: Instant| i128::from(dur_us(a.saturating_duration_since(b)));
    us(at, origin) - us(origin, at)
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
    let mut frozen_trend =
        frozen_at.map(|_| RssTrend::new(Duration::from_secs(30), Duration::from_secs(2)));

    for s in hist.export_samples() {
        if frozen_at.is_some_and(|limit| s.at > limit) {
            continue;
        }
        let first = *first_sample_at.get_or_insert(s.at);
        let origin = monitor_epoch.unwrap_or(first);
        has_footprint |= s.usage.footprint.is_some();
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
    let primary = if has_footprint { "footprint" } else { "rss" };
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
    assert!(std::mem::size_of::<RingSummary>() <= 64);
    assert!(std::mem::size_of::<MemoryRow>() <= 128);
};
