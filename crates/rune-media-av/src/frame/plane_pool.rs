//! Bounded reusable CPU plane-buffer pool shared across system-memory video and capture frames.
//!
//! When Linux GStreamer falls back from zero-copy dmabufs to system memory, or when Windows WGC
//! screen capture / Media Foundation camera capture unpacks frames on the CPU, allocating fresh
//! `Vec<u8>`s per frame causes heavy allocator churn and page faults (for example 31.64 MiB per
//! 2160p BGRA frame or 11.87 MiB per 2160p NV12 frame). [`PlaneBufferPool`] retains a small
//! bounded set of plane `Vec<u8>` buffers per live pipeline/session and recycles them through
//! [`PooledByteFrame`] and `Frame`'s [`PlaneRecycler`] hook once the last consumer drops.

use crate::lock::lock;
#[cfg(any(target_os = "android", target_os = "linux", all(target_os = "windows", feature = "windows-media"), test))]
use crate::native_surface::Orient;
use crate::native_surface::{ByteFrame, Format, NativeSurface, PlaneRecycler};
#[cfg(any(target_os = "android", all(target_os = "windows", feature = "windows-media"), test))]
use std::collections::TryReserveError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

/// Default maximum number of idle plane buffers retained per live pipeline (four biplanar
/// NV12/P010 frames or eight packed BGRA frames).
pub(crate) const MAX_POOLED_PLANES: usize = 8;
/// Default maximum total heap capacity (bytes) retained across idle plane buffers per live
/// pipeline (64 MiB: holds four 2160p NV12 frames or two 2160p P010/BGRA frames).
pub(crate) const MAX_POOLED_BYTES: usize = 64 * 1024 * 1024;
/// Maximum ratio between a pooled buffer's capacity and the currently needed plane size before
/// the buffer is discarded rather than retained or reused.
pub(crate) const MAX_OVERSIZE_FACTOR: usize = 2;

/// Stream layout key identifying the tightly packed output plane sizes of a decoded or captured
/// frame.
///
/// Row-stride changes at the same `(width, height, format)` produce identical tightly packed
/// `ByteFrame` plane lengths and therefore reuse the same pooled generation without clearing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FramePoolKey {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: Format,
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

#[cfg(any(target_os = "linux", all(target_os = "windows", feature = "windows-media"), test))]
#[inline]
fn alloc_plane(size: usize) -> Vec<u8> {
    if size == 0 { Vec::new() } else { Vec::with_capacity(size) }
}

#[cfg(any(target_os = "android", all(target_os = "windows", feature = "windows-media"), test))]
#[inline]
fn try_alloc_plane(size: usize) -> Result<Vec<u8>, TryReserveError> {
    let mut buf = Vec::new();
    if size > 0 {
        buf.try_reserve_exact(size)?;
    }
    Ok(buf)
}

/// Per-pipeline bounded pool of reusable CPU plane `Vec<u8>` allocations.
///
/// Allocates zero plane memory until [`Self::acquire_frame`] is called (so zero-copy dmabuf
/// playback pays no plane-buffer overhead). Cleared and closed on pipeline teardown/drop, and
/// cleared with an incremented generation whenever frame resolution or format changes or playback
/// transitions to zero-copy external frames ([`Self::on_external_frame`]) so stale in-flight
/// buffers are discarded outside the pool lock when dropped.
pub(crate) struct PlaneBufferPool {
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
    pub(crate) fn new() -> Self {
        Self::with_limits(MAX_POOLED_PLANES, MAX_POOLED_BYTES)
    }

