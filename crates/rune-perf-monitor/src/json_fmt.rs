//! Zero-dependency RFC 8259 JSON serializer for [`CaptureExport`] and UTC RFC 3339 formatter.

use std::io::{self, Write};

use rune_perf::live::{BinRange, BudgetVerdict, CacheCounts};

use crate::activity::Activity;
use crate::export::{CaptureExport, EXPORT_SCHEMA_VERSION};
use crate::export_ring::outcome_index;
use crate::monitor::Capture;
use crate::spans::nanos_to_us_round_u64;
use crate::stages::{STAGE_NAMES, stage_name_by_index};

pub(crate) fn write_capture_json(exp: &CaptureExport, out: &mut impl Write) -> io::Result<()> {
    out.write_all(b"{\n  \"schema\": ")?;
    write_json_str(out, EXPORT_SCHEMA_VERSION)?;
    out.write_all(b",\n  \"exportedAt\": ")?;
    match exp.meta.exported_at_ms {
        Some(ms) => format_utc_iso8601_ms(ms, out)?,
        None => out.write_all(b"null")?,
    }
    out.write_all(b",\n  \"meta\": ")?;
    write_meta(exp, out)?;
    out.write_all(b",\n  \"dictionaries\": ")?;
    write_dictionaries(exp, out)?;
    out.write_all(b",\n  \"summary\": ")?;
    write_summary(exp, out)?;
    if let Some(fp) = exp.fast_paths.as_deref() {
        out.write_all(b",\n  \"fastPaths\": ")?;
        write_fast_paths(fp, out)?;
    }
    out.write_all(b",\n  \"spikes\": ")?;
    write_spikes(exp, out)?;
    out.write_all(b",\n  \"memory\": ")?;
    write_memory(exp, out)?;
    out.write_all(b",\n  \"frames\": ")?;
    write_frames(exp, out)?;
    out.write_all(b"\n}\n")
}

fn write_meta(exp: &CaptureExport, out: &mut impl Write) -> io::Result<()> {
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
        if i > 0 {
            out.write_all(b", ")?;
        }
        write!(out, "\"{k}\": ")?;
        write_json_str(out, v)?;
    }
    out.write_all(b", \"displayHz\": ")?;
    write_opt_f32(out, m.display_hz)?;
    out.write_all(b", \"scaleFactor\": ")?;
    write_f32(out, m.scale_factor)?;
    write!(
        out,
        ", \"viewport\": [{}, {}], \"windowCount\": {}, \"tabCount\": {}, \"runningPluginCount\": {}, \"serverCount\": {} }}",
        m.viewport[0],
        m.viewport[1],
        m.window_count,
        m.tab_count,
        m.running_plugin_count,
        m.server_count,
    )
}

fn write_dictionaries(exp: &CaptureExport, out: &mut impl Write) -> io::Result<()> {
    out.write_all(b"{\n    \"stages\": [")?;
    for (i, &name) in STAGE_NAMES.iter().enumerate() {
        if i > 0 {
            out.write_all(b", ")?;
        }
        write_json_str(out, name)?;
    }
    out.write_all(b"],\n    \"hostSpans\": [")?;
    for (i, &name) in exp.host_span_table.names().iter().enumerate() {
        if i > 0 {
            out.write_all(b", ")?;
        }
        write_json_str(out, name)?;
    }
    out.write_all(b"],\n    \"outcomes\": [\"drawn\", \"unchanged\", \"skipped\"]\n  }")
}

