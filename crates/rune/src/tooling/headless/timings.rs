//! Structured CPU and GPU per-pass timing telemetry and JSON export for deterministic headless
//! rendering ([`PassTimings`], [`RenderPassTiming`]).

use serde_json::{Value, json};

use crate::time::Instant;
use crate::{FrameCacheCounts, FrameStage, FrameStageEvent, StageBoundary};

/// Per-pass CPU and optional GPU timing entry recorded for one render pass group within a frame.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderPassTiming {
    /// Pass group label (for example `"upload"`, `"frame"`, `"compositor"`, `"alpha"`, or
    /// `"submit"`).
    pub name: String,
    /// CPU work/encoding duration for this pass group in milliseconds.
    pub cpu_ms: f64,
    /// GPU execution duration in milliseconds from `wgpu::Features::TIMESTAMP_QUERY` when
    /// supported by the adapter and recorded for this pass; `None` otherwise (`null` in JSON).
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

    /// Serializes this pass entry to a structured [`serde_json::Value`].
    pub fn to_json_value(&self) -> Value {
        json!({
            "name": self.name,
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
    /// Total GPU execution duration in milliseconds from hardware timestamp queries when
    /// `wgpu::Features::TIMESTAMP_QUERY` is available, or `None` (`null` in JSON) when
    /// unavailable or disabled.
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

    /// Serializes this timing record to a structured [`serde_json::Value`].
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
        serde_json::to_string(&self.to_json_value()).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Serializes this timing record to a pretty-printed JSON string.
    pub fn to_json_pretty(&self) -> String {
        serde_json::to_string_pretty(&self.to_json_value()).unwrap_or_else(|_| "{}".to_owned())
    }

    /// Serializes a sequence of frame timings to a [`serde_json::Value`] JSON array.
    pub fn export_series_json_value(frames: &[PassTimings]) -> Value {
        Value::Array(frames.iter().map(PassTimings::to_json_value).collect())
    }

    /// Serializes a sequence of frame timings to a compact JSON array string.
    pub fn export_series_json(frames: &[PassTimings]) -> String {
        serde_json::to_string(&Self::export_series_json_value(frames))
            .unwrap_or_else(|_| "[]".to_owned())
    }

    /// Serializes a sequence of frame timings to a pretty-printed JSON array string.
    pub fn export_series_json_pretty(frames: &[PassTimings]) -> String {
        serde_json::to_string_pretty(&Self::export_series_json_value(frames))
            .unwrap_or_else(|_| "[]".to_owned())
    }
}

#[inline]
pub(super) fn sanitize_ms(ms: f64) -> f64 {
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

#[derive(Default)]
struct StageSpan {
    depth: u32,
    begin: Option<Instant>,
    total_ms: f64,
}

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
#[derive(Default)]
pub(super) struct StageAccumulator {
    layout: StageSpan,
    paint: StageSpan,
}

impl StageAccumulator {
    pub(super) fn reset(&mut self) {
        self.layout.reset();
        self.paint.reset();
    }

    pub(super) fn observe(&mut self, event: &FrameStageEvent) {
        self.record(event.stage(), event.boundary(), event.at());
    }

    pub(super) fn record(&mut self, stage: FrameStage, boundary: StageBoundary, at: Instant) {
        match stage {
            FrameStage::Layout => self.layout.record(boundary, at),
            FrameStage::Paint => self.paint.record(boundary, at),
            _ => {}
        }
    }

    #[inline]
    pub(super) fn layout_ms(&self) -> f64 {
        self.layout.total_ms
    }

    #[inline]
    pub(super) fn paint_ms(&self) -> f64 {
        self.paint.total_ms
    }
}

/// Single-frame GPU render-pass timestamp query helper backed by `wgpu::Features::TIMESTAMP_QUERY`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct GpuTimer {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    read: wgpu::Buffer,
    period_ns: f32,
}

#[cfg(not(target_arch = "wasm32"))]
impl GpuTimer {
    /// Allocates a 2-slot timestamp query set and staging buffer when `gpu` supports
    /// [`wgpu::Features::TIMESTAMP_QUERY`]; returns `None` otherwise.
    pub(super) fn new(gpu: &crate::render::Gpu) -> Option<Self> {
        if !gpu.device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let queries = gpu.device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("rune-headless-pass-timestamps"),
            ty: wgpu::QueryType::Timestamp,
            count: 2,
        });
        let resolve = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rune-headless-pass-timestamps-resolve"),
            size: 16,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let read = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rune-headless-pass-timestamps-read"),
            size: 16,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let period_ns = gpu.queue.get_timestamp_period();
        Some(Self { queries, resolve, read, period_ns })
    }

    /// Returns render-pass timestamp writes targeting slots `0` (begin) and `1` (end).
    pub(super) fn pass_writes(&self) -> wgpu::RenderPassTimestampWrites<'_> {
        wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(0),
            end_of_pass_write_index: Some(1),
        }
    }

    /// Resolves query slots `0..2` and copies the 16-byte result into the mappable staging buffer.
    pub(super) fn resolve_into(&self, encoder: &mut wgpu::CommandEncoder) {
        encoder.resolve_query_set(&self.queries, 0..2, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.read, 0, 16);
    }

    /// Blocks until the submitted frame finishes and returns the elapsed GPU time in milliseconds,
    /// or `None` if polling/mapping fails or the adapter reported invalid timestamps.
    pub(super) fn read_ms(&self, device: &wgpu::Device) -> Option<f64> {
        let slice = self.read.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        rune_gpu::health::poll(device, wgpu::PollType::wait_indefinitely()).ok()?;
        let ticks = {
            let data = slice.get_mapped_range().ok()?;
            let words: &[u64] = bytemuck::cast_slice(&data);
            (words.len() >= 2).then(|| [words[0], words[1]])
        };
        self.read.unmap();
        let [begin, end] = ticks?;
        if end >= begin && (begin != 0 || end != 0) && self.period_ns.is_finite() && self.period_ns > 0.0 {
            Some((end - begin) as f64 * f64::from(self.period_ns) / 1e6)
        } else {
            None
        }
    }
}