//! Publish replacement frames, dirty rectangles, and decoded mipmaps.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{
    ColorGamut, FrameData, FrameInner, LeasedRgba, LeasedSharedRgba, Pixels, WeakPixels, clip_rects,
    copy_subrects, rgba_byte_len,
};

impl WeakPixels {
    pub(crate) fn is_current(&self, ticket: u64) -> bool {
        self.inner.upgrade().is_some_and(|inner| inner.ticket.load(Ordering::Acquire) == ticket)
    }

    pub(crate) fn store_mips_if_current(&self, ticket: u64, mips: Arc<crate::Decoded>) -> bool {
        let (Some(inner), Some(source)) = (self.inner.upgrade(), self.source.upgrade()) else {
            return false;
        };
        store_mips_if_current_inner(&inner, &source, ticket, mips)
    }
}

fn reclaim_rgba(replaced: FrameData) -> Vec<u8> {
    match replaced {
        FrameData::Rgba(arc, _) => Arc::into_inner(arc).map_or_else(Vec::new, LeasedRgba::into_vec),
        FrameData::Empty
        | FrameData::SharedRgba(..)
        | FrameData::RgbaGpuOnly { .. }
        | FrameData::Mips(_)
        | FrameData::GpuOnly { .. } => Vec::new(),
    }
}

fn store_mips_if_current_inner(
    inner: &FrameInner,
    source: &rune_core::live::Source,
    ticket: u64,
    mips: Arc<crate::Decoded>,
) -> bool {
    let [width, height] = mips.size().unwrap_or([0, 0]);
    let replaced = {
        let mut frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
        if inner.ticket.load(Ordering::Acquire) != ticket {
            drop(frame);
            return false;
        }
        frame.clear_reload();
        inner.gpu_only_released.store(false, Ordering::Release);
        inner.animated.store(mips.motion.is_some(), Ordering::Release);
        frame.width = width;
        frame.height = height;
        frame.bump_full(&inner.generation);
        std::mem::replace(&mut frame.data, FrameData::Mips(mips))
    };
    drop(replaced);
    source.notify();
    inner.derived.notify();
    true
}

impl Pixels {
    /// Process-unique stable identifier for this handle (lock-free).
    #[doc(hidden)]
    #[inline]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Lock-free `(id, generation)` cache key for still images, or `None` while animated.
    #[doc(hidden)]
    #[inline]
    pub fn cache_signature(&self) -> Option<(u64, u64)> {
        let generation = self.inner.generation.load(Ordering::Acquire);
        if self.inner.animated.load(Ordering::Acquire) {
            return None;
        }
        Some((self.id, generation))
    }

    /// Replaces the image: `rgba` is `width * height` straight-alpha sRGB pixels, rows top
    /// first. Call it from any thread: it wakes only the windows and overlays showing the
    /// image, and their next frame uploads it. Sets between two frames coalesce into one wake
    /// and one upload of the latest image; a hidden or covered window catches up when it shows
    /// again. This is the streaming path: no decoding or mip generation, and a same-size
    /// frame reuses its atlas slot.
    ///
    /// To recycle the previous frame's buffer instead of dropping it, use [`Pixels::replace`].
    /// To build downscaling mipmaps off the main thread into this handle, use
    /// [`crate::ImageCache::rgba_into`].
    pub fn set(&self, width: u32, height: u32, rgba: Vec<u8>) {
        self.set_gamut(width, height, rgba, ColorGamut::Srgb);
    }

    /// Like [`Pixels::set`], tagging the straight-alpha RGBA8 frame with `gamut` (all variants
    /// share the sRGB transfer curve). Passing an empty buffer clears the handle and resets
    /// [`Pixels::gamut`] to [`ColorGamut::Srgb`].
    pub fn set_gamut(&self, width: u32, height: u32, rgba: Vec<u8>, gamut: ColorGamut) {
        drop(self.replace_gamut(width, height, rgba, gamut));
    }

    /// Replaces the image with a shared straight-alpha sRGB RGBA8 buffer (`width * height * 4`
    /// bytes, rows top first) without copying the bytes or allocating another backing buffer.
    ///
    /// Call from any thread: like [`Pixels::set`], it wakes windows and overlays showing this
    /// handle, coalesces rapid updates, and uploads directly from the shared buffer in GPU-backed
    /// atlases. A buffer whose length is not `width * height * 4` is dropped without publishing
    /// a frame or displacing the previous one; passing an empty buffer clears the handle.
    pub fn set_shared(&self, width: u32, height: u32, rgba: Arc<[u8]>) {
        self.set_shared_gamut(width, height, rgba, ColorGamut::Srgb);
    }