fn write_summary(exp: &CaptureExport, out: &mut impl Write) -> io::Result<()> {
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
        Activity::Active { drawn_hz } => {
            out.write_all(b"{ \"kind\": \"active\", \"drawnHz\": ")?;
            write_f64(out, drawn_hz)?;
            out.write_all(b" }")?;
        }
        Activity::PhantomWake { unchanged_hz } => {
            out.write_all(b"{ \"kind\": \"phantomWake\", \"unchangedHz\": ")?;
            write_f64(out, unchanged_hz)?;
            out.write_all(b" }")?;
        }
    }
    out.write_all(b",\n    \"budgetMs\": ")?;
    write_us_as_ms(out, exp.budget_us)?;

    let r = &exp.rolling;
    write!(
        out,
        ",\n    \"rollingWindow\": {{ \"samples\": {}, \"breaches\": {}, \"p50\": ",
        r.samples, r.breaches
    )?;
    write_bin_range(out, r.p50)?;
    out.write_all(b", \"p95\": ")?;
    write_bin_range(out, r.p95)?;
    out.write_all(b", \"p99\": ")?;
    write_bin_range(out, r.p99)?;
    out.write_all(b", \"p995\": ")?;
    write_bin_range(out, r.p995)?;
    out.write_all(b", \"meanMs\": ")?;
    write_opt_us_as_ms(out, r.mean_us)?;
    out.write_all(b", \"maxMs\": ")?;
    write_opt_us_as_ms(out, r.max_us)?;
    out.write_all(b", \"inputToFrameP95Ms\": ")?;
    write_opt_us_as_ms(out, r.input_to_frame_p95_us)?;
    out.write_all(b", \"meanAllocBytes\": ")?;
    write_opt_f64(out, r.mean_alloc_bytes)?;
    out.write_all(b", \"dominantBreachStage\": ")?;
    write_opt_str(out, r.dominant_breach_stage)?;

    out.write_all(b" },\n    \"caches\": { \"memo\": ")?;
    write_cache_counts(out, exp.memo_cache)?;
    out.write_all(b", \"paint\": ")?;
    write_cache_counts(out, exp.paint_cache)?;
    out.write_all(b", \"app\": ")?;
    write_cache_counts(out, exp.app_cache)?;

    let g = &exp.ring;
    write!(
        out,
        " }},\n    \"ring\": {{ \"retained\": {}, \"capacity\": {}, \"spanMs\": ",
        g.retained, g.capacity
    )?;
    write_us_as_ms(out, g.span_us)?;
    write!(
        out,
        ", \"outcomeCounts\": {{ \"drawn\": {}, \"unchanged\": {}, \"skipped\": {} }}, \"omittedQuietAttempts\": {}, \"hostUnavailableCount\": {} }}",
        g.outcome_counts[0],
        g.outcome_counts[1],
        g.outcome_counts[2],
        g.omitted_quiet_attempts,
        g.host_unavailable_count,
    )?;

    out.write_all(b",\n    \"topHostSpans\": [")?;
    for (i, item) in exp.top_host_spans.iter().enumerate() {
        out.write_all(if i == 0 { b"\n      " } else { b",\n      " })?;
        let stage = stage_name_by_index(usize::from(item.stage_idx));
        let span = exp
            .host_span_table
            .name_by_index(usize::from(item.span_id))
            .unwrap_or("unknown");
        out.write_all(b"{ \"stage\": ")?;
        write_json_str(out, stage)?;
        out.write_all(b", \"span\": ")?;
        write_json_str(out, span)?;
        out.write_all(b", \"totalMs\": ")?;
        write_us_as_ms(out, item.total_us)?;
        out.write_all(b", \"maxMs\": ")?;
        write_us_as_ms(out, u64::from(item.max_us))?;
        out.write_all(b", \"breachTotalMs\": ")?;
        write_us_as_ms(out, item.breach_total_us)?;
        out.write_all(b", \"count\": ")?;
        write_u64(out, u64::from(item.count))?;
        out.write_all(b" }")?;
    }
    if !exp.top_host_spans.is_empty() {
        out.write_all(b"\n    ")?;
    }
    out.write_all(b"],\n    \"topSystems\": [")?;
    for (i, sys) in exp.top_systems.iter().enumerate() {
        out.write_all(if i == 0 { b"\n      " } else { b",\n      " })?;
        out.write_all(b"{ \"name\": ")?;
        write_json_str(out, sys.name)?;
        out.write_all(b", \"totalMs\": ")?;
        write_us_as_ms(out, sys.total_us)?;
        out.write_all(b", \"maxMs\": ")?;
        write_us_as_ms(out, u64::from(sys.max_us))?;
        out.write_all(b", \"count\": ")?;
        write_u64(out, u64::from(sys.count))?;
        out.write_all(b" }")?;
    }
    if !exp.top_systems.is_empty() {
        out.write_all(b"\n    ")?;
    }
    out.write_all(b"]\n  }")
}

