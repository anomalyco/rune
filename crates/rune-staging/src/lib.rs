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

mod buffer;
pub mod health;
mod oversized;
mod ring;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};

pub use buffer::GrowBuffer;
pub use buffer::Readback;
pub use buffer::padded_row_bytes;
pub use buffer::unpad_rows;

/// Writes `data` to `buffer` at `offset` in place, for the commands recorded after it, or
/// returns false to have it staged. Commands recorded before it keep reading what they would
/// have, so the write lands no later than a flush would land it.
pub type Direct = fn(&wgpu::Buffer, u64, &[u8]) -> bool;

static DIRECT: OnceLock<Direct> = OnceLock::new();

/// Registers the process's `Direct` writer. The first one stays.
pub fn set_direct(direct: Direct) {
    DIRECT.set(direct).ok();
}

/// Writes tightly packed full-width rows of `texture` starting at row `y` in place, for the
/// commands recorded after it, or returns false to have them staged. Commands recorded before it
/// keep reading what they would have, so the write lands no later than a flush would land it.
pub type DirectTexture = fn(&wgpu::Texture, u32, &[u8]) -> bool;

static DIRECT_TEXTURE: OnceLock<DirectTexture> = OnceLock::new();

/// Registers the process's `DirectTexture` writer. The first one stays.
pub fn set_direct_texture(direct: DirectTexture) {
    DIRECT_TEXTURE.set(direct).ok();
}

/// Writes a tightly packed `width × height` rectangle of texels into `texture` at `(x, y)` in
/// place, for the commands recorded after it, or returns false to have it staged. Commands
/// recorded before it keep reading what they would have, so the write lands no later than a
/// flush would land it.
pub type DirectTextureRect = fn(&wgpu::Texture, u32, u32, u32, u32, &[u8]) -> bool;

static DIRECT_TEXTURE_RECT: OnceLock<DirectTextureRect> = OnceLock::new();

/// Registers the process's `DirectTextureRect` writer. The first one stays.
pub fn set_direct_texture_rect(direct: DirectTextureRect) {
    DIRECT_TEXTURE_RECT.set(direct).ok();
}

/// The size of a new chunk; a larger write up to `KEEP_CHUNK_MAX` gets its next power of two.
const CHUNK: u64 = 128 * 1024;
/// Returned normal chunks kept for reuse during active frames, by count and in bytes.
const KEEP_CHUNKS: usize = 8;
const KEEP_BYTES: u64 = 2 << 20;
const KEEP_CHUNK_MAX: u64 = KEEP_BYTES;
/// Returned normal chunks kept warm across idle `trim_oversized` calls (smallest first), so
/// typical frames (<= 256 KiB) reuse mapped memory with zero allocations while idle 1-2 MiB
/// burst chunks are released back to the OS/driver.
const IDLE_KEEP_CHUNKS: usize = 2;
const IDLE_KEEP_BYTES: u64 = 512 << 10;
const _: () = assert!(IDLE_KEEP_BYTES <= KEEP_CHUNK_MAX);
/// Staged bytes past which a write first submits what is pending, so a caller that never
/// flushes can't grow the chunks without bound.
const MAX_PENDING: u64 = 16 << 20;
/// Staged texture row stride alignment (`bytes_per_row` is a multiple of this, 256 bytes).
const ROW_ALIGN: u64 = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as u64;
/// Buffer offset alignment for staged texture copies (`D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`),
/// avoiding temporary `GpuOnly` intermediate copies (`buf_tex_intermediate`) on D3D12 GPUs
/// without `UnrestrictedBufferTextureCopyPitchSupported`.
const TEX_OFFSET_ALIGN: u64 = 512;

