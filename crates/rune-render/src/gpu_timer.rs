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
    if !period_ns.is_finite() || period_ns <= 0.0 || end < begin || (begin == 0 && end == 0) {
        return None;
    }
    let us = ((end - begin) as f64) * f64::from(period_ns) / 1_000.0;
    if !us.is_finite() || us < 0.0 {
        return None;
    }
    let rounded = (us + 0.5).floor();
    Some(if rounded >= f64::from(u32::MAX) {
        u32::MAX
    } else {
        rounded as u32
    })
}

/// One completed asynchronous GPU timestamp sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GpuTimestampSample {
    pub frame_seq: u64,
    pub gpu_us: u32,
}

/// How [`Renderer::poll_gpu_timer_with_mode`] advances in-flight GPU timestamp callbacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerPollMode {
    /// Harvest slots whose atomic completion callbacks have already fired (e.g. driven by an
    /// earlier `Queue::submit` `device.maintain(Poll)`) without calling `device.poll(Poll)`.
    HarvestSignalsOnly,
    /// Invoke non-blocking `device.poll(Poll)` before harvesting atomic completion signals.
    PollDevice,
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
                let tag = res.map_or(SIGNAL_MAP_ERR, |()| SIGNAL_MAP_OK);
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
        let resolve =
            rune_staging::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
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

    /// Whether at least one slot in the ring is currently [`SlotPhase::Idle`].
    #[inline]
    pub(crate) fn has_idle_slot(&self) -> bool {
        self.slots.iter().any(|slot| slot.phase == SlotPhase::Idle)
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

    /// Advances in-flight `AwaitingGpu` / `Mapping` slots without blocking, calling
    /// `device.poll(Poll)` only for `TimerPollMode::PollDevice`. Returns `Err(())` on device loss.
    pub(crate) fn poll_completed(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        device_lost: bool,
        mode: TimerPollMode,
    ) -> Result<CompletedTimestamps, ()> {
        self.poll_completed_with(
            device,
            queue,
            device_lost,
            mode,
            &mut poll_device_nonblocking,
        )
    }

    fn poll_completed_with(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        device_lost: bool,
        mode: TimerPollMode,
        poll_device: &mut dyn FnMut(&wgpu::Device) -> bool,
    ) -> Result<CompletedTimestamps, ()> {
        let mut out = CompletedTimestamps::default();
        if device_lost {
            return Err(());
        }
        if !self.has_in_flight_work() {
            return Ok(out);
        }
        if mode == TimerPollMode::PollDevice && !poll_device(device) {
            return Err(());
        }

        // 1. Advance Metal deferred-resolve slots whose render command buffer finished on GPU.
        for idx in 0..GPU_TIMER_SLOTS {
            if matches!(self.slots[idx].phase, SlotPhase::AwaitingGpu { .. })
                && read_signal(&self.slots[idx].signal, self.slots[idx].generation)
                    == SIGNAL_GPU_DONE
                && step_slot(&mut self.slots[idx].phase, SlotEvent::GpuWorkDone)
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
                    let ticks = read_mapped_ticks(&slot.staging);
                    slot.staging.unmap();
                    if let Some((begin, end)) = ticks
                        && let Some(gpu_us) = ticks_to_gpu_us(begin, end, self.period_ns)
                    {
                        out.push(GpuTimestampSample { frame_seq, gpu_us });
                    }
                }
                Some(SlotEffect::RecoverStaging) => slot.recover_staging(device),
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

    #[inline]
    fn active_recorded_first(&self) -> Option<u32> {
        let idx = self.active_slot?;
        matches!(self.slots[idx].phase, SlotPhase::Recorded { .. }).then_some((idx * 2) as u32)
    }

    #[inline]
    fn end_only_writes(&self, first: u32) -> wgpu::RenderPassTimestampWrites<'_> {
        wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: None,
            end_of_pass_write_index: Some(first + 1),
        }
    }

    /// Returns render-pass timestamp writes for the currently armed `Recorded` slot's UI passes.
    #[inline]
    pub(crate) fn active_writes(&self) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let first = self.active_recorded_first()?;
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(first),
            end_of_pass_write_index: (!self.defer_end_to_post_pass).then_some(first + 1),
        })
    }

    /// Returns end-only timestamp writes for subsequent `draw()` calls in the same frame after
    /// `begin` was already written (when `!self.defer_end_to_post_pass`).
    #[inline]
    pub(crate) fn active_continuation_end_writes(
        &self,
    ) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        if self.defer_end_to_post_pass {
            return None;
        }
        self.active_recorded_first()
            .map(|f| self.end_only_writes(f))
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
        self.active_recorded_first()
            .map(|f| self.end_only_writes(f))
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

fn read_mapped_ticks(staging: &rune_staging::OwnedBuffer) -> Option<(u64, u64)> {
    let d = staging.slice(..).get_mapped_range().ok()?;
    Some((
        u64::from_le_bytes(d.get(0..8)?.try_into().ok()?),
        u64::from_le_bytes(d.get(8..16)?.try_into().ok()?),
    ))
}

