//! Zero-dependency RFC 8259 JSON serializer for [`CaptureExport`] and UTC RFC 3339 formatter.

use std::io::{self, Write};

use rune_perf::live::{BinRange, BudgetVerdict, CacheCounts};
use rune_present::{FrameExecPath, FramePacingCode};

use crate::activity::Activity;
use crate::export::{CaptureExport, EXPORT_SCHEMA_VERSION};
use crate::export_ring::{ExportFrame, GateSkipCounts, outcome_index};
use crate::monitor::Capture;
use crate::spans::nanos_to_us_round_u64;
use crate::stages::{EXPORT_STAGE_COUNT, STAGE_NAMES, stage_name_by_index};

mod fast;
mod memory;
mod prim;

use fast::write_fast_paths;
use memory::write_memory;
pub(crate) use prim::{ScratchWriter, write_f64, write_json_str, write_ns_as_us, write_u64};
use prim::{
    format_utc_iso8601_ms, write_comma_opt_i64, write_comma_opt_u64, write_comma_u64, write_f32,
    write_i128, write_json_pair_key, write_signed_us_as_ms, write_us_as_ms,
};

#[inline]
pub(crate) fn write_capture_json(exp: &CaptureExport, out: &mut impl Write) -> io::Result<()> {
    write_capture_json_inner(exp, out)
}

fn write_capture_json_inner(exp: &CaptureExport, out: &mut dyn Write) -> io::Result<()> {
    let mut sw = ScratchWriter::new(out);
    let out = &mut sw;
    out.write_all(b"{\n  \"schema\": ")?;
    write_json_str(out, EXPORT_SCHEMA_VERSION)?;
    out.write_all(b",\n  \"exportedAt\": ")?;
    write_opt(out, exp.meta.exported_at_ms, format_utc_iso8601_ms)?;
    kv(out, b",\n  \"meta\": ", exp, write_meta)?;
    kv(out, b",\n  \"dictionaries\": ", exp, write_dictionaries)?;
    kv(out, b",\n  \"summary\": ", exp, write_summary)?;
    if let Some(fp) = exp.fast_paths.as_deref() {
        kv(out, b",\n  \"fastPaths\": ", fp, write_fast_paths)?;
    }
    kv(out, b",\n  \"spikes\": ", exp, write_spikes)?;
    kv(out, b",\n  \"memory\": ", exp, write_memory)?;
    kv(out, b",\n  \"frames\": ", exp, write_frames)?;
    out.write_all(b"\n}\n")?;
    sw.finish()
}

pub(super) fn kv<'a, T>(
    out: &mut ScratchWriter<'a>,
    prefix: &[u8],
    v: T,
    f: impl FnOnce(&mut ScratchWriter<'a>, T) -> io::Result<()>,
) -> io::Result<()> {
    out.write_all(prefix)?;
    f(out, v)
}

pub(super) fn write_opt<'a, T>(
    out: &mut ScratchWriter<'a>,
    v: Option<T>,
    f: impl FnOnce(&mut ScratchWriter<'a>, T) -> io::Result<()>,
) -> io::Result<()> {
    match v {
        Some(x) => f(out, x),
        None => out.write_all(b"null"),
    }
}

pub(super) fn close_array(out: &mut ScratchWriter<'_>, empty: bool, tail: &[u8]) -> io::Result<()> {
    if !empty {
        out.write_all(b"\n    ")?;
    }
    out.write_all(tail)
}

fn write_json_str_array(out: &mut ScratchWriter<'_>, items: &[&str]) -> io::Result<()> {
    out.write_all(b"[")?;
    for (i, &name) in items.iter().enumerate() {
        if i > 0 {
            out.write_all(b", ")?;
        }
        write_json_str(out, name)?;
    }
    out.write_all(b"]")
}

fn resolve_span(exp: &CaptureExport, stage_idx: u8, span_id: u8) -> (&'static str, &'static str) {
    (
        stage_name_by_index(usize::from(stage_idx)),
        exp.host_span_table
            .name_by_index(usize::from(span_id))
            .unwrap_or("unknown"),
    )
}

