//! Bounded reusable CPU plane-buffer pool for Linux system-memory video frames.
//!
//! When GStreamer falls back from zero-copy dmabufs to system memory (for example NVIDIA
//! `nvcodec` decoders outputting `video/x-raw, format=NV12`), unpacking each frame into fresh
//! `Vec<u8>`s allocates and frees ~12 MiB per 2160p frame (~746 MB/s at 60 fps), triggering
//! per-frame allocator churn and page faults. [`PlaneBufferPool`] retains a small bounded set of
//! plane `Vec<u8>` buffers per live pipeline and recycles them through [`PooledByteFrame`] and
//! `Frame`'s [`PlaneRecycler`] hook once the last consumer drops.

use super::caps::GstPixelFormat;
use crate::lock::lock;
use crate::native_surface::{ByteFrame, NativeSurface, PlaneRecycler};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

/// Default maximum number of idle plane buffers retained per live pipeline (four biplanar
/// NV12/P010 frames or eight packed BGRA frames).
pub(super) const MAX_POOLED_PLANES: usize = 8;
/// Default maximum total heap capacity (bytes) retained across idle plane buffers per live
/// pipeline (64 MiB: holds four 2160p NV12 frames or two 2160p P010/BGRA frames).
pub(super) const MAX_POOLED_BYTES: usize = 64 * 1024 * 1024;
/// Maximum ratio between a pooled buffer's capacity and the currently needed plane size before
/// the buffer is discarded rather than retained or reused.
pub(super) const MAX_OVERSIZE_FACTOR: usize = 2;

/// Stream layout key identifying the tightly packed output plane sizes of a decoded frame.
///
/// Row-stride changes at the same `(width, height, format)` produce identical tightly packed
/// `ByteFrame` plane lengths and therefore reuse the same pooled generation without clearing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FramePoolKey {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) format: GstPixelFormat,
}

struct PoolInner {
    buffers: Vec<Vec<u8>>,
    pooled_bytes: usize,
    max_planes: usize,
    max_bytes: usize,
    max_plane_bytes: usize,
    frame_key: Option<FramePoolKey>,
    generation: u64,
    closed: bool,
    recycler: Option<Arc<dyn PlaneRecycler>>,
}

impl PoolInner {
    fn reset(&mut self, frame_key: Option<FramePoolKey>, max_plane_bytes: usize) -> Vec<Vec<u8>> {
        self.generation = self.generation.wrapping_add(1);
        self.frame_key = frame_key;
        self.max_plane_bytes = max_plane_bytes;
        self.pooled_bytes = 0;
        self.recycler = None;
        std::mem::take(&mut self.buffers)
    }
}

struct WeakPlaneRecycler {
    pool: Weak<Mutex<PoolInner>>,
    generation: u64,
}

impl PlaneRecycler for WeakPlaneRecycler {
    fn recycle(&self, planes: [Vec<u8>; 2]) {
        let Some(pool) = self.pool.upgrade() else {
            return;
        };
        let evicted = recycle_into(&pool, self.generation, planes);
        drop(evicted);
    }
}

fn recycle_into(
    pool: &Mutex<PoolInner>,
    generation: u64,
    planes: [Vec<u8>; 2],
) -> [Option<Vec<u8>>; 2] {
    let mut evicted = [None, None];
    let mut inner = lock(pool);
    if inner.closed || inner.generation != generation {
        let [p0, p1] = planes;
        return [Some(p0), Some(p1)];
    }
    let max_allowed = if inner.max_plane_bytes > 0 {
        inner.max_plane_bytes.saturating_mul(MAX_OVERSIZE_FACTOR)
    } else {
        usize::MAX
    };
    for (slot, buf) in evicted.iter_mut().zip(planes) {
        let cap = buf.capacity();
        if cap == 0
            || cap > max_allowed
            || inner.buffers.len() >= inner.max_planes
            || inner.pooled_bytes.saturating_add(cap) > inner.max_bytes
        {
            if cap > 0 {
                *slot = Some(buf);
            }
            continue;
        }
        // Keep `len` intact so already-initialized bytes are not redundantly zero-filled when a
        // caller resizes back to the same length (every unpacked byte is overwritten before use).
        inner.pooled_bytes = inner.pooled_bytes.saturating_add(cap);
        inner.buffers.push(buf);
    }
    evicted
}