/// A shared handle to one set of staging chunks and the writes pending in them: the chunks,
/// the count of lost ones, whether any are pending or mapped (so `flush` and `submit` with
/// nothing to do never lock), whether the oversized pool is active, and how many recyclable
/// oversized chunks are in flight on the GPU.
#[derive(Clone)]
pub struct Staging {
    inner: Arc<Mutex<Inner>>,
    lost: Arc<AtomicU64>,
    busy: Arc<AtomicBool>,
    oversized_active: Arc<AtomicBool>,
    oversized_in_flight: Arc<AtomicUsize>,
    counters: Arc<InFlightCounters>,
}

/// Logical backing-buffer residency snapshot for one [`Staging`] ring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StagingResidency {
    /// Total logical GPU backing buffer bytes (active + free + oversized_free + returned + in_flight).
    pub allocated_bytes: u64,
    /// Bytes holding pending writes or actively referenced by in-flight GPU copies.
    pub used_bytes: u64,
    /// Bytes in active mapped chunks with pending writes (cannot be evicted before flush).
    pub pinned_bytes: u64,
    /// Bytes in reusable idle chunks (free + oversized_free + returned) reclaimable by `trim()`.
    pub evictable_bytes: u64,
    /// Bytes in chunks submitted to the GPU and awaiting completion/remapping.
    pub in_flight_bytes: u64,
    /// Total distinct staging chunk allocations currently tracked.
    pub allocations: u32,
}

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

pub(crate) struct Chunk {
    pub(crate) buffer: wgpu::Buffer,
    used: u64,
    /// The whole chunk's mapping, made at its first write and dropped before it unmaps, so a
    /// write costs wgpu no mapped-range bookkeeping of its own.
    view: Option<wgpu::BufferViewMut>,
    /// False for one-shot oversized chunks, which unmap and drop on encode without remapping.
    pub(crate) recyclable: bool,
}

#[cfg(test)]
impl Chunk {
    pub(crate) fn dummy(device: &wgpu::Device, size: u64) -> Self {
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rune staging test chunk"),
            size,
            usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        Self { buffer, used: 0, view: None, recyclable: true }
    }
}

enum Dst {
    Buffer(wgpu::Buffer, u64),
    /// `width × height` texture rectangle at `(x, y)`, `bytes_per_row` apart in the chunk.
    Rect { texture: wgpu::Texture, x: u32, y: u32, width: u32, height: u32, bytes_per_row: u32 },
}

enum Pending {
    Write { src: wgpu::Buffer, offset: u64, size: u64, dst: Dst },
    /// GPU-to-GPU copy of `width × height` texels at origin `(0, 0)` from `src` to `dst`.
    CopyTexture { src: wgpu::Texture, dst: wgpu::Texture, width: u32, height: u32 },
}

struct Inner {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// Mapped chunks holding pending writes.
    active: Vec<Chunk>,
    free: Vec<Chunk>,
    normal: ring::State,
    /// Generation flag for in-flight `> ACTIVE_SMALL_FLUSH_BYTES` normal returns; cleared on `TrimToSmallActive` / `trim()`.
    normal_burst_keep: Arc<AtomicBool>,
    oversized_free: VecDeque<Chunk>,
    oversized: oversized::State,
    /// Generation-scoped flag shared with in-flight recyclable oversized `Return` callbacks;
    /// cleared and replaced on `Effect::Evict` / trim so late GPU completions drop immediately
    /// instead of queuing in `returned`.
    oversized_keep: Arc<AtomicBool>,
    recycle: mpsc::Sender<Chunk>,
    returned: mpsc::Receiver<Chunk>,
    pending: Vec<Pending>,
    pending_bytes: u64,
    /// Actual staged write bytes in `active` (excluding alignment padding) since the last `encode()`.
    staged_bytes: u64,
    stats: Stats,
}

/// Hands a chunk back when the GPU has finished copying out of it. Dropped without that (its
/// encoder was dropped unsubmitted, or the device was lost), it counts a lost chunk.
struct Return {
    chunk: Option<Chunk>,
    recycle: mpsc::Sender<Chunk>,
    lost: Arc<AtomicU64>,
    in_flight: Option<Arc<AtomicUsize>>,
    /// For recyclable oversized chunks, the generation flag at encode time (`false` once evicted).
    keep: Option<Arc<AtomicBool>>,
    counters: Arc<InFlightCounters>,
    in_flight_size: u64,
}

