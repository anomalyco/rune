//! Opt-in bounded frame timeline recorder and Chrome Trace Event JSON exporter
//! (`{"traceEvents":[...]}`) loadable in Perfetto UI (`ui.perfetto.dev`) and `chrome://tracing`.
//!
//! Zero cost when disabled: [`ChromeTraceRecorder`] starts inactive with zero heap allocation and
//! [`WindowMonitor`] keeps its trace slot behind `Option<Box<ChromeTraceRecorder>>` (`None` until
//! opted in via [`WindowMonitor::set_trace_recording`]).

use std::cmp::Reverse;
use std::io::{self, Write};

use rune::time::Instant;
use rune::{FrameCacheCounts, FrameGpuStats, FrameObservation, FrameOutcome, FrameSkip, FrameStage, StageBoundary};

use crate::export_ring::outcome_index;
use crate::monitor::WindowMonitor;
use crate::spans::nanos_to_us_round_u64;
use crate::stages::{EXPORT_STAGE_COUNT, MAX_STACK_DEPTH, stage_index};

mod build_events;
mod json;

/// Default bounded event capacity for opt-in Chrome Trace recording (~500–1,000 frames of nested
/// CPU stage spans, frame markers, and GPU timing spans; zero bytes allocated when disabled).
pub const DEFAULT_TRACE_CAPACITY: usize = 16_384;

/// Initial geometric allocation chunk for the trace event ring (`256 -> 512 -> ... -> capacity`).
const INITIAL_TRACE_CAPACITY: usize = 256;

/// Recent `Drawn` frame anchor lookup window used to align asynchronous `GpuTime` completions
/// beneath their matching frame sequence number on the GPU track.
const RECENT_ENCODED_CAP: usize = 64;