fn write_ranked_tail(
    out: &mut ScratchWriter<'_>,
    total_us: u64,
    max_us: u32,
    breach_us: Option<u64>,
    count: u32,
) -> io::Result<()> {
    kv(out, b", \"totalMs\": ", total_us, write_us_as_ms)?;
    kv(out, b", \"maxMs\": ", u64::from(max_us), write_us_as_ms)?;
    if let Some(b) = breach_us {
        kv(out, b", \"breachTotalMs\": ", b, write_us_as_ms)?;
    }
    write!(out, ", \"count\": {count} }}")
}

fn write_meta(out: &mut ScratchWriter<'_>, exp: &CaptureExport) -> io::Result<()> {
    let m = &exp.meta;
    let fields = [
        ("app", m.app),
        ("appVersion", m.app_version),
        ("channel", m.channel),
        ("os", m.os),
        ("arch", m.arch),
        ("routeKind", m.route_kind),
        ("windowKind", m.window_kind),
        ("theme", m.theme),
    ];
    out.write_all(b"{ ")?;
    for (i, (k, v)) in fields.iter().enumerate() {
        write!(out, "{}\"{k}\": ", if i == 0 { "" } else { ", " })?;
        write_json_str(out, v)?;
    }
    out.write_all(b", \"displayHz\": ")?;
    write_opt(out, m.display_hz, write_f32)?;
    kv(out, b", \"scaleFactor\": ", m.scale_factor, write_f32)?;
    write!(
        out,
        ", \"viewport\": [{}, {}], \"windowCount\": {}, \"tabCount\": {}, \"runningPluginCount\": {}, \"serverCount\": {}",
        m.viewport[0],
        m.viewport[1],
        m.window_count,
        m.tab_count,
        m.running_plugin_count,
        m.server_count,
    )?;
    if let Some(c) = m.app_commit {
        kv(out, b", \"appCommit\": ", c, write_json_str)?;
    }
    if let Some(c) = m.rune_commit {
        kv(out, b", \"runeCommit\": ", c, write_json_str)?;
    }
    if let Some(focused) = m.window_focused {
        out.write_all(if focused {
            b", \"windowFocused\": true"
        } else {
            b", \"windowFocused\": false"
        })?;
    }
    if let Some(max_hz) = m.display_max_hz {
        kv(out, b", \"displayMaxHz\": ", max_hz, write_f32)?;
    }
    if let Some(mode) = m.pacing_mode {
        kv(out, b", \"pacingMode\": ", mode, write_json_str)?;
    }
    if let Some(cap) = m.pacing_cap {
        write!(out, ", \"pacingCap\": {cap}")?;
    }
    if let Some(renderer) = m.renderer {
        kv(out, b", \"renderer\": ", renderer, write_json_str)?;
    }
    if let Some(gpu) = exp.gpu.as_deref() {
        out.write_all(b", \"gpu\": ")?;
        write_gpu_meta(out, gpu)?;
    }
    out.write_all(b" }")
}

fn write_gpu_meta(out: &mut ScratchWriter<'_>, g: &rune::GpuMeta) -> io::Result<()> {
    kv(
        out,
        b"{ \"adapterName\": ",
        &*g.adapter_name,
        write_json_str,
    )?;
    write!(
        out,
        ", \"vendorId\": {}, \"deviceId\": {}",
        g.vendor_id, g.device_id
    )?;
    kv(out, b", \"backend\": ", g.backend, write_json_str)?;
    kv(out, b", \"driver\": ", &*g.driver, write_json_str)?;
    kv(out, b", \"driverInfo\": ", &*g.driver_info, write_json_str)?;
    kv(
        out,
        b", \"surfaceFormat\": ",
        &*g.surface_format,
        write_json_str,
    )?;
    kv(out, b", \"presentMode\": ", g.present_mode, write_json_str)?;
    write!(
        out,
        ", \"frameLatency\": {}, \"forcesWholeFrames\": {} }}",
        g.frame_latency,
        if g.forces_whole_frames {
            "true"
        } else {
            "false"
        },
    )
}

