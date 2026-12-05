//! Privacy-safe versioned columnar JSON capture exporter (`rune.perf.v1`).

use std::io::{self, Write};

use rune::time::Instant;
use rune_perf::live::{BinRange, BudgetVerdict, CacheCounts, Quantile};

use crate::activity::Activity;
use crate::export_ring::{EXPORT_FLAG_BREACH, EXPORT_FLAG_STAGE_VALID, ExportFrame};
use crate::monitor::{Capture, FrameSample, WindowMonitor};
use crate::process::ProcessHistory;
use crate::spans::{EXPORT_TOP_SPANS, HostSpanEntry, HostSpanTable, nanos_to_us_round, nanos_to_us_round_u64};
use crate::stages::{KNOWN_STAGES, stage_name};

/// Versioned schema identifier written to the top-level `"schema"` JSON property.
pub const EXPORT_SCHEMA_VERSION: &str = "rune.perf.v1";

const MAX_SPIKES: usize = 16;
const TOP_SYSTEMS_LIMIT: usize = 8;

/// Strict privacy-safe allowlisted capture metadata.
///
/// Only accepts static string literals, numbers, booleans, and dimensions — never arbitrary
/// runtime `String`s, file paths, PIDs, session IDs, hostnames, URLs, prompts, or hashes.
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
    /// Optional UTC wall-clock timestamp in Unix epoch milliseconds (formatted as ISO-8601 UTC).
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
    pub(crate) at_us: u64,
    pub(crate) rss: Option<u64>,
    pub(crate) footprint: Option<u64>,
    pub(crate) commit: Option<u64>,
    pub(crate) heap_live: Option<i64>,
    pub(crate) rss_peak: Option<u64>,
    pub(crate) footprint_peak: Option<u64>,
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
    pub(crate) top_host_spans: Vec<TopHostSpan>,
    pub(crate) top_systems: Vec<TopSystem>,
    pub(crate) spikes: Vec<ExportFrame>,
    pub(crate) process_status: &'static str,
    pub(crate) memory_primary: &'static str,
    pub(crate) slope_rss_bytes_per_sec: Option<f64>,
    pub(crate) last_rest_reclaim: Option<RestReclaimExport>,
    pub(crate) memory_rows: Vec<MemoryRow>,
    pub(crate) frames: Vec<ExportFrame>,
}

impl CaptureExport {
    /// Returns the schema version string (`"rune.perf.v1"`).
    pub const fn schema(&self) -> &'static str { EXPORT_SCHEMA_VERSION }
    /// Number of retained frames included in this export.
    pub fn frame_count(&self) -> usize { self.frames.len() }
    /// Number of deduplicated expanded spike entries included in this export.
    pub fn spike_count(&self) -> usize { self.spikes.len() }
    /// Number of process memory rows included in this export.
    pub fn memory_sample_count(&self) -> usize { self.memory_rows.len() }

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

    let rolling = RollingWindowSummary {
        samples: latency.len(),
        breaches: latency.breaches(),
        p50: latency.quantile(Quantile::P50),
        p95: latency.quantile(Quantile::P95),
        p99: latency.quantile(Quantile::P99),
        p995: latency.quantile(Quantile::P995),
        mean_us: latency.mean().map(|d| nanos_to_us_round_u64(d.as_nanos())),
        max_us: latency.max().map(|d| nanos_to_us_round_u64(d.as_nanos())),
        input_to_frame_p95_us: monitor
            .input_to_frame_p95()
            .map(|d| nanos_to_us_round_u64(d.as_nanos())),
        mean_alloc_bytes: monitor.mean_alloc_bytes(),
        dominant_breach_stage: snap.dominant_breach_stage().map(stage_name),
    };

    let caches = snap.cache_summary();
    let (frames, ring) = match monitor.export_ring_ref() {
        Some(ring_ref) => {
            let mut vec = Vec::with_capacity(ring_ref.len());
            vec.extend(ring_ref.iter().copied());
            let span_us = match (vec.first(), vec.last()) {
                (Some(first), Some(last)) => last.at_us.saturating_sub(first.at_us),
                _ => 0,
            };
            let summary = RingSummary {
                retained: vec.len(),
                capacity: ring_ref.capacity(),
                span_us,
                outcome_counts: ring_ref.outcome_counts(),
                omitted_quiet_attempts: ring_ref.omitted_quiet_attempts(),
                host_unavailable_count: ring_ref.host_unavailable_count(),
            };
            (vec, summary)
        }
        None => (
            Vec::new(),
            RingSummary {
                retained: 0,
                capacity: cfg.export_capacity,
                span_us: 0,
                outcome_counts: [0; 3],
                omitted_quiet_attempts: 0,
                host_unavailable_count: 0,
            },
        ),
    };

