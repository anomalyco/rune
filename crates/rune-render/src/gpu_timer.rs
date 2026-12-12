//! Zero-stall asynchronous GPU render-pass timestamp ring and per-frame draw-call / render-pass
//! counters.
//!
//! When perf recording is inactive (the default), zero `wgpu::QuerySet` or staging buffers are
//! allocated (`Renderer::gpu_timer == None`). While active on adapters supporting
//! `wgpu::Features::TIMESTAMP_QUERY`, a 4-slot explicit state-machine ring issues non-blocking
//! `map_async(Read)` readbacks after `queue.submit(...)` and harvests completed microsecond
//! durations on subsequent frames without ever stalling the UI thread.
//!
//! On `wgpu::Backend::Metal`, Apple Silicon counter resolves can race the render pass's final
//! fragment timestamp when encoded into the same command buffer, so resolve+copy is deferred
//! through `SlotPhase::AwaitingGpu` until `queue.on_submitted_work_done` signals completion and is
//! then encoded on a follow-up UI-thread command buffer. Live `wasm32` WebGPU hosts do not wire
//! this ring yet (`gpu_us = None`), though the module compiles cleanly for `wasm32`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::Renderer;

/// Number of pipelined timestamp query slots in [`GpuTimestampRing`].
pub const GPU_TIMER_SLOTS: usize = 4;

/// Byte size of one 2-timestamp `[begin, end]` readback buffer (`2 * u64`).
const TIMESTAMP_PAIR_BYTES: u64 = 16;

/// Low 2-bit tag inside each slot's monotonic generation-stamped `AtomicU64` callback signal.
const SIGNAL_PENDING: u64 = 0;
const SIGNAL_GPU_DONE: u64 = 1;
const SIGNAL_MAP_OK: u64 = 2;
const SIGNAL_MAP_ERR: u64 = 3;
const SIGNAL_MASK: u64 = 0b11;
const MAX_GENERATION: u64 = u64::MAX >> 2;

#[inline]
pub(crate) const fn pack_signal(generation: u64, tag: u64) -> u64 {
    (generation << 2) | (tag & SIGNAL_MASK)
}

#[inline]
pub(crate) fn read_signal(signal: &AtomicU64, generation: u64) -> u64 {
    let raw = signal.load(Ordering::Acquire);
    if (raw >> 2) == generation {
        raw & SIGNAL_MASK
    } else {
        SIGNAL_PENDING
    }
}

#[inline]
pub(crate) fn advance_generation(generation: &mut u64) -> u64 {
    let next = generation.wrapping_add(1) & MAX_GENERATION;
    *generation = if next == 0 { 1 } else { next };
    *generation
}

/// Explicit lifecycle phase for one slot in the asynchronous GPU timestamp ring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SlotPhase {
    /// Slot is free and its `MAP_READ` staging buffer is unmapped.
    #[default]
    Idle,
    /// Begin/end timestamps (and non-Metal resolve+copy commands) are recorded into a command
    /// encoder for `frame_seq`, awaiting `queue.submit(...)`.
    Recorded { frame_seq: u64 },
    /// Metal only: render command buffer submitted; awaiting `queue.on_submitted_work_done`
    /// before encoding resolve+copy on a follow-up UI-thread encoder so Apple Silicon's final
    /// fragment sample never races `resolve_query_set`.
    AwaitingGpu { frame_seq: u64 },
    /// `map_async(Read)` was issued; awaiting the non-blocking completion callback.
    Mapping { frame_seq: u64 },
}

/// Events driving [`step_slot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotEvent {
    /// Commands for `frame_seq` were assigned to this slot.
    Encode { frame_seq: u64 },
    /// Frame encoding failed or produced no timed render pass before `queue.submit`.
    AbortEncode,
    /// `queue.submit(...)` succeeded; `defer_resolve` is `true` on Metal.
    Submitted { defer_resolve: bool },
    /// Metal only: `queue.on_submitted_work_done` signaled that the render command buffer finished.
    GpuWorkDone,
    /// Non-blocking poll observed `map_async` completed with `Ok(())`.
    MapReady,
    /// Non-blocking poll observed `map_async` completed with `Err(_)`.
    MapFailed,
    /// Reset slot state on device loss or teardown.
    Reset,
}