fn pop_best_fit(inner: &mut PoolInner, needed: usize) -> Option<Vec<u8>> {
    if needed == 0 {
        return None;
    }
    let max_cap = needed.saturating_mul(MAX_OVERSIZE_FACTOR);
    let idx = inner
        .buffers
        .iter()
        .enumerate()
        .filter(|(_, buf)| {
            let cap = buf.capacity();
            cap >= needed && cap <= max_cap
        })
        .min_by_key(|(_, buf)| buf.capacity())
        .map(|(i, _)| i)?;
    let buf = inner.buffers.swap_remove(idx);
    inner.pooled_bytes = inner.pooled_bytes.saturating_sub(buf.capacity());
    Some(buf)
}

#[inline]
fn alloc_plane(size: usize) -> Vec<u8> {
    if size == 0 { Vec::new() } else { Vec::with_capacity(size) }
}

/// Per-pipeline bounded pool of reusable CPU plane `Vec<u8>` allocations.
///
/// Allocates zero plane memory until [`Self::acquire_frame`] is called (so zero-copy dmabuf
/// playback pays no plane-buffer overhead). Cleared and closed on pipeline teardown/drop, and
/// cleared with an incremented generation whenever frame resolution or format changes or playback
/// transitions to zero-copy external frames ([`Self::on_external_frame`]) so stale in-flight
/// buffers are discarded outside the pool lock when dropped.
pub(super) struct PlaneBufferPool {
    inner: Arc<Mutex<PoolInner>>,
    /// Tracks whether the pool has an active CPU-frame generation or retained buffers (updated
    /// only while holding `inner`), letting steady-state dmabuf playback skip locking in
    /// [`Self::on_external_frame`].
    active: AtomicBool,
}

impl Drop for PlaneBufferPool {
    fn drop(&mut self) {
        self.close();
    }
}

impl PlaneBufferPool {
    pub(super) fn new() -> Self {
        Self::with_limits(MAX_POOLED_PLANES, MAX_POOLED_BYTES)
    }