#[derive(Clone, Copy, Debug)]
struct OpenStage {
    stage_idx: u8,
    seq: Option<u64>,
    start_ns: u64,
    open_order: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TraceEvent {
    pub(crate) order: u64,
    pub(crate) ts_ns: u64,
    pub(crate) kind: TraceEventKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TraceEventKind {
    /// Complete CPU stage span (`"ph":"X"`, UI track, `cat: "stage"`).
    Stage {
        stage_idx: u8,
        seq: Option<u64>,
        dur_ns: u64,
    },
    /// Frame encoded summary marker (`"ph":"i"`, `"s":"t"`, UI track, `cat: "frame"`).
    Encoded {
        seq: u64,
        outcome: u8,
        skip_reason: Option<u8>,
        update_ms: Option<f64>,
        encode_ms: Option<f64>,
        refresh_hz: Option<f64>,
        input_to_frame_us: Option<u64>,
        cache: Option<FrameCacheCounts>,
        gpu_stats: Option<FrameGpuStats>,
    },
    /// GPU render execution span (`"ph":"X"`, GPU track, `cat: "gpu"`).
    GpuFrame {
        seq: u64,
        gpu_us: u32,
        draw_calls: Option<u16>,
        render_passes: Option<u8>,
        damage_pct: Option<u8>,
    },
    /// Pipeline compilation span (`"ph":"X"`, UI or `EffectWarm` track, `cat: "gpu.pipeline"`).
    PipelineBuild(build_events::PipelineBuildTrace),
    /// Offscreen layer-target allocation/reuse marker (`"ph":"i"`, UI track, `cat: "gpu.layer"`).
    LayerTargetAlloc(build_events::LayerTargetAllocTrace),
    /// Acquire-wait sub-span (UI track) or off-thread `PresentWorker` span (`"PresentWorker"`).
    PresentWait(build_events::PresentWaitTrace),
    /// Nested host interruption marker (`"ph":"i"`, `"s":"t"`, UI track, `cat: "stage"`).
    Interrupted,
}

impl TraceEvent {
    #[inline]
    fn sort_key(&self) -> (u64, u8, Reverse<u64>, u64) {
        let (phase_rank, dur_ns) = match self.kind {
            TraceEventKind::Stage { dur_ns, .. } => (0, dur_ns),
            TraceEventKind::PipelineBuild(pb) => (0, pb.dur_ns),
            TraceEventKind::PresentWait(pw) => (0, pw.dur_ns),
            TraceEventKind::GpuFrame { gpu_us, .. } => (0, u64::from(gpu_us).saturating_mul(1_000)),
            TraceEventKind::Encoded { .. } | TraceEventKind::LayerTargetAlloc(_) | TraceEventKind::Interrupted => (1, 0),
        };
        (self.ts_ns, phase_rank, Reverse(dur_ns), self.order)
    }
}

#[inline]
fn skip_reason_code(skip: FrameSkip) -> u8 {
    match skip {
        FrameSkip::Timeout => 0,
        FrameSkip::Covered => 1,
        FrameSkip::Surface => 2,
        _ => 2,
    }
}

#[inline]
fn stage_slot(stage: FrameStage) -> u8 {
    stage_index(stage).unwrap_or(EXPORT_STAGE_COUNT - 1) as u8
}

struct TraceRing {
    items: Vec<TraceEvent>,
    capacity: usize,
    head: usize,
    len: usize,
    dropped: u64,
}

impl TraceRing {
    fn try_new(capacity: usize) -> Option<Self> {
        if capacity == 0 {
            return None;
        }
        let initial = capacity.min(INITIAL_TRACE_CAPACITY);
        let mut items = Vec::new();
        items.try_reserve_exact(initial).ok()?;
        Some(Self {
            items,
            capacity,
            head: 0,
            len: 0,
            dropped: 0,
        })
    }

    fn push(&mut self, event: TraceEvent) {
        self.push_inner(event, true);
    }

    fn push_inner(&mut self, event: TraceEvent, allow_grow: bool) {
        if self.len < self.items.len() {
            let idx = (self.head + self.len) % self.items.len();
            self.items[idx] = event;
            self.len += 1;
            return;
        }
        if self.items.len() < self.capacity {
            if self.items.len() == self.items.capacity() {
                let floor = self.capacity.min(INITIAL_TRACE_CAPACITY);
                let target = self
                    .items
                    .capacity()
                    .saturating_mul(2)
                    .clamp(floor, self.capacity);
                if allow_grow && self.items.try_reserve_exact(target - self.items.len()).is_ok() {
                    self.items.push(event);
                    self.len += 1;
                    return;
                }
                // Clamp logical capacity to what is currently allocated so wrap-overwrite never
                // interleaves with a later Vec::push and corrupts circular eviction order.
                self.capacity = self.items.len();
            } else {
                self.items.push(event);
                self.len += 1;
                return;
            }
        }
        if !self.items.is_empty() {
            self.items[self.head] = event;
            self.head = (self.head + 1) % self.items.len();
            self.dropped = self.dropped.saturating_add(1);
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    fn clear(&mut self) {
        self.items.clear();
        self.head = 0;
        self.len = 0;
        self.dropped = 0;
    }

    fn copy_to_vec(&self) -> Vec<TraceEvent> {
        let mut out = Vec::with_capacity(self.len);
        if self.len == 0 || self.items.is_empty() {
            return out;
        }
        let buf_len = self.items.len();
        let first = (buf_len - self.head).min(self.len);
        out.extend_from_slice(&self.items[self.head..self.head + first]);
        if self.len > first {
            out.extend_from_slice(&self.items[..self.len - first]);
        }
        out
    }

    fn retained_bytes(&self) -> usize {
        self.items
            .capacity()
            .saturating_mul(std::mem::size_of::<TraceEvent>())
    }
}

/// Opt-in bounded frame timeline recorder over [`FrameObservation`] events, exporting standard
/// Chrome Trace Event JSON (`{"traceEvents":[...]}`) for Perfetto UI and `chrome://tracing`.
///
/// Starts disabled with zero heap allocation. Enable recording with [`Self::set_recording`], feed
/// observations with [`Self::observe`], and capture an owned, `Send + Sync + 'static`
/// [`ChromeTraceExport`] snapshot with [`Self::snapshot`].
pub struct ChromeTraceRecorder {
    recording: bool,
    capacity: usize,
    ring: Option<TraceRing>,
    epoch: Option<Instant>,
    last_ts_ns: u64,
    next_order: u64,
    open: [OpenStage; MAX_STACK_DEPTH],
    open_len: usize,
    recent_encoded: [Option<(u64, u64, Option<FrameGpuStats>)>; RECENT_ENCODED_CAP],
    recent_encoded_next: usize,
    gpu_meta: Option<Box<rune::GpuMeta>>,
    dropped_unallocated: u64,
    unmatched_gpu_times: u64,
}

impl ChromeTraceRecorder {
    /// Creates a disabled recorder with bounded ring `capacity` (`0` disables event storage).
    /// Performs zero heap allocations until [`Self::set_recording`]`(true)` is called.
    pub fn new(capacity: usize) -> Self {
        Self {
            recording: false,
            capacity,
            ring: None,
            epoch: None,
            last_ts_ns: 0,
            next_order: 0,
            open: [OpenStage {
                stage_idx: 0,
                seq: None,
                start_ns: 0,
                open_order: 0,
            }; MAX_STACK_DEPTH],
            open_len: 0,
            recent_encoded: [None; RECENT_ENCODED_CAP],
            recent_encoded_next: 0,
            gpu_meta: None,
            dropped_unallocated: 0,
            unmatched_gpu_times: 0,
        }
    }

    /// Creates a disabled recorder using [`DEFAULT_TRACE_CAPACITY`].
    pub fn with_default_capacity() -> Self {
        Self::new(DEFAULT_TRACE_CAPACITY)
    }

    /// Enables or pauses trace recording.
    ///
    /// Enabling lazily allocates the bounded event ring (`capacity > 0`). Pausing stops capturing
    /// new events while retaining already-captured events for [`Self::snapshot`]; call
    /// [`Self::release`] to drop the heap buffer.
    pub fn set_recording(&mut self, active: bool) {
        let enable = active && self.capacity > 0;
        self.recording = enable;
        if enable {
            if self.ring.is_none() {
                self.ring = TraceRing::try_new(self.capacity);
                if self.ring.is_none() {
                    self.recording = false;
                }
            }
        } else {
            self.open_len = 0;
        }
    }

    /// Whether this recorder is currently accepting incoming observations.
    #[inline]
    pub fn is_recording(&self) -> bool {
        self.recording
    }

    /// Whether the bounded trace ring currently holds allocated heap storage.
    #[inline]
    pub fn is_allocated(&self) -> bool {
        self.ring.is_some()
    }

    /// Configured maximum number of retained trace events.
    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of complete trace events currently retained in the ring.
    #[inline]
    pub fn len(&self) -> usize {
        self.ring.as_ref().map_or(0, |r| r.len)
    }

    /// Whether the ring currently holds zero trace events.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Total events evicted due to ring wrap-around or dropped due to stack/allocation limits.
    #[inline]
    pub fn dropped_events(&self) -> u64 {
        self.dropped_unallocated
            .saturating_add(self.ring.as_ref().map_or(0, |r| r.dropped))
    }

    /// Total asynchronous `GpuTime` samples dropped because no matching encoded frame timestamp
    /// was retained to anchor them accurately.
    #[inline]
    pub fn unmatched_gpu_times(&self) -> u64 {
        self.unmatched_gpu_times
    }

    /// Approximate Rust-heap bytes currently retained by this recorder.
    pub fn retained_bytes(&self) -> usize {
        let ring_bytes = self.ring.as_ref().map_or(0, TraceRing::retained_bytes);
        let meta_bytes = self.gpu_meta.as_deref().map_or(0, |m| {
            std::mem::size_of::<rune::GpuMeta>()
                .saturating_add(m.adapter_name.len())
                .saturating_add(m.driver.len())
                .saturating_add(m.driver_info.len())
                .saturating_add(m.surface_format.len())
        });
        ring_bytes.saturating_add(meta_bytes)
    }

    /// Clears all retained trace events and resets the timeline origin without freeing capacity.
    pub fn clear(&mut self) {
        if let Some(ring) = &mut self.ring {
            ring.clear();
        }
        self.epoch = None;
        self.last_ts_ns = 0;
        self.next_order = 0;
        self.open_len = 0;
        self.recent_encoded = [None; RECENT_ENCODED_CAP];
        self.recent_encoded_next = 0;
        self.dropped_unallocated = 0;
        self.unmatched_gpu_times = 0;
    }

    /// Stops recording and releases all heap storage held by the event ring and cached GPU meta.
    pub fn release(&mut self) {
        self.recording = false;
        self.ring = None;
        self.gpu_meta = None;
        self.clear();
    }

    /// Records one [`FrameObservation`] when recording is enabled. Zero cost when disabled.
    #[inline]
    pub fn observe(&mut self, event: FrameObservation<'_>) {
        self.observe_ref(&event);
    }

    #[inline]
    pub(crate) fn observe_ref(&mut self, event: &FrameObservation<'_>) {
        if !self.recording {
            return;
        }
        match event {
            FrameObservation::Stage(ev) => {
                self.record_stage_parts(ev.at(), ev.stage(), ev.boundary(), ev.seq());
            }
            FrameObservation::Encoded(enc) => {
                self.record_encoded_parts(
                    enc.at(),
                    enc.seq(),
                    enc.outcome(),
                    enc.skipped(),
                    enc.update_ms(),
                    enc.encode_ms(),
                    enc.refresh_hz(),
                    enc.input_to_frame(),
                    enc.cache_counts(),
                    enc.gpu_stats(),
                );
            }
            FrameObservation::GpuTime(gt) => {
                let Some((anchor_ns, stats)) = self.take_encoded(gt.seq) else {
                    self.unmatched_gpu_times = self.unmatched_gpu_times.saturating_add(1);
                    return;
                };
                self.push_event(
                    anchor_ns,
                    TraceEventKind::GpuFrame {
                        seq: gt.seq,
                        gpu_us: gt.gpu_us,
                        draw_calls: stats.map(|s| s.draw_calls),
                        render_passes: stats.map(|s| s.render_passes),
                        damage_pct: stats.map(|s| s.damage_pct),
                    },
                );
            }
            FrameObservation::GpuMeta(meta) => {
                self.gpu_meta = Some(Box::new((*meta).clone()));
            }
            FrameObservation::PipelineBuilt(ev) => self.record_pipeline_build(ev),
            FrameObservation::LayerTargetAllocated(ev) => self.record_layer_target_alloc(ev),
            FrameObservation::Acquire(ev) => self.record_frame_acquire(ev),
            FrameObservation::PresentWorker(ev) => self.record_present_worker(ev),
            FrameObservation::Interrupted => {
                self.open_len = 0;
                self.push_event(self.last_ts_ns, TraceEventKind::Interrupted);
            }
            _ => {}
        }
    }

    /// Captures an owned, `Send + Sync + 'static` Chrome Trace snapshot ready for JSON export
    /// on any thread.
    pub fn snapshot(&self) -> ChromeTraceExport {
        self.snapshot_with_gpu_meta(self.gpu_meta.as_deref())
    }

    pub(crate) fn snapshot_with_gpu_meta(
        &self,
        fallback_gpu_meta: Option<&rune::GpuMeta>,
    ) -> ChromeTraceExport {
        let mut events = self
            .ring
            .as_ref()
            .map_or_else(Vec::new, TraceRing::copy_to_vec);
        events.sort_unstable_by_key(TraceEvent::sort_key);
        let gpu_meta = self
            .gpu_meta
            .as_deref()
            .or(fallback_gpu_meta)
            .cloned()
            .map(Box::new);
        ChromeTraceExport {
            process_name: "Rune",
            thread_name: "UI",
            capacity: self.capacity,
            dropped_events: self.dropped_events(),
            unmatched_gpu_times: self.unmatched_gpu_times,
            gpu_meta,
            events: events.into_boxed_slice(),
        }
    }

    #[inline]
    fn rel_ns(&mut self, at: Instant) -> u64 {
        let epoch = *self.epoch.get_or_insert(at);
        let ns = at
            .saturating_duration_since(epoch)
            .as_nanos()
            .min(u64::MAX as u128) as u64;
        if ns > self.last_ts_ns {
            self.last_ts_ns = ns;
        }
        ns
    }

    #[inline]
    fn alloc_order(&mut self) -> u64 {
        let order = self.next_order;
        self.next_order = self.next_order.wrapping_add(1);
        order
    }

    fn push_event_ordered(&mut self, order: u64, ts_ns: u64, kind: TraceEventKind) {
        if let Some(ring) = &mut self.ring {
            ring.push(TraceEvent { order, ts_ns, kind });
        } else {
            self.dropped_unallocated = self.dropped_unallocated.saturating_add(1);
        }
    }

    fn push_event(&mut self, ts_ns: u64, kind: TraceEventKind) {
        let order = self.alloc_order();
        self.push_event_ordered(order, ts_ns, kind);
    }

    fn record_encoded_ts(&mut self, seq: u64, ts_ns: u64, gpu_stats: Option<FrameGpuStats>) {
        self.recent_encoded[self.recent_encoded_next] = Some((seq, ts_ns, gpu_stats));
        self.recent_encoded_next = (self.recent_encoded_next + 1) % RECENT_ENCODED_CAP;
    }

    fn take_encoded(&mut self, seq: u64) -> Option<(u64, Option<FrameGpuStats>)> {
        let mut found = None;
        for k in 0..RECENT_ENCODED_CAP {
            let idx = (self.recent_encoded_next + RECENT_ENCODED_CAP - 1 - k) % RECENT_ENCODED_CAP;
            if self.recent_encoded[idx].is_some_and(|(s, _, _)| s == seq) {
                let entry = self.recent_encoded[idx].take().map(|(_, ts, gs)| (ts, gs));
                found = found.or(entry);
            }
        }
        found
    }

    #[inline]
    pub(crate) fn ring_allocated_capacity(&self) -> usize {
        self.ring.as_ref().map_or(0, |r| r.items.capacity())
    }

    pub(crate) fn record_stage_parts(
        &mut self,
        at: Instant,
        stage: FrameStage,
        boundary: StageBoundary,
        seq: Option<u64>,
    ) {
        if !self.recording {
            return;
        }
        let ts_ns = self.rel_ns(at);
        let stage_idx = stage_slot(stage);
        match boundary {
            StageBoundary::Begin => {
                if self.open_len < MAX_STACK_DEPTH {
                    let open_order = self.alloc_order();
                    self.open[self.open_len] = OpenStage {
                        stage_idx,
                        seq,
                        start_ns: ts_ns,
                        open_order,
                    };
                    self.open_len += 1;
                } else {
                    self.dropped_unallocated = self.dropped_unallocated.saturating_add(1);
                }
            }
            StageBoundary::End => {
                let mut found = None;
                for i in (0..self.open_len).rev() {
                    if self.open[i].stage_idx == stage_idx && self.open[i].seq == seq {
                        found = Some(i);
                        break;
                    }
                }
                let Some(pos) = found else {
                    return;
                };
                let orphaned = self.open_len - pos - 1;
                if orphaned > 0 {
                    self.dropped_unallocated =
                        self.dropped_unallocated.saturating_add(orphaned as u64);
                }
                let open = self.open[pos];
                self.open_len = pos;
                let dur_ns = ts_ns.saturating_sub(open.start_ns);
                self.push_event_ordered(
                    open.open_order,
                    open.start_ns,
                    TraceEventKind::Stage {
                        stage_idx,
                        seq: open.seq,
                        dur_ns,
                    },
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_encoded_parts(
        &mut self,
        at: Instant,
        seq: u64,
        outcome: FrameOutcome,
        skipped: Option<FrameSkip>,
        update_ms: Option<f64>,
        encode_ms: Option<f64>,
        refresh_hz: Option<f64>,
        input_to_frame: Option<std::time::Duration>,
        cache: Option<FrameCacheCounts>,
        gpu_stats: Option<FrameGpuStats>,
    ) {
        if !self.recording {
            return;
        }
        let ts_ns = self.rel_ns(at);
        if outcome == FrameOutcome::Drawn && gpu_stats.and_then(|g| g.gpu_us).is_none() {
            self.record_encoded_ts(seq, ts_ns, gpu_stats);
        }
        let input_to_frame_us = input_to_frame.map(|d| nanos_to_us_round_u64(d.as_nanos()));
        self.push_event(
            ts_ns,
            TraceEventKind::Encoded {
                seq,
                outcome: outcome_index(outcome) as u8,
                skip_reason: skipped.map(skip_reason_code),
                update_ms,
                encode_ms,
                refresh_hz,
                input_to_frame_us,
                cache,
                gpu_stats,
            },
        );
        if let Some(gs) = gpu_stats
            && let Some(gpu_us) = gs.gpu_us
        {
            self.push_event(
                ts_ns,
                TraceEventKind::GpuFrame {
                    seq,
                    gpu_us,
                    draw_calls: Some(gs.draw_calls),
                    render_passes: Some(gs.render_passes),
                    damage_pct: Some(gs.damage_pct),
                },
            );
        }
    }
}

/// Owned, `Send + Sync + 'static` Chrome Trace Event JSON export (`{"traceEvents":[...]}`)
/// loadable in Perfetto UI and `chrome://tracing`.
#[derive(Clone, Debug)]
pub struct ChromeTraceExport {
    pub(crate) process_name: &'static str,
    pub(crate) thread_name: &'static str,
    pub(crate) capacity: usize,
    pub(crate) dropped_events: u64,
    pub(crate) unmatched_gpu_times: u64,
    pub(crate) gpu_meta: Option<Box<rune::GpuMeta>>,
    pub(crate) events: Box<[TraceEvent]>,
}

impl ChromeTraceExport {
    /// Sets the compile-time static process label written to the `process_name` metadata event.
    pub fn with_process_name(mut self, name: &'static str) -> Self {
        self.process_name = name;
        self
    }

    /// Sets the compile-time static UI thread label written to the `thread_name` metadata event.
    pub fn with_thread_name(mut self, name: &'static str) -> Self {
        self.thread_name = name;
        self
    }

    /// Number of recorded timeline events included in `traceEvents` (excluding metadata events).
    pub fn event_count(&self) -> usize {
        self.events.len()
    }

    /// Number of events evicted or dropped before this snapshot was taken.
    pub fn dropped_events(&self) -> u64 {
        self.dropped_events
    }

    /// Number of unmatched asynchronous `GpuTime` samples dropped because no encoded frame
    /// timestamp was available to anchor them.
    pub fn unmatched_gpu_times(&self) -> u64 {
        self.unmatched_gpu_times
    }

    /// Configured ring capacity of the source recorder.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Optional GPU adapter/swapchain metadata captured during the trace.
    pub fn gpu_meta(&self) -> Option<&rune::GpuMeta> {
        self.gpu_meta.as_deref()
    }

    /// Serializes this trace as strictly valid RFC 8259 Chrome Trace Event JSON into `out`.
    pub fn write_json(&self, out: &mut impl Write) -> io::Result<()> {
        json::write_chrome_trace_json(self, out)
    }

    /// Serializes this trace to an owned Chrome Trace Event JSON `String`.
    pub fn to_json_string(&self) -> String {
        let mut buf = Vec::with_capacity(512 + self.events.len().saturating_mul(112));
        if self.write_json(&mut buf).is_err() {
            return String::new();
        }
        String::from_utf8(buf).unwrap_or_default()
    }
}

impl WindowMonitor {
    /// Enables or pauses opt-in Chrome Trace Event recording on this monitor using
    /// [`DEFAULT_TRACE_CAPACITY`]. Zero allocation until enabled.
    pub fn set_trace_recording(&mut self, active: bool) {
        self.set_trace_recording_with_capacity(active, DEFAULT_TRACE_CAPACITY);
    }

    /// Enables or pauses opt-in Chrome Trace Event recording on this monitor with an explicit
    /// bounded event ring `capacity` (`0` disables event storage).
    pub fn set_trace_recording_with_capacity(&mut self, active: bool, capacity: usize) {
        if active {
            let needs_new = self
                .trace
                .as_deref()
                .is_none_or(|t| t.capacity() != capacity);
            if needs_new {
                self.trace = Some(Box::new(ChromeTraceRecorder::new(capacity)));
            }
            if let Some(trace) = self.trace.as_deref_mut() {
                trace.set_recording(true);
            }
        } else if let Some(trace) = self.trace.as_deref_mut() {
            trace.set_recording(false);
        }
        self.sync_gate();
        self.sync_gauge();
    }

    /// Whether Chrome Trace Event recording is currently active on this monitor.
    pub fn is_trace_recording(&self) -> bool {
        self.trace.as_deref().is_some_and(ChromeTraceRecorder::is_recording)
    }

    /// Number of recorded Chrome Trace timeline events currently retained (`0` when disabled).
    pub fn trace_event_count(&self) -> usize {
        self.trace.as_deref().map_or(0, ChromeTraceRecorder::len)
    }

    /// Whether the opt-in Chrome Trace event ring currently holds allocated heap storage.
    pub fn is_trace_ring_allocated(&self) -> bool {
        self.trace
            .as_deref()
            .is_some_and(ChromeTraceRecorder::is_allocated)
    }

    /// Stops Chrome Trace recording and drops the trace ring heap buffer.
    pub fn release_trace_ring(&mut self) {
        self.trace = None;
        self.sync_gate();
        self.sync_gauge();
    }

    /// Captures an owned, `Send + Sync + 'static` [`ChromeTraceExport`] from the monitor's
    /// opt-in trace ring (empty trace when recording was never enabled).
    pub fn capture_chrome_trace(&self) -> ChromeTraceExport {
        match self.trace.as_deref() {
            Some(trace) => trace.snapshot_with_gpu_meta(self.gpu_meta()),
            None => ChromeTraceExport {
                process_name: "Rune",
                thread_name: "UI",
                capacity: 0,
                dropped_events: 0,
                unmatched_gpu_times: 0,
                gpu_meta: self.gpu_meta().cloned().map(Box::new),
                events: Box::default(),
            },
        }
    }
}
#[cfg(test)]
pub(crate) fn verify_reserve_clamp_preserves_order() {
    let mut ring = TraceRing::try_new(INITIAL_TRACE_CAPACITY * 4).expect("ring alloc");
    for i in 0..INITIAL_TRACE_CAPACITY as u64 {
        ring.push_inner(
            TraceEvent {
                order: i,
                ts_ns: i * 1_000,
                kind: TraceEventKind::Interrupted,
            },
            true,
        );
    }
    assert_eq!(ring.items.len(), INITIAL_TRACE_CAPACITY);
    assert_eq!(ring.capacity, INITIAL_TRACE_CAPACITY * 4);

    // Simulate a try_reserve_exact failure on the growth boundary: must clamp capacity and wrap.
    let first_overflow = INITIAL_TRACE_CAPACITY as u64;
    ring.push_inner(
        TraceEvent {
            order: first_overflow,
            ts_ns: first_overflow * 1_000,
            kind: TraceEventKind::Interrupted,
        },
        false,
    );
    assert_eq!(ring.capacity, INITIAL_TRACE_CAPACITY);
    assert_eq!(ring.dropped, 1);

    // Subsequent pushes with allow_grow = true MUST NOT grow past the clamped capacity or corrupt order.
    for extra in 1..=4u64 {
        let ord = first_overflow + extra;
        ring.push_inner(
            TraceEvent {
                order: ord,
                ts_ns: ord * 1_000,
                kind: TraceEventKind::Interrupted,
            },
            true,
        );
    }
    assert_eq!(ring.items.len(), INITIAL_TRACE_CAPACITY);
    assert_eq!(ring.dropped, 5);
    let ordered: Vec<u64> = ring.copy_to_vec().into_iter().map(|e| e.order).collect();
    let expected: Vec<u64> = (5..5 + INITIAL_TRACE_CAPACITY as u64).collect();
    assert_eq!(ordered, expected);
}