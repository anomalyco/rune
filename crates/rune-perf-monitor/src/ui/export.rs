//! Plain-text and structured RFC 8259 JSON summary formatters for [`super::PerfPanel`].
//!
//! Host applications own clipboard writes and save dialogs; these helpers turn any published
//! [`PanelSnapshot`] plus optional [`PerfAttribution`] into portable, app-agnostic reports.

use std::fmt::{self, Write as _};
use std::io::{self, Write as _};

use crate::json_fmt::write_json_str;
use crate::ui::PerfAttribution;
use crate::ui::format::{
    capture_label, format_1, format_2, format_activity, format_alloc_mean, format_bin_range,
    format_bytes_gauge, format_bytes_mb, format_cache_pct, format_rest_drop_mb, format_signed_rate,
    format_span_us, stage_pretty_label,
};
use crate::ui::snapshot::{
    BinMetrics, PanelSnapshot, PrimaryMemoryKind, ProcessStatus, is_heap_exceeding_primary,
    memory_breakdown, primary_memory,
};
use crate::{Activity, CacheCounts};

/// Default generic panel and export title when the host does not supply a custom title.
pub const DEFAULT_PANEL_TITLE: &str = "Rune Performance";

/// Stable schema identifier emitted by [`format_summary_json`].
pub const SUMMARY_SCHEMA_VERSION: &str = "rune.perf.summary.v1";

/// Formats a concise plain-text performance summary suitable for copying to the clipboard.
pub fn format_summary_text(
    title: Option<&str>,
    snap: &PanelSnapshot,
    attribution: PerfAttribution<'_>,
) -> String {
    format_summary_text_for_os(title, snap, attribution, cfg!(target_os = "windows"))
}

pub(crate) fn format_summary_text_for_os(
    title: Option<&str>,
    snap: &PanelSnapshot,
    attribution: PerfAttribution<'_>,
    is_windows: bool,
) -> String {
    let mut out = String::with_capacity(512);
    if write_summary_text(&mut out, title, snap, attribution, is_windows).is_err() {
        return String::new();
    }
    out
}

