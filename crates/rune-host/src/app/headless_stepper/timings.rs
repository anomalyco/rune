//! Structured CPU and GPU per-pass timing telemetry and JSON export for deterministic headless
//! rendering ([`PassTimings`], [`RenderPassTiming`]).

use std::io::Write as _;

#[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
use rune_json::{Value, json};

use crate::FrameCacheCounts;
#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
use crate::time::Instant;
#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
use crate::{FrameStage, FrameStageEvent, StageBoundary};

/// Per-pass CPU and optional GPU timing entry recorded for one render pass group within a frame.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderPassTiming {
    /// Pass group label (for example `"upload"`, `"frame"`, `"compositor"`, `"alpha"`, or
    /// `"submit"`).
    pub name: String,
    /// CPU work/encoding duration for this pass group in milliseconds.
    pub cpu_ms: f64,
    /// GPU execution duration in milliseconds from hardware timestamp queries when supported by
    /// the device and recorded for this pass; `None` otherwise (`null` in JSON). Default UI
    /// `"frame"` passes require `wgpu::Features::TIMESTAMP_QUERY`; custom `"compositor"` passes
    /// additionally require `wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS`.
    pub gpu_ms: Option<f64>,
    /// Number of GPU render passes executed in this group (`0` for CPU-only upload/submit stages,
    /// `1 + extra_passes` for `"frame"`).
    pub pass_count: u32,
}

impl RenderPassTiming {
    /// Constructs a new [`RenderPassTiming`] with sanitized finite non-negative durations.
    pub fn new(
        name: impl Into<String>,
        cpu_ms: f64,
        gpu_ms: Option<f64>,
        pass_count: u32,
    ) -> Self {
        Self {
            name: name.into(),
            cpu_ms: sanitize_ms(cpu_ms),
            gpu_ms: gpu_ms.map(sanitize_ms),
            pass_count,
        }
    }

    /// Serializes this pass entry to a structured [`rune_json::Value`].
    #[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
    pub fn to_json_value(&self) -> Value {
        json!({
            "name": &self.name,
            "cpu_ms": round_ms(self.cpu_ms),
            "gpu_ms": self.gpu_ms.map(round_ms),
            "pass_count": self.pass_count,
        })
    }
}

/// Structured per-frame CPU and GPU timing, draw-instance, layer, and cache telemetry.
///
/// Captures stage timings (`update_ms`, `layout_ms`, `paint_ms`, `encode_ms`), optional hardware
/// GPU timestamp timings (`gpu_ms` and per-pass `passes`), draw/layer counts, and cache hit/miss
/// counts. Recording timings never perturbs frame rendering determinism.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PassTimings {
    /// Zero-based index of this frame within the headless stepping session.
    pub frame_index: u64,
    /// Virtual timeline timestamp in seconds at which this frame was rendered.
    pub time_s: f64,
    /// Total CPU runtime update duration in milliseconds (queued updates, `poll`, view, commit,
    /// layout, paint, and settle passes).
    pub update_ms: f64,
    /// CPU layout stage duration in milliseconds (accumulated across non-overlapping
    /// [`FrameStage::Layout`] spans during this frame).
    pub layout_ms: f64,
    /// CPU paint stage duration in milliseconds (accumulated across non-overlapping
    /// [`FrameStage::Paint`] spans during this frame).
    pub paint_ms: f64,
    /// CPU GPU-resource upload, command-encoding, and submission duration in milliseconds.
    pub encode_ms: f64,
    /// Total GPU execution duration in milliseconds from hardware timestamp queries, or `None`
    /// (`null` in JSON) when unavailable or disabled.
    ///
    /// Default UI frames use render-pass timestamp writes (`wgpu::Features::TIMESTAMP_QUERY`).
    /// Frames drawn by a custom [`Compositor`](crate::Compositor) bracket `Compositor::render`
    /// with encoder-level timestamp writes and therefore require both
    /// `wgpu::Features::TIMESTAMP_QUERY` and `wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS`
    /// (requested automatically by [`HeadlessStepper::new`](super::HeadlessStepper::new) when
    /// supported by the adapter).
    pub gpu_ms: Option<f64>,
    /// Number of draw instances submitted for this frame (`rt.instances.len()`).
    pub instance_count: u32,
    /// Number of extra isolated layer, blur, or shader render passes encoded this frame.
    pub extra_passes: u32,
    /// Number of live offscreen layer targets held by the renderer after this frame.
    pub layer_targets: u32,
    /// Resident offscreen layer target memory in bytes after this frame.
    pub layer_bytes: u64,
    /// Number of new offscreen layer target allocations performed on this frame.
    pub layer_allocations: u64,
    /// Combined cache hits (`cache_counts.memo_hits + cache_counts.paint_hits`) for this frame.
    pub cache_hits: u32,
    /// Combined cache misses (`cache_counts.memo_misses + cache_counts.paint_misses`) for this
    /// frame.
    pub cache_misses: u32,
    /// Per-subsystem retained cache breakdown (`memo_hits`, `memo_misses`, `paint_hits`,
    /// `paint_misses`).
    pub cache_counts: FrameCacheCounts,
    /// Number of extra zero-dt layout-callback settle passes executed before rendering this frame.
    pub settle_passes: u32,
    /// Whether `App::settle_ready` reported ready before rendering (always `true` when no
    /// `settle_ready` predicate is installed).
    pub settled: bool,
    /// Ordered per-pass CPU/GPU timing breakdown for this frame.
    pub passes: Vec<RenderPassTiming>,
}