    let top_host_spans = aggregate_top_host_spans(&frames);
    let top_systems = aggregate_top_systems(&frames);
    let spikes = collect_spikes(&frames, snap.recent_breaches(), snap.held_peak(), epoch);
    let (memory_rows, memory_primary, slope_rss_bytes_per_sec, last_rest_reclaim) =
        build_memory(process, epoch);

    CaptureExport {
        meta,
        host_span_table: monitor.host_span_table(),
        verdict: snap.verdict(),
        capture_mode: snap.capture(),
        activity: snap.activity(),
        budget_us: nanos_to_us_round_u64(cfg.work_budget.as_nanos()),
        rolling,
        memo_cache: caches.memo,
        paint_cache: caches.paint,
        app_cache: monitor.total_app_cache(),
        ring,
        top_host_spans,
        top_systems,
        spikes,
        process_status,
        memory_primary,
        slope_rss_bytes_per_sec,
        last_rest_reclaim,
        memory_rows,
        frames,
    }
}

fn aggregate_top_host_spans(frames: &[ExportFrame]) -> Vec<TopHostSpan> {
    let mut acc: Vec<TopHostSpan> = Vec::new();
    for f in frames {
        if !f.host_valid() {
            continue;
        }
        let is_breach = f.is_breach();
        for entry in f.host_span_slice() {
            if let Some(ex) = acc.iter_mut().find(|t| t.stage_idx == entry.stage_idx && t.span_id == entry.span_id) {
                ex.total_us = ex.total_us.saturating_add(u64::from(entry.us));
                ex.max_us = ex.max_us.max(entry.us);
                if is_breach {
                    ex.breach_total_us = ex.breach_total_us.saturating_add(u64::from(entry.us));
                }
                ex.count = ex.count.saturating_add(1);
            } else {
                acc.push(TopHostSpan {
                    stage_idx: entry.stage_idx,
                    span_id: entry.span_id,
                    total_us: u64::from(entry.us),
                    max_us: entry.us,
                    breach_total_us: if is_breach { u64::from(entry.us) } else { 0 },
                    count: 1,
                });
            }
        }
    }
    acc.sort_by(|a, b| {
        b.total_us
            .cmp(&a.total_us)
            .then_with(|| b.max_us.cmp(&a.max_us))
            .then_with(|| b.breach_total_us.cmp(&a.breach_total_us))
            .then_with(|| (a.stage_idx, a.span_id).cmp(&(b.stage_idx, b.span_id)))
    });
    acc.truncate(EXPORT_TOP_SPANS);
    acc
}

fn aggregate_top_systems(frames: &[ExportFrame]) -> Vec<TopSystem> {
    let mut acc: Vec<TopSystem> = Vec::new();
    for f in frames {
        if !f.host_valid() {
            continue;
        }
        let Some(name) = f.top_system else { continue };
        if let Some(ex) = acc.iter_mut().find(|s| s.name == name) {
            ex.total_us = ex.total_us.saturating_add(u64::from(f.top_system_us));
            ex.max_us = ex.max_us.max(f.top_system_us);
            ex.count = ex.count.saturating_add(1);
        } else {
            acc.push(TopSystem {
                name,
                total_us: u64::from(f.top_system_us),
                max_us: f.top_system_us,
                count: 1,
            });
        }
    }
    acc.sort_by(|a, b| {
        b.max_us
            .cmp(&a.max_us)
            .then_with(|| b.total_us.cmp(&a.total_us))
            .then_with(|| a.name.cmp(b.name))
    });
    acc.truncate(TOP_SYSTEMS_LIMIT);
    acc
}