fn write_fast_paths(fp: &crate::FastPathsReport, out: &mut impl Write) -> io::Result<()> {
    let r = &fp.remount;
    let b = &r.blockers;
    write!(
        out,
        "{{\n    \"remount\": {{\n      \"observedSamples\": {},\n      \"intervalResets\": {},\n      \"bounded\": {},\n      \"blocked\": {},\n      \"classified\": {},\n      \"boundedRate\": ",
        r.observed_samples,
        r.interval_resets,
        r.bounded,
        r.blocked(),
        r.classified(),
    )?;
    write_opt_f64(out, r.bounded_rate())?;
    write!(
        out,
        ",\n      \"blockers\": {{ \"multiOrItems\": {}, \"sizingOrEpoch\": {}, \"scrollport\": {}, \"boundaryStyle\": {}, \"interiorHazard\": {}, \"crossBoundary\": {}, \"postCheck\": {} }}\n    }}",
        b.multi_or_items,
        b.sizing_or_epoch,
        b.scrollport,
        b.boundary_style,
        b.interior_hazard,
        b.cross_boundary,
        b.post_check,
    )?;
    if let Some(u) = &fp.upload {
        let rr = &u.reject_reasons;
        write!(
            out,
            ",\n    \"upload\": {{\n      \"observedSamples\": {},\n      \"intervalResets\": {},\n      \"writeCalls\": {},\n      \"prefixHits\": {},\n      \"prefixFallbacks\": {},\n      \"candidateCalls\": {},\n      \"noCandidateCalls\": {},\n      \"patchedCalls\": {},\n      \"candidateHitRate\": ",
            u.observed_samples,
            u.interval_resets,
            u.write_calls,
            u.prefix_hits,
            u.prefix_fallbacks,
            u.candidate_calls(),
            u.no_candidate_calls,
            u.patched_calls,
        )?;
        write_opt_f64(out, u.candidate_hit_rate())?;
        out.write_all(b",\n      \"writeCallHitRate\": ")?;
        write_opt_f64(out, u.write_call_hit_rate())?;
        write!(
            out,
            ",\n      \"skippedPrefixInstances\": {},\n      \"skippedPrefixBytes\": {},\n      \"scannedInstances\": {},\n      \"scannedBytes\": {},\n      \"comparedInstances\": {},\n      \"proofComparedInstances\": {},\n      \"uploadedSpans\": {},\n      \"uploadedInstances\": {},\n      \"uploadedBytes\": {},\n      \"rejectReasons\": {{ \"noShadowBaseline\": {}, \"streamOrPaintMismatch\": {}, \"deviceOrBufferChanged\": {}, \"atlasEpochChanged\": {}, \"imageEpochChanged\": {}, \"surfaceOrEnvChanged\": {}, \"layerOrEffectActive\": {}, \"guardMismatch\": {} }}\n    }}",
            u.skipped_prefix_instances,
            u.skipped_prefix_bytes,
            u.scanned_instances,
            u.scanned_bytes,
            u.compared_instances,
            u.proof_compared_instances,
            u.uploaded_spans,
            u.uploaded_instances,
            u.uploaded_bytes,
            rr.no_shadow_baseline,
            rr.stream_or_paint_mismatch,
            rr.device_or_buffer_changed,
            rr.atlas_epoch_changed,
            rr.image_epoch_changed,
            rr.surface_or_env_changed,
            rr.layer_or_effect_active,
            rr.guard_mismatch,
        )?;
    }
    out.write_all(b"\n  }")
}