impl PassTimings {
    /// Total CPU time (`update_ms + encode_ms`) spent producing this frame in milliseconds.
    #[inline]
    pub fn total_cpu_ms(&self) -> f64 {
        sanitize_ms(self.update_ms) + sanitize_ms(self.encode_ms)
    }

    /// Serializes this timing record to a structured [`rune_json::Value`].
    #[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
    pub fn to_json_value(&self) -> Value {
        let passes: Vec<Value> = self.passes.iter().map(RenderPassTiming::to_json_value).collect();
        json!({
            "frame_index": self.frame_index,
            "time_s": sanitize_time_s(self.time_s),
            "update_ms": round_ms(self.update_ms),
            "layout_ms": round_ms(self.layout_ms),
            "paint_ms": round_ms(self.paint_ms),
            "encode_ms": round_ms(self.encode_ms),
            "total_cpu_ms": round_ms(self.total_cpu_ms()),
            "gpu_ms": self.gpu_ms.map(round_ms),
            "instance_count": self.instance_count,
            "extra_passes": self.extra_passes,
            "layer_targets": self.layer_targets,
            "layer_bytes": self.layer_bytes,
            "layer_allocations": self.layer_allocations,
            "cache_hits": self.cache_hits,
            "cache_misses": self.cache_misses,
            "cache_counts": {
                "memo_hits": self.cache_counts.memo_hits,
                "memo_misses": self.cache_counts.memo_misses,
                "paint_hits": self.cache_counts.paint_hits,
                "paint_misses": self.cache_counts.paint_misses,
            },
            "settle_passes": self.settle_passes,
            "settled": self.settled,
            "passes": passes,
        })
    }

    /// Serializes this timing record to a compact JSON string.
    pub fn to_json(&self) -> String {
        let mut w = JsonBuf::new(384 + self.passes.len() * 64, false);
        w.write_pass_timings(self);
        w.finish("{}")
    }

    /// Serializes this timing record to a pretty-printed JSON string.
    pub fn to_json_pretty(&self) -> String {
        let mut w = JsonBuf::new(512 + self.passes.len() * 96, true);
        w.write_pass_timings(self);
        w.finish("{}")
    }

    /// Serializes a sequence of frame timings to a [`rune_json::Value`] JSON array.
    #[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
    pub fn export_series_json_value(frames: &[PassTimings]) -> Value {
        Value::Array(frames.iter().map(PassTimings::to_json_value).collect())
    }

    /// Serializes a sequence of frame timings to a compact JSON array string.
    pub fn export_series_json(frames: &[PassTimings]) -> String {
        let cap = 2 + frames.iter().map(|f| 384 + f.passes.len() * 64).sum::<usize>();
        let mut w = JsonBuf::new(cap, false);
        w.write_array(frames, JsonBuf::write_pass_timings);
        w.finish("[]")
    }

