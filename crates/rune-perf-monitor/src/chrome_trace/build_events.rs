//! Pipeline compilation and offscreen layer-target allocation Chrome Trace recording and JSON
//! formatting helpers.

use std::io::{self, Write};

use rune::time::Instant;
use rune::{LayerTargetAllocEvent, PipelineBuildEvent};

use crate::json_fmt::{write_json_str, write_ns_as_us, write_u64};

use super::{ChromeTraceRecorder, TraceEventKind};

/// Recorded pipeline compilation span stored inline inside `TraceRing` (`Copy`, zero heap).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PipelineBuildTrace {
    pub(crate) key: &'static str,
    pub(crate) dur_ns: u64,
    pub(crate) warm_thread: bool,
    pub(crate) precompiled: bool,
    pub(crate) seq: Option<u64>,
}

/// Recorded offscreen layer-target allocation or pool-reuse marker stored inline inside
/// `TraceRing` (`Copy`, zero heap).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LayerTargetAllocTrace {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: &'static str,
    pub(crate) bytes: u64,
    pub(crate) reused_pool: bool,
    pub(crate) seq: Option<u64>,
}

impl ChromeTraceRecorder {
    /// Records one [`PipelineBuildEvent`] anchored to `ev.completed_at` (never shifted by
    /// delayed UI-thread delivery).
    pub(super) fn record_pipeline_build(&mut self, ev: &PipelineBuildEvent) {
        if !self.recording {
            return;
        }
        self.record_pipeline_build_at(ev.completed_at, ev);
    }

    /// Records one [`PipelineBuildEvent`] whose compilation completed at monotonic instant `at`.
    pub(crate) fn record_pipeline_build_at(&mut self, at: Instant, ev: &PipelineBuildEvent) {
        if !self.recording {
            return;
        }
        let end_ns = self.rel_ns(at);
        let dur_ns = ev.duration.as_nanos().min(u64::MAX as u128) as u64;
        let start_ns = end_ns.saturating_sub(dur_ns);
        self.push_event(
            start_ns,
            TraceEventKind::PipelineBuild(PipelineBuildTrace {
                key: ev.key,
                dur_ns,
                warm_thread: ev.warm_thread,
                precompiled: ev.precompiled,
                seq: ev.seq,
            }),
        );
    }

    /// Records one [`LayerTargetAllocEvent`] anchored to `rune::time::now()`.
    pub(super) fn record_layer_target_alloc(&mut self, ev: &LayerTargetAllocEvent) {
        if !self.recording {
            return;
        }
        self.record_layer_target_alloc_at(rune::time::now(), ev);
    }

    /// Records one [`LayerTargetAllocEvent`] at monotonic instant `at`.
    pub(crate) fn record_layer_target_alloc_at(&mut self, at: Instant, ev: &LayerTargetAllocEvent) {
        if !self.recording {
            return;
        }
        let ts_ns = self.rel_ns(at);
        self.push_event(
            ts_ns,
            TraceEventKind::LayerTargetAlloc(LayerTargetAllocTrace {
                width: ev.size.0,
                height: ev.size.1,
                format: ev.format,
                bytes: ev.bytes,
                reused_pool: ev.reused_pool,
                seq: ev.seq,
            }),
        );
    }
}

/// Serializes one `PipelineBuildTrace` as a Chrome Trace complete duration span (`ph: "X"`,
/// `cat: "gpu.pipeline"`) on the UI track (`tid_ui`) or `"EffectWarm"` track (`tid_warm`).
pub(super) fn write_pipeline_build_json(
    out: &mut impl Write,
    ts_ns: u64,
    ev: PipelineBuildTrace,
    pid: u64,
    tid_ui: u64,
    tid_warm: u64,
) -> io::Result<()> {
    let tid = if ev.warm_thread { tid_warm } else { tid_ui };
    out.write_all(b"{\"name\":")?;
    write_json_str(out, ev.key)?;
    out.write_all(b",\"cat\":\"gpu.pipeline\",\"ph\":\"X\",\"pid\":")?;
    write_u64(out, pid)?;
    out.write_all(b",\"tid\":")?;
    write_u64(out, tid)?;
    out.write_all(b",\"ts\":")?;
    write_ns_as_us(out, ts_ns)?;
    out.write_all(b",\"dur\":")?;
    write_ns_as_us(out, ev.dur_ns)?;
    out.write_all(b",\"args\":{\"key\":")?;
    write_json_str(out, ev.key)?;
    out.write_all(b",\"warm_thread\":")?;
    out.write_all(if ev.warm_thread { b"true" } else { b"false" })?;
    out.write_all(b",\"precompiled\":")?;
    out.write_all(if ev.precompiled { b"true" } else { b"false" })?;
    if let Some(seq) = ev.seq {
        out.write_all(b",\"seq\":")?;
        write_u64(out, seq)?;
    }
    out.write_all(b"}}")
}

/// Serializes one `LayerTargetAllocTrace` as a Chrome Trace instant marker (`ph: "i"`, `s: "t"`,
/// `cat: "gpu.layer"`) on the UI track (`tid_ui`).
pub(super) fn write_layer_target_alloc_json(
    out: &mut impl Write,
    ts_ns: u64,
    ev: LayerTargetAllocTrace,
    pid: u64,
    tid_ui: u64,
) -> io::Result<()> {
    let name = if ev.reused_pool {
        "layer_target_reuse"
    } else {
        "layer_target_alloc"
    };
    out.write_all(b"{\"name\":")?;
    write_json_str(out, name)?;
    out.write_all(b",\"cat\":\"gpu.layer\",\"ph\":\"i\",\"s\":\"t\",\"pid\":")?;
    write_u64(out, pid)?;
    out.write_all(b",\"tid\":")?;
    write_u64(out, tid_ui)?;
    out.write_all(b",\"ts\":")?;
    write_ns_as_us(out, ts_ns)?;
    out.write_all(b",\"args\":{\"width\":")?;
    write_u64(out, u64::from(ev.width))?;
    out.write_all(b",\"height\":")?;
    write_u64(out, u64::from(ev.height))?;
    out.write_all(b",\"format\":")?;
    write_json_str(out, ev.format)?;
    out.write_all(b",\"bytes\":")?;
    write_u64(out, ev.bytes)?;
    out.write_all(b",\"reused_pool\":")?;
    out.write_all(if ev.reused_pool { b"true" } else { b"false" })?;
    if let Some(seq) = ev.seq {
        out.write_all(b",\"seq\":")?;
        write_u64(out, seq)?;
    }
    out.write_all(b"}}")
}