/// Side effect returned by [`step_slot`] for the caller to execute against `wgpu`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotEffect {
    /// Non-Metal: immediately call `staging.slice(..).map_async(wgpu::MapMode::Read, ...)`.
    RequestMap,
    /// Metal: register `queue.on_submitted_work_done(...)` to signal `GpuWorkDone`.
    AwaitGpuDone,
    /// Metal: encode+submit resolve+copy on a follow-up encoder and issue `map_async(Read)`.
    ResolveAndMap,
    /// Read `[begin, end]` ticks from `staging.slice(..).get_mapped_range()`, call
    /// `staging.unmap()`, and emit the computed `gpu_us` for `frame_seq`.
    ReadAndUnmap { frame_seq: u64 },
    /// Unmap and replace the staging buffer after a failed map or in-flight reset so no stale
    /// mapped-range bookkeeping remains.
    RecoverStaging,
}

/// Pure transition function for one asynchronous GPU timestamp slot.
#[inline]
pub fn step_slot(phase: &mut SlotPhase, event: SlotEvent) -> Option<SlotEffect> {
    match (*phase, event) {
        (SlotPhase::Idle, SlotEvent::Encode { frame_seq }) => {
            *phase = SlotPhase::Recorded { frame_seq };
            None
        }
        (SlotPhase::Recorded { .. }, SlotEvent::AbortEncode) => {
            *phase = SlotPhase::Idle;
            None
        }
        (SlotPhase::Recorded { frame_seq }, SlotEvent::Submitted { defer_resolve }) => {
            if defer_resolve {
                *phase = SlotPhase::AwaitingGpu { frame_seq };
                Some(SlotEffect::AwaitGpuDone)
            } else {
                *phase = SlotPhase::Mapping { frame_seq };
                Some(SlotEffect::RequestMap)
            }
        }
        (SlotPhase::AwaitingGpu { frame_seq }, SlotEvent::GpuWorkDone) => {
            *phase = SlotPhase::Mapping { frame_seq };
            Some(SlotEffect::ResolveAndMap)
        }
        (SlotPhase::Mapping { frame_seq }, SlotEvent::MapReady) => {
            *phase = SlotPhase::Idle;
            Some(SlotEffect::ReadAndUnmap { frame_seq })
        }
        (SlotPhase::Mapping { .. }, SlotEvent::MapFailed | SlotEvent::Reset) => {
            *phase = SlotPhase::Idle;
            Some(SlotEffect::RecoverStaging)
        }
        (
            SlotPhase::Idle | SlotPhase::Recorded { .. } | SlotPhase::AwaitingGpu { .. },
            SlotEvent::Reset,
        ) => {
            *phase = SlotPhase::Idle;
            None
        }
        _ => None,
    }
}

/// Converts a resolved `[begin, end]` hardware GPU timestamp tick pair and `period_ns`
/// (`wgpu::Queue::get_timestamp_period()`, nanoseconds per tick) into rounded microseconds.
///
/// Returns `None` when `period_ns` is non-finite or `<= 0.0`, `end < begin`, or both ticks are
/// `0` (unwritten query slots). Saturates at `u32::MAX` for extreme durations.
#[inline]
pub fn ticks_to_gpu_us(begin: u64, end: u64, period_ns: f32) -> Option<u32> {
    if !period_ns.is_finite() || period_ns <= 0.0 {
        return None;
    }
    if end < begin || (begin == 0 && end == 0) {
        return None;
    }
    let delta = end - begin;
    let us = (delta as f64) * f64::from(period_ns) / 1_000.0;
    if !us.is_finite() || us < 0.0 {
        return None;
    }
    let rounded = (us + 0.5).floor();
    if rounded >= f64::from(u32::MAX) {
        Some(u32::MAX)
    } else {
        Some(rounded as u32)
    }
}