    /// Serializes a sequence of frame timings to a pretty-printed JSON array string.
    pub fn export_series_json_pretty(frames: &[PassTimings]) -> String {
        let cap = 2 + frames.iter().map(|f| 512 + f.passes.len() * 96).sum::<usize>();
        let mut w = JsonBuf::new(cap, true);
        w.write_array(frames, JsonBuf::write_pass_timings);
        w.finish("[]")
    }
}

struct JsonBuf {
    buf: Vec<u8>,
    pretty: bool,
    depth: usize,
    need_comma: bool,
}

impl JsonBuf {
    fn new(cap: usize, pretty: bool) -> Self {
        Self { buf: Vec::with_capacity(cap), pretty, depth: 0, need_comma: false }
    }

    fn finish(self, fallback: &str) -> String {
        String::from_utf8(self.buf).unwrap_or_else(|_| fallback.to_owned())
    }

    fn newline_indent(&mut self) {
        if self.pretty {
            self.buf.push(b'\n');
            for _ in 0..self.depth {
                self.buf.extend_from_slice(b"  ");
            }
        }
    }

    fn obj(&mut self, f: impl FnOnce(&mut Self)) {
        self.buf.push(b'{');
        if self.pretty {
            self.depth += 1;
        }
        let prev = self.need_comma;
        self.need_comma = false;
        f(self);
        let had_items = self.need_comma;
        self.need_comma = prev;
        if self.pretty {
            self.depth -= 1;
        }
        if had_items {
            self.newline_indent();
        }
        self.buf.push(b'}');
    }

    fn write_array<T>(&mut self, items: &[T], mut f: impl FnMut(&mut Self, &T)) {
        if items.is_empty() {
            self.buf.extend_from_slice(b"[]");
            return;
        }
        self.buf.push(b'[');
        if self.pretty {
            self.depth += 1;
        }
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                self.buf.push(b',');
            }
            self.newline_indent();
            f(self, item);
        }
        if self.pretty {
            self.depth -= 1;
        }
        self.newline_indent();
        self.buf.push(b']');
    }

    fn field(&mut self, key: &str) {
        if self.need_comma {
            self.buf.push(b',');
        }
        self.need_comma = true;
        self.newline_indent();
        self.buf.push(b'"');
        self.buf.extend_from_slice(key.as_bytes());
        self.buf.extend_from_slice(if self.pretty { b"\": " } else { b"\":" });
    }

    fn u32_field(&mut self, key: &str, v: u32) {
        self.field(key);
        write!(self.buf, "{v}").ok();
    }

    fn u64_field(&mut self, key: &str, v: u64) {
        self.field(key);
        write!(self.buf, "{v}").ok();
    }

    fn bool_field(&mut self, key: &str, v: bool) {
        self.field(key);
        self.buf.extend_from_slice(if v { b"true" } else { b"false" });
    }

    fn f64_field(&mut self, key: &str, v: f64) {
        self.field(key);
        write_json_f64(&mut self.buf, v);
    }

    fn opt_f64_field(&mut self, key: &str, v: Option<f64>) {
        self.field(key);
        match v {
            Some(x) if x.is_finite() => write_json_f64(&mut self.buf, x),
            _ => self.buf.extend_from_slice(b"null"),
        }
    }

    fn str_field(&mut self, key: &str, s: &str) {
        self.field(key);
        write_json_str(&mut self.buf, s);
    }

    fn write_render_pass(&mut self, p: &RenderPassTiming) {
        self.obj(|j| {
            j.f64_field("cpu_ms", round_ms(p.cpu_ms));
            j.opt_f64_field("gpu_ms", p.gpu_ms.map(round_ms));
            j.str_field("name", &p.name);
            j.u32_field("pass_count", p.pass_count);
        });
    }

    fn write_pass_timings(&mut self, t: &PassTimings) {
        self.obj(|j| {
            j.field("cache_counts");
            j.obj(|j| {
                j.u32_field("memo_hits", t.cache_counts.memo_hits);
                j.u32_field("memo_misses", t.cache_counts.memo_misses);
                j.u32_field("paint_hits", t.cache_counts.paint_hits);
                j.u32_field("paint_misses", t.cache_counts.paint_misses);
            });
            j.u32_field("cache_hits", t.cache_hits);
            j.u32_field("cache_misses", t.cache_misses);
            j.f64_field("encode_ms", round_ms(t.encode_ms));
            j.u32_field("extra_passes", t.extra_passes);
            j.u64_field("frame_index", t.frame_index);
            j.opt_f64_field("gpu_ms", t.gpu_ms.map(round_ms));
            j.u32_field("instance_count", t.instance_count);
            j.u64_field("layer_allocations", t.layer_allocations);
            j.u64_field("layer_bytes", t.layer_bytes);
            j.u32_field("layer_targets", t.layer_targets);
            j.f64_field("layout_ms", round_ms(t.layout_ms));
            j.f64_field("paint_ms", round_ms(t.paint_ms));
            j.field("passes");
            j.write_array(&t.passes, JsonBuf::write_render_pass);
            j.u32_field("settle_passes", t.settle_passes);
            j.bool_field("settled", t.settled);
            j.f64_field("time_s", sanitize_time_s(t.time_s));
            j.f64_field("total_cpu_ms", round_ms(t.total_cpu_ms()));
            j.f64_field("update_ms", round_ms(t.update_ms));
        });
    }
}