impl Return {
    fn finish_in_flight(&mut self) -> u64 {
        let size = std::mem::take(&mut self.in_flight_size);
        if size > 0 {
            self.counters.in_flight_bytes.fetch_sub(size, Ordering::Relaxed);
            self.counters.in_flight_chunks.fetch_sub(1, Ordering::Relaxed);
        }
        size
    }
}

impl Drop for Return {
    fn drop(&mut self) {
        self.finish_in_flight();
        if let Some(in_flight) = &self.in_flight {
            in_flight.fetch_sub(1, Ordering::AcqRel);
        }
        if self.chunk.is_some() { self.lost.fetch_add(1, Ordering::Relaxed); }
    }
}

/// Zero-buffer lost-chunk guard attached to `encoder.on_submitted_work_done` for one-shot
/// oversized chunks, preserving `Staging::lost()` without retaining or remapping the buffer.
struct LostGuard {
    ran: bool,
    lost: Arc<AtomicU64>,
    counters: Option<Arc<InFlightCounters>>,
    in_flight_size: u64,
}

impl LostGuard {
    fn complete(&mut self) {
        self.ran = true;
    }
}

impl Drop for LostGuard {
    fn drop(&mut self) {
        if self.in_flight_size > 0 && let Some(c) = &self.counters {
            c.in_flight_bytes.fetch_sub(self.in_flight_size, Ordering::Relaxed);
            c.in_flight_chunks.fetch_sub(1, Ordering::Relaxed);
        }
        if !self.ran { self.lost.fetch_add(1, Ordering::Relaxed); }
    }
}

impl Staging {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Staging {
        let (recycle, returned) = mpsc::channel();
        Staging {
            inner: Arc::new(Mutex::new(Inner {
                device: device.clone(), queue: queue.clone(), active: Vec::new(), free: Vec::new(),
                normal: ring::State::Burst, normal_burst_keep: Arc::new(AtomicBool::new(true)),
                oversized_free: VecDeque::new(), oversized: oversized::State::Cold,
                oversized_keep: Arc::new(AtomicBool::new(true)), recycle, returned,
                pending: Vec::new(), pending_bytes: 0, staged_bytes: 0, stats: Stats::default(),
            })),
            lost: Arc::default(),
            busy: Arc::default(),
            oversized_active: Arc::default(),
            oversized_in_flight: Arc::default(),
            counters: Arc::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Stages a write of `data` to `buffer` at `offset`. Both are multiples of 4.
    pub fn write_buffer(&self, buffer: &wgpu::Buffer, offset: u64, data: &[u8]) {
        if data.is_empty() { return; }
        if let Some(direct) = DIRECT.get() && direct(buffer, offset, data) {
            let mut s = self.lock();
            s.stats.direct += 1;
            s.stats.writes += 1;
            s.stats.bytes += data.len() as u64;
            return;
        }
        let mut s = self.lock();
        if cfg!(target_arch = "wasm32") { return s.queue.write_buffer(buffer, offset, data); }
        let size = data.len() as u64;
        let (src, at) = s.stage(size, wgpu::MAP_ALIGNMENT, self, |view| view.slice(..data.len()).copy_from_slice(data));
        s.pending.push(Pending::Write { src, offset: at, size, dst: Dst::Buffer(buffer.clone(), offset) });
    }

    /// Stages a write of full-width rows of `texture` from row `y`. `rows` holds them tightly
    /// packed; its length is a whole number of rows. A format without a single block size
    /// (combined depth-stencil) writes nothing.
    pub fn write_texture_rows(&self, texture: &wgpu::Texture, y: u32, rows: &[u8]) {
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
    pub fn write_texture_rect(&self, texture: &wgpu::Texture, x: u32, y: u32, width: u32, height: u32, data: &[u8]) {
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
        if DIRECT_TEXTURE_RECT.get().is_some() || (full_width && DIRECT_TEXTURE.get().is_some()) {
            let has_pending = self.busy() && self.lock().has_pending_texture(texture);
            if !has_pending {
                let wrote = if let Some(direct) = DIRECT_TEXTURE_RECT.get() {
                    direct(texture, x, y, width, height, data)
                } else if full_width && let Some(direct) = DIRECT_TEXTURE.get() {
                    direct(texture, y, data)
                } else {
                    false
                };
                if wrote {
                    let mut s = self.lock();
                    s.stats.direct += 1;
                    s.stats.writes += 1;
                    s.stats.bytes += byte_len as u64;
                    return;
                }
            }
        }
        let mut s = self.lock();
        if cfg!(target_arch = "wasm32") {
            return s.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d { x, y, z: 0 }, aspect: wgpu::TextureAspect::All },
                data,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None },
                wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            );
        }
        let padded = u64::from(row).next_multiple_of(ROW_ALIGN);
        let size = padded * u64::from(height);
        let (src, at) = s.stage(size, TEX_OFFSET_ALIGN, self, |view| {
            if padded == u64::from(row) { return view.copy_from_slice(data); }
            for (r, line) in data.chunks_exact(row as usize).enumerate() {
                let start = r * padded as usize;
                view.slice(start..start + line.len()).copy_from_slice(line);
            }
        });
        s.pending.push(Pending::Write {
            src,
            offset: at,
            size,
            dst: Dst::Rect { texture: texture.clone(), x, y, width, height, bytes_per_row: padded as u32 },
        });
    }