/// One completed asynchronous GPU timestamp sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GpuTimestampSample {
    pub frame_seq: u64,
    pub gpu_us: u32,
}

/// Fixed-capacity stack collection of completed GPU timestamps returned by a non-blocking poll.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompletedTimestamps {
    items: [Option<GpuTimestampSample>; GPU_TIMER_SLOTS],
    len: usize,
}

impl CompletedTimestamps {
    #[inline]
    fn push(&mut self, sample: GpuTimestampSample) {
        if self.len < GPU_TIMER_SLOTS {
            self.items[self.len] = Some(sample);
            self.len += 1;
        }
    }

    /// Iterates over all completed samples harvested in this poll.
    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = GpuTimestampSample> + '_ {
        self.items[..self.len].iter().copied().flatten()
    }

    /// Number of completed samples harvested in this poll.
    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether zero samples completed in this poll.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

fn create_staging_buffer(device: &wgpu::Device) -> rune_staging::OwnedBuffer {
    rune_staging::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("rune-gpu-timer-read"),
        size: TIMESTAMP_PAIR_BYTES,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    }))
}

struct TimerSlot {
    phase: SlotPhase,
    generation: u64,
    signal: Arc<AtomicU64>,
    staging: rune_staging::OwnedBuffer,
}

impl TimerSlot {
    fn request_map(&mut self) {
        let generation = advance_generation(&mut self.generation);
        let signal = Arc::clone(&self.signal);
        self.staging
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |res| {
                let tag = if res.is_ok() {
                    SIGNAL_MAP_OK
                } else {
                    SIGNAL_MAP_ERR
                };
                signal.fetch_max(pack_signal(generation, tag), Ordering::AcqRel);
            });
    }

    fn recover_staging(&mut self, device: &wgpu::Device) {
        let _ = advance_generation(&mut self.generation);
        // Dropping the old staging buffer cancels any pending map/mapped-range bookkeeping
        // cleanly without calling `unmap()` on an unmapped failed-map buffer.
        self.staging = create_staging_buffer(device);
    }
}

/// Lazily allocated 4-slot asynchronous `wgpu::Features::TIMESTAMP_QUERY` ring.
pub struct GpuTimestampRing {
    queries: wgpu::QuerySet,
    resolve: rune_staging::OwnedBuffer,
    slots: [TimerSlot; GPU_TIMER_SLOTS],
    period_ns: f32,
    deferred_resolve: bool,
    defer_end_to_post_pass: bool,
    next_slot: usize,
    active_slot: Option<usize>,
}