fn write_json_f64(buf: &mut Vec<u8>, v: f64) {
    if !v.is_finite() {
        buf.extend_from_slice(b"null");
        return;
    }
    let start = buf.len();
    write!(buf, "{v}").ok();
    if !buf[start..].iter().any(|&b| b == b'.' || b == b'e' || b == b'E') {
        buf.extend_from_slice(b".0");
    }
}

fn write_json_str(buf: &mut Vec<u8>, s: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    buf.push(b'"');
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let esc: &[u8] = match b {
            b'"' => b"\\\"",
            b'\\' => b"\\\\",
            0x08 => b"\\b",
            0x0c => b"\\f",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            b'\t' => b"\\t",
            0x00..=0x1f => {
                if start < i {
                    buf.extend_from_slice(&bytes[start..i]);
                }
                buf.extend_from_slice(&[
                    b'\\',
                    b'u',
                    b'0',
                    b'0',
                    HEX[(b >> 4) as usize],
                    HEX[(b & 0x0f) as usize],
                ]);
                start = i + 1;
                continue;
            }
            _ => continue,
        };
        if start < i {
            buf.extend_from_slice(&bytes[start..i]);
        }
        buf.extend_from_slice(esc);
        start = i + 1;
    }
    if start < bytes.len() {
        buf.extend_from_slice(&bytes[start..]);
    }
    buf.push(b'"');
}

#[inline]
#[doc(hidden)] pub fn sanitize_ms(ms: f64) -> f64 {
    if ms.is_finite() && ms >= 0.0 { ms } else { 0.0 }
}

#[inline]
fn sanitize_time_s(t: f64) -> f64 {
    if t.is_finite() { t } else { 0.0 }
}

/// Rounds millisecond durations to microsecond precision (3 decimal places) after sanitizing
/// non-finite or negative values so exported JSON stays clean and deterministic.
#[inline]
fn round_ms(ms: f64) -> f64 {
    let clean = sanitize_ms(ms);
    (clean * 1000.0).round() / 1000.0
}

#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
#[derive(Default)]
#[doc(hidden)] pub struct StageSpan {
    depth: u32,
    begin: Option<Instant>,
    total_ms: f64,
}

#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
impl StageSpan {
    fn reset(&mut self) {
        self.depth = 0;
        self.begin = None;
        self.total_ms = 0.0;
    }

    fn record(&mut self, boundary: StageBoundary, at: Instant) {
        match boundary {
            StageBoundary::Begin => {
                if self.depth == 0 {
                    self.begin = Some(at);
                }
                self.depth = self.depth.saturating_add(1);
            }
            StageBoundary::End => {
                self.depth = self.depth.saturating_sub(1);
                if self.depth == 0
                    && let Some(start) = self.begin.take()
                {
                    let elapsed = at.saturating_duration_since(start).as_secs_f64() * 1000.0;
                    self.total_ms += sanitize_ms(elapsed);
                }
            }
        }
    }
}

