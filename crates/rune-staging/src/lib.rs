//! Per-frame GPU uploads through reused staging memory.
//!
//! On native backends every `Queue::write_buffer` and `Queue::write_texture` allocates a fresh
//! staging buffer and frees it once the GPU has copied out of it. `Staging` writes into mapped
//! chunks instead and records the copies itself: into an encoder at `flush`, or in a submission
//! of its own at `submit`. A chunk comes back for reuse once the GPU is done with it, so a steady
//! animating frame allocates no buffers.
//!
//! Writes land in the order they were made, at the next `flush` or `submit`. A write must be
//! flushed into an encoder ahead of the commands that read it, or submitted before them.
//! On the web, whose `writeBuffer` already stages, writes go straight to the queue. A backend
//! whose buffers or textures the CPU can write in place registers a `Direct` / `DirectTexture`
//! writer, and writes it takes skip the staging.

mod batch;
mod buffer;
#[cfg(test)]
mod coalesce_tests;
mod direct;
pub mod health {
    pub use rune_gpu::health::{PollFailed, poll, removed};
}
mod oversized;
mod owned;
mod ring;
#[cfg(test)]
mod tests;
mod trim;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub use batch::StagingWriteGuard;
pub use buffer::GrowBuffer;
pub use buffer::Readback;
pub use buffer::padded_row_bytes;
pub use buffer::unpad_rows;
pub use direct::{
    Direct, DirectCopyTextureRows, DirectTexture, DirectTextureRect, set_direct,
    set_direct_copy_texture_rows, set_direct_texture, set_direct_texture_rect,
};
pub use owned::{
    OwnedBuffer, OwnedTexture, encoder_key, flush_retired_for_encoder, retire_buffer,
    retire_texture, track_encoder,
};
pub use trim::StagingResidency;

/// The size of a new chunk; a larger write up to `KEEP_CHUNK_MAX` gets its next power of two.
const CHUNK: u64 = 128 * 1024;
/// Returned normal chunks kept for reuse during active frames, by count and in bytes.
const KEEP_CHUNKS: usize = 8;
const KEEP_BYTES: u64 = 2 << 20;
const KEEP_CHUNK_MAX: u64 = KEEP_BYTES;
/// Warm normal chunk floor kept across `trim_oversized` calls (1 chunk, 128 KiB, smallest first):
/// the first frame after trim reuses mapped memory with zero allocations while > 128 KiB burst
/// chunks are released back to the OS/driver (active small frames retain up to `ACTIVE_SMALL_KEEP_BYTES`).
const IDLE_KEEP_CHUNKS: usize = 1;
const IDLE_KEEP_BYTES: u64 = CHUNK;
const _: () = assert!(IDLE_KEEP_BYTES <= KEEP_CHUNK_MAX);
/// Staged bytes past which a write first submits what is pending, so a caller that never
/// flushes can't grow the chunks without bound.
const MAX_PENDING: u64 = 16 << 20;
/// Staged texture row stride alignment (`bytes_per_row` is a multiple of this, 256 bytes).
const ROW_ALIGN: u64 = rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT as u64;
/// Buffer offset alignment for staged texture copies (`D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`),
/// avoiding temporary `GpuOnly` intermediate copies (`buf_tex_intermediate`) on D3D12 GPUs
/// without `UnrestrictedBufferTextureCopyPitchSupported`.
const TEX_OFFSET_ALIGN: u64 = 512;

/// Returned-chunk queue closed on `StagingShared::drop` (`None`), serialized with burst/oversized
/// generation bumps so completion callbacks re-checking `KeepGen::is_live` under this lock can
/// never enqueue a stale chunk after a concurrent trim invalidates and drains the queue.
///
/// Kept in its own `Arc` (separate from `StagingAtomics`) so `StagingAtomics` stays `Send + Sync`
/// on `wasm32` (where `rune_gpu::Buffer` is `!Send` and `on_submitted_work_done` still requires `Send`),
/// while `map_buffer_on_submit` callbacks never retain `Inner` or its `rune_gpu::Device`.
pub(crate) struct ReturnedQueue {
    chunks: Mutex<Option<Vec<Chunk>>>,
}

impl Default for ReturnedQueue {
    fn default() -> Self {
        Self { chunks: Mutex::new(Some(Vec::new())) }
    }
}

