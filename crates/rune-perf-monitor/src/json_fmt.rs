//! Zero-dependency RFC 8259 JSON serializer for [`CaptureExport`] and UTC RFC 3339 formatter.

use std::io::{self, Write};

use rune::render::residency::LayerSurfacePools;
use rune_perf::live::{BinRange, BudgetVerdict, CacheCounts};

use crate::activity::Activity;
use crate::export::{CaptureExport, EXPORT_SCHEMA_VERSION};
use crate::export_ring::outcome_index;
use crate::monitor::Capture;
use crate::spans::nanos_to_us_round_u64;
use crate::stages::{EXPORT_STAGE_COUNT, STAGE_NAMES, stage_name_by_index};

pub(crate) fn write_capture_json(exp: &CaptureExport, out: &mut impl Write) -> io::Result<()> {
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
    out.write_all(b"\n}\n")
}

fn kv<T, W: Write>(
    out: &mut W,
    prefix: &[u8],
    v: T,
    f: impl FnOnce(&mut W, T) -> io::Result<()>,
) -> io::Result<()> {
    out.write_all(prefix)?;
    f(out, v)
}

fn write_opt<T, W: Write>(
    out: &mut W,
    v: Option<T>,
    f: impl FnOnce(&mut W, T) -> io::Result<()>,
) -> io::Result<()> {
    match v {
        Some(x) => f(out, x),
        None => out.write_all(b"null"),
    }
}

fn close_array(out: &mut impl Write, empty: bool, tail: &[u8]) -> io::Result<()> {
    if !empty {
        out.write_all(b"\n    ")?;
    }
    out.write_all(tail)
}

fn write_json_str_array(out: &mut impl Write, items: &[&str]) -> io::Result<()> {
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
    out: &mut impl Write,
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

fn write_meta(out: &mut impl Write, exp: &CaptureExport) -> io::Result<()> {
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
        ", \"viewport\": [{}, {}], \"windowCount\": {}, \"tabCount\": {}, \"runningPluginCount\": {}, \"serverCount\": {} }}",
        m.viewport[0],
        m.viewport[1],
        m.window_count,
        m.tab_count,
        m.running_plugin_count,
        m.server_count,
    )
}

fn write_dictionaries(out: &mut impl Write, exp: &CaptureExport) -> io::Result<()> {
    out.write_all(b"{\n    \"stages\": ")?;
    write_json_str_array(out, &STAGE_NAMES)?;
    out.write_all(b",\n    \"hostSpans\": ")?;
    write_json_str_array(out, exp.host_span_table.names())?;
    out.write_all(b",\n    \"outcomes\": [\"drawn\", \"unchanged\", \"skipped\"]\n  }")
}

fn write_summary(out: &mut impl Write, exp: &CaptureExport) -> io::Result<()> {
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

    out.write_all(b" },\n    \"caches\": { \"memo\": ")?;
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
        ", \"outcomeCounts\": {{ \"drawn\": {drawn}, \"unchanged\": {unchanged}, \"skipped\": {skipped} }}, \"omittedQuietAttempts\": {}, \"hostUnavailableCount\": {} }}",
        g.omitted_quiet_attempts, g.host_unavailable_count,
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
    close_array(out, exp.top_systems.is_empty(), b"]\n  }")
}

fn write_fast_paths(out: &mut impl Write, fp: &crate::FastPathsReport) -> io::Result<()> {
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
    write_opt(out, r.bounded_rate(), write_f64)?;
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
        write_opt(out, u.candidate_hit_rate(), write_f64)?;
        out.write_all(b",\n      \"writeCallHitRate\": ")?;
        write_opt(out, u.write_call_hit_rate(), write_f64)?;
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

fn write_spikes(out: &mut impl Write, exp: &CaptureExport) -> io::Result<()> {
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
        out.write_all(b" }")?;
    }
    out.write_all(b"\n  ]")
}