fn write_dictionaries(out: &mut ScratchWriter<'_>, exp: &CaptureExport) -> io::Result<()> {
    out.write_all(b"{\n    \"stages\": ")?;
    write_json_str_array(out, &STAGE_NAMES)?;
    out.write_all(b",\n    \"hostSpans\": ")?;
    write_json_str_array(out, exp.host_span_table.names())?;
    out.write_all(b",\n    \"outcomes\": [\"drawn\", \"unchanged\", \"skipped\"]")?;
    out.write_all(b",\n    \"execPaths\": ")?;
    write_json_str_array(out, &FrameExecPath::NAMES)?;
    out.write_all(b",\n    \"wholeReasons\": ")?;
    write_json_str_array(out, &exp.whole_reason_names)?;
    out.write_all(b",\n    \"pacingCodes\": ")?;
    write_json_str_array(out, &FramePacingCode::NAMES)?;
    out.write_all(b"\n  }")
}

fn write_gate_skips(out: &mut ScratchWriter<'_>, gs: GateSkipCounts) -> io::Result<()> {
    write!(out, "{{ \"total\": {}", gs.total)?;
    for (k, v) in [
        ("stale", gs.stale),
        ("submitGap", gs.submit_gap),
        ("targetGap", gs.target_gap),
        ("drain", gs.drain),
        ("other", gs.other),
    ] {
        if v != 0 {
            write!(out, ", \"{k}\": {v}")?;
        }
    }
    out.write_all(b" }")
}