/// Cacheline-isolated fast-path flags, monotonic eviction generations, and residency counters.
///
/// Kept in a separate `Arc` from `StagingShared` so in-flight `wgpu` completion callbacks never
/// retain `Inner` (or its `rune_gpu::Device`) after all `Staging` handles drop and `LostGuard` stays
/// `Send` on `wasm32`.
#[repr(align(64))]
#[derive(Default)]
pub(crate) struct StagingAtomics {
    lost: AtomicU64,
    busy: AtomicBool,
    oversized_active: AtomicBool,
    oversized_in_flight: AtomicUsize,
    normal_active_gen: AtomicU64,
    normal_burst_gen: AtomicU64,
    oversized_gen: AtomicU64,
    counters: InFlightCounters,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<StagingAtomics>();
};

struct StagingShared {
    atomics: Arc<StagingAtomics>,
    returned: Arc<ReturnedQueue>,
    #[cfg(target_arch = "wasm32")]
    wasm_queue: rune_gpu::Queue,
    inner: Mutex<Inner>,
}

impl Drop for StagingShared {
    fn drop(&mut self) {
        let dropped = self.returned.close(&self.atomics);
        drop(dropped);
    }
}

/// A shared handle to one set of staging chunks and the writes pending in them: the chunks,
/// the count of lost ones, whether any are pending or mapped (so `flush` and `submit` with
/// nothing to do never lock), whether the oversized pool is active, and how many recyclable
/// oversized chunks are in flight on the GPU.
#[derive(Clone)]
pub struct Staging { shared: Arc<StagingShared> }

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Staging>() == 8);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<Staging>() == 4);

#[derive(Default)]
struct InFlightCounters {
    in_flight_bytes: AtomicU64,
    in_flight_chunks: AtomicUsize,
    returned_bytes: AtomicU64,
    returned_chunks: AtomicUsize,
}

/// Counters, for tests and benchmarks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Stats {
    /// Chunks created, each one buffer allocation.
    pub chunks: u64,
    /// Writes staged.
    pub writes: u64,
    /// Bytes staged, row padding included.
    pub bytes: u64,
    /// Pending writes recorded into a caller's encoder.
    pub flushes: u64,
    /// Pending writes submitted on their own.
    pub submits: u64,
    /// Writes made in place by the `Direct` writer, counted in `writes` and `bytes` too.
    pub direct: u64,
}

impl Stats {
    fn record_direct(&mut self, bytes: u64) {
        self.direct += 1;
        self.writes += 1;
        self.bytes += bytes;
    }
}

pub(crate) struct Chunk {
    pub(crate) buffer: rune_gpu::Buffer,
    used: u64,
    /// The whole chunk's mapping, made at its first write and dropped before it unmaps, so a
    /// write costs wgpu no mapped-range bookkeeping of its own.
    view: Option<rune_gpu::BufferViewMut>,
    /// False for one-shot oversized chunks, which unmap and drop on encode without remapping.
    pub(crate) recyclable: bool,
}

#[cfg(test)]
impl Chunk {
    pub(crate) fn dummy(device: &rune_gpu::Device, size: u64) -> Self {
        let buffer = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("rune staging test chunk"),
            size,
            usage: rune_gpu::BufferUsages::MAP_WRITE | rune_gpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        Self { buffer, used: 0, view: None, recyclable: true }
    }
}

enum Dst {
    Buffer(rune_gpu::Buffer, u64),
    /// `width × height` texture rectangle at `(x, y)`, `bytes_per_row` apart in the chunk.
    Rect { texture: rune_gpu::Texture, x: u32, y: u32, width: u32, height: u32, bytes_per_row: u32 },
}

enum Pending {
    Write { src: rune_gpu::Buffer, offset: u64, size: u64, dst: Dst },
    /// GPU-to-GPU copy of `width × height` texels at origin `(0, 0)` from `src` to `dst`.
    CopyTexture { src: rune_gpu::Texture, dst: rune_gpu::Texture, width: u32, height: u32 },
}

struct Inner {
    device: rune_gpu::Device,
    queue: rune_gpu::Queue,
    /// Mapped chunks holding pending writes.
    active: Vec<Chunk>,
    free: Vec<Chunk>,
    normal: ring::State,
    oversized_free: VecDeque<Chunk>,
    oversized: oversized::State,
    pending: Vec<Pending>,
    pending_bytes: u64,
    /// Actual staged write bytes in `active` (excluding alignment padding) since the last `encode()`.
    staged_bytes: u64,
    stats: Stats,
}

#[derive(Clone, Copy)]
pub(crate) enum KeepGen { NormalActive(u64), NormalBurst(u64), Oversized(u64) }