    /// Stages a GPU-to-GPU copy of rows `0..rows` from `src` into `dst`, ordered strictly after
    /// earlier staged writes to `src` and strictly before later writes to `dst`.
    pub fn copy_texture_rows(&self, src: &wgpu::Texture, dst: &wgpu::Texture, rows: u32) {
        let width = src.width().min(dst.width());
        let height = rows.min(src.height()).min(dst.height());
        if width == 0 || height == 0 { return; }
        let mut s = self.lock();
        if cfg!(target_arch = "wasm32") {
            let mut encoder = s.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("rune staging copy_texture_rows"),
            });
            encoder.copy_texture_to_texture(
                src.as_image_copy(),
                dst.as_image_copy(),
                wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            );
            s.queue.submit([encoder.finish()]);
            return;
        }
        s.pending.push(Pending::CopyTexture { src: src.clone(), dst: dst.clone(), width, height });
        self.busy.store(true, Ordering::Release);
    }

    /// Records the pending writes into `encoder` here, ahead of what is recorded after them.
    /// `encoder` must be submitted: dropped, the writes never land (`lost` counts it).
    pub fn flush(&self, encoder: &mut wgpu::CommandEncoder) {
        let busy = self.busy();
        if !busy && !self.oversized_active.load(Ordering::Acquire) { return; }
        let mut s = self.lock();
        if s.pending.is_empty() && s.active.is_empty() {
            self.busy.store(false, Ordering::Release);
            s.step_oversized(self, oversized::Event::Flush { had_oversized: false });
            return;
        }
        s.encode(encoder, self);
        s.stats.flushes += 1;
    }

    /// Records the pending copies into `encoder` but leaves their chunks mapped, so later writes
    /// share them: one chunk unmapped and remapped per frame instead of one per write. The next
    /// `flush` unmaps them and must be into the same encoder (or one submitted after it); a
    /// `submit` before then would remap them before `encoder` copies out of them.
    pub fn record(&self, encoder: &mut wgpu::CommandEncoder) {
        if !self.busy() { return; }
        let mut s = self.lock();
        if s.pending.is_empty() { return; }
        let copy_only = s.active.is_empty();
        s.copy(encoder);
        if copy_only {
            let mut guard = LostGuard { ran: false, lost: self.lost.clone(), counters: None, in_flight_size: 0 };
            encoder.on_submitted_work_done(move || guard.complete());
            self.busy.store(false, Ordering::Release);
        }
        s.stats.flushes += 1;
    }

    /// Submits the pending writes now, ahead of anything submitted later.
    pub fn submit(&self) {
        if !self.busy() { return; }
        self.lock().submit(self);
    }

    /// Whether writes are pending or chunks still mapped since the last `flush` or `submit`.
    pub fn busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    /// Whether writes are waiting for a `flush` or `submit`.
    pub fn is_pending(&self) -> bool {
        !self.lock().pending.is_empty()
    }

    /// Whether any recyclable oversized (> `KEEP_CHUNK_MAX`) staging chunks are currently in
    /// flight on the GPU awaiting return via `map_buffer_on_submit`.
    pub fn has_oversized_in_flight(&self) -> bool {
        self.oversized_in_flight.load(Ordering::Acquire) > 0
    }

    /// Chunks whose writes may never have landed because their encoder was dropped unsubmitted.
    /// A caller that skips writes matching what it last wrote resends everything when it grows.
    pub fn lost(&self) -> u64 {
        self.lost.load(Ordering::Relaxed)
    }

    pub fn stats(&self) -> Stats {
        self.lock().stats
    }

    /// Snapshots current logical staging-buffer residency with zero heap allocation.
    pub fn residency(&self) -> StagingResidency {
        let s = self.lock();
        let mut out = StagingResidency::default();
        for c in &s.active {
            let size = c.buffer.size();
            out.allocated_bytes = out.allocated_bytes.saturating_add(size);
            out.used_bytes = out.used_bytes.saturating_add(c.used.min(size));
            out.pinned_bytes = out.pinned_bytes.saturating_add(size);
            out.allocations = out.allocations.saturating_add(1);
        }
        for c in s.free.iter().chain(s.oversized_free.iter()) {
            let size = c.buffer.size();
            out.allocated_bytes = out.allocated_bytes.saturating_add(size);
            out.evictable_bytes = out.evictable_bytes.saturating_add(size);
            out.allocations = out.allocations.saturating_add(1);
        }
        let returned_bytes = self.counters.returned_bytes.load(Ordering::Relaxed);
        let returned_chunks = self.counters.returned_chunks.load(Ordering::Relaxed);
        out.allocated_bytes = out.allocated_bytes.saturating_add(returned_bytes);
        out.evictable_bytes = out.evictable_bytes.saturating_add(returned_bytes);
        out.allocations = out.allocations.saturating_add(returned_chunks.min(u32::MAX as usize) as u32);
        let in_flight_bytes = self.counters.in_flight_bytes.load(Ordering::Relaxed);
        let in_flight_chunks = self.counters.in_flight_chunks.load(Ordering::Relaxed);
        out.allocated_bytes = out.allocated_bytes.saturating_add(in_flight_bytes);
        out.used_bytes = out.used_bytes.saturating_add(in_flight_bytes);
        out.in_flight_bytes = out.in_flight_bytes.saturating_add(in_flight_bytes);
        out.allocations = out.allocations.saturating_add(in_flight_chunks.min(u32::MAX as usize) as u32);
        out
    }

    /// Frees the chunks kept for reuse, those the GPU has handed back included; the next write
    /// makes a new one. Chunks holding pending writes stay.
    pub fn trim(&self) {
        let mut s = self.lock();
        ring::step(&mut s.normal, ring::Event::Trim);
        s.invalidate_normal_burst();
        s.step_oversized_no_receive(self, oversized::Event::Trim);
        while let Ok(chunk) = s.returned.try_recv() {
            self.counters.returned_bytes.fetch_sub(chunk.buffer.size(), Ordering::Relaxed);
            self.counters.returned_chunks.fetch_sub(1, Ordering::Relaxed);
        }
        s.free.clear();
    }

    /// Frees retained oversized (> `KEEP_CHUNK_MAX`) chunks, resets the oversized pool, and trims
    /// idle normal chunks down to `IDLE_KEEP_CHUNKS` / `IDLE_KEEP_BYTES` (2 chunks, 512 KiB total),
    /// keeping the smallest chunks warm so the next typical frame allocates nothing while
    /// releasing larger burst chunks.
    pub fn trim_oversized(&self) {
        let mut s = self.lock();
        // Reset the normal/oversized pools and invalidate in-flight oversized callbacks without
        // running `receive()`, then drain `returned` directly so neither a stale 1-2 MiB chunk in
        // `free` nor an earlier 1-2 MiB chunk in FIFO order inside `returned` can discard a
        // returning small warm chunk. Oversized and `> IDLE_KEEP_BYTES` chunks drop immediately.
        ring::step(&mut s.normal, ring::Event::Trim);
        s.step_oversized_no_receive(self, oversized::Event::Trim);
        while let Ok(mut chunk) = s.returned.try_recv() {
            self.counters.returned_bytes.fetch_sub(chunk.buffer.size(), Ordering::Relaxed);
            self.counters.returned_chunks.fetch_sub(1, Ordering::Relaxed);
            if chunk.buffer.size() <= IDLE_KEEP_BYTES {
                chunk.used = 0;
                s.free.push(chunk);
            }
        }
        ring::trim_free(&mut s.free, IDLE_KEEP_CHUNKS, IDLE_KEEP_BYTES);
    }
}