fn write_memory(out: &mut impl Write, exp: &CaptureExport) -> io::Result<()> {
    out.write_all(b"{\n    \"status\": ")?;
    write_json_str(out, exp.process_status)?;
    out.write_all(b",\n    \"primary\": ")?;
    write_json_str(out, exp.memory_primary)?;
    out.write_all(b",\n    \"slopeRssBytesPerSec\": ")?;
    write_opt(out, exp.slope_rss_bytes_per_sec, write_f64)?;
    out.write_all(b",\n    \"lastRestReclaim\": ")?;
    write_opt(out, exp.last_rest_reclaim, |o, r| {
        kv(o, b"{ \"atMs\": ", r.at_us_signed, write_signed_us_as_ms)?;
        write!(o, ", \"deltaBytes\": {} }}", r.delta_bytes)
    })?;
    if !exp.memory_breakdown.is_empty() {
        out.write_all(b",\n    \"breakdown\": {")?;
        for (i, &(name, bytes)) in exp.memory_breakdown.iter().enumerate() {
            out.write_all(if i == 0 { b" " } else { b", " })?;
            write_json_str(out, name)?;
            write!(out, ": {bytes}")?;
        }
        out.write_all(b" }")?;
    }
    if let Some(res) = exp.residency {
        write_residency(out, res, exp.layer_pools.as_deref())?;
    }
    out.write_all(
        b",\n    \"cols\": [\"atMs\",\"rss\",\"footprint\",\"commit\",\"heapLive\",\"rssPeak\",\"footprintPeak\",\"anonRss\"],\n    \"rows\": [",
    )?;
    for (i, row) in exp.memory_rows.iter().enumerate() {
        out.write_all(if i == 0 { b"\n      [" } else { b",\n      [" })?;
        write_signed_us_as_ms(out, row.at_us_signed)?;
        for v in [row.rss, row.footprint, row.commit] {
            write_comma_opt_u64(out, v)?;
        }
        out.write_all(b",")?;
        write_opt(out, row.heap_live.map(i128::from), write_i128)?;
        for v in [row.rss_peak, row.footprint_peak, row.anon_rss] {
            write_comma_opt_u64(out, v)?;
        }
        out.write_all(b"]")?;
    }
    close_array(out, exp.memory_rows.is_empty(), b"]\n  }")
}