    pub(super) fn with_limits(max_planes: usize, max_bytes: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(PoolInner {
                buffers: Vec::new(),
                pooled_bytes: 0,
                max_planes,
                max_bytes,
                max_plane_bytes: 0,
                frame_key: None,
                generation: 0,
                closed: false,
                recycler: None,
            })),
            active: AtomicBool::new(false),
        }
    }

    /// Acquires two plane buffers (empty when `sizes[i] == 0`) for a frame with layout `key` and
    /// returns the generation-tagged recycler to attach to the produced [`PooledByteFrame`].
    ///
    /// When `key` or `max_plane_bytes` changes, all currently idle buffers are cleared (dropped
    /// outside the pool lock) and the generation advances so late-dropping buffers from the prior
    /// layout are discarded instead of retained.
    pub(super) fn acquire_frame(
        &self,
        key: FramePoolKey,
        sizes: [usize; 2],
    ) -> ([Vec<u8>; 2], Arc<dyn PlaneRecycler>) {
        let max_plane_bytes = sizes[0].max(sizes[1]);
        let (drained, b0, b1, recycler) = {
            let mut inner = lock(&self.inner);
            let drained = if inner.frame_key != Some(key) || inner.max_plane_bytes != max_plane_bytes
            {
                if !inner.closed {
                    self.active.store(true, Ordering::Release);
                }
                inner.reset(Some(key), max_plane_bytes)
            } else {
                Vec::new()
            };
            let recycler = match &inner.recycler {
                Some(existing) => Arc::clone(existing),
                None => {
                    let created: Arc<dyn PlaneRecycler> = Arc::new(WeakPlaneRecycler {
                        pool: Arc::downgrade(&self.inner),
                        generation: inner.generation,
                    });
                    inner.recycler = Some(Arc::clone(&created));
                    created
                }
            };
            let b0 = if inner.closed { None } else { pop_best_fit(&mut inner, sizes[0]) };
            let b1 = if inner.closed { None } else { pop_best_fit(&mut inner, sizes[1]) };
            (drained, b0, b1, recycler)
        };
        drop(drained);
        let p0 = b0.unwrap_or_else(|| alloc_plane(sizes[0]));
        let p1 = b1.unwrap_or_else(|| alloc_plane(sizes[1]));
        ([p0, p1], recycler)
    }

    /// Invalidates the active CPU-frame generation and drains all currently idle plane buffers
    /// outside the pool lock when playback delivers an external zero-copy frame (such as a
    /// dmabuf), so previously pooled buffers are freed and any in-flight CPU frames are discarded
    /// on drop instead of repopulating the pool.
    ///
    /// Returns immediately via a single atomic load without locking or bumping the generation
    /// once the pool is already inactive (steady-state dmabuf playback).
    pub(super) fn on_external_frame(&self) {
        if !self.active.load(Ordering::Acquire) {
            return;
        }
        let drained = {
            let mut inner = lock(&self.inner);
            self.active.store(false, Ordering::Release);
            if inner.closed || (inner.frame_key.is_none() && inner.buffers.is_empty()) {
                return;
            }
            inner.reset(None, 0)
        };
        drop(drained);
    }

    /// Drops all currently idle pooled plane buffers outside the pool lock and prevents in-flight
    /// frames from repopulating the pool when they drop (called on pipeline stop, park, and drop).
    pub(super) fn close(&self) {
        let drained = {
            let mut inner = lock(&self.inner);
            inner.closed = true;
            inner.pooled_bytes = 0;
            self.active.store(false, Ordering::Release);
            std::mem::take(&mut inner.buffers)
        };
        drop(drained);
    }

    #[cfg(test)]
    pub(super) fn clear(&self) {
        let drained = {
            let mut inner = lock(&self.inner);
            inner.pooled_bytes = 0;
            std::mem::take(&mut inner.buffers)
        };
        drop(drained);
    }

    #[cfg(test)]
    pub(super) fn pooled_planes(&self) -> usize {
        lock(&self.inner).buffers.len()
    }

    #[cfg(test)]
    pub(super) fn pooled_bytes(&self) -> usize {
        lock(&self.inner).pooled_bytes
    }

    #[cfg(test)]
    pub(super) fn generation(&self) -> u64 {
        lock(&self.inner).generation
    }

    #[cfg(test)]
    pub(super) fn return_plane(&self, buf: Vec<u8>) {
        let generation = {
            let inner = lock(&self.inner);
            if !inner.closed && buf.capacity() > 0 {
                self.active.store(true, Ordering::Release);
            }
            inner.generation
        };
        let evicted = recycle_into(&self.inner, generation, [buf, Vec::new()]);
        drop(evicted);
    }
}

/// Owned [`ByteFrame`] whose plane buffers automatically return to their originating
/// [`PlaneBufferPool`] on drop unless ownership transfers to [`NativeSurface`] via
/// [`Self::push_to`].
pub(super) struct PooledByteFrame {
    frame: Option<ByteFrame>,
    recycler: Option<Arc<dyn PlaneRecycler>>,
}

impl PooledByteFrame {
    pub(super) fn new(frame: ByteFrame, recycler: Arc<dyn PlaneRecycler>) -> Self {
        Self { frame: Some(frame), recycler: Some(recycler) }
    }

    /// Publishes this frame into `surface`, transferring its plane recycler onto the surface's
    /// `Frame` so the buffers return only after the last consumer drops.
    pub(super) fn push_to(mut self, surface: &NativeSurface, frame_id: u64) -> Result<(), String> {
        let frame = self.frame.take().expect("PooledByteFrame consumed twice");
        let recycler = self.recycler.take().expect("PooledByteFrame consumed twice");
        surface.push_bytes_with_recycler(frame, frame_id, recycler)
    }

    #[cfg(test)]
    pub(super) fn as_frame(&self) -> &ByteFrame {
        self.frame.as_ref().expect("PooledByteFrame active while borrowed")
    }
}

impl Drop for PooledByteFrame {
    fn drop(&mut self) {
        if let (Some(mut frame), Some(recycler)) = (self.frame.take(), self.recycler.take()) {
            let planes = std::mem::take(&mut frame.planes);
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                recycler.recycle(planes);
            }))
            .ok();
        }
    }
}