fn write_summary(out: &mut ScratchWriter<'_>, exp: &CaptureExport) -> io::Result<()> {
    out.write_all(b"{\n    \"verdict\": ")?;
    match exp.verdict {
        BudgetVerdict::Calm => out.write_all(b"{ \"kind\": \"calm\" }")?,
        BudgetVerdict::Breach => out.write_all(b"{ \"kind\": \"breach\" }")?,
        BudgetVerdict::Warming { count, target } => write!(
            out,
            "{{ \"kind\": \"warming\", \"count\": {count}, \"target\": {target} }}"
        )?,
    }
    let mode = match exp.capture_mode {
        Capture::Live => "live",
        Capture::ArmedTrigger => "armedTrigger",
        Capture::Frozen => "frozen",
    };
    write!(
        out,
        ",\n    \"captureMode\": \"{mode}\",\n    \"activity\": "
    )?;
    match exp.activity {
        Activity::Unknown => out.write_all(b"{ \"kind\": \"unknown\" }")?,
        Activity::Rest => out.write_all(b"{ \"kind\": \"rest\" }")?,
        Activity::Idle => out.write_all(b"{ \"kind\": \"idle\" }")?,
        Activity::Active { drawn_hz: hz } | Activity::PhantomWake { unchanged_hz: hz } => {
            let (k, f) = if matches!(exp.activity, Activity::Active { .. }) {
                ("active", "drawnHz")
            } else {
                ("phantomWake", "unchangedHz")
            };
            write!(out, "{{ \"kind\": \"{k}\", \"{f}\": ")?;
            write_f64(out, hz)?;
            out.write_all(b" }")?;
        }
    }
    kv(out, b",\n    \"budgetMs\": ", exp.budget_us, write_us_as_ms)?;

    let r = &exp.rolling;
    write!(
        out,
        ",\n    \"rollingWindow\": {{ \"samples\": {}, \"breaches\": {}",
        r.samples, r.breaches
    )?;
    for (k, v) in [
        ("p50", r.p50),
        ("p95", r.p95),
        ("p99", r.p99),
        ("p995", r.p995),
    ] {
        write!(out, ", \"{k}\": ")?;
        write_bin_range(out, v)?;
    }
    for (k, v) in [
        ("meanMs", r.mean_us),
        ("maxMs", r.max_us),
        ("inputToFrameP95Ms", r.input_to_frame_p95_us),
    ] {
        write!(out, ", \"{k}\": ")?;
        write_opt(out, v, write_us_as_ms)?;
    }
    out.write_all(b", \"meanAllocBytes\": ")?;
    write_opt(out, r.mean_alloc_bytes, write_f64)?;
    out.write_all(b", \"dominantBreachStage\": ")?;
    write_opt(out, r.dominant_breach_stage, write_json_str)?;

    write!(
        out,
        " }},\n    \"caches\": {{ \"windowSamples\": {}, \"memo\": ",
        exp.cache_window_samples
    )?;
    write_cache_counts(out, exp.memo_cache)?;
    kv(out, b", \"paint\": ", exp.paint_cache, write_cache_counts)?;
    kv(out, b", \"app\": ", exp.app_cache, write_cache_counts)?;

    let g = &exp.ring;
    let [drawn, unchanged, skipped] = g.outcome_counts;
    write!(
        out,
        " }},\n    \"ring\": {{ \"retained\": {}, \"capacity\": {}, \"spanMs\": ",
        g.retained, g.capacity
    )?;
    write_us_as_ms(out, g.span_us)?;
    write!(
        out,
        ", \"outcomeCounts\": {{ \"drawn\": {drawn}, \"unchanged\": {unchanged}, \"skipped\": {skipped} }}, \"omittedQuietAttempts\": {}, \"omittedUnchanged\": {}, \"omittedSkipped\": {}, \"gateSkips\": ",
        g.omitted_quiet_attempts, g.omitted_unchanged, g.omitted_skipped,
    )?;
    write_gate_skips(out, g.gate_skips)?;
    out.write_all(b", \"caches\": { \"memo\": ")?;
    write_cache_counts(out, g.memo_cache)?;
    kv(out, b", \"paint\": ", g.paint_cache, write_cache_counts)?;
    write!(
        out,
        " }}, \"hostUnavailableCount\": {} }}",
        g.host_unavailable_count
    )?;

    out.write_all(b",\n    \"topHostSpans\": [")?;
    for (i, item) in exp.top_host_spans.iter().enumerate() {
        out.write_all(if i == 0 { b"\n      " } else { b",\n      " })?;
        let (stage, span) = resolve_span(exp, item.stage_idx, item.span_id);
        kv(out, b"{ \"stage\": ", stage, write_json_str)?;
        kv(out, b", \"span\": ", span, write_json_str)?;
        write_ranked_tail(
            out,
            item.total_us,
            item.max_us,
            Some(item.breach_total_us),
            item.count,
        )?;
    }
    close_array(
        out,
        exp.top_host_spans.is_empty(),
        b"],\n    \"topSystems\": [",
    )?;
    for (i, sys) in exp.top_systems.iter().enumerate() {
        out.write_all(if i == 0 { b"\n      " } else { b",\n      " })?;
        kv(out, b"{ \"name\": ", sys.name, write_json_str)?;
        write_ranked_tail(out, sys.total_us, sys.max_us, None, sys.count)?;
    }
    close_array(out, exp.top_systems.is_empty(), b"]")?;
    if !exp.stage_memory.is_empty() {
        // Cumulative across all attempted frames since export ring start/clear (including omitted
        // quiet attempts and frames older than ring capacity), matching summary.ring counters.
        out.write_all(b",\n    \"stageMemoryScope\": \"attempts\",\n    \"stageMemory\": [")?;
        for (i, row) in exp.stage_memory.iter().enumerate() {
            out.write_all(if i == 0 { b"\n      " } else { b",\n      " })?;
            kv(
                out,
                b"{ \"stage\": ",
                stage_name_by_index(usize::from(row.stage_idx)),
                write_json_str,
            )?;
            kv(out, b", \"grossBytes\": ", row.gross_bytes, write_u64)?;
            kv(
                out,
                b", \"netBytes\": ",
                i128::from(row.net_bytes),
                write_i128,
            )?;
            out.write_all(b" }")?;
        }
        close_array(out, false, b"]")?;
    }
    if let Some(gpu) = exp.gpu_summary {
        out.write_all(b",\n    \"gpu\": ")?;
        write!(out, "{{ \"samples\": {}", gpu.samples)?;
        kv(out, b", \"meanMs\": ", gpu.mean_us, write_us_as_ms)?;
        kv(out, b", \"p50Ms\": ", u64::from(gpu.p50_us), write_us_as_ms)?;
        kv(out, b", \"p95Ms\": ", u64::from(gpu.p95_us), write_us_as_ms)?;
        kv(out, b", \"maxMs\": ", u64::from(gpu.max_us), write_us_as_ms)?;
        out.write_all(b" }")?;
    }
    out.write_all(b"\n  }")
}

