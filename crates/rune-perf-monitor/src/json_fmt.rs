//! Zero-dependency RFC 8259 JSON serializer for [`CaptureExport`] and UTC RFC 3339 formatter.

use std::io::{self, Write};

use rune_perf::live::{BinRange, BudgetVerdict, CacheCounts};

use crate::activity::Activity;
use crate::export::{CaptureExport, EXPORT_SCHEMA_VERSION};
use crate::export_ring::outcome_index;
use crate::monitor::Capture;
use crate::spans::nanos_to_us_round_u64;
use crate::stages::{EXPORT_STAGE_COUNT, STAGE_NAMES, stage_name_by_index};

mod memory;
mod prim;

use memory::write_memory;
pub(crate) use prim::{write_f64, write_json_str, write_ns_as_us, write_u64};
use prim::{
    format_utc_iso8601_ms, write_comma_opt_u64, write_comma_u64, write_f32, write_i128,
    write_json_pair_key, write_us_as_ms,
};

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

pub(super) fn kv<T, W: Write>(
    out: &mut W,
    prefix: &[u8],
    v: T,
    f: impl FnOnce(&mut W, T) -> io::Result<()>,
) -> io::Result<()> {
    out.write_all(prefix)?;
    f(out, v)
}

pub(super) fn write_opt<T, W: Write>(
    out: &mut W,
    v: Option<T>,
    f: impl FnOnce(&mut W, T) -> io::Result<()>,
) -> io::Result<()> {
    match v {
        Some(x) => f(out, x),
        None => out.write_all(b"null"),
    }
}

pub(super) fn close_array(out: &mut impl Write, empty: bool, tail: &[u8]) -> io::Result<()> {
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
        ", \"viewport\": [{}, {}], \"windowCount\": {}, \"tabCount\": {}, \"runningPluginCount\": {}, \"serverCount\": {}",
        m.viewport[0],
        m.viewport[1],
        m.window_count,
        m.tab_count,
        m.running_plugin_count,
        m.server_count,
    )?;
    if let Some(gpu) = exp.gpu.as_deref() {
        out.write_all(b", \"gpu\": ")?;
        write_gpu_meta(out, gpu)?;
    }
    out.write_all(b" }")
}

fn write_gpu_meta(out: &mut impl Write, g: &rune::GpuMeta) -> io::Result<()> {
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
    if let Some(gpu) = exp.gpu_summary {
        close_array(out, exp.top_systems.is_empty(), b"],\n    \"gpu\": ")?;
        write!(out, "{{ \"samples\": {}", gpu.samples)?;
        kv(out, b", \"meanMs\": ", gpu.mean_us, write_us_as_ms)?;
        kv(out, b", \"p50Ms\": ", u64::from(gpu.p50_us), write_us_as_ms)?;
        kv(out, b", \"p95Ms\": ", u64::from(gpu.p95_us), write_us_as_ms)?;
        kv(out, b", \"maxMs\": ", u64::from(gpu.max_us), write_us_as_ms)?;
        out.write_all(b" }\n  }")
    } else {
        close_array(out, exp.top_systems.is_empty(), b"]\n  }")
    }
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
        ",\n      \"blockers\": {{ \"multiOrItems\": {}, \"sizingOrEpoch\": {}, \"scrollport\": {}, \"boundaryStyle\": {}, \"interiorHazard\": {}, \"crossBoundary\": {}, \"postCheck\": {} }}",
        b.multi_or_items,
        b.sizing_or_epoch,
        b.scrollport,
        b.boundary_style,
        b.interior_hazard,
        b.cross_boundary,
        b.post_check,
    )?;
    let reasons = &b.cross_boundary_reasons;
    write!(
        out,
        ",\n      \"crossBoundaryReasons\": {{ \"layoutRead\": {}, \"scrollportState\": {}, \"exteriorHazard\": {}, \"interiorHazard\": {}, \"ancestorHazard\": {}, \"overlayPortal\": {}, \"shadowCheck\": {} }}\n    }}",
        reasons.layout_read,
        reasons.scrollport_state,
        reasons.exterior_hazard,
        reasons.interior_hazard,
        reasons.ancestor_hazard,
        reasons.overlay_portal,
        reasons.shadow_check,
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
    if let Some(d) = &fp.damage {
        let wr = &d.whole_reasons;
        write!(
            out,
            ",\n    \"damage\": {{\n      \"observedSamples\": {},\n      \"intervalResets\": {},\n      \"partialFrames\": {},\n      \"wholeFrames\": {},\n      \"totalFrames\": {},\n      \"partialRate\": ",
            d.observed_samples,
            d.interval_resets,
            d.partial_frames,
            d.whole_frames,
            d.total_frames(),
        )?;
        write_opt(out, d.partial_rate(), write_f64)?;
        out.write_all(b",\n      \"meanDamagePct\": ")?;
        write_opt(out, d.mean_damage_pct(), write_f64)?;
        write!(
            out,
            ",\n      \"wholeReasons\": {{ \"mostChanged\": {}, \"manyChanged\": {}, \"reordered\": {}, \"layerOrEffect\": {}, \"surfaceForcesWhole\": {}, \"keptBehindOrInit\": {}, \"glyphAtlas\": {}, \"image\": {}, \"retainedPose\": {}, \"other\": {} }}\n    }}",
            wr.most_changed,
            wr.many_changed,
            wr.reordered,
            wr.layer_or_effect,
            wr.surface_forces_whole,
            wr.kept_behind_or_init,
            wr.glyph_atlas,
            wr.image,
            wr.retained_pose,
            wr.other,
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
        out.write_all(b" }")?;
    }
    out.write_all(b"\n  ]")
}

fn write_frames(out: &mut impl Write, exp: &CaptureExport) -> io::Result<()> {
    let seq_base = exp.frames.first().map_or(0, |f| f.seq);
    let at_base_us = exp.frames.first().map_or(0, |f| f.at_us);
    let has_gpu_cols = exp
        .frames
        .iter()
        .any(|f| f.has_gpu_stats() || f.gpu_us().is_some());
    let cols = if has_gpu_cols {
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
        out.write_all(b"]")?;
    }
    close_array(out, exp.frames.is_empty(), b"]\n  }")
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