/// Accumulates `FrameStage::Layout` and `FrameStage::Paint` wall-clock spans within one stepped
/// frame without double-counting nested scopes.
#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
#[derive(Default)]
#[doc(hidden)] pub struct StageAccumulator {
    layout: StageSpan,
    paint: StageSpan,
}

#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
impl StageAccumulator {
    #[doc(hidden)] pub fn reset(&mut self) {
        self.layout.reset();
        self.paint.reset();
    }

    #[doc(hidden)] pub fn observe(&mut self, event: &FrameStageEvent) {
        self.record(event.stage(), event.boundary(), event.at());
    }

    #[doc(hidden)] pub fn record(&mut self, stage: FrameStage, boundary: StageBoundary, at: Instant) {
        match stage {
            FrameStage::Layout => self.layout.record(boundary, at),
            FrameStage::Paint => self.paint.record(boundary, at),
            _ => {}
        }
    }

    #[inline]
    #[doc(hidden)] pub fn layout_ms(&self) -> f64 {
        self.layout.total_ms
    }

    #[inline]
    #[doc(hidden)] pub fn paint_ms(&self) -> f64 {
        self.paint.total_ms
    }
}

/// Single-frame GPU timestamp query helper backed by `wgpu::Features::TIMESTAMP_QUERY` (and
/// `wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS` when bracketing custom compositors).
#[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")))]
#[doc(hidden)] pub struct GpuTimer {
    queries: rune_gpu::QuerySet,
    resolve: rune_gpu::Buffer,
    read: rune_gpu::Buffer,
    period_ns: f32,
    inside_encoders: bool,
    deferred_resolve: bool,
}