fn write_spikes(exp: &CaptureExport, out: &mut impl Write) -> io::Result<()> {
    if exp.spikes.is_empty() {
        return out.write_all(b"[]");
    }
    out.write_all(b"[")?;
    for (i, f) in exp.spikes.iter().enumerate() {
        out.write_all(if i == 0 { b"\n    " } else { b",\n    " })?;
        out.write_all(b"{ \"seq\": ")?;
        write_u64(out, f.seq)?;
        out.write_all(b", \"atMs\": ")?;
        write_us_as_ms(out, f.at_us)?;
        out.write_all(b", \"workMs\": ")?;
        write_opt_us_as_ms(out, f.work_us.map(u64::from))?;
        out.write_all(b", \"pacingMs\": ")?;
        write_us_as_ms(out, u64::from(f.pacing_us))?;
        out.write_all(b", \"inputToFrameMs\": ")?;
        write_opt_us_as_ms(out, f.input_to_frame_us.map(u64::from))?;
        out.write_all(b", \"pollCount\": ")?;
        write_u64(out, u64::from(f.poll_count))?;
        out.write_all(b", \"allocBytes\": ")?;
        write_opt_u64(out, f.has_alloc().then_some(f.ui_alloc_bytes))?;
        out.write_all(b", \"allocCount\": ")?;
        write_opt_u32(out, f.has_alloc().then_some(f.ui_alloc_count))?;
        out.write_all(b", \"stagesMs\": ")?;
        if f.stage_valid() {
            out.write_all(b"{")?;
            let mut first = true;
            for (idx, &us) in f.stages_us.iter().enumerate() {
                if us == 0 {
                    continue;
                }
                out.write_all(if first { b" " } else { b", " })?;
                first = false;
                write_json_str(out, stage_name_by_index(idx))?;
                out.write_all(b": ")?;
                write_us_as_ms(out, u64::from(us))?;
            }
            out.write_all(if first { b"}" } else { b" }" })?;
        } else {
            out.write_all(b"null")?;
        }
        out.write_all(b", \"hostSpansMs\": ")?;
        if f.host_valid() {
            out.write_all(b"{")?;
            let mut first = true;
            for entry in f.host_span_slice() {
                out.write_all(if first { b" " } else { b", " })?;
                first = false;
                let stage = stage_name_by_index(usize::from(entry.stage_idx));
                let span = exp
                    .host_span_table
                    .name_by_index(usize::from(entry.span_id))
                    .unwrap_or("unknown");
                write_json_pair_key(out, stage, span)?;
                out.write_all(b": ")?;
                write_us_as_ms(out, u64::from(entry.us))?;
            }
            out.write_all(if first { b"}" } else { b" }" })?;
            out.write_all(b", \"omittedHostMs\": ")?;
            write_us_as_ms(out, u64::from(f.omitted_host_us))?;
        } else {
            out.write_all(b"null, \"omittedHostMs\": null")?;
        }
        out.write_all(b", \"uninstrumentedRuntimeMs\": ")?;
        if f.stage_valid() && f.host_valid() {
            write_us_as_ms(out, u64::from(f.runtime_uninstrumented_us))?;
        } else {
            out.write_all(b"null")?;
        }
        out.write_all(b", \"topSystem\": ")?;
        write_opt_str(out, f.top_system)?;
        out.write_all(b", \"topSystemMs\": ")?;
        write_opt_us_as_ms(out, f.top_system.map(|_| u64::from(f.top_system_us)))?;
        out.write_all(b" }")?;
    }
    out.write_all(b"\n  ]")
}

fn write_memory(exp: &CaptureExport, out: &mut impl Write) -> io::Result<()> {
    out.write_all(b"{\n    \"status\": ")?;
    write_json_str(out, exp.process_status)?;
    out.write_all(b",\n    \"primary\": ")?;
    write_json_str(out, exp.memory_primary)?;
    out.write_all(b",\n    \"slopeRssBytesPerSec\": ")?;
    write_opt_f64(out, exp.slope_rss_bytes_per_sec)?;
    out.write_all(b",\n    \"lastRestReclaim\": ")?;
    match exp.last_rest_reclaim {
        Some(r) => {
            out.write_all(b"{ \"atMs\": ")?;
            write_signed_us_as_ms(out, r.at_us_signed)?;
            write!(out, ", \"deltaBytes\": {} }}", r.delta_bytes)?;
        }
        None => out.write_all(b"null")?,
    }
    if !exp.memory_breakdown.is_empty() {
        out.write_all(b",\n    \"breakdown\": {")?;
        for (i, &(name, bytes)) in exp.memory_breakdown.iter().enumerate() {
            out.write_all(if i == 0 { b" " } else { b", " })?;
            write_json_str(out, name)?;
            out.write_all(b": ")?;
            write_u64(out, bytes)?;
        }
        out.write_all(b" }")?;
    }
    if let Some(res) = exp.residency {
        write_residency(res, out)?;
    }
    out.write_all(
        b",\n    \"cols\": [\"atMs\",\"rss\",\"footprint\",\"commit\",\"heapLive\",\"rssPeak\",\"footprintPeak\",\"anonRss\"],\n    \"rows\": [",
    )?;
    for (i, row) in exp.memory_rows.iter().enumerate() {
        out.write_all(if i == 0 { b"\n      [" } else { b",\n      [" })?;
        write_signed_us_as_ms(out, row.at_us_signed)?;
        write_comma_opt_u64(out, row.rss)?;
        write_comma_opt_u64(out, row.footprint)?;
        write_comma_opt_u64(out, row.commit)?;
        out.write_all(b",")?;
        write_opt_i64(out, row.heap_live)?;
        write_comma_opt_u64(out, row.rss_peak)?;
        write_comma_opt_u64(out, row.footprint_peak)?;
        write_comma_opt_u64(out, row.anon_rss)?;
        out.write_all(b"]")?;
    }
    if !exp.memory_rows.is_empty() {
        out.write_all(b"\n    ")?;
    }
    out.write_all(b"]\n  }")
}