fn write_summary_text(
    out: &mut String,
    title: Option<&str>,
    snap: &PanelSnapshot,
    attribution: PerfAttribution<'_>,
    is_windows: bool,
) -> fmt::Result {
    let heading = title
        .filter(|t| !t.is_empty())
        .unwrap_or(DEFAULT_PANEL_TITLE);
    let w = &snap.window;
    let l = &w.latency;
    let (memo_pct, _) = format_cache_pct(w.caches.memo);
    let (paint_pct, _) = format_cache_pct(w.caches.paint);
    let (app_pct, _) = format_cache_pct(w.caches.app);
    let dom = w.dominant_breach_stage.map_or("none", stage_pretty_label);

    writeln!(out, "{heading} Snapshot")?;
    writeln!(
        out,
        "verdict: {} ({}/{} >= {} ms, min {})",
        l.verdict.as_str(),
        l.breaches,
        l.count,
        format_1(Some(l.budget_ms)),
        l.minimum_samples
    )?;
    writeln!(
        out,
        "capture: {} | activity: {}",
        capture_label(w.capture),
        format_activity(w.activity, false)
    )?;
    writeln!(
        out,
        "p50: {} | p95: {} | p99: {} | p99.5: {}",
        format_bin_range(l.p50),
        format_bin_range(l.p95),
        format_bin_range(l.p99),
        format_bin_range(l.p995)
    )?;
    writeln!(
        out,
        "mean: {} ms | max: {} ms | alloc: {}",
        format_2(l.mean_ms),
        format_2(l.max_ms),
        format_alloc_mean(w.mean_alloc_bytes)
    )?;
    writeln!(
        out,
        "caches: memo {memo_pct} | paint {paint_pct} | app {app_pct}"
    )?;
    writeln!(
        out,
        "dominantBreachStage: {dom} (eligible {})",
        w.eligible_stage_frames
    )?;

    match snap.process.status {
        ProcessStatus::Unsupported => {
            out.write_str("process: unsupported (web)")?;
        }
        ProcessStatus::Waiting => {
            out.write_str("process: waiting")?;
        }
        ProcessStatus::Available => {
            if let Some(latest) = snap.process.latest() {
                let pm = primary_memory(latest, is_windows);
                let bd = memory_breakdown(&pm);
                let heap_u64 = latest.heap_live_bytes.and_then(|b| u64::try_from(b).ok());
                let heap_str = match bd {
                    Some(b) => format!("{} ({}%)", format_bytes_mb(heap_u64, false), b.heap_pct),
                    None => format_bytes_mb(heap_u64, false),
                };
                let slope = snap
                    .process
                    .slope_mb_per_sec()
                    .map_or_else(|| "n/a".to_owned(), |r| format_signed_rate(Some(r), true));
                let non_rss = pm.kind != PrimaryMemoryKind::Rss;
                let mut parts = vec![format!(
                    "{} {}",
                    pm.label.to_ascii_lowercase(),
                    format_bytes_mb(pm.bytes, false)
                )];
                if pm.kind == PrimaryMemoryKind::PrivateWs {
                    parts.push(format!("rss {}", format_bytes_mb(pm.rss_bytes, false)));
                    if pm.peak_bytes.is_some() {
                        parts.push(format!("rssPeak {}", format_bytes_mb(pm.peak_bytes, false)));
                    }
                    if pm.shared_bytes.is_some() {
                        parts.push(format!(
                            "sharedWs ~{}",
                            format_bytes_mb(pm.shared_bytes, false)
                        ));
                    }
                    if pm.commit_bytes.is_some() {
                        parts.push(format!(
                            "commit {}",
                            format_bytes_mb(pm.commit_bytes, false)
                        ));
                    }
                } else {
                    if pm.peak_bytes.is_some() {
                        parts.push(format!("peak {}", format_bytes_mb(pm.peak_bytes, false)));
                    }
                    parts.push(format!(
                        "{} {}",
                        pm.secondary_label.to_ascii_lowercase(),
                        format_bytes_mb(pm.secondary_bytes, false)
                    ));
                }
                parts.push(format!("heap {heap_str}"));
                if let Some(b) = bd {
                    let key = if pm.kind == PrimaryMemoryKind::PrivateWs {
                        "nonHeapPrivate"
                    } else {
                        "overhead"
                    };
                    parts.push(format!(
                        "{key} {} ({}%)",
                        format_bytes_mb(Some(b.non_heap_bytes), false),
                        b.overhead_pct
                    ));
                } else if is_heap_exceeding_primary(&pm) {
                    parts.push("heapExceedsResident true".to_owned());
                }
                parts.push(format!(
                    "{} {slope}",
                    if non_rss { "rssSlope" } else { "slope" }
                ));
                if let Some(drop_mb) = snap.process.rest_drop_mb() {
                    parts.push(format!(
                        "{} {}",
                        if non_rss { "rssRest" } else { "rest" },
                        format_rest_drop_mb(drop_mb)
                    ));
                }
                write!(out, "process: {}", parts.join(" | "))?;
            } else {
                out.write_str("process: waiting")?;
            }
        }
    }

    if !attribution.spans.is_empty() {
        out.write_str("\nspans:")?;
        for sp in attribution.spans {
            match sp.stage {
                Some(stage) => {
                    write!(
                        out,
                        " {stage}/{}={}",
                        sp.name,
                        format_span_us(sp.duration_us)
                    )?;
                }
                None => {
                    write!(out, " {}={}", sp.name, format_span_us(sp.duration_us))?;
                }
            }
        }
    }

    if !attribution.gauges.is_empty() {
        out.write_str("\ngauges:")?;
        for g in attribution.gauges {
            write!(out, " {}={}", g.name, format_bytes_gauge(g.bytes))?;
        }
    }

    Ok(())
}

/// Formats a structured RFC 8259 JSON performance summary with zero external JSON dependencies.
pub fn format_summary_json(
    title: Option<&str>,
    snap: &PanelSnapshot,
    attribution: PerfAttribution<'_>,
) -> String {
    let mut buf = Vec::with_capacity(1_024);
    if write_summary_json(
        &mut buf,
        title,
        snap,
        attribution,
        cfg!(target_os = "windows"),
    )
    .is_err()
    {
        return String::new();
    }
    String::from_utf8(buf).unwrap_or_default()
}

