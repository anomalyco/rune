//! Zero-dependency RFC 8259 Chrome Trace Event JSON writer (`{"traceEvents":[...]}`) compatible
//! with Perfetto UI (`ui.perfetto.dev`) and `chrome://tracing`.

use std::io::{self, Write};

use crate::json_fmt::{ScratchWriter, write_f64, write_json_str, write_ns_as_us, write_u64};
use crate::stages::stage_name_by_index;

use super::build_events::{
    write_layer_target_alloc_json, write_pipeline_build_json, write_present_wait_json,
};
use super::{ChromeTraceExport, TraceEvent, TraceEventKind};

const PID: u64 = 1;
const TID_UI: u64 = 1;
const TID_GPU: u64 = 2;
const TID_EFFECT_WARM: u64 = 3;
const TID_PRESENT_WORKER: u64 = 4;

const OUTCOME_NAMES: [&str; 3] = ["drawn", "unchanged", "skipped"];
const SKIP_NAMES: [&str; 3] = ["timeout", "covered", "surface"];

#[inline]
pub(super) fn write_chrome_trace_json(
    export: &ChromeTraceExport,
    out: &mut impl Write,
) -> io::Result<()> {
    write_chrome_trace_json_inner(export, out)
}

fn write_chrome_trace_json_inner(
    export: &ChromeTraceExport,
    out: &mut dyn Write,
) -> io::Result<()> {
    let mut sw = ScratchWriter::new(out);
    let out = &mut sw;
    let has_gpu_track = export
        .events
        .iter()
        .any(|ev| matches!(ev.kind, TraceEventKind::GpuFrame { .. }));
    let has_warm_track = export.events.iter().any(|ev| {
        matches!(
            ev.kind,
            TraceEventKind::PipelineBuild(pb) if pb.warm_thread
        )
    });

    out.write_all(b"{\"traceEvents\":[")?;
    let mut first = true;

    write_meta_name(out, &mut first, "process_name", TID_UI, export.process_name)?;
    write_meta_name(out, &mut first, "thread_name", TID_UI, export.thread_name)?;
    write_meta_sort_index(out, &mut first, TID_UI, 0)?;
    if has_gpu_track {
        write_meta_name(out, &mut first, "thread_name", TID_GPU, "GPU")?;
        write_meta_sort_index(out, &mut first, TID_GPU, 1)?;
    }
    let has_present_worker_track = export
        .events
        .iter()
        .any(|ev| matches!(ev.kind, TraceEventKind::PresentWait(pw) if pw.kind.is_worker_track()));
    if has_warm_track {
        write_meta_name(out, &mut first, "thread_name", TID_EFFECT_WARM, "EffectWarm")?;
        write_meta_sort_index(out, &mut first, TID_EFFECT_WARM, 2)?;
    }
    if has_present_worker_track {
        write_meta_name(
            out,
            &mut first,
            "thread_name",
            TID_PRESENT_WORKER,
            "PresentWorker",
        )?;
        write_meta_sort_index(out, &mut first, TID_PRESENT_WORKER, 3)?;
    }

    for ev in export.events.iter() {
        write_sep(out, &mut first)?;
        write_event(out, ev)?;
    }

    out.write_all(b"],\"displayTimeUnit\":\"ms\",\"metadata\":{\"droppedEvents\":")?;
    write_u64(out, export.dropped_events)?;
    out.write_all(b",\"unmatchedGpuTimes\":")?;
    write_u64(out, export.unmatched_gpu_times)?;
    out.write_all(b",\"capacity\":")?;
    write_u64(out, export.capacity as u64)?;
    if let Some(gpu) = export.gpu_meta.as_deref() {
        out.write_all(b",\"gpu\":")?;
        write_gpu_meta(out, gpu)?;
    }
    out.write_all(b"}}")?;
    sw.finish()
}

#[inline]
fn write_sep(out: &mut ScratchWriter<'_>, first: &mut bool) -> io::Result<()> {
    if *first {
        *first = false;
        Ok(())
    } else {
        out.write_all(b",")
    }
}

fn write_meta_name(
    out: &mut ScratchWriter<'_>,
    first: &mut bool,
    meta_name: &str,
    tid: u64,
    label: &str,
) -> io::Result<()> {
    write_sep(out, first)?;
    out.write_all(b"{\"name\":")?;
    write_json_str(out, meta_name)?;
    out.write_all(b",\"ph\":\"M\",\"pid\":")?;
    write_u64(out, PID)?;
    out.write_all(b",\"tid\":")?;
    write_u64(out, tid)?;
    out.write_all(b",\"args\":{\"name\":")?;
    write_json_str(out, label)?;
    out.write_all(b"}}")
}