impl GpuTimestampRing {
    /// Allocates timestamp query and staging buffers iff `device` supports
    /// [`wgpu::Features::TIMESTAMP_QUERY`] and `queue.get_timestamp_period()` is finite and
    /// positive.
    pub(crate) fn try_new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let period_ns = queue.get_timestamp_period();
        if !period_ns.is_finite() || period_ns <= 0.0 {
            return None;
        }
        let deferred_resolve = device.adapter_info().backend == wgpu::Backend::Metal;
        let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("rune-gpu-timer"),
            ty: wgpu::QueryType::Timestamp,
            count: (GPU_TIMER_SLOTS * 2) as u32,
        });
        let resolve = rune_staging::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rune-gpu-timer-resolve"),
            size: (GPU_TIMER_SLOTS as u64) * wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        }));
        let slots = std::array::from_fn(|_| TimerSlot {
            phase: SlotPhase::Idle,
            generation: 0,
            signal: Arc::new(AtomicU64::new(0)),
            staging: create_staging_buffer(device),
        });
        Some(Self {
            queries,
            resolve,
            slots,
            period_ns,
            deferred_resolve,
            defer_end_to_post_pass: false,
            next_slot: 0,
            active_slot: None,
        })
    }

    #[inline]
    fn has_in_flight_work(&self) -> bool {
        self.slots.iter().any(|slot| {
            matches!(
                slot.phase,
                SlotPhase::AwaitingGpu { .. } | SlotPhase::Mapping { .. }
            )
        })
    }

    fn encode_resolve_for_slot(&self, idx: usize, encoder: &mut wgpu::CommandEncoder) {
        let first = (idx * 2) as u32;
        let resolve_offset = (idx as u64) * wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT;
        encoder.resolve_query_set(
            &self.queries,
            first..first + 2,
            &self.resolve,
            resolve_offset,
        );
        encoder.copy_buffer_to_buffer(
            &self.resolve,
            resolve_offset,
            &self.slots[idx].staging,
            0,
            TIMESTAMP_PAIR_BYTES,
        );
    }

    /// Polls any in-flight `AwaitingGpu` / `Mapping` slots without blocking. Returns `Err(())`
    /// when the device was reported lost so the caller can drop the ring.
    pub(crate) fn poll_completed(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        device_lost: bool,
    ) -> Result<CompletedTimestamps, ()> {
        let mut out = CompletedTimestamps::default();
        if device_lost {
            return Err(());
        }
        if !self.has_in_flight_work() {
            return Ok(out);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(
            rune_gpu::health::poll(device, wgpu::PollType::Poll),
            Err(rune_gpu::health::PollFailed::Lost)
        ) {
            return Err(());
        }

        // 1. Advance Metal deferred-resolve slots whose render command buffer finished on GPU.
        for idx in 0..GPU_TIMER_SLOTS {
            if !matches!(self.slots[idx].phase, SlotPhase::AwaitingGpu { .. }) {
                continue;
            }
            if read_signal(&self.slots[idx].signal, self.slots[idx].generation) != SIGNAL_GPU_DONE {
                continue;
            }
            if step_slot(&mut self.slots[idx].phase, SlotEvent::GpuWorkDone)
                == Some(SlotEffect::ResolveAndMap)
            {
                let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("rune-gpu-timer-resolve"),
                });
                self.encode_resolve_for_slot(idx, &mut encoder);
                queue.submit([encoder.finish()]);
                self.slots[idx].request_map();
            }
        }

        // 2. Harvest any completed `Mapping` slots.
        for slot in &mut self.slots {
            if !matches!(slot.phase, SlotPhase::Mapping { .. }) {
                continue;
            }
            let event = match read_signal(&slot.signal, slot.generation) {
                SIGNAL_MAP_OK => SlotEvent::MapReady,
                SIGNAL_MAP_ERR => SlotEvent::MapFailed,
                _ => continue,
            };
            match step_slot(&mut slot.phase, event) {
                Some(SlotEffect::ReadAndUnmap { frame_seq }) => {
                    let ticks = {
                        let slice = slot.staging.slice(..);
                        slice.get_mapped_range().ok().and_then(|data| {
                            if data.len() >= 16 {
                                let begin = u64::from_le_bytes([
                                    data[0], data[1], data[2], data[3], data[4], data[5], data[6],
                                    data[7],
                                ]);
                                let end = u64::from_le_bytes([
                                    data[8], data[9], data[10], data[11], data[12], data[13],
                                    data[14], data[15],
                                ]);
                                Some((begin, end))
                            } else {
                                None
                            }
                        })
                    };
                    slot.staging.unmap();
                    if let Some((begin, end)) = ticks
                        && let Some(gpu_us) = ticks_to_gpu_us(begin, end, self.period_ns)
                    {
                        out.push(GpuTimestampSample { frame_seq, gpu_us });
                    }
                }
                Some(SlotEffect::RecoverStaging) => {
                    slot.recover_staging(device);
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// Claims an `Idle` slot for `frame_seq`. When `defer_end_to_post_pass` is `true`, UI passes
    /// write only `beginning_of_pass_write_index` and the final host post-pass (CSD corners or
    /// straight-alpha conversion) writes `end_of_pass_write_index`.
    pub(crate) fn arm_frame(&mut self, frame_seq: u64, defer_end_to_post_pass: bool) -> bool {
        self.abort_active();
        for offset in 0..GPU_TIMER_SLOTS {
            let idx = (self.next_slot + offset) % GPU_TIMER_SLOTS;
            if self.slots[idx].phase == SlotPhase::Idle {
                let _ = advance_generation(&mut self.slots[idx].generation);
                let _ = step_slot(&mut self.slots[idx].phase, SlotEvent::Encode { frame_seq });
                self.active_slot = Some(idx);
                self.defer_end_to_post_pass = defer_end_to_post_pass;
                self.next_slot = (idx + 1) % GPU_TIMER_SLOTS;
                return true;
            }
        }
        false
    }

    /// Returns render-pass timestamp writes for the currently armed `Recorded` slot's UI passes.
    #[inline]
    pub(crate) fn active_writes(&self) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let idx = self.active_slot?;
        if !matches!(self.slots[idx].phase, SlotPhase::Recorded { .. }) {
            return None;
        }
        let first = (idx * 2) as u32;
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(first),
            end_of_pass_write_index: (!self.defer_end_to_post_pass).then_some(first + 1),
        })
    }

    /// Returns end-only timestamp writes for subsequent `draw()` calls in the same frame after
    /// `begin` was already written (when `!self.defer_end_to_post_pass`), extending the closing
    /// timestamp across multi-draw compositors without overwriting `begin`.
    #[inline]
    pub(crate) fn active_continuation_end_writes(
        &self,
    ) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        if self.defer_end_to_post_pass {
            return None;
        }
        let idx = self.active_slot?;
        if !matches!(self.slots[idx].phase, SlotPhase::Recorded { .. }) {
            return None;
        }
        let first = (idx * 2) as u32;
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: None,
            end_of_pass_write_index: Some(first + 1),
        })
    }

    /// Returns end-of-pass timestamp writes for the final host post-pass (CSD corners or
    /// straight-alpha conversion) when `defer_end_to_post_pass` was requested for this frame.
    #[inline]
    pub(crate) fn active_post_pass_end_writes(
        &self,
    ) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        if !self.defer_end_to_post_pass {
            return None;
        }
        let idx = self.active_slot?;
        if !matches!(self.slots[idx].phase, SlotPhase::Recorded { .. }) {
            return None;
        }
        let first = (idx * 2) as u32;
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: None,
            end_of_pass_write_index: Some(first + 1),
        })
    }

    /// On non-Metal backends, encodes `resolve_query_set` + `copy_buffer_to_buffer` into the
    /// frame's command encoder. On Metal, this is a no-op because resolve+copy is deferred until
    /// `queue.on_submitted_work_done` fires.
    pub(crate) fn resolve_active(&self, encoder: &mut wgpu::CommandEncoder) {
        if self.deferred_resolve {
            return;
        }
        let Some(idx) = self.active_slot else { return };
        if !matches!(self.slots[idx].phase, SlotPhase::Recorded { .. }) {
            return;
        }
        self.encode_resolve_for_slot(idx, encoder);
    }

    /// Transitions the active `Recorded` slot after `queue.submit(...)`: issues `map_async(Read)`
    /// immediately on non-Metal, or arms `queue.on_submitted_work_done` on Metal.
    pub(crate) fn on_submitted(&mut self, queue: &wgpu::Queue) {
        self.defer_end_to_post_pass = false;
        let Some(idx) = self.active_slot.take() else {
            return;
        };
        let defer_resolve = self.deferred_resolve;
        let slot = &mut self.slots[idx];
        match step_slot(&mut slot.phase, SlotEvent::Submitted { defer_resolve }) {
            Some(SlotEffect::RequestMap) => slot.request_map(),
            Some(SlotEffect::AwaitGpuDone) => {
                let generation = advance_generation(&mut slot.generation);
                let signal = Arc::clone(&slot.signal);
                queue.on_submitted_work_done(move || {
                    signal.fetch_max(pack_signal(generation, SIGNAL_GPU_DONE), Ordering::AcqRel);
                });
            }
            _ => {}
        }
    }

    /// Aborts any unsubmitted `Recorded` slot back to `Idle`.
    pub(crate) fn abort_active(&mut self) {
        self.defer_end_to_post_pass = false;
        if let Some(idx) = self.active_slot.take() {
            let _ = step_slot(&mut self.slots[idx].phase, SlotEvent::AbortEncode);
        }
    }
}