fn write_owner_residency(
    r: rune::render::OwnerResidency,
    domain: Option<&'static str>,
    out: &mut impl Write,
) -> io::Result<()> {
    out.write_all(b"{ ")?;
    if let Some(d) = domain {
        out.write_all(b"\"domain\": ")?;
        write_json_str(out, d)?;
        out.write_all(b", ")?;
    }
    write!(
        out,
        "\"allocated\": {}, \"used\": {}, \"pinned\": {}, \"evictable\": {}, \"inFlight\": {}, \"allocations\": {} }}",
        r.allocated_bytes,
        r.used_bytes,
        r.pinned_bytes,
        r.evictable_bytes,
        r.in_flight_bytes,
        r.allocations,
    )
}

fn write_residency(res: rune::render::WindowResidency, out: &mut impl Write) -> io::Result<()> {
    write!(
        out,
        ",\n    \"residency\": {{\n      \"deviceEpoch\": {},\n      \"windowId\": {},\n      \"gpuLogical\": ",
        res.device_epoch, res.window_id,
    )?;
    write_owner_residency(res.gpu_logical_totals(), None, out)?;
    out.write_all(b",\n      \"cpuHeap\": ")?;
    write_owner_residency(res.cpu_heap_totals(), None, out)?;
    out.write_all(b",\n      \"owners\": {")?;
    for (i, (owner, r)) in res.iter().enumerate() {
        out.write_all(if i == 0 {
            b"\n        "
        } else {
            b",\n        "
        })?;
        write_json_str(out, owner.as_str())?;
        out.write_all(b": ")?;
        write_owner_residency(r, Some(owner.domain().as_str()), out)?;
    }
    out.write_all(b"\n      }\n    }")
}