#[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")))]
impl GpuTimer {
    /// Allocates a 2-slot timestamp query set and staging buffer when `gpu` supports
    /// [`wgpu::Features::TIMESTAMP_QUERY`]; returns `None` otherwise.
    #[doc(hidden)] pub fn new(gpu: &crate::render::Gpu) -> Option<Self> {
        let features = gpu.device.features();
        if !features.contains(rune_gpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let inside_encoders = features.contains(rune_gpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS);
        let queries = gpu.device.create_query_set(&rune_gpu::QuerySetDescriptor {
            label: Some("rune-headless-pass-timestamps"),
            ty: rune_gpu::QueryType::Timestamp,
            count: 2,
        });
        let resolve = gpu.device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("rune-headless-pass-timestamps-resolve"),
            size: 16,
            usage: rune_gpu::BufferUsages::QUERY_RESOLVE | rune_gpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let read = create_timestamp_read_buffer(&gpu.device);
        let period_ns = gpu.queue.get_timestamp_period();
        let deferred_resolve = gpu.backend == rune_gpu::Backend::Metal;
        Some(Self { queries, resolve, read, period_ns, inside_encoders, deferred_resolve })
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn read_buffer(&self) -> &rune_gpu::Buffer {
        &self.read
    }

    /// Returns render-pass timestamp writes targeting slots `0` (begin) and `1` (end).
    #[doc(hidden)] pub fn pass_writes(&self) -> rune_gpu::RenderPassTimestampWrites<'_> {
        rune_gpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(0),
            end_of_pass_write_index: Some(1),
        }
    }

    /// Encodes the start timestamp (slot `0`) directly on `encoder` when the device supports
    /// `wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS`. Returns `true` if written.
    #[doc(hidden)] pub fn write_begin(&self, encoder: &mut rune_gpu::CommandEncoder) -> bool {
        if !self.inside_encoders {
            return false;
        }
        encoder.write_timestamp(&self.queries, 0);
        true
    }

    /// Encodes the end timestamp (slot `1`) directly on `encoder`. Must only be called after
    /// [`Self::write_begin`] returned `true`.
    #[doc(hidden)] pub fn write_end(&self, encoder: &mut rune_gpu::CommandEncoder) {
        debug_assert!(self.inside_encoders);
        encoder.write_timestamp(&self.queries, 1);
    }

    /// Returns `true` when query resolution must run on a follow-up command buffer after the
    /// render submission completes (Apple Silicon Metal).
    #[doc(hidden)] pub fn needs_deferred_resolve(&self) -> bool {
        self.deferred_resolve
    }

    /// Resolves query slots `0..2` and copies the 16-byte result into the mappable staging buffer.
    #[doc(hidden)] pub fn resolve_into(&self, encoder: &mut rune_gpu::CommandEncoder) {
        encoder.resolve_query_set(&self.queries, 0..2, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.read, 0, 16);
    }

    /// Waits for the render submission and submits a deferred resolve pass on Metal, then reads
    /// back the elapsed GPU time in milliseconds.
    #[doc(hidden)] pub fn resolve_and_read_ms(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
    ) -> Option<f64> {
        if self.deferred_resolve {
            if rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).is_err() {
                return None;
            }
            let mut encoder = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
                label: Some("rune-headless-pass-timestamps-resolve"),
            });
            self.resolve_into(&mut encoder);
            queue.submit([encoder.finish()]);
        }
        self.read_ms(device)
    }

    /// Blocks until the submitted frame finishes and returns the elapsed GPU time in milliseconds,
    /// or `None` if polling/mapping fails or the adapter reported invalid timestamps.
    ///
    /// Only unmaps the staging buffer when the mapping callback reported `Ok(())`, and replaces
    /// the staging buffer after any poll or mapping failure so subsequent frames stay clean.
    #[doc(hidden)] pub fn read_ms(&mut self, device: &rune_gpu::Device) -> Option<f64> {
        let map_status = std::sync::Arc::new(std::sync::Mutex::new(None));
        let map_slot = std::sync::Arc::clone(&map_status);
        let slice = self.read.slice(..);
        slice.map_async(rune_gpu::MapMode::Read, move |res| {
            *crate::sync::lock_unpoisoned(&map_slot) = Some(res);
        });
        let poll_ok = rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).is_ok();
        let map_result = crate::sync::lock_unpoisoned(&map_status).take();
        let (should_read, is_mapped, needs_reset) = classify_timestamp_map(poll_ok, map_result);
        let ticks = if should_read {
            slice.get_mapped_range().ok().and_then(|data| {
                let words: &[u64] = bytemuck::cast_slice(&data);
                (words.len() >= 2).then(|| [words[0], words[1]])
            })
        } else {
            None
        };
        if is_mapped {
            self.read.unmap();
        }
        if needs_reset {
            self.read = create_timestamp_read_buffer(device);
        }
        let [begin, end] = ticks?;
        decode_timestamp_ms(begin, end, self.period_ns)
    }
}

#[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")))]
fn create_timestamp_read_buffer(device: &rune_gpu::Device) -> rune_gpu::Buffer {
    device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("rune-headless-pass-timestamps-read"),
        size: 16,
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    })
}

/// Classifies a timestamp staging-buffer poll + `map_async` outcome into
/// `(should_read, is_mapped, needs_reset)`.
#[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")))]
#[doc(hidden)] pub fn classify_timestamp_map(
    poll_ok: bool,
    map_result: Option<Result<(), rune_gpu::BufferAsyncError>>,
) -> (bool, bool, bool) {
    let is_mapped = matches!(map_result, Some(Ok(())));
    let should_read = poll_ok && is_mapped;
    let needs_reset = !should_read;
    (should_read, is_mapped, needs_reset)
}

/// Converts a `[begin, end]` GPU timestamp tick pair into milliseconds, returning `None` when
/// ticks are reversed, zeroed, sentinel (`u64::MAX`), or the timestamp period is invalid.
#[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")))]
#[doc(hidden)] pub fn decode_timestamp_ms(begin: u64, end: u64, period_ns: f32) -> Option<f64> {
    if end >= begin
        && (begin != 0 || end != 0)
        && begin != u64::MAX
        && end != u64::MAX
        && period_ns.is_finite()
        && period_ns > 0.0
    {
        Some((end - begin) as f64 * f64::from(period_ns) / 1e6)
    } else {
        None
    }
}