fn write_opt_f64(out: &mut impl io::Write, v: Option<f64>) -> io::Result<()> {
    match v.filter(|x| x.is_finite()) {
        Some(x) => write!(out, "{x:.4}"),
        None => out.write_all(b"null"),
    }
}

fn write_opt_u64(out: &mut impl io::Write, v: Option<u64>) -> io::Result<()> {
    match v {
        Some(x) => write!(out, "{x}"),
        None => out.write_all(b"null"),
    }
}

fn write_opt_i64(out: &mut impl io::Write, v: Option<i64>) -> io::Result<()> {
    match v {
        Some(x) => write!(out, "{x}"),
        None => out.write_all(b"null"),
    }
}

fn write_bin(out: &mut impl io::Write, bin: Option<BinMetrics>) -> io::Result<()> {
    let Some(b) = bin.filter(|x| x.lower_ms.is_finite()) else {
        return out.write_all(b"null");
    };
    out.write_all(b"{\"lowerMs\":")?;
    write_opt_f64(out, Some(b.lower_ms))?;
    out.write_all(b",\"upperExclusiveMs\":")?;
    write_opt_f64(out, b.upper_exclusive_ms)?;
    out.write_all(b"}")
}

fn write_cache(out: &mut impl io::Write, c: CacheCounts) -> io::Result<()> {
    write!(
        out,
        "{{\"hits\":{},\"misses\":{},\"hitRate\":",
        c.hits, c.misses
    )?;
    write_opt_f64(out, c.hit_rate())?;
    out.write_all(b"}")
}

fn write_activity(out: &mut impl io::Write, activity: Activity) -> io::Result<()> {
    match activity {
        Activity::Unknown => out.write_all(b"{\"kind\":\"unknown\"}"),
        Activity::Rest => out.write_all(b"{\"kind\":\"rest\"}"),
        Activity::Idle => out.write_all(b"{\"kind\":\"idle\"}"),
        Activity::Active { drawn_hz } => {
            out.write_all(b"{\"kind\":\"active\",\"drawnHz\":")?;
            write_opt_f64(out, Some(drawn_hz))?;
            out.write_all(b"}")
        }
        Activity::PhantomWake { unchanged_hz } => {
            out.write_all(b"{\"kind\":\"phantomWake\",\"unchangedHz\":")?;
            write_opt_f64(out, Some(unchanged_hz))?;
            out.write_all(b"}")
        }
    }
}