    /// Like [`Pixels::set_shared`], tagging the shared straight-alpha RGBA8 frame with `gamut`
    /// (all variants share the sRGB transfer curve). Passing an empty buffer clears the handle
    /// and resets [`Pixels::gamut`] to [`ColorGamut::Srgb`].
    pub fn set_shared_gamut(&self, width: u32, height: u32, rgba: Arc<[u8]>, gamut: ColorGamut) {
        if Some(rgba.len()) != rgba_byte_len(width, height) {
            return;
        }
        let data = if rgba.is_empty() {
            FrameData::Empty
        } else {
            FrameData::SharedRgba(Arc::new(LeasedSharedRgba::new(rgba)), gamut)
        };
        let replaced = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            self.advance_ticket();
            frame.clear_reload();
            self.inner.gpu_only_released.store(false, Ordering::Release);
            self.inner.animated.store(false, Ordering::Release);
            frame.width = width;
            frame.height = height;
            frame.bump_full(&self.inner.generation);
            std::mem::replace(&mut frame.data, data)
        };
        drop(replaced);
        self.source.notify();
    }

    /// Replaces the image with straight-alpha sRGB RGBA8 bytes (`width * height * 4` bytes, rows
    /// top first) that Rune drops from CPU memory once uploaded to a GPU-backed atlas while
    /// retaining `(width, height, gamut, opaque)` metadata.
    ///
    /// Register [`Pixels::on_reload`] or poll [`Pixels::needs_reload`] /
    /// [`Pixels::take_reload_requested`] to re-supply pixels if Rune later evicts or loses the GPU
    /// copy (device loss, hide/wake, atlas capacity eviction, idle rest, shelf compaction, or
    /// another window's atlas). When [`Pixels::on_reload`] is registered, live slots on
    /// non-overflow shelf pages stay resident across off-screen active frames until atlas capacity
    /// pressure or idle rest.
    ///
    /// Because [`Pixels::on_reload`] runs synchronously on the UI thread during atlas lifecycle
    /// passes, hand heavy re-rendering off to a worker thread and call `set_gpu_only` from that
    /// worker when bytes are ready (see [`Pixels::on_reload`] for the non-blocking hand-off
    /// pattern). Passing an empty buffer clears the handle; a mismatched buffer length is ignored.
    pub fn set_gpu_only(&self, width: u32, height: u32, rgba: Vec<u8>) {
        self.set_gpu_only_gamut(width, height, rgba, ColorGamut::Srgb);
    }

    /// Like [`Pixels::set_gpu_only`], tagging the straight-alpha RGBA8 frame with `gamut` (all
    /// variants share the sRGB transfer curve). Passing an empty buffer clears the handle and
    /// resets [`Pixels::gamut`] to [`ColorGamut::Srgb`].
    pub fn set_gpu_only_gamut(&self, width: u32, height: u32, rgba: Vec<u8>, gamut: ColorGamut) {
        if Some(rgba.len()) != rgba_byte_len(width, height) {
            return;
        }
        let data = if rgba.is_empty() {
            FrameData::Empty
        } else {
            FrameData::RgbaGpuOnly {
                bytes: Some(super::GpuOnlyRgbaBytes::from_vec(rgba, Arc::downgrade(&self.inner))),
                gamut,
                opaque: false,
            }
        };
        self.publish_gpu_only_rgba(width, height, data);
    }

    /// Restores identical straight-alpha sRGB RGBA8 bytes (`width * height * 4`, rows top first)
    /// into a released GPU-only frame without incrementing `generation`, so other atlases holding a
    /// matching-generation GPU slot do not re-upload or ping-pong reloads.
    ///
    /// Clears the reload latch, tracks `rgba` against `rune.image.caches` until released after GPU
    /// upload, and notifies subscribed windows (unless notifications are suppressed). Falls back to
    /// [`Pixels::set_gpu_only`] if the frame is not a released sRGB `RgbaGpuOnly` frame with
    /// matching `(width, height)` or if `rgba` is empty; a mismatched buffer length is ignored.
    /// Callers performing synchronous same-frame reload inside [`Pixels::on_reload`] should keep
    /// using [`Pixels::set_gpu_only`] when they require an immediate `generation` bump.
    pub fn restore_gpu_only(&self, width: u32, height: u32, rgba: Vec<u8>) {
        if Some(rgba.len()) != rgba_byte_len(width, height) {
            return;
        }
        if rgba.is_empty() {
            self.set_gpu_only(width, height, rgba);
            return;
        }
        let next = super::GpuOnlyRgbaBytes::from_vec(rgba, Arc::downgrade(&self.inner));
        let replaced = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            if frame.width == width
                && frame.height == height
                && frame.generation != 0
                && let FrameData::RgbaGpuOnly { bytes, gamut: ColorGamut::Srgb, .. } = &mut frame.data
                && bytes.is_none()
            {
                *bytes = Some(next);
                frame.clear_reload();
                self.inner.gpu_only_released.store(false, Ordering::Release);
                self.inner.animated.store(false, Ordering::Release);
                FrameData::Empty
            } else {
                self.advance_ticket();
                frame.clear_reload();
                self.inner.gpu_only_released.store(false, Ordering::Release);
                self.inner.animated.store(false, Ordering::Release);
                frame.width = width;
                frame.height = height;
                frame.bump_full(&self.inner.generation);
                std::mem::replace(
                    &mut frame.data,
                    FrameData::RgbaGpuOnly { bytes: Some(next), gamut: ColorGamut::Srgb, opaque: false },
                )
            }
        };
        drop(replaced);
        if !super::gpu_only_notify_suppressed() {
            self.source.notify();
        }
    }

    /// Like [`Pixels::restore_gpu_only`], but restores `rgba` only when the frame's current
    /// `generation` still equals `expected_generation` (non-zero) and holds a released sRGB
    /// `RgbaGpuOnly` frame with matching `(width, height)`.
    ///
    /// Returns `true` when the bytes were restored, or `false` as a no-op (dropping `rgba` outside
    /// the frame lock without waking subscribers or clearing the reload latch) when `generation`
    /// changed, `expected_generation` is `0`, `rgba` is empty or has a mismatched length, or the
    /// frame is not a matching released `RgbaGpuOnly` frame.
    #[doc(hidden)]
    pub fn restore_gpu_only_if_generation(
        &self,
        expected_generation: u64,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> bool {
        if expected_generation == 0
            || rgba.is_empty()
            || Some(rgba.len()) != rgba_byte_len(width, height)
            || self.inner.generation.load(Ordering::Acquire) != expected_generation
        {
            return false;
        }
        let next = super::GpuOnlyRgbaBytes::from_vec(rgba, Arc::downgrade(&self.inner));
        let unused = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            if frame.generation == expected_generation
                && frame.width == width
                && frame.height == height
                && let FrameData::RgbaGpuOnly { bytes, gamut: ColorGamut::Srgb, .. } = &mut frame.data
                && bytes.is_none()
            {
                *bytes = Some(next);
                frame.clear_reload();
                self.inner.gpu_only_released.store(false, Ordering::Release);
                self.inner.animated.store(false, Ordering::Release);
                None
            } else {
                Some(next)
            }
        };
        if unused.is_some() {
            return false;
        }
        if !super::gpu_only_notify_suppressed() {
            self.source.notify();
        }
        true
    }

    /// Replaces the image with a shared straight-alpha sRGB RGBA8 buffer (`width * height * 4`
    /// bytes, rows top first) with zero CPU copy, releasing Rune's reference to `rgba` once
    /// uploaded to a GPU-backed atlas while retaining `(width, height, gamut, opaque)` metadata.
    ///
    /// Passing an empty buffer clears the handle; a mismatched buffer length is ignored.
    pub fn set_shared_gpu_only(&self, width: u32, height: u32, rgba: Arc<[u8]>) {
        self.set_shared_gpu_only_gamut(width, height, rgba, ColorGamut::Srgb);
    }

    /// Like [`Pixels::set_shared_gpu_only`], tagging the shared straight-alpha RGBA8 frame with
    /// `gamut` (all variants share the sRGB transfer curve). Passing an empty buffer clears the
    /// handle and resets [`Pixels::gamut`] to [`ColorGamut::Srgb`].
    pub fn set_shared_gpu_only_gamut(
        &self,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
        gamut: ColorGamut,
    ) {
        if Some(rgba.len()) != rgba_byte_len(width, height) {
            return;
        }
        let data = if rgba.is_empty() {
            FrameData::Empty
        } else {
            FrameData::RgbaGpuOnly {
                bytes: Some(super::GpuOnlyRgbaBytes::from_shared(rgba, Arc::downgrade(&self.inner))),
                gamut,
                opaque: false,
            }
        };
        self.publish_gpu_only_rgba(width, height, data);
    }

    fn publish_gpu_only_rgba(&self, width: u32, height: u32, data: FrameData) {
        let replaced = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            self.advance_ticket();
            frame.clear_reload();
            self.inner.gpu_only_released.store(false, Ordering::Release);
            self.inner.animated.store(false, Ordering::Release);
            frame.width = width;
            frame.height = height;
            frame.bump_full(&self.inner.generation);
            std::mem::replace(&mut frame.data, data)
        };
        drop(replaced);
        if !super::gpu_only_notify_suppressed() {
            self.source.notify();
        }
    }

    /// Replaces the image like [`Pixels::set`] and returns the buffer the previous frame held,
    /// so a streaming producer can refill and reuse it without allocating a new buffer every
    /// frame.
    ///
    /// Returns an empty `Vec` on the first frame, when replacing decoded mipmaps or a shared
    /// buffer, or while an in-flight render copy or [`Pixels::with_rgba`] borrow still holds
    /// the previous buffer (that buffer is freed once the reader finishes). No spare buffer is
    /// retained inside `Pixels` when idle.
    ///
    /// A buffer whose length is not `width * height * 4` is dropped without publishing a
    /// frame, so a malformed frame from a codec never panics the caller and never displaces a
    /// good one.
    ///
    /// # Example
    /// ```
    /// use rune_image::Pixels;
    ///
    /// let pixels = Pixels::new();
    /// let mut spare = pixels.replace(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 255]);
    /// assert!(spare.is_empty());
    /// spare.resize(8, 0);
    /// let recycled = pixels.replace(2, 1, spare);
    /// assert_eq!(recycled.len(), 8);
    /// ```
    pub fn replace(&self, width: u32, height: u32, rgba: Vec<u8>) -> Vec<u8> {
        self.replace_gamut(width, height, rgba, ColorGamut::Srgb)
    }

    /// Like [`Pixels::replace`], tagging the straight-alpha RGBA8 frame with `gamut` (all
    /// variants share the sRGB transfer curve). Updates the stored gamut in place when recycling
    /// an unshared buffer, and resets [`Pixels::gamut`] to [`ColorGamut::Srgb`] when cleared.
    pub fn replace_gamut(&self, width: u32, height: u32, rgba: Vec<u8>, gamut: ColorGamut) -> Vec<u8> {
        if Some(rgba.len()) != rgba_byte_len(width, height) {
            return Vec::new();
        }
        if rgba.is_empty() {
            let replaced = {
                let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
                self.advance_ticket();
                frame.clear_reload();
                self.inner.gpu_only_released.store(false, Ordering::Release);
                self.inner.animated.store(false, Ordering::Release);
                frame.width = width;
                frame.height = height;
                frame.bump_full(&self.inner.generation);
                std::mem::replace(&mut frame.data, FrameData::Empty)
            };
            let old = reclaim_rgba(replaced);
            self.source.notify();
            return old;
        }
        // Fast path: when no reader holds a clone of the current Arc, swap the Vec in place so
        // steady-state streaming allocates nothing per update.
        let (rgba, old_vec) = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            if let FrameData::Rgba(arc, stored_gamut) = &mut frame.data
                && let Some(slot) = Arc::get_mut(arc)
            {
                self.advance_ticket();
                let old = slot.replace_vec(rgba);
                *stored_gamut = gamut;
                frame.clear_reload();
                self.inner.gpu_only_released.store(false, Ordering::Release);
                self.inner.animated.store(false, Ordering::Release);
                frame.width = width;
                frame.height = height;
                frame.bump_full(&self.inner.generation);
                (None, Some(old))
            } else {
                (Some(rgba), None)
            }
        };
        if let Some(old) = old_vec {
            self.source.notify();
            return old;
        }
        // Slow path: first frame, replacing mips, or an in-flight copy/borrow holds the old Arc.
        // Allocate the new Arc outside the lock, then swap it in and reclaim or drop the replaced
        // holder outside the lock.
        let data = FrameData::Rgba(Arc::new(LeasedRgba::new(rgba.unwrap())), gamut);
        let replaced = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            self.advance_ticket();
            frame.clear_reload();
            self.inner.gpu_only_released.store(false, Ordering::Release);
            self.inner.animated.store(false, Ordering::Release);
            frame.width = width;
            frame.height = height;
            frame.bump_full(&self.inner.generation);
            std::mem::replace(&mut frame.data, data)
        };
        let old = reclaim_rgba(replaced);
        self.source.notify();
        old
    }

    /// Copies only the listed `rects` (`[x, y, width, height]` in texels) from a full
    /// straight-alpha sRGB RGBA8 framebuffer `src` (`width * height * 4` bytes, rows top first)
    /// and uploads only those dirty regions on the next frame.
    ///
    /// Falls back to a full frame replace on the initial frame, on resize, when replacing decoded
    /// mipmaps, or when clearing to an empty size (`width == 0 || height == 0`). Rectangles
    /// extending past `(width, height)` are clipped to the frame bounds; empty or out-of-bounds
    /// rectangles are ignored. On a same-size RGBA frame, if no clipped rectangle is non-empty,
    /// nothing is copied and no window is woken.
    ///
    /// As with [`Pixels::set`], a `src` slice whose length is not `width * height * 4` is dropped
    /// without publishing a frame or displacing the previous one.
    pub fn update_rects(&self, width: u32, height: u32, src: &[u8], rects: &[[u32; 4]]) {
        let Some(need) = rgba_byte_len(width, height) else {
            return;
        };
        if src.len() != need {
            return;
        }
        if need == 0 {
            self.set(width, height, Vec::new());
            return;
        }
        let clipped = clip_rects(width, height, rects);
        loop {
            let cow_snapshot = {
                let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
                let same_size = frame.width == width && frame.height == height;
                if !same_size
                    || matches!(
                        frame.data,
                        FrameData::Empty | FrameData::Mips(_) | FrameData::GpuOnly { .. } | FrameData::RgbaGpuOnly { .. }
                    )
                {
                    drop(frame);
                    self.set(width, height, src.to_vec());
                    return;
                }
                if clipped.is_empty() {
                    return;
                }
                if let FrameData::Rgba(arc, _) = &mut frame.data
                    && let Some(dst) = Arc::get_mut(arc)
                {
                    copy_subrects(&mut dst.data, src, width, &clipped);
                    self.advance_ticket();
                    frame.generation += 1;
                    let generation = frame.generation;
                    frame.dirty.record(generation, &clipped, width, height);
                    self.inner.animated.store(false, Ordering::Release);
                    self.inner.generation.store(generation, Ordering::Release);
                    drop(frame);
                    self.source.notify();
                    return;
                }
                (frame.generation, frame.data.clone())
            };
            // Copy-on-write path when a reader holds the current Arc or previous data was SharedRgba:
            // clone and patch outside the lock, then swap in if the generation has not moved.
            let (mut next_buf, gamut) = match &cow_snapshot.1 {
                FrameData::Rgba(rgba, gamut) => (rgba.data.clone(), *gamut),
                FrameData::SharedRgba(rgba, gamut) => (rgba.to_vec(), *gamut),
                FrameData::Empty | FrameData::Mips(_) | FrameData::GpuOnly { .. } | FrameData::RgbaGpuOnly { .. } => continue,
            };
            copy_subrects(&mut next_buf, src, width, &clipped);
            let next_data = FrameData::Rgba(Arc::new(LeasedRgba::new(next_buf)), gamut);
            let replaced = {
                let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
                if frame.generation != cow_snapshot.0 {
                    continue;
                }
                self.advance_ticket();
                frame.generation += 1;
                let generation = frame.generation;
                frame.dirty.record(generation, &clipped, width, height);
                self.inner.animated.store(false, Ordering::Release);
                self.inner.generation.store(generation, Ordering::Release);
                std::mem::replace(&mut frame.data, next_data)
            };
            drop(replaced);
            self.source.notify();
            return;
        }
    }

    pub(crate) fn advance_ticket(&self) -> u64 {
        self.inner.ticket.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub(crate) fn downgrade(&self) -> WeakPixels {
        WeakPixels {
            inner: Arc::downgrade(&self.inner),
            source: Arc::downgrade(&self.source),
        }
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn store_mips_if_current(&self, ticket: u64, mips: Arc<crate::Decoded>) -> bool {
        store_mips_if_current_inner(&self.inner, &self.source, ticket, mips)
    }

    /// Stores `mips` without notifying subscribers, so [`crate::Image::finish`] can publish
    /// `decoded` before waking windows (`Image::wait` and `is_ready` see the pixels, and woken
    /// windows see `is_ready` and `size`).
    pub(crate) fn store_mips(&self, mips: Arc<crate::Decoded>) {
        if let Some(motion) = &mips.motion {
            motion.attach_source(&self.source);
        }
        let [width, height] = mips.size().unwrap_or([0, 0]);
        let replaced = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            self.advance_ticket();
            frame.clear_reload();
            self.inner.gpu_only_released.store(false, Ordering::Release);
            self.inner.animated.store(mips.motion.is_some(), Ordering::Release);
            frame.width = width;
            frame.height = height;
            frame.bump_full(&self.inner.generation);
            std::mem::replace(&mut frame.data, FrameData::Mips(Arc::clone(&mips)))
        };
        drop(replaced);
        // Attach derived sources after publishing `frame.data` so a concurrent
        // `with_animation_control` either sees `Mips` or is observed here.
        if let Some(motion) = &mips.motion {
            self.inner.derived.attach_to_motion(motion);
        }
    }

    /// Stores initial `with_gpu_only(true)` decoded pixels without notifying subscribers.
    pub(crate) fn store_gpu_only(&self, handle: Arc<crate::GpuOnlyImage>, decoded: Arc<crate::Decoded>) {
        drop(self.store_gpu_only_opt(handle, Some(decoded)));
    }

    /// Stores a `with_gpu_only(true)` handle whose CPU pixels may already have been released,
    /// returning the displaced [`FrameData`] so callers holding an outer lock can drop it outside
    /// both `FrameInner::frame` and their own lock.
    pub(crate) fn store_gpu_only_opt(
        &self,
        handle: Arc<crate::GpuOnlyImage>,
        decoded: Option<Arc<crate::Decoded>>,
    ) -> FrameData {
        let [width, height] = handle.meta.size;
        let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
        self.advance_ticket();
        frame.clear_reload();
        self.inner.gpu_only_released.store(false, Ordering::Release);
        self.inner.animated.store(false, Ordering::Release);
        frame.width = width;
        frame.height = height;
        frame.bump_full(&self.inner.generation);
        std::mem::replace(&mut frame.data, FrameData::GpuOnly { handle, decoded })
    }

    /// Installs re-decoded `with_gpu_only(true)` CPU pixels without bumping `frame.generation`
    /// when dimensions are unchanged so other atlases with valid GPU slots never re-upload.
    pub(crate) fn restore_gpu_only_decoded(&self, handle: Arc<crate::GpuOnlyImage>, decoded: Arc<crate::Decoded>) {
        let [width, height] = decoded.size().unwrap_or([0, 0]);
        let replaced = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            if !matches!(frame.data, FrameData::GpuOnly { .. }) {
                return;
            }
            self.inner.animated.store(false, Ordering::Release);
            if frame.width != width || frame.height != height {
                frame.width = width;
                frame.height = height;
                frame.bump_full(&self.inner.generation);
            }
            std::mem::replace(&mut frame.data, FrameData::GpuOnly { handle, decoded: Some(decoded) })
        };
        drop(replaced);
    }

    /// Clears the `Arc<Decoded>` inside `FrameData::GpuOnly` when it still matches `uploaded`,
    /// preserving dimensions, gamut, and `frame.generation`.
    pub(crate) fn release_gpu_only_decoded(&self, uploaded: &Arc<crate::Decoded>) {
        let dropped = {
            let mut frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            match &mut frame.data {
                FrameData::GpuOnly { decoded, .. }
                    if decoded.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, uploaded)) =>
                {
                    decoded.take()
                }
                _ => None,
            }
        };
        drop(dropped);
    }
}