fn write_meta_sort_index(
    out: &mut ScratchWriter<'_>,
    first: &mut bool,
    tid: u64,
    sort_index: u64,
) -> io::Result<()> {
    write_sep(out, first)?;
    out.write_all(b"{\"name\":\"thread_sort_index\",\"ph\":\"M\",\"pid\":")?;
    write_u64(out, PID)?;
    out.write_all(b",\"tid\":")?;
    write_u64(out, tid)?;
    out.write_all(b",\"args\":{\"sort_index\":")?;
    write_u64(out, sort_index)?;
    out.write_all(b"}}")
}

fn write_event(out: &mut ScratchWriter<'_>, ev: &TraceEvent) -> io::Result<()> {
    match ev.kind {
        TraceEventKind::Stage {
            stage_idx,
            seq,
            dur_ns,
        } => {
            out.write_all(b"{\"name\":")?;
            write_json_str(out, stage_name_by_index(usize::from(stage_idx)))?;
            out.write_all(b",\"cat\":\"stage\",\"ph\":\"X\",\"pid\":")?;
            write_u64(out, PID)?;
            out.write_all(b",\"tid\":")?;
            write_u64(out, TID_UI)?;
            out.write_all(b",\"ts\":")?;
            write_ns_as_us(out, ev.ts_ns)?;
            out.write_all(b",\"dur\":")?;
            write_ns_as_us(out, dur_ns)?;
            if let Some(seq) = seq {
                out.write_all(b",\"args\":{\"seq\":")?;
                write_u64(out, seq)?;
                out.write_all(b"}}")
            } else {
                out.write_all(b"}")
            }
        }
        TraceEventKind::GpuFrame {
            seq,
            gpu_us,
            draw_calls,
            render_passes,
            damage_pct,
        } => {
            out.write_all(b"{\"name\":\"gpu_frame\",\"cat\":\"gpu\",\"ph\":\"X\",\"pid\":")?;
            write_u64(out, PID)?;
            out.write_all(b",\"tid\":")?;
            write_u64(out, TID_GPU)?;
            out.write_all(b",\"ts\":")?;
            write_ns_as_us(out, ev.ts_ns)?;
            out.write_all(b",\"dur\":")?;
            write_u64(out, u64::from(gpu_us))?;
            out.write_all(b",\"args\":{\"seq\":")?;
            write_u64(out, seq)?;
            out.write_all(b",\"gpu_us\":")?;
            write_u64(out, u64::from(gpu_us))?;
            if let Some(dc) = draw_calls {
                out.write_all(b",\"draw_calls\":")?;
                write_u64(out, u64::from(dc))?;
            }
            if let Some(rp) = render_passes {
                out.write_all(b",\"render_passes\":")?;
                write_u64(out, u64::from(rp))?;
            }
            if let Some(dp) = damage_pct {
                out.write_all(b",\"damage_pct\":")?;
                write_u64(out, u64::from(dp))?;
            }
            out.write_all(b"}}")
        }
        TraceEventKind::Encoded {
            seq,
            outcome,
            skip_reason,
            update_ms,
            encode_ms,
            refresh_hz,
            input_to_frame_us,
            cache,
            gpu_stats,
        } => {
            out.write_all(b"{\"name\":\"frame_encoded\",\"cat\":\"frame\",\"ph\":\"i\",\"s\":\"t\",\"pid\":")?;
            write_u64(out, PID)?;
            out.write_all(b",\"tid\":")?;
            write_u64(out, TID_UI)?;
            out.write_all(b",\"ts\":")?;
            write_ns_as_us(out, ev.ts_ns)?;
            out.write_all(b",\"args\":{\"seq\":")?;
            write_u64(out, seq)?;
            out.write_all(b",\"outcome\":")?;
            write_json_str(
                out,
                OUTCOME_NAMES.get(usize::from(outcome)).copied().unwrap_or("skipped"),
            )?;
            if let Some(skip) = skip_reason {
                out.write_all(b",\"skipped\":")?;
                write_json_str(
                    out,
                    SKIP_NAMES.get(usize::from(skip)).copied().unwrap_or("surface"),
                )?;
            }
            if let Some(u) = update_ms {
                out.write_all(b",\"update_ms\":")?;
                write_f64(out, u)?;
            }
            if let Some(e) = encode_ms {
                out.write_all(b",\"encode_ms\":")?;
                write_f64(out, e)?;
            }
            if let Some(hz) = refresh_hz {
                out.write_all(b",\"refresh_hz\":")?;
                write_f64(out, hz)?;
            }
            if let Some(in_us) = input_to_frame_us {
                out.write_all(b",\"input_to_frame_us\":")?;
                write_u64(out, in_us)?;
            }
            if let Some(c) = cache {
                out.write_all(b",\"cache\":{\"memo_hits\":")?;
                write_u64(out, u64::from(c.memo_hits))?;
                out.write_all(b",\"memo_misses\":")?;
                write_u64(out, u64::from(c.memo_misses))?;
                out.write_all(b",\"paint_hits\":")?;
                write_u64(out, u64::from(c.paint_hits))?;
                out.write_all(b",\"paint_misses\":")?;
                write_u64(out, u64::from(c.paint_misses))?;
                out.write_all(b"}")?;
            }
            if let Some(gs) = gpu_stats {
                out.write_all(b",\"gpu\":{\"draw_calls\":")?;
                write_u64(out, u64::from(gs.draw_calls))?;
                out.write_all(b",\"render_passes\":")?;
                write_u64(out, u64::from(gs.render_passes))?;
                out.write_all(b",\"damage_pct\":")?;
                write_u64(out, u64::from(gs.damage_pct))?;
                if let Some(gpu_us) = gs.gpu_us {
                    out.write_all(b",\"gpu_us\":")?;
                    write_u64(out, u64::from(gpu_us))?;
                }
                if let Some(why) = gs.whole_why {
                    out.write_all(b",\"whole_why\":")?;
                    write_json_str(out, why)?;
                }
                out.write_all(b"}")?;
            }
            out.write_all(b"}}")
        }
        TraceEventKind::PipelineBuild(pb) => {
            write_pipeline_build_json(out, ev.ts_ns, pb, PID, TID_UI, TID_EFFECT_WARM)
        }
        TraceEventKind::LayerTargetAlloc(la) => {
            write_layer_target_alloc_json(out, ev.ts_ns, la, PID, TID_UI)
        }
        TraceEventKind::PresentWait(pw) => {
            write_present_wait_json(out, ev.ts_ns, pw, PID, TID_UI, TID_PRESENT_WORKER)
        }
        TraceEventKind::Interrupted => {
            out.write_all(b"{\"name\":\"interrupted\",\"cat\":\"stage\",\"ph\":\"i\",\"s\":\"t\",\"pid\":")?;
            write_u64(out, PID)?;
            out.write_all(b",\"tid\":")?;
            write_u64(out, TID_UI)?;
            out.write_all(b",\"ts\":")?;
            write_ns_as_us(out, ev.ts_ns)?;
            out.write_all(b"}")
        }
    }
}