fn write_frames(exp: &CaptureExport, out: &mut impl Write) -> io::Result<()> {
    let seq_base = exp.frames.first().map_or(0, |f| f.seq);
    let at_base_us = exp.frames.first().map_or(0, |f| f.at_us);
    write!(
        out,
        "{{\n    \"seqBase\": {seq_base},\n    \"atBaseUs\": {at_base_us},\n    \"cols\": [\"dSeq\",\"dAtUs\",\"outcome\",\"workUs\",\"pacingUs\",\"inToFrUs\",\"pollN\",\"flags\",\"allocB\",\"allocN\",\"stages\",\"hostSpans\",\"omittedHostUs\",\"rtUninstrUs\",\"topSys\",\"topSysUs\"],\n    \"rows\": ["
    )?;
    for (i, f) in exp.frames.iter().enumerate() {
        let d_seq = i128::from(f.seq) - i128::from(seq_base);
        let d_at = i128::from(f.at_us) - i128::from(at_base_us);
        out.write_all(if i == 0 { b"\n      [" } else { b",\n      [" })?;
        write_i128(out, d_seq)?;
        out.write_all(b",")?;
        write_i128(out, d_at)?;
        write_comma_u64(out, outcome_index(f.outcome) as u64)?;
        write_comma_opt_u64(out, f.work_us.map(u64::from))?;
        write_comma_u64(out, u64::from(f.pacing_us))?;
        write_comma_opt_u64(out, f.input_to_frame_us.map(u64::from))?;
        write_comma_u64(out, u64::from(f.poll_count))?;
        write_comma_u64(out, u64::from(f.flags))?;
        write_comma_opt_u64(out, f.has_alloc().then_some(f.ui_alloc_bytes))?;
        write_comma_opt_u64(out, f.has_alloc().then_some(u64::from(f.ui_alloc_count)))?;
        out.write_all(b",")?;
        if f.stage_valid() {
            out.write_all(b"[")?;
            let mut first = true;
            for (idx, &us) in f.stages_us.iter().enumerate() {
                if us == 0 {
                    continue;
                }
                if !first {
                    out.write_all(b",")?;
                }
                first = false;
                write_u64(out, idx as u64)?;
                write_comma_u64(out, u64::from(us))?;
            }
            out.write_all(b"]")?;
        } else {
            out.write_all(b"null")?;
        }
        out.write_all(b",")?;
        if f.host_valid() {
            out.write_all(b"[")?;
            for (j, entry) in f.host_span_slice().iter().enumerate() {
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
        write_comma_opt_u64(out, f.host_valid().then_some(u64::from(f.omitted_host_us)))?;
        write_comma_opt_u64(
            out,
            (f.stage_valid() && f.host_valid()).then_some(u64::from(f.runtime_uninstrumented_us)),
        )?;
        out.write_all(b",")?;
        write_opt_str(out, f.top_system)?;
        write_comma_opt_u64(out, f.top_system.map(|_| u64::from(f.top_system_us)))?;
        out.write_all(b"]")?;
    }
    if !exp.frames.is_empty() {
        out.write_all(b"\n    ")?;
    }
    out.write_all(b"]\n  }")
}

pub(crate) fn write_json_str(out: &mut impl Write, s: &str) -> io::Result<()> {
    out.write_all(b"\"")?;
    write_json_escaped_inner(out, s)?;
    out.write_all(b"\"")
}

fn write_json_pair_key(out: &mut impl Write, stage: &str, span: &str) -> io::Result<()> {
    out.write_all(b"\"")?;
    write_json_escaped_inner(out, stage)?;
    out.write_all(b"/")?;
    write_json_escaped_inner(out, span)?;
    out.write_all(b"\"")
}

fn write_json_escaped_inner(out: &mut impl Write, s: &str) -> io::Result<()> {
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let esc: Option<&[u8]> = match b {
            b'"' => Some(b"\\\""),
            b'\\' => Some(b"\\\\"),
            0x08 => Some(b"\\b"),
            0x0C => Some(b"\\f"),
            b'\n' => Some(b"\\n"),
            b'\r' => Some(b"\\r"),
            b'\t' => Some(b"\\t"),
            0x00..=0x1F => None,
            _ => continue,
        };
        if start < i {
            out.write_all(&bytes[start..i])?;
        }
        if let Some(seq) = esc {
            out.write_all(seq)?;
        } else {
            write!(out, "\\u{b:04x}")?;
        }
        start = i + 1;
    }
    if start < bytes.len() {
        out.write_all(&bytes[start..])?;
    }
    Ok(())
}

fn write_opt_str(out: &mut impl Write, v: Option<&str>) -> io::Result<()> {
    match v {
        Some(s) => write_json_str(out, s),
        None => out.write_all(b"null"),
    }
}

fn write_f32(out: &mut impl Write, v: f32) -> io::Result<()> {
    if !v.is_finite() {
        out.write_all(b"null")
    } else {
        write!(out, "{}", if v == 0.0 { 0.0 } else { v })
    }
}

fn write_opt_f32(out: &mut impl Write, v: Option<f32>) -> io::Result<()> {
    match v {
        Some(n) => write_f32(out, n),
        None => out.write_all(b"null"),
    }
}

fn write_f64(out: &mut impl Write, v: f64) -> io::Result<()> {
    if !v.is_finite() {
        out.write_all(b"null")
    } else {
        write!(out, "{}", if v == 0.0 { 0.0 } else { v })
    }
}

fn write_opt_f64(out: &mut impl Write, v: Option<f64>) -> io::Result<()> {
    match v {
        Some(n) => write_f64(out, n),
        None => out.write_all(b"null"),
    }
}

#[inline]
fn fmt_u64_tail(buf: &mut [u8], mut pos: usize, mut n: u64) -> usize {
    loop {
        pos -= 1;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            return pos;
        }
    }
}

#[inline]
fn write_u64(out: &mut impl Write, n: u64) -> io::Result<()> {
    let mut buf = [0u8; 20];
    let pos = fmt_u64_tail(&mut buf, buf.len(), n);
    out.write_all(&buf[pos..])
}

#[inline]
fn write_comma_u64(out: &mut impl Write, n: u64) -> io::Result<()> {
    let mut buf = [0u8; 21];
    let pos = fmt_u64_tail(&mut buf, buf.len(), n);
    buf[pos - 1] = b',';
    out.write_all(&buf[pos - 1..])
}