fn write_spikes(out: &mut ScratchWriter<'_>, exp: &CaptureExport) -> io::Result<()> {
    if exp.spikes.is_empty() {
        return out.write_all(b"[]");
    }
    out.write_all(b"[")?;
    for (i, f) in exp.spikes.iter().enumerate() {
        let alloc = f.has_alloc();
        out.write_all(if i == 0 { b"\n    " } else { b",\n    " })?;
        write!(out, "{{ \"seq\": {}", f.seq)?;
        for (k, v) in [
            ("atMs", Some(f.at_us)),
            ("workMs", f.work_us().map(u64::from)),
            ("pacingMs", Some(u64::from(f.pacing_us()))),
            ("inputToFrameMs", f.input_to_frame_us().map(u64::from)),
        ] {
            write!(out, ", \"{k}\": ")?;
            write_opt(out, v, write_us_as_ms)?;
        }
        write!(out, ", \"pollCount\": {}, \"allocBytes\": ", f.poll_count)?;
        write_opt(out, alloc.then_some(f.ui_alloc_bytes()), write_u64)?;
        out.write_all(b", \"allocCount\": ")?;
        write_opt(out, alloc.then_some(u64::from(f.ui_alloc_count)), write_u64)?;
        out.write_all(b", \"netAllocBytes\": ")?;
        write_opt(
            out,
            alloc.then_some(i128::from(f.ui_net_alloc_bytes())),
            write_i128,
        )?;
        out.write_all(b", \"stagesMs\": ")?;
        if f.stage_valid() {
            out.write_all(b"{")?;
            let mut first = true;
            for idx in 0..EXPORT_STAGE_COUNT {
                let us = f.stage_us(idx);
                if us != 0 {
                    out.write_all(if first { b" " } else { b", " })?;
                    first = false;
                    write_json_str(out, stage_name_by_index(idx))?;
                    kv(out, b": ", u64::from(us), write_us_as_ms)?;
                }
            }
            out.write_all(if first { b"}" } else { b" }" })?;
        } else {
            out.write_all(b"null")?;
        }
        out.write_all(b", \"hostSpansMs\": ")?;
        if f.host_valid() {
            out.write_all(b"{")?;
            let empty = f.host_span_len == 0;
            for (j, entry) in f.host_spans_iter().enumerate() {
                out.write_all(if j == 0 { b" " } else { b", " })?;
                let (stage, span) = resolve_span(exp, entry.stage_idx, entry.span_id);
                write_json_pair_key(out, stage, span)?;
                kv(out, b": ", u64::from(entry.us), write_us_as_ms)?;
            }
            out.write_all(if empty { b"}" } else { b" }" })?;
            out.write_all(b", \"omittedHostMs\": ")?;
            write_us_as_ms(out, u64::from(f.omitted_host_us()))?;
        } else {
            out.write_all(b"null, \"omittedHostMs\": null")?;
        }
        out.write_all(b", \"uninstrumentedRuntimeMs\": ")?;
        let uninstr =
            (f.stage_valid() && f.host_valid()).then_some(u64::from(f.runtime_uninstrumented_us()));
        write_opt(out, uninstr, write_us_as_ms)?;
        let top_sys = f.top_system_from(&exp.top_system_names);
        out.write_all(b", \"topSystem\": ")?;
        write_opt(out, top_sys, write_json_str)?;
        let top_ms = top_sys.map(|_| u64::from(f.top_system_us()));
        out.write_all(b", \"topSystemMs\": ")?;
        write_opt(out, top_ms, write_us_as_ms)?;
        if f.has_gpu_stats() || f.gpu_us().is_some() {
            out.write_all(b", \"gpuMs\": ")?;
            write_opt(out, f.gpu_us().map(u64::from), write_us_as_ms)?;
            out.write_all(b", \"drawCalls\": ")?;
            write_opt(out, f.draw_calls().map(u64::from), write_u64)?;
            out.write_all(b", \"renderPasses\": ")?;
            write_opt(out, f.render_passes().map(u64::from), write_u64)?;
            out.write_all(b", \"damagePct\": ")?;
            write_opt(out, f.damage_pct().map(u64::from), write_u64)?;
        }
        if f.exec_path() != FrameExecPath::Unknown {
            kv(out, b", \"path\": ", f.exec_path().as_str(), write_json_str)?;
        }
        if let Some(why) = f.whole_why_from(&exp.whole_reason_names) {
            kv(out, b", \"wholeWhy\": ", why, write_json_str)?;
        }
        if f.paint_passes() != 1 {
            write!(out, ", \"paintPasses\": {}", f.paint_passes())?;
        }
        if f.pacing_code() != FramePacingCode::Unknown {
            kv(
                out,
                b", \"pacing\": ",
                f.pacing_code().as_str(),
                write_json_str,
            )?;
        }
        if let Some(wait_us) = f.present_wait_us() {
            kv(
                out,
                b", \"presentWaitMs\": ",
                u64::from(wait_us),
                write_us_as_ms,
            )?;
        }
        if let Some(dt_us) = f.present_dt_us() {
            kv(out, b", \"presentDtMs\": ", u64::from(dt_us), write_us_as_ms)?;
        }
        if let Some(lag_us) = f.target_lag_us() {
            kv(
                out,
                b", \"targetLagMs\": ",
                i128::from(lag_us),
                write_signed_us_as_ms,
            )?;
        }
        out.write_all(b" }")?;
    }
    out.write_all(b"\n  ]")
}