fn poll_device_nonblocking(device: &wgpu::Device) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        !matches!(
            rune_gpu::health::poll(device, wgpu::PollType::Poll),
            Err(rune_gpu::health::PollFailed::Lost)
        )
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = device;
        true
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
    /// Non-blockingly polls in-flight GPU timestamp slots (`TimerPollMode::PollDevice`).
    #[inline]
    pub fn poll_gpu_timer(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        device_lost: bool,
    ) -> CompletedTimestamps {
        self.poll_gpu_timer_with_mode(device, queue, device_lost, TimerPollMode::PollDevice)
    }

    /// Advances in-flight GPU timestamp slots according to `mode`, dropping the ring on loss.
    #[inline]
    pub fn poll_gpu_timer_with_mode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        device_lost: bool,
        mode: TimerPollMode,
    ) -> CompletedTimestamps {
        let Some(ring) = self.gpu_timer.as_deref_mut() else {
            return CompletedTimestamps::default();
        };
        match ring.poll_completed(device, queue, device_lost, mode) {
            Ok(completed) => completed,
            Err(()) => {
                self.release_gpu_timer();
                CompletedTimestamps::default()
            }
        }
    }

    /// Whether the timestamp ring has an `Idle` slot (also `true` when unallocated).
    #[inline]
    pub fn gpu_timer_has_idle_slot(&self) -> bool {
        self.gpu_timer
            .as_deref()
            .is_none_or(GpuTimestampRing::has_idle_slot)
    }

    /// Whether a GPU timestamp ring is currently allocated on this renderer.
    #[inline]
    pub fn has_gpu_timer(&self) -> bool {
        self.gpu_timer.is_some()
    }

    /// Lazily allocates the timestamp ring and arms an idle slot for `frame_seq`.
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

    /// Returns render-pass timestamp writes for the armed slot (full on first draw, end-only after).
    #[inline]
    pub(crate) fn claim_active_gpu_timestamp_writes(
        &self,
    ) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let ring = self.gpu_timer.as_deref()?;
        if self.frame_draw_counters.timestamps_written() {
            ring.active_continuation_end_writes()
        } else {
            ring.active_writes()
        }
    }

    /// Returns end-of-pass timestamp writes for the final host post-pass when `begin` was written.
    #[inline]
    pub fn active_gpu_post_pass_end_writes(&self) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        self.frame_draw_counters
            .timestamps_written()
            .then(|| self.gpu_timer.as_deref()?.active_post_pass_end_writes())
            .flatten()
    }

    /// Resolves and copies the active timestamp slot if written this frame; otherwise aborts it.
    pub fn resolve_gpu_timer(&mut self, encoder: &mut wgpu::CommandEncoder) {
        if self.frame_draw_counters.take_timestamps_written() {
            if let Some(ring) = self.gpu_timer.as_deref() {
                ring.resolve_active(encoder);
            }
        } else if let Some(ring) = self.gpu_timer.as_deref_mut() {
            ring.abort_active();
        }
    }

    /// Transitions the active timestamp slot after `queue.submit(...)`.
    #[inline]
    pub fn finish_gpu_timer_submit(&mut self, queue: &wgpu::Queue) {
        if let Some(ring) = self.gpu_timer.as_deref_mut() {
            ring.on_submitted(queue);
        }
    }

    /// Aborts any unsubmitted timestamp slot back to `Idle`.
    #[inline]
    pub fn abort_gpu_timer(&mut self) {
        self.frame_draw_counters.clear_timestamps_written();
        if let Some(ring) = self.gpu_timer.as_deref_mut() {
            ring.abort_active();
        }
    }

    /// Drops the lazily allocated GPU timestamp ring so zero query/staging resources stay resident.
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

    /// Records auxiliary host-encoded render passes and draw calls alongside renderer counters.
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