fn write_owner_residency(
    out: &mut impl Write,
    r: rune::render::OwnerResidency,
    domain: Option<&'static str>,
) -> io::Result<()> {
    out.write_all(b"{ ")?;
    if let Some(d) = domain {
        kv(out, b"\"domain\": ", d, write_json_str)?;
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

fn write_residency(
    out: &mut impl Write,
    res: rune::render::WindowResidency,
    layer_pools: Option<&LayerSurfacePools>,
) -> io::Result<()> {
    write!(
        out,
        ",\n    \"residency\": {{\n      \"deviceEpoch\": {},\n      \"windowId\": {},\n      \"gpuLogical\": ",
        res.device_epoch, res.window_id,
    )?;
    write_owner_residency(out, res.gpu_logical_totals(), None)?;
    out.write_all(b",\n      \"cpuHeap\": ")?;
    write_owner_residency(out, res.cpu_heap_totals(), None)?;
    out.write_all(b",\n      \"owners\": {")?;
    for (i, (owner, r)) in res.iter().enumerate() {
        out.write_all(if i == 0 {
            b"\n        "
        } else {
            b",\n        "
        })?;
        write_json_str(out, owner.as_str())?;
        out.write_all(b": ")?;
        write_owner_residency(out, r, Some(owner.domain().as_str()))?;
    }
    out.write_all(b"\n      }")?;
    if let Some(pools) = layer_pools {
        write_layer_pools(out, pools)?;
    }
    out.write_all(b"\n    }")
}

/// Writes each nonzero `LayerSurfaces` class in canonical slot order. An all-zero breakdown
/// writes `{}`, so a measured zero stays distinct from an absent breakdown.
fn write_layer_pools(out: &mut impl Write, pools: &LayerSurfacePools) -> io::Result<()> {
    out.write_all(b",\n      \"layerPools\": {")?;
    let mut empty = true;
    for (class, r) in pools
        .iter()
        .filter(|&(_, r)| r != rune::render::OwnerResidency::ZERO)
    {
        out.write_all(if empty { b"\n        " } else { b",\n        " })?;
        empty = false;
        write_json_str(out, class.as_str())?;
        out.write_all(b": ")?;
        write_owner_residency(out, r, None)?;
    }
    out.write_all(if empty { b"}" } else { b"\n      }" })
}

fn write_frames(out: &mut impl Write, exp: &CaptureExport) -> io::Result<()> {
    let seq_base = exp.frames.first().map_or(0, |f| f.seq);
    let at_base_us = exp.frames.first().map_or(0, |f| f.at_us);
    write!(
        out,
        "{{\n    \"seqBase\": {seq_base},\n    \"atBaseUs\": {at_base_us},\n    \"cols\": [\"dSeq\",\"dAtUs\",\"outcome\",\"workUs\",\"pacingUs\",\"inToFrUs\",\"pollN\",\"flags\",\"allocB\",\"allocN\",\"stages\",\"hostSpans\",\"omittedHostUs\",\"rtUninstrUs\",\"topSys\",\"topSysUs\"],\n    \"rows\": ["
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
        write_comma_opt_u64(out, f.host_valid().then_some(u64::from(f.omitted_host_us())))?;
        let uninstr =
            (f.stage_valid() && f.host_valid()).then_some(u64::from(f.runtime_uninstrumented_us()));
        write_comma_opt_u64(out, uninstr)?;
        let top_sys = f.top_system_from(&exp.top_system_names);
        out.write_all(b",")?;
        write_opt(out, top_sys, write_json_str)?;
        write_comma_opt_u64(out, top_sys.map(|_| u64::from(f.top_system_us())))?;
        out.write_all(b"]")?;
    }
    close_array(out, exp.frames.is_empty(), b"]\n  }")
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

fn write_f32(out: &mut impl Write, v: f32) -> io::Result<()> {
    if !v.is_finite() {
        out.write_all(b"null")
    } else {
        write!(out, "{}", if v == 0.0 { 0.0 } else { v })
    }
}

fn write_f64(out: &mut impl Write, v: f64) -> io::Result<()> {
    if !v.is_finite() {
        out.write_all(b"null")
    } else {
        write!(out, "{}", if v == 0.0 { 0.0 } else { v })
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
    let pos = fmt_u64_tail(&mut buf, 20, n);
    out.write_all(&buf[pos..])
}

#[inline]
fn write_comma_u64(out: &mut impl Write, n: u64) -> io::Result<()> {
    let mut buf = [0u8; 21];
    let pos = fmt_u64_tail(&mut buf, 21, n);
    buf[pos - 1] = b',';
    out.write_all(&buf[pos - 1..])
}

#[inline]
fn write_i128(out: &mut impl Write, n: i128) -> io::Result<()> {
    let (mut buf, mut v, mut i) = ([0u8; 40], n.unsigned_abs(), 40);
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

#[inline]
fn write_comma_opt_u64(out: &mut impl Write, v: Option<u64>) -> io::Result<()> {
    match v {
        Some(n) => write_comma_u64(out, n),
        None => out.write_all(b",null"),
    }
}

fn write_us_as_ms(out: &mut impl Write, us: u64) -> io::Result<()> {
    let mut buf = [0u8; 24];
    let (whole, frac) = (us / 1_000, (us % 1_000) as u16);
    let mut pos = buf.len();
    if frac != 0 {
        let mut f = frac;
        let mut n = 3;
        while f % 10 == 0 {
            f /= 10;
            n -= 1;
        }
        for _ in 0..n {
            pos -= 1;
            buf[pos] = b'0' + (f % 10) as u8;
            f /= 10;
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
    }
    write_us_as_ms(out, us.unsigned_abs().min(u128::from(u64::MAX)) as u64)
}

fn write_bin_range(out: &mut impl Write, range: Option<BinRange>) -> io::Result<()> {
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

fn write_cache_counts(out: &mut impl Write, counts: CacheCounts) -> io::Result<()> {
    write!(
        out,
        "{{ \"hits\": {}, \"misses\": {}, \"hitRate\": ",
        counts.hits, counts.misses
    )?;
    write_opt(out, counts.hit_rate(), write_f64)?;
    out.write_all(b" }")
}

/// Pure-integer proleptic Gregorian UTC RFC 3339 formatter (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
/// Writes `null` when the computed year exceeds 4 digits (`> 9999`).
fn format_utc_iso8601_ms(out: &mut impl Write, ms: u64) -> io::Result<()> {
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