/// Per-frame GPU draw-call and render-pass counters harvested after encoding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FrameDrawStats {
    pub draw_calls: u16,
    pub render_passes: u8,
}

/// Interior-mutable per-frame draw-call, render-pass, and timestamp-written latch owned by
/// [`Renderer`].
pub struct FrameDrawCounters {
    draw_calls: AtomicU32,
    render_passes: AtomicU32,
    timestamps_written: AtomicBool,
}

impl FrameDrawCounters {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            draw_calls: AtomicU32::new(0),
            render_passes: AtomicU32::new(0),
            timestamps_written: AtomicBool::new(false),
        }
    }

    #[inline]
    pub(crate) fn reset(&self) {
        self.draw_calls.store(0, Ordering::Relaxed);
        self.render_passes.store(0, Ordering::Relaxed);
        self.timestamps_written.store(false, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn add_draws(&self, count: u32) {
        if count > 0 {
            self.draw_calls.fetch_add(count, Ordering::Relaxed);
        }
    }

    #[inline]
    pub(crate) fn add_pass(&self) {
        self.render_passes.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn add_passes(&self, count: u32) {
        if count > 0 {
            self.render_passes.fetch_add(count, Ordering::Relaxed);
        }
    }

    #[inline]
    pub(crate) fn mark_timestamps_written(&self) {
        self.timestamps_written.store(true, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn timestamps_written(&self) -> bool {
        self.timestamps_written.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn clear_timestamps_written(&self) {
        self.timestamps_written.store(false, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn take_timestamps_written(&self) -> bool {
        self.timestamps_written.swap(false, Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn take(&self) -> FrameDrawStats {
        let draws = self.draw_calls.swap(0, Ordering::Relaxed);
        let passes = self.render_passes.swap(0, Ordering::Relaxed);
        FrameDrawStats {
            draw_calls: draws.min(u32::from(u16::MAX)) as u16,
            render_passes: passes.min(u32::from(u8::MAX)) as u8,
        }
    }
}

impl Renderer {
    /// Non-blockingly polls any in-flight GPU timestamp slots and returns completed samples.
    /// Zero-cost no-op when the timestamp ring has not been allocated; drops the ring if the
    /// device is lost.
    #[inline]
    pub fn poll_gpu_timer(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        device_lost: bool,
    ) -> CompletedTimestamps {
        let Some(ring) = self.gpu_timer.as_deref_mut() else {
            return CompletedTimestamps::default();
        };
        match ring.poll_completed(device, queue, device_lost) {
            Ok(completed) => completed,
            Err(()) => {
                self.release_gpu_timer();
                CompletedTimestamps::default()
            }
        }
    }

    /// Whether a GPU timestamp ring is currently allocated on this renderer.
    #[inline]
    pub fn has_gpu_timer(&self) -> bool {
        self.gpu_timer.is_some()
    }

    /// Lazily allocates the timestamp ring (when `TIMESTAMP_QUERY` is supported) and arms an idle
    /// slot for `frame_seq`. When `defer_end_to_post_pass` is `true`, UI passes emit only the
    /// begin timestamp so the final host post-pass (CSD corners or straight alpha) records the
    /// closing timestamp via [`Self::active_gpu_post_pass_end_writes`].
    pub fn begin_gpu_timer(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame_seq: u64,
        defer_end_to_post_pass: bool,
    ) -> bool {
        if self.gpu_timer.is_none() {
            self.gpu_timer = GpuTimestampRing::try_new(device, queue).map(Box::new);
        }
        self.frame_draw_counters.clear_timestamps_written();
        self.gpu_timer
            .as_deref_mut()
            .is_some_and(|ring| ring.arm_frame(frame_seq, defer_end_to_post_pass))
    }

    /// Returns render-pass timestamp writes for the armed slot: full `(begin, end?)` on the first
    /// draw of the frame, or end-only continuation writes on subsequent same-frame `draw()` calls
    /// when `!defer_end_to_post_pass` so multi-draw compositors extend the measured interval.
    #[inline]
    pub(crate) fn claim_active_gpu_timestamp_writes(
        &self,
    ) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        if self.frame_draw_counters.timestamps_written() {
            return self
                .gpu_timer
                .as_deref()
                .and_then(GpuTimestampRing::active_continuation_end_writes);
        }
        self.gpu_timer
            .as_deref()
            .and_then(GpuTimestampRing::active_writes)
    }

    /// Returns end-of-pass timestamp writes for the final host post-pass (CSD corners or straight
    /// alpha), strictly when `begin` was already written by an earlier UI pass in this frame.
    #[inline]
    pub fn active_gpu_post_pass_end_writes(&self) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        if !self.frame_draw_counters.timestamps_written() {
            return None;
        }
        self.gpu_timer
            .as_deref()
            .and_then(GpuTimestampRing::active_post_pass_end_writes)
    }

    /// Resolves and copies the active timestamp slot into its staging buffer if the ring's own
    /// query indices were written during this frame; otherwise aborts the armed slot back to `Idle`.
    pub fn resolve_gpu_timer(&mut self, encoder: &mut wgpu::CommandEncoder) {
        if self.frame_draw_counters.take_timestamps_written() {
            if let Some(ring) = self.gpu_timer.as_deref() {
                ring.resolve_active(encoder);
            }
        } else if let Some(ring) = self.gpu_timer.as_deref_mut() {
            ring.abort_active();
        }
    }

    /// Transitions the active timestamp slot after `queue.submit(...)` (issues non-blocking
    /// `map_async(Read)` on non-Metal or arms `on_submitted_work_done` deferred resolve on Metal).
    #[inline]
    pub fn finish_gpu_timer_submit(&mut self, queue: &wgpu::Queue) {
        if let Some(ring) = self.gpu_timer.as_deref_mut() {
            ring.on_submitted(queue);
        }
    }

    /// Aborts any unsubmitted timestamp slot back to `Idle` (e.g. device lost before submit).
    #[inline]
    pub fn abort_gpu_timer(&mut self) {
        self.frame_draw_counters.clear_timestamps_written();
        if let Some(ring) = self.gpu_timer.as_deref_mut() {
            ring.abort_active();
        }
    }

    /// Drops the lazily allocated GPU timestamp ring so zero query sets or staging buffers stay
    /// resident while perf recording is inactive or the window rests.
    #[inline]
    pub fn release_gpu_timer(&mut self) {
        self.frame_draw_counters.clear_timestamps_written();
        self.gpu_timer = None;
    }

    /// Resets per-frame GPU draw-call and render-pass counters before encoding a frame.
    #[inline]
    pub fn reset_frame_draw_stats(&self) {
        self.frame_draw_counters.reset();
    }

    /// Records auxiliary host-encoded render passes and draw calls (e.g. CSD corners or alpha
    /// straight-conversion pass) alongside this frame's renderer counters.
    #[inline]
    pub fn note_extra_draw_pass(&self, passes: u32, draws: u32) {
        self.frame_draw_counters.add_passes(passes);
        self.frame_draw_counters.add_draws(draws);
    }

    /// Returns and resets accumulated per-frame draw-call and render-pass counts.
    #[inline]
    pub fn take_frame_draw_stats(&self) -> FrameDrawStats {
        self.frame_draw_counters.take()
    }
}