    pub(crate) fn with_limits(max_planes: usize, max_bytes: usize) -> Self {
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

    fn take_cached_frame(
        &self,
        key: FramePoolKey,
        sizes: [usize; 2],
    ) -> ([Option<Vec<u8>>; 2], Arc<dyn PlaneRecycler>) {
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
        ([b0, b1], recycler)
    }

    /// Acquires two plane buffers (empty when `sizes[i] == 0`) for a frame with layout `key` and
    /// returns the generation-tagged recycler to attach to the produced [`PooledByteFrame`].
    ///
    /// When `key` or `max_plane_bytes` changes, all currently idle buffers are cleared (dropped
    /// outside the pool lock) and the generation advances so late-dropping buffers from the prior
    /// layout are discarded instead of retained.
    #[cfg(any(target_os = "linux", all(target_os = "windows", feature = "windows-media"), test))]
    pub(crate) fn acquire_frame(
        &self,
        key: FramePoolKey,
        sizes: [usize; 2],
    ) -> ([Vec<u8>; 2], Arc<dyn PlaneRecycler>) {
        let ([b0, b1], recycler) = self.take_cached_frame(key, sizes);
        let p0 = b0.unwrap_or_else(|| alloc_plane(sizes[0]));
        let p1 = b1.unwrap_or_else(|| alloc_plane(sizes[1]));
        ([p0, p1], recycler)
    }

    /// Fallible variant of [`Self::acquire_frame`] that reserves missing plane buffers with
    /// [`Vec::try_reserve_exact`] instead of aborting on allocation failure.
    #[cfg(any(target_os = "android", all(target_os = "windows", feature = "windows-media"), test))]
    pub(crate) fn try_acquire(
        &self,
        key: FramePoolKey,
        sizes: [usize; 2],
    ) -> Result<([Vec<u8>; 2], Arc<dyn PlaneRecycler>), TryReserveError> {
        let ([b0, b1], recycler) = self.take_cached_frame(key, sizes);
        let p0 = match b0 {
            Some(buf) => buf,
            None => try_alloc_plane(sizes[0])?,
        };
        let p1 = match b1 {
            Some(buf) => buf,
            None => try_alloc_plane(sizes[1])?,
        };
        Ok(([p0, p1], recycler))
    }

    /// Invalidates the active CPU-frame generation and drains all currently idle plane buffers
    /// outside the pool lock when playback delivers an external zero-copy frame (such as a
    /// dmabuf), so previously pooled buffers are freed and any in-flight CPU frames are discarded
    /// on drop instead of repopulating the pool.
    ///
    /// Returns immediately via a single atomic load without locking or bumping the generation
    /// once the pool is already inactive (steady-state dmabuf playback).
    #[cfg(any(target_os = "linux", all(target_os = "windows", feature = "windows-media"), test))]
    pub(crate) fn on_external_frame(&self) {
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
    pub(crate) fn close(&self) {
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
    pub(crate) fn clear(&self) {
        let drained = {
            let mut inner = lock(&self.inner);
            inner.pooled_bytes = 0;
            std::mem::take(&mut inner.buffers)
        };
        drop(drained);
    }

    #[cfg(test)]
    pub(crate) fn pooled_planes(&self) -> usize {
        lock(&self.inner).buffers.len()
    }

    #[cfg(test)]
    pub(crate) fn pooled_bytes(&self) -> usize {
        lock(&self.inner).pooled_bytes
    }

    #[cfg(test)]
    pub(crate) fn generation(&self) -> u64 {
        lock(&self.inner).generation
    }

    #[cfg(test)]
    pub(crate) fn return_plane(&self, buf: Vec<u8>) {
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
pub(crate) struct PooledByteFrame {
    frame: Option<ByteFrame>,
    recycler: Option<Arc<dyn PlaneRecycler>>,
}

impl PooledByteFrame {
    pub(crate) fn new(frame: ByteFrame, recycler: Arc<dyn PlaneRecycler>) -> Self {
        Self { frame: Some(frame), recycler: Some(recycler) }
    }

    /// Publishes this frame into `surface`, transferring its plane recycler onto the surface's
    /// `Frame` so the buffers return only after the last consumer drops.
    pub(crate) fn push_to(mut self, surface: &NativeSurface, frame_id: u64) -> Result<(), String> {
        let frame = self.frame.take().expect("PooledByteFrame consumed twice");
        let recycler = self.recycler.take().expect("PooledByteFrame consumed twice");
        surface.push_bytes_with_recycler(frame, frame_id, recycler)
    }

    /// Like [`Self::push_to`], turning or flipping the frame with `orient` while sampling.
    ///
    /// Upright frames (`Orient::UP`) delegate to [`Self::push_to`] for every format. Rotated
    /// single-plane packed frames submit via
    /// [`NativeSurface::push_strided_bytes_oriented_with_recycler`] using their tightly packed row
    /// stride so plane buffers still recycle on drop. Rotated biplanar frames fall back to
    /// [`NativeSurface::push_bytes_oriented`] because `NativeSurface` has no oriented biplanar
    /// recycler entrypoint.
    #[cfg(any(target_os = "android", target_os = "linux", all(target_os = "windows", feature = "windows-media"), test))]
    pub(crate) fn push_oriented_to(
        mut self,
        surface: &NativeSurface,
        frame_id: u64,
        orient: Orient,
    ) -> Result<(), String> {
        if orient == Orient::UP {
            return self.push_to(surface, frame_id);
        }
        let frame = self.frame.take().expect("PooledByteFrame consumed twice");
        let recycler = self.recycler.take().expect("PooledByteFrame consumed twice");
        let packed_stride = match frame.format {
            Format::Bgra
            | Format::Bgrx
            | Format::Rgbx
            | Format::AyuvVideo
            | Format::AyuvFull
            | Format::Y410Video
            | Format::Y410Full => (frame.width as usize).checked_mul(4),
            Format::Rgba16Float => (frame.width as usize).checked_mul(8),
            Format::Nv12Video | Format::Nv12Full | Format::P010Video | Format::P010Full | _ => None,
        };
        if let Some(stride) = packed_stride {
            return surface.push_strided_bytes_oriented_with_recycler(
                frame.with_stride_bytes(stride),
                frame_id,
                orient,
                recycler,
            );
        }
        drop(recycler);
        surface.push_bytes_oriented(frame, frame_id, orient)
    }

    #[cfg(test)]
    pub(crate) fn as_frame(&self) -> &ByteFrame {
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