impl KeepGen {
    fn is_live(self, atomics: &StagingAtomics) -> bool {
        match self {
            Self::NormalActive(g) => atomics.normal_active_gen.load(Ordering::Acquire) == g,
            Self::NormalBurst(g) => atomics.normal_burst_gen.load(Ordering::Acquire) == g,
            Self::Oversized(g) => atomics.oversized_gen.load(Ordering::Acquire) == g,
        }
    }
}

/// Hands a chunk back when the GPU has finished copying out of it. Dropped without that (its
/// encoder was dropped unsubmitted, or the device was lost), it counts a lost chunk.
struct Return {
    chunk: Option<Chunk>,
    atomics: Arc<StagingAtomics>,
    returned: Arc<ReturnedQueue>,
    track_oversized_in_flight: bool,
    keep: Option<KeepGen>,
    in_flight_size: u64,
}

impl Return {
    fn finish_in_flight(&mut self) -> u64 {
        let size = std::mem::take(&mut self.in_flight_size);
        if size > 0 {
            self.atomics.counters.in_flight_bytes.fetch_sub(size, Ordering::Relaxed);
            self.atomics.counters.in_flight_chunks.fetch_sub(1, Ordering::Relaxed);
        }
        size
    }
}

impl Drop for Return {
    fn drop(&mut self) {
        self.finish_in_flight();
        if self.track_oversized_in_flight {
            self.atomics.oversized_in_flight.fetch_sub(1, Ordering::AcqRel);
        }
        if self.chunk.is_some() { self.atomics.lost.fetch_add(1, Ordering::Relaxed); }
    }
}

/// Zero-buffer lost-chunk guard attached to `encoder.on_submitted_work_done` for one-shot
/// oversized chunks, preserving `Staging::lost()` without retaining or remapping the buffer.
struct LostGuard { ran: bool, atomics: Arc<StagingAtomics>, in_flight_size: u64 }

impl LostGuard {
    fn complete(&mut self) { self.ran = true; }
}

impl Drop for LostGuard {
    fn drop(&mut self) {
        if self.in_flight_size > 0 {
            self.atomics.counters.in_flight_bytes.fetch_sub(self.in_flight_size, Ordering::Relaxed);
            self.atomics.counters.in_flight_chunks.fetch_sub(1, Ordering::Relaxed);
        }
        if !self.ran { self.atomics.lost.fetch_add(1, Ordering::Relaxed); }
    }
}