#[cfg(test)]
mod poll_mode_tests {
    #[cfg(not(target_arch = "wasm32"))]
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    fn test_timestamp_device_and_queue() -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        if let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            && adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY)
            && let Ok(pair) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                required_features: wgpu::Features::TIMESTAMP_QUERY,
                ..Default::default()
            }))
        {
            return Some(pair);
        }
        #[cfg(feature = "test-gpu-noop")]
        {
            let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
            descriptor.backends = wgpu::Backends::NOOP;
            descriptor.backend_options.noop.enable = true;
            let instance = wgpu::Instance::new(descriptor);
            let adapter = pollster::block_on(
                instance.request_adapter(&wgpu::RequestAdapterOptions::default()),
            )
            .ok()?;
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                required_features: wgpu::Features::TIMESTAMP_QUERY,
                ..Default::default()
            }))
            .ok()
        }
        #[cfg(not(feature = "test-gpu-noop"))]
        {
            None
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn harvest_signals_only_harvests_mapping_and_advances_metal_without_polling() {
        let Some((device, queue)) = test_timestamp_device_and_queue() else {
            return;
        };
        let mut ring = GpuTimestampRing::try_new(&device, &queue).expect("timestamp ring");
        ring.period_ns = 1_000.0;
        ring.deferred_resolve = false;

        // 1. Pre-populate slot 0 staging with [begin=10, end=260] ticks (250 us at 1000 ns/tick)
        //    and complete its async map once so SIGNAL_MAP_OK is already landed.
        let mut bytes = [0u8; 16];
        bytes[0..8].copy_from_slice(&10u64.to_le_bytes());
        bytes[8..16].copy_from_slice(&260u64.to_le_bytes());
        queue.write_buffer(&ring.slots[0].staging, 0, &bytes);
        assert!(ring.arm_frame(42, false));
        queue.submit([]);
        ring.on_submitted(&queue);
        assert_eq!(ring.slots[0].phase, SlotPhase::Mapping { frame_seq: 42 });
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("poll staging map");
        assert_eq!(
            read_signal(&ring.slots[0].signal, ring.slots[0].generation),
            SIGNAL_MAP_OK
        );

        let mut poll_calls = 0usize;
        let completed = ring
            .poll_completed_with(
                &device,
                &queue,
                false,
                TimerPollMode::HarvestSignalsOnly,
                &mut |_| {
                    poll_calls += 1;
                    true
                },
            )
            .expect("harvest mapping");
        assert_eq!(
            poll_calls, 0,
            "HarvestSignalsOnly must never invoke device.poll"
        );
        assert_eq!(ring.slots[0].phase, SlotPhase::Idle);
        assert_eq!(completed.len(), 1);
        assert_eq!(
            completed.iter().next(),
            Some(GpuTimestampSample {
                frame_seq: 42,
                gpu_us: 250,
            })
        );

        // 2. Pre-signaled Metal AwaitingGpu slot advances to Mapping (Step 1 ResolveAndMap)
        //    under HarvestSignalsOnly without invoking device.poll.
        ring.deferred_resolve = true;
        assert!(ring.arm_frame(99, false));
        ring.on_submitted(&queue);
        assert_eq!(
            ring.slots[1].phase,
            SlotPhase::AwaitingGpu { frame_seq: 99 }
        );
        let generation = ring.slots[1].generation;
        ring.slots[1]
            .signal
            .fetch_max(pack_signal(generation, SIGNAL_GPU_DONE), Ordering::AcqRel);

        let metal_step = ring
            .poll_completed_with(
                &device,
                &queue,
                false,
                TimerPollMode::HarvestSignalsOnly,
                &mut |_| {
                    poll_calls += 1;
                    true
                },
            )
            .expect("advance metal deferred resolve");
        assert_eq!(
            poll_calls, 0,
            "HarvestSignalsOnly must advance pre-signaled AwaitingGpu without device.poll"
        );
        assert!(metal_step.is_empty());
        assert_eq!(ring.slots[1].phase, SlotPhase::Mapping { frame_seq: 99 });

        // 3. PollDevice invokes device.poll once when work is in flight and propagates loss.
        let _polled = ring
            .poll_completed_with(
                &device,
                &queue,
                false,
                TimerPollMode::PollDevice,
                &mut |_| {
                    poll_calls += 1;
                    true
                },
            )
            .expect("poll device ok");
        assert_eq!(poll_calls, 1);

        assert!(ring.arm_frame(100, false));
        ring.on_submitted(&queue);
        let lost = ring.poll_completed_with(
            &device,
            &queue,
            false,
            TimerPollMode::PollDevice,
            &mut |_| false,
        );
        assert!(lost.is_err());

        // Drain any pending map callback cleanly before dropping the ring.
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("drain pending map");
        assert!(
            ring.poll_completed(&device, &queue, false, TimerPollMode::HarvestSignalsOnly)
                .is_ok()
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn has_idle_slot_tracks_ring_occupancy_through_saturation() {
        let Some((device, queue)) = test_timestamp_device_and_queue() else {
            return;
        };
        let mut ring = GpuTimestampRing::try_new(&device, &queue).expect("timestamp ring");
        ring.deferred_resolve = true;
        assert!(ring.has_idle_slot());

        for idx in 0..GPU_TIMER_SLOTS {
            assert!(ring.has_idle_slot());
            assert!(ring.arm_frame(10 + idx as u64, false));
            ring.on_submitted(&queue);
        }
        assert!(
            !ring.has_idle_slot(),
            "all 4 slots occupied must report has_idle_slot() == false"
        );
        assert!(
            !ring.arm_frame(999, false),
            "saturated ring must reject new frame arm"
        );

        assert_eq!(step_slot(&mut ring.slots[0].phase, SlotEvent::Reset), None);
        assert!(
            ring.has_idle_slot(),
            "freeing one slot must restore has_idle_slot() == true"
        );
        assert!(ring.arm_frame(1000, false));
    }
}