impl Inner {
    fn has_pending_texture(&self, texture: &wgpu::Texture) -> bool {
        self.pending.iter().any(|p| match p {
            Pending::Write { dst: Dst::Rect { texture: t, .. }, .. } => t == texture,
            Pending::CopyTexture { src, dst, .. } => src == texture || dst == texture,
            Pending::Write { dst: Dst::Buffer(..), .. } => false,
        })
    }

    fn oversized_bytes(&self) -> u64 {
        self.oversized_free.iter().map(|c| c.buffer.size()).sum()
    }

    fn invalidate_normal_burst(&mut self) {
        self.normal_burst_keep.store(false, Ordering::Release);
        self.normal_burst_keep = Arc::new(AtomicBool::new(true));
    }

    /// Advances the oversized state machine and, on `Effect::Evict`, invalidates in-flight
    /// recyclable oversized callbacks and clears `oversized_free` without draining `returned`.
    fn step_oversized_no_receive(
        &mut self,
        staging: &Staging,
        event: oversized::Event,
    ) -> Option<oversized::Effect> {
        let effect = oversized::step(&mut self.oversized, event);
        staging.oversized_active.store(self.oversized.is_active(), Ordering::Release);
        if matches!(effect, Some(oversized::Effect::Evict)) {
            // Invalidate in-flight recyclable oversized callbacks for this generation so late GPU
            // completions drop their buffers directly instead of queuing them into `returned`.
            self.oversized_keep.store(false, Ordering::Release);
            self.oversized_keep = Arc::new(AtomicBool::new(true));
            self.oversized_free.clear();
        }
        effect
    }