fn write_gpu_meta(out: &mut ScratchWriter<'_>, gpu: &rune::GpuMeta) -> io::Result<()> {
    out.write_all(b"{\"adapterName\":")?;
    write_json_str(out, &gpu.adapter_name)?;
    out.write_all(b",\"vendorId\":")?;
    write_u64(out, u64::from(gpu.vendor_id))?;
    out.write_all(b",\"deviceId\":")?;
    write_u64(out, u64::from(gpu.device_id))?;
    out.write_all(b",\"backend\":")?;
    write_json_str(out, gpu.backend)?;
    out.write_all(b",\"driver\":")?;
    write_json_str(out, &gpu.driver)?;
    out.write_all(b",\"driverInfo\":")?;
    write_json_str(out, &gpu.driver_info)?;
    out.write_all(b",\"surfaceFormat\":")?;
    write_json_str(out, &gpu.surface_format)?;
    out.write_all(b",\"presentMode\":")?;
    write_json_str(out, gpu.present_mode)?;
    out.write_all(b",\"frameLatency\":")?;
    write_u64(out, u64::from(gpu.frame_latency))?;
    out.write_all(b",\"forcesWholeFrames\":")?;
    out.write_all(if gpu.forces_whole_frames { b"true" } else { b"false" })?;
    out.write_all(b"}")
}