fn write_summary_json(
    out: &mut impl io::Write,
    title: Option<&str>,
    snap: &PanelSnapshot,
    attribution: PerfAttribution<'_>,
    is_windows: bool,
) -> io::Result<()> {
    let heading = title
        .filter(|t| !t.is_empty())
        .unwrap_or(DEFAULT_PANEL_TITLE);
    let w = &snap.window;
    let l = &w.latency;

    out.write_all(b"{\"schema\":")?;
    write_json_str(out, SUMMARY_SCHEMA_VERSION)?;
    out.write_all(b",\"title\":")?;
    write_json_str(out, heading)?;
    out.write_all(b",\"window\":{\"revision\":")?;
    write!(out, "{}", w.revision)?;
    out.write_all(b",\"capture\":")?;
    write_json_str(out, capture_label(w.capture))?;
    out.write_all(b",\"activity\":")?;
    write_activity(out, w.activity)?;
    out.write_all(b",\"ceilMs\":")?;
    write_opt_f64(out, w.ceil_ms.map(f64::from))?;
    out.write_all(b",\"meanAllocBytes\":")?;
    write_opt_f64(out, w.mean_alloc_bytes)?;
    out.write_all(b",\"dominantBreachStage\":")?;
    match w.dominant_breach_stage {
        Some(stage) => write_json_str(out, stage_pretty_label(stage))?,
        None => out.write_all(b"null")?,
    }
    write!(
        out,
        ",\"eligibleStageFrames\":{},\"latency\":{{\"verdict\":",
        w.eligible_stage_frames
    )?;
    write_json_str(out, l.verdict.as_str())?;
    write!(
        out,
        ",\"count\":{},\"minimumSamples\":{},\"breaches\":{},\"budgetMs\":",
        l.count, l.minimum_samples, l.breaches
    )?;
    write_opt_f64(out, Some(l.budget_ms))?;
    out.write_all(b",\"meanMs\":")?;
    write_opt_f64(out, l.mean_ms)?;
    out.write_all(b",\"maxMs\":")?;
    write_opt_f64(out, l.max_ms)?;
    out.write_all(b",\"p50\":")?;
    write_bin(out, l.p50)?;
    out.write_all(b",\"p95\":")?;
    write_bin(out, l.p95)?;
    out.write_all(b",\"p99\":")?;
    write_bin(out, l.p99)?;
    out.write_all(b",\"p995\":")?;
    write_bin(out, l.p995)?;
    out.write_all(b"},\"caches\":{\"memo\":")?;
    write_cache(out, w.caches.memo)?;
    out.write_all(b",\"paint\":")?;
    write_cache(out, w.caches.paint)?;
    out.write_all(b",\"app\":")?;
    write_cache(out, w.caches.app)?;
    out.write_all(b"},\"meanStagesMs\":")?;
    match &w.mean_stages {
        Some(st) => {
            out.write_all(b"{")?;
            for (idx, &(key, ms)) in st.group_ms.iter().enumerate() {
                if idx > 0 {
                    out.write_all(b",")?;
                }
                write_json_str(out, key)?;
                out.write_all(b":")?;
                write_opt_f64(out, Some(ms))?;
            }
            out.write_all(b"}")?;
        }
        None => out.write_all(b"null")?,
    }
    write!(out, ",\"frameCount\":{}}}", w.frames.len())?;

    out.write_all(b",\"process\":{\"status\":")?;
    write_json_str(out, snap.process.status.as_str())?;
    write!(
        out,
        ",\"revision\":{},\"sampleCount\":{},\"rssSlopeBytesPerSec\":",
        snap.process.revision,
        snap.process.samples.len()
    )?;
    write_opt_f64(out, snap.process.rss_slope_bytes_per_sec)?;
    out.write_all(b",\"lastRestDropBytes\":")?;
    match snap.process.last_rest_drop_bytes {
        Some(d) => write!(out, "{d}")?,
        None => out.write_all(b"null")?,
    }
    out.write_all(b",\"latest\":")?;
    match snap.process.latest() {
        Some(latest) => {
            let pm = primary_memory(latest, is_windows);
            out.write_all(b"{\"primaryLabel\":")?;
            write_json_str(out, pm.label)?;
            out.write_all(b",\"primaryBytes\":")?;
            write_opt_u64(out, pm.bytes)?;
            out.write_all(b",\"residentBytes\":")?;
            write_opt_u64(out, latest.resident_bytes)?;
            out.write_all(b",\"anonymousResidentBytes\":")?;
            write_opt_u64(out, latest.anonymous_resident_bytes)?;
            out.write_all(b",\"privateCommitBytes\":")?;
            write_opt_u64(out, latest.private_commit_bytes)?;
            out.write_all(b",\"footprintBytes\":")?;
            write_opt_u64(out, latest.footprint_bytes)?;
            out.write_all(b",\"heapLiveBytes\":")?;
            write_opt_i64(out, latest.heap_live_bytes)?;
            out.write_all(b"}")?;
        }
        None => out.write_all(b"null")?,
    }
    out.write_all(b"},\"spans\":[")?;
    for (idx, sp) in attribution.spans.iter().enumerate() {
        if idx > 0 {
            out.write_all(b",")?;
        }
        out.write_all(b"{\"name\":")?;
        write_json_str(out, sp.name)?;
        out.write_all(b",\"stage\":")?;
        match sp.stage {
            Some(st) => write_json_str(out, st)?,
            None => out.write_all(b"null")?,
        }
        write!(out, ",\"durationUs\":{},\"sharePct\":", sp.duration_us)?;
        write_opt_f64(out, sp.share_pct.map(f64::from))?;
        out.write_all(b"}")?;
    }
    out.write_all(b"],\"gauges\":[")?;
    for (idx, g) in attribution.gauges.iter().enumerate() {
        if idx > 0 {
            out.write_all(b",")?;
        }
        out.write_all(b"{\"name\":")?;
        write_json_str(out, g.name)?;
        write!(out, ",\"bytes\":{},\"detail\":", g.bytes)?;
        match g.detail {
            Some(d) => write_json_str(out, d)?,
            None => out.write_all(b"null")?,
        }
        out.write_all(b"}")?;
    }
    out.write_all(b"]}")
}