    fn step_oversized(&mut self, staging: &Staging, event: oversized::Event) -> Option<oversized::Effect> {
        let effect = self.step_oversized_no_receive(staging, event);
        if matches!(effect, Some(oversized::Effect::Evict)) {
            // Drain already-returned chunks now that `oversized` is `Cold`: normal <= 4 MiB
            // chunks move into `free`, while returned oversized buffers drop immediately instead
            // of staying queued in `returned` across empty flushes until the next `stage` miss.
            self.receive(&staging.counters);
        }
        effect
    }

    /// Reserves `size` bytes (rounded up to 4) at `align` in a mapped chunk and fills them.
    fn stage(&mut self, size: u64, align: u64, staging: &Staging, fill: impl FnOnce(&mut wgpu::WriteOnly<'_, [u8]>)) -> (wgpu::Buffer, u64) {
        let size = size.next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT);
        if self.pending_bytes + size > MAX_PENDING { self.submit(staging); }
        let is_oversized = size > KEEP_CHUNK_MAX;
        if size > ring::ACTIVE_SMALL_FLUSH_BYTES {
            ring::step(&mut self.normal, ring::Event::LargeWrite);
        }
        let recyclable = if is_oversized {
            let poolable = oversized::alloc_size(size) <= oversized::OVERSIZED_KEEP_BYTES;
            matches!(
                self.step_oversized(staging, oversized::Event::OversizedWrite { poolable }),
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
                self.receive(&staging.counters);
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
                        None => {
                            self.stats.chunks += 1;
                            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                                label: Some("rune staging oversized"),
                                size: oversized::alloc_size(size),
                                usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                                mapped_at_creation: true,
                            });
                            Chunk { buffer, used: 0, view: None, recyclable }
                        }
                    }
                } else {
                    match self.free.iter().enumerate()
                        .filter(|(_, c)| c.buffer.size() >= size)
                        .min_by_key(|(_, c)| c.buffer.size())
                        .map(|(i, _)| i)
                    {
                        Some(i) => self.free.swap_remove(i),
                        None => {
                            self.stats.chunks += 1;
                            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                                label: Some("rune staging"),
                                size: CHUNK.max(size.next_power_of_two()),
                                usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                                mapped_at_creation: true,
                            });
                            Chunk { buffer, used: 0, view: None, recyclable: true }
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
        staging.busy.store(true, Ordering::Release);
        (chunk.buffer.clone(), at)
    }

    /// Moves chunks the GPU is done with to the free lists, within their keep bounds.
    fn receive(&mut self, counters: &InFlightCounters) {
        while let Ok(mut chunk) = self.returned.try_recv() {
            let size = chunk.buffer.size();
            counters.returned_bytes.fetch_sub(size, Ordering::Relaxed);
            counters.returned_chunks.fetch_sub(1, Ordering::Relaxed);
            chunk.used = 0;
            if size <= KEEP_CHUNK_MAX {
                ring::insert_free(&mut self.free, chunk, self.normal);
            } else if size <= oversized::OVERSIZED_KEEP_BYTES && self.oversized.accepts_returns() {
                while self.oversized_free.len() >= oversized::OVERSIZED_KEEP_CHUNKS
                    || self.oversized_bytes() + size > oversized::OVERSIZED_KEEP_BYTES
                {
                    if self.oversized_free.pop_front().is_none() { break; }
                }
                self.oversized_free.push_back(chunk);
            }
        }
    }

    fn encode(&mut self, encoder: &mut wgpu::CommandEncoder, staging: &Staging) {
        let had_pending = !self.pending.is_empty();
        self.copy(encoder);
        if had_pending && self.active.is_empty() {
            let mut guard = LostGuard { ran: false, lost: staging.lost.clone(), counters: None, in_flight_size: 0 };
            encoder.on_submitted_work_done(move || guard.complete());
        }
        let uploaded_bytes = std::mem::take(&mut self.staged_bytes);
        let trim_normal = matches!(
            ring::step(&mut self.normal, ring::Event::Flush { uploaded_bytes }),
            Some(ring::Effect::TrimToSmallActive)
        );
        let normal_keep_bytes = self.normal.keep_bytes();
        if trim_normal {
            self.invalidate_normal_burst();
            self.receive(&staging.counters);
            ring::trim_active_free(&mut self.free, &mut self.active, normal_keep_bytes);
        }
        let mut had_oversized = false;
        for mut chunk in self.active.drain(..) {
            let size = chunk.buffer.size();
            let is_oversized = size > KEEP_CHUNK_MAX;
            // Only poolable oversized chunks (<= OVERSIZED_KEEP_BYTES) keep the oversized pool
            // warm; switching to exclusively one-shot > 20 MiB uploads lets older pooled chunks
            // age out normally.
            had_oversized |= is_oversized && size <= oversized::OVERSIZED_KEEP_BYTES;
            let recycle = chunk.recyclable && (is_oversized || size <= normal_keep_bytes);
            chunk.view = None;
            chunk.buffer.unmap();
            staging.counters.in_flight_bytes.fetch_add(size, Ordering::Relaxed);
            staging.counters.in_flight_chunks.fetch_add(1, Ordering::Relaxed);
            if !recycle {
                drop(chunk);
                let mut guard = LostGuard {
                    ran: false,
                    lost: staging.lost.clone(),
                    counters: Some(Arc::clone(&staging.counters)),
                    in_flight_size: size,
                };
                encoder.on_submitted_work_done(move || guard.complete());
                continue;
            }
            let in_flight = is_oversized.then(|| {
                staging.oversized_in_flight.fetch_add(1, Ordering::AcqRel);
                staging.oversized_in_flight.clone()
            });
            let keep = is_oversized.then(|| Arc::clone(&self.oversized_keep))
                .or_else(|| (size > ring::ACTIVE_SMALL_FLUSH_BYTES).then(|| Arc::clone(&self.normal_burst_keep)));
            let buffer = chunk.buffer.clone();
            let mut back = Return {
                chunk: Some(chunk),
                recycle: self.recycle.clone(),
                lost: staging.lost.clone(),
                in_flight,
                keep,
                counters: Arc::clone(&staging.counters),
                in_flight_size: size,
            };
            encoder.map_buffer_on_submit(&buffer, wgpu::MapMode::Write, .., move |mapped| {
                let done_size = back.finish_in_flight();
                if mapped.is_ok() && let Some(chunk) = back.chunk.take() {
                    if back.keep.as_ref().is_none_or(|k| k.load(Ordering::Acquire)) {
                        back.counters.returned_bytes.fetch_add(done_size, Ordering::Relaxed);
                        back.counters.returned_chunks.fetch_add(1, Ordering::Relaxed);
                        if back.recycle.send(chunk).is_err() {
                            back.counters.returned_bytes.fetch_sub(done_size, Ordering::Relaxed);
                            back.counters.returned_chunks.fetch_sub(1, Ordering::Relaxed);
                        }
                    }
                    // Evicted/trimmed while in flight: `chunk` is already taken (so `Drop` does
                    // not record a lost write) and drops here instead of queuing in `returned`.
                }
            });
        }
        staging.busy.store(false, Ordering::Release);
        self.step_oversized(staging, oversized::Event::Flush { had_oversized });
    }

    /// Records the pending copies; their chunks stay mapped and active.
    fn copy(&mut self, encoder: &mut wgpu::CommandEncoder) {
        for p in self.pending.drain(..) {
            match p {
                Pending::Write { src, offset, size, dst: Dst::Buffer(buffer, dst_offset) } => {
                    encoder.copy_buffer_to_buffer(&src, offset, &buffer, dst_offset, size);
                }
                Pending::Write { src, offset, dst: Dst::Rect { texture, x, y, width, height, bytes_per_row }, .. } => {
                    encoder.copy_buffer_to_texture(
                        wgpu::TexelCopyBufferInfo { buffer: &src, layout: wgpu::TexelCopyBufferLayout {
                            offset, bytes_per_row: Some(bytes_per_row), rows_per_image: None } },
                        wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d { x, y, z: 0 }, aspect: wgpu::TextureAspect::All },
                        wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    );
                }
                Pending::CopyTexture { src, dst, width, height } => {
                    encoder.copy_texture_to_texture(
                        src.as_image_copy(),
                        dst.as_image_copy(),
                        wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    );
                }
            }
        }
        self.pending_bytes = 0;
    }

    fn submit(&mut self, staging: &Staging) {
        if self.pending.is_empty() { return; }
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("rune uploads") });
        self.encode(&mut encoder, staging);
        self.queue.submit([encoder.finish()]);
        self.stats.submits += 1;
    }
}