fn export_frame_from_sample(sample: &FrameSample, epoch: Option<Instant>, breach: bool) -> ExportFrame {
    let at_us = epoch.map_or(0, |e| nanos_to_us_round_u64(sample.at.saturating_duration_since(e).as_nanos()));
    let mut stages_us = [0u32; KNOWN_STAGES];
    let mut flags = if breach { EXPORT_FLAG_BREACH } else { 0 };
    let pacing_us = if let Some(st) = sample.stages {
        flags |= EXPORT_FLAG_STAGE_VALID;
        for (i, d) in st.known_slice().iter().enumerate() {
            stages_us[i] = nanos_to_us_round(d.as_nanos());
        }
        nanos_to_us_round(st.pacing_calls().as_nanos())
    } else {
        0
    };
    ExportFrame {
        seq: sample.seq,
        at_us,
        outcome: rune::FrameOutcome::Drawn,
        work_us: sample.work.map(|d| nanos_to_us_round(d.as_nanos())),
        pacing_us,
        input_to_frame_us: sample.input_to_frame.map(|d| nanos_to_us_round(d.as_nanos())),
        poll_count: 0,
        flags,
        ui_alloc_bytes: sample.ui_alloc.map_or(0, |a| a.bytes),
        ui_alloc_count: sample.ui_alloc.map_or(0, |a| a.requests.min(u64::from(u32::MAX)) as u32),
        cache_hits: [sample.cache.map_or(0, |c| c.memo_hits), sample.cache.map_or(0, |c| c.paint_hits), 0],
        cache_misses: [sample.cache.map_or(0, |c| c.memo_misses), sample.cache.map_or(0, |c| c.paint_misses), 0],
        stages_us,
        host_spans: [HostSpanEntry::default(); EXPORT_TOP_SPANS],
        host_span_len: 0,
        omitted_host_us: 0,
        runtime_attributed_us: 0,
        top_system: None,
        top_system_us: 0,
    }
}

fn collect_spikes<'a>(
    frames: &[ExportFrame],
    recent_breaches: impl Iterator<Item = &'a FrameSample>,
    held_peak: Option<&'a FrameSample>,
    epoch: Option<Instant>,
) -> Vec<ExportFrame> {
    let mut spikes: Vec<ExportFrame> = Vec::new();
    for f in frames.iter().rev() {
        if f.is_breach() && !spikes.iter().any(|s| s.seq == f.seq) {
            spikes.push(*f);
        }
    }
    let mut push_sample = |sample: &FrameSample, breach: bool| {
        if spikes.iter().any(|s| s.seq == sample.seq) {
            return;
        }
        if let Some(found) = frames.iter().rev().find(|f| f.seq == sample.seq) {
            spikes.push(*found);
        } else {
            spikes.push(export_frame_from_sample(sample, epoch, breach));
        }
    };
    for sample in recent_breaches {
        push_sample(sample, true);
    }
    if let Some(peak) = held_peak {
        push_sample(peak, false);
    }
    spikes.sort_by(|a, b| b.work_us.cmp(&a.work_us).then_with(|| b.seq.cmp(&a.seq)));
    spikes.truncate(MAX_SPIKES);
    spikes
}

fn build_memory(
    process: Option<&ProcessHistory>,
    monitor_epoch: Option<Instant>,
) -> (Vec<MemoryRow>, &'static str, Option<f64>, Option<RestReclaimExport>) {
    let Some(hist) = process else {
        return (Vec::new(), "rss", None, None);
    };
    let mut rows = Vec::with_capacity(hist.export_sample_count());
    let mut origin: Option<Instant> = None;
    let mut has_footprint = false;
    for s in hist.export_samples() {
        let base = *origin.get_or_insert(s.at);
        has_footprint |= s.usage.footprint.is_some();
        rows.push(MemoryRow {
            at_us: nanos_to_us_round_u64(s.at.saturating_duration_since(base).as_nanos()),
            rss: s.usage.resident,
            footprint: s.usage.footprint,
            commit: s.usage.private_commit,
            heap_live: s.heap_live_bytes,
            rss_peak: s.usage.resident_peak,
            footprint_peak: s.usage.footprint_peak,
        });
    }
    let primary = if has_footprint { "footprint" } else { "rss" };
    let reclaim_origin = origin.or(monitor_epoch);
    let last_rest = hist.last_rest_reclaim().map(|r| {
        let at_us_signed = match reclaim_origin {
            Some(base) if r.at >= base => {
                i128::from(nanos_to_us_round_u64(r.at.saturating_duration_since(base).as_nanos()))
            }
            Some(base) => {
                -i128::from(nanos_to_us_round_u64(base.saturating_duration_since(r.at).as_nanos()))
            }
            None => 0,
        };
        RestReclaimExport { at_us_signed, delta_bytes: r.delta_bytes }
    });
    (rows, primary, hist.rss_bytes_per_second(), last_rest)
}