#[inline]
fn write_i128(out: &mut impl Write, n: i128) -> io::Result<()> {
    let mut buf = [0u8; 40];
    let mut v = n.unsigned_abs();
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    if n < 0 {
        i -= 1;
        buf[i] = b'-';
    }
    out.write_all(&buf[i..])
}

fn write_opt_u32(out: &mut impl Write, v: Option<u32>) -> io::Result<()> {
    match v {
        Some(n) => write_u64(out, u64::from(n)),
        None => out.write_all(b"null"),
    }
}

fn write_opt_u64(out: &mut impl Write, v: Option<u64>) -> io::Result<()> {
    match v {
        Some(n) => write_u64(out, n),
        None => out.write_all(b"null"),
    }
}

#[inline]
fn write_comma_opt_u64(out: &mut impl Write, v: Option<u64>) -> io::Result<()> {
    match v {
        Some(n) => write_comma_u64(out, n),
        None => out.write_all(b",null"),
    }
}

fn write_opt_i64(out: &mut impl Write, v: Option<i64>) -> io::Result<()> {
    match v {
        Some(n) => write_i128(out, i128::from(n)),
        None => out.write_all(b"null"),
    }
}

fn write_us_as_ms(out: &mut impl Write, us: u64) -> io::Result<()> {
    let mut buf = [0u8; 24];
    let (whole, frac) = (us / 1_000, (us % 1_000) as u16);
    let mut pos = buf.len();
    if frac != 0 {
        let digits = [
            (frac / 100) as u8,
            ((frac / 10) % 10) as u8,
            (frac % 10) as u8,
        ];
        let keep = if digits[2] != 0 {
            3
        } else if digits[1] != 0 {
            2
        } else {
            1
        };
        for &d in digits[..keep].iter().rev() {
            pos -= 1;
            buf[pos] = b'0' + d;
        }
        pos -= 1;
        buf[pos] = b'.';
    }
    pos = fmt_u64_tail(&mut buf, pos, whole);
    out.write_all(&buf[pos..])
}

fn write_signed_us_as_ms(out: &mut impl Write, us: i128) -> io::Result<()> {
    if us < 0 {
        out.write_all(b"-")?;
        write_us_as_ms(out, us.unsigned_abs().min(u128::from(u64::MAX)) as u64)
    } else {
        write_us_as_ms(out, (us as u128).min(u128::from(u64::MAX)) as u64)
    }
}

fn write_opt_us_as_ms(out: &mut impl Write, us: Option<u64>) -> io::Result<()> {
    match us {
        Some(v) => write_us_as_ms(out, v),
        None => out.write_all(b"null"),
    }
}

fn write_bin_range(out: &mut impl Write, range: Option<BinRange>) -> io::Result<()> {
    let Some(r) = range else {
        return out.write_all(b"null");
    };
    out.write_all(b"[")?;
    write_us_as_ms(out, nanos_to_us_round_u64(r.lower.as_nanos()))?;
    out.write_all(b", ")?;
    match r.upper_exclusive {
        Some(hi) => write_us_as_ms(out, nanos_to_us_round_u64(hi.as_nanos()))?,
        None => out.write_all(b"null")?,
    }
    out.write_all(b"]")
}

fn write_cache_counts(out: &mut impl Write, counts: CacheCounts) -> io::Result<()> {
    write!(
        out,
        "{{ \"hits\": {}, \"misses\": {}, \"hitRate\": ",
        counts.hits, counts.misses
    )?;
    write_opt_f64(out, counts.hit_rate())?;
    out.write_all(b" }")
}

/// Pure-integer proleptic Gregorian UTC RFC 3339 formatter (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
/// Writes `null` when the computed year exceeds 4 digits (`> 9999`).
fn format_utc_iso8601_ms(ms: u64, out: &mut impl Write) -> io::Result<()> {
    let (total_secs, millis) = (ms / 1_000, ms % 1_000);
    let secs_of_day = total_secs % 86_400;
    let days = (total_secs / 86_400) as i64;
    let (hour, minute, second) = (
        secs_of_day / 3_600,
        (secs_of_day % 3_600) / 60,
        secs_of_day % 60,
    );

    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    if !(0..=9_999).contains(&year) {
        return out.write_all(b"null");
    }

    write!(
        out,
        "\"{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z\""
    )
}