impl Staging {
    pub fn new(device: &rune_gpu::Device, queue: &rune_gpu::Queue) -> Staging {
        Staging {
            shared: Arc::new(StagingShared {
                atomics: Arc::default(),
                returned: Arc::default(),
                #[cfg(target_arch = "wasm32")]
                wasm_queue: queue.clone(),
                inner: Mutex::new(Inner {
                    device: device.clone(), queue: queue.clone(), active: Vec::new(), free: Vec::new(),
                    normal: ring::State::Burst, oversized_free: VecDeque::new(),
                    oversized: oversized::State::Cold,
                    pending: Vec::new(), pending_bytes: 0, staged_bytes: 0, stats: Stats::default(),
                }),
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.shared.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `f` under `self.lock()` and drops any retired `rune_gpu::Buffer` chunks after unlocking.
    fn with_locked<R>(
        &self,
        f: impl FnOnce(&mut Inner, &Arc<StagingAtomics>, &Arc<ReturnedQueue>, &mut Vec<Chunk>) -> R,
    ) -> R {
        let mut retired = Vec::new();
        let out = { f(&mut self.lock(), &self.shared.atomics, &self.shared.returned, &mut retired) };
        drop(retired);
        out
    }

    #[inline]
    fn write_buffer_wasm(&self, buffer: &rune_gpu::Buffer, offset: u64, data: &[u8]) {
        #[cfg(target_arch = "wasm32")]
        self.shared.wasm_queue.write_buffer(buffer, offset, data);
        #[cfg(not(target_arch = "wasm32"))]
        let _ = (buffer, offset, data);
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn write_texture_wasm(&self, texture: &rune_gpu::Texture, x: u32, y: u32, width: u32, height: u32, row: u32, data: &[u8]) {
        #[cfg(target_arch = "wasm32")]
        self.shared.wasm_queue.write_texture(
            rune_gpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: rune_gpu::Origin3d { x, y, z: 0 }, aspect: rune_gpu::TextureAspect::All },
            data,
            rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None },
            rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        #[cfg(not(target_arch = "wasm32"))]
        let _ = (texture, x, y, width, height, row, data);
    }

    /// Stages a write of `data` to `buffer` at `offset`. Both are multiples of 4.
    pub fn write_buffer(&self, buffer: &rune_gpu::Buffer, offset: u64, data: &[u8]) {
        if data.is_empty() { return; }
        if let Some(direct) = rune_gpu::direct::try_direct() && direct(buffer, offset, data) {
            return self.lock().stats.record_direct(data.len() as u64);
        }
        if cfg!(target_arch = "wasm32") {
            return self.write_buffer_wasm(buffer, offset, data);
        }
        self.with_locked(|s, atomics, returned, retired| {
            s.stage_buffer_write(buffer, offset, data, atomics, returned, retired);
        });
    }

    /// Stages a write of full-width rows of `texture` from row `y`. `rows` holds them tightly
    /// packed; its length is a whole number of rows. A format without a single block size
    /// (combined depth-stencil) writes nothing.
    pub fn write_texture_rows(&self, texture: &rune_gpu::Texture, y: u32, rows: &[u8]) {
        let Some(block) = texture.format().block_copy_size(None) else { return; };
        let Some(row) = texture.width().checked_mul(block) else { return; };
        if row == 0 { return; }
        let count = u32::try_from(rows.len() / row as usize).unwrap_or(u32::MAX);
        if count == 0 { return; }
        let byte_len = row as usize * count as usize;
        self.write_texture_rect(texture, 0, y, texture.width(), count, &rows[..byte_len]);
    }

    /// Stages a write of a tightly packed `width × height` rectangle into `texture` at `(x, y)`.
    /// A rectangle past the texture's mip 0, or a format without a single block size (combined
    /// depth-stencil), writes nothing.
    pub fn write_texture_rect(&self, texture: &rune_gpu::Texture, x: u32, y: u32, width: u32, height: u32, data: &[u8]) {
        if width == 0 || height == 0 { return; }
        let Some(block) = texture.format().block_copy_size(None) else { return; };
        let Some(row) = width.checked_mul(block) else { return; };
        if row == 0 { return; }
        if !x.checked_add(width).is_some_and(|end| end <= texture.width())
            || !y.checked_add(height).is_some_and(|end| end <= texture.height())
        {
            return;
        }
        let Some(byte_len) = (row as usize).checked_mul(height as usize) else { return; };
        if data.len() < byte_len { return; }
        let data = &data[..byte_len];
        let full_width = x == 0 && width == texture.width();
        if rune_gpu::direct::try_direct_texture_rect().is_some()
            || (full_width && rune_gpu::direct::try_direct_texture().is_some())
        {
            let has_pending = self.busy() && self.lock().has_pending_texture(texture);
            if !has_pending {
                let wrote = if let Some(direct) = rune_gpu::direct::try_direct_texture_rect() {
                    direct(texture, x, y, width, height, data)
                } else if full_width && let Some(direct) = rune_gpu::direct::try_direct_texture() {
                    direct(texture, y, data)
                } else {
                    false
                };
                if wrote {
                    return self.lock().stats.record_direct(byte_len as u64);
                }
            }
        }
        if cfg!(target_arch = "wasm32") {
            return self.write_texture_wasm(texture, x, y, width, height, row, data);
        }
        self.with_locked(|s, atomics, returned, retired| {
            let padded = u64::from(row).next_multiple_of(ROW_ALIGN);
            let size = padded * u64::from(height);
            let (src, at) = s.stage(size, TEX_OFFSET_ALIGN, atomics, returned, retired, |view| {
                if padded == u64::from(row) { return view.copy_from_slice(data); }
                for (r, line) in data.chunks_exact(row as usize).enumerate() {
                    let start = r * padded as usize;
                    view.slice(start..start + line.len()).copy_from_slice(line);
                }
            });
            s.pending.push(Pending::Write {
                src, offset: at, size,
                dst: Dst::Rect { texture: texture.clone(), x, y, width, height, bytes_per_row: padded as u32 },
            });
        });
    }

    /// Records the pending writes into `encoder` here, ahead of what is recorded after them.
    /// `encoder` must be submitted: dropped, the writes never land (`lost` counts it).
    pub fn flush(&self, encoder: &mut rune_gpu::CommandEncoder) {
        if !self.busy() && !self.shared.atomics.oversized_active.load(Ordering::Acquire) { return; }
        self.with_locked(|s, atomics, returned, retired| {
            if s.pending.is_empty() && s.active.is_empty() {
                atomics.busy.store(false, Ordering::Release);
                s.step_oversized(atomics, returned, oversized::Event::Flush { had_oversized: false }, retired);
            } else {
                s.encode(encoder, atomics, returned, retired);
                s.stats.flushes += 1;
            }
        });
    }

    /// Records the pending copies into `encoder` but leaves their chunks mapped, so later writes
    /// share them: one chunk unmapped and remapped per frame instead of one per write. The next
    /// `flush` unmaps them and must be into the same encoder (or one submitted after it); a
    /// `submit` before then would remap them before `encoder` copies out of them.
    pub fn record(&self, encoder: &mut rune_gpu::CommandEncoder) {
        if !self.busy() { return; }
        let mut s = self.lock();
        if s.pending.is_empty() { return; }
        let copy_only = s.active.is_empty();
        s.copy(encoder);
        if copy_only {
            let mut guard = LostGuard { ran: false, atomics: Arc::clone(&self.shared.atomics), in_flight_size: 0 };
            encoder.on_submitted_work_done(move || guard.complete());
            self.shared.atomics.busy.store(false, Ordering::Release);
        }
        s.stats.flushes += 1;
    }

    /// Submits the pending writes now, ahead of anything submitted later.
    pub fn submit(&self) {
        if self.busy() { self.with_locked(|s, atomics, returned, retired| s.submit(atomics, returned, retired)); }
    }

    /// Whether writes are pending or chunks still mapped since the last `flush` or `submit`.
    pub fn busy(&self) -> bool { self.shared.atomics.busy.load(Ordering::Acquire) }

    /// Whether writes are waiting for a `flush` or `submit`.
    pub fn is_pending(&self) -> bool { !self.lock().pending.is_empty() }

    /// Whether any recyclable oversized (> `KEEP_CHUNK_MAX`) staging chunks are currently in
    /// flight on the GPU awaiting return via `map_buffer_on_submit`.
    pub fn has_oversized_in_flight(&self) -> bool {
        self.shared.atomics.oversized_in_flight.load(Ordering::Acquire) > 0
    }

    /// Chunks whose writes may never have landed because their encoder was dropped unsubmitted.
    /// A caller that skips writes matching what it last wrote resends everything when it grows.
    pub fn lost(&self) -> u64 { self.shared.atomics.lost.load(Ordering::Relaxed) }

    pub fn stats(&self) -> Stats { self.lock().stats }

    /// Records a direct in-place write performed outside `Staging` (such as a disjoint or
    /// ring-rotated Apple Silicon `Shared` texture `replaceRegion`) so `Staging::stats()`
    /// accurately reflects direct GPU write counts and bytes.
    #[doc(hidden)]
    pub fn record_direct_write(&self, bytes: u64) {
        self.lock().stats.record_direct(bytes);
    }

    /// Approximate Rust CPU-heap bytes owned by this staging ring's bookkeeping containers
    /// (`StagingShared`, `StagingAtomics`, `ReturnedQueue`, and chunk/pending vector capacities).
    /// Strictly excludes GPU backing buffer sizes (`rune_gpu::Buffer::size()`, tracked in `GpuLogical`).
    pub fn cpu_heap_bytes(&self) -> usize {
        let inner = {
            let s = self.lock();
            let chunks = (s.active.capacity() + s.free.capacity() + s.oversized_free.capacity())
                .saturating_mul(std::mem::size_of::<Chunk>());
            let pending = s
                .pending
                .capacity()
                .saturating_mul(std::mem::size_of::<Pending>());
            chunks.saturating_add(pending)
        };
        let returned = self
            .shared
            .returned
            .chunks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or(0, |v| {
                v.capacity().saturating_mul(std::mem::size_of::<Chunk>())
            });
        std::mem::size_of::<StagingShared>()
            .saturating_add(std::mem::size_of::<StagingAtomics>())
            .saturating_add(std::mem::size_of::<ReturnedQueue>())
            .saturating_add(inner)
            .saturating_add(returned)
    }
}

impl Inner {
    fn has_pending_texture(&self, texture: &rune_gpu::Texture) -> bool {
        self.pending.iter().any(|p| match p {
            Pending::Write { dst: Dst::Rect { texture: t, .. }, .. } => t == texture,
            Pending::CopyTexture { src, dst, .. } => src == texture || dst == texture,
            Pending::Write { dst: Dst::Buffer(..), .. } => false,
        })
    }

    fn oversized_bytes(&self) -> u64 { self.oversized_free.iter().map(|c| c.buffer.size()).sum() }

    fn alloc_chunk(&mut self, label: &'static str, size: u64, recyclable: bool) -> Chunk {
        self.stats.chunks += 1;
        let buffer = self.device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: rune_gpu::BufferUsages::MAP_WRITE | rune_gpu::BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        });
        Chunk { buffer, used: 0, view: None, recyclable }
    }

    /// Advances the oversized state machine and, on `Effect::Evict`, invalidates in-flight
    /// recyclable oversized callbacks and drains `oversized_free` into `retired`.
    fn step_oversized_no_receive(
        &mut self,
        atomics: &StagingAtomics,
        returned: &ReturnedQueue,
        event: oversized::Event,
        retired: &mut Vec<Chunk>,
    ) -> Option<oversized::Effect> {
        let effect = oversized::step(&mut self.oversized, event);
        atomics.oversized_active.store(self.oversized.is_active(), Ordering::Release);
        if matches!(effect, Some(oversized::Effect::Evict)) {
            returned.invalidate_oversized(atomics);
            retired.extend(self.oversized_free.drain(..));
        }
        effect
    }

    fn step_oversized(
        &mut self,
        atomics: &StagingAtomics,
        returned: &ReturnedQueue,
        event: oversized::Event,
        retired: &mut Vec<Chunk>,
    ) -> Option<oversized::Effect> {
        let effect = self.step_oversized_no_receive(atomics, returned, event, retired);
        if matches!(effect, Some(oversized::Effect::Evict)) { self.receive(atomics, returned, retired); }
        effect
    }

    /// Reserves `size` bytes (rounded up to 4) at `align` in a mapped chunk and fills them.
    fn stage(
        &mut self,
        size: u64,
        align: u64,
        atomics: &Arc<StagingAtomics>,
        returned: &Arc<ReturnedQueue>,
        retired: &mut Vec<Chunk>,
        fill: impl FnOnce(&mut rune_gpu::WriteOnly<'_, [u8]>),
    ) -> (rune_gpu::Buffer, u64) {
        let size = size.next_multiple_of(rune_gpu::COPY_BUFFER_ALIGNMENT);
        if self.pending_bytes + size > MAX_PENDING { self.submit(atomics, returned, retired); }
        let is_oversized = size > KEEP_CHUNK_MAX;
        if size > ring::ACTIVE_SMALL_FLUSH_BYTES {
            ring::step(&mut self.normal, ring::Event::LargeWrite);
        }
        let recyclable = if is_oversized {
            let poolable = oversized::alloc_size(size) <= oversized::OVERSIZED_KEEP_BYTES;
            matches!(
                self.step_oversized(atomics, returned, oversized::Event::OversizedWrite { poolable }, retired),
                Some(oversized::Effect::Chunk(oversized::Disposition::Recycle))
            )
        } else {
            true
        };
        let fits = |c: &Chunk| {
            (c.buffer.size() > KEEP_CHUNK_MAX) == is_oversized
                && c.used.next_multiple_of(align) + size <= c.buffer.size()
        };
        let index = match self.active.iter().position(fits) {
            Some(i) => i,
            None => {
                self.receive(atomics, returned, retired);
                let chunk = if is_oversized {
                    let reused = recyclable.then(|| {
                        self.oversized_free.iter().enumerate()
                            .filter(|(_, c)| oversized::fits_reusable(c.buffer.size(), size))
                            .min_by_key(|(_, c)| c.buffer.size())
                            .map(|(i, _)| i)
                    }).flatten();
                    match reused {
                        Some(i) => {
                            let mut c = self.oversized_free.remove(i).expect("matched oversized index");
                            c.recyclable = true;
                            c
                        }
                        None => self.alloc_chunk("rune staging oversized", oversized::alloc_size(size), recyclable),
                    }
                } else {
                    match self.free.iter().enumerate()
                        .filter(|(_, c)| c.buffer.size() >= size)
                        .min_by_key(|(_, c)| c.buffer.size())
                        .map(|(i, _)| i)
                    {
                        Some(i) => self.free.swap_remove(i),
                        None => {
                            let alloc_size = CHUNK.max(size.next_power_of_two());
                            if alloc_size >= ring::CONSOLIDATE_MIN_CHUNK_BYTES {
                                let has_large = self.free.iter().any(|c| c.buffer.size() >= ring::CONSOLIDATE_MIN_CHUNK_BYTES)
                                    || self.active.iter().any(|c| {
                                        let s = c.buffer.size();
                                        s >= ring::CONSOLIDATE_MIN_CHUNK_BYTES && s <= KEEP_CHUNK_MAX
                                    });
                                ring::consolidate_small_chunks(&mut self.free, retired, usize::from(!has_large));
                            }
                            self.alloc_chunk("rune staging", alloc_size, true)
                        }
                    }
                };
                self.active.push(chunk);
                self.active.len() - 1
            }
        };
        let chunk = &mut self.active[index];
        let at = chunk.used.next_multiple_of(align);
        chunk.used = at + size;
        let view = match chunk.view.take() {
            Some(view) => chunk.view.insert(view),
            None => match chunk.buffer.get_mapped_range_mut(..) {
                Ok(view) => chunk.view.insert(view),
                // A lost device's new chunk can't map. Its frame draws nothing and the renderer
                // is made again on a new device, so the write has nowhere to go.
                Err(_) => return (chunk.buffer.clone(), at),
            },
        };
        fill(&mut view.slice(at as usize..(at + size) as usize));
        self.pending_bytes += size;
        self.staged_bytes = self.staged_bytes.saturating_add(size);
        self.stats.writes += 1;
        self.stats.bytes += size;
        atomics.busy.store(true, Ordering::Release);
        (chunk.buffer.clone(), at)
    }

    /// Appends a buffer write to `pending`, coalescing with the previous `Pending::Write` when
    /// staging and destination offsets are both strictly contiguous on the same buffers.
    fn push_buffer_write(&mut self, src: rune_gpu::Buffer, src_offset: u64, size: u64, dst: &rune_gpu::Buffer, dst_offset: u64) {
        if let Some(Pending::Write { src: ps, offset: po, size: pz, dst: Dst::Buffer(pd, pdo) }) = self.pending.last_mut()
            && *ps == src && *pd == *dst
            && po.checked_add(*pz) == Some(src_offset) && pdo.checked_add(*pz) == Some(dst_offset)
            && let Some(merged) = pz.checked_add(size)
        {
            *pz = merged;
            return;
        }
        self.pending.push(Pending::Write { src, offset: src_offset, size, dst: Dst::Buffer(dst.clone(), dst_offset) });
    }

    /// Moves chunks the GPU is done with to the free lists, pushing overflow/evicted chunks to `retired`.
    fn receive(&mut self, atomics: &StagingAtomics, returned: &ReturnedQueue, retired: &mut Vec<Chunk>) {
        for mut chunk in returned.take(atomics) {
            let size = chunk.buffer.size();
            chunk.used = 0;
            if size <= KEEP_CHUNK_MAX {
                ring::insert_free(&mut self.free, chunk, self.normal, retired);
            } else if size <= oversized::OVERSIZED_KEEP_BYTES && self.oversized.accepts_returns() {
                while self.oversized_free.len() >= oversized::OVERSIZED_KEEP_CHUNKS
                    || self.oversized_bytes() + size > oversized::OVERSIZED_KEEP_BYTES
                {
                    let Some(evicted) = self.oversized_free.pop_front() else { break };
                    retired.push(evicted);
                }
                self.oversized_free.push_back(chunk);
            } else {
                retired.push(chunk);
            }
        }
    }

    fn encode(
        &mut self,
        encoder: &mut rune_gpu::CommandEncoder,
        atomics: &Arc<StagingAtomics>,
        returned: &Arc<ReturnedQueue>,
        retired: &mut Vec<Chunk>,
    ) {
        let had_pending = !self.pending.is_empty();
        self.copy(encoder);
        if had_pending && self.active.is_empty() {
            let mut guard = LostGuard { ran: false, atomics: Arc::clone(atomics), in_flight_size: 0 };
            encoder.on_submitted_work_done(move || guard.complete());
        }
        let uploaded_bytes = std::mem::take(&mut self.staged_bytes);
        let trim_normal = matches!(
            ring::step(&mut self.normal, ring::Event::Flush { uploaded_bytes }),
            Some(ring::Effect::TrimToSmallActive)
        );
        let normal_keep_chunk_max = self.normal.keep_chunk_max();
        if trim_normal {
            returned.invalidate_normal_burst(atomics);
            self.receive(atomics, returned, retired);
            ring::trim_active_free(
                &mut self.free,
                &mut self.active,
                self.normal.keep_bytes(),
                normal_keep_chunk_max,
                retired,
            );
        }
        let mut had_oversized = false;
        for mut chunk in self.active.drain(..) {
            let size = chunk.buffer.size();
            let is_oversized = size > KEEP_CHUNK_MAX;
            had_oversized |= is_oversized && size <= oversized::OVERSIZED_KEEP_BYTES;
            let recycle = chunk.recyclable && (is_oversized || size <= normal_keep_chunk_max);
            chunk.view = None;
            chunk.buffer.unmap();
            atomics.counters.in_flight_bytes.fetch_add(size, Ordering::Relaxed);
            atomics.counters.in_flight_chunks.fetch_add(1, Ordering::Relaxed);
            if !recycle {
                retired.push(chunk);
                let mut guard = LostGuard { ran: false, atomics: Arc::clone(atomics), in_flight_size: size };
                encoder.on_submitted_work_done(move || guard.complete());
                continue;
            }
            if is_oversized {
                atomics.oversized_in_flight.fetch_add(1, Ordering::AcqRel);
            }
            let keep = if is_oversized {
                Some(KeepGen::Oversized(atomics.oversized_gen.load(Ordering::Acquire)))
            } else if size > ring::SMALL_ACTIVE_CHUNK_MAX {
                Some(KeepGen::NormalBurst(atomics.normal_burst_gen.load(Ordering::Acquire)))
            } else if size > IDLE_KEEP_BYTES {
                Some(KeepGen::NormalActive(atomics.normal_active_gen.load(Ordering::Acquire)))
            } else {
                None
            };
            let buffer = chunk.buffer.clone();
            let mut back = Return {
                chunk: Some(chunk),
                atomics: Arc::clone(atomics),
                returned: Arc::clone(returned),
                track_oversized_in_flight: is_oversized,
                keep,
                in_flight_size: size,
            };
            encoder.map_buffer_on_submit(&buffer, rune_gpu::MapMode::Write, .., move |mapped| {
                let done_size = back.finish_in_flight();
                if mapped.is_ok()
                    && let Some(chunk) = back.chunk.take()
                    && back.keep.is_none_or(|k| k.is_live(&back.atomics))
                {
                    let dropped = back.returned.push(&back.atomics, chunk, done_size, back.keep);
                    drop(dropped);
                }
            });
        }
        atomics.busy.store(false, Ordering::Release);
        self.step_oversized(atomics, returned, oversized::Event::Flush { had_oversized }, retired);
    }

    /// Records the pending copies; their chunks stay mapped and active.
    fn copy(&mut self, encoder: &mut rune_gpu::CommandEncoder) {
        for p in self.pending.drain(..) {
            match p {
                Pending::Write { src, offset, size, dst: Dst::Buffer(buffer, dst_offset) } => {
                    encoder.copy_buffer_to_buffer(&src, offset, &buffer, dst_offset, size);
                }
                Pending::Write { src, offset, dst: Dst::Rect { texture, x, y, width, height, bytes_per_row }, .. } => {
                    encoder.copy_buffer_to_texture(
                        rune_gpu::TexelCopyBufferInfo { buffer: &src, layout: rune_gpu::TexelCopyBufferLayout {
                            offset, bytes_per_row: Some(bytes_per_row), rows_per_image: None } },
                        rune_gpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: rune_gpu::Origin3d { x, y, z: 0 }, aspect: rune_gpu::TextureAspect::All },
                        rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    );
                }
                Pending::CopyTexture { src, dst, width, height } => {
                    encoder.copy_texture_to_texture(
                        src.as_image_copy(),
                        dst.as_image_copy(),
                        rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    );
                }
            }
        }
        self.pending_bytes = 0;
    }

    fn submit(&mut self, atomics: &Arc<StagingAtomics>, returned: &Arc<ReturnedQueue>, retired: &mut Vec<Chunk>) {
        if self.pending.is_empty() { return; }
        let mut encoder = self.device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor { label: Some("rune uploads") });
        self.encode(&mut encoder, atomics, returned, retired);
        self.queue.submit([encoder.finish()]);
        self.stats.submits += 1;
    }
}

#[cfg(test)]
mod cpu_heap_tests {
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn cpu_heap_bytes_tracks_bookkeeping_separately_from_gpu_logical_chunks() {
        use super::*;
        let Some((device, queue)) = crate::tests::gpu() else { return };
        let staging = Staging::new(&device, &queue);
        let base = staging.cpu_heap_bytes();
        assert!(base > 0 && base < CHUNK as usize);
        let dst = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("cpu_heap_bytes dst"),
            size: 4096,
            usage: rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        for i in 0..16u64 {
            staging.write_buffer(&dst, i * 64, &[0x5Au8; 64]);
        }
        let after = staging.cpu_heap_bytes();
        assert!(after > base && after < CHUNK as usize);
        assert!(staging.residency().allocated_bytes >= CHUNK);
        crate::tests::flush_and_wait(&device, &queue, &staging);
    }
}