fn write_frames(out: &mut ScratchWriter<'_>, exp: &CaptureExport) -> io::Result<()> {
    let seq_base = exp.frames.first().map_or(0, |f| f.seq);
    let at_base_us = exp.frames.first().map_or(0, |f| f.at_us);
    let has_net_alloc_col = exp.frames.iter().any(ExportFrame::has_alloc);
    let has_diag_cols = has_net_alloc_col || exp.frames.iter().any(ExportFrame::has_diag_cols);
    let has_gpu_cols = has_diag_cols
        || exp
            .frames
            .iter()
            .any(|f| f.has_gpu_stats() || f.gpu_us().is_some());
    let cols = if has_net_alloc_col {
        "[\"dSeq\",\"dAtUs\",\"outcome\",\"workUs\",\"pacingUs\",\"inToFrUs\",\"pollN\",\"flags\",\"allocB\",\"allocN\",\"stages\",\"hostSpans\",\"omittedHostUs\",\"rtUninstrUs\",\"topSys\",\"topSysUs\",\"gpuUs\",\"drawCalls\",\"renderPasses\",\"damagePct\",\"path\",\"wholeWhy\",\"paintPasses\",\"pacing\",\"presentWaitUs\",\"presentDtUs\",\"targetLagUs\",\"netAllocB\"]"
    } else if has_diag_cols {
        "[\"dSeq\",\"dAtUs\",\"outcome\",\"workUs\",\"pacingUs\",\"inToFrUs\",\"pollN\",\"flags\",\"allocB\",\"allocN\",\"stages\",\"hostSpans\",\"omittedHostUs\",\"rtUninstrUs\",\"topSys\",\"topSysUs\",\"gpuUs\",\"drawCalls\",\"renderPasses\",\"damagePct\",\"path\",\"wholeWhy\",\"paintPasses\",\"pacing\",\"presentWaitUs\",\"presentDtUs\",\"targetLagUs\"]"
    } else if has_gpu_cols {
        "[\"dSeq\",\"dAtUs\",\"outcome\",\"workUs\",\"pacingUs\",\"inToFrUs\",\"pollN\",\"flags\",\"allocB\",\"allocN\",\"stages\",\"hostSpans\",\"omittedHostUs\",\"rtUninstrUs\",\"topSys\",\"topSysUs\",\"gpuUs\",\"drawCalls\",\"renderPasses\",\"damagePct\"]"
    } else {
        "[\"dSeq\",\"dAtUs\",\"outcome\",\"workUs\",\"pacingUs\",\"inToFrUs\",\"pollN\",\"flags\",\"allocB\",\"allocN\",\"stages\",\"hostSpans\",\"omittedHostUs\",\"rtUninstrUs\",\"topSys\",\"topSysUs\"]"
    };
    write!(
        out,
        "{{\n    \"seqBase\": {seq_base},\n    \"atBaseUs\": {at_base_us},\n    \"cols\": {cols},\n    \"rows\": ["
    )?;
    for (i, f) in exp.frames.iter().enumerate() {
        out.write_all(if i == 0 { b"\n      [" } else { b",\n      [" })?;
        write_i128(out, i128::from(f.seq) - i128::from(seq_base))?;
        out.write_all(b",")?;
        write_i128(out, i128::from(f.at_us) - i128::from(at_base_us))?;
        write_comma_u64(out, outcome_index(f.outcome) as u64)?;
        write_comma_opt_u64(out, f.work_us().map(u64::from))?;
        write_comma_u64(out, u64::from(f.pacing_us()))?;
        write_comma_opt_u64(out, f.input_to_frame_us().map(u64::from))?;
        write_comma_u64(out, u64::from(f.poll_count))?;
        write_comma_u64(out, u64::from(f.flags))?;
        write_comma_opt_u64(out, f.has_alloc().then_some(f.ui_alloc_bytes()))?;
        write_comma_opt_u64(out, f.has_alloc().then_some(u64::from(f.ui_alloc_count)))?;
        out.write_all(b",")?;
        if f.stage_valid() {
            out.write_all(b"[")?;
            let mut first = true;
            for idx in 0..EXPORT_STAGE_COUNT {
                let us = f.stage_us(idx);
                if us != 0 {
                    if !first {
                        out.write_all(b",")?;
                    }
                    first = false;
                    write_u64(out, idx as u64)?;
                    write_comma_u64(out, u64::from(us))?;
                }
            }
            out.write_all(b"]")?;
        } else {
            out.write_all(b"null")?;
        }
        out.write_all(b",")?;
        if f.host_valid() {
            out.write_all(b"[")?;
            for (j, entry) in f.host_spans_iter().enumerate() {
                if j > 0 {
                    out.write_all(b",")?;
                }
                write_u64(out, u64::from(entry.stage_idx))?;
                write_comma_u64(out, u64::from(entry.span_id))?;
                write_comma_u64(out, u64::from(entry.us))?;
            }
            out.write_all(b"]")?;
        } else {
            out.write_all(b"null")?;
        }
        write_comma_opt_u64(
            out,
            f.host_valid().then_some(u64::from(f.omitted_host_us())),
        )?;
        let uninstr =
            (f.stage_valid() && f.host_valid()).then_some(u64::from(f.runtime_uninstrumented_us()));
        write_comma_opt_u64(out, uninstr)?;
        let top_sys = f.top_system_from(&exp.top_system_names);
        out.write_all(b",")?;
        write_opt(out, top_sys, write_json_str)?;
        write_comma_opt_u64(out, top_sys.map(|_| u64::from(f.top_system_us())))?;
        if has_gpu_cols {
            write_comma_opt_u64(out, f.gpu_us().map(u64::from))?;
            write_comma_opt_u64(out, f.draw_calls().map(u64::from))?;
            write_comma_opt_u64(out, f.render_passes().map(u64::from))?;
            write_comma_opt_u64(out, f.damage_pct().map(u64::from))?;
        }
        if has_diag_cols {
            write_comma_u64(out, u64::from(f.exec_path().as_u8()))?;
            write_comma_opt_u64(out, f.whole_why_idx().checked_sub(1).map(u64::from))?;
            write_comma_u64(out, u64::from(f.paint_passes()))?;
            write_comma_u64(out, u64::from(f.pacing_code().as_u8()))?;
            write_comma_opt_u64(out, f.present_wait_us().map(u64::from))?;
            write_comma_opt_u64(out, f.present_dt_us().map(u64::from))?;
            write_comma_opt_i64(out, f.target_lag_us().map(i64::from))?;
        }
        if has_net_alloc_col {
            write_comma_opt_i64(out, f.has_alloc().then_some(f.ui_net_alloc_bytes()))?;
        }
        out.write_all(b"]")?;
    }
    close_array(out, exp.frames.is_empty(), b"]\n  }")
}

fn write_bin_range(out: &mut ScratchWriter<'_>, range: Option<BinRange>) -> io::Result<()> {
    let Some(r) = range else {
        return out.write_all(b"null");
    };
    out.write_all(b"[")?;
    write_us_as_ms(out, nanos_to_us_round_u64(r.lower.as_nanos()))?;
    out.write_all(b", ")?;
    let hi = r
        .upper_exclusive
        .map(|h| nanos_to_us_round_u64(h.as_nanos()));
    write_opt(out, hi, write_us_as_ms)?;
    out.write_all(b"]")
}

fn write_cache_counts(out: &mut ScratchWriter<'_>, counts: CacheCounts) -> io::Result<()> {
    write!(
        out,
        "{{ \"hits\": {}, \"misses\": {}, \"hitRate\": ",
        counts.hits, counts.misses
    )?;
    write_opt(out, counts.hit_rate(), write_f64)?;
    out.write_all(b" }")
}